//! Watermarks, headers & footers, and page numbers modal dialog with a live
//! miniature page preview.

use std::path::PathBuf;

use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Stroke, Vec2};
use k_pdf::edit::{
    expand_template, HeaderFooter, NumberStyle, PageNumberPos, PageNumbers, Watermark, WatermarkKind, WatermarkLayer,
    WatermarkPosition,
};

use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum StampTab {
    #[default]
    Watermark,
    HeaderFooter,
    PageNumbers,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum PageScope {
    #[default]
    All,
    Current,
    Odd,
    Even,
    Listed,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum WmSource {
    #[default]
    Text,
    Image,
}

/// Actions returned by [`StampDialog::show`].
pub enum Action {
    BrowseWatermarkImage,
    ApplyWatermark { positions: Vec<usize>, watermark: Watermark },
    ApplyHeaderFooter { positions: Vec<usize>, header_footer: HeaderFooter },
    ApplyPageNumbers { positions: Vec<usize>, page_numbers: PageNumbers },
}

pub struct StampDialog {
    open: bool,
    tab: StampTab,
    scope: PageScope,
    pages_input: String,
    error: Option<String>,

    // Watermark fields
    wm_source: WmSource,
    wm_text: String,
    wm_image_path: Option<PathBuf>,
    wm_image_rgba: Option<(u32, u32, Vec<u8>)>,
    wm_image_scale: f32,
    wm_font: String,
    wm_bold: bool,
    wm_italic: bool,
    wm_size: f32,
    wm_color: [f32; 3],
    wm_opacity: f32,
    wm_angle: f32,
    wm_position: WatermarkPosition,
    wm_layer: WatermarkLayer,

    // Header & footer fields
    hf: HeaderFooter,
    hf_focused_slot: usize,

    // Page numbers fields
    pn: PageNumbers,
}

impl Default for StampDialog {
    fn default() -> Self {
        let wm = Watermark::default();
        let wm_text = match wm.kind {
            WatermarkKind::Text(t) => t,
            WatermarkKind::Image { .. } => "CONFIDENTIAL".into(),
        };
        StampDialog {
            open: false,
            tab: StampTab::Watermark,
            scope: PageScope::All,
            pages_input: String::new(),
            error: None,
            wm_source: WmSource::Text,
            wm_text,
            wm_image_path: None,
            wm_image_rgba: None,
            wm_image_scale: 0.45,
            wm_font: wm.font_family,
            wm_bold: wm.bold,
            wm_italic: wm.italic,
            wm_size: wm.size,
            wm_color: wm.color,
            wm_opacity: wm.opacity,
            wm_angle: wm.angle_deg,
            wm_position: wm.position,
            wm_layer: wm.layer,
            hf: HeaderFooter::default(),
            hf_focused_slot: 4, // footer center by default
            pn: PageNumbers::default(),
        }
    }
}

impl StampDialog {
    pub fn open(&mut self, tab: StampTab, doc_title: &str) {
        self.tab = tab;
        self.error = None;
        if self.hf.title.is_empty() && !doc_title.is_empty() {
            self.hf.title = doc_title.to_string();
        }
        self.open = true;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Loads an image selected from the file chooser for an image watermark.
    pub fn set_watermark_image(&mut self, path: PathBuf) {
        match load_rgba_image(&path) {
            Ok((w, h, rgba)) => {
                self.wm_image_path = Some(path);
                self.wm_image_rgba = Some((w, h, rgba));
                self.wm_source = WmSource::Image;
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e);
            }
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        current_page: usize,
        page_count: usize,
        doc_title: &str,
        child_dialog_open: bool,
    ) -> Option<Action> {
        if !self.open {
            return None;
        }
        let mut action = None;
        let mut close = false;
        let mut apply_clicked = false;

        let modal = theme::modal("stamp-dialog").show(ctx, |ui| {
            ui.set_width(720.0);
            let p = theme::palette(ui);

            ui.horizontal(|ui| {
                ui.heading("Watermark, headers & page numbers");
            });
            ui.add_space(8.0);

            // Top tab switcher
            ui.horizontal(|ui| {
                if ui.selectable_label(self.tab == StampTab::Watermark, "Watermark").clicked() {
                    self.tab = StampTab::Watermark;
                    self.error = None;
                }
                if ui.selectable_label(self.tab == StampTab::HeaderFooter, "Headers & footers").clicked() {
                    self.tab = StampTab::HeaderFooter;
                    self.error = None;
                }
                if ui.selectable_label(self.tab == StampTab::PageNumbers, "Page numbers").clicked() {
                    self.tab = StampTab::PageNumbers;
                    self.error = None;
                }
            });
            ui.separator();
            ui.add_space(6.0);

            ui.columns(2, |cols| {
                // Left column: controls
                cols[0].set_min_width(430.0);
                egui::ScrollArea::vertical().max_height(420.0).show(&mut cols[0], |ui| {
                    match self.tab {
                        StampTab::Watermark => {
                            if let Some(a) = self.show_watermark_controls(ui) {
                                action = Some(a);
                            }
                        }
                        StampTab::HeaderFooter => self.show_header_footer_controls(ui),
                        StampTab::PageNumbers => self.show_page_numbers_controls(ui),
                    }

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);
                    self.show_page_scope_controls(ui, current_page, page_count);
                });

                // Right column: live miniature page preview
                cols[1].vertical_centered(|ui| {
                    ui.label(RichText::new("Preview").size(12.0).color(p.weak));
                    ui.add_space(4.0);
                    self.draw_preview(ui, current_page, page_count.max(1), doc_title);
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("You can undo this anytime with Ctrl+Z.")
                            .size(11.5)
                            .color(p.weak),
                    );
                });
            });

            if let Some(err) = &self.error {
                ui.add_space(8.0);
                ui.colored_label(p.danger, err);
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let apply_label = match self.tab {
                    StampTab::Watermark => "Add watermark",
                    StampTab::HeaderFooter => "Add headers & footers",
                    StampTab::PageNumbers => "Add page numbers",
                };
                if theme::primary_button(ui, apply_label).clicked() {
                    apply_clicked = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
        });

        if apply_clicked {
            match self.resolve_positions(current_page, page_count) {
                Err(e) => self.error = Some(e),
                Ok(positions) => match self.tab {
                    StampTab::Watermark => match self.build_watermark() {
                        Ok(watermark) => {
                            action = Some(Action::ApplyWatermark { positions, watermark });
                            close = true;
                        }
                        Err(e) => self.error = Some(e),
                    },
                    StampTab::HeaderFooter => {
                        if self.hf.is_empty() && !self.hf.header_rule && !self.hf.footer_rule {
                            self.error = Some("Enter text in at least one header or footer field.".into());
                        } else {
                            let mut hf = self.hf.clone();
                            if hf.title.is_empty() {
                                hf.title = doc_title.to_string();
                            }
                            action = Some(Action::ApplyHeaderFooter { positions, header_footer: hf });
                            close = true;
                        }
                    }
                    StampTab::PageNumbers => {
                        action = Some(Action::ApplyPageNumbers { positions, page_numbers: self.pn.clone() });
                        close = true;
                    }
                },
            }
        }

        if close || (!child_dialog_open && modal.should_close()) {
            self.open = false;
        }
        action
    }

    fn show_watermark_controls(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut out = None;
        ui.horizontal(|ui| {
            ui.label("Type:");
            ui.selectable_value(&mut self.wm_source, WmSource::Text, "Text");
            ui.selectable_value(&mut self.wm_source, WmSource::Image, "Image");
        });
        ui.add_space(6.0);

        match self.wm_source {
            WmSource::Text => {
                ui.label(RichText::new("Text").strong());
                ui.add(
                    egui::TextEdit::multiline(&mut self.wm_text)
                        .desired_rows(2)
                        .desired_width(ui.available_width())
                        .hint_text("CONFIDENTIAL"),
                );
                ui.horizontal_wrapped(|ui| {
                    for preset in ["CONFIDENTIAL", "DRAFT", "SAMPLE", "DO NOT COPY"] {
                        if ui.small_button(preset).clicked() {
                            self.wm_text = preset.into();
                        }
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Font:");
                    egui::ComboBox::from_id_salt("wm-font")
                        .selected_text(&self.wm_font)
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for f in ["Helvetica", "Times", "Courier"] {
                                ui.selectable_value(&mut self.wm_font, f.to_string(), f);
                            }
                        });
                    ui.checkbox(&mut self.wm_bold, "Bold");
                    ui.checkbox(&mut self.wm_italic, "Italic");
                });
                ui.horizontal(|ui| {
                    ui.label("Size:");
                    ui.add(egui::Slider::new(&mut self.wm_size, 14.0..=144.0).suffix(" pt").max_decimals(0));
                });
                ui.horizontal(|ui| {
                    ui.label("Color:");
                    ui.color_edit_button_rgb(&mut self.wm_color);
                    for (name, rgb) in [
                        ("Red", [0.75, 0.15, 0.15]),
                        ("Gray", [0.45, 0.45, 0.45]),
                        ("Blue", [0.16, 0.35, 0.78]),
                        ("Black", [0.1, 0.1, 0.1]),
                    ] {
                        if ui.small_button(name).clicked() {
                            self.wm_color = rgb;
                        }
                    }
                });
            }
            WmSource::Image => {
                ui.horizontal(|ui| {
                    if ui.button("Choose image…").clicked() {
                        out = Some(Action::BrowseWatermarkImage);
                    }
                    if let Some(p) = &self.wm_image_path {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        ui.label(name);
                    } else {
                        ui.weak("PNG, JPEG, GIF, BMP, TIFF or WebP");
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Scale:");
                    let mut pct = self.wm_image_scale * 100.0;
                    if ui.add(egui::Slider::new(&mut pct, 10.0..=100.0).suffix("%").max_decimals(0)).changed() {
                        self.wm_image_scale = (pct / 100.0).clamp(0.1, 1.0);
                    }
                });
            }
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Opacity:");
            let mut pct = self.wm_opacity * 100.0;
            if ui.add(egui::Slider::new(&mut pct, 5.0..=100.0).suffix("%").max_decimals(0)).changed() {
                self.wm_opacity = (pct / 100.0).clamp(0.05, 1.0);
            }
        });
        ui.horizontal(|ui| {
            ui.label("Angle:");
            ui.add(egui::Slider::new(&mut self.wm_angle, -90.0..=90.0).suffix("°").max_decimals(0));
            for a in [-45.0, 0.0, 45.0] {
                if ui.small_button(format!("{a:.0}°")).clicked() {
                    self.wm_angle = a;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Placement:");
            egui::ComboBox::from_id_salt("wm-pos")
                .selected_text(wm_pos_label(self.wm_position))
                .width(150.0)
                .show_ui(ui, |ui| {
                    for pos in [
                        WatermarkPosition::Center,
                        WatermarkPosition::Tile,
                        WatermarkPosition::TopLeft,
                        WatermarkPosition::TopCenter,
                        WatermarkPosition::TopRight,
                        WatermarkPosition::BottomLeft,
                        WatermarkPosition::BottomCenter,
                        WatermarkPosition::BottomRight,
                    ] {
                        ui.selectable_value(&mut self.wm_position, pos, wm_pos_label(pos));
                    }
                });
        });
        ui.horizontal(|ui| {
            ui.label("Layer:");
            ui.selectable_value(&mut self.wm_layer, WatermarkLayer::Over, "Over content");
            ui.selectable_value(&mut self.wm_layer, WatermarkLayer::Behind, "Behind content");
        });
        out
    }

    fn show_header_footer_controls(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Header (top of page)").strong());
        ui.columns(3, |cols| {
            if cols[0]
                .add(egui::TextEdit::singleline(&mut self.hf.header_left).hint_text("Left"))
                .gained_focus()
            {
                self.hf_focused_slot = 0;
            }
            if cols[1]
                .add(egui::TextEdit::singleline(&mut self.hf.header_center).hint_text("Center"))
                .gained_focus()
            {
                self.hf_focused_slot = 1;
            }
            if cols[2]
                .add(egui::TextEdit::singleline(&mut self.hf.header_right).hint_text("Right"))
                .gained_focus()
            {
                self.hf_focused_slot = 2;
            }
        });
        ui.add_space(6.0);
        ui.label(RichText::new("Footer (bottom of page)").strong());
        ui.columns(3, |cols| {
            if cols[0]
                .add(egui::TextEdit::singleline(&mut self.hf.footer_left).hint_text("Left"))
                .gained_focus()
            {
                self.hf_focused_slot = 3;
            }
            if cols[1]
                .add(egui::TextEdit::singleline(&mut self.hf.footer_center).hint_text("Center"))
                .gained_focus()
            {
                self.hf_focused_slot = 4;
            }
            if cols[2]
                .add(egui::TextEdit::singleline(&mut self.hf.footer_right).hint_text("Right"))
                .gained_focus()
            {
                self.hf_focused_slot = 5;
            }
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.weak("Insert:");
            for (label, token) in [
                ("+ Page", "{page}"),
                ("+ Total", "{total}"),
                ("+ Date", "{date}"),
                ("+ Title", "{title}"),
                ("+ Page X of Y", "Page {page} of {total}"),
            ] {
                if ui.small_button(label).clicked() {
                    let slot = match self.hf_focused_slot {
                        0 => &mut self.hf.header_left,
                        1 => &mut self.hf.header_center,
                        2 => &mut self.hf.header_right,
                        3 => &mut self.hf.footer_left,
                        4 => &mut self.hf.footer_center,
                        _ => &mut self.hf.footer_right,
                    };
                    if !slot.is_empty() && !slot.ends_with(' ') {
                        slot.push(' ');
                    }
                    slot.push_str(token);
                }
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("Font:");
            egui::ComboBox::from_id_salt("hf-font")
                .selected_text(&self.hf.font_family)
                .width(110.0)
                .show_ui(ui, |ui| {
                    for f in ["Helvetica", "Times", "Courier"] {
                        ui.selectable_value(&mut self.hf.font_family, f.to_string(), f);
                    }
                });
            ui.checkbox(&mut self.hf.bold, "Bold");
            ui.checkbox(&mut self.hf.italic, "Italic");
            ui.color_edit_button_rgb(&mut self.hf.color);
        });
        ui.horizontal(|ui| {
            ui.label("Size:");
            ui.add(egui::Slider::new(&mut self.hf.size, 6.0..=24.0).suffix(" pt").max_decimals(1));
        });
        ui.horizontal(|ui| {
            ui.label("Margins:");
            ui.add(egui::DragValue::new(&mut self.hf.margin_top).range(12.0..=144.0).prefix("Top ").suffix(" pt"));
            ui.add(egui::DragValue::new(&mut self.hf.margin_bottom).range(12.0..=144.0).prefix("Bot ").suffix(" pt"));
            ui.add(egui::DragValue::new(&mut self.hf.margin_x).range(12.0..=144.0).prefix("Side ").suffix(" pt"));
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.hf.header_rule, "Line under header");
            ui.checkbox(&mut self.hf.footer_rule, "Line above footer");
        });
        ui.horizontal(|ui| {
            ui.label("Start at:");
            ui.add(egui::DragValue::new(&mut self.hf.start_number).range(1..=9999));
            egui::ComboBox::from_id_salt("hf-num-style")
                .selected_text(num_style_label(self.hf.number_style))
                .width(110.0)
                .show_ui(ui, |ui| {
                    for st in [
                        NumberStyle::Arabic,
                        NumberStyle::RomanLower,
                        NumberStyle::RomanUpper,
                        NumberStyle::AlphaLower,
                        NumberStyle::AlphaUpper,
                    ] {
                        ui.selectable_value(&mut self.hf.number_style, st, num_style_label(st));
                    }
                });
            ui.checkbox(&mut self.hf.skip_first_page, "Skip first page");
        });
    }

    fn show_page_numbers_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Position:");
            egui::ComboBox::from_id_salt("pn-pos")
                .selected_text(pn_pos_label(self.pn.position))
                .width(190.0)
                .show_ui(ui, |ui| {
                    for pos in [
                        PageNumberPos::BottomCenter,
                        PageNumberPos::BottomRight,
                        PageNumberPos::BottomLeft,
                        PageNumberPos::TopCenter,
                        PageNumberPos::TopRight,
                        PageNumberPos::TopLeft,
                        PageNumberPos::BottomOutside,
                        PageNumberPos::TopOutside,
                    ] {
                        ui.selectable_value(&mut self.pn.position, pos, pn_pos_label(pos));
                    }
                });
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Format:");
            ui.add(egui::TextEdit::singleline(&mut self.pn.format).desired_width(180.0));
        });
        ui.horizontal_wrapped(|ui| {
            for (label, fmt) in [
                ("1", "{page}"),
                ("Page 1", "Page {page}"),
                ("1 / 10", "{page} / {total}"),
                ("Page 1 of 10", "Page {page} of {total}"),
                ("- 1 -", "- {page} -"),
            ] {
                if ui.small_button(label).clicked() {
                    self.pn.format = fmt.into();
                }
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Style:");
            egui::ComboBox::from_id_salt("pn-style")
                .selected_text(num_style_label(self.pn.style))
                .width(120.0)
                .show_ui(ui, |ui| {
                    for st in [
                        NumberStyle::Arabic,
                        NumberStyle::RomanLower,
                        NumberStyle::RomanUpper,
                        NumberStyle::AlphaLower,
                        NumberStyle::AlphaUpper,
                    ] {
                        ui.selectable_value(&mut self.pn.style, st, num_style_label(st));
                    }
                });
            ui.label("Start at:");
            ui.add(egui::DragValue::new(&mut self.pn.start_number).range(1..=9999));
        });
        ui.checkbox(&mut self.pn.skip_first_page, "Skip first page (e.g. cover page)");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Font:");
            egui::ComboBox::from_id_salt("pn-font")
                .selected_text(&self.pn.font_family)
                .width(110.0)
                .show_ui(ui, |ui| {
                    for f in ["Helvetica", "Times", "Courier"] {
                        ui.selectable_value(&mut self.pn.font_family, f.to_string(), f);
                    }
                });
            ui.checkbox(&mut self.pn.bold, "Bold");
            ui.color_edit_button_rgb(&mut self.pn.color);
        });
        ui.horizontal(|ui| {
            ui.label("Size:");
            ui.add(egui::Slider::new(&mut self.pn.size, 6.0..=24.0).suffix(" pt").max_decimals(1));
        });
        ui.horizontal(|ui| {
            ui.label("Margin:");
            ui.add(egui::DragValue::new(&mut self.pn.margin_y).range(12.0..=144.0).prefix("Vert ").suffix(" pt"));
            ui.add(egui::DragValue::new(&mut self.pn.margin_x).range(12.0..=144.0).prefix("Side ").suffix(" pt"));
        });
    }

    fn show_page_scope_controls(&mut self, ui: &mut egui::Ui, current: usize, count: usize) {
        ui.label(RichText::new("Apply to pages").strong());
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.scope, PageScope::All, format!("All ({count})"));
            ui.selectable_value(&mut self.scope, PageScope::Current, format!("Page {}", current + 1));
            ui.selectable_value(&mut self.scope, PageScope::Odd, "Odd");
            ui.selectable_value(&mut self.scope, PageScope::Even, "Even");
            let listed = ui.selectable_value(&mut self.scope, PageScope::Listed, "Pages:");
            let field = ui.add(egui::TextEdit::singleline(&mut self.pages_input).hint_text("e.g. 1, 3-5").desired_width(90.0));
            if field.gained_focus() || field.changed() || listed.clicked() {
                self.scope = PageScope::Listed;
            }
        });
    }

    fn resolve_positions(&self, current: usize, count: usize) -> Result<Vec<usize>, String> {
        let positions = match self.scope {
            PageScope::All => (0..count).collect(),
            PageScope::Current => vec![current.min(count.saturating_sub(1))],
            PageScope::Odd => (0..count).filter(|i| i % 2 == 0).collect(),
            PageScope::Even => (0..count).filter(|i| i % 2 == 1).collect(),
            PageScope::Listed => crate::crop::parse_pages(&self.pages_input, count)?,
        };
        if positions.is_empty() {
            return Err("No pages match that selection.".into());
        }
        Ok(positions)
    }

    fn build_watermark(&self) -> Result<Watermark, String> {
        let kind = match self.wm_source {
            WmSource::Text => {
                if self.wm_text.trim().is_empty() {
                    return Err("Enter watermark text.".into());
                }
                WatermarkKind::Text(self.wm_text.clone())
            }
            WmSource::Image => {
                let (w, h, rgba) = self
                    .wm_image_rgba
                    .as_ref()
                    .ok_or_else(|| "Choose an image for the watermark first.".to_string())?;
                WatermarkKind::Image { width: *w, height: *h, rgba: rgba.clone(), scale: self.wm_image_scale }
            }
        };
        Ok(Watermark {
            kind,
            font_family: self.wm_font.clone(),
            bold: self.wm_bold,
            italic: self.wm_italic,
            size: self.wm_size,
            color: self.wm_color,
            opacity: self.wm_opacity,
            angle_deg: self.wm_angle,
            position: self.wm_position,
            layer: self.wm_layer,
        })
    }

    /// Miniature US-Letter page showing a live preview of the current stamp settings.
    fn draw_preview(&self, ui: &mut egui::Ui, current: usize, total: usize, doc_title: &str) {
        let size = Vec2::new(210.0, 272.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let p = theme::palette(ui);

        // Paper sheet + drop border.
        painter.rect_filled(rect, CornerRadius::same(4), Color32::WHITE);
        painter.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, p.border), egui::StrokeKind::Inside);

        // Faint placeholder body lines representing existing PDF text.
        let body_color = Color32::from_rgb(220, 224, 232);
        let scale = rect.width() / 612.0;
        let line_x0 = rect.left() + 26.0;
        let line_x1 = rect.right() - 26.0;
        for i in 0..14 {
            let y = rect.top() + 44.0 + i as f32 * 13.5;
            let right = if i % 5 == 4 { line_x0 + (line_x1 - line_x0) * 0.62 } else { line_x1 };
            painter.line_segment([Pos2::new(line_x0, y), Pos2::new(right, y)], Stroke::new(3.0, body_color));
        }

        match self.tab {
            StampTab::Watermark => {
                let alpha = (self.wm_opacity.clamp(0.05, 1.0) * 255.0) as u8;
                let col = Color32::from_rgba_unmultiplied(
                    (self.wm_color[0] * 255.0) as u8,
                    (self.wm_color[1] * 255.0) as u8,
                    (self.wm_color[2] * 255.0) as u8,
                    alpha,
                );
                let centers: Vec<Pos2> = match self.wm_position {
                    WatermarkPosition::Center => vec![rect.center()],
                    WatermarkPosition::TopLeft => vec![Pos2::new(rect.left() + 48.0, rect.top() + 42.0)],
                    WatermarkPosition::TopCenter => vec![Pos2::new(rect.center().x, rect.top() + 42.0)],
                    WatermarkPosition::TopRight => vec![Pos2::new(rect.right() - 48.0, rect.top() + 42.0)],
                    WatermarkPosition::BottomLeft => vec![Pos2::new(rect.left() + 48.0, rect.bottom() - 42.0)],
                    WatermarkPosition::BottomCenter => vec![Pos2::new(rect.center().x, rect.bottom() - 42.0)],
                    WatermarkPosition::BottomRight => vec![Pos2::new(rect.right() - 48.0, rect.bottom() - 42.0)],
                    WatermarkPosition::Tile => vec![
                        Pos2::new(rect.left() + 55.0, rect.top() + 65.0),
                        Pos2::new(rect.right() - 55.0, rect.top() + 65.0),
                        rect.center(),
                        Pos2::new(rect.left() + 55.0, rect.bottom() - 65.0),
                        Pos2::new(rect.right() - 55.0, rect.bottom() - 65.0),
                    ],
                };
                match self.wm_source {
                    WmSource::Text => {
                        let label = self.wm_text.lines().next().unwrap_or("").trim();
                        if !label.is_empty() {
                            let font_px = (self.wm_size * scale).clamp(8.0, 34.0);
                            for c in centers {
                                let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_string(), FontId::proportional(font_px), col));
                                let angle = self.wm_angle.to_radians();
                                let (sin, cos) = angle.sin_cos();
                                let half = galley.size() * 0.5;
                                let top_left = Pos2::new(
                                    c.x - (half.x * cos - half.y * sin),
                                    c.y - (half.x * sin + half.y * cos),
                                );
                                let mut shape = egui::epaint::TextShape::new(top_left, galley, col);
                                shape.angle = angle;
                                painter.add(shape);
                            }
                        }
                    }
                    WmSource::Image => {
                        let w = rect.width() * self.wm_image_scale;
                        let h = self
                            .wm_image_rgba
                            .as_ref()
                            .map_or(w * 0.6, |(iw, ih, _)| w * (*ih as f32 / (*iw).max(1) as f32));
                        let fill = Color32::from_rgba_unmultiplied(60, 110, 210, (alpha as u16 * 2 / 3) as u8);
                        for c in centers {
                            let r = Rect::from_center_size(c, Vec2::new(w, h));
                            painter.rect_filled(r, CornerRadius::same(3), fill);
                            painter.text(c, Align2::CENTER_CENTER, "Image", FontId::proportional(11.0), Color32::WHITE);
                        }
                    }
                }
            }
            StampTab::HeaderFooter => {
                let col = Color32::from_rgb(
                    (self.hf.color[0] * 255.0) as u8,
                    (self.hf.color[1] * 255.0) as u8,
                    (self.hf.color[2] * 255.0) as u8,
                );
                let sample_page = self.hf.start_number + current;
                let date = k_pdf::edit::stamp::today_iso();
                let title = if !self.hf.title.is_empty() { self.hf.title.as_str() } else { doc_title };
                let font_px = (self.hf.size * scale * 1.4).clamp(7.0, 13.0);
                let mx = (self.hf.margin_x * scale).clamp(6.0, 48.0);
                let hy = rect.top() + (self.hf.margin_top * scale).clamp(10.0, 48.0);
                let fy = rect.bottom() - (self.hf.margin_bottom * scale).clamp(10.0, 48.0);

                let slots = [
                    (&self.hf.header_left, Pos2::new(rect.left() + mx, hy), Align2::LEFT_CENTER),
                    (&self.hf.header_center, Pos2::new(rect.center().x, hy), Align2::CENTER_CENTER),
                    (&self.hf.header_right, Pos2::new(rect.right() - mx, hy), Align2::RIGHT_CENTER),
                    (&self.hf.footer_left, Pos2::new(rect.left() + mx, fy), Align2::LEFT_CENTER),
                    (&self.hf.footer_center, Pos2::new(rect.center().x, fy), Align2::CENTER_CENTER),
                    (&self.hf.footer_right, Pos2::new(rect.right() - mx, fy), Align2::RIGHT_CENTER),
                ];
                for (tmpl, pos, align) in slots {
                    if !tmpl.trim().is_empty() {
                        let text = expand_template(tmpl, sample_page, total, self.hf.number_style, &date, title);
                        painter.text(pos, align, text, FontId::proportional(font_px), col);
                    }
                }
                if self.hf.header_rule {
                    painter.line_segment([Pos2::new(rect.left() + mx, hy + 6.0), Pos2::new(rect.right() - mx, hy + 6.0)], Stroke::new(0.8, col));
                }
                if self.hf.footer_rule {
                    painter.line_segment([Pos2::new(rect.left() + mx, fy - 6.0), Pos2::new(rect.right() - mx, fy - 6.0)], Stroke::new(0.8, col));
                }
            }
            StampTab::PageNumbers => {
                let col = Color32::from_rgb(
                    (self.pn.color[0] * 255.0) as u8,
                    (self.pn.color[1] * 255.0) as u8,
                    (self.pn.color[2] * 255.0) as u8,
                );
                let sample_page = self.pn.start_number + current;
                let text = expand_template(&self.pn.format, sample_page, total, self.pn.style, "", "");
                let font_px = (self.pn.size * scale * 1.4).clamp(7.0, 14.0);
                let mx = (self.pn.margin_x * scale).clamp(6.0, 48.0);
                let my = (self.pn.margin_y * scale).clamp(10.0, 48.0);
                let (pos, align) = match self.pn.position {
                    PageNumberPos::BottomCenter => (Pos2::new(rect.center().x, rect.bottom() - my), Align2::CENTER_CENTER),
                    PageNumberPos::BottomRight | PageNumberPos::BottomOutside => {
                        (Pos2::new(rect.right() - mx, rect.bottom() - my), Align2::RIGHT_CENTER)
                    }
                    PageNumberPos::BottomLeft => (Pos2::new(rect.left() + mx, rect.bottom() - my), Align2::LEFT_CENTER),
                    PageNumberPos::TopCenter => (Pos2::new(rect.center().x, rect.top() + my), Align2::CENTER_CENTER),
                    PageNumberPos::TopRight | PageNumberPos::TopOutside => {
                        (Pos2::new(rect.right() - mx, rect.top() + my), Align2::RIGHT_CENTER)
                    }
                    PageNumberPos::TopLeft => (Pos2::new(rect.left() + mx, rect.top() + my), Align2::LEFT_CENTER),
                };
                painter.text(pos, align, text, FontId::proportional(font_px), col);
            }
        }
    }
}

fn load_rgba_image(path: &std::path::Path) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let img = k_pdf::scan::Image::decode(&bytes)
        .map_err(|e| format!("Could not decode image: {e}"))?
        .to_rgb();
    let mut rgba = Vec::with_capacity((img.width * img.height * 4) as usize);
    for px in img.data.chunks_exact(3) {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    Ok((img.width, img.height, rgba))
}

fn wm_pos_label(pos: WatermarkPosition) -> &'static str {
    match pos {
        WatermarkPosition::Center => "Center",
        WatermarkPosition::Tile => "Tiled across page",
        WatermarkPosition::TopLeft => "Top left",
        WatermarkPosition::TopCenter => "Top center",
        WatermarkPosition::TopRight => "Top right",
        WatermarkPosition::BottomLeft => "Bottom left",
        WatermarkPosition::BottomCenter => "Bottom center",
        WatermarkPosition::BottomRight => "Bottom right",
    }
}

fn pn_pos_label(pos: PageNumberPos) -> &'static str {
    match pos {
        PageNumberPos::BottomCenter => "Bottom center",
        PageNumberPos::BottomRight => "Bottom right",
        PageNumberPos::BottomLeft => "Bottom left",
        PageNumberPos::TopCenter => "Top center",
        PageNumberPos::TopRight => "Top right",
        PageNumberPos::TopLeft => "Top left",
        PageNumberPos::BottomOutside => "Bottom outside (book)",
        PageNumberPos::TopOutside => "Top outside (book)",
    }
}

fn num_style_label(st: NumberStyle) -> &'static str {
    match st {
        NumberStyle::Arabic => "1, 2, 3",
        NumberStyle::RomanLower => "i, ii, iii",
        NumberStyle::RomanUpper => "I, II, III",
        NumberStyle::AlphaLower => "a, b, c",
        NumberStyle::AlphaUpper => "A, B, C",
    }
}
