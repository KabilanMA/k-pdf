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
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use eframe::egui::{self, Align2, CornerRadius, Margin, Pos2, Rect, RichText, Stroke};
use k_pdf::read::{PageInput, ReadMode, SpeechUnit, UnitKind, plan_document, unit_for_char, unit_for_page, unit_for_point};
use k_pdf::tts::{
    self, CompatibilityStatus, HardwareReport, LlmModelId, LlmRewriter, MathSpeechEngine, SynthesizedAudio,
    TtsEngine, TtsSettings, VoiceBackend, VoiceModelId, VoiceModelSpec,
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
    endpoint: String,
    engine: TtsEngine,
}

struct LoadedLlm {
    id: LlmModelId,
    endpoint: String,
    custom_dir: Option<PathBuf>,
    rewriter: LlmRewriter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModalTab {
    Voices,
    HybridAi,
}

#[derive(Clone)]
struct LlmInstallState {
    model: LlmModelId,
    target_dir: PathBuf,
    stage: String,
    downloaded: u64,
    total: u64,
    verifying: bool,
    done: Option<Result<PathBuf, String>>,
}

struct LlmInstallJob {
    state: Arc<Mutex<LlmInstallState>>,
    cancel: Arc<AtomicBool>,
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

#[derive(Clone)]
struct SetupState {
    model: VoiceModelId,
    target_dir: PathBuf,
    step_index: usize,
    step_count: usize,
    stage: String,
    detail: String,
    done: Option<Result<PathBuf, String>>,
}

struct SetupJob {
    state: Arc<Mutex<SetupState>>,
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
    // --- Voice & Hybrid AI modal state ---
    voices_open: bool,
    modal_tab: ModalTab,
    selected_model: VoiceModelId,
    selected_llm: LlmModelId,
    llm_endpoint_input: String,
    dir_input: String,
    endpoint_input: String,
    download: Option<Download>,
    setup_job: Option<SetupJob>,
    llm_job: Option<LlmInstallJob>,
    voices_msg: Option<(bool, String)>,
    hardware: Option<HardwareReport>,
    hw_scan: Option<mpsc::Receiver<HardwareReport>>,
    probe_rx: Option<mpsc::Receiver<Result<String, String>>>,
    espeak_rx: Option<mpsc::Receiver<Result<PathBuf, String>>>,
}

impl Default for ReadAloud {
    fn default() -> Self {
        let settings = TtsSettings::load();
        let selected_model = settings.model;
        let selected_llm = settings.llm_model;
        let llm_endpoint_input = settings.llm_endpoint.clone();
        let dir_input = settings
            .custom_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let endpoint_input = settings.endpoint_for(selected_model);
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
            modal_tab: ModalTab::Voices,
            selected_model,
            selected_llm,
            llm_endpoint_input,
            dir_input,
            endpoint_input,
            download: None,
            setup_job: None,
            llm_job: None,
            voices_msg: None,
            hardware: None,
            hw_scan: None,
            probe_rx: None,
            espeak_rx: None,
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
        self.open_dialog_tab(ModalTab::Voices);
    }

    fn open_dialog_tab(&mut self, tab: ModalTab) {
        self.settings = TtsSettings::load();
        self.selected_model = tts::find_active_voice_model(&self.settings)
            .map_or(self.settings.model, |(_, id)| id);
        self.selected_llm = self.settings.llm_model;
        self.llm_endpoint_input = self.settings.llm_endpoint.clone();
        self.dir_input = self
            .settings
            .custom_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.endpoint_input = self.settings.endpoint_for(self.selected_model);
        self.modal_tab = tab;
        self.voices_msg = None;
        self.voices_open = true;
        if self.hardware.is_none() {
            self.start_hardware_scan();
        }
    }

    fn start_hardware_scan(&mut self) {
        let probe_dir = self.effective_custom_dir().or_else(tts::user_voices_dir);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let report = HardwareReport::scan(probe_dir.as_deref());
            let _ = tx.send(report);
        });
        self.hw_scan = Some(rx);
    }

    fn start_server_probe(&mut self, ctx: &egui::Context, url: String) {
        let (tx, rx) = mpsc::channel();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = tts::probe_server(&url);
            let _ = tx.send(res);
            ctx_bg.request_repaint();
        });
        self.probe_rx = Some(rx);
        self.voices_msg = Some((false, "Checking local TTS server…".into()));
    }

    fn start_espeak_install(&mut self, ctx: &egui::Context) {
        if self.espeak_rx.is_some() {
            return;
        }
        let Some(target_dir) = self.effective_custom_dir().or_else(tts::user_voices_dir) else {
            self.voices_msg = Some((true, "Could not determine a folder to install espeak-ng into.".into()));
            return;
        };
        let (tx, rx) = mpsc::channel();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = tts::install_espeak_ng_windows(&target_dir);
            let _ = tx.send(res);
            ctx_bg.request_repaint();
        });
        self.espeak_rx = Some(rx);
        self.voices_msg = Some((false, "Downloading and installing espeak-ng (12 MB)…".into()));
    }

    fn poll_espeak_install(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.espeak_rx {
            match rx.try_recv() {
                Ok(Ok(bin)) => {
                    self.voices_msg = Some((false, format!("espeak-ng installed at {}.", bin.display())));
                    self.espeak_rx = None;
                    self.start_hardware_scan();
                }
                Ok(Err(err)) => {
                    self.voices_msg = Some((true, err));
                    self.espeak_rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.espeak_rx = None,
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(80)),
            }
        }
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
        self.poll_setup();
        self.poll_llm_install();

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
        self.poll_espeak_install(ctx);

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

                                // Math / symbol reading engine toggle: Deterministic (Default) vs Hybrid AI (llama.cpp)
                                let is_det = self.settings.math_engine == MathSpeechEngine::Deterministic;
                                let hybrid_ready = tts::is_hybrid_ready(
                                    self.settings.llm_model,
                                    self.settings.custom_dir.as_deref(),
                                    &self.settings.llm_endpoint,
                                );
                                if ui
                                    .selectable_label(is_det, "Rules")
                                    .on_hover_text("Default: instant deterministic engine for math, symbols, and equations")
                                    .clicked()
                                    && !is_det
                                {
                                    self.settings.math_engine = MathSpeechEngine::Deterministic;
                                    let _ = self.settings.save();
                                    if is_playing {
                                        self.begin_speaking(ctx, self.current_idx);
                                    }
                                }
                                let ai_tip = if hybrid_ready {
                                    format!(
                                        "Hybrid AI (llama.cpp · {}): rewrites math/equation sentences naturally on CPU while plain prose bypasses the LLM",
                                        self.settings.llm_model.spec().name
                                    )
                                } else {
                                    "Hybrid AI (llama.cpp): pick and download a small CPU model to verbalize math & equations naturally".into()
                                };
                                if ui
                                    .selectable_label(!is_det, "Hybrid AI")
                                    .on_hover_text(ai_tip)
                                    .clicked()
                                {
                                    if hybrid_ready {
                                        if is_det {
                                            self.settings.math_engine = MathSpeechEngine::HybridLlm;
                                            let _ = self.settings.save();
                                            if is_playing {
                                                self.begin_speaking(ctx, self.current_idx);
                                            }
                                        }
                                    } else {
                                        self.open_dialog_tab(ModalTab::HybridAi);
                                    }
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

                                // Speaker picker for any active multi-speaker model (Supertonic 2, Kokoro-82M, Orpheus 3B, CSM-1B)
                                let active_voice = tts::find_active_voice_model(&self.settings);
                                if let Some((_, active_id)) = active_voice.as_ref() {
                                    let speakers = active_id.speakers();
                                    if !speakers.is_empty() {
                                        let cur_sp = self.settings.effective_speaker_for(*active_id);
                                        if self.settings.speaker != cur_sp {
                                            self.settings.speaker = cur_sp.clone();
                                        }
                                        let prev_sp = self.settings.speaker.clone();
                                        let short_label = speakers
                                            .iter()
                                            .find(|o| o.id == self.settings.speaker)
                                            .map(|o| o.label.split(" — ").next().unwrap_or(o.id))
                                            .unwrap_or(&self.settings.speaker);
                                        egui::ComboBox::from_id_salt("read-aloud-speaker")
                                            .width(74.0)
                                            .selected_text(short_label)
                                            .show_ui(ui, |ui| {
                                                for opt in speakers {
                                                    ui.selectable_value(
                                                        &mut self.settings.speaker,
                                                        opt.id.to_string(),
                                                        opt.label,
                                                    );
                                                }
                                            });
                                        if self.settings.speaker != prev_sp {
                                            let _ = self.settings.save();
                                            if is_playing {
                                                self.begin_speaking(ctx, self.current_idx);
                                            }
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

    fn poll_setup(&mut self) {
        let done = {
            let Some(job) = self.setup_job.as_ref() else { return };
            let guard = job.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.done.clone().map(|res| (guard.model, guard.target_dir.clone(), res))
        };
        let Some((model, _dir, result)) = done else { return };
        self.setup_job = None;
        match result {
            Ok(rt_dir) => {
                self.settings.model = model;
                self.selected_model = model;
                self.settings.speaker = self.settings.effective_speaker_for(model);
                if let Err(e) = self.settings.save() {
                    self.voices_msg = Some((true, format!("Set up, but could not save settings: {e}")));
                } else {
                    self.voices_msg = Some((
                        false,
                        format!(
                            "{} is ready in {} and enabled. Press Play — k-pdf will start and stop it automatically.",
                            model.spec().name,
                            rt_dir.display()
                        ),
                    ));
                }
            }
            Err(e) => self.voices_msg = Some((true, e)),
        }
    }

    fn start_managed_setup(&mut self, ctx: &egui::Context, id: VoiceModelId) {
        if self.download.is_some() || self.setup_job.is_some() {
            return;
        }
        let Some(target_dir) = self.effective_custom_dir().or_else(tts::user_voices_dir) else {
            self.voices_msg = Some((true, "Could not determine a folder to install into. Set a voices folder first.".into()));
            return;
        };
        if self.effective_custom_dir() != self.settings.custom_dir {
            self.settings.custom_dir = self.effective_custom_dir();
            let _ = self.settings.save();
        }
        let hw = self
            .hardware
            .clone()
            .unwrap_or_else(|| HardwareReport::scan(Some(target_dir.as_path())));
        let state = Arc::new(Mutex::new(SetupState {
            model: id,
            target_dir: target_dir.clone(),
            step_index: 0,
            step_count: 4,
            stage: "Preparing isolated environment…".into(),
            detail: String::new(),
            done: None,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let st_bg = state.clone();
        let c_bg = cancel.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = tts::setup_runtime(&target_dir, id, &hw, &c_bg, |p| {
                let mut g = st_bg.lock().unwrap_or_else(|e| e.into_inner());
                g.step_index = p.step_index;
                g.step_count = p.step_count;
                g.stage = p.stage;
                g.detail = p.detail;
                ctx_bg.request_repaint();
            });
            {
                let mut g = st_bg.lock().unwrap_or_else(|e| e.into_inner());
                g.done = Some(res);
            }
            ctx_bg.request_repaint();
        });
        self.voices_msg = None;
        self.setup_job = Some(SetupJob { state, cancel });
    }

    fn delete_managed_runtime(&mut self, id: VoiceModelId) {
        let Some(dir) = tts::find_managed_runtime(id, self.settings.custom_dir.as_deref()) else {
            return;
        };
        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(SynthCmd::Unload);
        }
        match tts::remove_runtime(&dir, id) {
            Ok(()) => {
                self.voices_msg = Some((
                    false,
                    format!("Removed {} runtime from {}.", id.spec().name, dir.display()),
                ));
            }
            Err(e) => self.voices_msg = Some((true, e)),
        }
    }

    fn poll_llm_install(&mut self) {
        let done = {
            let Some(job) = self.llm_job.as_ref() else { return };
            let guard = job.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.done.clone().map(|res| (guard.model, guard.target_dir.clone(), res))
        };
        let Some((model, dir, result)) = done else { return };
        self.llm_job = None;
        match result {
            Ok(_) => {
                self.settings.llm_model = model;
                self.selected_llm = model;
                self.settings.math_engine = MathSpeechEngine::HybridLlm;
                if let Err(e) = self.settings.save() {
                    self.voices_msg = Some((true, format!("Downloaded, but could not save settings: {e}")));
                } else {
                    self.voices_msg = Some((
                        false,
                        format!(
                            "{} & llama.cpp runtime installed in {} and Hybrid AI mode enabled.",
                            model.spec().name,
                            tts::llm_dir(&dir).display()
                        ),
                    ));
                }
            }
            Err(e) => self.voices_msg = Some((true, e)),
        }
    }

    fn start_llm_install(&mut self, ctx: &egui::Context, id: LlmModelId) {
        if self.download.is_some() || self.setup_job.is_some() || self.llm_job.is_some() {
            return;
        }
        let Some(target_dir) = self.effective_custom_dir().or_else(tts::user_voices_dir) else {
            self.voices_msg = Some((
                true,
                "Could not determine a folder to save models in. Set a folder under Voices first.".into(),
            ));
            return;
        };
        if self.effective_custom_dir() != self.settings.custom_dir {
            self.settings.custom_dir = self.effective_custom_dir();
            let _ = self.settings.save();
        }
        let spec = id.spec();
        let state = Arc::new(Mutex::new(LlmInstallState {
            model: id,
            target_dir: target_dir.clone(),
            stage: format!("Preparing llama.cpp & {}…", spec.filename),
            downloaded: 0,
            total: spec.bytes,
            verifying: false,
            done: None,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let st_bg = state.clone();
        let c_bg = cancel.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = tts::install_hybrid_llm(&target_dir, id, &c_bg, |p| {
                let mut g = st_bg.lock().unwrap_or_else(|e| e.into_inner());
                g.stage = p.stage;
                g.downloaded = p.downloaded;
                g.total = p.total;
                g.verifying = p.verifying;
                ctx_bg.request_repaint();
            });
            {
                let mut g = st_bg.lock().unwrap_or_else(|e| e.into_inner());
                g.done = Some(res);
            }
            ctx_bg.request_repaint();
        });
        self.voices_msg = None;
        self.llm_job = Some(LlmInstallJob { state, cancel });
    }

    fn delete_llm_model(&mut self, id: LlmModelId) {
        let Some(dir) = tts::find_llm_model(id, self.settings.custom_dir.as_deref()) else {
            return;
        };
        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(SynthCmd::Unload);
        }
        match tts::remove_llm_model(&dir, id) {
            Ok(()) => {
                if self.settings.llm_model == id && self.settings.llm_endpoint.trim().is_empty() {
                    self.settings.math_engine = MathSpeechEngine::Deterministic;
                    let _ = self.settings.save();
                }
                self.voices_msg = Some((
                    false,
                    format!("Removed {} from {}.", id.spec().name, tts::llm_dir(&dir).display()),
                ));
            }
            Err(e) => self.voices_msg = Some((true, e)),
        }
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
        // Poll background hardware scan & server connectivity probe.
        if let Some(rx) = &self.hw_scan {
            match rx.try_recv() {
                Ok(report) => {
                    self.hardware = Some(report);
                    self.hw_scan = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.hw_scan = None,
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(80)),
            }
        }
        if let Some(rx) = &self.probe_rx {
            match rx.try_recv() {
                Ok(Ok(msg)) => {
                    self.voices_msg = Some((false, msg));
                    self.probe_rx = None;
                }
                Ok(Err(err)) => {
                    self.voices_msg = Some((true, err));
                    self.probe_rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.probe_rx = None,
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(80)),
            }
        }

        self.poll_espeak_install(ctx);

        let mut action = None;
        let mut close = false;
        let custom_dir = self.effective_custom_dir();
        let default_dir = tts::user_voices_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "default voices folder".into());
        let active_resolved = tts::find_active_voice_model(&self.settings);

        let modal = theme::modal("tts-voices").show(ctx, |ui| {
            ui.set_width(600.0);
            let p = theme::palette(ui);
            let amber = if ui.visuals().dark_mode {
                egui::Color32::from_rgb(245, 190, 80)
            } else {
                egui::Color32::from_rgb(175, 105, 0)
            };
            let ok_green = if ui.visuals().dark_mode {
                egui::Color32::from_rgb(110, 210, 130)
            } else {
                egui::Color32::from_rgb(25, 125, 55)
            };

            ui.horizontal(|ui| {
                ui.heading("Read Aloud");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let busy_tab = self.download.is_some() || self.setup_job.is_some() || self.llm_job.is_some();
                    ui.add_enabled_ui(!busy_tab, |ui| {
                        ui.selectable_value(&mut self.modal_tab, ModalTab::HybridAi, "Math & AI Reader");
                        ui.selectable_value(&mut self.modal_tab, ModalTab::Voices, "Voices");
                    });
                });
            });
            ui.add_space(4.0);
            let subtitle = match self.modal_tab {
                ModalTab::Voices => {
                    "Choose a built-in CPU neural voice (one-click offline download) or connect a GPU-class model running locally. Hardware is scanned automatically so you know what runs well on your machine."
                }
                ModalTab::HybridAi => {
                    "Choose how Read Aloud speaks math, symbols, and equations. The built-in deterministic engine is default (instant, offline, zero extra RAM); optionally enable Hybrid AI (llama.cpp) with a small CPU model from the catalog."
                }
            };
            ui.label(RichText::new(subtitle).color(p.weak).size(12.5));
            ui.add_space(10.0);

            // --- Detected Hardware panel ---
            egui::Frame::new()
                .fill(p.hover)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(9))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Detected hardware").strong().size(12.5));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if self.hw_scan.is_some() {
                                ui.spinner();
                                ui.label(RichText::new("Scanning…").size(11.5).color(p.weak));
                            } else if ui.small_button("Rescan").clicked() {
                                self.start_hardware_scan();
                            }
                        });
                    });
                    if let Some(hw) = &self.hardware {
                        ui.add_space(3.0);
                        meta_row(
                            ui,
                            "CPU",
                            &format!("{} threads · {} {} · {}", hw.cpu_cores, hw.arch, hw.simd, hw.cpu_name),
                            None,
                        );
                        meta_row(ui, "Memory", &hw.ram_summary(), None);
                        meta_row(
                            ui,
                            "GPU / VRAM",
                            &hw.gpu_summary(),
                            Some(if hw.gpus.is_empty() { p.weak } else { ok_green }),
                        );
                        let mut tools = Vec::new();
                        if let Some(free_mb) = hw.free_disk_mb {
                            tools.push(format!("{:.1} GB free disk", free_mb as f64 / 1024.0));
                        }
                        tools.push(if hw.has_espeak {
                            "espeak-ng: installed".into()
                        } else {
                            "espeak-ng: not found (optional)".into()
                        });
                        if hw.has_python {
                            tools.push("python3: found".into());
                        }
                        if hw.has_docker {
                            tools.push("docker: found".into());
                        }
                        meta_row(ui, "Disk & tools", &tools.join(" · "), None);
                    } else {
                        ui.label(RichText::new("Probing CPU, RAM, GPU/VRAM, and disk space…").size(12.0).color(p.weak));
                    }
                });

            ui.add_space(10.0);

            if self.modal_tab == ModalTab::HybridAi {
                self.show_hybrid_ai_tab(ui, ctx, &custom_dir, amber, ok_green, &mut close);
                return;
            }

            // --- Voice model dropdown ---
            ui.label(RichText::new("Voice model").strong());
            ui.add_space(4.0);
            let busy = self.download.is_some() || self.setup_job.is_some() || self.llm_job.is_some();
            let spec = self.selected_model.spec();
            let installed_for = |id: VoiceModelId| {
                if id.is_local_server() {
                    tts::find_managed_runtime(id, custom_dir.as_deref())
                } else {
                    tts::find_voice_model(id, custom_dir.as_deref())
                }
            };
            let hw_ref = self.hardware.as_ref();
            let label_for = |id: VoiceModelId| {
                let s = id.spec();
                let hw_tag = hw_ref
                    .map(|h| format!(" · {}", h.evaluate(s).status.badge()))
                    .unwrap_or_default();
                match s.backend {
                    VoiceBackend::NativeCpu => {
                        if installed_for(id).is_some() {
                            format!("{}  [Installed{hw_tag}]", s.name)
                        } else {
                            format!("{}  ({}{hw_tag})", s.name, compress::size(s.total_bytes()))
                        }
                    }
                    VoiceBackend::LocalServer { .. } => {
                        if installed_for(id).is_some() {
                            format!("{}  [Ready · Auto-start{hw_tag}]", s.name)
                        } else {
                            format!("{}  [Auto-setup{hw_tag}]", s.name)
                        }
                    }
                }
            };
            ui.add_enabled_ui(!busy, |ui| {
                egui::ComboBox::from_id_salt("tts-voice-select")
                    .width(ui.available_width())
                    .selected_text(label_for(self.selected_model))
                    .show_ui(ui, |ui| {
                        for id in VoiceModelId::ALL {
                            if ui.selectable_value(&mut self.selected_model, id, label_for(id)).clicked() {
                                self.endpoint_input = self.settings.endpoint_for(id);
                                self.voices_msg = None;
                            }
                        }
                    });
            });
            ui.add_space(8.0);

            // --- Scrollable Model Metadata, Compatibility Verdict & Instructions ---
            let installed_dir = installed_for(self.selected_model);
            let is_server = matches!(spec.backend, VoiceBackend::LocalServer { .. });
            let is_active = active_resolved.as_ref().is_some_and(|(_, id)| *id == self.selected_model);

            egui::ScrollArea::vertical()
                .id_salt("tts-voice-details-scroll")
                .max_height(320.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    // Hardware compatibility verdict for the selected model
                    let mut install_espeak_clicked = false;
                    if let Some(hw) = &self.hardware {
                        let compat = hw.evaluate(spec);
                        let (badge_color, border_color) = match compat.status {
                            CompatibilityStatus::Recommended => (ok_green, ok_green.gamma_multiply(0.45)),
                            CompatibilityStatus::CanRunSlowly => (amber, amber.gamma_multiply(0.55)),
                            CompatibilityStatus::Insufficient => (p.danger, p.danger.gamma_multiply(0.55)),
                        };
                        egui::Frame::new()
                            .fill(p.hover)
                            .stroke(Stroke::new(1.0, border_color))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(&compat.headline).strong().size(12.5).color(badge_color));
                                for note in &compat.notes {
                                    ui.add_space(2.0);
                                    ui.label(RichText::new(format!("• {note}")).size(11.5).color(p.text));
                                }
                                if cfg!(windows) && spec.benefits_from_espeak && !hw.has_espeak {
                                    ui.add_space(6.0);
                                    if self.espeak_rx.is_some() {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label(RichText::new("Installing espeak-ng…").size(11.5).color(p.weak));
                                        });
                                    } else if ui
                                        .button(format!(
                                            "Install espeak-ng ({})",
                                            compress::size(tts::ESPEAK_WIN_MSI_BYTES)
                                        ))
                                        .on_hover_text("Download and extract official espeak-ng portably into k-pdf's voices folder (no admin required)")
                                        .clicked()
                                    {
                                        install_espeak_clicked = true;
                                    }
                                }
                            });
                        ui.add_space(8.0);
                    }
                    if install_espeak_clicked {
                        self.start_espeak_install(ctx);
                    }

                    // Metadata & plain-English explanation card
                    egui::Frame::new()
                        .fill(p.hover)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(spec.summary).size(12.5));
                            ui.add_space(6.0);
                            ui.label(RichText::new("What you should know").strong().size(12.0));
                            ui.label(RichText::new(spec.what_to_know).size(11.8).color(p.weak));
                            ui.add_space(6.0);

                            let status_text = if is_server {
                                match (&installed_dir, is_active) {
                                    (Some(dir), true) => format!(
                                        "Active — auto-starts on Play (installed in {})",
                                        tts::runtime_dir(dir, self.selected_model).display()
                                    ),
                                    (Some(dir), false) => format!(
                                        "Installed (auto-starts on Play) in {}",
                                        tts::runtime_dir(dir, self.selected_model).display()
                                    ),
                                    (None, true) => format!(
                                        "Active (external URL {}) — click Auto-install below for automatic local management",
                                        self.settings.endpoint_for(self.selected_model)
                                    ),
                                    (None, false) => "Not set up yet — click Auto-install & set up below".into(),
                                }
                            } else {
                                match (&installed_dir, is_active) {
                                    (Some(dir), true) => format!("Active — installed in {}", dir.display()),
                                    (Some(dir), false) => format!("Installed in {}", dir.display()),
                                    (None, _) => "Not downloaded yet".into(),
                                }
                            };
                            let status_color = if is_active {
                                p.accent
                            } else if installed_dir.is_some() {
                                p.text
                            } else {
                                p.weak
                            };
                            meta_row(ui, "Status", &status_text, Some(status_color));
                            meta_row(ui, "Hardware", spec.hardware.summary, None);
                            meta_row(ui, "Quality", spec.quality, None);
                            meta_row(ui, "Languages", spec.languages, None);
                            if !is_server {
                                meta_row(
                                    ui,
                                    "Download",
                                    &format!("{} ({} files, SHA-256 verified)", compress::size(spec.total_bytes()), spec.files.len()),
                                    None,
                                );
                            }
                            meta_row(ui, "Architecture", spec.architecture, None);
                            meta_row(ui, "License", spec.license, None);
                            meta_row(ui, "Source", spec.source, None);
                        });

                    ui.add_space(8.0);

                    // Setup & run instructions box
                    egui::Frame::new()
                        .fill(p.hover)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let hdr = if is_server {
                                "How to set up and run this GPU model"
                            } else {
                                "How to install and use"
                            };
                            ui.label(RichText::new(hdr).strong().size(12.0));
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(RichText::new(spec.setup_instructions).size(11.5).monospace())
                                    .selectable(true)
                                    .wrap(),
                            );
                        });

                    ui.add_space(8.0);

                    // Voices folder (used for both native ONNX models and auto-managed runtimes)
                    ui.label(RichText::new("Voices & runtimes folder").strong().size(12.0));
                    ui.add_space(3.0);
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
                        Some(d) if d.is_dir() => format!("Storing voices & isolated runtimes in {}", d.display()),
                        Some(d) => format!("Folder will be created on install: {}", d.display()),
                        None => format!("Default location: {default_dir} (or K_PDF_TTS_MODELS)"),
                    };
                    ui.label(RichText::new(location_note).size(11.0).color(p.weak));

                    // Optional advanced server URL override for power users running on a remote GPU host
                    if let VoiceBackend::LocalServer { default_endpoint, .. } = spec.backend {
                        ui.add_space(6.0);
                        egui::CollapsingHeader::new(RichText::new("Advanced: custom / remote server URL").size(11.5).color(p.weak))
                            .id_salt("tts-advanced-endpoint")
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("Leave as default for automatic local startup. Only change this if you want k-pdf to connect to an already-running OpenAI-compatible server on another port or machine.")
                                        .size(11.0)
                                        .color(p.weak),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    let is_custom = self.endpoint_input.trim() != default_endpoint
                                        && !self.endpoint_input.trim().is_empty();
                                    let field_w = (ui.available_width() - if is_custom { 172.0 } else { 112.0 }).max(150.0);
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut self.endpoint_input)
                                            .hint_text(default_endpoint)
                                            .desired_width(field_w),
                                    );
                                    if resp.lost_focus() {
                                        self.settings.set_endpoint_for(self.selected_model, &self.endpoint_input);
                                        let _ = self.settings.save();
                                    }
                                    if ui
                                        .add_enabled(self.probe_rx.is_none(), egui::Button::new("Test connection"))
                                        .clicked()
                                    {
                                        self.settings.set_endpoint_for(self.selected_model, &self.endpoint_input);
                                        let _ = self.settings.save();
                                        let url = self.settings.endpoint_for(self.selected_model);
                                        self.start_server_probe(ctx, url);
                                    }
                                    if is_custom && ui.button("Reset").clicked() {
                                        self.endpoint_input = default_endpoint.to_string();
                                        self.settings.set_endpoint_for(self.selected_model, default_endpoint);
                                        let _ = self.settings.save();
                                    }
                                });
                            });
                    }
                });

            // --- Download / Auto-setup progress ---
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
            } else if let Some(job) = &self.setup_job {
                let st = job.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
                ui.add_space(10.0);
                let frac = ((st.step_index as f32 + 0.35) / st.step_count.max(1) as f32).clamp(0.05, 0.98);
                let label = format!("Step {}/{}: {}", st.step_index + 1, st.step_count, st.stage);
                ui.add(egui::ProgressBar::new(frac).text(label).animate(true));
                if !st.detail.is_empty() {
                    ui.label(RichText::new(&st.detail).size(11.0).color(p.weak).monospace());
                }
                ctx.request_repaint_after(Duration::from_millis(120));
            }

            if let Some((is_err, msg)) = &self.voices_msg {
                ui.add_space(8.0);
                ui.colored_label(if *is_err { p.danger } else { p.accent }, msg);
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if let Some(dl) = &self.download {
                    if ui.button("Cancel download").clicked() {
                        dl.cancel.store(true, Ordering::Relaxed);
                    }
                } else if let Some(job) = &self.setup_job {
                    if ui.button("Cancel setup").clicked() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                } else if is_server {
                    if installed_dir.is_none() {
                        let label = format!("Auto-install & set up (~{:.1} GB)", spec.hardware.disk_mb as f64 / 1024.0);
                        if theme::primary_button(ui, &label).clicked() {
                            self.start_managed_setup(ctx, self.selected_model);
                        }
                        if ui
                            .button("Use custom URL")
                            .on_hover_text("Skip local auto-install and connect to an external OpenAI-compatible server")
                            .clicked()
                        {
                            self.settings.set_endpoint_for(self.selected_model, &self.endpoint_input);
                            self.settings.model = self.selected_model;
                            self.settings.speaker = self.settings.effective_speaker_for(self.selected_model);
                            if let Err(e) = self.settings.save() {
                                self.voices_msg = Some((true, format!("Could not save voice choice: {e}")));
                            } else {
                                self.voices_msg = Some((
                                    false,
                                    format!(
                                        "Switched to {} ({}).",
                                        spec.name,
                                        self.settings.endpoint_for(self.selected_model)
                                    ),
                                ));
                            }
                        }
                    } else {
                        if !is_active {
                            if theme::primary_button(ui, "Use this voice").clicked() {
                                self.settings.set_endpoint_for(self.selected_model, &self.endpoint_input);
                                self.settings.model = self.selected_model;
                                self.settings.speaker = self.settings.effective_speaker_for(self.selected_model);
                                if let Err(e) = self.settings.save() {
                                    self.voices_msg = Some((true, format!("Could not save voice choice: {e}")));
                                } else {
                                    self.voices_msg = Some((
                                        false,
                                        format!("Switched to {} (auto-starts on Play).", spec.name),
                                    ));
                                }
                            }
                        } else {
                            ui.label(RichText::new("Currently active").color(p.accent));
                        }
                        if ui
                            .button("Remove runtime")
                            .on_hover_text("Delete isolated Python environment to free disk space")
                            .clicked()
                        {
                            self.delete_managed_runtime(self.selected_model);
                        }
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
                            self.settings.speaker = self.settings.effective_speaker_for(self.selected_model);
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

    fn show_hybrid_ai_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        custom_dir: &Option<PathBuf>,
        amber: egui::Color32,
        ok_green: egui::Color32,
        close: &mut bool,
    ) {
        let p = theme::palette(ui);
        let busy = self.llm_job.is_some() || self.download.is_some() || self.setup_job.is_some();

        // --- Reading engine radio selector ---
        ui.label(RichText::new("Math & symbol reading engine").strong());
        ui.add_space(4.0);
        let prev_engine = self.settings.math_engine;
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(
                    &mut self.settings.math_engine,
                    MathSpeechEngine::Deterministic,
                    "Deterministic rules (Default — instant, 0 extra RAM)",
                );
                ui.radio_value(
                    &mut self.settings.math_engine,
                    MathSpeechEngine::HybridLlm,
                    "Hybrid AI (llama.cpp CPU GGUF)",
                );
            });
        });
        if self.settings.math_engine != prev_engine {
            let _ = self.settings.save();
            if self.settings.math_engine == MathSpeechEngine::Deterministic {
                if let Some(tx) = &self.worker_tx {
                    let _ = tx.send(SynthCmd::Unload);
                }
                self.voices_msg = Some((false, "Using the default deterministic math & symbol engine.".into()));
            } else if tts::is_hybrid_ready(self.settings.llm_model, custom_dir.as_deref(), &self.settings.llm_endpoint) {
                self.voices_msg = Some((
                    false,
                    format!(
                        "Hybrid AI enabled ({}). Plain prose still bypasses the LLM for instant playback.",
                        self.settings.llm_model.spec().name
                    ),
                ));
            } else {
                self.voices_msg = Some((
                    false,
                    "Select a CPU model below and click Download & Set Up to enable Hybrid AI.".into(),
                ));
            }
        }
        ui.add_space(8.0);

        // --- CPU GGUF model catalog dropdown ---
        ui.label(RichText::new("Hybrid AI model catalog (llama.cpp · GGUF)").strong());
        ui.add_space(4.0);
        let hw_ref = self.hardware.as_ref();
        let label_for_llm = |id: LlmModelId| {
            let s = id.spec();
            let hw_tag = hw_ref
                .map(|h| format!(" · {}", tts::evaluate_llm_hardware(h, s).status.badge()))
                .unwrap_or_default();
            if tts::find_llm_model(id, custom_dir.as_deref()).is_some() {
                format!("{}  [Installed{hw_tag}]", s.name)
            } else {
                format!("{}  ({}{hw_tag})", s.name, compress::size(s.bytes))
            }
        };
        ui.add_enabled_ui(!busy, |ui| {
            egui::ComboBox::from_id_salt("tts-llm-select")
                .width(ui.available_width())
                .selected_text(label_for_llm(self.selected_llm))
                .show_ui(ui, |ui| {
                    for id in LlmModelId::ALL {
                        if ui.selectable_value(&mut self.selected_llm, id, label_for_llm(id)).clicked() {
                            self.voices_msg = None;
                        }
                    }
                });
        });
        ui.add_space(8.0);

        let spec = self.selected_llm.spec();
        let installed_model_dir = tts::find_llm_model(self.selected_llm, custom_dir.as_deref());
        let llama_bin = tts::find_llama_server(custom_dir.as_deref());
        let is_selected_active = self.settings.math_engine == MathSpeechEngine::HybridLlm
            && self.settings.llm_model == self.selected_llm
            && (installed_model_dir.is_some() && llama_bin.is_some() || !self.settings.llm_endpoint.trim().is_empty());

        egui::ScrollArea::vertical()
            .id_salt("tts-llm-details-scroll")
            .max_height(300.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                // Hardware compatibility verdict
                if let Some(hw) = &self.hardware {
                    let compat = tts::evaluate_llm_hardware(hw, spec);
                    let (badge_color, border_color) = match compat.status {
                        CompatibilityStatus::Recommended => (ok_green, ok_green.gamma_multiply(0.45)),
                        CompatibilityStatus::CanRunSlowly => (amber, amber.gamma_multiply(0.55)),
                        CompatibilityStatus::Insufficient => (p.danger, p.danger.gamma_multiply(0.55)),
                    };
                    egui::Frame::new()
                        .fill(p.hover)
                        .stroke(Stroke::new(1.0, border_color))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(&compat.headline).strong().size(12.5).color(badge_color));
                            for note in &compat.notes {
                                ui.add_space(2.0);
                                ui.label(RichText::new(format!("• {note}")).size(11.5).color(p.text));
                            }
                        });
                    ui.add_space(8.0);
                }

                // Model metadata card
                egui::Frame::new()
                    .fill(p.hover)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(spec.summary).size(12.5));
                        ui.add_space(6.0);
                        ui.label(RichText::new("How Hybrid AI works").strong().size(12.0));
                        ui.label(RichText::new(spec.what_to_know).size(11.8).color(p.weak));
                        ui.add_space(6.0);

                        let runtime_status = match &llama_bin {
                            Some(bin) => format!("Ready ({})", bin.display()),
                            None => "Auto-installed on first download (~20–28 MB official llama.cpp binary)".into(),
                        };
                        let model_status = match (&installed_model_dir, is_selected_active) {
                            (Some(d), true) => format!("Active — installed in {}", tts::llm_dir(d).display()),
                            (Some(d), false) => format!("Installed in {}", tts::llm_dir(d).display()),
                            (None, _) => "Not downloaded yet".into(),
                        };
                        meta_row(
                            ui,
                            "Model status",
                            &model_status,
                            Some(if is_selected_active {
                                p.accent
                            } else if installed_model_dir.is_some() {
                                p.text
                            } else {
                                p.weak
                            }),
                        );
                        meta_row(ui, "llama.cpp", &runtime_status, None);
                        meta_row(
                            ui,
                            "Download",
                            &format!("{} (GGUF {}, SHA-256 verified)", compress::size(spec.bytes), spec.quantization),
                            None,
                        );
                        meta_row(
                            ui,
                            "Memory",
                            &format!("{} GB RAM min ({} GB rec) · {}", spec.min_ram_gb, spec.rec_ram_gb, spec.cpu_speed_note),
                            None,
                        );
                        meta_row(ui, "Architecture", spec.architecture, None);
                        meta_row(ui, "License", spec.license, None);
                        meta_row(ui, "Source", spec.source, None);
                    });

                ui.add_space(8.0);

                // Optional external OpenAI-compatible endpoint (Ollama, LM Studio, or user-run llama-server)
                egui::CollapsingHeader::new(
                    RichText::new("Advanced: connect an existing local server (Ollama / LM Studio / llama-server)")
                        .size(11.5)
                        .color(p.weak),
                )
                .id_salt("tts-llm-custom-endpoint")
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Leave blank to let k-pdf auto-manage llama-server locally. Or enter any OpenAI-compatible http:// URL (for example http://127.0.0.1:11434 for Ollama).")
                            .size(11.0)
                            .color(p.weak),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let has_ep = !self.llm_endpoint_input.trim().is_empty();
                        let field_w = (ui.available_width() - if has_ep { 172.0 } else { 112.0 }).max(150.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.llm_endpoint_input)
                                .hint_text("Auto-managed llama.cpp (default)")
                                .desired_width(field_w),
                        );
                        if resp.lost_focus() {
                            self.settings.llm_endpoint = self.llm_endpoint_input.trim().to_string();
                            let _ = self.settings.save();
                        }
                        if ui
                            .add_enabled(has_ep && self.probe_rx.is_none(), egui::Button::new("Test connection"))
                            .clicked()
                        {
                            self.settings.llm_endpoint = self.llm_endpoint_input.trim().to_string();
                            let _ = self.settings.save();
                            self.start_server_probe(ctx, self.settings.llm_endpoint.clone());
                        }
                        if has_ep && ui.button("Clear").clicked() {
                            self.llm_endpoint_input.clear();
                            self.settings.llm_endpoint.clear();
                            let _ = self.settings.save();
                        }
                    });
                });
            });

        // --- Install progress bar ---
        if let Some(job) = &self.llm_job {
            let st = job.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
            ui.add_space(10.0);
            let frac = if st.total > 0 {
                (st.downloaded as f32 / st.total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let label = if st.verifying {
                st.stage.clone()
            } else {
                format!("{} — {} / {}", st.stage, compress::size(st.downloaded), compress::size(st.total))
            };
            ui.add(egui::ProgressBar::new(frac).text(label).animate(true));
            ctx.request_repaint_after(Duration::from_millis(80));
        }

        if let Some((is_err, msg)) = &self.voices_msg {
            ui.add_space(8.0);
            ui.colored_label(if *is_err { p.danger } else { p.accent }, msg);
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if let Some(job) = &self.llm_job {
                if ui.button("Cancel download").clicked() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            } else if installed_model_dir.is_none() || llama_bin.is_none() {
                let label = if llama_bin.is_none() {
                    format!("Download & Set Up ({} + llama.cpp)", compress::size(spec.bytes))
                } else {
                    format!("Download model ({})", compress::size(spec.bytes))
                };
                if theme::primary_button(ui, &label).clicked() {
                    self.start_llm_install(ctx, self.selected_llm);
                }
                if !self.llm_endpoint_input.trim().is_empty()
                    && ui.button("Use custom URL").clicked()
                {
                    self.settings.llm_endpoint = self.llm_endpoint_input.trim().to_string();
                    self.settings.llm_model = self.selected_llm;
                    self.settings.math_engine = MathSpeechEngine::HybridLlm;
                    let _ = self.settings.save();
                    self.voices_msg = Some((
                        false,
                        format!("Hybrid AI enabled using custom server {}.", self.settings.llm_endpoint),
                    ));
                }
            } else {
                if !is_selected_active {
                    if theme::primary_button(ui, "Use Hybrid AI with this model").clicked() {
                        self.settings.llm_model = self.selected_llm;
                        self.settings.math_engine = MathSpeechEngine::HybridLlm;
                        if let Err(e) = self.settings.save() {
                            self.voices_msg = Some((true, format!("Could not save Hybrid AI setting: {e}")));
                        } else {
                            self.voices_msg = Some((
                                false,
                                format!("Hybrid AI enabled with {} (llama.cpp auto-starts on Play).", spec.name),
                            ));
                        }
                    }
                } else {
                    ui.label(RichText::new("Hybrid AI active with this model").color(p.accent));
                }
                if ui
                    .button("Remove model")
                    .on_hover_text("Delete downloaded GGUF weights to free disk space")
                    .clicked()
                {
                    self.delete_llm_model(self.selected_llm);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    *close = true;
                }
            });
        });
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
    let mut loaded_llm: Option<LoadedLlm> = None;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            SynthCmd::Unload => {
                loaded = None;
                loaded_llm = None;
            }
            SynthCmd::Speak { units, start_idx, settings, stop } => {
                if stop.load(Ordering::SeqCst) {
                    continue;
                }
                run_speak_session(
                    &mut loaded,
                    &mut loaded_llm,
                    units,
                    start_idx,
                    &settings,
                    &stop,
                    &status,
                    &ctx,
                );
            }
        }
    }
}

fn ensure_hybrid_llm<'a>(
    loaded_llm: &'a mut Option<LoadedLlm>,
    units: &[SpeechUnit],
    start_idx: usize,
    settings: &TtsSettings,
    stop: &AtomicBool,
) -> (Option<&'a LlmRewriter>, &'static str) {
    if settings.math_engine != MathSpeechEngine::HybridLlm {
        *loaded_llm = None;
        return (None, "");
    }
    // Only spin up llama-server if at least one upcoming unit actually contains math/symbols.
    let has_upcoming_math = units[start_idx..].iter().any(|u| u.has_math);
    if !has_upcoming_math {
        return (None, " · Hybrid AI");
    }
    let want_ep = settings.llm_endpoint.trim().to_string();
    let need_reload = loaded_llm.as_ref().is_none_or(|l| {
        l.id != settings.llm_model
            || l.endpoint != want_ep
            || l.custom_dir != settings.custom_dir
    });
    if need_reload {
        *loaded_llm = None;
        match LlmRewriter::start(
            settings.llm_model,
            settings.custom_dir.as_deref(),
            &want_ep,
            stop,
        ) {
            Ok(rewriter) => {
                *loaded_llm = Some(LoadedLlm {
                    id: settings.llm_model,
                    endpoint: want_ep,
                    custom_dir: settings.custom_dir.clone(),
                    rewriter,
                });
            }
            Err(_) => {
                // Fall back gracefully to the deterministic math engine without interrupting speech.
                return (None, " · Rules fallback");
            }
        }
    }
    (loaded_llm.as_ref().map(|l| &l.rewriter), " · Hybrid AI")
}

fn spoken_text_for_unit(
    units: &[SpeechUnit],
    idx: usize,
    rewriter: Option<&LlmRewriter>,
    stop: &AtomicBool,
) -> String {
    let unit = &units[idx];
    if let Some(rw) = rewriter
        && unit.has_math
    {
        let prev = idx.checked_sub(1).and_then(|p| units.get(p)).map(|pu| pu.text.as_str());
        rw.rewrite(&unit.raw_text, &unit.text, prev, stop)
    } else {
        unit.text.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn run_speak_session(
    loaded: &mut Option<LoadedEngine>,
    loaded_llm: &mut Option<LoadedLlm>,
    units: Arc<Vec<SpeechUnit>>,
    start_idx: usize,
    settings: &TtsSettings,
    stop: &Arc<AtomicBool>,
    status: &Arc<Mutex<SharedStatus>>,
    ctx: &egui::Context,
) {
    let (rewriter, llm_badge) = ensure_hybrid_llm(loaded_llm, &units, start_idx, settings, stop);
    if stop.load(Ordering::SeqCst) {
        return;
    }

    let resolved = tts::find_active_voice_model(settings);
    let Some((dir, model_id)) = resolved else {
        // Immediate fallback to system speech so Read Aloud works before downloading a voice.
        {
            let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
            st.engine_label = format!("System voice{llm_badge}");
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
            let spoken = spoken_text_for_unit(&units, idx, rewriter, stop);
            if let Err(e) = speak_system_fallback(&spoken, settings.speed, stop) {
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
    let effective_speaker = settings.effective_speaker_for(model_id);
    let endpoint = settings.endpoint_for(model_id);
    let need_reload = loaded
        .as_ref()
        .is_none_or(|l| l.dir != dir || l.id != model_id || l.endpoint != endpoint);
    if need_reload {
        *loaded = None;
        let ep_opt = (!endpoint.is_empty()).then_some(endpoint.as_str());
        match TtsEngine::load_with_endpoint(&dir, model_id, &effective_speaker, ep_opt, stop) {
            Ok(engine) => {
                *loaded = Some(LoadedEngine {
                    dir,
                    id: model_id,
                    endpoint,
                    engine,
                })
            }
            Err(e) => {
                let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
                st.state = PlayState::Idle;
                st.error = Some(format!("Could not load voice model: {e}"));
                ctx.request_repaint();
                return;
            }
        }
    } else if let Some(l) = loaded.as_mut()
        && let Err(e) = l.engine.set_speaker(&effective_speaker)
    {
        let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
        st.state = PlayState::Idle;
        st.error = Some(format!("Could not switch speaker: {e}"));
        ctx.request_repaint();
        return;
    }

    let base_label = match model_id {
        VoiceModelId::Supertonic2 => format!("Supertonic 2 ({effective_speaker})"),
        VoiceModelId::Kokoro82m => format!("Kokoro-82M ({effective_speaker})"),
        VoiceModelId::PiperLessac => "Piper Lessac".into(),
        VoiceModelId::PiperRyan => "Piper Ryan".into(),
        VoiceModelId::PiperCori => "Piper Cori".into(),
        VoiceModelId::Chatterbox => "Chatterbox (local GPU server)".into(),
        VoiceModelId::Orpheus3b => format!("Orpheus 3B ({effective_speaker})"),
        VoiceModelId::F5Tts => "F5-TTS (local GPU server)".into(),
        VoiceModelId::SesameCsm => format!("Sesame CSM-1B (speaker {effective_speaker})"),
    };
    {
        let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
        st.engine_label = format!("{base_label}{llm_badge}");
        st.using_system_fallback = false;
    }

    // Two-thread lookahead: this thread rewrites math (if Hybrid AI is enabled)
    // and synthesizes up to 2 sentences ahead while a dedicated player thread
    // plays audio without gaps.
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
        let spoken = spoken_text_for_unit(&units, idx, rewriter, stop);
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match engine.synthesize(&spoken, settings.speed) {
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
        tts::silent_command("pw-play")
            .args(["--raw", "--rate", &rate, "--channels", "1", "--format", "s16", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .or_else(|_| {
                tts::silent_command("paplay")
                    .args(["--raw", &format!("--rate={rate}"), "--channels=1", "--format=s16le"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
            })
            .or_else(|_| {
                tts::silent_command("aplay")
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
    let mut child = tts::silent_command("afplay")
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
    use windows_sys::Win32::Media::Audio::{
        CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WHDR_DONE,
        waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
    };
    if audio.samples.is_empty() || stop.load(Ordering::SeqCst) {
        return Ok(());
    }

    let sample_rate = audio.sample_rate.max(8_000);
    let make_wfx = |channels: u16| WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: channels,
        nSamplesPerSec: sample_rate,
        nAvgBytesPerSec: sample_rate * u32::from(channels) * 2,
        nBlockAlign: channels * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };

    // Stream via WinMM `waveOut` (application media stream, just like browsers
    // and media players) rather than `PlaySoundW` (which uses System Sounds and
    // silently fails when System Sounds are muted or on non-44.1 kHz PCM).
    let mut hwo: HWAVEOUT = std::ptr::null_mut();
    let mut channels: u16 = 1;
    let mut wfx = make_wfx(1);
    let mut rc = unsafe { waveOutOpen(&mut hwo, WAVE_MAPPER, &wfx, 0, 0, CALLBACK_NULL) };
    if rc != 0 {
        // Fallback to duplicated stereo for audio drivers that reject mono streams.
        channels = 2;
        wfx = make_wfx(2);
        rc = unsafe { waveOutOpen(&mut hwo, WAVE_MAPPER, &wfx, 0, 0, CALLBACK_NULL) };
    }
    if rc != 0 {
        return Err(format!(
            "Could not open Windows audio output (waveOutOpen error {rc}). Check your default playback device."
        ));
    }

    let mut bytes = Vec::with_capacity(audio.samples.len() * usize::from(channels) * 2);
    for &s in &audio.samples {
        let le = s.to_le_bytes();
        bytes.extend_from_slice(&le);
        if channels == 2 {
            bytes.extend_from_slice(&le);
        }
    }

    let buf_len = match u32::try_from(bytes.len()) {
        Ok(n) => n,
        Err(_) => {
            unsafe { waveOutClose(hwo) };
            return Err("Audio buffer too large for Windows waveOut playback.".into());
        }
    };

    let mut hdr = WAVEHDR {
        lpData: bytes.as_mut_ptr(),
        dwBufferLength: buf_len,
        ..Default::default()
    };
    let hdr_size = std::mem::size_of::<WAVEHDR>() as u32;

    let rc = unsafe { waveOutPrepareHeader(hwo, &mut hdr, hdr_size) };
    if rc != 0 {
        unsafe { waveOutClose(hwo) };
        return Err(format!("Windows audio prepare failed (waveOutPrepareHeader error {rc})."));
    }

    let rc = unsafe { waveOutWrite(hwo, &mut hdr, hdr_size) };
    if rc != 0 {
        unsafe {
            waveOutUnprepareHeader(hwo, &mut hdr, hdr_size);
            waveOutClose(hwo);
        }
        return Err(format!("Windows audio write failed (waveOutWrite error {rc})."));
    }

    // Wait until WinMM sets WHDR_DONE (or user stops/pauses/skips).
    loop {
        if stop.load(Ordering::SeqCst) {
            unsafe { waveOutReset(hwo) };
            break;
        }
        // WAVEHDR is `#[repr(C, packed(1))]` in windows-sys, so read `dwFlags`
        // via raw pointer (`addr_of!` + `read_unaligned`) with a compiler fence
        // rather than creating an unaligned reference `&hdr.dwFlags`.
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
        let flags = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(hdr.dwFlags)) };
        if flags & WHDR_DONE != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    unsafe {
        waveOutUnprepareHeader(hwo, &mut hdr, hdr_size);
        waveOutClose(hwo);
    }
    Ok(())
}

fn speak_system_fallback(text: &str, speed: f32, stop: &AtomicBool) -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut child = {
        let wpm = (165.0 * speed).round().clamp(80.0, 380.0) as u32;
        tts::silent_command("espeak-ng")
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
        tts::silent_command("say")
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
        let ps = format!(
            "[Console]::InputEncoding=[System.Text.Encoding]::UTF8; \
             $t=[Console]::In.ReadToEnd(); \
             Add-Type -AssemblyName System.Speech; \
             $s=New-Object System.Speech.Synthesis.SpeechSynthesizer; \
             $s.SetOutputToDefaultAudioDevice(); \
             $s.Rate={rate}; \
             $s.Speak($t)"
        );
        let mut child = tts::silent_command("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start Windows speech: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        child
    };

    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                #[cfg(windows)]
                if !status.success() {
                    let mut err_msg = String::new();
                    if let Some(mut se) = child.stderr.take() {
                        use std::io::Read;
                        let _ = se.read_to_string(&mut err_msg);
                    }
                    let detail = err_msg.trim();
                    return Err(if detail.is_empty() {
                        "Windows built-in speech failed. Open Voices and download a neural voice (e.g. Supertonic 2).".into()
                    } else {
                        format!("Windows built-in speech failed: {detail}")
                    });
                }
                #[cfg(not(windows))]
                let _ = status;
                return Ok(());
            }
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
        let mut part_os = dest.as_os_str().to_os_string();
        part_os.push(".part");
        let part = PathBuf::from(part_os);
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
    tts::silent_command("curl")
        .args(["-fL", "--silent", "--show-error", "-o", &dest_str, url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            tts::silent_command("wget")
                .args(["-q", "-O", &dest_str, url])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        })
        .map_err(|e| format!("Could not start `curl` or `wget` to download voice files: {e}"))
}
