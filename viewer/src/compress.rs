//! The Compress dialog: saving a smaller copy, either losslessly or by
//! shrinking images with a choice of quality.
//!
//! The copy includes unsaved changes. Lossless compression (duplicates
//! merged, streams recompressed, JPEGs optimized) is the default; choosing
//! High, Medium, Low or Custom image quality downsamples oversized photos to
//! the target DPI and re-encodes them with MozJPEG (only when smaller than
//! lossless), leaving text, vectors, links and forms untouched. Brotli, which
//! older readers can't open, is off by default and shows a warning when ticked.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};
use k_pdf::compress::{CompressOptions, CompressReport, ImageQuality};

/// Readers known to open Brotli-compressed PDFs, and some that can't.
pub const BROTLI_WARNING: &str = "Brotli makes the file a PDF 2.0 file using a 2026 extension. \
Only recent readers can open it, such as current Chrome and Firefox (PDFium, pdf.js) and MuPDF. \
Many others will refuse it or show blank pages: older versions of Acrobat and Foxit, \
Linux viewers built on Poppler (Evince, Okular), many phone apps and printers. \
It is also no longer valid PDF/A. Keep the original if you share the file.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum QualityChoice {
    Lossless,
    High,
    Medium,
    Low,
    Custom,
}

impl QualityChoice {
    const ALL: [QualityChoice; 5] = [
        QualityChoice::Lossless,
        QualityChoice::High,
        QualityChoice::Medium,
        QualityChoice::Low,
        QualityChoice::Custom,
    ];

    fn label(self) -> &'static str {
        match self {
            QualityChoice::Lossless => "Lossless (keep original quality)",
            QualityChoice::High => "High — Print quality (up to 300 DPI)",
            QualityChoice::Medium => "Medium — Reading & sharing (up to 150 DPI)",
            QualityChoice::Low => "Low — Smallest file for web & email (up to 96 DPI)",
            QualityChoice::Custom => "Custom resolution & JPEG quality…",
        }
    }

    fn note(self) -> &'static str {
        match self {
            QualityChoice::Lossless => {
                "Pixel-for-pixel identical: nothing is lost, not even image quality."
            }
            QualityChoice::High => {
                "Caps oversized photos at 300 DPI (JPEG 88). Practically indistinguishable in print; text, vectors and links stay razor-sharp."
            }
            QualityChoice::Medium => {
                "Caps photos at 150 DPI (JPEG 75). Usually 50–85% smaller on photo-heavy or scanned PDFs; text, vectors and links stay untouched."
            }
            QualityChoice::Low => {
                "Caps photos at 96 DPI (JPEG 58) for the smallest file size. Text, vectors, masks and 1-bit scans stay crisp and untouched."
            }
            QualityChoice::Custom => {
                "Set your own maximum DPI (or keep original pixel dimensions) and JPEG quality. Images are never upscaled or enlarged."
            }
        }
    }
}

pub enum State {
    Closed,
    /// Choosing the options.
    Options,
    /// Running: the file being written.
    Working(std::path::PathBuf),
    Done { target: std::path::PathBuf, before: u64, report: CompressReport, brotli: bool },
}

pub struct Compress {
    pub state: State,
    quality: QualityChoice,
    custom_limit_dpi: bool,
    custom_dpi: u16,
    custom_jpeg_quality: u8,
    jpeg: bool,
    brotli: bool,
}

impl Default for Compress {
    fn default() -> Self {
        Compress {
            state: State::Closed,
            quality: QualityChoice::Lossless,
            custom_limit_dpi: true,
            custom_dpi: 150,
            custom_jpeg_quality: 75,
            jpeg: true,
            brotli: false,
        }
    }
}

/// What the user asked for in the dialog.
pub enum Action {
    /// Pick where to save, then compress.
    Start(CompressOptions),
    /// Open the compressed file.
    Open(std::path::PathBuf),
}

impl Compress {
    /// Whether Brotli is ticked.
    pub fn brotli_chosen(&self) -> bool {
        self.brotli
    }

    pub fn open(&mut self) {
        if !matches!(self.state, State::Working(_)) {
            self.state = State::Options;
        }
    }

    fn selected_image_quality(&self) -> ImageQuality {
        match self.quality {
            QualityChoice::Lossless => ImageQuality::Lossless,
            QualityChoice::High => ImageQuality::High,
            QualityChoice::Medium => ImageQuality::Medium,
            QualityChoice::Low => ImageQuality::Low,
            QualityChoice::Custom => ImageQuality::Custom {
                max_dpi: if self.custom_limit_dpi { self.custom_dpi } else { 0 },
                jpeg_quality: self.custom_jpeg_quality,
            },
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<Action> {
        if matches!(self.state, State::Closed) {
            return None;
        }
        let mut action = None;
        let mut close = false;
        let modal = crate::theme::modal("compress").show(ctx, |ui| {
            ui.set_width(470.0);
            let p = crate::theme::palette(ui);
            ui.heading("Compress");
            ui.add_space(6.0);
            match &self.state {
                State::Closed => {}
                State::Options => {
                    ui.label("Save a smaller copy of this PDF (unsaved changes are included).");
                    ui.add_space(10.0);

                    // --- Image quality selector ---
                    ui.label(RichText::new("Image quality").strong());
                    ui.add_space(4.0);
                    egui::ComboBox::from_id_salt("compress-image-quality")
                        .width(ui.available_width())
                        .selected_text(self.quality.label())
                        .show_ui(ui, |ui| {
                            for choice in QualityChoice::ALL {
                                ui.selectable_value(&mut self.quality, choice, choice.label());
                            }
                        });
                    ui.add_space(4.0);
                    ui.label(RichText::new(self.quality.note()).size(12.0).color(p.weak));

                    if self.quality == QualityChoice::Custom {
                        ui.add_space(8.0);
                        egui::Frame::new()
                            .fill(p.hover)
                            .stroke(Stroke::new(1.0, p.border))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.checkbox(&mut self.custom_limit_dpi, "Limit image resolution (DPI)");
                                ui.add_enabled_ui(self.custom_limit_dpi, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label("Max DPI:");
                                        ui.add(egui::Slider::new(&mut self.custom_dpi, 72..=300).suffix(" DPI"));
                                    });
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label("JPEG quality:");
                                    ui.add(egui::Slider::new(&mut self.custom_jpeg_quality, 30..=95));
                                });
                            });
                    }

                    ui.add_space(10.0);
                    ui.label(RichText::new("Always done").strong());
                    ui.label("• identical parts (fonts, images, form appearances) stored once");
                    ui.label("• streams recompressed as tightly as possible");
                    ui.add_space(6.0);
                    if self.quality == QualityChoice::Lossless {
                        ui.checkbox(&mut self.jpeg, "Optimize photos (JPEG)")
                            .on_hover_text("Re-encodes the same image data more efficiently: identical pixels, often 10–15% smaller");
                    }
                    ui.checkbox(&mut self.brotli, "Brotli compression (not compatible with many readers)")
                        .on_hover_text("Smaller still, using PDF 2.0's new Brotli extension");
                    if self.brotli {
                        ui.add_space(4.0);
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(230, 140, 0, 40))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(230, 140, 0)))
                            .corner_radius(4.0)
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.label(RichText::new("⚠ Many PDF readers can't open these files").strong().color(Color32::from_rgb(230, 140, 0)));
                                ui.label(BROTLI_WARNING);
                            });
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let label = if self.brotli { "Compress with Brotli and save as…" } else { "Compress and save as…" };
                        if crate::theme::primary_button(ui, label).clicked() {
                            action = Some(Action::Start(CompressOptions {
                                jpeg: self.jpeg,
                                brotli: self.brotli,
                                images: self.selected_image_quality(),
                                ..CompressOptions::best()
                            }));
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                }
                State::Working(target) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Compressing into {}…", file_name(target)));
                    });
                    ui.weak("Large files with many images can take a while.");
                }
                State::Done { target, before, report, brotli } => {
                    let pct = 100.0 * (1.0 - report.size as f64 / (*before).max(1) as f64);
                    let line = if pct >= 0.05 {
                        format!("{} to {} ({pct:.1}% smaller)", size(*before), size(report.size))
                    } else {
                        format!("{} to {} (it was already as small as it gets)", size(*before), size(report.size))
                    };
                    ui.label(format!("Saved {}", file_name(target)));
                    ui.label(RichText::new(line).strong());
                    let mut parts = Vec::new();
                    if report.images_shrunk > 0 {
                        parts.push(format!("{} images shrunk", report.images_shrunk));
                    }
                    if report.duplicates > 0 {
                        parts.push(format!("{} duplicates merged", report.duplicates));
                    }
                    if report.jpegs > 0 {
                        parts.push(format!("{} photos optimized", report.jpegs));
                    }
                    parts.push(format!("{} parts recompressed", report.streams));
                    ui.weak(parts.join(", "));
                    if *brotli {
                        ui.add_space(4.0);
                        if report.brotli_streams > 0 {
                            ui.colored_label(
                                Color32::from_rgb(230, 140, 0),
                                "⚠ Uses Brotli: only recent PDF readers can open this copy.",
                            );
                        } else {
                            ui.weak("Brotli didn't make anything smaller, so it wasn't used: every reader can open this copy.");
                        }
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if crate::theme::primary_button(ui, "Open it").clicked() {
                            action = Some(Action::Open(target.clone()));
                        }
                        if ui.button("Close").clicked() {
                            close = true;
                        }
                    });
                }
            }
        });
        let working = matches!(self.state, State::Working(_));
        if (close || modal.should_close()) && !working {
            self.state = State::Closed;
        }
        if action.is_some() {
            self.state = State::Closed;
        }
        action
    }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.2} MB", b as f64 / (1 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{b} bytes"),
    }
}
