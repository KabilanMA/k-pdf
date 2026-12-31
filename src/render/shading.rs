//! Shadings (ISO 32000 §8.7.4.5): full support for all seven PDF shading types:
//! - Type 1: Function-based 2D shadings
//! - Type 2: Axial (linear) gradients, with exact `/Extend` and stitching breakpoints
//! - Type 3: Radial (two-circle conical) gradients, with exact `/Extend` and quadratic cone solver
//! - Type 4: Free-form Gouraud-shaded triangle meshes
//! - Type 5: Lattice-form Gouraud-shaded triangle meshes
//! - Type 6: Coons patch meshes (converted to bicubic tensor-product patches)
//! - Type 7: Tensor-product bicubic Bézier patch meshes

use moxcms::RenderingIntent;
use tiny_skia::{Color, ColorU8, GradientStop, LinearGradient, Pixmap, Point, PremultipliedColorU8, Shader, SpreadMode, Transform};

use super::color::ColorSpace;
use super::function::Function;
use crate::document::Document;
use crate::object::{Dictionary, Object};

/// Adaptive stop count for the native `tiny_skia` axial gradient fast path.
const AXIAL_STOPS: usize = 128;
/// Lookup table resolution for 1D shading functions (sub-LSB smooth).
const LUT_SIZE: usize = 1024;
/// Upper bound on pixels in a rasterized shading bitmap.
const MAX_SHADING_PIXELS: u64 = 4096 * 4096;
/// Safety cap on decoded mesh triangles / patches.
const MAX_MESH_PRIMITIVES: usize = 100_000;

/// A compiled shading ready to paint onto a canvas.
pub(crate) enum ShadingPaint {
    /// Native `tiny_skia` shader (used for the common Type 2 `[true, true]` axial fast path).
    Shader(Shader<'static>),
    /// Rasterized shading bitmap anchored at `(x, y)` in device pixels.
    Pixmap { pixmap: Pixmap, x: f32, y: f32 },
}

/// Builds a [`ShadingPaint`] for `shading`.
///
/// - `to_device` maps shading space to device pixels.
/// - `clip_bounds` is `[left, top, right, bottom]` in device pixels restricting
///   the region that needs to be rasterized.
/// - `with_background` is `true` for PatternType 2 shading patterns (which paint
///   `/Background` outside the shading) and `false` for the `sh` operator
///   (ISO 32000 §8.7.4.5.1).
pub(crate) fn build(
    doc: &Document,
    shading: &Object,
    resources: &Dictionary,
    to_device: [f64; 6],
    clip_bounds: [f32; 4],
    with_background: bool,
    intent: RenderingIntent,
) -> Option<ShadingPaint> {
    let shading = doc.resolve(shading).ok()?;
    let dict = shading.as_dict()?;
    let kind = doc.get_resolved(dict, b"ShadingType").ok()?.as_i64()?;
    let space = ColorSpace::parse_with_intent(doc, dict.get(b"ColorSpace")?, resources, intent)?;
    let func = dict.get(b"Function").and_then(|f| Function::parse(doc, f));

    let nums = |key: &[u8]| -> Vec<f64> {
        doc.get_resolved(dict, key)
            .ok()
            .and_then(|o| o.as_array().map(|a| a.iter().filter_map(|v| doc.resolve(v).ok()?.as_f64()).collect()))
            .unwrap_or_default()
    };
    let bools = |key: &[u8]| -> Vec<bool> {
        doc.get_resolved(dict, key)
            .ok()
            .and_then(|o| o.as_array().map(|a| a.iter().filter_map(|v| doc.resolve(v).ok()?.as_bool()).collect()))
            .unwrap_or_default()
    };

    let bg_color: Option<PremultipliedColorU8> = if with_background {
        let bg = nums(b"Background");
        if bg.len() >= space.components() {
            space.to_rgb(&bg).map(rgb_to_pm)
        } else {
            None
        }
    } else {
        None
    };

    // Fast path for the most common shading: Type 2 axial gradient with Extend [true, true].
    if kind == 2 && bg_color.is_none() {
        let c = nums(b"Coords");
        let ext = bools(b"Extend");
        let (ext0, ext1) = (ext.first().copied().unwrap_or(false), ext.get(1).copied().unwrap_or(false));
        if c.len() >= 4 && ext0 && ext1 && let Some(f) = &func {
            let domain = nums(b"Domain");
            let (t0, t1) = (domain.first().copied().unwrap_or(0.0), domain.get(1).copied().unwrap_or(1.0));
            let stops = build_axial_stops(f, &space, t0, t1);
            if let Some(shader) = LinearGradient::new(
                Point::from_xy(c[0] as f32, c[1] as f32),
                Point::from_xy(c[2] as f32, c[3] as f32),
                stops,
                SpreadMode::Pad,
                to_ts(&to_device),
            ) {
                return Some(ShadingPaint::Shader(shader));
            }
        }
    }

    // Compute the tight device-pixel bounding box to rasterize.
    let mut bounds = clip_bounds;
    let mut has_bbox = false;
    if let Some(bb) = bbox_of(doc, dict) {
        has_bbox = true;
        let corners = [
            transform_pt(&to_device, bb[0], bb[1]),
            transform_pt(&to_device, bb[2], bb[1]),
            transform_pt(&to_device, bb[2], bb[3]),
            transform_pt(&to_device, bb[0], bb[3]),
        ];
        let mut bx = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for (x, y) in corners {
            bx = [bx[0].min(x), bx[1].min(y), bx[2].max(x), bx[3].max(y)];
        }
        bounds[0] = bounds[0].max(bx[0].floor() as f32);
        bounds[1] = bounds[1].max(bx[1].floor() as f32);
        bounds[2] = bounds[2].min(bx[2].ceil() as f32);
        bounds[3] = bounds[3].min(bx[3].ceil() as f32);
    }

    let x0 = bounds[0].floor() as i32;
    let y0 = bounds[1].floor() as i32;
    let x1 = bounds[2].ceil() as i32;
    let y1 = bounds[3].ceil() as i32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let w = (x1 - x0) as usize;
    let h = (y1 - y0) as usize;
    if (w as u64) * (h as u64) > MAX_SHADING_PIXELS {
        return None;
    }

    let mut pixmap = Pixmap::new(w as u32, h as u32)?;
    if let Some(bg) = bg_color {
        pixmap.pixels_mut().fill(bg);
    }

    let rendered = match kind {
        1 => render_function_shading(&mut pixmap, x0, y0, dict, doc, &space, func.as_ref()?, to_device),
        2 => render_axial(&mut pixmap, x0, y0, dict, doc, &space, func.as_ref()?, to_device),
        3 => render_radial(&mut pixmap, x0, y0, dict, doc, &space, func.as_ref()?, to_device),
        4 => render_type4_mesh(&mut pixmap, x0, y0, &shading, doc, &space, func.as_ref(), to_device),
        5 => render_type5_mesh(&mut pixmap, x0, y0, &shading, doc, &space, func.as_ref(), to_device),
        6 => render_patch_mesh(&mut pixmap, x0, y0, &shading, doc, &space, func.as_ref(), to_device, false),
        7 => render_patch_mesh(&mut pixmap, x0, y0, &shading, doc, &space, func.as_ref(), to_device, true),
        _ => false,
    };

    if rendered || bg_color.is_some() {
        // When clipped by /BBox, surround with a 1px transparent border so
        // SpreadMode::Pad leaves pixels outside /BBox untouched.
        if has_bbox && let Some(mut padded) = Pixmap::new(w as u32 + 2, h as u32 + 2) {
            let pw = w + 2;
            let src = pixmap.pixels();
            let dst = padded.pixels_mut();
            for row in 0..h {
                dst[(row + 1) * pw + 1..(row + 1) * pw + 1 + w].copy_from_slice(&src[row * w..(row + 1) * w]);
            }
            return Some(ShadingPaint::Pixmap { pixmap: padded, x: (x0 - 1) as f32, y: (y0 - 1) as f32 });
        }
        Some(ShadingPaint::Pixmap { pixmap, x: x0 as f32, y: y0 as f32 })
    } else {
        None
    }
}

/// The shading's `/BBox`, if any (in shading space).
pub(crate) fn bbox(doc: &Document, shading: &Object) -> Option<[f64; 4]> {
    let shading = doc.resolve(shading).ok()?;
    bbox_of(doc, shading.as_dict()?)
}

fn bbox_of(doc: &Document, dict: &Dictionary) -> Option<[f64; 4]> {
    let arr = doc.get_resolved(dict, b"BBox").ok()?;
    let v: Vec<f64> = arr.as_array()?.iter().filter_map(Object::as_f64).collect();
    (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
}

// ---------------------------------------------------------------------------
// 1D function LUT & adaptive axial stops
// ---------------------------------------------------------------------------

struct ColorLut {
    entries: Vec<[f32; 3]>,
    valid: Vec<bool>,
}

impl ColorLut {
    fn build(func: &Function, space: &ColorSpace, t0: f64, t1: f64) -> Self {
        let mut entries = Vec::with_capacity(LUT_SIZE);
        let mut valid = Vec::with_capacity(LUT_SIZE);
        let denom = (LUT_SIZE - 1) as f64;
        for i in 0..LUT_SIZE {
            let t = t0 + (i as f64 / denom) * (t1 - t0);
            match space.to_rgb(&func.eval(&[t])) {
                Some([r, g, b]) => {
                    entries.push([r as f32, g as f32, b as f32]);
                    valid.push(true);
                }
                None => {
                    entries.push([0.0; 3]);
                    valid.push(false);
                }
            }
        }
        ColorLut { entries, valid }
    }

    #[inline]
    fn sample(&self, s: f64) -> Option<PremultipliedColorU8> {
        let pos = s.clamp(0.0, 1.0) * (LUT_SIZE - 1) as f64;
        let i0 = (pos.floor() as usize).min(LUT_SIZE - 1);
        let i1 = (i0 + 1).min(LUT_SIZE - 1);
        if !self.valid[i0] {
            return None;
        }
        let frac = pos.fract() as f32;
        let a = self.entries[i0];
        let b = self.entries[i1];
        let rgb = [
            (a[0] + (b[0] - a[0]) * frac) as f64,
            (a[1] + (b[1] - a[1]) * frac) as f64,
            (a[2] + (b[2] - a[2]) * frac) as f64,
        ];
        Some(rgb_to_pm(rgb))
    }
}

/// Samples a 1D shading function into `tiny_skia` gradient stops, preserving
/// exact stitching boundaries from Type 3 functions so sharp color transitions
/// aren't blurred while smooth curves stay banding-free.
fn build_axial_stops(func: &Function, space: &ColorSpace, t0: f64, t1: f64) -> Vec<GradientStop> {
    let mut positions: Vec<f64> = (0..AXIAL_STOPS).map(|i| i as f64 / (AXIAL_STOPS - 1) as f64).collect();
    if (t1 - t0).abs() > 1e-12 {
        let mut breaks = Vec::new();
        collect_stitching_bounds(func, t0, t1, &mut breaks);
        for b in breaks {
            let p = ((b - t0) / (t1 - t0)).clamp(0.0, 1.0);
            if p > 1e-5 {
                positions.push((p - 1e-5).max(0.0));
            }
            positions.push(p);
            if p < 1.0 - 1e-5 {
                positions.push((p + 1e-5).min(1.0));
            }
        }
    }
    positions.sort_by(f64::total_cmp);
    positions.dedup_by(|a, b| (*a - *b).abs() < 1e-6);

    positions
        .into_iter()
        .filter_map(|pos| {
            let t = t0 + pos * (t1 - t0);
            let [r, g, b] = space.to_rgb(&func.eval(&[t]))?;
            Color::from_rgba(r as f32, g as f32, b as f32, 1.0).map(|c| GradientStop::new(pos as f32, c))
        })
        .collect()
}

fn collect_stitching_bounds(func: &Function, t0: f64, t1: f64, out: &mut Vec<f64>) {
    let (lo, hi) = (t0.min(t1), t0.max(t1));
    match func {
        Function::Stitching { bounds, .. } => {
            for &b in bounds {
                if b > lo && b < hi {
                    out.push(b);
                }
            }
        }
        Function::Array(fs) => {
            for f in fs {
                collect_stitching_bounds(f, t0, t1, out);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Type 1: Function-based shading (§8.7.4.5.2)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_function_shading(
    pixmap: &mut Pixmap,
    x0: i32,
    y0: i32,
    dict: &Dictionary,
    doc: &Document,
    space: &ColorSpace,
    func: &Function,
    to_device: [f64; 6],
) -> bool {
    let domain = dict_nums(doc, dict, b"Domain");
    let (xmin, xmax) = (domain.first().copied().unwrap_or(0.0), domain.get(1).copied().unwrap_or(1.0));
    let (ymin, ymax) = (domain.get(2).copied().unwrap_or(0.0), domain.get(3).copied().unwrap_or(1.0));
    let mat = dict_nums(doc, dict, b"Matrix");
    let domain_to_shading = if mat.len() == 6 {
        [mat[0], mat[1], mat[2], mat[3], mat[4], mat[5]]
    } else {
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
    };
    let Some(dev_to_domain) = invert(&mul(&domain_to_shading, &to_device)) else { return false };

    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    let pixels = pixmap.pixels_mut();
    for py in 0..h {
        let dy = (y0 + py as i32) as f64 + 0.5;
        let row = &mut pixels[py * w..(py + 1) * w];
        for (px, slot) in row.iter_mut().enumerate() {
            let dx = (x0 + px as i32) as f64 + 0.5;
            let (sx, sy) = transform_pt(&dev_to_domain, dx, dy);
            if sx < xmin || sx > xmax || sy < ymin || sy > ymax {
                continue;
            }
            if let Some(rgb) = space.to_rgb(&func.eval(&[sx, sy])) {
                *slot = rgb_to_pm(rgb);
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Type 2: Axial shading with exact /Extend (§8.7.4.5.3)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_axial(
    pixmap: &mut Pixmap,
    x0: i32,
    y0: i32,
    dict: &Dictionary,
    doc: &Document,
    space: &ColorSpace,
    func: &Function,
    to_device: [f64; 6],
) -> bool {
    let c = dict_nums(doc, dict, b"Coords");
    if c.len() < 4 {
        return false;
    }
    let (ax0, ay0, ax1, ay1) = (c[0], c[1], c[2], c[3]);
    let (vx, vy) = (ax1 - ax0, ay1 - ay0);
    let len2 = vx * vx + vy * vy;
    if len2 <= 1e-18 {
        return false;
    }
    let Some(dev_to_shading) = invert(&to_device) else { return false };
    let domain = dict_nums(doc, dict, b"Domain");
    let (t0, t1) = (domain.first().copied().unwrap_or(0.0), domain.get(1).copied().unwrap_or(1.0));
    let ext = dict_bools(doc, dict, b"Extend");
    let (ext0, ext1) = (ext.first().copied().unwrap_or(false), ext.get(1).copied().unwrap_or(false));
    let lut = ColorLut::build(func, space, t0, t1);

    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    let pixels = pixmap.pixels_mut();
    for py in 0..h {
        let dy = (y0 + py as i32) as f64 + 0.5;
        let row = &mut pixels[py * w..(py + 1) * w];
        for (px, slot) in row.iter_mut().enumerate() {
            let dx = (x0 + px as i32) as f64 + 0.5;
            let (sx, sy) = transform_pt(&dev_to_shading, dx, dy);
            let mut s = ((sx - ax0) * vx + (sy - ay0) * vy) / len2;
            if s < 0.0 {
                if !ext0 {
                    continue;
                }
                s = 0.0;
            } else if s > 1.0 {
                if !ext1 {
                    continue;
                }
                s = 1.0;
            }
            if let Some(col) = lut.sample(s) {
                *slot = col;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Type 3: Radial (two-circle conical) shading (§8.7.4.5.4)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_radial(
    pixmap: &mut Pixmap,
    x0: i32,
    y0: i32,
    dict: &Dictionary,
    doc: &Document,
    space: &ColorSpace,
    func: &Function,
    to_device: [f64; 6],
) -> bool {
    let c = dict_nums(doc, dict, b"Coords");
    if c.len() < 6 {
        return false;
    }
    let (cx0, cy0, r0, cx1, cy1, r1) = (c[0], c[1], c[2].max(0.0), c[3], c[4], c[5].max(0.0));
    let Some(dev_to_shading) = invert(&to_device) else { return false };
    let domain = dict_nums(doc, dict, b"Domain");
    let (t0, t1) = (domain.first().copied().unwrap_or(0.0), domain.get(1).copied().unwrap_or(1.0));
    let ext = dict_bools(doc, dict, b"Extend");
    let (ext0, ext1) = (ext.first().copied().unwrap_or(false), ext.get(1).copied().unwrap_or(false));
    let lut = ColorLut::build(func, space, t0, t1);

    let dx = cx1 - cx0;
    let dy = cy1 - cy0;
    let dr = r1 - r0;
    let a = dx * dx + dy * dy - dr * dr;

    let valid_s = |s: f64| -> bool {
        if r0 + s * dr < -1e-9 {
            return false;
        }
        (0.0..=1.0).contains(&s) || (s < 0.0 && ext0) || (s > 1.0 && ext1)
    };

    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    let pixels = pixmap.pixels_mut();
    for py in 0..h {
        let dev_y = (y0 + py as i32) as f64 + 0.5;
        let row = &mut pixels[py * w..(py + 1) * w];
        for (px, slot) in row.iter_mut().enumerate() {
            let dev_x = (x0 + px as i32) as f64 + 0.5;
            let (sx, sy) = transform_pt(&dev_to_shading, dev_x, dev_y);
            let qx = sx - cx0;
            let qy = sy - cy0;
            let b = -2.0 * (qx * dx + qy * dy + r0 * dr);
            let cc = qx * qx + qy * qy - r0 * r0;

            let chosen = if a.abs() < 1e-12 {
                if b.abs() > 1e-12 {
                    let s = -cc / b;
                    valid_s(s).then_some(s)
                } else {
                    None
                }
            } else {
                let disc = b * b - 4.0 * a * cc;
                if disc < 0.0 {
                    None
                } else {
                    let root = disc.sqrt();
                    let s1 = (-b + root) / (2.0 * a);
                    let s2 = (-b - root) / (2.0 * a);
                    let (hi, lo) = if s1 >= s2 { (s1, s2) } else { (s2, s1) };
                    if valid_s(hi) {
                        Some(hi)
                    } else if valid_s(lo) {
                        Some(lo)
                    } else {
                        None
                    }
                }
            };
            if let Some(s) = chosen
                && let Some(col) = lut.sample(s)
            {
                *slot = col;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Mesh bitstream decoding & Gouraud triangle rasterizer (Types 4–7)
// ---------------------------------------------------------------------------

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader { data, bit_pos: 0 }
    }

    fn read(&mut self, bits: u32) -> Option<u32> {
        let bits = bits as usize;
        if self.bit_pos + bits > self.data.len() * 8 {
            return None;
        }
        let mut val = 0u64;
        for _ in 0..bits {
            let byte = self.data[self.bit_pos / 8];
            let bit = (byte >> (7 - (self.bit_pos % 8))) & 1;
            val = (val << 1) | bit as u64;
            self.bit_pos += 1;
        }
        Some(val as u32)
    }

    fn align_byte(&mut self) {
        let rem = self.bit_pos % 8;
        if rem != 0 {
            self.bit_pos += 8 - rem;
        }
    }
}

struct MeshFormat {
    bpc: u32,
    bp_comp: u32,
    bp_flag: u32,
    n_comps: usize,
    decode: Vec<f64>,
    x_range: (f64, f64),
    y_range: (f64, f64),
}

impl MeshFormat {
    fn parse(doc: &Document, dict: &Dictionary, space: &ColorSpace, has_func: bool, need_flag: bool) -> Option<Self> {
        let int = |k: &[u8]| doc.get_resolved(dict, k).ok()?.as_i64();
        let bpc = int(b"BitsPerCoordinate")?.clamp(1, 32) as u32;
        let bp_comp = int(b"BitsPerComponent")?.clamp(1, 16) as u32;
        let bp_flag = if need_flag { int(b"BitsPerFlag")?.clamp(1, 8) as u32 } else { 0 };
        let n_comps = if has_func { 1 } else { space.components() };
        let decode = dict_nums(doc, dict, b"Decode");
        if decode.len() < 4 + 2 * n_comps || n_comps == 0 || n_comps > 8 {
            return None;
        }
        Some(MeshFormat {
            bpc,
            bp_comp,
            bp_flag,
            n_comps,
            x_range: (decode[0], decode[1]),
            y_range: (decode[2], decode[3]),
            decode,
        })
    }

    fn read_point(&self, br: &mut BitReader<'_>) -> Option<[f64; 2]> {
        let max = ((1u64 << self.bpc) - 1) as f64;
        let rx = br.read(self.bpc)? as f64 / max;
        let ry = br.read(self.bpc)? as f64 / max;
        Some([
            self.x_range.0 + rx * (self.x_range.1 - self.x_range.0),
            self.y_range.0 + ry * (self.y_range.1 - self.y_range.0),
        ])
    }

    fn read_color(&self, br: &mut BitReader<'_>) -> Option<[f64; 8]> {
        let max = ((1u64 << self.bp_comp) - 1) as f64;
        let mut c = [0.0f64; 8];
        for (i, slot) in c.iter_mut().take(self.n_comps).enumerate() {
            let v = br.read(self.bp_comp)? as f64 / max;
            let lo = self.decode[4 + 2 * i];
            let hi = self.decode[4 + 2 * i + 1];
            *slot = lo + v * (hi - lo);
        }
        Some(c)
    }

    fn read_vertex(&self, br: &mut BitReader<'_>) -> Option<Vertex> {
        let p = self.read_point(br)?;
        let c = self.read_color(br)?;
        Some(Vertex { x: p[0], y: p[1], c })
    }
}

#[derive(Clone, Copy)]
struct Vertex {
    x: f64,
    y: f64,
    c: [f64; 8],
}

enum MeshColorer<'a> {
    /// Parametric `/Function` sampled into a 1024-entry sRGB LUT over `[t0, t1]`.
    Lut { lut: ColorLut, t0: f64, inv_span: f64 },
    /// Direct sRGB RGB components (no per-pixel color space conversion).
    DirectRgb,
    /// Direct grayscale component.
    DirectGray,
    /// General color space (ICCBased, CMYK, CalRGB, Lab, Separation, DeviceN, ...).
    Space { space: &'a ColorSpace, n_comps: usize },
}

impl<'a> MeshColorer<'a> {
    fn new(space: &'a ColorSpace, func: Option<&Function>, fmt: &MeshFormat) -> Self {
        if let Some(f) = func {
            let (t0, t1) = (fmt.decode[4], fmt.decode[5]);
            let span = t1 - t0;
            let inv_span = if span.abs() > 1e-12 { 1.0 / span } else { 0.0 };
            MeshColorer::Lut { lut: ColorLut::build(f, space, t0, t1), t0, inv_span }
        } else if matches!(space, ColorSpace::Rgb) {
            MeshColorer::DirectRgb
        } else if matches!(space, ColorSpace::Gray) {
            MeshColorer::DirectGray
        } else {
            MeshColorer::Space { space, n_comps: fmt.n_comps }
        }
    }

    #[inline]
    fn eval(&self, c: &[f64; 8]) -> Option<PremultipliedColorU8> {
        match self {
            MeshColorer::Lut { lut, t0, inv_span } => lut.sample((c[0] - *t0) * *inv_span),
            MeshColorer::DirectRgb => Some(rgb_to_pm([c[0], c[1], c[2]])),
            MeshColorer::DirectGray => Some(rgb_to_pm([c[0]; 3])),
            MeshColorer::Space { space, n_comps } => space.to_rgb(&c[..*n_comps]).map(rgb_to_pm),
        }
    }
}

/// Rasterizes a single Gouraud-shaded triangle in local pixmap coordinates
/// (offset by `(x0, y0)` from device space).
#[allow(clippy::too_many_arguments)]
fn rasterize_triangle(
    pixmap: &mut Pixmap,
    x0: i32,
    y0: i32,
    v0: Vertex,
    v1: Vertex,
    v2: Vertex,
    n_comps: usize,
    colorer: &MeshColorer<'_>,
) {
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let (ax, ay) = (v0.x - x0 as f64, v0.y - y0 as f64);
    let (bx, by) = (v1.x - x0 as f64, v1.y - y0 as f64);
    let (cx, cy) = (v2.x - x0 as f64, v2.y - y0 as f64);

    let area = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if area.abs() < 1e-6 {
        return;
    }
    let inv_area = 1.0 / area;

    let min_x = (ax.min(bx).min(cx).floor() as i32).max(0);
    let max_x = (ax.max(bx).max(cx).ceil() as i32).min(w - 1);
    let min_y = (ay.min(by).min(cy).floor() as i32).max(0);
    let max_y = (ay.max(by).max(cy).ceil() as i32).min(h - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }

    let pixels = pixmap.pixels_mut();
    let stride = w as usize;
    let eps = -1e-5;
    let mut interp = [0.0f64; 8];

    for py in min_y..=max_y {
        let y = py as f64 + 0.5;
        let row = &mut pixels[py as usize * stride..];
        for px in min_x..=max_x {
            let x = px as f64 + 0.5;
            let w0 = ((bx - x) * (cy - y) - (by - y) * (cx - x)) * inv_area;
            if w0 < eps {
                continue;
            }
            let w1 = ((cx - x) * (ay - y) - (cy - y) * (ax - x)) * inv_area;
            if w1 < eps {
                continue;
            }
            let w2 = 1.0 - w0 - w1;
            if w2 < eps {
                continue;
            }
            for (k, slot) in interp.iter_mut().take(n_comps).enumerate() {
                *slot = w0 * v0.c[k] + w1 * v1.c[k] + w2 * v2.c[k];
            }
            if let Some(col) = colorer.eval(&interp) {
                row[px as usize] = col;
            }
        }
    }
}

fn transform_vertex(m: &[f64; 6], v: Vertex) -> Vertex {
    let (x, y) = transform_pt(m, v.x, v.y);
    Vertex { x, y, c: v.c }
}

// ---------------------------------------------------------------------------
// Type 4: Free-form Gouraud triangle mesh (§8.7.4.5.5)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_type4_mesh(
    pixmap: &mut Pixmap,
    x0: i32,
    y0: i32,
    shading: &Object,
    doc: &Document,
    space: &ColorSpace,
    func: Option<&Function>,
    to_device: [f64; 6],
) -> bool {
    let Some(stream) = shading.as_stream() else { return false };
    let Ok(data) = doc.decode_stream(stream) else { return false };
    let Some(fmt) = MeshFormat::parse(doc, &stream.dict, space, func.is_some(), true) else { return false };
    let colorer = MeshColorer::new(space, func, &fmt);
    let mut br = BitReader::new(&data);
    let mut last: Option<[Vertex; 3]> = None;
    let mut count = 0usize;

    while count < MAX_MESH_PRIMITIVES {
        let Some(flag) = br.read(fmt.bp_flag) else { break };
        let Some(v) = fmt.read_vertex(&mut br) else { break };
        br.align_byte();
        let v = transform_vertex(&to_device, v);
        match flag {
            0 => {
                let Some(_) = br.read(fmt.bp_flag) else { break };
                let Some(v1) = fmt.read_vertex(&mut br) else { break };
                br.align_byte();
                let Some(_) = br.read(fmt.bp_flag) else { break };
                let Some(v2) = fmt.read_vertex(&mut br) else { break };
                br.align_byte();
                let tri = [v, transform_vertex(&to_device, v1), transform_vertex(&to_device, v2)];
                rasterize_triangle(pixmap, x0, y0, tri[0], tri[1], tri[2], fmt.n_comps, &colorer);
                last = Some(tri);
                count += 1;
            }
            1 => {
                if let Some([_, vb, vc]) = last {
                    let tri = [vb, vc, v];
                    rasterize_triangle(pixmap, x0, y0, tri[0], tri[1], tri[2], fmt.n_comps, &colorer);
                    last = Some(tri);
                    count += 1;
                }
            }
            2 => {
                if let Some([va, _, vc]) = last {
                    let tri = [va, vc, v];
                    rasterize_triangle(pixmap, x0, y0, tri[0], tri[1], tri[2], fmt.n_comps, &colorer);
                    last = Some(tri);
                    count += 1;
                }
            }
            _ => break,
        }
    }
    count > 0
}

// ---------------------------------------------------------------------------
// Type 5: Lattice-form Gouraud triangle mesh (§8.7.4.5.6)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_type5_mesh(
    pixmap: &mut Pixmap,
    x0: i32,
    y0: i32,
    shading: &Object,
    doc: &Document,
    space: &ColorSpace,
    func: Option<&Function>,
    to_device: [f64; 6],
) -> bool {
    let Some(stream) = shading.as_stream() else { return false };
    let Ok(data) = doc.decode_stream(stream) else { return false };
    let vpr = doc.get_resolved(&stream.dict, b"VerticesPerRow").ok().and_then(|o| o.as_i64()).unwrap_or(0) as usize;
    if vpr < 2 {
        return false;
    }
    let Some(fmt) = MeshFormat::parse(doc, &stream.dict, space, func.is_some(), false) else { return false };
    let colorer = MeshColorer::new(space, func, &fmt);
    let mut br = BitReader::new(&data);
    let mut vertices = Vec::new();
    while vertices.len() < MAX_MESH_PRIMITIVES * 2 {
        let Some(v) = fmt.read_vertex(&mut br) else { break };
        br.align_byte();
        vertices.push(transform_vertex(&to_device, v));
    }
    let rows = vertices.len() / vpr;
    if rows < 2 {
        return false;
    }
    for r in 0..rows - 1 {
        for c in 0..vpr - 1 {
            let v00 = vertices[r * vpr + c];
            let v01 = vertices[r * vpr + c + 1];
            let v10 = vertices[(r + 1) * vpr + c];
            let v11 = vertices[(r + 1) * vpr + c + 1];
            rasterize_triangle(pixmap, x0, y0, v00, v01, v10, fmt.n_comps, &colorer);
            rasterize_triangle(pixmap, x0, y0, v01, v11, v10, fmt.n_comps, &colorer);
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Types 6 & 7: Coons & Tensor-product bicubic Bézier patch meshes (§8.7.4.5.7–8)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_patch_mesh(
    pixmap: &mut Pixmap,
    x0: i32,
    y0: i32,
    shading: &Object,
    doc: &Document,
    space: &ColorSpace,
    func: Option<&Function>,
    to_device: [f64; 6],
    tensor: bool,
) -> bool {
    let Some(stream) = shading.as_stream() else { return false };
    let Ok(data) = doc.decode_stream(stream) else { return false };
    let Some(fmt) = MeshFormat::parse(doc, &stream.dict, space, func.is_some(), true) else { return false };
    let colorer = MeshColorer::new(space, func, &fmt);
    let mut br = BitReader::new(&data);

    let mut prev_b: Option<[[f64; 2]; 12]> = None;
    let mut prev_c: Option<[[f64; 8]; 4]> = None;
    let mut count = 0usize;

    while count < MAX_MESH_PRIMITIVES {
        let Some(flag) = br.read(fmt.bp_flag) else { break };
        let (boundary, interior, colors) = match flag {
            0 => {
                let mut b = [[0.0; 2]; 12];
                for slot in &mut b {
                    let Some(pt) = fmt.read_point(&mut br) else { return count > 0 };
                    *slot = pt;
                }
                let mut intr = [[0.0; 2]; 4];
                if tensor {
                    for slot in &mut intr {
                        let Some(pt) = fmt.read_point(&mut br) else { return count > 0 };
                        *slot = pt;
                    }
                }
                let mut cols = [[0.0; 8]; 4];
                for slot in &mut cols {
                    let Some(col) = fmt.read_color(&mut br) else { return count > 0 };
                    *slot = col;
                }
                (b, intr, cols)
            }
            1..=3 => {
                let (Some(pb), Some(pc)) = (prev_b, prev_c) else { break };
                let mut b = [[0.0; 2]; 12];
                let (s0, s1, s2, s3, c0_i, c1_i) = match flag {
                    1 => (3, 4, 5, 6, 1, 2),
                    2 => (6, 7, 8, 9, 2, 3),
                    _ => (9, 10, 11, 0, 3, 0),
                };
                b[0] = pb[s0];
                b[1] = pb[s1];
                b[2] = pb[s2];
                b[3] = pb[s3];
                for slot in &mut b[4..12] {
                    let Some(pt) = fmt.read_point(&mut br) else { return count > 0 };
                    *slot = pt;
                }
                let mut intr = [[0.0; 2]; 4];
                if tensor {
                    for slot in &mut intr {
                        let Some(pt) = fmt.read_point(&mut br) else { return count > 0 };
                        *slot = pt;
                    }
                }
                let Some(c2) = fmt.read_color(&mut br) else { break };
                let Some(c3) = fmt.read_color(&mut br) else { break };
                (b, intr, [pc[c0_i], pc[c1_i], c2, c3])
            }
            _ => break,
        };
        br.align_byte();

        // Assemble the 4×4 bicubic control point grid `grid[row][col]` where
        // `row` indexes v ∈ [0,1] (0..=3) and `col` indexes u ∈ [0,1] (0..=3).
        let mut grid = [[[0.0; 2]; 4]; 4];
        grid[0][0] = boundary[0];
        grid[1][0] = boundary[1];
        grid[2][0] = boundary[2];
        grid[3][0] = boundary[3];
        grid[3][1] = boundary[4];
        grid[3][2] = boundary[5];
        grid[3][3] = boundary[6];
        grid[2][3] = boundary[7];
        grid[1][3] = boundary[8];
        grid[0][3] = boundary[9];
        grid[0][2] = boundary[10];
        grid[0][1] = boundary[11];

        if tensor {
            // ISO 32000 §8.7.4.5.8 Table 83: p11, p12, p22, p21.
            grid[1][1] = interior[0];
            grid[2][1] = interior[1];
            grid[2][2] = interior[2];
            grid[1][2] = interior[3];
        } else {
            // Coons patch → bicubic tensor-product interior control points.
            let p = &boundary;
            let coons = |a: usize, b1: usize, b2: usize, c1: usize, c2: usize, d1: usize, d2: usize, e: usize| -> [f64; 2] {
                [
                    (-4.0 * p[a][0] + 6.0 * (p[b1][0] + p[b2][0]) - 2.0 * (p[c1][0] + p[c2][0]) + 3.0 * (p[d1][0] + p[d2][0]) - p[e][0]) / 9.0,
                    (-4.0 * p[a][1] + 6.0 * (p[b1][1] + p[b2][1]) - 2.0 * (p[c1][1] + p[c2][1]) + 3.0 * (p[d1][1] + p[d2][1]) - p[e][1]) / 9.0,
                ]
            };
            grid[1][1] = coons(0, 11, 1, 9, 3, 4, 8, 6);
            grid[2][1] = coons(3, 2, 4, 0, 6, 11, 7, 9);
            grid[2][2] = coons(6, 5, 7, 3, 9, 2, 10, 0);
            grid[1][2] = coons(9, 8, 10, 6, 0, 5, 1, 3);
        }

        // Transform all 16 control points to device space once.
        let mut dev_grid = [[[0.0; 2]; 4]; 4];
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for r in 0..4 {
            for c in 0..4 {
                let (x, y) = transform_pt(&to_device, grid[r][c][0], grid[r][c][1]);
                dev_grid[r][c] = [x, y];
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
        let span = (max_x - min_x).max(max_y - min_y);
        let steps = ((span / 4.0).ceil() as usize).clamp(4, 32);

        // Evaluate bicubic Bézier grid and rasterize each micro-quad as 2 triangles.
        let n = steps + 1;
        let mut verts = Vec::with_capacity(n * n);
        for iv in 0..n {
            let v = iv as f64 / steps as f64;
            let bv = bernstein3(v);
            for iu in 0..n {
                let u = iu as f64 / steps as f64;
                let bu = bernstein3(u);
                let (mut x, mut y) = (0.0, 0.0);
                for r in 0..4 {
                    for c in 0..4 {
                        let w = bv[r] * bu[c];
                        x += w * dev_grid[r][c][0];
                        y += w * dev_grid[r][c][1];
                    }
                }
                // Bilinear corner color: c0=(0,0), c1=(0,1), c2=(1,1), c3=(1,0).
                let w00 = (1.0 - u) * (1.0 - v);
                let w01 = (1.0 - u) * v;
                let w11 = u * v;
                let w10 = u * (1.0 - v);
                let mut col = [0.0f64; 8];
                for (k, slot) in col.iter_mut().take(fmt.n_comps).enumerate() {
                    *slot = w00 * colors[0][k] + w01 * colors[1][k] + w11 * colors[2][k] + w10 * colors[3][k];
                }
                verts.push(Vertex { x, y, c: col });
            }
        }

        for iv in 0..steps {
            for iu in 0..steps {
                let a = verts[iv * n + iu];
                let b = verts[iv * n + iu + 1];
                let c = verts[(iv + 1) * n + iu];
                let d = verts[(iv + 1) * n + iu + 1];
                rasterize_triangle(pixmap, x0, y0, a, b, c, fmt.n_comps, &colorer);
                rasterize_triangle(pixmap, x0, y0, b, d, c, fmt.n_comps, &colorer);
            }
        }

        prev_b = Some(boundary);
        prev_c = Some(colors);
        count += 1;
    }
    count > 0
}

#[inline]
fn bernstein3(t: f64) -> [f64; 4] {
    let mt = 1.0 - t;
    [mt * mt * mt, 3.0 * t * mt * mt, 3.0 * t * t * mt, t * t * t]
}

// ---------------------------------------------------------------------------
// Small matrix & dictionary helpers
// ---------------------------------------------------------------------------

fn dict_nums(doc: &Document, dict: &Dictionary, key: &[u8]) -> Vec<f64> {
    doc.get_resolved(dict, key)
        .ok()
        .and_then(|o| o.as_array().map(|a| a.iter().filter_map(|v| doc.resolve(v).ok()?.as_f64()).collect()))
        .unwrap_or_default()
}

fn dict_bools(doc: &Document, dict: &Dictionary, key: &[u8]) -> Vec<bool> {
    doc.get_resolved(dict, key)
        .ok()
        .and_then(|o| o.as_array().map(|a| a.iter().filter_map(|v| doc.resolve(v).ok()?.as_bool()).collect()))
        .unwrap_or_default()
}

#[inline]
fn rgb_to_pm([r, g, b]: [f64; 3]) -> PremultipliedColorU8 {
    let u = |v: f64| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    ColorU8::from_rgba(u(r), u(g), u(b), 255).premultiply()
}

#[inline]
fn transform_pt(m: &[f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn mul(m: &[f64; 6], n: &[f64; 6]) -> [f64; 6] {
    [
        m[0] * n[0] + m[1] * n[2],
        m[0] * n[1] + m[1] * n[3],
        m[2] * n[0] + m[3] * n[2],
        m[2] * n[1] + m[3] * n[3],
        m[4] * n[0] + m[5] * n[2] + n[4],
        m[4] * n[1] + m[5] * n[3] + n[5],
    ]
}

fn invert(m: &[f64; 6]) -> Option<[f64; 6]> {
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-18 || !det.is_finite() {
        return None;
    }
    let inv = 1.0 / det;
    Some([
        m[3] * inv,
        -m[1] * inv,
        -m[2] * inv,
        m[0] * inv,
        (m[2] * m[5] - m[3] * m[4]) * inv,
        (m[1] * m[4] - m[0] * m[5]) * inv,
    ])
}

fn to_ts(m: &[f64; 6]) -> Transform {
    Transform::from_row(m[0] as f32, m[1] as f32, m[2] as f32, m[3] as f32, m[4] as f32, m[5] as f32)
}
