//! Shrinking and re-encoding PDF images with a user-chosen quality preset
//! (or custom target DPI + JPEG quality).
//!
//! Safety guarantees:
//! - Never touches `/ImageMask true` stencil masks, 1-bit bi-level scans
//!   (CCITT / JBIG2), chroma-key `/Mask` arrays, soft-mask (`/SMask`) streams,
//!   palette (`Indexed`) images, `Separation`/`DeviceN`/`Lab` images, or images
//!   with non-default `/Decode` arrays.
//! - Measures each image's maximum drawn size in points across every page and
//!   Form XObject so downsampling targets the real on-page DPI and never
//!   upscales an image.
//! - Preserves the original `/ColorSpace` (including `ICCBased` and `CalRGB`),
//!   `/SMask`, `/Intent`, and `/Interpolate`.
//! - Only replaces an image when the shrunk stream is strictly smaller than the
//!   best lossless encoding (so sharp flat-color diagrams that Flate-compress
//!   better than JPEG stay crisp and lossless).

use std::collections::{HashMap, HashSet};

use crate::document::Document;
use crate::edit::content::{IDENTITY, Matrix, mul, parse_ops};
use crate::object::{Dictionary, Object, Stream};

use super::jpeg;

/// Refuse to decode absurdly huge images that would consume gigabytes of RAM.
const MAX_PIXELS: u64 = 64_000_000;
/// Don't shrink tiny icons, bullets, or 1-pixel shading strips.
const MIN_PIXELS: u64 = 4_096;

/// How images are compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageQuality {
    /// Keep every image pixel-for-pixel identical (lossless).
    #[default]
    Lossless,
    /// Print-ready: cap resolution at 300 DPI (fallback max edge 2400 px), JPEG quality 88.
    High,
    /// Balanced for reading and sharing: cap at 150 DPI (fallback max edge 1600 px), JPEG quality 75.
    Medium,
    /// Smallest file for email and web: cap at 96 DPI (fallback max edge 1200 px), JPEG quality 58.
    Low,
    /// Custom target DPI (`0` keeps original pixel dimensions) and JPEG quality (`1`–`100`).
    Custom { max_dpi: u16, jpeg_quality: u8 },
}

impl ImageQuality {
    pub fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lossless" | "none" | "original" => Some(ImageQuality::Lossless),
            "high" | "print" => Some(ImageQuality::High),
            "medium" | "balanced" | "ebook" | "reading" => Some(ImageQuality::Medium),
            "low" | "small" | "screen" | "web" | "email" => Some(ImageQuality::Low),
            _ => None,
        }
    }

    pub fn is_lossless(self) -> bool {
        matches!(self, ImageQuality::Lossless)
    }

    /// Target maximum DPI on the page (`None` for lossless or `max_dpi == 0`).
    pub fn max_dpi(self) -> Option<f64> {
        match self {
            ImageQuality::Lossless => None,
            ImageQuality::High => Some(300.0),
            ImageQuality::Medium => Some(150.0),
            ImageQuality::Low => Some(96.0),
            ImageQuality::Custom { max_dpi, .. } => (max_dpi > 0).then_some(max_dpi as f64),
        }
    }

    /// Fallback max pixel edge used only if an image's drawn size wasn't found in content streams.
    pub fn fallback_max_edge(self) -> Option<u32> {
        match self {
            ImageQuality::Lossless => None,
            ImageQuality::High => Some(2400),
            ImageQuality::Medium => Some(1600),
            ImageQuality::Low => Some(1200),
            ImageQuality::Custom { max_dpi, .. } => {
                if max_dpi == 0 {
                    None
                } else {
                    // Equivalent to an 8-inch image at `max_dpi`.
                    Some((max_dpi as u32 * 8).clamp(400, 4800))
                }
            }
        }
    }

    /// JPEG quality (`1`–`100`), or `None` for lossless.
    pub fn jpeg_quality(self) -> Option<u8> {
        match self {
            ImageQuality::Lossless => None,
            ImageQuality::High => Some(88),
            ImageQuality::Medium => Some(75),
            ImageQuality::Low => Some(58),
            ImageQuality::Custom { jpeg_quality, .. } => Some(jpeg_quality.clamp(1, 100)),
        }
    }
}

/// Precomputed per-image metadata gathered on the main thread before parallel
/// recompression: each image's maximum drawn size on any page, plus the set of
/// object numbers used as soft masks (`/SMask`) or explicit image masks (`/Mask`).
pub(crate) struct ImagePlacements {
    /// Object number → maximum drawn `(width_pt, height_pt)` across all pages/forms.
    pub drawn_pts: HashMap<u32, (f64, f64)>,
    /// Object numbers referenced as `/SMask` or `/Mask` (never lossy-JPEG encoded).
    pub mask_objects: HashSet<u32>,
}

/// Walks every page (and referenced Form XObjects) to measure the maximum drawn
/// size in PDF points of every image XObject.
pub(crate) fn collect_image_placements(doc: &Document, objects: &super::Objects) -> ImagePlacements {
    let mut mask_objects = HashSet::new();
    for (_, obj) in objects.values() {
        if let Object::Stream(s) = obj
            && s.dict.get(b"Subtype").and_then(Object::as_name) == Some(b"Image")
        {
            for key in [&b"SMask"[..], b"Mask"] {
                if let Some(r) = s.dict.get(key).and_then(Object::as_reference) {
                    mask_objects.insert(r.num);
                }
            }
        }
    }

    let mut drawn_pts: HashMap<u32, (f64, f64)> = HashMap::new();
    let Ok(pages) = doc.pages() else {
        return ImagePlacements { drawn_pts, mask_objects };
    };
    for page in &pages {
        let Ok(content) = doc.page_content(page) else { continue };
        let resources = doc
            .get_resolved(&page.dict, b"Resources")
            .ok()
            .and_then(|o| match o {
                Object::Dictionary(d) => Some(d),
                _ => None,
            })
            .unwrap_or_default();
        let mut visited_forms = HashSet::new();
        walk_content(doc, &content, &resources, IDENTITY, &mut visited_forms, &mut drawn_pts);
    }

    ImagePlacements { drawn_pts, mask_objects }
}

fn walk_content(
    doc: &Document,
    content: &[u8],
    resources: &Dictionary,
    initial_ctm: Matrix,
    visited_forms: &mut HashSet<u32>,
    drawn_pts: &mut HashMap<u32, (f64, f64)>,
) {
    let xobjects = doc
        .get_resolved(resources, b"XObject")
        .ok()
        .and_then(|o| match o {
            Object::Dictionary(d) => Some(d),
            _ => None,
        });

    let mut ctm = initial_ctm;
    let mut stack: Vec<Matrix> = Vec::new();
    for op in parse_ops(content) {
        match op.operator.as_slice() {
            b"q" => {
                if stack.len() < 64 {
                    stack.push(ctm);
                }
            }
            b"Q" => {
                if let Some(prev) = stack.pop() {
                    ctm = prev;
                }
            }
            b"cm" if op.operands.len() == 6 => {
                let mut m = [0.0f64; 6];
                let mut ok = true;
                for (i, o) in op.operands.iter().enumerate() {
                    if let Some(v) = o.as_f64() {
                        m[i] = v;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    ctm = mul(&m, &ctm);
                }
            }
            b"Do" if op.operands.len() == 1 => {
                let Some(name) = op.operands[0].as_name() else { continue };
                let Some(xobjs) = &xobjects else { continue };
                let Some(val) = xobjs.get(name) else { continue };
                let Some(r) = val.as_reference() else { continue };
                let Ok(Object::Stream(stream)) = doc.get_object(r) else { continue };
                match stream.dict.get(b"Subtype").and_then(Object::as_name) {
                    Some(b"Image") => {
                        let w_pt = ctm[0].hypot(ctm[1]);
                        let h_pt = ctm[2].hypot(ctm[3]);
                        if w_pt > 0.5 && h_pt > 0.5 {
                            drawn_pts
                                .entry(r.num)
                                .and_modify(|(mw, mh)| {
                                    *mw = mw.max(w_pt);
                                    *mh = mh.max(h_pt);
                                })
                                .or_insert((w_pt, h_pt));
                        }
                    }
                    Some(b"Form") => {
                        if visited_forms.len() < 128 && visited_forms.insert(r.num) {
                            let form_mat = doc
                                .get_resolved(&stream.dict, b"Matrix")
                                .ok()
                                .and_then(|o| match o {
                                    Object::Array(a) if a.len() == 6 => Some([
                                        a[0].as_f64()?,
                                        a[1].as_f64()?,
                                        a[2].as_f64()?,
                                        a[3].as_f64()?,
                                        a[4].as_f64()?,
                                        a[5].as_f64()?,
                                    ]),
                                    _ => None,
                                })
                                .unwrap_or(IDENTITY);
                            let form_ctm = mul(&form_mat, &ctm);
                            let form_res = doc
                                .get_resolved(&stream.dict, b"Resources")
                                .ok()
                                .and_then(|o| match o {
                                    Object::Dictionary(d) => Some(d),
                                    _ => None,
                                })
                                .unwrap_or_else(|| resources.clone());
                            if let Ok(form_bytes) = doc.decode_stream(&stream) {
                                walk_content(doc, &form_bytes, &form_res, form_ctm, visited_forms, drawn_pts);
                            }
                            visited_forms.remove(&r.num);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Information resolved on the main thread needed to safely shrink an image
/// stream in a worker thread.
#[derive(Clone, Debug)]
pub(crate) struct ShrinkInfo {
    pub width: u32,
    pub height: u32,
    /// Number of color channels (`1` = Gray, `3` = RGB).
    pub channels: u8,
    /// Maximum drawn `(width_pt, height_pt)` across all pages/forms, if found.
    pub drawn_pts: Option<(f64, f64)>,
}

/// Checks whether an image stream dictionary is safe to shrink/re-encode lossily.
pub(crate) fn prepare_shrink(
    doc: &Document,
    num: u32,
    dict: &Dictionary,
    placements: &ImagePlacements,
) -> Option<ShrinkInfo> {
    if dict.get(b"Subtype").and_then(Object::as_name) != Some(b"Image") {
        return None;
    }
    // Never lossy-encode soft masks, stencil masks, or chroma-key masked images.
    if placements.mask_objects.contains(&num) {
        return None;
    }
    if doc.get_resolved(dict, b"ImageMask").ok().and_then(|o| o.as_bool()).unwrap_or(false) {
        return None;
    }
    if dict.contains(b"Mask") {
        return None;
    }
    // Non-default `/Decode` arrays (e.g. inverted channels or custom ranges) are left lossless.
    if let Ok(Object::Array(dec)) = doc.get_resolved(dict, b"Decode")
        && !is_default_decode(&dec)
    {
        return None;
    }

    let width = doc.get_resolved(dict, b"Width").ok()?.as_i64()?;
    let height = doc.get_resolved(dict, b"Height").ok()?.as_i64()?;
    if width <= 0 || height <= 0 {
        return None;
    }
    let (w, h) = (width as u32, height as u32);
    let pixels = (w as u64) * (h as u64);
    if !(MIN_PIXELS..=MAX_PIXELS).contains(&pixels) {
        return None;
    }

    let bpc = doc.get_resolved(dict, b"BitsPerComponent").ok().and_then(|o| o.as_i64()).unwrap_or(8);
    if bpc != 8 {
        // Leave 1-bit bi-level scans, 2/4-bit graphics, and 16-bit images lossless.
        return None;
    }

    // Only shrink well-defined Grayscale (1-ch) and RGB (3-ch) color spaces
    // (including ICCBased 1/3-ch and CalGray/CalRGB — the original `/ColorSpace`
    // entry is preserved on the output image).
    let channels = shrinkable_channels(doc, dict.get(b"ColorSpace")?)?;

    Some(ShrinkInfo {
        width: w,
        height: h,
        channels,
        drawn_pts: placements.drawn_pts.get(&num).copied(),
    })
}

fn is_default_decode(arr: &[Object]) -> bool {
    if !arr.len().is_multiple_of(2) {
        return false;
    }
    arr.chunks_exact(2).all(|pair| {
        pair[0].as_f64().is_some_and(|v| (v - 0.0).abs() < 1e-4)
            && pair[1].as_f64().is_some_and(|v| (v - 1.0).abs() < 1e-4)
    })
}

fn shrinkable_channels(doc: &Document, cs: &Object) -> Option<u8> {
    match doc.resolve(cs).ok()? {
        Object::Name(n) => match n.as_slice() {
            b"DeviceGray" | b"G" | b"CalGray" => Some(1),
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(3),
            _ => None,
        },
        Object::Array(a) => match a.first().and_then(Object::as_name)? {
            b"CalGray" => Some(1),
            b"CalRGB" => Some(3),
            b"ICCBased" => match doc.resolve(a.get(1)?).ok()? {
                Object::Stream(s) => match doc.get_resolved(&s.dict, b"N").ok()?.as_i64()? {
                    1 => Some(1),
                    3 => Some(3),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// Computes target `(new_w, new_h)` for an image of `(width, height)` given
/// its optional drawn size in points and `quality`. Never upscales; avoids
/// pointless tiny (< 10%) resizes.
pub(crate) fn target_dimensions(
    width: u32,
    height: u32,
    drawn_pts: Option<(f64, f64)>,
    quality: ImageQuality,
) -> (u32, u32) {
    let scale = if let (Some(max_dpi), Some((w_pt, h_pt))) = (quality.max_dpi(), drawn_pts) {
        let target_w = (w_pt / 72.0) * max_dpi;
        let target_h = (h_pt / 72.0) * max_dpi;
        // Pick the larger axis ratio so neither axis drops below `max_dpi`
        // (handles slightly non-uniform aspect ratios cleanly).
        (target_w / width as f64).max(target_h / height as f64)
    } else if let Some(max_edge) = quality.fallback_max_edge() {
        let longest = width.max(height) as f64;
        max_edge as f64 / longest
    } else {
        1.0
    };

    if scale >= 0.90 || !scale.is_finite() || scale <= 0.0 {
        return (width, height);
    }
    let nw = ((width as f64 * scale).round() as u32).clamp(16, width);
    let nh = ((height as f64 * scale).round() as u32).clamp(16, height);
    (nw, nh)
}

/// Attempts to shrink and/or re-encode an image stream according to `quality`.
/// Returns a replacement [`Stream`] only if decoding and encoding succeed.
/// The caller still compares byte size against the best lossless candidate!
pub(crate) fn shrink_stream(
    base_dict: &Dictionary,
    info: &ShrinkInfo,
    decoded_data: &[u8],
    remaining_filter: Option<&[u8]>,
    quality: ImageQuality,
    best_effort: bool,
    deflate_fn: &mut impl FnMut(&[u8]) -> Vec<u8>,
) -> Option<Stream> {
    let jpeg_q = quality.jpeg_quality()?;
    let (pixels, src_w, src_h, channels) = decode_pixels(info, decoded_data, remaining_filter)?;
    let (dst_w, dst_h) = target_dimensions(src_w, src_h, info.drawn_pts, quality);
    let resized = dst_w < src_w || dst_h < src_h;

    let final_pixels = if resized {
        downsample(&pixels, src_w as usize, src_h as usize, dst_w as usize, dst_h as usize, channels as usize)
    } else {
        pixels
    };

    let mut best_stream: Option<Stream> = None;
    let mut consider = |raw: Vec<u8>, filter: &[u8], parms: Option<Object>| {
        if best_stream.as_ref().is_none_or(|b| raw.len() < b.raw.len()) {
            let mut d = base_dict.clone();
            d.set(b"Width".to_vec(), Object::Integer(dst_w as i64));
            d.set(b"Height".to_vec(), Object::Integer(dst_h as i64));
            d.set(b"BitsPerComponent".to_vec(), Object::Integer(8));
            d.set(b"Filter".to_vec(), Object::Name(filter.to_vec()));
            if let Some(p) = parms {
                d.set(b"DecodeParms".to_vec(), p);
            } else {
                d.remove(b"DecodeParms");
            }
            best_stream = Some(Stream { dict: d, raw: raw.into() });
        }
    };

    // Candidate 1: MozJPEG re-encoding at the requested quality.
    if let Some(jpg) = jpeg::encode_with_profile(&final_pixels, dst_w, dst_h, channels, jpeg_q, best_effort) {
        consider(jpg, b"DCTDecode", None);
    }

    // Candidate 2: If we downsampled a flat-color diagram or screenshot, PNG-predicted
    // Flate on the smaller pixels can beat JPEG in both size AND sharpness!
    if resized {
        let flate = deflate_fn(&final_pixels);
        consider(flate, b"FlateDecode", None);
        if let Some((pred, parms)) = super::png_predict((channels as usize, 8, dst_w as usize, dst_h as usize), &final_pixels) {
            let flate_pred = deflate_fn(&pred);
            consider(flate_pred, b"FlateDecode", Some(parms));
        }
    }

    best_stream
}

fn decode_pixels(
    info: &ShrinkInfo,
    data: &[u8],
    remaining_filter: Option<&[u8]>,
) -> Option<(Vec<u8>, u32, u32, u8)> {
    match remaining_filter {
        None => {
            let expected = (info.width as usize) * (info.height as usize) * (info.channels as usize);
            if data.len() < expected {
                return None;
            }
            Some((data[..expected].to_vec(), info.width, info.height, info.channels))
        }
        Some(b"DCTDecode") | Some(b"DCT") => {
            let mut dec = crate::jpeg::Decoder::new(data);
            let px = dec.decode().ok()?;
            let jinfo = dec.info()?;
            let ch = match jinfo.pixel_format {
                crate::jpeg::PixelFormat::L8 => 1u8,
                crate::jpeg::PixelFormat::RGB24 => 3u8,
                _ => return None,
            };
            if ch != info.channels {
                return None;
            }
            let expected = (jinfo.width as usize) * (jinfo.height as usize) * (ch as usize);
            if px.len() != expected {
                return None;
            }
            Some((px, jinfo.width as u32, jinfo.height as u32, ch))
        }
        #[cfg(feature = "render")]
        Some(b"JPXDecode") => decode_jpx(info, data),
        _ => None,
    }
}

#[cfg(feature = "render")]
fn decode_jpx(info: &ShrinkInfo, data: &[u8]) -> Option<(Vec<u8>, u32, u32, u8)> {
    use hayro_jpeg2000::{DecodeSettings, DecoderContext, Image};
    let settings = DecodeSettings {
        resolve_palette_indices: true,
        strict: false,
        target_resolution: None,
    };
    let image = Image::new(data, &settings).ok()?;
    if image.has_alpha() {
        return None;
    }
    let (w, h) = (image.width(), image.height());
    if (w as u64) * (h as u64) > MAX_PIXELS {
        return None;
    }
    let mut ctx = DecoderContext::default();
    let decoded = image.decode(&mut ctx).ok()?;
    let comps = decoded.components();
    if comps.len() != info.channels as usize {
        return None;
    }
    let npix = (w as usize) * (h as usize);
    if comps.iter().any(|c| c.samples().len() != npix) {
        return None;
    }
    let ch = info.channels as usize;
    let mut out = vec![0u8; npix * ch];
    for (ci, comp) in comps.iter().enumerate() {
        let bits = comp.bit_depth().max(1);
        let max_val = ((1u32 << bits) - 1) as f32;
        for (i, &v) in comp.samples().iter().enumerate() {
            let scaled = (v / max_val).clamp(0.0, 1.0);
            out[i * ch + ci] = (scaled * 255.0).round() as u8;
        }
    }
    Some((out, w, h, info.channels))
}

/// High-quality image downsampler:
/// - Exact **area-averaging box filter** (2-pass separable horizontal then vertical)
///   which properly integrates every source pixel contributing to each output pixel,
///   eliminating moiré and aliasing on photos and scanned pages.
pub(crate) fn downsample(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    ch: usize,
) -> Vec<u8> {
    if dst_w == src_w && dst_h == src_h {
        return src.to_vec();
    }
    // Pass 1: horizontal resample `src_w x src_h` -> `dst_w x src_h` (f32 intermediate).
    let mut tmp = vec![0.0f32; dst_w * src_h * ch];
    let sx_scale = src_w as f64 / dst_w as f64;
    for dx in 0..dst_w {
        let x0 = dx as f64 * sx_scale;
        let x1 = (dx + 1) as f64 * sx_scale;
        let ix0 = (x0.floor() as usize).min(src_w - 1);
        let ix1 = ((x1.ceil() as usize).max(ix0 + 1)).min(src_w);
        let inv_span = 1.0 / (x1 - x0);
        // Precompute weights for this output column.
        let mut weights = Vec::with_capacity(ix1 - ix0);
        for sx in ix0..ix1 {
            let lo = (sx as f64).max(x0);
            let hi = ((sx + 1) as f64).min(x1);
            weights.push(((hi - lo).max(0.0) * inv_span) as f32);
        }
        for y in 0..src_h {
            let dst_base = (y * dst_w + dx) * ch;
            let row_base = y * src_w * ch;
            for c in 0..ch {
                let mut acc = 0.0f32;
                for (k, &w) in weights.iter().enumerate() {
                    acc += src[row_base + (ix0 + k) * ch + c] as f32 * w;
                }
                tmp[dst_base + c] = acc;
            }
        }
    }

    // Pass 2: vertical resample `dst_w x src_h` -> `dst_w x dst_h`.
    let mut out = vec![0u8; dst_w * dst_h * ch];
    let sy_scale = src_h as f64 / dst_h as f64;
    for dy in 0..dst_h {
        let y0 = dy as f64 * sy_scale;
        let y1 = (dy + 1) as f64 * sy_scale;
        let iy0 = (y0.floor() as usize).min(src_h - 1);
        let iy1 = ((y1.ceil() as usize).max(iy0 + 1)).min(src_h);
        let inv_span = 1.0 / (y1 - y0);
        let mut weights = Vec::with_capacity(iy1 - iy0);
        for sy in iy0..iy1 {
            let lo = (sy as f64).max(y0);
            let hi = ((sy + 1) as f64).min(y1);
            weights.push(((hi - lo).max(0.0) * inv_span) as f32);
        }
        let dst_row = dy * dst_w * ch;
        for dx in 0..dst_w {
            let col_off = dx * ch;
            for c in 0..ch {
                let mut acc = 0.0f32;
                for (k, &w) in weights.iter().enumerate() {
                    acc += tmp[((iy0 + k) * dst_w) * ch + col_off + c] * w;
                }
                out[dst_row + col_off + c] = acc.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_dimensions_respects_dpi_and_never_upscales() {
        // 3000×2000 photo drawn at 3×2 inches (216×144 pt) = 1000 DPI -> at 150 DPI becomes 450×300.
        assert_eq!(
            target_dimensions(3000, 2000, Some((216.0, 144.0)), ImageQuality::Medium),
            (450, 300)
        );
        // 600×400 image drawn at 6×4 inches (432×288 pt) = 100 DPI -> at 150 DPI stays 600×400 (no upscale).
        assert_eq!(
            target_dimensions(600, 400, Some((432.0, 288.0)), ImageQuality::Medium),
            (600, 400)
        );
        // Custom max_dpi=0 keeps original dimensions.
        assert_eq!(
            target_dimensions(3000, 2000, Some((216.0, 144.0)), ImageQuality::Custom { max_dpi: 0, jpeg_quality: 75 }),
            (3000, 2000)
        );
    }

    #[test]
    fn area_downsample_preserves_solid_color_and_halves_checkerboard() {
        // Solid color stays identical.
        let solid = [120u8, 200, 45].repeat(16 * 16);
        let out = downsample(&solid, 16, 16, 4, 4, 3);
        assert_eq!(out.len(), 4 * 4 * 3);
        for px in out.chunks_exact(3) {
            assert_eq!(px, &[120, 200, 45]);
        }

        // Black/white 2×2 blocks average to mid-gray (128).
        let mut checker = vec![0u8; 8 * 8];
        for y in 0..8 {
            for x in 0..8 {
                checker[y * 8 + x] = if (x + y) % 2 == 0 { 0 } else { 255 };
            }
        }
        let half = downsample(&checker, 8, 8, 4, 4, 1);
        assert!(half.iter().all(|&v| (v as i16 - 128).abs() <= 1), "got {half:?}");
    }
}
