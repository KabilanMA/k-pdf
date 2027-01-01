//! Watermarks, headers & footers, and page numbers drawn directly into page
//! content streams.
//!
//! Each stamp wraps existing page content in `q … Q` (leaving original
//! operators untouched) and appends (or prepends, for behind-content
//! watermarks) a clean stream positioned in display coordinates so rotated
//! and cropped pages stay upright and aligned. Shared font and transparency
//! (`ExtGState`) objects are created once and reused across all stamped pages.

use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use super::annotate::num;
use super::fonts::{self, Face};
use crate::document::Document;
use crate::error::{Error, Result};
use crate::object::{Dictionary, ObjRef, Object, Stream};
use crate::writer::Changes;

/// How page numbers are formatted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NumberStyle {
    /// `1, 2, 3`
    #[default]
    Arabic,
    /// `i, ii, iii, iv`
    RomanLower,
    /// `I, II, III, IV`
    RomanUpper,
    /// `a, b, c, …, z, aa`
    AlphaLower,
    /// `A, B, C, …, Z, AA`
    AlphaUpper,
}

impl NumberStyle {
    pub fn format(self, n: usize) -> String {
        let n = n.max(1);
        match self {
            NumberStyle::Arabic => n.to_string(),
            NumberStyle::RomanUpper => to_roman(n),
            NumberStyle::RomanLower => to_roman(n).to_ascii_lowercase(),
            NumberStyle::AlphaUpper => to_alpha(n),
            NumberStyle::AlphaLower => to_alpha(n).to_ascii_lowercase(),
        }
    }

    pub fn parse(s: &str) -> Option<NumberStyle> {
        match s.trim() {
            "arabic" | "1" => Some(NumberStyle::Arabic),
            "roman" | "i" => Some(NumberStyle::RomanLower),
            "ROMAN" | "I" => Some(NumberStyle::RomanUpper),
            "alpha" | "a" => Some(NumberStyle::AlphaLower),
            "ALPHA" | "A" => Some(NumberStyle::AlphaUpper),
            _ => None,
        }
    }
}

/// Where a watermark is placed on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatermarkPosition {
    #[default]
    Center,
    /// Repeated diagonal / grid pattern across the entire page.
    Tile,
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

/// Whether a watermark sits on top of or behind the existing page content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatermarkLayer {
    #[default]
    Over,
    Behind,
}

/// Content of a watermark: text (possibly multi-line) or an RGBA image.
#[derive(Debug, Clone)]
pub enum WatermarkKind {
    Text(String),
    Image {
        width: u32,
        height: u32,
        /// Non-premultiplied RGBA8 pixels, top-to-bottom.
        rgba: Vec<u8>,
        /// Target width as a fraction of page width (`0.05..=1.0`, e.g. `0.4`).
        scale: f32,
    },
}

/// Configuration for stamping a watermark onto one or more pages.
#[derive(Debug, Clone)]
pub struct Watermark {
    pub kind: WatermarkKind,
    pub font_family: String,
    pub bold: bool,
    pub italic: bool,
    /// Text size in points (ignored for image watermarks).
    pub size: f32,
    /// RGB color in `0.0..=1.0` (text watermarks).
    pub color: [f32; 3],
    /// Opacity in `0.05..=1.0`.
    pub opacity: f32,
    /// Rotation in degrees counterclockwise on screen (`-45` tilts bottom-left to top-right).
    pub angle_deg: f32,
    pub position: WatermarkPosition,
    pub layer: WatermarkLayer,
}

impl Default for Watermark {
    fn default() -> Self {
        Watermark {
            kind: WatermarkKind::Text("CONFIDENTIAL".into()),
            font_family: "Helvetica".into(),
            bold: true,
            italic: false,
            size: 64.0,
            color: [0.75, 0.15, 0.15],
            opacity: 0.22,
            angle_deg: -45.0,
            position: WatermarkPosition::Center,
            layer: WatermarkLayer::Over,
        }
    }
}

/// Configuration for stamping headers and/or footers onto pages.
///
/// Any slot may contain placeholders:
/// - `{page}` — current page number (formatted with `number_style`, starting at `start_number`)
/// - `{total}` — total page count (formatted with `number_style`)
/// - `{date}` — today's date (`YYYY-MM-DD`)
/// - `{title}` — document title (or fallback filename)
#[derive(Debug, Clone)]
pub struct HeaderFooter {
    pub header_left: String,
    pub header_center: String,
    pub header_right: String,
    pub footer_left: String,
    pub footer_center: String,
    pub footer_right: String,
    pub font_family: String,
    pub bold: bool,
    pub italic: bool,
    pub size: f32,
    pub color: [f32; 3],
    pub opacity: f32,
    /// Horizontal margin from left/right page edges, in points.
    pub margin_x: f32,
    /// Vertical distance from top edge to header baseline, in points.
    pub margin_top: f32,
    /// Vertical distance from bottom edge to footer baseline, in points.
    pub margin_bottom: f32,
    pub header_rule: bool,
    pub footer_rule: bool,
    pub start_number: usize,
    pub number_style: NumberStyle,
    pub skip_first_page: bool,
    /// Optional document title override for `{title}`.
    pub title: String,
}

impl Default for HeaderFooter {
    fn default() -> Self {
        HeaderFooter {
            header_left: String::new(),
            header_center: String::new(),
            header_right: String::new(),
            footer_left: String::new(),
            footer_center: String::new(),
            footer_right: String::new(),
            font_family: "Helvetica".into(),
            bold: false,
            italic: false,
            size: 9.5,
            color: [0.3, 0.3, 0.3],
            opacity: 1.0,
            margin_x: 36.0,
            margin_top: 28.0,
            margin_bottom: 28.0,
            header_rule: false,
            footer_rule: false,
            start_number: 1,
            number_style: NumberStyle::Arabic,
            skip_first_page: false,
            title: String::new(),
        }
    }
}

impl HeaderFooter {
    pub fn is_empty(&self) -> bool {
        self.header_left.trim().is_empty()
            && self.header_center.trim().is_empty()
            && self.header_right.trim().is_empty()
            && self.footer_left.trim().is_empty()
            && self.footer_center.trim().is_empty()
            && self.footer_right.trim().is_empty()
    }
}

/// Where page numbers are placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageNumberPos {
    #[default]
    BottomCenter,
    BottomRight,
    BottomLeft,
    TopCenter,
    TopRight,
    TopLeft,
    /// Bottom-right on odd pages, bottom-left on even pages (for two-sided printing).
    BottomOutside,
    /// Top-right on odd pages, top-left on even pages (for two-sided printing).
    TopOutside,
}

impl PageNumberPos {
    pub fn parse(s: &str) -> Option<PageNumberPos> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bottom-center" | "bc" => Some(PageNumberPos::BottomCenter),
            "bottom-right" | "br" => Some(PageNumberPos::BottomRight),
            "bottom-left" | "bl" => Some(PageNumberPos::BottomLeft),
            "top-center" | "tc" => Some(PageNumberPos::TopCenter),
            "top-right" | "tr" => Some(PageNumberPos::TopRight),
            "top-left" | "tl" => Some(PageNumberPos::TopLeft),
            "bottom-outside" | "bo" => Some(PageNumberPos::BottomOutside),
            "top-outside" | "to" => Some(PageNumberPos::TopOutside),
            _ => None,
        }
    }
}

/// Configuration for adding page numbers.
#[derive(Debug, Clone)]
pub struct PageNumbers {
    pub position: PageNumberPos,
    /// Format string supporting `{page}` and `{total}` (e.g. `"{page} / {total}"`).
    pub format: String,
    pub style: NumberStyle,
    pub start_number: usize,
    pub skip_first_page: bool,
    pub font_family: String,
    pub bold: bool,
    pub size: f32,
    pub color: [f32; 3],
    pub margin_x: f32,
    pub margin_y: f32,
}

impl Default for PageNumbers {
    fn default() -> Self {
        PageNumbers {
            position: PageNumberPos::BottomCenter,
            format: "{page} / {total}".into(),
            style: NumberStyle::Arabic,
            start_number: 1,
            skip_first_page: false,
            font_family: "Helvetica".into(),
            bold: false,
            size: 10.0,
            color: [0.25, 0.25, 0.25],
            margin_x: 36.0,
            margin_y: 28.0,
        }
    }
}

/// Expands `{page}`, `{total}`, `{date}`, and `{title}` placeholders in `template`.
pub fn expand_template(template: &str, page_num: usize, total: usize, style: NumberStyle, date: &str, title: &str) -> String {
    if !template.contains('{') {
        return template.to_string();
    }
    template
        .replace("{page}", &style.format(page_num))
        .replace("{total}", &style.format(total))
        .replace("{date}", date)
        .replace("{title}", title)
}

/// Current UTC date formatted as `YYYY-MM-DD`.
pub fn today_iso() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Stamps `watermark` onto the 0-based `page_indices` of `doc`, recording all
/// updates in `changes` and refreshing `doc`'s overlay.
pub fn add_watermark(doc: &Document, page_indices: &[usize], watermark: &Watermark, changes: &mut Changes) -> Result<usize> {
    if page_indices.is_empty() {
        return Ok(0);
    }
    doc.set_overlay(changes);
    let pages = doc.pages()?;
    let mut alloc = Alloc::new(doc, changes);
    let opacity = watermark.opacity.clamp(0.02, 1.0);
    let gs_ref = (opacity < 0.999).then(|| add_alpha_gstate(&mut alloc, opacity));
    let behind = watermark.layer == WatermarkLayer::Behind;

    match &watermark.kind {
        WatermarkKind::Text(raw) => {
            let lines: Vec<&str> = raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            if lines.is_empty() {
                return Err(Error::Object("watermark text is empty".into()));
            }
            let all_text = lines.join(" ");
            let mut face = choose_stamp_face(&watermark.font_family, watermark.bold, watermark.italic, &all_text);
            let encoded_lines: Vec<(Vec<u8>, f32)> = lines
                .iter()
                .map(|line| encode_line(&mut face, line, watermark.size.max(4.0)))
                .collect();
            let font_obj = face.font_object(&mut |o| Object::Reference(alloc.add(o)));
            let font_ref = match font_obj {
                Some(Object::Reference(r)) => r,
                Some(other) => alloc.add(other),
                None => return Err(Error::Object("could not create watermark font".into())),
            };

            let mut applied = 0usize;
            for &pi in page_indices {
                let Some(p) = pages.get(pi) else { continue };
                if p.id.num == 0 {
                    continue;
                }
                let (pw, ph) = p.display_size(doc);
                let (pw, ph) = (pw as f32, ph as f32);
                let inv = invert_display(&p.display_matrix(doc));

                let mut resources = doc.get_dict(&p.dict, b"Resources").unwrap_or_default();
                let font_name = add_font_res(doc, &mut resources, font_ref);
                let gs_name = gs_ref.map(|r| add_gstate_res(doc, &mut resources, r));

                let mut ops = String::new();
                ops.push_str("q\n");
                if let Some(gs) = &gs_name {
                    ops.push_str(&format!("/{} gs\n", String::from_utf8_lossy(gs)));
                }
                let [cr, cg, cb] = watermark.color;
                ops.push_str(&format!("{} {} {} rg\n", num(cr as f64), num(cg as f64), num(cb as f64)));

                let size = watermark.size.max(4.0);
                let line_h = size * 1.25;
                let max_w = encoded_lines.iter().map(|(_, w)| *w).fold(0.0f32, f32::max);
                let total_h = line_h * encoded_lines.len() as f32;
                let centers = watermark_centers(watermark.position, pw, ph, max_w, total_h);
                let rad = (watermark.angle_deg as f64).to_radians();

                for (cx, cy) in centers {
                    let start_y = -0.5 * (encoded_lines.len() as f32 - 1.0) * line_h + size * 0.32;
                    for (li, (bytes, line_w)) in encoded_lines.iter().enumerate() {
                        let lx = -0.5 * *line_w;
                        let ly = start_y + li as f32 * line_h;
                        let tm = rotated_text_matrix(&inv, cx, cy, lx, ly, rad);
                        ops.push_str("BT ");
                        ops.push_str(&format!("/{} {} Tf ", String::from_utf8_lossy(&font_name), num(size as f64)));
                        ops.push_str(&format!(
                            "{} {} {} {} {} {} Tm ",
                            num(tm[0]),
                            num(tm[1]),
                            num(tm[2]),
                            num(tm[3]),
                            num(tm[4]),
                            num(tm[5])
                        ));
                        write_hex_string(&mut ops, bytes);
                        ops.push_str(" Tj ET\n");
                    }
                }
                ops.push_str("Q\n");

                attach_stamp_stream(doc, p, resources, ops.as_bytes(), behind, &mut alloc)?;
                applied += 1;
            }
            alloc.finish(doc, changes);
            Ok(applied)
        }
        WatermarkKind::Image { width, height, rgba, scale } => {
            let (w, h) = (*width as usize, *height as usize);
            if w == 0 || h == 0 || rgba.len() != w * h * 4 {
                return Err(Error::Object("watermark image is empty".into()));
            }
            let img_ref = add_rgba_image(&mut alloc, w, h, rgba)?;
            let scale = scale.clamp(0.05, 1.0);
            let rad = (watermark.angle_deg as f64).to_radians();

            let mut applied = 0usize;
            for &pi in page_indices {
                let Some(p) = pages.get(pi) else { continue };
                if p.id.num == 0 {
                    continue;
                }
                let (pw, ph) = p.display_size(doc);
                let (pw, ph) = (pw as f32, ph as f32);
                let inv = invert_display(&p.display_matrix(doc));

                let mut resources = doc.get_dict(&p.dict, b"Resources").unwrap_or_default();
                let img_name = add_xobject_res(doc, &mut resources, img_ref);
                let gs_name = gs_ref.map(|r| add_gstate_res(doc, &mut resources, r));

                let draw_w = pw * scale;
                let draw_h = draw_w * (h as f32 / w as f32);
                let centers = watermark_centers(watermark.position, pw, ph, draw_w, draw_h);

                let mut ops = String::new();
                ops.push_str("q\n");
                if let Some(gs) = &gs_name {
                    ops.push_str(&format!("/{} gs\n", String::from_utf8_lossy(gs)));
                }
                for (cx, cy) in centers {
                    let m = rotated_image_matrix(&inv, cx, cy, draw_w, draw_h, rad);
                    ops.push_str(&format!(
                        "q {} {} {} {} {} {} cm /{} Do Q\n",
                        num(m[0]),
                        num(m[1]),
                        num(m[2]),
                        num(m[3]),
                        num(m[4]),
                        num(m[5]),
                        String::from_utf8_lossy(&img_name),
                    ));
                }
                ops.push_str("Q\n");

                attach_stamp_stream(doc, p, resources, ops.as_bytes(), behind, &mut alloc)?;
                applied += 1;
            }
            alloc.finish(doc, changes);
            Ok(applied)
        }
    }
}

/// Stamps headers and/or footers onto `page_indices` (0-based page numbers).
///
/// `display_total` is the total number of pages shown for `{total}` (usually
/// `doc.page_count()?`). `page_ordinals` optionally supplies the 1-based
/// display position for each entry in `page_indices`; if `None`, `pi + 1` is used.
pub fn add_header_footer(
    doc: &Document,
    page_indices: &[usize],
    hf: &HeaderFooter,
    display_total: Option<usize>,
    changes: &mut Changes,
) -> Result<usize> {
    if hf.is_empty() && !hf.header_rule && !hf.footer_rule {
        return Err(Error::Object("enter at least one header or footer field".into()));
    }
    if page_indices.is_empty() {
        return Ok(0);
    }
    doc.set_overlay(changes);
    let pages = doc.pages()?;
    let total = display_total.unwrap_or(pages.len()).max(1);
    let date = today_iso();
    let title = if !hf.title.is_empty() {
        hf.title.clone()
    } else {
        doc.metadata().ok().and_then(|m| m.title).unwrap_or_default()
    };

    // Expand all strings up front so our subset font covers every glyph used across all pages.
    let mut per_page: Vec<(usize, [String; 6])> = Vec::new();
    let mut all_chars = String::new();
    for (seq, &pi) in page_indices.iter().enumerate() {
        if hf.skip_first_page && pi == 0 {
            continue;
        }
        let Some(p) = pages.get(pi) else { continue };
        if p.id.num == 0 {
            continue;
        }
        let num_val = hf.start_number.saturating_add(seq);
        let slots = [
            expand_template(&hf.header_left, num_val, total, hf.number_style, &date, &title),
            expand_template(&hf.header_center, num_val, total, hf.number_style, &date, &title),
            expand_template(&hf.header_right, num_val, total, hf.number_style, &date, &title),
            expand_template(&hf.footer_left, num_val, total, hf.number_style, &date, &title),
            expand_template(&hf.footer_center, num_val, total, hf.number_style, &date, &title),
            expand_template(&hf.footer_right, num_val, total, hf.number_style, &date, &title),
        ];
        for s in &slots {
            all_chars.push_str(s);
        }
        per_page.push((pi, slots));
    }
    if per_page.is_empty() {
        return Ok(0);
    }

    let mut alloc = Alloc::new(doc, changes);
    let mut face = choose_stamp_face(&hf.font_family, hf.bold, hf.italic, &all_chars);
    let size = hf.size.max(4.0);
    type EncodedSlots = [(Vec<u8>, f32); 6];
    // Pre-encode all strings before emitting the subset font so every glyph is included.
    let encoded_pages: Vec<(usize, EncodedSlots)> = per_page
        .iter()
        .map(|(pi, slots)| {
            let enc = std::array::from_fn(|i| encode_line(&mut face, &slots[i], size));
            (*pi, enc)
        })
        .collect();

    let font_ref = match face.font_object(&mut |o| Object::Reference(alloc.add(o))) {
        Some(Object::Reference(r)) => r,
        Some(other) => alloc.add(other),
        None => return Err(Error::Object("could not create header/footer font".into())),
    };
    let opacity = hf.opacity.clamp(0.05, 1.0);
    let gs_ref = (opacity < 0.999).then(|| add_alpha_gstate(&mut alloc, opacity));
    let [cr, cg, cb] = hf.color;

    let mut applied = 0usize;
    for (pi, slots) in encoded_pages {
        let p = &pages[pi];
        let (pw, ph) = p.display_size(doc);
        let (pw, ph) = (pw as f32, ph as f32);
        let inv = invert_display(&p.display_matrix(doc));

        let mut resources = doc.get_dict(&p.dict, b"Resources").unwrap_or_default();
        let font_name = add_font_res(doc, &mut resources, font_ref);
        let gs_name = gs_ref.map(|r| add_gstate_res(doc, &mut resources, r));

        let mut ops = String::new();
        ops.push_str("q\n");
        if let Some(gs) = &gs_name {
            ops.push_str(&format!("/{} gs\n", String::from_utf8_lossy(gs)));
        }
        ops.push_str(&format!("{} {} {} rg\n", num(cr as f64), num(cg as f64), num(cb as f64)));

        let mx = hf.margin_x.clamp(6.0, pw * 0.4);
        let header_y = hf.margin_top.clamp(size + 4.0, ph * 0.4);
        let footer_y = (ph - hf.margin_bottom.clamp(6.0, ph * 0.4)).max(header_y + size);

        // Header slots: 0=left, 1=center, 2=right; Footer slots: 3=left, 4=center, 5=right.
        for (idx, (bytes, w)) in slots.iter().enumerate() {
            if bytes.is_empty() {
                continue;
            }
            let y = if idx < 3 { header_y } else { footer_y };
            let x = match idx % 3 {
                0 => mx,
                1 => (pw - *w) * 0.5,
                _ => (pw - mx - *w).max(mx),
            };
            let tm = upright_text_matrix(&inv, x, y);
            ops.push_str("BT ");
            ops.push_str(&format!("/{} {} Tf ", String::from_utf8_lossy(&font_name), num(size as f64)));
            ops.push_str(&format!(
                "{} {} {} {} {} {} Tm ",
                num(tm[0]),
                num(tm[1]),
                num(tm[2]),
                num(tm[3]),
                num(tm[4]),
                num(tm[5])
            ));
            write_hex_string(&mut ops, bytes);
            ops.push_str(" Tj ET\n");
        }

        // Optional thin rule lines separating header/footer from body content.
        if hf.header_rule || hf.footer_rule {
            ops.push_str(&format!("{} {} {} RG 0.5 w\n", num(cr as f64), num(cg as f64), num(cb as f64)));
            if hf.header_rule {
                let ry = header_y + 5.0;
                let (x0, y0) = map_pt(&inv, mx, ry);
                let (x1, y1) = map_pt(&inv, pw - mx, ry);
                ops.push_str(&format!("{} {} m {} {} l S\n", num(x0), num(y0), num(x1), num(y1)));
            }
            if hf.footer_rule {
                let ry = footer_y - size - 3.0;
                let (x0, y0) = map_pt(&inv, mx, ry);
                let (x1, y1) = map_pt(&inv, pw - mx, ry);
                ops.push_str(&format!("{} {} m {} {} l S\n", num(x0), num(y0), num(x1), num(y1)));
            }
        }

        ops.push_str("Q\n");
        attach_stamp_stream(doc, p, resources, ops.as_bytes(), false, &mut alloc)?;
        applied += 1;
    }

    alloc.finish(doc, changes);
    Ok(applied)
}

/// Stamps page numbers onto `page_indices` (0-based page numbers).
pub fn add_page_numbers(
    doc: &Document,
    page_indices: &[usize],
    pn: &PageNumbers,
    display_total: Option<usize>,
    changes: &mut Changes,
) -> Result<usize> {
    if page_indices.is_empty() {
        return Ok(0);
    }
    let fmt = if pn.format.trim().is_empty() { "{page}" } else { pn.format.as_str() };
    let is_outside = matches!(pn.position, PageNumberPos::BottomOutside | PageNumberPos::TopOutside);
    if !is_outside {
        let mut hf = HeaderFooter {
            font_family: pn.font_family.clone(),
            bold: pn.bold,
            size: pn.size,
            color: pn.color,
            margin_x: pn.margin_x,
            margin_top: pn.margin_y,
            margin_bottom: pn.margin_y,
            start_number: pn.start_number,
            number_style: pn.style,
            skip_first_page: pn.skip_first_page,
            ..HeaderFooter::default()
        };
        match pn.position {
            PageNumberPos::BottomCenter => hf.footer_center = fmt.into(),
            PageNumberPos::BottomRight => hf.footer_right = fmt.into(),
            PageNumberPos::BottomLeft => hf.footer_left = fmt.into(),
            PageNumberPos::TopCenter => hf.header_center = fmt.into(),
            PageNumberPos::TopRight => hf.header_right = fmt.into(),
            PageNumberPos::TopLeft => hf.header_left = fmt.into(),
            PageNumberPos::BottomOutside | PageNumberPos::TopOutside => unreachable!(),
        }
        return add_header_footer(doc, page_indices, &hf, display_total, changes);
    }

    // Outside margins for two-sided printing: odd page numbers on the right, even on the left.
    doc.set_overlay(changes);
    let pages = doc.pages()?;
    let total = display_total.unwrap_or(pages.len()).max(1);
    let top = pn.position == PageNumberPos::TopOutside;
    let mut per_page: Vec<(usize, String, bool)> = Vec::new();
    let mut all_chars = String::new();
    for (seq, &pi) in page_indices.iter().enumerate() {
        if pn.skip_first_page && pi == 0 {
            continue;
        }
        let Some(p) = pages.get(pi) else { continue };
        if p.id.num == 0 {
            continue;
        }
        let num_val = pn.start_number.saturating_add(seq);
        let text = expand_template(fmt, num_val, total, pn.style, "", "");
        all_chars.push_str(&text);
        let on_right = num_val % 2 == 1;
        per_page.push((pi, text, on_right));
    }
    if per_page.is_empty() {
        return Ok(0);
    }

    let mut alloc = Alloc::new(doc, changes);
    let mut face = choose_stamp_face(&pn.font_family, pn.bold, false, &all_chars);
    let size = pn.size.max(4.0);
    let encoded: Vec<(usize, Vec<u8>, f32, bool)> = per_page
        .iter()
        .map(|(pi, text, right)| {
            let (b, w) = encode_line(&mut face, text, size);
            (*pi, b, w, *right)
        })
        .collect();
    let font_ref = match face.font_object(&mut |o| Object::Reference(alloc.add(o))) {
        Some(Object::Reference(r)) => r,
        Some(other) => alloc.add(other),
        None => return Err(Error::Object("could not create page-number font".into())),
    };
    let [cr, cg, cb] = pn.color;

    let mut applied = 0usize;
    for (pi, bytes, w, on_right) in encoded {
        let p = &pages[pi];
        let (pw, ph) = p.display_size(doc);
        let (pw, ph) = (pw as f32, ph as f32);
        let inv = invert_display(&p.display_matrix(doc));

        let mut resources = doc.get_dict(&p.dict, b"Resources").unwrap_or_default();
        let font_name = add_font_res(doc, &mut resources, font_ref);

        let mx = pn.margin_x.clamp(6.0, pw * 0.4);
        let y = if top {
            pn.margin_y.clamp(size + 4.0, ph * 0.4)
        } else {
            (ph - pn.margin_y.clamp(6.0, ph * 0.4)).max(size + 4.0)
        };
        let x = if on_right { (pw - mx - w).max(mx) } else { mx };
        let tm = upright_text_matrix(&inv, x, y);

        let mut ops = String::new();
        ops.push_str("q\n");
        ops.push_str(&format!("{} {} {} rg\n", num(cr as f64), num(cg as f64), num(cb as f64)));
        ops.push_str(&format!(
            "BT /{} {} Tf {} {} {} {} {} {} Tm ",
            String::from_utf8_lossy(&font_name),
            num(size as f64),
            num(tm[0]),
            num(tm[1]),
            num(tm[2]),
            num(tm[3]),
            num(tm[4]),
            num(tm[5])
        ));
        write_hex_string(&mut ops, &bytes);
        ops.push_str(" Tj ET\nQ\n");

        attach_stamp_stream(doc, p, resources, ops.as_bytes(), false, &mut alloc)?;
        applied += 1;
    }

    alloc.finish(doc, changes);
    Ok(applied)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

struct Alloc {
    next: u32,
    added: Vec<(ObjRef, Object)>,
    replaced: Vec<(ObjRef, Object)>,
}

impl Alloc {
    fn new(doc: &Document, changes: &Changes) -> Self {
        let next = doc
            .max_object_number()
            .max(changes.added.iter().map(|(r, _)| r.num).max().unwrap_or(0))
            .max(changes.replace.keys().copied().max().unwrap_or(0));
        Alloc { next, added: Vec::new(), replaced: Vec::new() }
    }

    fn add(&mut self, obj: Object) -> ObjRef {
        self.next += 1;
        let id = ObjRef::new(self.next, 0);
        self.added.push((id, obj));
        id
    }

    fn replace(&mut self, id: ObjRef, obj: Object) {
        self.replaced.push((id, obj));
    }

    fn finish(self, doc: &Document, changes: &mut Changes) {
        changes.added.extend(self.added);
        for (id, obj) in self.replaced {
            super::annotate::store(changes, id, obj);
        }
        doc.set_overlay(changes);
    }
}

fn attach_stamp_stream(
    doc: &Document,
    page: &crate::document::Page,
    resources: Dictionary,
    ops: &[u8],
    behind: bool,
    alloc: &mut Alloc,
) -> Result<()> {
    let stamp = alloc.add(Object::Stream(flate_stream(Dictionary::new(), ops)?));
    let mut contents: Vec<Object> = Vec::new();
    if behind {
        contents.push(Object::Reference(stamp));
        append_existing_contents(doc, page, &mut contents)?;
    } else {
        let q_open = alloc.add(Object::Stream(flate_stream(Dictionary::new(), b"q\n")?));
        let mut tail = b"Q\n".to_vec();
        tail.extend_from_slice(ops);
        let q_stamp = alloc.add(Object::Stream(flate_stream(Dictionary::new(), &tail)?));
        contents.push(Object::Reference(q_open));
        append_existing_contents(doc, page, &mut contents)?;
        contents.push(Object::Reference(q_stamp));
    }
    let mut dict = page.dict.clone();
    dict.set(b"Resources".to_vec(), Object::Dictionary(resources));
    dict.set(b"Contents".to_vec(), Object::Array(contents));
    dict.remove(b"Thumb");
    alloc.replace(page.id, Object::Dictionary(dict));
    Ok(())
}

fn append_existing_contents(doc: &Document, page: &crate::document::Page, out: &mut Vec<Object>) -> Result<()> {
    match page.dict.get(b"Contents") {
        Some(Object::Reference(r)) => match doc.resolve(&Object::Reference(*r))? {
            Object::Array(items) => out.extend(items),
            _ => out.push(Object::Reference(*r)),
        },
        Some(Object::Array(items)) => out.extend(items.iter().cloned()),
        _ => {}
    }
    Ok(())
}

fn add_alpha_gstate(alloc: &mut Alloc, opacity: f32) -> ObjRef {
    let mut d = Dictionary::new();
    d.set(b"Type".to_vec(), Object::Name(b"ExtGState".to_vec()));
    let op = (opacity as f64 * 1000.0).round() / 1000.0;
    d.set(b"ca".to_vec(), Object::Real(op));
    d.set(b"CA".to_vec(), Object::Real(op));
    alloc.add(Object::Dictionary(d))
}

fn add_rgba_image(alloc: &mut Alloc, w: usize, h: usize, rgba: &[u8]) -> Result<ObjRef> {
    let pixels = rgba.chunks_exact(4);
    let gray = pixels.clone().all(|p| p[0] == p[1] && p[1] == p[2]);
    let colors: Vec<u8> = if gray {
        pixels.clone().map(|p| p[0]).collect()
    } else {
        pixels.clone().flat_map(|p| [p[0], p[1], p[2]]).collect()
    };
    let alpha: Vec<u8> = pixels.map(|p| p[3]).collect();
    let img_dict = |cs: &[u8]| {
        let mut d = Dictionary::new();
        d.set(b"Type".to_vec(), Object::Name(b"XObject".to_vec()));
        d.set(b"Subtype".to_vec(), Object::Name(b"Image".to_vec()));
        d.set(b"Width".to_vec(), Object::Integer(w as i64));
        d.set(b"Height".to_vec(), Object::Integer(h as i64));
        d.set(b"ColorSpace".to_vec(), Object::Name(cs.to_vec()));
        d.set(b"BitsPerComponent".to_vec(), Object::Integer(8));
        d.set(b"Interpolate".to_vec(), Object::Bool(true));
        d
    };
    let mut d = img_dict(if gray { b"DeviceGray" } else { b"DeviceRGB" });
    if alpha.iter().any(|&a| a < 255) {
        let mask = alloc.add(Object::Stream(flate_stream(img_dict(b"DeviceGray"), &alpha)?));
        d.set(b"SMask".to_vec(), Object::Reference(mask));
    }
    Ok(alloc.add(Object::Stream(flate_stream(d, &colors)?)))
}

fn add_font_res(doc: &Document, resources: &mut Dictionary, font_ref: ObjRef) -> Vec<u8> {
    let mut dict = doc.get_dict(resources, b"Font").unwrap_or_default();
    let name = (1..).map(|i| format!("KStF{i}").into_bytes()).find(|n| dict.get(n).is_none()).unwrap();
    dict.set(name.clone(), Object::Reference(font_ref));
    resources.set(b"Font".to_vec(), Object::Dictionary(dict));
    name
}

fn add_gstate_res(doc: &Document, resources: &mut Dictionary, gs_ref: ObjRef) -> Vec<u8> {
    let mut dict = doc.get_dict(resources, b"ExtGState").unwrap_or_default();
    let name = (1..).map(|i| format!("KStGS{i}").into_bytes()).find(|n| dict.get(n).is_none()).unwrap();
    dict.set(name.clone(), Object::Reference(gs_ref));
    resources.set(b"ExtGState".to_vec(), Object::Dictionary(dict));
    name
}

fn add_xobject_res(doc: &Document, resources: &mut Dictionary, xo_ref: ObjRef) -> Vec<u8> {
    let mut dict = doc.get_dict(resources, b"XObject").unwrap_or_default();
    let name = (1..).map(|i| format!("KStIm{i}").into_bytes()).find(|n| dict.get(n).is_none()).unwrap();
    dict.set(name.clone(), Object::Reference(xo_ref));
    resources.set(b"XObject".to_vec(), Object::Dictionary(dict));
    name
}

fn choose_stamp_face(family: &str, bold: bool, italic: bool, text: &str) -> Face {
    let mut look = fonts::look_of(family, 0);
    look.family = family.to_string();
    look.bold = bold;
    look.italic = italic;
    let std_name = fonts::standard_font(look.serif, look.monospace, bold, italic);
    let mut std_face = Face::Standard { name: std_name };
    if std_face.covers(text) && matches!(family.to_ascii_lowercase().as_str(), "" | "helvetica" | "arial" | "times" | "times new roman" | "courier" | "courier new") {
        return std_face;
    }
    #[cfg(feature = "render")]
    if let Some(sys) = fonts::SystemFace::find(&look) {
        let mut face = Face::System(Box::new(sys));
        if face.covers(text) {
            return face;
        }
    }
    std_face
}

fn encode_line(face: &mut Face, line: &str, size: f32) -> (Vec<u8>, f32) {
    let mut bytes = Vec::new();
    let mut width = 0.0f32;
    for c in line.chars() {
        if c.is_control() {
            continue;
        }
        if let Some(b) = face.encode(c) {
            bytes.extend_from_slice(&b);
            width += face.width(c) * size;
        } else if let Some(b) = face.encode('?') {
            bytes.extend_from_slice(&b);
            width += face.width('?') * size;
        }
    }
    (bytes, width)
}

fn write_hex_string(out: &mut String, bytes: &[u8]) {
    out.push('<');
    for &b in bytes {
        out.push_str(&format!("{b:02X}"));
    }
    out.push('>');
}

fn flate_stream(mut dict: Dictionary, data: &[u8]) -> Result<Stream> {
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data)?;
    dict.set(b"Filter".to_vec(), Object::Name(b"FlateDecode".to_vec()));
    let raw = enc.finish()?;
    dict.set(b"Length".to_vec(), Object::Integer(raw.len() as i64));
    Ok(Stream { dict, raw: raw.into() })
}

fn invert_display(m: &[f64; 6]) -> [f64; 6] {
    let [a, b, c, d, e, f] = *m;
    let det = a * d - b * c;
    let det = if det.abs() < 1e-12 { 1.0 } else { det };
    [d / det, -b / det, -c / det, a / det, (c * f - d * e) / det, (b * e - a * f) / det]
}

fn map_pt(inv: &[f64; 6], x: f32, y: f32) -> (f64, f64) {
    let (x, y) = (x as f64, y as f64);
    (x * inv[0] + y * inv[2] + inv[4], x * inv[1] + y * inv[3] + inv[5])
}

/// Upright text matrix at display point `(x, y)`.
fn upright_text_matrix(inv: &[f64; 6], x: f32, y: f32) -> [f64; 6] {
    let (ox, oy) = map_pt(inv, x, y);
    [inv[0], inv[1], -inv[2], -inv[3], ox, oy]
}

/// Rotated text matrix centered at display `(cx, cy)` with local offset `(lx, ly)`
/// (display y-down) rotated by `rad` radians (negative = bottom-left to top-right).
fn rotated_text_matrix(inv: &[f64; 6], cx: f32, cy: f32, lx: f32, ly: f32, rad: f64) -> [f64; 6] {
    let (sin, cos) = rad.sin_cos();
    let (lx, ly) = (lx as f64, ly as f64);
    // Display-space position of the line's baseline start:
    let dx = cx as f64 + lx * cos - ly * sin;
    let dy = cy as f64 + lx * sin + ly * cos;
    let (ox, oy) = map_pt(inv, dx as f32, dy as f32);
    // Display-space text x-axis = (cos, sin), text y-up axis = (sin, -cos).
    let ax = cos * inv[0] + sin * inv[2];
    let ay = cos * inv[1] + sin * inv[3];
    let bx = sin * inv[0] - cos * inv[2];
    let by = sin * inv[1] - cos * inv[3];
    [ax, ay, bx, by, ox, oy]
}

/// Rotated image matrix placing a `w × h` image centered at display `(cx, cy)`
/// rotated by `rad` radians.
fn rotated_image_matrix(inv: &[f64; 6], cx: f32, cy: f32, w: f32, h: f32, rad: f64) -> [f64; 6] {
    let (sin, cos) = rad.sin_cos();
    let (w, h) = (w as f64, h as f64);
    // Bottom-left corner of image in display space: local (-w/2, +h/2).
    let bl_x = cx as f64 + (-0.5 * w) * cos - (0.5 * h) * sin;
    let bl_y = cy as f64 + (-0.5 * w) * sin + (0.5 * h) * cos;
    let (ox, oy) = map_pt(inv, bl_x as f32, bl_y as f32);
    // Unit-square +X = (w*cos, w*sin) in display; +Y = (h*sin, -h*cos) in display.
    let ax = w * (cos * inv[0] + sin * inv[2]);
    let ay = w * (cos * inv[1] + sin * inv[3]);
    let bx = h * (sin * inv[0] - cos * inv[2]);
    let by = h * (sin * inv[1] - cos * inv[3]);
    [ax, ay, bx, by, ox, oy]
}

fn watermark_centers(pos: WatermarkPosition, pw: f32, ph: f32, w: f32, h: f32) -> Vec<(f32, f32)> {
    let mx = (w * 0.5 + 36.0).min(pw * 0.45);
    let my = (h * 0.5 + 36.0).min(ph * 0.45);
    match pos {
        WatermarkPosition::Center => vec![(pw * 0.5, ph * 0.5)],
        WatermarkPosition::TopLeft => vec![(mx, my)],
        WatermarkPosition::TopCenter => vec![(pw * 0.5, my)],
        WatermarkPosition::TopRight => vec![(pw - mx, my)],
        WatermarkPosition::BottomLeft => vec![(mx, ph - my)],
        WatermarkPosition::BottomCenter => vec![(pw * 0.5, ph - my)],
        WatermarkPosition::BottomRight => vec![(pw - mx, ph - my)],
        WatermarkPosition::Tile => {
            let step_x = (w * 1.45).max(160.0);
            let step_y = (h * 2.2).max(140.0);
            let mut out = Vec::new();
            let mut row = 0usize;
            let mut y = step_y * 0.4;
            while y < ph + step_y * 0.3 {
                let offset = if row % 2 == 1 { step_x * 0.5 } else { 0.0 };
                let mut x = step_x * 0.35 + offset;
                if x > step_x {
                    x -= step_x;
                }
                while x < pw + step_x * 0.3 {
                    out.push((x, y));
                    x += step_x;
                }
                y += step_y;
                row += 1;
            }
            out
        }
    }
}

fn to_roman(mut n: usize) -> String {
    const TABLE: &[(usize, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(v, sym) in TABLE {
        while n >= v {
            out.push_str(sym);
            n -= v;
        }
    }
    out
}

fn to_alpha(mut n: usize) -> String {
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextExtractor;

    #[test]
    fn number_styles_and_templates() {
        assert_eq!(NumberStyle::Arabic.format(14), "14");
        assert_eq!(NumberStyle::RomanLower.format(14), "xiv");
        assert_eq!(NumberStyle::RomanUpper.format(1999), "MCMXCIX");
        assert_eq!(NumberStyle::AlphaLower.format(28), "ab");
        assert_eq!(
            expand_template("Page {page} of {total} — {title} ({date})", 3, 10, NumberStyle::Arabic, "2026-12-31", "Report"),
            "Page 3 of 10 — Report (2026-12-31)"
        );
    }

    #[test]
    fn watermark_header_footer_and_page_numbers_extract_cleanly() {
        let one = crate::edit::fields::blank_document(612.0, 792.0);
        let d1 = Document::from_bytes(one.clone()).unwrap();
        let d2 = Document::from_bytes(one).unwrap();
        let mut merged = Vec::new();
        crate::write_document(&[&d1, &d2], &[(0, 0), (1, 0)], &mut merged).unwrap();
        let doc = Document::from_bytes(merged).unwrap();

        let mut changes = Changes::default();
        let wm = Watermark {
            kind: WatermarkKind::Text("CONFIDENTIAL".into()),
            opacity: 0.25,
            layer: WatermarkLayer::Behind,
            ..Watermark::default()
        };
        assert_eq!(add_watermark(&doc, &[0, 1], &wm, &mut changes).unwrap(), 2);

        let hf = HeaderFooter {
            header_left: "Acme Corp".into(),
            header_right: "{title}".into(),
            footer_center: "Page {page} of {total}".into(),
            header_rule: true,
            title: "Annual Plan".into(),
            skip_first_page: true,
            ..HeaderFooter::default()
        };
        assert_eq!(add_header_footer(&doc, &[0, 1], &hf, Some(2), &mut changes).unwrap(), 1);

        let pn = PageNumbers {
            position: PageNumberPos::BottomOutside,
            format: "- {page} -".into(),
            style: NumberStyle::RomanLower,
            ..PageNumbers::default()
        };
        assert_eq!(add_page_numbers(&doc, &[0, 1], &pn, Some(2), &mut changes).unwrap(), 2);

        let pages = doc.pages().unwrap();
        let mut ext = TextExtractor::new(&doc);
        let p1 = ext.extract_page(&pages[0]).unwrap();
        let p2 = ext.extract_page(&pages[1]).unwrap();
        assert!(p1.contains("CONFIDENTIAL"), "p1={p1:?}");
        assert!(!p1.contains("Acme Corp"), "skip_first_page should omit header on page 1: {p1:?}");
        assert!(p1.contains("- i -"), "p1={p1:?}");
        assert!(p2.contains("CONFIDENTIAL"), "p2={p2:?}");
        assert!(p2.contains("Acme Corp"), "p2={p2:?}");
        assert!(p2.contains("Annual Plan"), "p2={p2:?}");
        assert!(p2.contains("Page 2 of 2"), "p2={p2:?}");
        assert!(p2.contains("- ii -"), "p2={p2:?}");
    }
}
