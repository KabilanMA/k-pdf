//! Text recognition (OCR) models dialog: choose which OCR model to use,
//! inspect model metadata, configure a custom model folder, and download
//! models (including PP-OCRv6 Mobile) directly with SHA-256 verification.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use k_pdf::ocr::{self, ModelId, ModelSpec, OcrSettings};

use crate::{compress, theme};

/// Actions the OCR dialog asks of the viewer.
pub enum Action {
    /// Open the OS folder picker for the custom models directory.
    BrowseDir(Option<PathBuf>),
    /// The active model or folder changed (or a download finished): reload OCR.
    Changed(OcrSettings),
}

#[derive(Clone)]
struct Progress {
    model: ModelId,
    target_dir: PathBuf,
    file_index: usize,
    file_count: usize,
    file_name: String,
    downloaded: u64,
    total: u64,
    verifying: bool,
    done: Option<Result<(), String>>,
}

struct Download {
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
}

pub struct OcrDialog {
    open: bool,
    settings: OcrSettings,
    /// Model currently inspected in the dropdown.
    selected: ModelId,
    /// Editable custom directory path text (empty = default search locations).
    dir_input: String,
    download: Option<Download>,
    message: Option<(bool, String)>,
}

impl Default for OcrDialog {
    fn default() -> Self {
        let settings = OcrSettings::load();
        let selected = settings.model;
        let dir_input = settings.custom_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        OcrDialog { open: false, settings, selected, dir_input, download: None, message: None }
    }
}

impl OcrDialog {
    pub fn open(&mut self) {
        self.settings = OcrSettings::load();
        self.selected = ocr::find_active_model(&self.settings).map_or(self.settings.model, |(_, id)| id);
        self.dir_input = self.settings.custom_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        self.message = None;
        self.open = true;
    }

    /// Sets the custom directory chosen from the OS folder dialog.
    pub fn set_custom_dir(&mut self, dir: PathBuf) -> Option<Action> {
        self.dir_input = dir.display().to_string();
        self.apply_dir_input()
    }

    /// Polls any background download, even when the modal is closed.
    pub fn poll(&mut self) -> Option<Action> {
        let done = {
            let dl = self.download.as_ref()?;
            let guard = dl.progress.lock().unwrap_or_else(|e| e.into_inner());
            guard.done.clone().map(|res| (guard.model, guard.target_dir.clone(), res))
        };
        let (model, dir, result) = done?;
        self.download = None;
        match result {
            Ok(()) => {
                self.settings.model = model;
                self.selected = model;
                if let Err(e) = self.settings.save() {
                    self.message = Some((true, format!("Downloaded, but could not save settings: {e}")));
                } else {
                    self.message = Some((
                        false,
                        format!("{} downloaded to {} and enabled.", model.spec().name, dir.display()),
                    ));
                }
                Some(Action::Changed(self.settings.clone()))
            }
            Err(e) => {
                self.message = Some((true, e));
                None
            }
        }
    }

    fn effective_custom_dir(&self) -> Option<PathBuf> {
        let trimmed = self.dir_input.trim();
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    }

    fn apply_dir_input(&mut self) -> Option<Action> {
        let custom = self.effective_custom_dir();
        if custom == self.settings.custom_dir {
            return None;
        }
        self.settings.custom_dir = custom;
        // If the newly selected folder directly contains a model (and not the
        // currently selected one), switch to it automatically.
        if let Some(dir) = &self.settings.custom_dir
            && !self.selected.spec().is_present_in(dir)
            && let Some(id) = ModelId::ALL.into_iter().find(|id| id.spec().is_present_in(dir))
        {
            self.selected = id;
            self.settings.model = id;
        } else if ocr::find_model(self.selected, self.settings.custom_dir.as_deref()).is_none()
            && let Some((_, id)) = ocr::find_active_model(&self.settings)
        {
            self.selected = id;
            self.settings.model = id;
        }
        if let Err(e) = self.settings.save() {
            self.message = Some((true, format!("Could not save model folder: {e}")));
            return None;
        }
        self.message = Some((false, "Model folder updated.".into()));
        Some(Action::Changed(self.settings.clone()))
    }

    fn start_download(&mut self, ctx: &egui::Context, id: ModelId) {
        if self.download.is_some() {
            return;
        }
        let target_dir = match self.effective_custom_dir().or_else(ocr::user_models_dir) {
            Some(d) => d,
            None => {
                self.message = Some((true, "Could not determine a folder to save models in. Set a custom model folder above.".into()));
                return;
            }
        };
        // Persist custom dir if the user typed one before clicking Download.
        if self.effective_custom_dir() != self.settings.custom_dir {
            self.settings.custom_dir = self.effective_custom_dir();
            let _ = self.settings.save();
        }
        let spec = id.spec();
        let progress = Arc::new(Mutex::new(Progress {
            model: id,
            target_dir: target_dir.clone(),
            file_index: 0,
            file_count: spec.files.len(),
            file_name: spec.files.first().map_or("", |f| f.name).into(),
            downloaded: 0,
            total: spec.total_bytes(),
            verifying: false,
            done: None,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let p_bg = progress.clone();
        let c_bg = cancel.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = download_model(spec, &target_dir, &p_bg, &c_bg, &ctx_bg);
            {
                let mut g = p_bg.lock().unwrap_or_else(|e| e.into_inner());
                g.done = Some(res);
            }
            ctx_bg.request_repaint();
        });
        self.message = None;
        self.download = Some(Download { progress, cancel });
    }

    fn delete_model_files(&mut self, id: ModelId) -> Option<Action> {
        let dir = ocr::find_model(id, self.settings.custom_dir.as_deref())?;
        let spec = id.spec();
        for f in spec.files {
            // Keep shared files (such as PP-OCRv6_det_small.onnx) when another
            // installed model in the same folder still needs them.
            let still_used = ModelId::ALL.into_iter().any(|other| {
                other != id
                    && other.spec().is_present_in(&dir)
                    && other.spec().files.iter().any(|of| of.name == f.name)
            });
            if still_used {
                continue;
            }
            let path = dir.join(f.name);
            if path.is_file()
                && let Err(e) = std::fs::remove_file(&path)
            {
                self.message = Some((true, format!("Could not remove {}: {e}", path.display())));
                return None;
            }
        }
        self.message = Some((false, format!("Removed {} from {}.", spec.name, dir.display())));
        Some(Action::Changed(self.settings.clone()))
    }

    /// Shows the modal dialog if open.
    pub fn show(&mut self, ctx: &egui::Context, child_dialog_open: bool) -> Option<Action> {
        if !self.open {
            return None;
        }
        let mut action = None;
        let mut close = false;
        let custom_dir = self.effective_custom_dir();
        let default_dir = ocr::user_models_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "default models folder".into());
        let active_resolved = ocr::find_active_model(&self.settings);

        let modal = theme::modal("ocr-models").show(ctx, |ui| {
            ui.set_width(520.0);
            let p = theme::palette(ui);

            ui.heading("Text recognition (OCR) models");
            ui.add_space(4.0);
            ui.label(
                RichText::new("Used to search and select text in scanned pages, photos, and images.")
                    .color(p.weak)
                    .size(13.0),
            );
            ui.add_space(12.0);

            // --- Model location ---
            ui.label(RichText::new("Model folder").strong());
            ui.add_space(4.0);
            let busy = self.download.is_some();
            ui.horizontal(|ui| {
                let field_w = (ui.available_width() - if custom_dir.is_some() { 150.0 } else { 88.0 }).max(160.0);
                let resp = ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut self.dir_input)
                        .hint_text(&default_dir)
                        .desired_width(field_w),
                );
                if resp.lost_focus() && let Some(a) = self.apply_dir_input() {
                    action = Some(a);
                }
                if ui.add_enabled(!busy, egui::Button::new("Browse…")).clicked() {
                    action = Some(Action::BrowseDir(custom_dir.clone().or_else(ocr::user_models_dir)));
                }
                if custom_dir.is_some()
                    && ui
                        .add_enabled(!busy, egui::Button::new("Reset"))
                        .on_hover_text("Use the default model folder")
                        .clicked()
                {
                    self.dir_input.clear();
                    if let Some(a) = self.apply_dir_input() {
                        action = Some(a);
                    }
                }
            });
            let location_note = match &custom_dir {
                Some(d) if d.is_dir() => format!("Searching and downloading in {}", d.display()),
                Some(d) => format!("Folder doesn't exist yet (will be created when downloading): {}", d.display()),
                None => format!("Default location: {default_dir} (or K_PDF_OCR_MODELS / bundled models)"),
            };
            ui.label(RichText::new(location_note).size(11.5).color(p.weak));
            ui.add_space(12.0);

            // --- Model dropdown ---
            ui.label(RichText::new("OCR model").strong());
            ui.add_space(4.0);
            let selected_spec = self.selected.spec();
            let installed_for = |id: ModelId| ocr::find_model(id, custom_dir.as_deref());
            let label_for = |id: ModelId| {
                let s = id.spec();
                if installed_for(id).is_some() {
                    format!("{}  [Installed]", s.name)
                } else {
                    format!("{}  ({})", s.name, compress::size(s.total_bytes()))
                }
            };
            ui.add_enabled_ui(!busy, |ui| {
                egui::ComboBox::from_id_salt("ocr-model-select")
                    .width(ui.available_width())
                    .selected_text(label_for(self.selected))
                    .show_ui(ui, |ui| {
                        for id in ModelId::ALL {
                            if ui.selectable_value(&mut self.selected, id, label_for(id)).clicked() {
                                self.message = None;
                            }
                        }
                    });
            });
            ui.add_space(8.0);

            // --- Model metadata card ---
            let installed_dir = installed_for(self.selected);
            let is_active = active_resolved.as_ref().is_some_and(|(_, id)| *id == self.selected);
            egui::Frame::new()
                .fill(p.hover)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(selected_spec.summary);
                    ui.add_space(6.0);
                    let status_text = match (&installed_dir, is_active) {
                        (Some(dir), true) => format!("Active — installed in {}", dir.display()),
                        (Some(dir), false) => format!("Installed in {}", dir.display()),
                        (None, _) => "Not downloaded yet".into(),
                    };
                    let status_color = if is_active {
                        p.accent
                    } else if installed_dir.is_some() {
                        p.text
                    } else {
                        p.weak
                    };
                    meta_row(ui, "Status", &status_text, Some(status_color));
                    meta_row(ui, "Languages", selected_spec.languages, None);
                    meta_row(
                        ui,
                        "Download size",
                        &format!("{} ({} files, SHA-256 verified)", compress::size(selected_spec.total_bytes()), selected_spec.files.len()),
                        None,
                    );
                    meta_row(ui, "Architecture", selected_spec.architecture, None);
                    meta_row(ui, "License", selected_spec.license, None);
                    meta_row(ui, "Source", selected_spec.source, None);
                    let files_str: Vec<String> = selected_spec
                        .files
                        .iter()
                        .map(|f| format!("{} ({})", f.name, compress::size(f.bytes)))
                        .collect();
                    meta_row(ui, "Files", &files_str.join(", "), None);
                });

            // --- Download progress ---
            if let Some(dl) = &self.download {
                let prog = dl.progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
                ui.add_space(10.0);
                let frac = if prog.total > 0 { (prog.downloaded as f32 / prog.total as f32).clamp(0.0, 1.0) } else { 0.0 };
                let text = if prog.verifying {
                    format!("Verifying SHA-256 of {}…", prog.file_name)
                } else {
                    format!(
                        "Downloading {} ({}/{}) — {} / {}",
                        prog.file_name,
                        prog.file_index + 1,
                        prog.file_count,
                        compress::size(prog.downloaded),
                        compress::size(prog.total),
                    )
                };
                ui.add(egui::ProgressBar::new(frac).text(text).animate(true));
                ctx.request_repaint_after(Duration::from_millis(80));
            }

            // --- Feedback message ---
            if let Some((is_err, msg)) = &self.message {
                ui.add_space(8.0);
                ui.colored_label(if *is_err { p.danger } else { p.accent }, msg);
            }

            ui.add_space(12.0);

            // --- Bottom buttons ---
            ui.horizontal(|ui| {
                if let Some(dl) = &self.download {
                    if ui.button("Cancel download").clicked() {
                        dl.cancel.store(true, Ordering::Relaxed);
                    }
                } else if installed_dir.is_none() {
                    let label = format!("Download ({})", compress::size(selected_spec.total_bytes()));
                    if theme::primary_button(ui, &label).clicked() {
                        self.start_download(ctx, self.selected);
                    }
                } else {
                    if !is_active {
                        if theme::primary_button(ui, "Use this model").clicked() {
                            self.settings.model = self.selected;
                            if let Err(e) = self.settings.save() {
                                self.message = Some((true, format!("Could not save model choice: {e}")));
                            } else {
                                self.message = Some((false, format!("Switched to {}.", selected_spec.name)));
                                action = Some(Action::Changed(self.settings.clone()));
                            }
                        }
                    } else {
                        ui.label(RichText::new("Currently active").color(p.accent));
                    }
                    // Allow deleting only from user-writable folders (user data or custom folder).
                    let deletable = installed_dir.as_ref().is_some_and(|d| {
                        custom_dir.as_ref() == Some(d) || ocr::user_models_dir().as_ref() == Some(d)
                    });
                    if deletable
                        && ui
                            .button("Remove files")
                            .on_hover_text("Delete this model's downloaded files to free disk space")
                            .clicked()
                        && let Some(a) = self.delete_model_files(self.selected)
                    {
                        action = Some(a);
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
        });

        if close || (!child_dialog_open && modal.should_close()) {
            self.open = false;
        }
        action
    }
}

fn meta_row(ui: &mut egui::Ui, label: &str, value: &str, color: Option<egui::Color32>) {
    let p = theme::palette(ui);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(96.0, 0.0),
            egui::Layout::left_to_right(egui::Align::TOP),
            |ui| {
                ui.set_min_width(96.0);
                ui.label(RichText::new(label).size(12.0).color(p.weak));
            },
        );
        ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            let mut rt = RichText::new(value).size(12.0);
            if let Some(c) = color {
                rt = rt.color(c);
            }
            ui.add(egui::Label::new(rt).wrap());
        });
    });
    ui.add_space(2.0);
}

/// Downloads all files for `spec` into `dir`, updating `progress`, verifying
/// each file's SHA-256, and renaming `.part` files into place atomically.
fn download_model(
    spec: &ModelSpec,
    dir: &Path,
    progress: &Arc<Mutex<Progress>>,
    cancel: &Arc<AtomicBool>,
    ctx: &egui::Context,
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let mut completed_bytes: u64 = 0;

    for (idx, file) in spec.files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Download cancelled.".into());
        }
        let dest = dir.join(file.name);
        {
            let mut g = progress.lock().unwrap_or_else(|e| e.into_inner());
            g.file_index = idx;
            g.file_name = file.name.into();
            g.verifying = false;
            g.downloaded = completed_bytes;
        }
        ctx.request_repaint();

        // Already present and valid: skip re-downloading.
        if dest.is_file() && ocr::verify_file_sha256(&dest, file.sha256).unwrap_or(false) {
            completed_bytes += file.bytes;
            continue;
        }

        let part = dir.join(format!("{}.{}.part", file.name, std::process::id()));
        let _ = std::fs::remove_file(&part);

        let mut child = spawn_downloader(file.url, &part)?;
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&part);
                return Err("Download cancelled.".into());
            }
            let partial = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            {
                let mut g = progress.lock().unwrap_or_else(|e| e.into_inner());
                g.downloaded = (completed_bytes + partial).min(g.total);
            }
            ctx.request_repaint();
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        let _ = std::fs::remove_file(&part);
                        return Err(format!("Could not download {} (network tool exited with {status}).", file.name));
                    }
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(80)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = std::fs::remove_file(&part);
                    return Err(format!("Could not download {}: {e}", file.name));
                }
            }
        }

        {
            let mut g = progress.lock().unwrap_or_else(|e| e.into_inner());
            g.downloaded = (completed_bytes + file.bytes).min(g.total);
            g.verifying = true;
        }
        ctx.request_repaint();

        let ok = ocr::verify_file_sha256(&part, file.sha256)
            .map_err(|e| format!("Could not read downloaded {}: {e}", file.name))?;
        if !ok {
            let _ = std::fs::remove_file(&part);
            return Err(format!("{} did not match its expected SHA-256 checksum.", file.name));
        }

        if let Err(e) = std::fs::rename(&part, &dest) {
            let _ = std::fs::remove_file(&part);
            return Err(format!("Could not save {}: {e}", dest.display()));
        }
        completed_bytes += file.bytes;
    }
    Ok(())
}

/// Starts `curl` (present on Linux, macOS, and Windows 10/11), falling back to
/// `wget` if `curl` is not installed.
fn spawn_downloader(url: &str, dest: &Path) -> Result<std::process::Child, String> {
    let curl = k_pdf::tts::silent_command("curl")
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match curl {
        Ok(child) => Ok(child),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => k_pdf::tts::silent_command("wget")
            .args(["-q", "-O"])
            .arg(dest)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Could not download models: neither `curl` nor `wget` was found on this system.".into()),
        Err(e) => Err(format!("Could not start `curl` to download models: {e}")),
    }
}
