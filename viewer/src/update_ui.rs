//! In-app self-update dialog and silent background update checker.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use k_pdf::update::{self, CheckResult, InstallTarget, ReleaseInfo, UpdateSettings, UpdateStage, Version};

use crate::{compress, theme};

/// Actions requested of the viewer by the updater UI.
pub enum Action {
    /// Start downloading and applying `release` (viewer supplies open file paths to reopen).
    StartInstall(Box<ReleaseInfo>),
    /// Update is installed (or OS handoff started); close the app cleanly and
    /// relaunch `exe` if `!handoff_started`.
    Restart { exe: PathBuf, handoff_started: bool },
}

enum State {
    Idle,
    Checking,
    UpToDate { latest: Version },
    Available(ReleaseInfo),
    Installing { release: ReleaseInfo, stage: UpdateStage },
    Error(String),
}

struct CheckJob {
    silent: bool,
    result: Arc<Mutex<Option<Result<CheckResult, String>>>>,
}

struct InstallJob {
    release: ReleaseInfo,
    stage: Arc<Mutex<UpdateStage>>,
    done: Arc<Mutex<Option<Result<UpdateStage, String>>>>,
    cancel: Arc<AtomicBool>,
}

pub struct UpdateDialog {
    open: bool,
    settings: UpdateSettings,
    state: State,
    /// Non-skipped available release shown as a subtle toolbar badge.
    badge: Option<ReleaseInfo>,
    check_job: Option<CheckJob>,
    install_job: Option<InstallJob>,
    install_target: Option<InstallTarget>,
    confirm_unsaved: bool,
}

impl Default for UpdateDialog {
    fn default() -> Self {
        UpdateDialog {
            open: false,
            settings: UpdateSettings::load(),
            state: State::Idle,
            badge: None,
            check_job: None,
            install_job: None,
            install_target: InstallTarget::detect().ok(),
            confirm_unsaved: false,
        }
    }
}

impl UpdateDialog {
    /// Kicks off a silent background check on startup if `auto_check` is enabled
    /// and enough time has passed since the last check.
    pub fn maybe_auto_check(&mut self, ctx: &egui::Context) {
        if self.settings.should_auto_check() && self.check_job.is_none() && self.install_job.is_none() {
            self.start_check(ctx, true);
        }
    }

    /// Opens the Update modal and checks for updates unless an install is
    /// already running or an available release is already loaded.
    pub fn open(&mut self, ctx: &egui::Context) {
        self.open = true;
        self.confirm_unsaved = false;
        if self.install_job.is_none() && self.check_job.is_none() {
            if let Some(rel) = self.badge.clone() {
                self.state = State::Available(rel);
            } else {
                self.start_check(ctx, false);
            }
        }
    }

    /// Non-skipped newer release, if one is ready to announce in the toolbar.
    pub fn available_badge(&self) -> Option<&ReleaseInfo> {
        self.badge.as_ref()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    fn start_check(&mut self, ctx: &egui::Context, silent: bool) {
        let result = Arc::new(Mutex::new(None));
        let res_bg = result.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let r = update::check_for_updates();
            *res_bg.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            ctx_bg.request_repaint();
        });
        if !silent || matches!(self.state, State::Idle) {
            self.state = State::Checking;
        }
        self.check_job = Some(CheckJob { silent, result });
    }

    /// Begins downloading, verifying, and installing `release` in the background.
    pub fn start_install(&mut self, ctx: &egui::Context, release: ReleaseInfo, reopen_files: Vec<PathBuf>) {
        if self.install_job.is_some() {
            return;
        }
        let initial = UpdateStage::Downloading { downloaded: 0, total: release.asset.size };
        let stage = Arc::new(Mutex::new(initial.clone()));
        let done = Arc::new(Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        let stage_bg = stage.clone();
        let done_bg = done.clone();
        let cancel_bg = cancel.clone();
        let ctx_bg = ctx.clone();
        let rel_bg = release.clone();
        std::thread::spawn(move || {
            let res = update::download_and_apply(&rel_bg, &reopen_files, &cancel_bg, |st| {
                *stage_bg.lock().unwrap_or_else(|e| e.into_inner()) = st;
                ctx_bg.request_repaint();
            });
            *done_bg.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
            ctx_bg.request_repaint();
        });
        self.state = State::Installing { release: release.clone(), stage: initial };
        self.install_job = Some(InstallJob { release, stage, done, cancel });
        self.confirm_unsaved = false;
    }

    /// Polls background check and install jobs. Call every frame.
    pub fn poll(&mut self) -> Option<Action> {
        if let Some(job) = &self.check_job {
            let taken = job.result.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(res) = taken {
                let silent = job.silent;
                self.check_job = None;
                self.settings.last_check = update::now_unix();
                let _ = self.settings.save();
                match res {
                    Ok(CheckResult::Available(rel)) => {
                        if !self.settings.is_skipped(&rel.version) {
                            self.badge = Some(rel.clone());
                        }
                        if !silent || self.open {
                            self.state = State::Available(rel);
                        } else {
                            self.state = State::Idle;
                        }
                    }
                    Ok(CheckResult::UpToDate { latest, .. }) => {
                        self.badge = None;
                        if !silent || self.open {
                            self.state = State::UpToDate { latest };
                        } else {
                            self.state = State::Idle;
                        }
                    }
                    Err(e) => {
                        if !silent || self.open {
                            self.state = State::Error(e);
                        } else {
                            self.state = State::Idle;
                        }
                    }
                }
            }
        }

        if let Some(job) = &self.install_job {
            let cur_stage = job.stage.lock().unwrap_or_else(|e| e.into_inner()).clone();
            self.state = State::Installing { release: job.release.clone(), stage: cur_stage };
            let finished = job.done.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(res) = finished {
                self.install_job = None;
                match res {
                    Ok(UpdateStage::ReadyToRestart { relaunch_exe, handoff_started }) => {
                        self.badge = None;
                        self.open = false;
                        return Some(Action::Restart { exe: relaunch_exe, handoff_started });
                    }
                    Ok(_) => {}
                    Err(e) => {
                        self.state = State::Error(e);
                    }
                }
            }
        }
        None
    }

    /// Shows the Update modal when open. `unsaved_names` lists any tabs with
    /// unsaved edits so the user isn't surprised before restarting.
    pub fn show(&mut self, ctx: &egui::Context, unsaved_names: &[String]) -> Option<Action> {
        if !self.open {
            return None;
        }
        let mut action = None;
        let mut close = false;
        let current = Version::current();
        let busy = self.install_job.is_some();

        let modal = theme::modal("app-update").show(ctx, |ui| {
            ui.set_width(500.0);
            let p = theme::palette(ui);

            ui.heading("Software update");
            ui.add_space(4.0);
            let loc = self
                .install_target
                .as_ref()
                .map(InstallTarget::display_location)
                .unwrap_or_else(|| "current installation".into());
            ui.label(
                RichText::new(format!("Installed: k-pdf v{current}  ·  {loc}"))
                    .size(12.5)
                    .color(p.weak),
            );
            ui.add_space(12.0);

            match &self.state {
                State::Idle | State::Checking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking GitHub Releases for a newer version…");
                    });
                    ctx.request_repaint_after(Duration::from_millis(80));
                }
                State::UpToDate { latest } => {
                    egui::Frame::new()
                        .fill(p.hover)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(format!("k-pdf v{current} is up to date.")).strong().color(p.accent));
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("Latest published release is v{latest}."))
                                    .size(12.5)
                                    .color(p.weak),
                            );
                        });
                }
                State::Available(rel) => {
                    let rel = rel.clone();
                    egui::Frame::new()
                        .fill(p.hover)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!("{} is available (you have v{current})", rel.title))
                                    .strong()
                                    .size(14.5),
                            );
                            ui.add_space(4.0);
                            let mut meta = format!("{} ({})", rel.asset.name, compress::size(rel.asset.size));
                            if !rel.published_at.is_empty() {
                                meta.push_str(&format!("  ·  Released {}", rel.published_at));
                            }
                            if rel.checksum_url.is_some() {
                                meta.push_str("  ·  SHA-256 verified");
                            }
                            ui.label(RichText::new(meta).size(12.0).color(p.weak));

                            if !rel.notes.is_empty() {
                                ui.add_space(8.0);
                                ui.separator();
                                ui.add_space(6.0);
                                egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                                    ui.add(egui::Label::new(RichText::new(&rel.notes).size(12.5)).wrap());
                                });
                            }
                        });

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "k-pdf will download the new release, replace this installation in place (keeping your settings, reading positions, OCR models, and voices), and restart.",
                        )
                        .size(12.0)
                        .color(p.weak),
                    );

                    if matches!(self.install_target, Some(InstallTarget::SourceBuild { .. })) {
                        ui.add_space(8.0);
                        ui.colored_label(
                            p.danger,
                            "This copy is running from a source build (target/debug or target/release). Update it with `git pull && cargo build --release --workspace`.",
                        );
                    } else if !unsaved_names.is_empty() {
                        ui.add_space(8.0);
                        ui.colored_label(
                            p.danger,
                            format!(
                                "Unsaved changes in: {}. Save them first or click “Update anyway” to discard them and restart.",
                                unsaved_names.join(", ")
                            ),
                        );
                    }
                }
                State::Installing { release, stage } => {
                    ui.label(RichText::new(format!("Updating to k-pdf v{}…", release.version)).strong());
                    ui.add_space(8.0);
                    let (frac, text) = match stage {
                        UpdateStage::Downloading { downloaded, total } => {
                            let f = if *total > 0 { (*downloaded as f32 / *total as f32).clamp(0.0, 1.0) } else { 0.0 };
                            let label = if *total > 0 {
                                format!(
                                    "Downloading {} — {} / {}",
                                    release.asset.name,
                                    compress::size(*downloaded),
                                    compress::size(*total)
                                )
                            } else {
                                format!("Downloading {} — {}", release.asset.name, compress::size(*downloaded))
                            };
                            (f, label)
                        }
                        UpdateStage::Verifying => (1.0, "Verifying integrity (SHA-256)…".into()),
                        UpdateStage::Extracting => (1.0, "Extracting update archive…".into()),
                        UpdateStage::Installing => (1.0, "Replacing installed files…".into()),
                        UpdateStage::ReadyToRestart { .. } => (1.0, "Restarting k-pdf…".into()),
                    };
                    ui.add(egui::ProgressBar::new(frac).text(text).animate(true));
                    ctx.request_repaint_after(Duration::from_millis(80));
                }
                State::Error(msg) => {
                    ui.colored_label(p.danger, msg);
                }
            }

            ui.add_space(12.0);
            let mut auto = self.settings.auto_check;
            if ui
                .add_enabled(!busy, egui::Checkbox::new(&mut auto, "Check for updates automatically"))
                .changed()
            {
                self.settings.auto_check = auto;
                let _ = self.settings.save();
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if let Some(job) = &self.install_job {
                    if ui.button("Cancel").clicked() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                } else if let State::Available(rel) = &self.state {
                    let rel = rel.clone();
                    let is_source = matches!(self.install_target, Some(InstallTarget::SourceBuild { .. }));
                    if !is_source {
                        let label = if !unsaved_names.is_empty() && self.confirm_unsaved {
                            "Update anyway"
                        } else {
                            "Update and restart"
                        };
                        if theme::primary_button(ui, label).clicked() {
                            if !unsaved_names.is_empty() && !self.confirm_unsaved {
                                self.confirm_unsaved = true;
                            } else {
                                action = Some(Action::StartInstall(Box::new(rel.clone())));
                            }
                        }
                    }
                    if ui.button("Skip this version").clicked() {
                        self.settings.skipped_version = Some(rel.version.to_string());
                        let _ = self.settings.save();
                        self.badge = None;
                        close = true;
                    }
                } else if self.check_job.is_none() && ui.button("Check again").clicked() {
                    self.start_check(ctx, false);
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!busy, egui::Button::new("Close")).clicked() {
                        close = true;
                    }
                });
            });
        });

        if close || (!busy && modal.should_close()) {
            self.open = false;
        }
        action
    }
}
