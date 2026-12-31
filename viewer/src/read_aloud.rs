//! Read Aloud controller, lookahead neural TTS synthesis + audio playback,
//! floating player bar, and downloadable voice-models dialog.
//!
//! - Neural TTS weights (Supertonic 2 or Piper VITS) are loaded lazily on a
//!   background thread only when Read Aloud starts, and dropped when the bar
//!   is closed so baseline viewer memory stays low.
//! - A 2-sentence lookahead channel synthesizes upcoming sentences while the
//!   current sentence plays, keeping transitions gapless and time-to-first-audio
//!   under half a second.
//! - Audio streams directly to `pw-play` / `paplay` / `aplay` on Linux,
//!   `afplay` on macOS, or WinMM on Windows (zero extra C library links).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use eframe::egui::{self, Align2, CornerRadius, Margin, Pos2, Rect, RichText, Stroke};
use k_pdf::read::{PageInput, ReadMode, SpeechUnit, UnitKind, plan_document, unit_for_char, unit_for_page, unit_for_point};
use k_pdf::tts::{
    self, SUPERTONIC_SPEAKERS, SynthesizedAudio, TtsEngine, TtsSettings, VoiceModelId, VoiceModelSpec,
};
use k_pdf::{TextChar, TextExtractor};

use crate::icons::{self, Icon};
use crate::{compress, password, theme};

/// Where to start reading when launching Read Aloud.
#[derive(Clone, Debug)]
pub enum StartTarget {
    /// Start from the first unit on or after this 0-based page position.
    Page(usize),
    /// Start from the unit containing this `(page_pos, char_index)`.
    Char(usize, usize),
    /// Start from the unit nearest this `(page_pos, x, y)` in display points.
    Point(usize, f32, f32),
}

/// Information needed to extract text for a tab in the background.
pub struct PlanSource {
    pub tab_id: u64,
    pub files: Vec<PathBuf>,
    pub order: Vec<usize>,
    pub sources: Vec<(usize, usize)>,
    pub page_sizes: Vec<(f32, f32)>,
    pub cached_chars: HashMap<usize, Arc<Vec<TextChar>>>,
}

/// Actions the Read Aloud UI asks of the viewer.
pub enum Action {
    /// Plan the active tab's text and start reading at `target`.
    Start(StartTarget),
    /// Scroll the active tab so `(page_pos, rect)` is visible.
    ScrollTo(usize, [f32; 4]),
    /// Open the in-app folder chooser for the custom voices directory.
    BrowseVoicesDir(Option<PathBuf>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlayState {
    Idle,
    Planning,
    LoadingVoice,
    Speaking,
    Paused,
}

struct SharedStatus {
    state: PlayState,
    unit_idx: usize,
    engine_label: String,
    using_system_fallback: bool,
    error: Option<String>,
}

struct LoadedEngine {
    dir: PathBuf,
    id: VoiceModelId,
    engine: TtsEngine,
}

enum SynthCmd {
    Speak {
        units: Arc<Vec<SpeechUnit>>,
        start_idx: usize,
        settings: TtsSettings,
        stop: Arc<AtomicBool>,
    },
    Unload,
}

/// Page position + display-point highlight rectangles for the spoken sentence.
pub type PageHighlights = (usize, Vec<[f32; 4]>);

struct PlanResult {
    tab_id: u64,
    units: Vec<SpeechUnit>,
    target: StartTarget,
}

#[derive(Clone)]
struct DownloadProgress {
    model: VoiceModelId,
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
    progress: Arc<Mutex<DownloadProgress>>,
    cancel: Arc<AtomicBool>,
}

pub struct ReadAloud {
    open: bool,
    tab_id: Option<u64>,
    settings: TtsSettings,
    units: Arc<Vec<SpeechUnit>>,
    /// Index of the current / paused speech unit.
    current_idx: usize,
    /// Last unit we auto-scrolled to (so we scroll once per sentence change).
    last_scrolled_idx: Option<usize>,
    /// Background document planning job.
    planning: Option<mpsc::Receiver<Result<PlanResult, String>>>,
    /// Shared status updated by playback threads.
    status: Arc<Mutex<SharedStatus>>,
    /// Stop flag for the currently active playback session.
    stop_flag: Arc<AtomicBool>,
    /// Command channel to the persistent TTS worker thread (created lazily).
    worker_tx: Option<mpsc::Sender<SynthCmd>>,
    // --- Voice models modal state ---
    voices_open: bool,
    selected_model: VoiceModelId,
    dir_input: String,
    download: Option<Download>,
    voices_msg: Option<(bool, String)>,
}

impl Default for ReadAloud {
    fn default() -> Self {
        let settings = TtsSettings::load();
        let selected_model = settings.model;
        let dir_input = settings
            .custom_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        ReadAloud {
            open: false,
            tab_id: None,
            settings,
            units: Arc::new(Vec::new()),
            current_idx: 0,
            last_scrolled_idx: None,
            planning: None,
            status: Arc::new(Mutex::new(SharedStatus {
                state: PlayState::Idle,
                unit_idx: 0,
                engine_label: String::new(),
                using_system_fallback: false,
                error: None,
            })),
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker_tx: None,
            voices_open: false,
            selected_model,
            dir_input,
            download: None,
            voices_msg: None,
        }
    }
}

impl ReadAloud {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_voices_open(&self) -> bool {
        self.voices_open
    }

    pub fn open_voices_dialog(&mut self) {
        self.settings = TtsSettings::load();
        self.selected_model = tts::find_active_voice_model(&self.settings)
            .map_or(self.settings.model, |(_, id)| id);
        self.dir_input = self
            .settings
            .custom_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.voices_msg = None;
        self.voices_open = true;
    }

    pub fn set_custom_dir(&mut self, dir: PathBuf) {
        self.dir_input = dir.display().to_string();
        self.apply_dir_input();
    }

    /// Stops playback and frees any loaded neural TTS weights.
    pub fn close(&mut self) {
        self.stop_playback(PlayState::Idle);
        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(SynthCmd::Unload);
        }
        self.open = false;
        self.planning = None;
        self.tab_id = None;
        self.units = Arc::new(Vec::new());
        self.last_scrolled_idx = None;
    }

    /// Call when switching tabs or modifying a document's text/pages.
    pub fn invalidate_tab(&mut self, tab_id: u64) {
        if self.tab_id == Some(tab_id) {
            self.stop_playback(PlayState::Idle);
            self.units = Arc::new(Vec::new());
            self.tab_id = None;
            self.last_scrolled_idx = None;
        }
    }

    /// Starts (or restarts) Read Aloud for `source` at `target`.
    pub fn start_with_source(&mut self, ctx: &egui::Context, source: PlanSource, target: StartTarget) {
        self.open = true;
        self.stop_playback(PlayState::Planning);
        self.last_scrolled_idx = None;

        // If we already planned this exact tab in the current mode, jump instantly!
        if self.tab_id == Some(source.tab_id) && !self.units.is_empty() {
            let idx = resolve_target(&self.units, &target).unwrap_or(0);
            self.begin_speaking(ctx, idx);
            return;
        }

        let mode = self.settings.mode;
        let (tx, rx) = mpsc::channel();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = extract_and_plan(source, mode, target);
            let _ = tx.send(res);
            ctx_bg.request_repaint();
        });
        self.planning = Some(rx);
    }

    /// Returns active highlight rectangles `(page_pos, rects)` for `tab_id`, if speaking/paused.
    pub fn active_highlights(&self, tab_id: u64) -> Option<Vec<PageHighlights>> {
        if !self.open || self.tab_id != Some(tab_id) || self.units.is_empty() {
            return None;
        }
        let st = self.status.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(st.state, PlayState::Speaking | PlayState::Paused | PlayState::LoadingVoice) {
            return None;
        }
        let unit = self.units.get(self.current_idx)?;
        let out: Vec<(usize, Vec<[f32; 4]>)> = unit
            .spans
            .iter()
            .filter(|s| !s.rects.is_empty())
            .map(|s| (s.page, s.rects.clone()))
            .collect();
        (!out.is_empty()).then_some(out)
    }

    /// Polls planning, playback transitions, and voice downloads; returns a
    /// scroll request whenever playback advances to a new sentence.
    pub fn poll(&mut self, ctx: &egui::Context, active_tab_id: Option<u64>) -> Option<Action> {
        self.poll_download();

        // Poll background text planning.
        if let Some(rx) = &self.planning
            && let Ok(res) = rx.try_recv()
        {
            self.planning = None;
            match res {
                Ok(plan) => {
                    self.tab_id = Some(plan.tab_id);
                    self.units = Arc::new(plan.units);
                    if self.units.is_empty() {
                        let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner());
                        st.state = PlayState::Idle;
                        st.error = Some("No readable text found on this document (try OCR for scanned pages).".into());
                    } else {
                        let idx = resolve_target(&self.units, &plan.target).unwrap_or(0);
                        self.begin_speaking(ctx, idx);
                    }
                }
                Err(e) => {
                    let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner());
                    st.state = PlayState::Idle;
                    st.error = Some(e);
                }
            }
        }

        // Sync current unit index from playback worker and auto-scroll on transition.
        let (state, idx) = {
            let st = self.status.lock().unwrap_or_else(|e| e.into_inner());
            (st.state, st.unit_idx)
        };
        if matches!(state, PlayState::Speaking | PlayState::LoadingVoice) {
            self.current_idx = idx.min(self.units.len().saturating_sub(1));
            if self.tab_id == active_tab_id
                && self.last_scrolled_idx != Some(self.current_idx)
                && let Some(unit) = self.units.get(self.current_idx)
                && let Some(span) = unit.spans.first()
                && let Some(&rect) = span.rects.first()
            {
                self.last_scrolled_idx = Some(self.current_idx);
                return Some(Action::ScrollTo(span.page, rect));
            }
        }
        None
    }

    fn stop_playback(&mut self, next_state: PlayState) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner());
        st.state = next_state;
        st.error = None;
    }

    fn ensure_worker(&mut self, ctx: &egui::Context) -> mpsc::Sender<SynthCmd> {
        if let Some(tx) = &self.worker_tx {
            return tx.clone();
        }
        let (tx, rx) = mpsc::channel::<SynthCmd>();
        let status = self.status.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || tts_worker_loop(rx, status, ctx_bg));
        self.worker_tx = Some(tx.clone());
        tx
    }

    fn begin_speaking(&mut self, ctx: &egui::Context, idx: usize) {
        if self.units.is_empty() {
            return;
        }
        let idx = idx.min(self.units.len() - 1);
        self.current_idx = idx;
        self.last_scrolled_idx = None;
        self.stop_flag.store(true, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flag = stop.clone();
        {
            let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner());
            st.state = PlayState::LoadingVoice;
            st.unit_idx = idx;
            st.error = None;
        }
        let tx = self.ensure_worker(ctx);
        let _ = tx.send(SynthCmd::Speak {
            units: self.units.clone(),
            start_idx: idx,
            settings: self.settings.clone(),
            stop,
        });
        ctx.request_repaint();
    }

    fn pause(&mut self) {
        self.stop_playback(PlayState::Paused);
    }

    fn resume_or_start(&mut self, ctx: &egui::Context, cur_page: usize) -> Option<Action> {
        if !self.units.is_empty() {
            self.begin_speaking(ctx, self.current_idx);
            None
        } else {
            Some(Action::Start(StartTarget::Page(cur_page)))
        }
    }

    /// Shows the compact floating Read Aloud player bar above the page pill.
    pub fn show_bar(&mut self, ctx: &egui::Context, view: Rect, active_tab_id: u64, current_page: usize) -> Option<Action> {
        if !self.open || self.voices_open || !view.is_positive() || view.width() < 260.0 {
            return None;
        }
        let mut action = None;
        let (state, engine_label, fallback, error) = {
            let st = self.status.lock().unwrap_or_else(|e| e.into_inner());
            (st.state, st.engine_label.clone(), st.using_system_fallback, st.error.clone())
        };
        let is_playing = matches!(state, PlayState::Speaking | PlayState::LoadingVoice | PlayState::Planning);
        let active_unit_page = self.units.get(self.current_idx).map(|u| u.page);

        egui::Area::new(egui::Id::new("read-aloud-bar"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(view.center().x, view.bottom() - 62.0))
            .pivot(Align2::CENTER_BOTTOM)
            .show(ctx, |ui| {
                theme::floating_frame(ui)
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        let p = theme::palette(ui);
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;

                                // Previous sentence
                                let can_prev = !self.units.is_empty() && self.current_idx > 0;
                                if ui
                                    .add_enabled(can_prev, egui::Button::new("⏮"))
                                    .on_hover_text("Previous sentence")
                                    .clicked()
                                {
                                    let prev = self.current_idx.saturating_sub(1);
                                    self.begin_speaking(ctx, prev);
                                }

                                // Play / Pause
                                if is_playing {
                                    if theme::primary_button(ui, "⏸ Pause")
                                        .on_hover_text("Pause reading")
                                        .clicked()
                                    {
                                        self.pause();
                                    }
                                } else if theme::primary_button(ui, "▶ Read")
                                    .on_hover_text("Start or resume reading")
                                    .clicked()
                                {
                                    if self.tab_id != Some(active_tab_id) {
                                        action = Some(Action::Start(StartTarget::Page(current_page)));
                                    } else if let Some(a) = self.resume_or_start(ctx, current_page) {
                                        action = Some(a);
                                    }
                                }

                                // Next sentence
                                let can_next = !self.units.is_empty() && self.current_idx + 1 < self.units.len();
                                if ui
                                    .add_enabled(can_next, egui::Button::new("⏭"))
                                    .on_hover_text("Next sentence")
                                    .clicked()
                                {
                                    let next = (self.current_idx + 1).min(self.units.len() - 1);
                                    self.begin_speaking(ctx, next);
                                }

                                ui.separator();

                                // Content vs Everything mode toggle
                                let prev_mode = self.settings.mode;
                                for (mode, tip) in [
                                    (
                                        ReadMode::Content,
                                        "Read only the document's main content (skips headers, footers, page numbers, diagrams, footnotes and references)",
                                    ),
                                    (ReadMode::Everything, "Read everything on every page as it appears"),
                                ] {
                                    let selected = self.settings.mode == mode;
                                    let btn = if selected {
                                        egui::Button::new(RichText::new(mode.label()).color(p.accent))
                                            .fill(p.accent_soft)
                                    } else {
                                        egui::Button::new(mode.label())
                                    };
                                    if ui.add(btn).on_hover_text(tip).clicked() && !selected {
                                        self.settings.mode = mode;
                                    }
                                }
                                if self.settings.mode != prev_mode {
                                    let _ = self.settings.save();
                                    let jump_page = active_unit_page.unwrap_or(current_page);
                                    self.tab_id = None;
                                    self.units = Arc::new(Vec::new());
                                    action = Some(Action::Start(StartTarget::Page(jump_page)));
                                }

                                ui.separator();

                                // Speed dropdown
                                let prev_speed = self.settings.speed;
                                egui::ComboBox::from_id_salt("read-aloud-speed")
                                    .width(58.0)
                                    .selected_text(format!("{:.2}×", self.settings.speed).replace(".00×", "×").replace("0×", "×"))
                                    .show_ui(ui, |ui| {
                                        for sp in [0.75f32, 0.9, 1.0, 1.15, 1.25, 1.5, 1.75, 2.0] {
                                            let lbl = format!("{sp}×");
                                            ui.selectable_value(&mut self.settings.speed, sp, lbl);
                                        }
                                    });
                                if (self.settings.speed - prev_speed).abs() > 1e-4 {
                                    let _ = self.settings.save();
                                    if is_playing {
                                        self.begin_speaking(ctx, self.current_idx);
                                    }
                                }

                                // Speaker picker when Supertonic 2 is active
                                let active_voice = tts::find_active_voice_model(&self.settings);
                                if active_voice.as_ref().is_some_and(|(_, id)| *id == VoiceModelId::Supertonic2) {
                                    let prev_sp = self.settings.speaker.clone();
                                    egui::ComboBox::from_id_salt("read-aloud-speaker")
                                        .width(54.0)
                                        .selected_text(&self.settings.speaker)
                                        .show_ui(ui, |ui| {
                                            for opt in SUPERTONIC_SPEAKERS {
                                                ui.selectable_value(&mut self.settings.speaker, opt.id.to_string(), opt.label);
                                            }
                                        });
                                    if self.settings.speaker != prev_sp {
                                        let _ = self.settings.save();
                                        if is_playing {
                                            self.begin_speaking(ctx, self.current_idx);
                                        }
                                    }
                                }

                                // Quick "From p.N" jump when user scrolled away from active page
                                if let Some(ap) = active_unit_page
                                    && ap != current_page
                                    && ui
                                        .button(format!("From p.{}", current_page + 1))
                                        .on_hover_text("Jump Read Aloud to the page currently shown")
                                        .clicked()
                                {
                                    if let Some(i) = unit_for_page(&self.units, current_page) {
                                        self.begin_speaking(ctx, i);
                                    } else {
                                        action = Some(Action::Start(StartTarget::Page(current_page)));
                                    }
                                }

                                // Voices / Download neural voice button
                                let voices_btn = if active_voice.is_none() {
                                    ui.add(
                                        egui::Button::new(RichText::new("Get neural voice…").color(p.accent))
                                            .fill(p.accent_soft),
                                    )
                                    .on_hover_text("Download Supertonic 2 or Piper neural voices for natural, expressive speech")
                                } else {
                                    ui.button("Voices…")
                                        .on_hover_text("Choose or download neural Read Aloud voices")
                                };
                                if voices_btn.clicked() {
                                    self.open_voices_dialog();
                                }

                                // Close bar & free TTS memory
                                if icons::button(ui, Icon::Close, None, false, true)
                                    .on_hover_text("Stop and close Read Aloud")
                                    .clicked()
                                {
                                    self.close();
                                }
                            });

                            // Secondary compact status row
                            let show_status = matches!(state, PlayState::Planning | PlayState::LoadingVoice)
                                || error.is_some()
                                || !self.units.is_empty();
                            if show_status {
                                ui.add_space(2.0);
                                ui.horizontal(|ui| {
                                    if let Some(err) = &error {
                                        ui.colored_label(p.danger, RichText::new(err).size(11.5));
                                    } else if state == PlayState::Planning {
                                        ui.spinner();
                                        ui.label(RichText::new("Analyzing document structure…").size(11.5).color(p.weak));
                                    } else if state == PlayState::LoadingVoice {
                                        ui.spinner();
                                        ui.label(RichText::new("Loading neural voice…").size(11.5).color(p.weak));
                                    } else if let Some(u) = self.units.get(self.current_idx) {
                                        let mut meta = format!(
                                            "Page {} · {} / {}",
                                            u.page + 1,
                                            self.current_idx + 1,
                                            self.units.len()
                                        );
                                        if !engine_label.is_empty() {
                                            meta.push_str("  ·  ");
                                            meta.push_str(&engine_label);
                                        }
                                        if fallback {
                                            meta.push_str(" (click \"Get neural voice…\" for natural prosody)");
                                        }
                                        ui.label(RichText::new(meta).size(11.5).color(p.weak));
                                    }
                                });
                            }
                        });
                    });
            });

        action
    }

    // ------------------------------------------------------------------
    // Read Aloud Voices modal (metadata + folder config + downloader)
    // ------------------------------------------------------------------

    fn effective_custom_dir(&self) -> Option<PathBuf> {
        let trimmed = self.dir_input.trim();
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    }

    fn apply_dir_input(&mut self) {
        let custom = self.effective_custom_dir();
        if custom == self.settings.custom_dir {
            return;
        }
        self.settings.custom_dir = custom;
        if let Some(dir) = &self.settings.custom_dir
            && !self.selected_model.spec().is_present_in(dir)
            && let Some(id) = VoiceModelId::ALL.into_iter().find(|id| id.spec().is_present_in(dir))
        {
            self.selected_model = id;
            self.settings.model = id;
        }
        if let Err(e) = self.settings.save() {
            self.voices_msg = Some((true, format!("Could not save voices folder: {e}")));
        } else {
            self.voices_msg = Some((false, "Voices folder updated.".into()));
        }
    }

    fn poll_download(&mut self) {
        let done = {
            let Some(dl) = self.download.as_ref() else { return };
            let guard = dl.progress.lock().unwrap_or_else(|e| e.into_inner());
            guard.done.clone().map(|res| (guard.model, guard.target_dir.clone(), res))
        };
        let Some((model, dir, result)) = done else { return };
        self.download = None;
        match result {
            Ok(()) => {
                self.settings.model = model;
                self.selected_model = model;
                if let Err(e) = self.settings.save() {
                    self.voices_msg = Some((true, format!("Downloaded, but could not save settings: {e}")));
                } else {
                    self.voices_msg = Some((
                        false,
                        format!("{} downloaded to {} and enabled.", model.spec().name, dir.display()),
                    ));
                }
            }
            Err(e) => self.voices_msg = Some((true, e)),
        }
    }

    fn start_download(&mut self, ctx: &egui::Context, id: VoiceModelId) {
        if self.download.is_some() {
            return;
        }
        let Some(target_dir) = self.effective_custom_dir().or_else(tts::user_voices_dir) else {
            self.voices_msg = Some((true, "Could not determine a folder to save voices in. Set a folder above.".into()));
            return;
        };
        if self.effective_custom_dir() != self.settings.custom_dir {
            self.settings.custom_dir = self.effective_custom_dir();
            let _ = self.settings.save();
        }
        let spec = id.spec();
        let progress = Arc::new(Mutex::new(DownloadProgress {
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
            let res = download_voice_model(spec, &target_dir, &p_bg, &c_bg, &ctx_bg);
            {
                let mut g = p_bg.lock().unwrap_or_else(|e| e.into_inner());
                g.done = Some(res);
            }
            ctx_bg.request_repaint();
        });
        self.voices_msg = None;
        self.download = Some(Download { progress, cancel });
    }

    fn delete_voice_files(&mut self, id: VoiceModelId) {
        let Some(dir) = tts::find_voice_model(id, self.settings.custom_dir.as_deref()) else {
            return;
        };
        let spec = id.spec();
        for f in spec.files {
            let path = dir.join(f.name);
            if path.is_file()
                && let Err(e) = std::fs::remove_file(&path)
            {
                self.voices_msg = Some((true, format!("Could not remove {}: {e}", path.display())));
                return;
            }
        }
        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(SynthCmd::Unload);
        }
        self.voices_msg = Some((false, format!("Removed {} from {}.", spec.name, dir.display())));
    }

    /// Shows the Read Aloud Voices modal dialog when open.
    pub fn show_voices_modal(&mut self, ctx: &egui::Context, child_dialog_open: bool) -> Option<Action> {
        if !self.voices_open {
            return None;
        }
        let mut action = None;
        let mut close = false;
        let custom_dir = self.effective_custom_dir();
        let default_dir = tts::user_voices_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "default voices folder".into());
        let active_resolved = tts::find_active_voice_model(&self.settings);

        let modal = theme::modal("tts-voices").show(ctx, |ui| {
            ui.set_width(540.0);
            let p = theme::palette(ui);

            ui.heading("Read Aloud neural voices");
            ui.add_space(4.0);
            ui.label(
                RichText::new("Expressive local neural voices that run offline on your CPU with natural cadence and intonation.")
                    .color(p.weak)
                    .size(13.0),
            );
            ui.add_space(12.0);

            // --- Voices folder ---
            ui.label(RichText::new("Voices folder").strong());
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
                if resp.lost_focus() {
                    self.apply_dir_input();
                }
                if ui.add_enabled(!busy, egui::Button::new("Browse…")).clicked() {
                    action = Some(Action::BrowseVoicesDir(custom_dir.clone().or_else(tts::user_voices_dir)));
                }
                if custom_dir.is_some()
                    && ui
                        .add_enabled(!busy, egui::Button::new("Reset"))
                        .on_hover_text("Use the default voices folder")
                        .clicked()
                {
                    self.dir_input.clear();
                    self.apply_dir_input();
                }
            });
            let location_note = match &custom_dir {
                Some(d) if d.is_dir() => format!("Searching and downloading in {}", d.display()),
                Some(d) => format!("Folder doesn't exist yet (will be created when downloading): {}", d.display()),
                None => format!("Default location: {default_dir} (or K_PDF_TTS_MODELS)"),
            };
            ui.label(RichText::new(location_note).size(11.5).color(p.weak));
            ui.add_space(12.0);

            // --- Voice model dropdown ---
            ui.label(RichText::new("Voice model").strong());
            ui.add_space(4.0);
            let spec = self.selected_model.spec();
            let installed_for = |id: VoiceModelId| tts::find_voice_model(id, custom_dir.as_deref());
            let label_for = |id: VoiceModelId| {
                let s = id.spec();
                if installed_for(id).is_some() {
                    format!("{}  [Installed]", s.name)
                } else {
                    format!("{}  ({})", s.name, compress::size(s.total_bytes()))
                }
            };
            ui.add_enabled_ui(!busy, |ui| {
                egui::ComboBox::from_id_salt("tts-voice-select")
                    .width(ui.available_width())
                    .selected_text(label_for(self.selected_model))
                    .show_ui(ui, |ui| {
                        for id in VoiceModelId::ALL {
                            if ui.selectable_value(&mut self.selected_model, id, label_for(id)).clicked() {
                                self.voices_msg = None;
                            }
                        }
                    });
            });
            ui.add_space(8.0);

            // --- Metadata card ---
            let installed_dir = installed_for(self.selected_model);
            let is_active = active_resolved.as_ref().is_some_and(|(_, id)| *id == self.selected_model);
            egui::Frame::new()
                .fill(p.hover)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(spec.summary);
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
                    meta_row(ui, "Quality", spec.quality, None);
                    meta_row(ui, "Languages", spec.languages, None);
                    meta_row(
                        ui,
                        "Download size",
                        &format!("{} ({} files, SHA-256 verified)", compress::size(spec.total_bytes()), spec.files.len()),
                        None,
                    );
                    meta_row(ui, "Architecture", spec.architecture, None);
                    meta_row(ui, "License", spec.license, None);
                    meta_row(ui, "Source", spec.source, None);
                });

            // --- Download progress ---
            if let Some(dl) = &self.download {
                let prog = dl.progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
                ui.add_space(10.0);
                let frac = if prog.total > 0 {
                    (prog.downloaded as f32 / prog.total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let text = if prog.verifying {
                    format!("Verifying SHA-256 ({}/{})…", prog.file_index + 1, prog.file_count)
                } else {
                    format!(
                        "Downloading {} ({}/{}) — {} / {}",
                        Path::new(&prog.file_name)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| prog.file_name.clone()),
                        prog.file_index + 1,
                        prog.file_count,
                        compress::size(prog.downloaded),
                        compress::size(prog.total),
                    )
                };
                ui.add(egui::ProgressBar::new(frac).text(text).animate(true));
                ctx.request_repaint_after(Duration::from_millis(80));
            }

            if let Some((is_err, msg)) = &self.voices_msg {
                ui.add_space(8.0);
                ui.colored_label(if *is_err { p.danger } else { p.accent }, msg);
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if let Some(dl) = &self.download {
                    if ui.button("Cancel download").clicked() {
                        dl.cancel.store(true, Ordering::Relaxed);
                    }
                } else if installed_dir.is_none() {
                    let label = format!("Download ({})", compress::size(spec.total_bytes()));
                    if theme::primary_button(ui, &label).clicked() {
                        self.start_download(ctx, self.selected_model);
                    }
                } else {
                    if !is_active {
                        if theme::primary_button(ui, "Use this voice").clicked() {
                            self.settings.model = self.selected_model;
                            if let Err(e) = self.settings.save() {
                                self.voices_msg = Some((true, format!("Could not save voice choice: {e}")));
                            } else {
                                self.voices_msg = Some((false, format!("Switched to {}.", spec.name)));
                            }
                        }
                    } else {
                        ui.label(RichText::new("Currently active").color(p.accent));
                    }
                    let deletable = installed_dir.as_ref().is_some_and(|d| {
                        custom_dir.as_ref() == Some(d) || tts::user_voices_dir().as_ref() == Some(d)
                    });
                    if deletable
                        && ui
                            .button("Remove files")
                            .on_hover_text("Delete downloaded voice files to free disk space")
                            .clicked()
                    {
                        self.delete_voice_files(self.selected_model);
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
            self.voices_open = false;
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
}

// ---------------------------------------------------------------------------
// Background document text extraction & planning
// ---------------------------------------------------------------------------

fn resolve_target(units: &[SpeechUnit], target: &StartTarget) -> Option<usize> {
    match *target {
        StartTarget::Page(p) => unit_for_page(units, p),
        StartTarget::Char(p, c) => unit_for_char(units, p, c),
        StartTarget::Point(p, x, y) => unit_for_point(units, p, x, y),
    }
}

fn extract_and_plan(source: PlanSource, mode: ReadMode, target: StartTarget) -> Result<PlanResult, String> {
    let mut docs: Vec<Option<k_pdf::Document>> = (0..source.files.len()).map(|_| None).collect();
    let mut pages_chars: Vec<(f32, f32, Arc<Vec<TextChar>>)> = Vec::with_capacity(source.order.len());

    for &key in &source.order {
        let (w, h) = source.page_sizes.get(key).copied().unwrap_or((612.0, 792.0));
        if let Some(chars) = source.cached_chars.get(&key) {
            pages_chars.push((w, h, chars.clone()));
            continue;
        }
        let Some(&(doc_idx, page_idx)) = source.sources.get(key) else {
            pages_chars.push((w, h, Arc::new(Vec::new())));
            continue;
        };
        if docs[doc_idx].is_none()
            && let Some(path) = source.files.get(doc_idx)
        {
            match password::open(path) {
                Ok(d) => docs[doc_idx] = Some(d),
                Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
            }
        }
        let chars = if let Some(doc) = &docs[doc_idx] {
            match doc.page(page_idx) {
                Ok(Some(page)) => {
                    let mut ex = TextExtractor::new(doc);
                    ex.extract_chars(&page).unwrap_or_default()
                }
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        pages_chars.push((w, h, Arc::new(chars)));
    }

    let inputs: Vec<PageInput<'_>> = pages_chars
        .iter()
        .map(|(w, h, c)| PageInput { width: *w, height: *h, chars: c.as_slice() })
        .collect();
    let units = plan_document(&inputs, mode);
    Ok(PlanResult { tab_id: source.tab_id, units, target })
}

// ---------------------------------------------------------------------------
// Background TTS synthesis + lookahead audio playback
// ---------------------------------------------------------------------------

fn tts_worker_loop(rx: mpsc::Receiver<SynthCmd>, status: Arc<Mutex<SharedStatus>>, ctx: egui::Context) {
    let mut loaded: Option<LoadedEngine> = None;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            SynthCmd::Unload => {
                loaded = None;
            }
            SynthCmd::Speak { units, start_idx, settings, stop } => {
                if stop.load(Ordering::SeqCst) {
                    continue;
                }
                run_speak_session(&mut loaded, units, start_idx, &settings, &stop, &status, &ctx);
            }
        }
    }
}

fn run_speak_session(
    loaded: &mut Option<LoadedEngine>,
    units: Arc<Vec<SpeechUnit>>,
    start_idx: usize,
    settings: &TtsSettings,
    stop: &Arc<AtomicBool>,
    status: &Arc<Mutex<SharedStatus>>,
    ctx: &egui::Context,
) {
    let resolved = tts::find_active_voice_model(settings);
    let Some((dir, model_id)) = resolved else {
        // Immediate fallback to system speech so Read Aloud works before downloading a voice.
        {
            let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
            st.engine_label = "System voice".into();
            st.using_system_fallback = true;
            st.state = PlayState::Speaking;
        }
        ctx.request_repaint();
        for idx in start_idx..units.len() {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            {
                let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
                st.unit_idx = idx;
                st.state = PlayState::Speaking;
            }
            ctx.request_repaint();
            if let Err(e) = speak_system_fallback(&units[idx].text, settings.speed, stop) {
                let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
                st.state = PlayState::Idle;
                st.error = Some(e);
                ctx.request_repaint();
                return;
            }
            if !stop.load(Ordering::SeqCst) {
                sleep_interruptible(pause_after_kind(units[idx].kind), stop);
            }
        }
        if !stop.load(Ordering::SeqCst) {
            let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
            st.state = PlayState::Idle;
            ctx.request_repaint();
        }
        return;
    };

    // Load or reuse the neural TTS engine.
    let need_reload = loaded.as_ref().is_none_or(|l| l.dir != dir || l.id != model_id);
    if need_reload {
        *loaded = None;
        match TtsEngine::load(&dir, model_id, &settings.speaker) {
            Ok(engine) => *loaded = Some(LoadedEngine { dir, id: model_id, engine }),
            Err(e) => {
                let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
                st.state = PlayState::Idle;
                st.error = Some(format!("Could not load voice model: {e}"));
                ctx.request_repaint();
                return;
            }
        }
    } else if let Some(l) = loaded.as_mut()
        && let Err(e) = l.engine.set_speaker(&settings.speaker)
    {
        let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
        st.state = PlayState::Idle;
        st.error = Some(format!("Could not switch speaker: {e}"));
        ctx.request_repaint();
        return;
    }

    let engine_label = match model_id {
        VoiceModelId::Supertonic2 => format!("Supertonic 2 ({})", settings.speaker),
        VoiceModelId::PiperLessac => "Piper Lessac".into(),
        VoiceModelId::PiperRyan => "Piper Ryan".into(),
        VoiceModelId::PiperCori => "Piper Cori".into(),
    };
    {
        let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
        st.engine_label = engine_label;
        st.using_system_fallback = false;
    }

    // Two-thread lookahead: this thread synthesizes up to 2 sentences ahead while
    // a dedicated player thread plays audio without gaps.
    let (pcm_tx, pcm_rx) = mpsc::sync_channel::<(usize, UnitKind, SynthesizedAudio)>(2);
    let stop_play = stop.clone();
    let status_play = status.clone();
    let ctx_play = ctx.clone();

    let player = std::thread::spawn(move || {
        while let Ok((idx, kind, audio)) = pcm_rx.recv() {
            if stop_play.load(Ordering::SeqCst) {
                break;
            }
            {
                let mut st = status_play.lock().unwrap_or_else(|e| e.into_inner());
                st.unit_idx = idx;
                st.state = PlayState::Speaking;
            }
            ctx_play.request_repaint();
            if let Err(e) = play_pcm(&audio, &stop_play) {
                let mut st = status_play.lock().unwrap_or_else(|e| e.into_inner());
                st.state = PlayState::Idle;
                st.error = Some(e);
                stop_play.store(true, Ordering::SeqCst);
                ctx_play.request_repaint();
                break;
            }
            if !stop_play.load(Ordering::SeqCst) {
                sleep_interruptible(pause_after_kind(kind), &stop_play);
            }
        }
    });

    let engine = &mut loaded.as_mut().unwrap().engine;
    for idx in start_idx..units.len() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let unit = &units[idx];
        match engine.synthesize(&unit.text, settings.speed) {
            Ok(audio) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if !audio.samples.is_empty() && pcm_tx.send((idx, unit.kind, audio)).is_err() {
                    break;
                }
            }
            Err(e) => {
                let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
                st.state = PlayState::Idle;
                st.error = Some(e);
                stop.store(true, Ordering::SeqCst);
                ctx.request_repaint();
                break;
            }
        }
    }
    drop(pcm_tx);
    let _ = player.join();

    if !stop.load(Ordering::SeqCst) {
        let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
        if st.state != PlayState::Idle {
            st.state = PlayState::Idle;
            ctx.request_repaint();
        }
    }
}

fn pause_after_kind(kind: UnitKind) -> Duration {
    match kind {
        UnitKind::Title => Duration::from_millis(420),
        UnitKind::Heading => Duration::from_millis(280),
        UnitKind::Paragraph => Duration::from_millis(140),
        UnitKind::Raw => Duration::from_millis(120),
    }
}

fn sleep_interruptible(dur: Duration, stop: &AtomicBool) {
    let mut left = dur;
    let step = Duration::from_millis(25);
    while !left.is_zero() && !stop.load(Ordering::SeqCst) {
        let chunk = left.min(step);
        std::thread::sleep(chunk);
        left = left.saturating_sub(chunk);
    }
}

// ---------------------------------------------------------------------------
// Cross-platform zero-link-dependency audio playback
// ---------------------------------------------------------------------------

#[cfg(all(unix, not(target_os = "macos")))]
fn play_pcm(audio: &SynthesizedAudio, stop: &AtomicBool) -> Result<(), String> {
    if audio.samples.is_empty() {
        return Ok(());
    }
    let rate = audio.sample_rate.to_string();
    let spawn_player = || {
        Command::new("pw-play")
            .args(["--raw", "--rate", &rate, "--channels", "1", "--format", "s16", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .or_else(|_| {
                Command::new("paplay")
                    .args(["--raw", &format!("--rate={rate}"), "--channels=1", "--format=s16le"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
            })
            .or_else(|_| {
                Command::new("aplay")
                    .args(["-q", "-f", "S16_LE", "-r", &rate, "-c", "1", "-t", "raw", "-"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
            })
    };
    let mut child = spawn_player()
        .map_err(|e| format!("Could not start Linux audio playback (pw-play / paplay / aplay): {e}"))?;
    let mut stdin = child.stdin.take().ok_or("Audio player stdin unavailable")?;

    // Write ~40 ms chunks so Stop/Pause/Skip interrupts almost instantaneously.
    let chunk_samples = ((audio.sample_rate as usize) / 25).max(512);
    let mut buf = Vec::with_capacity(chunk_samples * 2);
    for chunk in audio.samples.chunks(chunk_samples) {
        if stop.load(Ordering::SeqCst) {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
        buf.clear();
        for &s in chunk {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        if stdin.write_all(&buf).is_err() {
            break;
        }
    }
    drop(stdin);

    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return Ok(()),
        }
    }
}

#[cfg(target_os = "macos")]
fn play_pcm(audio: &SynthesizedAudio, stop: &AtomicBool) -> Result<(), String> {
    if audio.samples.is_empty() {
        return Ok(());
    }
    let wav = tts::encode_wav(audio);
    let tmp = std::env::temp_dir().join(format!("k-pdf-tts-{}.wav", std::process::id()));
    std::fs::write(&tmp, &wav).map_err(|e| format!("Could not write temporary audio: {e}"))?;
    let mut child = Command::new("afplay")
        .arg(&tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start afplay: {e}"))?;
    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&tmp);
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                let _ = std::fs::remove_file(&tmp);
                return Ok(());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = std::fs::remove_file(&tmp);
                return Ok(());
            }
        }
    }
}

#[cfg(windows)]
fn play_pcm(audio: &SynthesizedAudio, stop: &AtomicBool) -> Result<(), String> {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    if audio.samples.is_empty() {
        return Ok(());
    }
    let wav = tts::encode_wav(audio);
    let dur = Duration::from_secs_f32(audio.samples.len() as f32 / audio.sample_rate.max(1) as f32);
    // SAFETY: `wav` stays alive and pinned until playback finishes or is stopped with `PlaySoundW(null, ...)`.
    unsafe {
        PlaySoundW(wav.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
    sleep_interruptible(dur + Duration::from_millis(40), stop);
    if stop.load(Ordering::SeqCst) {
        unsafe {
            PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
        }
    }
    Ok(())
}

fn speak_system_fallback(text: &str, speed: f32, stop: &AtomicBool) -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut child = {
        let wpm = (165.0 * speed).round().clamp(80.0, 380.0) as u32;
        Command::new("espeak-ng")
            .args(["-s", &wpm.to_string(), "--", text])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| {
                "No neural voice installed and `espeak-ng` was not found. Click \"Get neural voice…\" to download Supertonic 2 or Piper.".to_string()
            })?
    };
    #[cfg(target_os = "macos")]
    let mut child = {
        let wpm = (185.0 * speed).round().clamp(90.0, 420.0) as u32;
        Command::new("say")
            .args(["-r", &wpm.to_string(), text])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not start macOS speech (`say`): {e}"))?
    };
    #[cfg(windows)]
    let mut child = {
        let rate = ((speed - 1.0) * 5.0).round().clamp(-5.0, 8.0) as i32;
        let escaped = text.replace('\'', "''");
        let ps = format!(
            "Add-Type -AssemblyName System.Speech; $s=New-Object System.Speech.Synthesis.SpeechSynthesizer; $s.Rate={rate}; $s.Speak('{escaped}')"
        );
        Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not start Windows speech: {e}"))?
    };

    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// Background voice model downloader (SHA-256 verified, atomic rename)
// ---------------------------------------------------------------------------

fn download_voice_model(
    spec: &VoiceModelSpec,
    target_dir: &Path,
    progress: &Arc<Mutex<DownloadProgress>>,
    cancel: &Arc<AtomicBool>,
    ctx: &egui::Context,
) -> Result<(), String> {
    std::fs::create_dir_all(target_dir)
        .map_err(|e| format!("Could not create {}: {e}", target_dir.display()))?;

    let mut prior_bytes = 0u64;
    for (idx, file) in spec.files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Download cancelled.".into());
        }
        let dest = target_dir.join(file.name);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
        }
        if dest.is_file() && tts::verify_file_sha256(&dest, file.sha256).is_ok() {
            prior_bytes += file.bytes;
            let mut g = progress.lock().unwrap_or_else(|e| e.into_inner());
            g.file_index = idx;
            g.file_name = file.name.into();
            g.downloaded = prior_bytes;
            ctx.request_repaint();
            continue;
        }
        let part = dest.with_extension("part");
        let _ = std::fs::remove_file(&part);
        {
            let mut g = progress.lock().unwrap_or_else(|e| e.into_inner());
            g.file_index = idx;
            g.file_name = file.name.into();
            g.verifying = false;
        }
        ctx.request_repaint();

        let mut child = spawn_fetch(file.url, &part)?;
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&part);
                return Err("Download cancelled.".into());
            }
            let cur = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            {
                let mut g = progress.lock().unwrap_or_else(|e| e.into_inner());
                g.downloaded = prior_bytes + cur.min(file.bytes);
            }
            ctx.request_repaint();
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(status)) => {
                    let _ = std::fs::remove_file(&part);
                    return Err(format!("Download of {} failed (exit {status}).", file.name));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(80)),
                Err(e) => {
                    let _ = std::fs::remove_file(&part);
                    return Err(format!("Download failed: {e}"));
                }
            }
        }

        {
            let mut g = progress.lock().unwrap_or_else(|e| e.into_inner());
            g.verifying = true;
            g.downloaded = prior_bytes + file.bytes;
        }
        ctx.request_repaint();

        if let Err(e) = tts::verify_file_sha256(&part, file.sha256) {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        std::fs::rename(&part, &dest)
            .map_err(|e| format!("Could not save {}: {e}", dest.display()))?;
        prior_bytes += file.bytes;
    }
    Ok(())
}

fn spawn_fetch(url: &str, dest: &Path) -> Result<std::process::Child, String> {
    let dest_str = dest.to_string_lossy().into_owned();
    Command::new("curl")
        .args(["-fL", "--silent", "--show-error", "-o", &dest_str, url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            Command::new("wget")
                .args(["-q", "-O", &dest_str, url])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        })
        .map_err(|e| format!("Could not start `curl` or `wget` to download voice files: {e}"))
}
