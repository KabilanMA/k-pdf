//! Pure-Rust PaddleOCR (PP-OCRv3 / v5 / v6) inference engine running on `rten`.
//!
//! Runs RapidOCR/PaddleOCR ONNX models (`det` + `rec`) directly via
//! `rten::Model` with zero external C++ runtimes. Supports both embedded ONNX
//! `metadata_props["character"]` dictionaries (PP-OCRv6) and external UTF-8
//! `dict.txt` files (PP-OCRv3/v5 language packs for Korean, Arabic, Cyrillic,
//! and Devanagari), as well as right-to-left (Arabic/Persian/Urdu) and
//! vertical CJK text layout.

use std::path::Path;

use rten_imageproc::{BoundingRect, PointF, RetrievalMode, RotatedRect};
use rten_tensor::prelude::*;
use rten_tensor::{NdTensor, NdTensorView};

use crate::error::{Error, Result};
use crate::text::TextChar;

/// Longer side limit for DBNet text detection (multiple of 32).
const DET_LIMIT_SIDE: usize = 960;
/// Pixel probability threshold for DBNet binary mask.
const DET_THRESH: f32 = 0.3;
/// Minimum average probability inside a detected box.
const DET_BOX_THRESH: f32 = 0.5;
/// DBNet unclip ratio (expands shrunk text kernel back to full glyph bounds).
const DET_UNCLIP_RATIO: f32 = 1.6;
/// Default input height for PaddleOCR recognition models (overridden if the
/// ONNX input shape declares a different fixed height).
const DEFAULT_REC_HEIGHT: usize = 48;
/// Maximum recognition crop width to bound memory.
const REC_MAX_WIDTH: usize = 2048;
/// Minimum average CTC confidence to keep a recognized line.
const REC_MIN_CONFIDENCE: f32 = 0.3;

pub struct PaddleOcr {
    det: rten::Model,
    rec: rten::Model,
    /// Character dictionary: class index `0` is CTC blank, `1..=dict.len()`
    /// map to `dict[idx - 1]`, and `dict.len() + 1` (if present) is `" "`.
    dict: Vec<String>,
    /// Input image height expected by `rec` (typically 48, or 32 for legacy models).
    rec_height: usize,
    /// True for right-to-left scripts (Arabic, Persian, Urdu) whose CTC output
    /// runs visually left-to-right and must be reordered to logical RTL order.
    rtl: bool,
}

fn failed(e: impl std::fmt::Display) -> Error {
    Error::Image(format!("could not read text in images ({e})"))
}

impl PaddleOcr {
    /// Loads a PaddleOCR detection and recognition ONNX pair from disk, with an
    /// optional external UTF-8 `dict_path` (one character per line; if `None`,
    /// the dictionary is read from the ONNX model's embedded `character`
    /// metadata) and `rtl` flag for right-to-left scripts.
    pub fn load_with_dict(det_path: &Path, rec_path: &Path, dict_path: Option<&Path>, rtl: bool) -> Result<PaddleOcr> {
        let det = rten::Model::load_file(det_path).map_err(|e| failed(format!("{}: {e}", det_path.display())))?;
        let rec = rten::Model::load_file(rec_path).map_err(|e| failed(format!("{}: {e}", rec_path.display())))?;
        let dict = if let Some(path) = dict_path {
            let text = std::fs::read_to_string(path).map_err(|e| failed(format!("{}: {e}", path.display())))?;
            parse_dict_txt(&text)
        } else {
            let rec_bytes = std::fs::read(rec_path).map_err(|e| failed(format!("{}: {e}", rec_path.display())))?;
            extract_onnx_character_dict(&rec_bytes)
                .ok_or_else(|| failed(format!("{}: missing embedded 'character' dictionary metadata", rec_path.display())))?
        };
        if dict.is_empty() {
            return Err(failed(format!("{}: character dictionary is empty", rec_path.display())));
        }
        let rec_height = rec
            .input_ids()
            .first()
            .and_then(|&id| rec.node_info(id))
            .and_then(|info| info.shape())
            .and_then(|shape| match shape.get(2) {
                Some(rten::Dimension::Fixed(h)) if (16..=128).contains(h) => Some(*h),
                _ => None,
            })
            .unwrap_or(DEFAULT_REC_HEIGHT);
        Ok(PaddleOcr { det, rec, dict, rec_height, rtl })
    }

    /// Reads text in an RGB image, returning positioned characters in pixel
    /// coordinates, line by line.
    pub fn read(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<TextChar>> {
        let (w, h) = (width as usize, height as usize);
        if w < 4 || h < 4 || rgb.len() < w * h * 3 {
            return Ok(Vec::new());
        }
        let mut boxes = self.detect(rgb, w, h)?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }
        sort_boxes(&mut boxes, self.rtl);

        let mut out = Vec::new();
        for rect in boxes {
            let line_chars = self.recognize_box(rgb, w, h, &rect)?;
            if line_chars.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(TextChar { text: "\n".into(), rect: None });
            }
            out.extend(line_chars);
        }
        Ok(out)
    }

    /// Runs DBNet detection and returns text line bounding boxes in original
    /// image pixel coordinates.
    fn detect(&self, rgb: &[u8], orig_w: usize, orig_h: usize) -> Result<Vec<RotatedRect>> {
        let max_side = orig_w.max(orig_h);
        let ratio = if max_side > DET_LIMIT_SIDE { DET_LIMIT_SIDE as f32 / max_side as f32 } else { 1.0 };
        let rw = (((orig_w as f32 * ratio).round() as usize).max(32) + 16) / 32 * 32;
        let rh = (((orig_h as f32 * ratio).round() as usize).max(32) + 16) / 32 * 32;
        let rw = rw.max(32);
        let rh = rh.max(32);

        // BGR ImageNet normalization, matching RapidOCR/PaddleOCR preprocessing.
        const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
        const STD: [f32; 3] = [0.229, 0.224, 0.225];
        let mut data = vec![0.0f32; 3 * rh * rw];
        let plane = rh * rw;
        for y in 0..rh {
            let sy = (y as f32 + 0.5) * (orig_h as f32 / rh as f32) - 0.5;
            for x in 0..rw {
                let sx = (x as f32 + 0.5) * (orig_w as f32 / rw as f32) - 0.5;
                let [r, g, b] = sample_rgb(rgb, orig_w, orig_h, sx, sy);
                let bgr = [b, g, r];
                let idx = y * rw + x;
                for c in 0..3 {
                    data[c * plane + idx] = (bgr[c] / 255.0 - MEAN[c]) / STD[c];
                }
            }
        }

        let input = NdTensor::from_data([1, 3, rh, rw], data);
        let output = self.det.run_one(input.into(), None).map_err(failed)?;
        let prob_view: NdTensor<f32, 4> = output.try_into().map_err(failed)?;
        let [_, _, oh, ow] = prob_view.shape();
        let probs: Vec<f32> = prob_view.iter().copied().collect();

        let mask_data: Vec<bool> = probs.iter().map(|&p| p > DET_THRESH).collect();
        let mask = NdTensorView::from_data([oh, ow], &mask_data[..]);
        let contours = rten_imageproc::find_contours(mask, RetrievalMode::External);

        let scale_x = orig_w as f32 / ow as f32;
        let scale_y = orig_h as f32 / oh as f32;
        let mut boxes = Vec::new();
        for contour in contours.iter() {
            if contour.len() < 3 {
                continue;
            }
            let points: Vec<PointF> = contour.iter().map(|p| p.to_f32()).collect();
            let Some(rect) = rten_imageproc::min_area_rect(&rten_imageproc::simplify_polygon(&points, 1.5)) else {
                continue;
            };
            let min_dim = rect.width().min(rect.height());
            if min_dim < 3.0 {
                continue;
            }
            // Average probability score inside the axis-aligned bounding box.
            let bb = rect.bounding_rect();
            let x0 = (bb.left().floor().max(0.0) as usize).min(ow);
            let y0 = (bb.top().floor().max(0.0) as usize).min(oh);
            let x1 = (bb.right().ceil().max(0.0) as usize).min(ow);
            let y1 = (bb.bottom().ceil().max(0.0) as usize).min(oh);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let mut sum = 0.0f32;
            let mut count = 0u32;
            for y in y0..y1 {
                let row = &probs[y * ow..][..ow];
                for &v in &row[x0..x1] {
                    sum += v;
                    count += 1;
                }
            }
            if count == 0 || sum / (count as f32) < DET_BOX_THRESH {
                continue;
            }
            // Unclip: expand shrunk DBNet text region back to full glyph height/width.
            let (bw, bh) = (rect.width(), rect.height());
            let perim = 2.0 * (bw + bh);
            let dist = if perim > 0.0 { (bw * bh) * DET_UNCLIP_RATIO / perim } else { 0.0 };
            let mut expanded = rect;
            expanded.resize(bw + 2.0 * dist, bh + 2.0 * dist);

            // Scale back to original image pixels.
            let c = expanded.center();
            let u = expanded.up_axis();
            let scaled_corners = expanded.corners().map(|pt| PointF::from_yx(pt.y * scale_y, pt.x * scale_x));
            let w_orig = (scaled_corners[1].x - scaled_corners[0].x).hypot(scaled_corners[1].y - scaled_corners[0].y);
            let h_orig = (scaled_corners[2].x - scaled_corners[1].x).hypot(scaled_corners[2].y - scaled_corners[1].y);
            let u_len = (u.x * scale_x).hypot(u.y * scale_y).max(1e-6);
            let scaled_u = rten_imageproc::Vec2::from_yx(u.y * scale_y / u_len, u.x * scale_x / u_len);
            let scaled_rect = RotatedRect::new(
                PointF::from_yx(c.y * scale_y, c.x * scale_x),
                scaled_u,
                w_orig,
                h_orig,
            );
            if scaled_rect.width().min(scaled_rect.height()) >= 4.0 {
                boxes.push(scaled_rect);
            }
        }
        Ok(boxes)
    }

    /// Crops `rect` upright, runs SVTR/CTC recognition, and returns positioned
    /// characters in original image pixel coordinates.
    fn recognize_box(&self, rgb: &[u8], img_w: usize, img_h: usize, rect: &RotatedRect) -> Result<Vec<TextChar>> {
        // Orient the crop so the longer side runs horizontally left-to-right.
        let (center, mut right_axis, mut down_axis, mut box_w, mut box_h) = {
            let a = oriented_axes(rect);
            (a.center, a.right, a.down, a.width, a.height)
        };
        // Very tall narrow boxes (vertical text) are read rotated upright.
        if box_h > box_w * 1.5 {
            std::mem::swap(&mut box_w, &mut box_h);
            let old_right = right_axis;
            right_axis = down_axis;
            down_axis = (-old_right.0, -old_right.1);
        }
        if box_h < 2.0 || box_w < 2.0 {
            return Ok(Vec::new());
        }
        let rec_h = self.rec_height;
        let rec_w = ((rec_h as f32 * box_w / box_h).round() as usize).clamp(16, REC_MAX_WIDTH);
        let plane = rec_h * rec_w;
        let mut data = vec![0.0f32; 3 * plane];

        for y in 0..rec_h {
            let v = (y as f32 + 0.5) / rec_h as f32 - 0.5;
            for x in 0..rec_w {
                let u = (x as f32 + 0.5) / rec_w as f32 - 0.5;
                let sx = center.0 + u * box_w * right_axis.0 + v * box_h * down_axis.0;
                let sy = center.1 + u * box_w * right_axis.1 + v * box_h * down_axis.1;
                let [r, g, b] = sample_rgb(rgb, img_w, img_h, sx, sy);
                let bgr = [b, g, r];
                let idx = y * rec_w + x;
                for c in 0..3 {
                    data[c * plane + idx] = (bgr[c] / 255.0 - 0.5) / 0.5;
                }
            }
        }

        let input = NdTensor::from_data([1, 3, rec_h, rec_w], data);
        let output = self.rec.run_one(input.into(), None).map_err(failed)?;
        let probs: NdTensor<f32, 3> = output.try_into().map_err(failed)?;
        let [_, steps, classes] = probs.shape();
        if steps == 0 || classes == 0 {
            return Ok(Vec::new());
        }

        // Greedy CTC decoding with per-character timestep spans.
        let mut decoded: Vec<(String, usize, usize, f32)> = Vec::new();
        let mut prev_cls = 0usize;
        for t in 0..steps {
            let mut best_cls = 0usize;
            let mut best_val = f32::NEG_INFINITY;
            for c in 0..classes {
                let v = probs[[0, t, c]];
                if v > best_val {
                    best_val = v;
                    best_cls = c;
                }
            }
            if best_cls != 0 && best_cls != prev_cls {
                let ch = if best_cls <= self.dict.len() {
                    self.dict[best_cls - 1].as_str()
                } else if best_cls == self.dict.len() + 1 {
                    " "
                } else {
                    ""
                };
                if !ch.is_empty() {
                    decoded.push((ch.to_string(), t, t + 1, best_val));
                }
            } else if best_cls != 0
                && best_cls == prev_cls
                && let Some(last) = decoded.last_mut()
            {
                last.2 = t + 1;
            }
            prev_cls = best_cls;
        }
        if decoded.is_empty() {
            return Ok(Vec::new());
        }
        let mean_conf = decoded.iter().map(|d| d.3).sum::<f32>() / decoded.len() as f32;
        if mean_conf < REC_MIN_CONFIDENCE {
            return Ok(Vec::new());
        }

        // Trim leading/trailing spaces.
        while decoded.first().is_some_and(|d| d.0 == " ") {
            decoded.remove(0);
        }
        while decoded.last().is_some_and(|d| d.0 == " ") {
            decoded.pop();
        }

        let mut out = Vec::with_capacity(decoded.len());
        let steps_f = steps as f32;
        for (ch, t0, t1, _) in decoded {
            if ch == " " {
                out.push(TextChar { text: " ".into(), rect: None });
                continue;
            }
            let u0 = t0 as f32 / steps_f - 0.5;
            let u1 = t1 as f32 / steps_f - 0.5;
            let corners = [(-0.5f32, u0), (-0.5, u1), (0.5, u1), (0.5, u0)].map(|(v, u)| {
                (
                    center.0 + u * box_w * right_axis.0 + v * box_h * down_axis.0,
                    center.1 + u * box_w * right_axis.1 + v * box_h * down_axis.1,
                )
            });
            let bbox = corners.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, &(x, y)| {
                [a[0].min(x), a[1].min(y), a[2].max(x), a[3].max(y)]
            });
            out.push(TextChar { text: ch, rect: Some(bbox) });
        }
        if self.rtl {
            crate::bidi::reorder_visual_ltr_to_logical_rtl(&mut out);
        }
        Ok(out)
    }
}

/// Parses an external PaddleOCR UTF-8 `dict.txt` (one character per line).
pub(crate) fn parse_dict_txt(text: &str) -> Vec<String> {
    text.lines().map(|l| l.trim_end_matches('\r').to_string()).collect()
}

struct BoxAxes {
    center: (f32, f32),
    right: (f32, f32),
    down: (f32, f32),
    width: f32,
    height: f32,
}

/// Returns oriented axes for `rect`, with `right` pointing mostly right
/// (`x >= 0`) and `down` pointing mostly down (`y >= 0`).
fn oriented_axes(rect: &RotatedRect) -> BoxAxes {
    let c = rect.center();
    let u = rect.up_axis();
    // `u` points "up" along height; `right` is 90° clockwise from `u` in y-down space.
    let mut down = (-u.x, -u.y);
    let mut right = (-u.y, u.x);
    let mut width = rect.width();
    let mut height = rect.height();
    // Ensure the width axis is the more horizontal one.
    if down.0.abs() > right.0.abs() {
        std::mem::swap(&mut width, &mut height);
        std::mem::swap(&mut right, &mut down);
    }
    if right.0 < 0.0 {
        right = (-right.0, -right.1);
    }
    if down.1 < 0.0 {
        down = (-down.0, -down.1);
    }
    BoxAxes { center: (c.x, c.y), right, down, width, height }
}

/// Sorts detected text boxes into reading order:
/// - Vertical pages (majority tall narrow boxes): columns right-to-left,
///   then top-to-bottom within the same column.
/// - Horizontal pages: top-to-bottom by line, then right-to-left when `rtl`
///   is set or left-to-right otherwise.
fn sort_boxes(boxes: &mut [RotatedRect], rtl: bool) {
    let vert_count = boxes
        .iter()
        .filter(|r| {
            let b = r.bounding_rect();
            b.height() > b.width() * 1.5
        })
        .count();
    let predominantly_vertical = vert_count * 2 > boxes.len();

    boxes.sort_by(|a, b| {
        let (ab, bb) = (a.bounding_rect(), b.bounding_rect());
        if predominantly_vertical {
            let cx_a = (ab.left() + ab.right()) * 0.5;
            let cx_b = (bb.left() + bb.right()) * 0.5;
            let tol = ab.width().min(bb.width()) * 0.5;
            if (cx_a - cx_b).abs() <= tol {
                ab.top().total_cmp(&bb.top())
            } else {
                // Right-to-left column order for traditional vertical CJK.
                cx_b.total_cmp(&cx_a)
            }
        } else {
            let cy_a = (ab.top() + ab.bottom()) * 0.5;
            let cy_b = (bb.top() + bb.bottom()) * 0.5;
            let tol = ab.height().min(bb.height()) * 0.5;
            if (cy_a - cy_b).abs() <= tol {
                if rtl {
                    bb.right().total_cmp(&ab.right())
                } else {
                    ab.left().total_cmp(&bb.left())
                }
            } else {
                cy_a.total_cmp(&cy_b)
            }
        }
    });
}

/// Bilinear RGB sample, clamping out-of-bounds coordinates to the edge.
fn sample_rgb(rgb: &[u8], w: usize, h: usize, x: f32, y: f32) -> [f32; 3] {
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let ax = x - x0 as f32;
    let ay = y - y0 as f32;
    let px = |xx: usize, yy: usize, c: usize| rgb[(yy * w + xx) * 3 + c] as f32;
    let mut out = [0.0f32; 3];
    for (c, slot) in out.iter_mut().enumerate() {
        let top = px(x0, y0, c) * (1.0 - ax) + px(x1, y0, c) * ax;
        let bot = px(x0, y1, c) * (1.0 - ax) + px(x1, y1, c) * ax;
        *slot = top * (1.0 - ay) + bot * ay;
    }
    out
}

/// Extracts `metadata_props["character"]` from an ONNX `ModelProto` binary
/// without needing a protobuf crate (ONNX `ModelProto.metadata_props` is
/// repeated field 14 of `StringStringEntryProto { key = 1, value = 2 }`).
pub(crate) fn extract_onnx_character_dict(buf: &[u8]) -> Option<Vec<String>> {
    let mut i = 0;
    while i < buf.len() {
        let (tag, next) = read_varint(buf, i)?;
        i = next;
        let field = tag >> 3;
        let wire = tag & 7;
        match wire {
            0 => {
                let (_, next) = read_varint(buf, i)?;
                i = next;
            }
            1 => i = i.checked_add(8)?,
            2 => {
                let (len, next) = read_varint(buf, i)?;
                let len = len as usize;
                let end = next.checked_add(len)?;
                if end > buf.len() {
                    return None;
                }
                if field == 14
                    && let Some((k, v)) = parse_kv_entry(&buf[next..end])
                    && k == "character"
                {
                    return Some(v.lines().map(String::from).collect());
                }
                i = end;
            }
            5 => i = i.checked_add(4)?,
            _ => return None,
        }
    }
    None
}

fn parse_kv_entry(buf: &[u8]) -> Option<(&str, &str)> {
    let mut i = 0;
    let (mut key, mut val) = ("", "");
    while i < buf.len() {
        let (tag, next) = read_varint(buf, i)?;
        i = next;
        let field = tag >> 3;
        let wire = tag & 7;
        match wire {
            0 => {
                let (_, next) = read_varint(buf, i)?;
                i = next;
            }
            1 => i = i.checked_add(8)?,
            2 => {
                let (len, next) = read_varint(buf, i)?;
                let end = next.checked_add(len as usize)?;
                if end > buf.len() {
                    return None;
                }
                let s = std::str::from_utf8(&buf[next..end]).ok()?;
                if field == 1 {
                    key = s;
                } else if field == 2 {
                    val = s;
                }
                i = end;
            }
            5 => i = i.checked_add(4)?,
            _ => return None,
        }
    }
    Some((key, val))
}

fn read_varint(buf: &[u8], mut i: usize) -> Option<(u64, usize)> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *buf.get(i)?;
        i += 1;
        val |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Some((val, i));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_onnx_metadata_character_dict() {
        // Minimal ModelProto with field 14 = StringStringEntryProto { key: "character", value: "a\nb\n中" }
        let mut entry = Vec::new();
        entry.push((1 << 3) | 2);
        entry.push(9);
        entry.extend_from_slice(b"character");
        let val = "a\nb\n中".as_bytes();
        entry.push((2 << 3) | 2);
        entry.push(val.len() as u8);
        entry.extend_from_slice(val);

        let mut proto = Vec::new();
        proto.push((14 << 3) | 2);
        proto.push(entry.len() as u8);
        proto.extend_from_slice(&entry);

        assert_eq!(
            extract_onnx_character_dict(&proto),
            Some(vec!["a".into(), "b".into(), "中".into()])
        );
    }

    #[test]
    fn parses_external_dict_preserving_space_entries() {
        let dict = parse_dict_txt(" \r\n!\r\nअ\nआ\n");
        assert_eq!(dict, vec![" ", "!", "अ", "आ"]);
    }
}
