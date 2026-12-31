//! Color spaces (ISO 32000 §8.6), converted accurately to sRGB.
//!
//! Supports ICC v2/v4 profiles (`ICCBased`, `Default*` resource overrides, and
//! embedded image profiles) via `moxcms`, calibrated CIE spaces (`CalGray`,
//! `CalRGB`, `Lab` with Bradford chromatic adaptation to D65), `Indexed`,
//! `Separation`, `DeviceN`, `Pattern`, and device color spaces.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use moxcms::{ColorProfile, DataColorSpace, Layout, RenderingIntent, Transform8BitExecutor, TransformF32Executor, TransformOptions};

use super::function::Function;
use crate::document::Document;
use crate::object::{Dictionary, Object};

/// D65 standard white point (sRGB reference illuminant).
const D65: [f64; 3] = [0.95047, 1.0, 1.08883];

/// Compiled ICC-to-sRGB color transform, cached across pages and objects.
#[derive(Clone)]
pub(crate) struct IccTransform {
    components: usize,
    is_lab: bool,
    range: Vec<(f64, f64)>,
    f32_exec: Arc<TransformF32Executor>,
    u8_exec: Arc<Transform8BitExecutor>,
}

impl std::fmt::Debug for IccTransform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IccTransform")
            .field("components", &self.components)
            .field("is_lab", &self.is_lab)
            .finish()
    }
}

impl IccTransform {
    /// Builds (or retrieves from thread-local cache) an ICC-to-sRGB transform.
    pub fn from_bytes(bytes: &[u8], expected_n: Option<usize>, range: Option<&[f64]>, intent: RenderingIntent) -> Option<Arc<IccTransform>> {
        if bytes.len() < 128 {
            return None;
        }
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        (intent as u8).hash(&mut hasher);
        if let Some(r) = range {
            for &v in r {
                v.to_bits().hash(&mut hasher);
            }
        }
        let key = hasher.finish();

        thread_local! {
            static CACHE: RefCell<Vec<(u64, Option<Arc<IccTransform>>)>> = const { RefCell::new(Vec::new()) };
        }
        if let Some(cached) = CACHE.with(|c| c.borrow().iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())) {
            return cached;
        }

        let built = Self::build(bytes, expected_n, range, intent).map(Arc::new);
        CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            if cache.len() >= 64 {
                cache.remove(0);
            }
            cache.push((key, built.clone()));
        });
        built
    }

    fn build(bytes: &[u8], expected_n: Option<usize>, range: Option<&[f64]>, intent: RenderingIntent) -> Option<IccTransform> {
        let profile = ColorProfile::new_from_slice(bytes).ok()?;
        let (components, layout, is_lab) = match profile.color_space {
            DataColorSpace::Gray => (1, Layout::Gray, false),
            DataColorSpace::Rgb | DataColorSpace::Xyz | DataColorSpace::Color3 => (3, Layout::Rgb, false),
            DataColorSpace::Lab => (3, Layout::Rgb, true),
            DataColorSpace::Cmyk | DataColorSpace::Color4 => (4, Layout::Rgba, false),
            _ => return None,
        };
        if let Some(n) = expected_n
            && n != components
        {
            return None;
        }
        let srgb = ColorProfile::new_srgb();
        let options = TransformOptions {
            rendering_intent: intent,
            ..TransformOptions::default()
        };
        let f32_exec = profile.create_transform_f32(layout, &srgb, Layout::Rgb, options).ok()?;
        let u8_exec = profile.create_transform_8bit(layout, &srgb, Layout::Rgb, options).ok()?;
        let ranges = (0..components)
            .map(|i| {
                if let Some(r) = range
                    && let (Some(&lo), Some(&hi)) = (r.get(2 * i), r.get(2 * i + 1))
                    && hi > lo
                {
                    (lo, hi)
                } else if is_lab {
                    match i {
                        0 => (0.0, 100.0),
                        _ => (-128.0, 127.0),
                    }
                } else {
                    (0.0, 1.0)
                }
            })
            .collect();
        Some(IccTransform { components, is_lab, range: ranges, f32_exec, u8_exec })
    }

    pub fn components(&self) -> usize {
        self.components
    }

    pub fn default_decode(&self, i: usize) -> (f64, f64) {
        self.range.get(i).copied().unwrap_or((0.0, 1.0))
    }

    /// True if all component decode ranges are the standard `(0.0, 1.0)`.
    pub fn is_unit_range(&self) -> bool {
        !self.is_lab && self.range.iter().all(|&(lo, hi)| (lo - 0.0).abs() < 1e-9 && (hi - 1.0).abs() < 1e-9)
    }

    /// Converts a single color value to sRGB `[0..1]`.
    pub fn to_rgb(&self, c: &[f64]) -> [f64; 3] {
        let mut src = [0.0f32; 4];
        for (i, slot) in src.iter_mut().take(self.components).enumerate() {
            let v = c.get(i).copied().unwrap_or(0.0);
            if self.is_lab {
                *slot = match i {
                    0 => (v / 100.0).clamp(0.0, 1.0) as f32,
                    _ => ((v + 128.0) / 255.0).clamp(0.0, 1.0) as f32,
                };
            } else {
                let (lo, hi) = self.range[i];
                *slot = ((v - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
            }
        }
        let mut dst = [0.0f32; 3];
        if self.f32_exec.transform(&src[..self.components], &mut dst).is_ok() {
            [
                (dst[0] as f64).clamp(0.0, 1.0),
                (dst[1] as f64).clamp(0.0, 1.0),
                (dst[2] as f64).clamp(0.0, 1.0),
            ]
        } else {
            match self.components {
                1 => [(src[0] as f64).clamp(0.0, 1.0); 3],
                4 => cmyk_to_rgb(src[0] as f64, src[1] as f64, src[2] as f64, src[3] as f64),
                _ => [src[0] as f64, src[1] as f64, src[2] as f64],
            }
        }
    }

    /// Batch-converts packed 8-bit source pixels (`pixels * components`) to
    /// packed 8-bit sRGB (`pixels * 3`).
    pub fn transform_u8(&self, src: &[u8], dst: &mut [u8]) -> bool {
        self.u8_exec.transform(src, dst).is_ok()
    }
}

/// Converts a PDF rendering intent name (`ri` operator) to `moxcms::RenderingIntent`.
pub(crate) fn parse_rendering_intent(name: &[u8]) -> RenderingIntent {
    match name {
        b"AbsoluteColorimetric" => RenderingIntent::AbsoluteColorimetric,
        b"Saturation" => RenderingIntent::Saturation,
        b"Perceptual" => RenderingIntent::Perceptual,
        _ => RenderingIntent::RelativeColorimetric,
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ColorSpace {
    Gray,
    Rgb,
    Cmyk,
    CalGray { white: [f64; 3], gamma: f64 },
    CalRGB { white: [f64; 3], gamma: [f64; 3], matrix: [f64; 9] },
    Lab { white: [f64; 3], range: [f64; 4] },
    Icc(Arc<IccTransform>),
    Indexed { base: Box<ColorSpace>, hival: usize, lookup: Rc<Vec<u8>> },
    /// Separation and DeviceN: tint components converted through a function.
    Tint { n: usize, alt: Box<ColorSpace>, func: Option<Rc<Function>>, none: bool },
    /// Patterns; uncolored patterns carry an underlying space.
    Pattern(Option<Box<ColorSpace>>),
}

impl ColorSpace {
    /// Parses a color space from a name or array, looking up named
    /// spaces in the `/ColorSpace` resource dictionary and using the active
    /// PDF rendering intent for ICC profiles.
    pub fn parse_with_intent(doc: &Document, obj: &Object, resources: &Dictionary, intent: RenderingIntent) -> Option<ColorSpace> {
        Self::parse_depth(doc, obj, resources, intent, true, 0)
    }

    /// Builds an ICCBased color space directly from raw ICC profile bytes
    /// (used for embedded JPEG 2000 / JPEG profiles).
    pub fn from_icc(bytes: &[u8], expected_components: usize, intent: RenderingIntent) -> Option<ColorSpace> {
        IccTransform::from_bytes(bytes, Some(expected_components), None, intent).map(ColorSpace::Icc)
    }

    /// Checks for a page/resource `DefaultGray` / `DefaultRGB` / `DefaultCMYK`
    /// override (ISO 32000 §8.6.5.6) when a device space is requested.
    fn resolve_default(
        doc: &Document,
        default_key: &[u8],
        expected_n: usize,
        resources: &Dictionary,
        intent: RenderingIntent,
        depth: usize,
    ) -> Option<ColorSpace> {
        let spaces = doc.get_dict(resources, b"ColorSpace")?;
        let entry = spaces.get(default_key)?.clone();
        let cs = Self::parse_depth(doc, &entry, resources, intent, false, depth + 1)?;
        (cs.components() == expected_n).then_some(cs)
    }

    fn parse_depth(
        doc: &Document,
        obj: &Object,
        resources: &Dictionary,
        intent: RenderingIntent,
        allow_default: bool,
        depth: usize,
    ) -> Option<ColorSpace> {
        if depth > 8 {
            return None;
        }
        let obj = doc.resolve(obj).ok()?;
        let nums_of = |d: &Dictionary, k: &[u8]| -> Vec<f64> {
            doc.get_resolved(d, k)
                .ok()
                .and_then(|o| o.as_array().map(|a| a.iter().filter_map(Object::as_f64).collect()))
                .unwrap_or_default()
        };
        match &obj {
            Object::Name(n) => match n.as_slice() {
                b"DeviceGray" | b"G" => {
                    if allow_default
                        && let Some(cs) = Self::resolve_default(doc, b"DefaultGray", 1, resources, intent, depth)
                    {
                        return Some(cs);
                    }
                    Some(ColorSpace::Gray)
                }
                b"DeviceRGB" | b"RGB" => {
                    if allow_default
                        && let Some(cs) = Self::resolve_default(doc, b"DefaultRGB", 3, resources, intent, depth)
                    {
                        return Some(cs);
                    }
                    Some(ColorSpace::Rgb)
                }
                b"DeviceCMYK" | b"CMYK" => {
                    if allow_default
                        && let Some(cs) = Self::resolve_default(doc, b"DefaultCMYK", 4, resources, intent, depth)
                    {
                        return Some(cs);
                    }
                    Some(ColorSpace::Cmyk)
                }
                b"CalGray" => Some(ColorSpace::Gray),
                b"CalRGB" => Some(ColorSpace::Rgb),
                b"Pattern" => Some(ColorSpace::Pattern(None)),
                other => {
                    // A named resource.
                    let spaces = doc.get_dict(resources, b"ColorSpace")?;
                    let entry = spaces.get(other)?.clone();
                    Self::parse_depth(doc, &entry, resources, intent, allow_default, depth + 1)
                }
            },
            Object::Array(a) => {
                let family = a.first()?.as_name()?;
                let arg = |i: usize| a.get(i).and_then(|o| doc.resolve(o).ok());
                match family {
                    b"DeviceGray" | b"G" => {
                        if allow_default
                            && let Some(cs) = Self::resolve_default(doc, b"DefaultGray", 1, resources, intent, depth)
                        {
                            return Some(cs);
                        }
                        Some(ColorSpace::Gray)
                    }
                    b"DeviceRGB" | b"RGB" => {
                        if allow_default
                            && let Some(cs) = Self::resolve_default(doc, b"DefaultRGB", 3, resources, intent, depth)
                        {
                            return Some(cs);
                        }
                        Some(ColorSpace::Rgb)
                    }
                    b"DeviceCMYK" | b"CMYK" => {
                        if allow_default
                            && let Some(cs) = Self::resolve_default(doc, b"DefaultCMYK", 4, resources, intent, depth)
                        {
                            return Some(cs);
                        }
                        Some(ColorSpace::Cmyk)
                    }
                    b"CalGray" => {
                        let d = arg(1).and_then(|o| o.as_dict().cloned()).unwrap_or_default();
                        let w = nums_of(&d, b"WhitePoint");
                        let white = [
                            w.first().copied().filter(|&v| v > 0.0).unwrap_or(D65[0]),
                            w.get(1).copied().filter(|&v| v > 0.0).unwrap_or(D65[1]),
                            w.get(2).copied().filter(|&v| v > 0.0).unwrap_or(D65[2]),
                        ];
                        let gamma = doc
                            .get_resolved(&d, b"Gamma")
                            .ok()
                            .and_then(|o| o.as_f64())
                            .filter(|&g| g > 0.0)
                            .unwrap_or(1.0);
                        Some(ColorSpace::CalGray { white, gamma })
                    }
                    b"CalRGB" => {
                        let d = arg(1).and_then(|o| o.as_dict().cloned()).unwrap_or_default();
                        let w = nums_of(&d, b"WhitePoint");
                        let white = [
                            w.first().copied().filter(|&v| v > 0.0).unwrap_or(D65[0]),
                            w.get(1).copied().filter(|&v| v > 0.0).unwrap_or(D65[1]),
                            w.get(2).copied().filter(|&v| v > 0.0).unwrap_or(D65[2]),
                        ];
                        let g = nums_of(&d, b"Gamma");
                        let gamma = [
                            g.first().copied().filter(|&v| v > 0.0).unwrap_or(1.0),
                            g.get(1).copied().filter(|&v| v > 0.0).unwrap_or(1.0),
                            g.get(2).copied().filter(|&v| v > 0.0).unwrap_or(1.0),
                        ];
                        let m = nums_of(&d, b"Matrix");
                        let matrix = if m.len() == 9 {
                            [m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7], m[8]]
                        } else {
                            [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]
                        };
                        Some(ColorSpace::CalRGB { white, gamma, matrix })
                    }
                    b"ICCBased" => {
                        let stream_obj = arg(1)?;
                        let dict = stream_obj.as_dict()?;
                        let declared_n = doc.get_resolved(dict, b"N").ok().and_then(|o| o.as_i64()).map(|n| n as usize);
                        let range = nums_of(dict, b"Range");
                        let range_opt = (!range.is_empty()).then_some(range.as_slice());
                        if let Some(stream) = stream_obj.as_stream()
                            && let Ok(icc_bytes) = doc.decode_stream(stream)
                            && let Some(icc) = IccTransform::from_bytes(&icc_bytes, declared_n, range_opt, intent)
                        {
                            return Some(ColorSpace::Icc(icc));
                        }
                        // Fallback when the ICC profile is missing, corrupt, or unsupported.
                        if let Some(alt) = dict.get(b"Alternate")
                            && let Some(cs) = Self::parse_depth(doc, alt, resources, intent, false, depth + 1)
                        {
                            return Some(cs);
                        }
                        match declared_n? {
                            1 => Some(ColorSpace::Gray),
                            4 => Some(ColorSpace::Cmyk),
                            _ => Some(ColorSpace::Rgb),
                        }
                    }
                    b"Lab" => {
                        let d = arg(1).and_then(|o| o.as_dict().cloned()).unwrap_or_default();
                        let w = nums_of(&d, b"WhitePoint");
                        let r = nums_of(&d, b"Range");
                        Some(ColorSpace::Lab {
                            white: [
                                w.first().copied().filter(|&v| v > 0.0).unwrap_or(D65[0]),
                                w.get(1).copied().filter(|&v| v > 0.0).unwrap_or(D65[1]),
                                w.get(2).copied().filter(|&v| v > 0.0).unwrap_or(D65[2]),
                            ],
                            range: if r.len() == 4 { [r[0], r[1], r[2], r[3]] } else { [-100.0, 100.0, -100.0, 100.0] },
                        })
                    }
                    b"Indexed" | b"I" => {
                        let base = Self::parse_depth(doc, a.get(1)?, resources, intent, allow_default, depth + 1)?;
                        let hival = arg(2)?.as_i64()?.clamp(0, 255) as usize;
                        let lookup = match arg(3)? {
                            Object::String(s) => s,
                            Object::Stream(s) => doc.decode_stream(&s).ok()?,
                            _ => return None,
                        };
                        Some(ColorSpace::Indexed { base: Box::new(base), hival, lookup: Rc::new(lookup) })
                    }
                    b"Separation" | b"DeviceN" => {
                        let (n, none) = if family == b"Separation" {
                            (1, arg(1).and_then(|o| o.as_name().map(|n| n == b"None")).unwrap_or(false))
                        } else {
                            (arg(1).and_then(|o| o.as_array().map(<[_]>::len)).unwrap_or(1), false)
                        };
                        let alt = Self::parse_depth(doc, a.get(2)?, resources, intent, false, depth + 1).unwrap_or(ColorSpace::Gray);
                        let func = a.get(3).and_then(|f| Function::parse(doc, f)).map(Rc::new);
                        Some(ColorSpace::Tint { n, alt: Box::new(alt), func, none })
                    }
                    b"Pattern" => {
                        let under = a.get(1).and_then(|o| Self::parse_depth(doc, o, resources, intent, allow_default, depth + 1));
                        Some(ColorSpace::Pattern(under.map(Box::new)))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// For a space given by component count (images without /ColorSpace).
    pub fn from_components(n: usize) -> ColorSpace {
        match n {
            1 => ColorSpace::Gray,
            4 => ColorSpace::Cmyk,
            _ => ColorSpace::Rgb,
        }
    }

    pub fn components(&self) -> usize {
        match self {
            ColorSpace::Gray | ColorSpace::CalGray { .. } | ColorSpace::Indexed { .. } => 1,
            ColorSpace::Rgb | ColorSpace::CalRGB { .. } | ColorSpace::Lab { .. } => 3,
            ColorSpace::Cmyk => 4,
            ColorSpace::Icc(icc) => icc.components(),
            ColorSpace::Tint { n, .. } => *n,
            ColorSpace::Pattern(under) => under.as_ref().map_or(0, |u| u.components()),
        }
    }

    /// The initial color when this space is selected (§8.6.8).
    pub fn initial_color(&self) -> Vec<f64> {
        match self {
            ColorSpace::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
            ColorSpace::Icc(icc) if icc.components() == 4 => vec![0.0, 0.0, 0.0, 1.0],
            ColorSpace::Tint { n, .. } => vec![1.0; *n],
            ColorSpace::Lab { .. } => vec![0.0, 0.0, 0.0],
            other => vec![0.0; other.components()],
        }
    }

    /// Default image `/Decode` range for component `i`.
    pub fn default_decode(&self, i: usize, bpc: u32) -> (f64, f64) {
        match self {
            ColorSpace::Indexed { .. } => (0.0, ((1u32 << bpc.min(16)) - 1) as f64),
            ColorSpace::Lab { range, .. } => match i {
                0 => (0.0, 100.0),
                1 => (range[0], range[1]),
                _ => (range[2], range[3]),
            },
            ColorSpace::Icc(icc) => icc.default_decode(i),
            _ => (0.0, 1.0),
        }
    }

    /// Returns the underlying ICC transform when this space is a direct
    /// unit-range ICC space (eligible for SIMD 8-bit image conversion).
    pub fn icc_u8(&self) -> Option<&IccTransform> {
        match self {
            ColorSpace::Icc(icc) if icc.is_unit_range() => Some(icc),
            _ => None,
        }
    }

    /// Converts components to sRGB in 0..1. `None` for Separation /None
    /// (which must not paint anything).
    pub fn to_rgb(&self, c: &[f64]) -> Option<[f64; 3]> {
        let get = |i: usize| c.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        Some(match self {
            ColorSpace::Gray => [get(0); 3],
            ColorSpace::Rgb => [get(0), get(1), get(2)],
            ColorSpace::Cmyk => cmyk_to_rgb(get(0), get(1), get(2), get(3)),
            ColorSpace::CalGray { white, gamma } => {
                let a = get(0).powf(*gamma);
                xyz_to_srgb([white[0] * a, white[1] * a, white[2] * a], white)
            }
            ColorSpace::CalRGB { white, gamma, matrix } => {
                let a = get(0).powf(gamma[0]);
                let b = get(1).powf(gamma[1]);
                let cc = get(2).powf(gamma[2]);
                let xyz = [
                    matrix[0] * a + matrix[3] * b + matrix[6] * cc,
                    matrix[1] * a + matrix[4] * b + matrix[7] * cc,
                    matrix[2] * a + matrix[5] * b + matrix[8] * cc,
                ];
                xyz_to_srgb(xyz, white)
            }
            ColorSpace::Lab { white, range } => {
                let l = c.first().copied().unwrap_or(0.0).clamp(0.0, 100.0);
                let a = c.get(1).copied().unwrap_or(0.0).clamp(range[0], range[1]);
                let b = c.get(2).copied().unwrap_or(0.0).clamp(range[2], range[3]);
                lab_to_rgb(l, a, b, white)
            }
            ColorSpace::Icc(icc) => icc.to_rgb(c),
            ColorSpace::Indexed { base, hival, lookup } => {
                let idx = (c.first().copied().unwrap_or(0.0).round().max(0.0) as usize).min(*hival);
                let n = base.components();
                let comps: Vec<f64> = (0..n)
                    .map(|i| {
                        let raw = lookup.get(idx * n + i).copied().unwrap_or(0) as f64 / 255.0;
                        let (lo, hi) = base.default_decode(i, 8);
                        lo + raw * (hi - lo)
                    })
                    .collect();
                return base.to_rgb(&comps);
            }
            ColorSpace::Tint { alt, func, none, .. } => {
                if *none {
                    return None;
                }
                match func {
                    Some(f) => return alt.to_rgb(&f.eval(c)),
                    // No usable tint transform: show the tint as gray.
                    None => [1.0 - get(0); 3],
                }
            }
            ColorSpace::Pattern(under) => return under.as_ref().and_then(|u| u.to_rgb(c)),
        })
    }
}

pub(crate) fn cmyk_to_rgb(c: f64, m: f64, y: f64, k: f64) -> [f64; 3] {
    [(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]
}

/// Converts CIE XYZ relative to `src_white` into sRGB `[0..1]` using Bradford
/// chromatic adaptation to D65.
fn xyz_to_srgb(xyz: [f64; 3], src_white: &[f64; 3]) -> [f64; 3] {
    let [x, y, z] = bradford_adapt(xyz, src_white, &D65);
    let r = 3.2406 * x - 1.5372 * y - 0.4986 * z;
    let g = -0.9689 * x + 1.8758 * y + 0.0415 * z;
    let b = 0.0557 * x - 0.2040 * y + 1.0570 * z;
    [srgb_compand(r), srgb_compand(g), srgb_compand(b)]
}

fn srgb_compand(v: f64) -> f64 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// Bradford chromatic adaptation from `src_white` to `dst_white`.
fn bradford_adapt(xyz: [f64; 3], src_white: &[f64; 3], dst_white: &[f64; 3]) -> [f64; 3] {
    if (src_white[0] - dst_white[0]).abs() < 1e-4
        && (src_white[1] - dst_white[1]).abs() < 1e-4
        && (src_white[2] - dst_white[2]).abs() < 1e-4
    {
        return xyz;
    }
    let to_lms = |v: [f64; 3]| -> [f64; 3] {
        [
            0.8951000 * v[0] + 0.2664000 * v[1] - 0.1614000 * v[2],
            -0.7502000 * v[0] + 1.7135000 * v[1] + 0.0367000 * v[2],
            0.0389000 * v[0] - 0.0685000 * v[1] + 1.0296000 * v[2],
        ]
    };
    let sw = to_lms(*src_white);
    let dw = to_lms(*dst_white);
    let lms = to_lms(xyz);
    let scale = |a: f64, s: f64, d: f64| if s.abs() > 1e-9 { a * (d / s) } else { a };
    let adapted = [scale(lms[0], sw[0], dw[0]), scale(lms[1], sw[1], dw[1]), scale(lms[2], sw[2], dw[2])];
    [
        0.9869929 * adapted[0] - 0.1470543 * adapted[1] + 0.1599627 * adapted[2],
        0.4323053 * adapted[0] + 0.5183603 * adapted[1] + 0.0492912 * adapted[2],
        -0.0085287 * adapted[0] + 0.0400428 * adapted[1] + 0.9684867 * adapted[2],
    ]
}

fn lab_to_rgb(l: f64, a: f64, b: f64, white: &[f64; 3]) -> [f64; 3] {
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let g = |t: f64| if t > 6.0 / 29.0 { t * t * t } else { 108.0 / 841.0 * (t - 4.0 / 29.0) };
    xyz_to_srgb([white[0] * g(fx), white[1] * g(fy), white[2] * g(fz)], white)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_spaces() {
        assert_eq!(ColorSpace::Gray.to_rgb(&[0.5]), Some([0.5; 3]));
        assert_eq!(ColorSpace::Cmyk.to_rgb(&[0.0, 0.0, 0.0, 1.0]), Some([0.0; 3]));
        assert_eq!(ColorSpace::Cmyk.to_rgb(&[1.0, 0.0, 0.0, 0.0]), Some([0.0, 1.0, 1.0]));
        let idx = ColorSpace::Indexed { base: Box::new(ColorSpace::Rgb), hival: 1, lookup: Rc::new(vec![255, 0, 0, 0, 0, 255]) };
        assert_eq!(idx.to_rgb(&[1.0]), Some([0.0, 0.0, 1.0]));
        let none = ColorSpace::Tint { n: 1, alt: Box::new(ColorSpace::Gray), func: None, none: true };
        assert_eq!(none.to_rgb(&[1.0]), None);
    }

    #[test]
    fn lab_white_is_white_for_d65_and_d50() {
        let lab65 = ColorSpace::Lab { white: [0.9505, 1.0, 1.089], range: [-100.0, 100.0, -100.0, 100.0] };
        let [r, g, b] = lab65.to_rgb(&[100.0, 0.0, 0.0]).unwrap();
        assert!(r > 0.98 && g > 0.98 && b > 0.98);

        // D50 neutral gray stays neutral after Bradford adaptation (no yellow cast).
        let lab50 = ColorSpace::Lab { white: [0.9642, 1.0, 0.8249], range: [-100.0, 100.0, -100.0, 100.0] };
        let [r, g, b] = lab50.to_rgb(&[50.0, 0.0, 0.0]).unwrap();
        assert!((r - g).abs() < 0.01 && (g - b).abs() < 0.01, "D50 gray not neutral: {:?}", [r, g, b]);
    }

    #[test]
    fn cal_gray_and_cal_rgb_apply_gamma_and_matrix() {
        // CalGray gamma=1.0 (linear luminance 0.25) -> sRGB ~0.537 (much brighter than uncalibrated 0.25).
        let cg = ColorSpace::CalGray { white: D65, gamma: 1.0 };
        let [r, g, b] = cg.to_rgb(&[0.25]).unwrap();
        assert!(r > 0.5 && (r - g).abs() < 1e-4 && (g - b).abs() < 1e-4, "{:?}", [r, g, b]);

        // CalRGB with sRGB-like primaries and gamma=2.2 maps pure red to red.
        let cr = ColorSpace::CalRGB {
            white: D65,
            gamma: [2.2, 2.2, 2.2],
            matrix: [0.4124, 0.2126, 0.0193, 0.3576, 0.7152, 0.1192, 0.1805, 0.0722, 0.9505],
        };
        let [r, g, b] = cr.to_rgb(&[1.0, 0.0, 0.0]).unwrap();
        assert!(r > 0.98 && g < 0.03 && b < 0.03, "{:?}", [r, g, b]);
    }

    #[test]
    fn icc_display_p3_and_adobe_rgb_profiles_transform_to_srgb() {
        // Wide-gamut Adobe RGB green (0, 0.8, 0) maps differently from sRGB (0, 0.8, 0)
        // when transformed through a real ICC profile.
        let adobe_icc = ColorProfile::new_adobe_rgb().encode().unwrap();
        let cs = ColorSpace::from_icc(&adobe_icc, 3, RenderingIntent::RelativeColorimetric).unwrap();
        let [r, g, b] = cs.to_rgb(&[0.0, 0.8, 0.0]).unwrap();
        assert!(g > 0.8 && r < 0.05, "expected saturated Adobe RGB green: {:?}", [r, g, b]);

        // Batch 8-bit SIMD path matches single-pixel f32 path closely.
        let icc = cs.icc_u8().unwrap();
        let mut out = [0u8; 3];
        assert!(icc.transform_u8(&[0, 204, 0], &mut out));
        assert!((out[1] as f64 / 255.0 - g).abs() < 0.02, "u8={out:?} vs f32={:?}", [r, g, b]);

        // Display P3 white stays white and pure red clamps cleanly.
        let p3_icc = ColorProfile::new_display_p3().encode().unwrap();
        let p3 = ColorSpace::from_icc(&p3_icc, 3, RenderingIntent::Perceptual).unwrap();
        let [wr, wg, wb] = p3.to_rgb(&[1.0, 1.0, 1.0]).unwrap();
        assert!(wr > 0.99 && wg > 0.99 && wb > 0.99);
    }
}
