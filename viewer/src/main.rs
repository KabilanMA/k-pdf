//! k-pdf: a small desktop PDF viewer and editor.
//!
//! Usage: `k-pdf [file.pdf ...] [--page N] [--screenshot out.ppm]`, or
//! open files from the toolbar (Ctrl+O) or by dropping them onto the window.
//!
//! `--screenshot` saves the window once the visible pages have rendered and
//! then exits; it exists for automated checks of the UI.

// A window application: no console window on Windows (release builds).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod comments;
mod compress;
mod crop;
mod dialog;
mod editor;
mod fields;
mod form;
mod icons;
mod images;
mod links;
mod ocr_ui;
mod password;
mod positions;
mod present;
mod print;
mod read_aloud;
mod redact;
mod rotate;
#[cfg(feature = "script")]
mod script;
mod search;
mod selection;
mod sidebar;
mod signature;
mod stamp_ui;
mod tab;
mod tabs;
mod theme;
mod titlebar;
mod update_ui;
mod worker;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Key, Modifiers, Pos2, Rect, Sense, Stroke, Vec2};
use icons::Icon;
use k_pdf::LinkTarget;
use selection::Move;
use tab::{After, CommentAnchors, Fit, PasswordEvent, Startup, Tab, ZOOM_STEP, canonicalize_path, divider};
pub use tab::write_atomically;
use worker::Pool;

/// Mouse wheel distance per notch (egui's default is 40 points).
const WHEEL_SCROLL: f32 = 110.0;
/// Rendered pages across all open tabs are kept until they use more texture
/// memory than this.
const TEXTURE_BUDGET: usize = 256 * 1024 * 1024;
/// Total sidebar thumbnails kept across all open tabs.
const TOTAL_THUMB_BUDGET: usize = 400;
/// Recently closed file paths kept for Ctrl+Shift+T.
const MAX_CLOSED_TABS: usize = 20;

/// Time between frames while something moves (about 60 a second).
pub const FRAME: Duration = Duration::from_millis(16);

/// Command-line options.
#[derive(Default)]
struct Args {
    /// One or more PDFs, or images.
    paths: Vec<PathBuf>,
    page: Option<usize>,
    screenshot: Option<PathBuf>,
    #[cfg(feature = "script")]
    script: Option<PathBuf>,
}

fn parse_args() -> Args {
    let mut args = Args::default();
    let mut it = std::env::args_os().skip(1);
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--page") => args.page = it.next().and_then(|v| v.to_str()?.parse::<usize>().ok()),
            Some("--screenshot") => args.screenshot = it.next().map(PathBuf::from),
            #[cfg(feature = "script")]
            Some("--script") => args.script = it.next().map(PathBuf::from),
            Some("--version" | "-V") => {
                println!("k-pdf {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            Some("--help" | "-h") => {
                println!(
                    "k-pdf {}: a PDF viewer and editor\n\nUsage: k-pdf [file.pdf ... | image ...] [--page N]",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            _ => args.paths.push(PathBuf::from(a)),
        }
    }
    args
}

fn main() -> eframe::Result {
    // Text recognition (OCR) runs its networks on a pool of threads, by
    // default one per core; each thread's working memory adds up (over
    // 800 MB on a 10-core machine). Four read a page nearly as fast.
    if std::env::var_os("RTEN_NUM_THREADS").is_none() {
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4);
        // SAFETY: no other threads exist yet.
        unsafe { std::env::set_var("RTEN_NUM_THREADS", threads.to_string()) };
    }
    // glibc gives each thread that allocates its own memory arena and keeps
    // what's freed in it; with the recognition threads that alone came to
    // a few hundred megabytes. Two arenas are plenty for this app.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
        }
        const M_ARENA_MAX: std::ffi::c_int = -8;
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            // SAFETY: a glibc tuning call, made before any other thread runs.
            unsafe { mallopt(M_ARENA_MAX, 2) };
        }
    }
    k_pdf::update::cleanup_old_executables();
    let args = parse_args();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("k-pdf")
            // Matches k-pdf.desktop, so desktops show the right name and icon.
            .with_app_id("k-pdf")
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icon-128.rgba").to_vec(),
                width: 128,
                height: 128,
            })
            .with_inner_size([1000.0, 800.0])
            .with_min_inner_size([420.0, 300.0])
            .with_decorations(titlebar::NATIVE) // we draw our own title bar (not on macOS)
            .with_drag_and_drop(true),
        // Without vsync, a window the compositor doesn't draw (hidden, or
        // on a screen that isn't shown) can't hold up the app: with it,
        // finishing a frame waits for the compositor, which on Wayland
        // never comes for such a window, and the app freezes. The viewer
        // only repaints when something changes, and animations ask for
        // about 60 frames a second (see FRAME).
        glow_options: eframe::egui_glow::GlowConfiguration { vsync: false, ..Default::default() },
        ..Default::default()
    };
    eframe::run_native("k-pdf", options, Box::new(|cc| Ok(Box::new(Viewer::new(cc, args)))))
}

/// What a file dialog was shown for (tab-specific actions carry the tab's ID).
enum Asked {
    Open,
    /// A file to open, then something to do with it.
    OpenFor(Startup),
    /// Files to insert at a position in this tab.
    Insert(u64, usize),
    /// Images to add to the images shown in this tab, at a position.
    AddImages(u64, usize),
    /// Where to save this tab's document, then what to do.
    SaveAs(u64, After),
    /// Where to save this tab's images as a PDF, then what to do.
    SaveImages(u64, After),
    /// Where to save a compressed copy of this tab.
    Compress(u64, k_pdf::compress::CompressOptions),
    /// A photo or scan to take a signature from (for this tab).
    Signature(u64),
    /// A custom folder containing OCR models.
    OcrDir,
    /// A custom folder containing Read Aloud neural voice models.
    VoicesDir,
    /// An image to use as a watermark.
    WatermarkImage,
}

struct Screenshot {
    path: PathBuf,
    requested: bool,
    /// Frames to wait after everything is rendered, so the UI has settled.
    settle: u32,
    /// Close the window once it is taken (`--screenshot`).
    exit: bool,
}

struct Viewer {
    ctx: egui::Context,
    pool: Pool,
    frame: u64,

    /// Open tabs (empty means the initial start screen is shown without a tab bar).
    tabs: Vec<Tab>,
    /// Index of the active tab (valid whenever `!tabs.is_empty()`).
    active: usize,
    next_tab_id: u64,
    tabs_ui: tabs::TabBar,
    /// Recently closed file paths, for Ctrl+Shift+T.
    closed_tabs: Vec<PathBuf>,

    /// Light, dark, or as the system is set.
    theme: egui::ThemePreference,
    /// Pages shown dark for reading (lightness turned around, hues kept).
    dark_pages: bool,
    /// The window title last set.
    window_title: String,
    /// Whether the page sidebar is shown.
    show_sidebar: bool,
    /// Measured width of the toolbar's controls in its full (0) and
    /// compact (1) layouts, to pick the one that fits.
    toolbar_widths: [Option<f32>; 2],

    /// PDFs made of images, inserted into open documents (removed on exit).
    image_files: images::TempFiles,
    /// The file dialog that is open (see `dialog`).
    dialog: dialog::Dialog<Asked>,
    /// The OCR models download & configuration dialog.
    ocr_dialog: ocr_ui::OcrDialog,
    /// Self-updater dialog and silent background checker.
    update_dialog: update_ui::UpdateDialog,
    /// Watermark, headers & footers, and page numbers dialog.
    stamp_dialog: stamp_ui::StampDialog,
    /// Read Aloud controller, floating player bar, and neural voices dialog.
    read_aloud: read_aloud::ReadAloud,
    /// Signing: choosing a signature, or placing it (remembers last signature
    /// across tabs for the session).
    signing: signature::Signing,
    /// System fonts loaded into egui for Edit mode, shared across all tabs.
    editor_fonts: editor::FontCache,
    /// A presentation in progress, and whether presenting shows the presenter view.
    present: Option<present::Show>,
    presenter_view: bool,
    /// Mark form fields that can be filled in.
    highlight_fields: bool,

    /// Asking for a protected file's password: `(tab_id, prompt)`.
    password_prompt: Option<(u64, password::Prompt)>,
    /// The "save changes?" question is showing: `(tab_id, after)`.
    prompt: Option<(u64, After)>,
    /// "Replace the original file?" is showing: `(tab_id, after)`.
    confirm_overwrite: Option<(u64, After)>,
    /// Modified tab IDs waiting to be prompted while closing several tabs or
    /// the whole window.
    close_queue: Vec<u64>,
    /// Close the window once `close_queue` has been handled.
    closing_window: bool,
    /// Changes were saved or discarded, so the window may close.
    allow_close: bool,

    screenshot: Option<Screenshot>,
    #[cfg(feature = "script")]
    script: Option<script::Script>,
}

impl Viewer {
    fn new(cc: &eframe::CreationContext, args: Args) -> Self {
        let ctx = &cc.egui_ctx;
        theme::install(ctx);
        ctx.set_theme(egui::ThemePreference::System);
        ctx.options_mut(|o| {
            // Ctrl +/- zooms the document, not the whole interface.
            o.zoom_with_keyboard = false;
            o.input_options.line_scroll_speed = WHEEL_SCROLL;
        });
        ctx.all_styles_mut(|s| s.scroll_animation = egui::style::ScrollAnimation::new(6000.0, egui::Rangef::new(0.0, 0.06)));

        let mut viewer = Viewer {
            ctx: ctx.clone(),
            pool: Pool::start(ctx.clone()),
            frame: 0,
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 1,
            tabs_ui: tabs::TabBar::default(),
            closed_tabs: Vec::new(),
            theme: egui::ThemePreference::System,
            dark_pages: false,
            window_title: "k-pdf".into(),
            show_sidebar: true,
            toolbar_widths: [None; 2],
            image_files: images::TempFiles::default(),
            dialog: dialog::Dialog::default(),
            ocr_dialog: ocr_ui::OcrDialog::default(),
            update_dialog: update_ui::UpdateDialog::default(),
            stamp_dialog: stamp_ui::StampDialog::default(),
            read_aloud: read_aloud::ReadAloud::default(),
            signing: signature::Signing::default(),
            editor_fonts: editor::FontCache::default(),
            present: None,
            presenter_view: true,
            highlight_fields: true,
            password_prompt: None,
            prompt: None,
            confirm_overwrite: None,
            close_queue: Vec::new(),
            closing_window: false,
            allow_close: false,
            screenshot: args.screenshot.map(|path| Screenshot { path, requested: false, settle: 3, exit: true }),
            #[cfg(feature = "script")]
            script: args.script.map(|p| script::Script::load(&p).unwrap_or_else(|e| panic!("script: {e}"))),
        };
        let start_page = args.page.map(|p| p.saturating_sub(1));
        viewer.open_files_with(args.paths, start_page, None);
        let automated = viewer.screenshot.is_some() || {
            #[cfg(feature = "script")]
            {
                viewer.script.is_some()
            }
            #[cfg(not(feature = "script"))]
            {
                false
            }
        };
        if !automated {
            viewer.update_dialog.maybe_auto_check(&viewer.ctx);
        }
        viewer
    }

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    // ------------------------------------------------------------------
    // Tab lifecycle: open, switch, reorder, close
    // ------------------------------------------------------------------

    /// Opens one or more files: each PDF opens in its own tab (already-open
    /// files focus their existing tab; additional files stay lazy until
    /// selected), and images open together in an Images tab.
    fn open_files(&mut self, paths: Vec<PathBuf>) {
        self.open_files_with(paths, None, None);
    }

    fn open_files_with(&mut self, paths: Vec<PathBuf>, start_page: Option<usize>, startup: Option<Startup>) {
        if paths.is_empty() {
            return;
        }
        let (pictures, pdfs): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| images::is_image(p));
        let mut first_target: Option<usize> = None;
        let mut page_for_first = start_page;
        let mut reused_empty = false;

        for raw_pdf in pdfs {
            let pdf = canonicalize_path(raw_pdf);
            if let Some(existing) = self.tabs.iter().position(|t| t.file_path() == Some(pdf.as_path())) {
                if let Some(Startup::Form) = startup {
                    if self.tabs[existing].doc.is_some() {
                        self.tabs[existing].set_form_mode(true, &mut self.signing, &self.pool);
                    } else {
                        self.tabs[existing].startup = startup;
                    }
                }
                first_target.get_or_insert(existing);
                continue;
            }
            if !reused_empty && self.active_tab().is_some_and(Tab::is_empty) {
                reused_empty = true;
                let tab = &mut self.tabs[self.active];
                tab.pending_path = Some(pdf);
                tab.start_page = page_for_first.take();
                tab.startup = startup;
                tab.error = None;
                first_target.get_or_insert(self.active);
            } else {
                let id = self.alloc_tab_id();
                let mut tab = Tab::lazy(id, pdf, page_for_first.take(), self.dark_pages);
                tab.startup = startup;
                self.tabs.push(tab);
                first_target.get_or_insert(self.tabs.len() - 1);
            }
        }

        if !pictures.is_empty() {
            if !reused_empty && self.active_tab().is_some_and(Tab::is_empty) {
                self.tabs[self.active].open_images(pictures);
                first_target.get_or_insert(self.active);
            } else {
                let id = self.alloc_tab_id();
                let mut tab = Tab::new(id, self.dark_pages);
                tab.open_images(pictures);
                self.tabs.push(tab);
                first_target.get_or_insert(self.tabs.len() - 1);
            }
        }

        if let Some(target) = first_target {
            if target != self.active && self.active < self.tabs.len() {
                self.deactivate_tab(self.active);
            }
            self.active = target;
            self.sync_active_tab();
        }
    }

    /// Opens a new empty tab showing the start screen (Ctrl+T or `+`).
    fn new_tab(&mut self) {
        if self.tabs.is_empty() {
            return; // already on the start screen
        }
        self.deactivate_tab(self.active);
        let id = self.alloc_tab_id();
        self.tabs.push(Tab::new(id, self.dark_pages));
        self.active = self.tabs.len() - 1;
        self.sync_active_tab();
    }

    /// Reopens the most recently closed file in a new tab (Ctrl+Shift+T).
    fn reopen_closed_tab(&mut self) {
        while let Some(path) = self.closed_tabs.pop() {
            if path.exists() {
                self.open_files(vec![path]);
                return;
            }
        }
    }

    /// Switches from the current active tab to `index`.
    fn switch_to_tab(&mut self, index: usize) {
        if index >= self.tabs.len() || index == self.active {
            return;
        }
        self.deactivate_tab(self.active);
        self.active = index;
        self.sync_active_tab();
    }

    /// Cycles to the next (`delta = 1`) or previous (`delta = -1`) tab.
    fn step_tab(&mut self, forward: bool) {
        let n = self.tabs.len();
        if n <= 1 {
            return;
        }
        let next = if forward { (self.active + 1) % n } else { (self.active + n - 1) % n };
        self.switch_to_tab(next);
    }

    /// Reorders a tab without interrupting the active document's workers.
    fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let active_id = self.tabs[self.active].id;
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        if let Some(pos) = self.tab_index(active_id) {
            self.active = pos;
        }
    }

    /// Saves transient UI state when leaving `old_idx`.
    fn deactivate_tab(&mut self, old_idx: usize) {
        let Some(tab) = self.tabs.get_mut(old_idx) else { return };
        if let Some(event) = tab.editor.commit() {
            tab.handle_editor_event(event, &self.pool);
        }
        tab.close_comment(&self.pool);
        self.signing.cancel();
        tab.remember_position();
        tab.pending_offset = Some(tab.last_offset);
        if let Some(path) = tab.loading.take() {
            tab.pending_path = Some(path);
        }
        tab.last_want = (Vec::new(), 0.0);
        tab.sidebar.clear_pending();
        let chars = &tab.chars;
        tab.chars_requested.retain(|k| chars.contains_key(k));
        let ocr = &tab.ocr_text;
        tab.ocr_requested.retain(|k| ocr.contains_key(k));
        if self.password_prompt.as_ref().is_some_and(|(id, _)| *id == tab.id) {
            self.password_prompt = None;
        }
    }

    /// Points the shared worker pool at `self.tabs[self.active]` (loading it
    /// lazily if it hasn't been opened yet, or silently activating it).
    fn sync_active_tab(&mut self) {
        self.toolbar_widths = [None; 2];
        let Some(tab) = self.tabs.get_mut(self.active) else {
            self.pool.close();
            return;
        };
        tab.last_active_frame = self.frame;
        if let Some(path) = tab.pending_path.take() {
            tab.load(path, &self.pool, self.dark_pages);
        } else if let Some(path) = tab.doc.as_ref().map(|d| d.path.clone()) {
            tab.invalidate_for_dark_pages(self.dark_pages);
            let overlay = tab.editor.is_modified().then(|| Arc::new(tab.editor.changes().clone()));
            self.pool.activate(path, tab.added.clone(), overlay, self.dark_pages);
            for (path, _) in &tab.inserting {
                self.pool.add_document(path.clone());
            }
            for (path, _) in &tab.replacing {
                self.pool.add_document(path.clone());
            }
            if tab.search.open && tab.search.query.is_some() && tab.search.searched < tab.search.total {
                tab.search.dirty = true;
            }
        } else {
            self.pool.close();
        }
    }

    /// Requests closing `tab_ids`: unmodified tabs close immediately, while
    /// modified ones are queued and prompted one by one.
    fn request_close_tabs(&mut self, tab_ids: Vec<u64>, then_close_window: bool) {
        for id in tab_ids {
            let Some(idx) = self.tab_index(id) else { continue };
            if idx == self.active {
                if let Some(event) = self.tabs[idx].editor.commit() {
                    self.tabs[idx].handle_editor_event(event, &self.pool);
                }
                self.tabs[idx].close_comment(&self.pool);
            }
            if self.tabs[idx].is_modified() {
                if !self.close_queue.contains(&id) {
                    self.close_queue.push(id);
                }
            } else {
                self.force_close_tab(id);
            }
        }
        self.closing_window |= then_close_window;
        let ctx = self.ctx.clone();
        self.advance_close_queue(&ctx);
    }

    /// Immediately removes tab `id` (without prompting), adjusts `self.active`,
    /// and syncs the worker pool.
    fn force_close_tab(&mut self, id: u64) {
        let Some(idx) = self.tab_index(id) else { return };
        let was_active = idx == self.active;
        if was_active {
            self.signing.cancel();
        }
        self.tabs[idx].remember_position();
        if let Some(path) = self.tabs[idx].file_path().map(Path::to_path_buf)
            && self.closed_tabs.last() != Some(&path)
        {
            self.closed_tabs.push(path);
            if self.closed_tabs.len() > MAX_CLOSED_TABS {
                self.closed_tabs.remove(0);
            }
        }
        if self.password_prompt.as_ref().is_some_and(|(tid, _)| *tid == id) {
            self.password_prompt = None;
        }
        if self.confirm_overwrite.as_ref().is_some_and(|(tid, _)| *tid == id) {
            self.confirm_overwrite = None;
        }
        self.read_aloud.invalidate_tab(id);
        self.tabs.remove(idx);

        // Don't leave a lone empty "New tab" standing by itself: collapse to
        // the clean start screen.
        if self.tabs.len() == 1 && self.tabs[0].is_empty() && self.tabs[0].error.is_none() {
            self.tabs.clear();
        }

        if self.tabs.is_empty() {
            self.active = 0;
            self.pool.close();
            self.toolbar_widths = [None; 2];
        } else if was_active {
            self.active = idx.min(self.tabs.len() - 1);
            self.sync_active_tab();
        } else if idx < self.active {
            self.active -= 1;
        }
    }

    /// Prompts for the next modified tab in `close_queue`, or finishes closing
    /// the window once all queued tabs have been handled.
    fn advance_close_queue(&mut self, ctx: &egui::Context) {
        if self.prompt.is_some() {
            return;
        }
        while let Some(id) = self.close_queue.first().copied() {
            self.close_queue.remove(0);
            if let Some(idx) = self.tab_index(id)
                && self.tabs[idx].is_modified()
            {
                self.switch_to_tab(idx);
                self.prompt = Some((id, After::CloseTab(id)));
                return;
            }
        }
        if self.closing_window {
            self.closing_window = false;
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn cancel_close_queue(&mut self) {
        self.close_queue.clear();
        self.closing_window = false;
    }

    /// Evicts least-recently-used page textures across all tabs beyond the
    /// global memory budget, keeping the active tab's visible/prefetched pages.
    fn evict_textures(&mut self, keep_active_pages: &[usize]) {
        let mut total: usize = self.tabs.iter().flat_map(|t| t.textures.values()).map(|t| t.bytes).sum();
        if total <= TEXTURE_BUDGET {
            return;
        }
        let mut lru: Vec<(u64, usize, usize)> = Vec::new();
        for (ti, tab) in self.tabs.iter().enumerate() {
            for (&page, tex) in &tab.textures {
                if ti == self.active && keep_active_pages.contains(&page) {
                    continue;
                }
                lru.push((tex.last_used, ti, page));
            }
        }
        lru.sort_unstable();
        for (_, ti, page) in lru {
            if total <= TEXTURE_BUDGET {
                break;
            }
            if let Some(tex) = self.tabs[ti].textures.remove(&page) {
                total -= tex.bytes;
            }
        }
    }

    /// Caps total cached sidebar thumbnails across all tabs so background tabs
    /// never accumulate unbounded memory.
    fn evict_thumbs(&mut self) {
        let mut total: usize = self.tabs.iter().map(|t| t.sidebar.thumb_count()).sum();
        if total <= TOTAL_THUMB_BUDGET {
            return;
        }
        let mut inactive: Vec<(u64, usize)> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| *i != self.active && t.sidebar.thumb_count() > 0)
            .map(|(i, t)| (t.last_active_frame, i))
            .collect();
        inactive.sort_unstable();
        for (_, i) in inactive {
            if total <= TOTAL_THUMB_BUDGET {
                break;
            }
            total -= self.tabs[i].sidebar.thumb_count();
            self.tabs[i].sidebar.clear_thumbs();
        }
    }

    // ------------------------------------------------------------------
    // Window title, dark pages, dialogs, saving, background polling
    // ------------------------------------------------------------------

    fn update_title(&mut self, ctx: &egui::Context) {
        let title = match self.active_tab() {
            Some(tab) if !tab.is_empty() => {
                format!("{}{} — k-pdf", if tab.is_modified() { "• " } else { "" }, tab.tab_title())
            }
            _ => "k-pdf".to_string(),
        };
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    fn set_dark_pages(&mut self, dark: bool) {
        if dark == self.dark_pages {
            return;
        }
        self.dark_pages = dark;
        theme::set_dark_pages(dark);
        self.pool.set_dark_pages(dark);
        if let Some(tab) = self.active_tab_mut() {
            tab.invalidate_for_dark_pages(dark);
        }
    }

    fn open_dialog(&mut self) {
        let mut dialog = dialog::FileRequest::new()
            .set_title("Open files")
            .add_filter("PDF documents and images", &[&["pdf", "PDF"], images::IMAGE_EXTENSIONS].concat())
            .add_filter("PDF documents", &["pdf", "PDF"])
            .add_filter("Images", images::IMAGE_EXTENSIONS);
        let dir = self.active_tab().and_then(|t| {
            t.doc
                .as_ref()
                .and_then(|d| d.path.parent().map(Path::to_path_buf))
                .or_else(|| t.images.as_ref().and_then(|i| i.folder()))
        });
        if let Some(dir) = dir {
            dialog = dialog.set_directory(dir);
        }
        self.dialog.pick(&self.ctx, Asked::Open, dialog);
    }

    fn insert_file_dialog(&mut self, tab_id: u64, position: usize) {
        let mut dialog = dialog::FileRequest::new()
            .set_title("Insert pages or images")
            .add_filter("PDF documents and images", &[&["pdf", "PDF"], images::IMAGE_EXTENSIONS].concat())
            .add_filter("PDF documents", &["pdf", "PDF"])
            .add_filter("Images (one page each)", images::IMAGE_EXTENSIONS);
        if let Some(dir) = self.tab_index(tab_id).and_then(|i| self.tabs[i].doc.as_ref()).and_then(|d| d.path.parent()) {
            dialog = dialog.set_directory(dir);
        }
        self.dialog.pick(&self.ctx, Asked::Insert(tab_id, position), dialog);
    }

    fn add_images_dialog(&mut self, tab_id: u64, at: usize) {
        let mut dialog = dialog::FileRequest::new()
            .set_title("Add images or PDFs")
            .add_filter("Images and PDFs", &images::addable_extensions())
            .add_filter("Images", images::IMAGE_EXTENSIONS)
            .add_filter("PDF documents", &["pdf"]);
        if let Some(dir) = self
            .tab_index(tab_id)
            .and_then(|i| self.tabs[i].images.as_ref())
            .and_then(|i| i.folder())
        {
            dialog = dialog.set_directory(dir);
        }
        self.dialog.pick(&self.ctx, Asked::AddImages(tab_id, at), dialog);
    }

    fn signature_file_dialog(&mut self, tab_id: u64) {
        let mut dialog = dialog::FileRequest::new()
            .set_title("Choose a photo or scan of your signature")
            .add_filter("Images and PDF documents", &[images::IMAGE_EXTENSIONS, &["pdf", "PDF"]].concat())
            .add_filter("Images", images::IMAGE_EXTENSIONS)
            .add_filter("PDF documents", &["pdf", "PDF"]);
        if let Some(dir) = self.tab_index(tab_id).and_then(|i| self.tabs[i].doc.as_ref()).and_then(|d| d.path.parent()) {
            dialog = dialog.set_directory(dir);
        }
        self.dialog.pick(&self.ctx, Asked::Signature(tab_id), dialog);
    }

    fn save_images(&mut self, tab_id: u64, ask: bool, after: After) {
        let Some(idx) = self.tab_index(tab_id) else { return };
        let Some(imgs) = &mut self.tabs[idx].images else { return };
        if imgs.is_saving() || imgs.page_count() == 0 {
            return;
        }
        #[cfg(feature = "script")]
        let ask = ask && std::env::var_os("K_PDF_SCRIPT_SAVE").is_none();
        #[cfg(feature = "script")]
        let saved_to = imgs.saved_to.clone().or_else(|| std::env::var_os("K_PDF_SCRIPT_SAVE").map(PathBuf::from));
        #[cfg(not(feature = "script"))]
        let saved_to = imgs.saved_to.clone();
        match (saved_to, ask) {
            (Some(path), false) => {
                imgs.save(path);
                self.tabs[idx].images_after = Some(after);
            }
            _ => {
                let mut dialog = dialog::FileRequest::new()
                    .set_title("Save PDF as")
                    .add_filter("PDF documents", &["pdf"])
                    .set_file_name(imgs.suggested_name());
                if let Some(dir) = imgs.saved_to.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)).or_else(|| imgs.folder()) {
                    dialog = dialog.set_directory(dir);
                }
                self.dialog.save(&self.ctx, Asked::SaveImages(tab_id, after), dialog);
            }
        }
    }

    fn save_as_dialog(&mut self, tab_id: u64, after: After) {
        let Some(idx) = self.tab_index(tab_id) else { return };
        if self.tabs[idx].doc.is_none() && self.tabs[idx].images.is_some() {
            self.save_images(tab_id, true, after);
            return;
        }
        let Some(doc) = &self.tabs[idx].doc else { return };
        let mut dialog = dialog::FileRequest::new().set_title("Save as").add_filter("PDF documents", &["pdf"]);
        if self.tabs[idx].is_untitled() {
            dialog = dialog.set_file_name("Form.pdf");
        } else {
            let name = doc.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            dialog = dialog.set_file_name(name);
            if let Some(dir) = doc.path.parent() {
                dialog = dialog.set_directory(dir);
            }
        }
        self.dialog.save(&self.ctx, Asked::SaveAs(tab_id, after), dialog);
    }

    fn save_in_place(&mut self, tab_id: u64, after: After) {
        let Some(idx) = self.tab_index(tab_id) else { return };
        if self.tabs[idx].doc.is_none() && self.tabs[idx].images.is_some() {
            self.save_images(tab_id, false, after);
            return;
        }
        if self.tabs[idx].is_untitled() {
            self.save_as_dialog(tab_id, after);
        } else if self.tabs[idx].doc.is_some() && self.tabs[idx].saving.is_none() {
            self.confirm_overwrite = Some((tab_id, after));
        }
    }

    fn overwrite(&mut self, tab_id: u64, after: After) {
        let Some(idx) = self.tab_index(tab_id) else { return };
        if let Some(path) = self.tabs[idx].doc.as_ref().map(|d| d.path.clone()) {
            self.tabs[idx].save(&self.ctx, path, after, &self.pool);
        }
    }

    fn start_compress(&mut self, tab_id: u64, options: k_pdf::compress::CompressOptions) {
        let Some(idx) = self.tab_index(tab_id) else { return };
        self.tabs[idx].close_comment(&self.pool);
        let Some(doc) = &self.tabs[idx].doc else { return };
        let stem = doc.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut dialog = dialog::FileRequest::new()
            .set_title("Save compressed PDF as")
            .add_filter("PDF documents", &["pdf"])
            .set_file_name(format!("{stem}-compressed.pdf"));
        if let Some(dir) = doc.path.parent() {
            dialog = dialog.set_directory(dir);
        }
        self.dialog.save(&self.ctx, Asked::Compress(tab_id, options), dialog);
    }

    fn poll_dialog(&mut self) {
        let Some((asked, answer)) = self.dialog.poll() else { return };
        let Some(paths) = answer else {
            if let Asked::Compress(tab_id, _) = asked
                && let Some(idx) = self.tab_index(tab_id)
            {
                self.tabs[idx].compress.open();
            }
            if matches!(asked, Asked::SaveAs(_, After::CloseTab(_)) | Asked::SaveImages(_, After::CloseTab(_))) {
                self.cancel_close_queue();
            }
            return;
        };
        let first = paths[0].clone();
        match asked {
            Asked::Open => self.open_files(paths),
            Asked::OpenFor(startup) => self.open_files_with(paths, None, Some(startup)),
            Asked::Insert(tab_id, position) => {
                if let Some(idx) = self.tab_index(tab_id)
                    && self.tabs[idx].doc.is_some()
                {
                    let pos = position.min(self.tabs[idx].order.len());
                    if idx == self.active {
                        if self.tabs[idx].insert_files(paths, pos, &mut self.signing, &self.pool) {
                            self.toolbar_widths = [None; 2];
                        }
                    } else {
                        // Queue for when the tab becomes active again.
                        let (pictures, pdfs): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| images::is_image(p));
                        if !pictures.is_empty() {
                            self.tabs[idx].edit_images_to_insert(pictures, pos, &mut self.signing, &self.pool);
                        }
                        for path in pdfs {
                            self.tabs[idx].inserting.push((path, pos));
                        }
                    }
                }
            }
            Asked::AddImages(tab_id, at) => {
                if let Some(idx) = self.tab_index(tab_id)
                    && let Some(imgs) = &mut self.tabs[idx].images
                {
                    imgs.add(paths, Some(at));
                }
            }
            Asked::SaveAs(tab_id, after) => {
                if let Some(idx) = self.tab_index(tab_id)
                    && self.tabs[idx].doc.is_some()
                {
                    self.tabs[idx].save(&self.ctx, first, after, &self.pool);
                }
            }
            Asked::SaveImages(tab_id, after) => {
                if let Some(idx) = self.tab_index(tab_id)
                    && let Some(imgs) = &mut self.tabs[idx].images
                {
                    imgs.save(first);
                    self.tabs[idx].images_after = Some(after);
                }
            }
            Asked::Compress(tab_id, options) => {
                if let Some(idx) = self.tab_index(tab_id)
                    && self.tabs[idx].doc.is_some()
                {
                    self.tabs[idx].compress_to(&self.ctx, first, options);
                }
            }
            Asked::Signature(tab_id) => {
                if self.tab_index(tab_id) == Some(self.active) && self.tabs[self.active].doc.is_some() {
                    self.signing.open_file(&self.ctx, &first);
                }
            }
            Asked::OcrDir => {
                if let Some(action) = self.ocr_dialog.set_custom_dir(first) {
                    self.handle_ocr_dialog_action(action);
                }
            }
            Asked::VoicesDir => {
                self.read_aloud.set_custom_dir(first);
            }
            Asked::WatermarkImage => {
                self.stamp_dialog.set_watermark_image(first);
            }
        }
    }

    fn start_read_aloud(&mut self, target: read_aloud::StartTarget) {
        let Some(tab) = self.active_tab() else { return };
        let Some(source) = tab.read_aloud_source() else { return };
        self.read_aloud.start_with_source(&self.ctx, source, target);
    }

    fn handle_read_aloud_action(&mut self, action: read_aloud::Action) {
        match action {
            read_aloud::Action::Start(target) => self.start_read_aloud(target),
            read_aloud::Action::ScrollTo(pos, rect) => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.scroll_to_rect(pos, rect);
                }
            }
            read_aloud::Action::BrowseVoicesDir(dir) => {
                let mut dialog = dialog::FileRequest::new().set_title("Choose Read Aloud voices folder");
                if let Some(dir) = dir.filter(|d| d.is_dir()) {
                    dialog = dialog.set_directory(dir);
                }
                self.dialog.pick_folder(&self.ctx, Asked::VoicesDir, dialog);
            }
        }
    }

    fn handle_stamp_action(&mut self, action: stamp_ui::Action) {
        match action {
            stamp_ui::Action::BrowseWatermarkImage => {
                let req = dialog::FileRequest::new()
                    .set_title("Choose watermark image")
                    .add_filter("Images", &["png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp"]);
                self.dialog.pick(&self.ctx, Asked::WatermarkImage, req);
            }
            stamp_ui::Action::ApplyWatermark { positions, watermark } => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.apply_watermark(&positions, &watermark, &self.pool);
                }
            }
            stamp_ui::Action::ApplyHeaderFooter { positions, header_footer } => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.apply_header_footer(&positions, &header_footer, &self.pool);
                }
            }
            stamp_ui::Action::ApplyPageNumbers { positions, page_numbers } => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.apply_page_numbers(&positions, &page_numbers, &self.pool);
                }
            }
        }
    }

    fn handle_update_action(&mut self, ctx: &egui::Context, action: update_ui::Action) {
        match action {
            update_ui::Action::StartInstall(release) => {
                let reopen: Vec<PathBuf> = self.tabs.iter().filter_map(|t| t.file_path().map(Path::to_path_buf)).collect();
                self.update_dialog.start_install(ctx, *release, reopen);
            }
            update_ui::Action::Restart { exe, handoff_started } => {
                self.read_aloud.close();
                if !handoff_started {
                    let reopen: Vec<PathBuf> = self.tabs.iter().filter_map(|t| t.file_path().map(Path::to_path_buf)).collect();
                    let _ = k_pdf::update::relaunch(&exe, &reopen);
                }
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn handle_ocr_dialog_action(&mut self, action: ocr_ui::Action) {
        match action {
            ocr_ui::Action::BrowseDir(dir) => {
                let mut dialog = dialog::FileRequest::new().set_title("Choose OCR models folder");
                if let Some(dir) = dir.filter(|d| d.is_dir()) {
                    dialog = dialog.set_directory(dir);
                }
                self.dialog.pick_folder(&self.ctx, Asked::OcrDir, dialog);
            }
            ocr_ui::Action::Changed(settings) => {
                worker::reload_ocr(settings);
                for tab in &mut self.tabs {
                    tab.ocr_text.clear();
                    tab.ocr_requested.clear();
                    if tab.search.open && tab.search.query.is_some() {
                        tab.search.dirty = true;
                    }
                }
            }
        }
    }

    fn poll_all_tabs(&mut self, ctx: &egui::Context) {
        let mut to_close: Vec<u64> = Vec::new();
        let mut save_failed_close = false;
        let mut reset_toolbar = false;

        for idx in 0..self.tabs.len() {
            let is_active = idx == self.active;
            // Poll saving.
            if let Some(saving) = &self.tabs[idx].saving
                && let Ok(result) = saving.result.try_recv()
            {
                let tab::Saving { target, after, .. } = self.tabs[idx].saving.take().unwrap();
                match result {
                    Ok(()) => {
                        let tab = &mut self.tabs[idx];
                        tab.undo.clear();
                        tab.redo.clear();
                        tab.mark_unchanged();
                        match after {
                            After::Nothing => {
                                tab.start_page = Some(tab.current_page);
                                if is_active {
                                    tab.load(target, &self.pool, self.dark_pages);
                                } else {
                                    let page = tab.current_page;
                                    tab.close_document();
                                    tab.start_page = Some(page);
                                    tab.pending_path = Some(canonicalize_path(target));
                                }
                            }
                            After::CloseTab(id) => to_close.push(id),
                        }
                    }
                    Err(e) => {
                        self.tabs[idx].error = Some(format!("Could not save {}: {e}", target.display()));
                        if matches!(after, After::CloseTab(_)) {
                            save_failed_close = true;
                        }
                    }
                }
            }

            // Poll images background work.
            let event = self.tabs[idx].images.as_mut().and_then(|imgs| imgs.poll(ctx));
            if let Some(event) = event {
                let tab = &mut self.tabs[idx];
                let cleaning = tab.images.as_ref().is_some_and(|i| i.cleaning);
                let insert_at = tab.images.as_ref().and_then(|i| i.insert_at);
                match event {
                    images::Event::Saved if cleaning => {
                        let (old, path) = match &mut tab.images {
                            Some(imgs) => (std::mem::take(&mut imgs.replaced), imgs.saved_to.clone()),
                            None => (Vec::new(), None),
                        };
                        tab.cancel_inserting();
                        if is_active {
                            reset_toolbar = true;
                        }
                        if let Some(path) = path
                            && tab.doc.is_some()
                        {
                            tab.replacing.push((path.clone(), old));
                            if is_active {
                                self.pool.add_document(path);
                            }
                        }
                    }
                    images::Event::Saved if insert_at.is_some() => {
                        let (position, path) = (
                            insert_at.unwrap_or(0),
                            tab.images.as_ref().and_then(|i| i.saved_to.clone()),
                        );
                        tab.cancel_inserting();
                        if is_active {
                            reset_toolbar = true;
                        }
                        if let Some(path) = path
                            && tab.doc.is_some()
                        {
                            tab.inserting.push((path.clone(), position.min(tab.order.len())));
                            if is_active {
                                self.pool.add_document(path);
                            }
                        }
                    }
                    images::Event::Saved => {
                        if let Some(After::CloseTab(id)) = tab.images_after.take() {
                            to_close.push(id);
                        }
                    }
                    images::Event::SaveFailed => {
                        if matches!(tab.images_after.take(), Some(After::CloseTab(_))) {
                            save_failed_close = true;
                        }
                    }
                    images::Event::NothingRead(e) => {
                        tab.images = None;
                        tab.images_after = None;
                        tab.error = Some(e);
                        if is_active {
                            reset_toolbar = true;
                        }
                    }
                }
            }

            // Poll print & compress.
            self.tabs[idx].poll_print();
            self.tabs[idx].poll_compress(&self.pool, is_active, self.dark_pages);
        }

        if reset_toolbar {
            self.toolbar_widths = [None; 2];
        }
        if save_failed_close {
            self.cancel_close_queue();
        }
        for id in to_close {
            self.force_close_tab(id);
        }
        if !self.close_queue.is_empty() || self.closing_window {
            self.advance_close_queue(ctx);
        }
    }

    fn handle_password_events(&mut self, ctx: &egui::Context, tab_id: u64, events: Vec<PasswordEvent>) {
        for ev in events {
            match ev {
                PasswordEvent::Resolved(path) => {
                    if self.password_prompt.as_ref().is_some_and(|(id, p)| *id == tab_id && p.path() == path) {
                        self.password_prompt = None;
                    }
                }
                PasswordEvent::Needs { path, purpose } => match &mut self.password_prompt {
                    Some((id, prompt)) if *id == tab_id && prompt.path() == path => prompt.rejected(ctx),
                    _ => self.password_prompt = Some((tab_id, password::Prompt::new(path, purpose))),
                },
            }
        }
    }

    fn password_answered(&mut self, tab_id: u64, answer: password::Answer) {
        let Some(idx) = self.tab_index(tab_id) else {
            self.password_prompt = None;
            return;
        };
        match answer {
            password::Answer::Retry(path, password::Purpose::Open) => {
                if idx != self.active {
                    self.switch_to_tab(idx);
                }
                self.tabs[idx].load(path, &self.pool, self.dark_pages);
            }
            password::Answer::Retry(path, password::Purpose::Insert(at)) => {
                if idx != self.active {
                    self.switch_to_tab(idx);
                }
                self.tabs[idx].insert_files(vec![path], at, &mut self.signing, &self.pool);
            }
            password::Answer::Cancel(purpose) => {
                self.password_prompt = None;
                if purpose == password::Purpose::Open {
                    self.tabs[idx].startup = None;
                    if let Some(doc) = &self.tabs[idx].doc {
                        let path = doc.path.clone();
                        self.tabs[idx].load(path, &self.pool, self.dark_pages);
                    } else {
                        self.force_close_tab(tab_id);
                    }
                }
            }
        }
    }

    fn start_signing(&mut self) {
        if self.signing.is_active() {
            self.signing.cancel();
            return;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        tab.close_comment(&self.pool);
        tab.comments.placing = false;
        tab.set_edit_mode(false, &mut self.signing, &self.pool);
        tab.set_crop_mode(false, &mut self.signing, &self.pool);
        tab.rotate_mode = false;
        tab.redact_mode = false;
        tab.set_form_mode(false, &mut self.signing, &self.pool);
        tab.selection = None;
        self.signing.begin();
    }

    fn handle_signature_action(&mut self, action: signature::Action) {
        let Some(tab_id) = self.active_tab().map(|t| t.id) else { return };
        match action {
            signature::Action::PickFile => self.signature_file_dialog(tab_id),
            signature::Action::Place { page, rect, signature } => {
                let tab = &mut self.tabs[self.active];
                match tab.editor.place_picture(page, &signature, rect) {
                    Ok(before) => {
                        tab.record(tab::Undo::Text(before));
                        tab.content_changed(&self.pool);
                        self.signing.placed();
                    }
                    Err(e) => tab.error = Some(format!("Could not add the signature: {e}")),
                }
            }
        }
    }

    fn overwrite_prompt(&mut self, ctx: &egui::Context) {
        let Some((tab_id, _)) = self.confirm_overwrite else { return };
        let Some(idx) = self.tab_index(tab_id) else {
            self.confirm_overwrite = None;
            return;
        };
        #[derive(PartialEq)]
        enum Choice {
            Replace,
            Copy,
            Cancel,
        }
        let question = format!(
            "Saving replaces \"{}\" with the edited version. This can't be undone. Save a copy instead to keep the original as it is.",
            self.tabs[idx].doc_name()
        );
        let mut choice = None;
        let response = theme::modal("replace-original").show(ctx, |ui| {
            ui.set_max_width(400.0);
            ui.heading("Replace the original file?");
            ui.add_space(6.0);
            ui.label(question);
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if theme::primary_button(ui, "Replace").clicked() {
                    choice = Some(Choice::Replace);
                }
                if ui.button("Save a copy…").clicked() {
                    choice = Some(Choice::Copy);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(Choice::Cancel);
                }
            });
        });
        if response.should_close() && choice.is_none() {
            choice = Some(Choice::Cancel);
        }
        let Some(choice) = choice else { return };
        let (tab_id, after) = self.confirm_overwrite.take().unwrap();
        match choice {
            Choice::Replace => self.overwrite(tab_id, after),
            Choice::Copy => self.save_as_dialog(tab_id, after),
            Choice::Cancel => {
                if matches!(after, After::CloseTab(_)) {
                    self.cancel_close_queue();
                }
            }
        }
    }

    fn unsaved_prompt(&mut self, ctx: &egui::Context) {
        let Some((tab_id, _)) = self.prompt else { return };
        let Some(idx) = self.tab_index(tab_id) else {
            self.prompt = None;
            self.advance_close_queue(ctx);
            return;
        };
        let tab = &self.tabs[idx];
        let name = tab.doc_name();
        let when = if self.closing_window { "closing" } else { "closing this tab" };
        let question = match tab.images.as_ref().filter(|_| tab.doc.is_none()) {
            Some(imgs) if imgs.saved_to.is_some() => {
                format!("\"{}\" has unsaved changes. Save them before {when}?", imgs.title())
            }
            Some(_) => format!("These pages haven't been saved as a PDF. Save them before {when}?"),
            None if tab.is_untitled() => format!("\"{name}\" has unsaved changes. Save them before {when}?"),
            None => format!(
                "\"{name}\" has unsaved changes. Save them before {when}? Saving replaces the original file; Save a copy keeps it as it is."
            ),
        };
        let replaces = tab.doc.is_some() && !tab.is_untitled();
        #[derive(PartialEq)]
        enum Choice {
            Save,
            Copy,
            Discard,
            Cancel,
        }
        let mut choice = None;
        let response = theme::modal("unsaved-changes").show(ctx, |ui| {
            ui.set_max_width(400.0);
            ui.heading("Save changes?");
            ui.add_space(6.0);
            ui.label(question);
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if theme::primary_button(ui, if replaces { "Replace original" } else { "Save" }).clicked() {
                    choice = Some(Choice::Save);
                }
                if replaces && ui.button("Save a copy…").clicked() {
                    choice = Some(Choice::Copy);
                }
                if ui.button("Don't save").clicked() {
                    choice = Some(Choice::Discard);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(Choice::Cancel);
                }
            });
        });
        if response.should_close() && choice.is_none() {
            choice = Some(Choice::Cancel);
        }
        let Some(choice) = choice else { return };
        let (tab_id, after) = self.prompt.take().unwrap();
        match choice {
            Choice::Save if replaces => self.overwrite(tab_id, after),
            Choice::Save => self.save_in_place(tab_id, after),
            Choice::Copy => self.save_as_dialog(tab_id, after),
            Choice::Discard => {
                if let Some(i) = self.tab_index(tab_id) {
                    self.tabs[i].undo.clear();
                    self.tabs[i].redo.clear();
                    self.tabs[i].mark_unchanged();
                    self.tabs[i].images = None;
                }
                if let After::CloseTab(id) = after {
                    self.force_close_tab(id);
                }
                self.advance_close_queue(ctx);
            }
            Choice::Cancel => self.cancel_close_queue(),
        }
    }

    // ------------------------------------------------------------------
    // Presenting
    // ------------------------------------------------------------------

    fn start_presentation(&mut self, ctx: &egui::Context, from_current: bool) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        if tab.doc.is_none() || tab.page_count() == 0 {
            return;
        }
        tab.close_comment(&self.pool);
        tab.set_edit_mode(false, &mut self.signing, &self.pool);
        tab.set_crop_mode(false, &mut self.signing, &self.pool);
        tab.redact_mode = false;
        tab.form_mode = false;
        self.signing.cancel();
        tab.rotate_mode = false;
        tab.comments.placing = false;
        tab.selection = None;
        let position = if from_current { tab.current_page } else { 0 };
        self.present = Some(present::Show::new(position, self.presenter_view, tab.zoom));
        ctx.request_repaint();
    }

    fn end_presentation(&mut self, ctx: &egui::Context, show: present::Show) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.zoom = show.saved_zoom;
            tab.last_want = (Vec::new(), 0.0);
            tab.go_to_page(show.position);
        }
    }

    fn presentation(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(doc) = &tab.doc else { return };
        let Some(mut show) = self.present.take() else { return };
        if !show.screens_read && !show.set_screens(screens(frame)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        }
        if show.move_slides {
            show.move_slides = false;
            if let Some(screen) = show.slides_screen.and_then(|i| show.screens.get(i)) {
                ctx.send_viewport_cmd(egui::ViewportCommand::SetMonitor(screen.index));
            }
        }
        let sizes: Vec<Vec2> = tab.order.iter().map(|&k| doc.page_sizes[k]).collect();
        let count = sizes.len();
        show.position = show.position.min(count.saturating_sub(1));
        let title = tab.doc_name();
        let mut navs = ctx.input(|i| show.keys(i));

        let notes = match tab.sources.get(tab.order[show.position]) {
            Some(&(0, page)) if show.presenter => tab
                .comments
                .on_page(&tab.editor, page)
                .iter()
                .filter(|c| !c.text.trim().is_empty())
                .map(|c| c.text.trim().to_string())
                .collect(),
            _ => Vec::new(),
        };

        {
            let (textures, order) = (&tab.textures, &tab.order);
            let texture = |pos: usize| order.get(pos).and_then(|k| textures.get(k)).map(|t| t.texture.id());
            egui::CentralPanel::no_frame().show(ui, |ui| navs.extend(present::audience(ui, &mut show, &sizes, &texture)));
            if show.presenter {
                let notes = present::Notes { title, notes };
                navs.extend(present::presenter(&ctx, &mut show, &sizes, &texture, &notes));
            }
        }

        let screen = ctx.content_rect().size();
        let size = sizes[show.position];
        tab.zoom = (screen.x / size.x.max(1.0)).min(screen.y / size.y.max(1.0));
        for pos in [show.position, show.position + 1] {
            if let Some(t) = tab.order.get(pos).and_then(|k| tab.textures.get_mut(k)) {
                t.last_used = self.frame;
            }
        }
        tab.scrolling_down = true;
        let kept = tab.request_pages(&ctx, &[show.position], ctx.pixels_per_point(), &self.pool);
        self.evict_textures(&kept);

        let mut exit = false;
        for nav in navs {
            match nav {
                present::Nav::Next => show.go(show.position + 1, count),
                present::Nav::Prev => show.go(show.position.saturating_sub(1), count),
                present::Nav::First => show.go(0, count),
                present::Nav::Last => show.go(count - 1, count),
                present::Nav::GoTo(p) => show.go(p, count),
                present::Nav::Blank(color) => show.blank = if show.blank == Some(color) { None } else { Some(color) },
                present::Nav::TogglePresenter => {
                    show.presenter = !show.presenter;
                    self.presenter_view = show.presenter;
                    if show.presenter && show.slides_screen.is_none() && show.screens.len() >= 2 {
                        show.split();
                    }
                }
                present::Nav::SlidesOn(screen) => show.place(screen),
                present::Nav::SwapScreens => show.swap_screens(),
                present::Nav::Exit => exit = true,
            }
        }
        if exit {
            self.end_presentation(&ctx, show);
        } else {
            self.present = Some(show);
        }
    }

    // ------------------------------------------------------------------
    // Keyboard
    // ------------------------------------------------------------------

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if self.dialog.is_in_app_open()
            || self.read_aloud.is_voices_open()
            || self.update_dialog.is_open()
            || self.stamp_dialog.is_open()
        {
            return;
        }
        let pressed = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));

        // Browser-style tab shortcuts work even when a field has focus.
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::T) {
            self.reopen_closed_tab();
            return;
        }
        if pressed(Modifiers::COMMAND, Key::T) {
            self.new_tab();
            return;
        }
        if pressed(Modifiers::COMMAND, Key::W)
            && let Some(id) = self.active_tab().map(|t| t.id)
        {
            self.request_close_tabs(vec![id], false);
            return;
        }
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::Tab) || pressed(Modifiers::COMMAND, Key::PageUp) {
            self.step_tab(false);
            return;
        }
        if pressed(Modifiers::COMMAND, Key::Tab) || pressed(Modifiers::COMMAND, Key::PageDown) {
            self.step_tab(true);
            return;
        }

        // Saving and search work while typing in a form field too.
        if let Some(tab) = self.active_tab() {
            let tab_id = tab.id;
            let imgs_save = tab
                .images
                .as_ref()
                .filter(|i| i.insert_at.is_none())
                .map(|imgs| imgs.is_modified() || imgs.saved_to.is_none());
            let pdf_save = (tab.doc.is_some() && tab.images.is_none()).then(|| tab.is_modified());
            if let Some(save) = imgs_save {
                if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
                    self.save_images(tab_id, true, After::Nothing);
                }
                if pressed(Modifiers::COMMAND, Key::S) && save {
                    self.save_images(tab_id, false, After::Nothing);
                }
            }
            if let Some(modified) = pdf_save {
                if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
                    self.save_as_dialog(tab_id, After::Nothing);
                }
                if pressed(Modifiers::COMMAND, Key::S) && modified {
                    self.save_in_place(tab_id, After::Nothing);
                }
                if pressed(Modifiers::COMMAND, Key::F) {
                    self.tabs[self.active].search.show();
                }
                if pressed(Modifiers::SHIFT, Key::F3) || pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::G) {
                    self.tabs[self.active].step_match(false);
                }
                if pressed(Modifiers::NONE, Key::F3) || pressed(Modifiers::COMMAND, Key::G) {
                    self.tabs[self.active].step_match(true);
                }
                if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::L) {
                    let target = self.tabs[self.active]
                        .selection_start()
                        .map(|(p, c)| read_aloud::StartTarget::Char(p, c))
                        .unwrap_or(read_aloud::StartTarget::Page(self.tabs[self.active].current_page));
                    self.start_read_aloud(target);
                }
            }
        }

        if ctx.egui_wants_keyboard_input() {
            return;
        }
        if pressed(Modifiers::COMMAND, Key::O) {
            self.open_dialog();
        }

        // Alt+1..8 jumps to tabs 1..8; Alt+9 jumps to the last tab.
        if !self.tabs.is_empty() {
            let num_keys = [
                Key::Num1, Key::Num2, Key::Num3, Key::Num4,
                Key::Num5, Key::Num6, Key::Num7, Key::Num8,
            ];
            for (i, key) in num_keys.into_iter().enumerate() {
                if pressed(Modifiers::ALT, key) && i < self.tabs.len() {
                    self.switch_to_tab(i);
                    return;
                }
            }
            if pressed(Modifiers::ALT, Key::Num9) {
                self.switch_to_tab(self.tabs.len() - 1);
                return;
            }
        }

        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        if let Some(imgs) = &mut tab.images {
            imgs.keys(ctx);
            return;
        }
        if tab.doc.is_none() {
            return;
        }

        if self.signing.is_placing() {
            if pressed(Modifiers::NONE, Key::Escape) {
                self.signing.cancel();
            }
            if pressed(Modifiers::NONE, Key::Enter)
                && let Some(action) = self.signing.place()
            {
                self.handle_signature_action(action);
            }
        }
        if pressed(Modifiers::SHIFT, Key::F5) {
            self.start_presentation(ctx, true);
            return;
        }
        if pressed(Modifiers::NONE, Key::F5) {
            self.start_presentation(ctx, false);
            return;
        }
        if pressed(Modifiers::COMMAND, Key::P) && self.tabs[self.active].printing.is_none() {
            self.tabs[self.active].open_print_dialog(ctx, &self.pool);
        }
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::D) {
            self.set_dark_pages(!self.dark_pages);
        }

        let tab = &mut self.tabs[self.active];
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::R) {
            let cur = tab.current_page;
            tab.rotate_pages(&[cur], -90, &self.pool);
        }
        if pressed(Modifiers::COMMAND, Key::R) {
            let cur = tab.current_page;
            tab.rotate_pages(&[cur], 90, &self.pool);
        }
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::H) {
            let color = tab.comments.color;
            tab.highlight_selection(color, false, &self.pool);
        }
        if tab.comments.placing && pressed(Modifiers::NONE, Key::Escape) {
            tab.comments.placing = false;
        }
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::B) {
            self.show_sidebar = true;
            tab.sidebar.toggle_view(&self.pool);
        }
        if pressed(Modifiers::COMMAND, Key::E) {
            let on = !tab.edit_mode;
            tab.set_edit_mode(on, &mut self.signing, &self.pool);
        }

        // Undo / redo.
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || pressed(Modifiers::COMMAND, Key::Y) {
            tab.redo(&self.pool);
        }
        if pressed(Modifiers::COMMAND, Key::Z) {
            tab.undo(&self.pool);
        }

        // Links.
        let mouse_back = ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Extra1));
        if pressed(Modifiers::ALT, Key::ArrowLeft) || mouse_back {
            tab.go_back();
        }

        // Text selection.
        let copy = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
        if copy {
            tab.copy_selection(ctx, &self.pool);
        }
        if pressed(Modifiers::COMMAND, Key::A) && !tab.order.is_empty() {
            let page = tab.order[tab.current_page.min(tab.order.len() - 1)];
            tab.select_all(page, &self.pool);
        }
        if pressed(Modifiers::NONE, Key::Escape) {
            tab.selection = None;
            tab.copy_pending = false;
        }
        for (key, m) in [
            (Key::ArrowLeft, Move::Left),
            (Key::ArrowRight, Move::Right),
            (Key::ArrowUp, Move::Up),
            (Key::ArrowDown, Move::Down),
            (Key::Home, Move::LineStart),
            (Key::End, Move::LineEnd),
        ] {
            if pressed(Modifiers::SHIFT, key) {
                tab.extend_selection(m, &self.pool);
            }
        }

        // Zoom.
        if pressed(Modifiers::COMMAND, Key::Plus) || pressed(Modifiers::COMMAND, Key::Equals) {
            tab.fit = Fit::None;
            tab.set_zoom(tab.zoom * ZOOM_STEP);
        }
        if pressed(Modifiers::COMMAND, Key::Minus) {
            tab.fit = Fit::None;
            tab.set_zoom(tab.zoom / ZOOM_STEP);
        }
        if pressed(Modifiers::COMMAND, Key::Num0) {
            tab.fit = Fit::Width;
        }
        if pressed(Modifiers::COMMAND, Key::Num9) {
            tab.fit = Fit::Page;
        }

        // Navigation.
        let page = tab.current_page;
        if pressed(Modifiers::NONE, Key::PageDown) || pressed(Modifiers::NONE, Key::ArrowRight) {
            tab.go_to_page(page + 1);
        }
        if pressed(Modifiers::NONE, Key::PageUp) || pressed(Modifiers::NONE, Key::ArrowLeft) {
            tab.go_to_page(page.saturating_sub(1));
        }
        if pressed(Modifiers::NONE, Key::Home) {
            tab.go_to_page(0);
        }
        if pressed(Modifiers::NONE, Key::End) {
            tab.go_to_page(usize::MAX);
        }
        if pressed(Modifiers::NONE, Key::ArrowDown) {
            tab.pending_offset = Some(tab.last_offset + Vec2::new(0.0, WHEEL_SCROLL));
        }
        if pressed(Modifiers::NONE, Key::ArrowUp) {
            tab.pending_offset = Some((tab.last_offset - Vec2::new(0.0, WHEEL_SCROLL)).max(Vec2::ZERO));
        }
        if pressed(Modifiers::NONE, Key::Space) {
            tab.pending_offset = Some(tab.last_offset + Vec2::new(0.0, tab.viewport_size.y * 0.9));
        }
    }

    // ------------------------------------------------------------------
    // Top bars: tab strip and toolbar
    // ------------------------------------------------------------------

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let titles: Vec<String> = self.tabs.iter().map(Tab::tab_title).collect();
        let metas: Vec<tabs::TabMeta<'_>> = self
            .tabs
            .iter()
            .zip(&titles)
            .map(|(t, title)| tabs::TabMeta {
                id: t.id,
                title: title.as_str(),
                tooltip: t.tab_tooltip(),
                kind: t.tab_kind(),
                modified: t.is_modified(),
                busy: t.is_busy(),
            })
            .collect();
        let action = self.tabs_ui.show(ui, &metas, self.active);
        match action {
            Some(tabs::TabAction::Select(i)) => self.switch_to_tab(i),
            Some(tabs::TabAction::Close(i)) => {
                if let Some(id) = self.tabs.get(i).map(|t| t.id) {
                    self.request_close_tabs(vec![id], false);
                }
            }
            Some(tabs::TabAction::CloseOthers(keep)) => {
                let ids: Vec<u64> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != keep)
                    .map(|(_, t)| t.id)
                    .collect();
                self.request_close_tabs(ids, false);
            }
            Some(tabs::TabAction::CloseRight(from)) => {
                let ids: Vec<u64> = self.tabs.iter().skip(from + 1).map(|t| t.id).collect();
                self.request_close_tabs(ids, false);
            }
            Some(tabs::TabAction::NewTab) => self.new_tab(),
            Some(tabs::TabAction::Move { from, to }) => self.move_tab(from, to),
            None => {}
        }
    }

    /// The toolbar. When no tabs are open (initial start screen), it also
    /// holds the window buttons on the right; once tabs are open, the window
    /// buttons sit in the tab bar directly above it.
    fn toolbar(&mut self, ui: &mut egui::Ui, with_window_buttons: bool) {
        let bar = ui.max_rect();
        titlebar::drag_area(ui, bar);

        let has_content = self.active_tab().is_some_and(|t| t.doc.is_some() || t.images.is_some());
        let has_images = self.active_tab().is_some_and(|t| t.images.is_some());
        let has_doc = self.active_tab().is_some_and(|t| t.doc.is_some());

        let win_w = if with_window_buttons { titlebar::BUTTONS_WIDTH + titlebar::RIGHT_PAD } else { 0.0 };
        let badge_ver = self.update_dialog.available_badge().map(|r| r.version.to_string());
        let badge_w = if badge_ver.is_some() { 116.0 } else { 0.0 };
        let more = if has_content { 38.0 } else { 0.0 };
        let split = bar.right() - win_w - more - badge_w;
        let controls = Rect::from_min_max(bar.min, Pos2::new(split - 8.0, bar.bottom()));
        let available = controls.width();
        let level = (0..2).find(|&l| self.toolbar_widths[l].is_none_or(|w| w <= available)).unwrap_or(2);

        let buttons = Rect::from_min_max(Pos2::new(split, bar.top()), bar.max);
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(buttons).layout(egui::Layout::right_to_left(egui::Align::Center)),
            |ui| {
                if with_window_buttons {
                    if titlebar::RIGHT_PAD > 0.0 {
                        ui.add_space(titlebar::RIGHT_PAD);
                    }
                    titlebar::window_buttons(ui);
                } else {
                    ui.add_space(4.0);
                }
                if has_images {
                    ui.add_space(4.0);
                    self.images_menu(ui);
                } else if has_doc {
                    ui.add_space(4.0);
                    self.more_menu(ui, level);
                }
                if let Some(ver) = badge_ver {
                    ui.add_space(4.0);
                    let p = theme::palette(ui);
                    let btn = egui::Button::new(egui::RichText::new(format!("Update v{ver}")).size(12.0).color(p.on_accent))
                        .fill(p.accent)
                        .corner_radius(egui::CornerRadius::same(12));
                    if ui
                        .add(btn)
                        .on_hover_text("A newer version of k-pdf is available — click to update in place")
                        .clicked()
                    {
                        self.update_dialog.open(ui.ctx());
                    }
                }
            },
        );

        let mut used = 0.0;
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(controls).layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.set_clip_rect(controls.intersect(ui.clip_rect()));
                ui.add_space(8.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                self.toolbar_controls(ui, level);
                used = ui.cursor().min.x - controls.left();

                // When cleaning up or adding images to an open PDF, show a
                // short status title in whatever room is left (regular file
                // names are already shown in the tab bar above).
                let free = Rect::from_min_max(Pos2::new(ui.cursor().min.x + 12.0, bar.top()), controls.max);
                let subtitle = self.active_tab().and_then(|t| match (&t.doc, &t.images) {
                    (Some(_), Some(imgs)) => {
                        let name = t.doc_name();
                        Some(if imgs.cleaning { format!("Cleaning up {name}") } else { format!("Adding images to {name}") })
                    }
                    _ => None,
                });
                if let Some(name) = subtitle
                    && free.width() > 60.0
                {
                    let p = theme::palette(ui);
                    let mut job = egui::text::LayoutJob::default();
                    job.append(&name, 0.0, egui::TextFormat::simple(egui::FontId::proportional(13.5), p.weak));
                    job.wrap = egui::text::TextWrapping::truncate_at_width(free.width());
                    job.halign = egui::Align::Center;
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(free)
                            .layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight)),
                        |ui| ui.add(egui::Label::new(job).selectable(false)),
                    );
                }
            },
        );
        if level < 2 {
            self.toolbar_widths[level] = Some(used);
        }

        // Crisp hairline separating the toolbar from the sidebar and pages.
        let p = theme::palette(ui);
        ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, p.border));
    }

    fn toolbar_controls(&mut self, ui: &mut egui::Ui, level: usize) {
        let labels = level == 0;
        if icons::button(ui, Icon::Open, labels.then_some("Open"), false, true)
            .on_hover_text("Open PDFs or images (Ctrl+O)")
            .clicked()
        {
            self.open_dialog();
        }
        let Some(tab) = self.tabs.get(self.active) else { return };
        let tab_id = tab.id;

        if let Some(imgs) = tab.images.as_ref().filter(|i| i.cleaning) {
            let (busy, any) = (imgs.is_saving(), imgs.has_changes());
            if ui.add_enabled(!busy, egui::Button::new("Cancel")).on_hover_text("Back to the document, unchanged").clicked() {
                self.tabs[self.active].cancel_inserting();
                self.toolbar_widths = [None; 2];
                return;
            }
            if ui
                .add_enabled_ui(!busy && any, |ui| theme::primary_button(ui, "Apply"))
                .inner
                .on_hover_text("Put the cleaned-up pages in the document, in place of the old ones (Ctrl+Z undoes it); pages left As is stay as they were")
                .clicked()
            {
                if self.tabs[self.active].finish_cleaning(&mut self.image_files, &self.pool) {
                    self.toolbar_widths = [None; 2];
                }
                return;
            }
        }
        if let Some(imgs) = self.tabs[self.active].images.as_ref().filter(|i| i.insert_at.is_some()) {
            let (busy, n) = (imgs.is_saving(), imgs.page_count());
            if ui.add_enabled(!busy, egui::Button::new("Cancel")).on_hover_text("Back to the document without the images").clicked() {
                self.tabs[self.active].cancel_inserting();
                self.toolbar_widths = [None; 2];
                return;
            }
            let label = format!("Insert {n} page{}", if n == 1 { "" } else { "s" });
            if ui
                .add_enabled_ui(!busy && n > 0, |ui| theme::primary_button(ui, &label))
                .inner
                .on_hover_text("Make the pages as they look here and add them to the document")
                .clicked()
            {
                self.tabs[self.active].finish_inserting(&mut self.image_files);
            }
        }
        if let Some(imgs) = self.tabs[self.active].images.as_mut().filter(|i| i.insert_at.is_some() || i.cleaning) {
            if level < 2 {
                divider(ui);
            }
            imgs.toolbar(ui, labels, level < 2);
            divider(ui);
            if icons::button(ui, Icon::Sidebar, None, self.show_sidebar, true)
                .on_hover_text("Show or hide the page thumbnails")
                .clicked()
            {
                self.show_sidebar = !self.show_sidebar;
            }
            return;
        }
        if self.tabs[self.active].images.is_some() {
            let (can_save, open_saved) = {
                let imgs = self.tabs[self.active].images.as_ref().unwrap();
                let can_save = (imgs.is_modified() || imgs.saved_to.is_none()) && !imgs.is_saving() && imgs.page_count() > 0;
                let open_saved = imgs.saved_to.clone().filter(|_| !imgs.is_saving());
                (can_save, open_saved)
            };
            if icons::button(ui, Icon::Save, labels.then_some("Save PDF"), false, can_save)
                .on_hover_text("Save the pages as one PDF (Ctrl+S)")
                .clicked()
            {
                self.save_images(tab_id, false, After::Nothing);
            }
            if let Some(path) = open_saved {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if icons::button(ui, Icon::Document, labels.then_some("Open PDF"), false, true)
                    .on_hover_text(format!("Open {name} in a new tab to read it as a PDF (zoom, select text, search…)"))
                    .clicked()
                {
                    self.open_files(vec![path]);
                    return;
                }
            }
            if let Some(imgs) = &mut self.tabs[self.active].images {
                if level < 2 {
                    divider(ui);
                }
                imgs.toolbar(ui, labels, level < 2);
            }
            divider(ui);
            if icons::button(ui, Icon::Sidebar, None, self.show_sidebar, true)
                .on_hover_text("Show or hide the page thumbnails")
                .clicked()
            {
                self.show_sidebar = !self.show_sidebar;
            }
            return;
        }
        if self.tabs[self.active].doc.is_none() {
            return;
        }

        let can_save = self.tabs[self.active].is_modified() && self.tabs[self.active].saving.is_none();
        if icons::button(ui, Icon::Save, labels.then_some("Save"), false, can_save)
            .on_hover_text("Save the changes (Ctrl+S)")
            .clicked()
        {
            self.save_in_place(tab_id, After::Nothing);
        }
        if level < 2 {
            divider(ui);
            let can_undo = !self.tabs[self.active].undo.is_empty();
            let can_redo = !self.tabs[self.active].redo.is_empty();
            if icons::button(ui, Icon::Undo, None, false, can_undo).on_hover_text("Undo (Ctrl+Z)").clicked() {
                self.tabs[self.active].undo(&self.pool);
            }
            if icons::button(ui, Icon::Redo, None, false, can_redo)
                .on_hover_text("Redo (Ctrl+Shift+Z or Ctrl+Y)")
                .clicked()
            {
                self.tabs[self.active].redo(&self.pool);
            }
        }
        divider(ui);
        icons::group(ui, |ui| {
            let edit_on = self.tabs[self.active].edit_mode;
            if icons::button(ui, Icon::Edit, labels.then_some("Edit text"), edit_on, true)
                .on_hover_text("Click text to change it, or an empty spot to add text (Ctrl+E)")
                .clicked()
            {
                self.tabs[self.active].set_edit_mode(!edit_on, &mut self.signing, &self.pool);
            }
            let crop_on = self.tabs[self.active].crop_mode;
            if icons::button(ui, Icon::Crop, labels.then_some("Crop"), crop_on, true)
                .on_hover_text("Crop pages to an area you choose")
                .clicked()
            {
                self.tabs[self.active].set_crop_mode(!crop_on, &mut self.signing, &self.pool);
            }
            let rotate_on = self.tabs[self.active].rotate_mode;
            if icons::button(ui, Icon::RotateRight, labels.then_some("Rotate"), rotate_on, true)
                .on_hover_text("Rotate this page, some pages or all of them (Ctrl+R / Ctrl+Shift+R: this page)")
                .clicked()
            {
                self.tabs[self.active].set_rotate_mode(!rotate_on, &mut self.signing, &self.pool);
            }
            let redact_on = self.tabs[self.active].redact_mode;
            if icons::button(ui, Icon::Redact, labels.then_some("Redact"), redact_on, true)
                .on_hover_text("Black out text, images or areas, removing what was there for good")
                .clicked()
            {
                self.tabs[self.active].set_redact_mode(!redact_on, &mut self.signing, &self.pool);
            }
            let form_on = self.tabs[self.active].form_mode;
            if icons::button(ui, Icon::Form, labels.then_some("Form"), form_on, true)
                .on_hover_text("Make a form: add text boxes, check boxes and drop-down lists that people can fill in")
                .clicked()
            {
                self.tabs[self.active].set_form_mode(!form_on, &mut self.signing, &self.pool);
            }
            let placing = self.tabs[self.active].comments.placing;
            if icons::button(ui, Icon::Comment, labels.then_some("Comment"), placing, true)
                .on_hover_text("Add a comment anywhere: click here, then on the spot. To highlight or comment on text, select it.")
                .clicked()
            {
                self.tabs[self.active].set_placing_note(!placing, &mut self.signing, &self.pool);
            }
            if icons::button(ui, Icon::Sign, labels.then_some("Sign"), self.signing.is_active(), true)
                .on_hover_text("Add your signature: draw it, type it or take it from a photo, then drag it where it goes")
                .clicked()
            {
                self.start_signing();
            }
        });
        divider(ui);
        let search_open = self.tabs[self.active].search.open;
        if icons::button(ui, Icon::Search, None, search_open, true)
            .on_hover_text("Find words in the document, also in scanned pages and pictures (Ctrl+F)")
            .clicked()
        {
            if search_open {
                self.tabs[self.active].close_search(&self.pool);
            } else {
                self.tabs[self.active].search.show();
            }
        }
        if icons::button(ui, Icon::Sidebar, None, self.show_sidebar, true)
            .on_hover_text("Show or hide the page thumbnails")
            .clicked()
        {
            self.show_sidebar = !self.show_sidebar;
        }
        if icons::button(ui, Icon::Moon, None, self.dark_pages, true)
            .on_hover_text("Dark pages for reading: light text on a dark page, colors kept (Ctrl+Shift+D)")
            .clicked()
        {
            self.set_dark_pages(!self.dark_pages);
        }
        let read_on = self.read_aloud.is_open();
        if icons::button(ui, Icon::ReadAloud, None, read_on, true)
            .on_hover_text("Read aloud (Ctrl+Shift+L): read only document content or everything with natural neural voices")
            .clicked()
        {
            if read_on {
                self.read_aloud.close();
            } else {
                let target = self.tabs[self.active]
                    .selection_start()
                    .map(|(p, c)| read_aloud::StartTarget::Char(p, c))
                    .unwrap_or(read_aloud::StartTarget::Page(self.tabs[self.active].current_page));
                self.start_read_aloud(target);
            }
        }
        divider(ui);
        if icons::button(ui, Icon::Sparkle, None, false, true)
            .on_hover_text("Clean up scanned pages: make scans and photographed or handwritten pages clear and crisp. Pick the pages; the others stay as they are.")
            .clicked()
        {
            self.tabs[self.active].clean_up_pages(&mut self.signing, &self.pool);
            self.toolbar_widths = [None; 2];
        }
        if icons::button(ui, Icon::Present, None, false, true)
            .on_hover_text("Present: pages as full-screen slides (F5 from the start, Shift+F5 from this page)")
            .clicked()
        {
            self.start_presentation(ui.ctx(), false);
        }
    }

    fn more_menu(&mut self, ui: &mut egui::Ui, level: usize) {
        let Some(tab_id) = self.active_tab().map(|t| t.id) else { return };
        let response = icons::button(ui, Icon::More, None, false, true).on_hover_text("More");
        egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_min_width(200.0);
            if level >= 2 {
                let can_undo = !self.tabs[self.active].undo.is_empty();
                let can_redo = !self.tabs[self.active].redo.is_empty();
                if ui.add_enabled(can_undo, egui::Button::new("Undo").shortcut_text("Ctrl+Z")).clicked() {
                    self.tabs[self.active].undo(&self.pool);
                    ui.close();
                }
                if ui.add_enabled(can_redo, egui::Button::new("Redo").shortcut_text("Ctrl+Y")).clicked() {
                    self.tabs[self.active].redo(&self.pool);
                    ui.close();
                }
                ui.separator();
            }
            let saving = self.tabs[self.active].saving.is_some();
            if ui.add_enabled(!saving, egui::Button::new("Save as…").shortcut_text("Ctrl+Shift+S")).clicked() {
                ui.close();
                self.save_as_dialog(tab_id, After::Nothing);
            }
            if ui.button("Delete pages…").on_hover_text("Delete a page, or a list or range of pages").clicked() {
                ui.close();
                let cur = self.tabs[self.active].current_page;
                self.tabs[self.active].delete_dialog = Some(((cur + 1).to_string(), None));
            }
            if ui
                .button("Insert pages or images…")
                .on_hover_text("Insert a PDF's pages, or images as pages, after this page")
                .clicked()
            {
                ui.close();
                let pos = self.tabs[self.active].current_page + 1;
                self.insert_file_dialog(tab_id, pos);
            }
            if ui
                .button("Add a signature…")
                .on_hover_text("Draw, type or take your signature from a photo, and put it on a page")
                .clicked()
            {
                ui.close();
                self.start_signing();
            }
            if ui
                .button("Clean up scanned pages…")
                .on_hover_text("Make scanned or photographed pages (handwriting too) clear and crisp: white paper, sharp ink, straightened, in color, gray or black and white. Pick the pages to clean up; the others stay as they are.")
                .clicked()
            {
                ui.close();
                self.tabs[self.active].clean_up_pages(&mut self.signing, &self.pool);
                self.toolbar_widths = [None; 2];
            }
            ui.separator();
            if ui.add(egui::Button::new("Present").shortcut_text("F5")).clicked() {
                ui.close();
                self.start_presentation(ui.ctx(), false);
            }
            if ui.add(egui::Button::new("Present from this page").shortcut_text("Shift+F5")).clicked() {
                ui.close();
                self.start_presentation(ui.ctx(), true);
            }
            if self.tabs[self.active].form.fillable_count() > 0 {
                ui.checkbox(&mut self.highlight_fields, "Highlight fillable fields")
                    .on_hover_text("Show the fields you can fill in, in blue (a red border: must be filled in)");
            }
            ui.checkbox(&mut self.presenter_view, "Presenter view when presenting")
                .on_hover_text("A second window with the next slide, notes and a timer (P switches it while presenting)");
            ui.separator();
            let printing = self.tabs[self.active].printing.is_some();
            if ui.add_enabled(!printing, egui::Button::new("Print…").shortcut_text("Ctrl+P")).clicked() {
                ui.close();
                self.tabs[self.active].open_print_dialog(ui.ctx(), &self.pool);
            }
            let compressing = self.tabs[self.active].compressing.is_some();
            if ui
                .add_enabled(!saving && !compressing, egui::Button::new("Compress…"))
                .on_hover_text("Save a smaller copy, losslessly or by shrinking images")
                .clicked()
            {
                ui.close();
                self.tabs[self.active].compress.open();
            }
            if ui
                .add_enabled(!saving, egui::Button::new("Watermark…"))
                .on_hover_text("Add a text or image watermark to pages")
                .clicked()
            {
                let title = self.tabs[self.active].doc_name();
                self.stamp_dialog.open(stamp_ui::StampTab::Watermark, &title);
                ui.close();
            }
            if ui
                .add_enabled(!saving, egui::Button::new("Headers & footers…"))
                .on_hover_text("Add headers, footers, date, or document title to pages")
                .clicked()
            {
                let title = self.tabs[self.active].doc_name();
                self.stamp_dialog.open(stamp_ui::StampTab::HeaderFooter, &title);
                ui.close();
            }
            if ui
                .add_enabled(!saving, egui::Button::new("Page numbers…"))
                .on_hover_text("Add page numbers to pages (Arabic, Roman, or book outside margins)")
                .clicked()
            {
                let title = self.tabs[self.active].doc_name();
                self.stamp_dialog.open(stamp_ui::StampTab::PageNumbers, &title);
                ui.close();
            }
            ui.separator();
            let show_info = self.tabs[self.active].show_info;
            if ui.selectable_label(show_info, "Document info").clicked() {
                self.tabs[self.active].show_info = !show_info;
                ui.close();
            }
            if ui
                .button("OCR models…")
                .on_hover_text("Download text-recognition models (including PP-OCRv6 Mobile) or choose a custom model folder")
                .clicked()
            {
                self.ocr_dialog.open();
                ui.close();
            }
            if ui
                .add(egui::Button::new("Read aloud").shortcut_text("Ctrl+Shift+L"))
                .on_hover_text("Read document content or everything aloud from the current page or selected text")
                .clicked()
            {
                let target = self.tabs[self.active]
                    .selection_start()
                    .map(|(p, c)| read_aloud::StartTarget::Char(p, c))
                    .unwrap_or(read_aloud::StartTarget::Page(self.tabs[self.active].current_page));
                self.start_read_aloud(target);
                ui.close();
            }
            if ui
                .button("Read aloud voices…")
                .on_hover_text("Download expressive neural voices (Supertonic 2, Kokoro-82M, Piper VITS) or manage studio voices")
                .clicked()
            {
                self.read_aloud.open_voices_dialog();
                ui.close();
            }
            let update_label = match self.update_dialog.available_badge() {
                Some(rel) => format!("Update to v{}…", rel.version),
                None => "Check for updates…".into(),
            };
            if ui
                .button(update_label)
                .on_hover_text("Check GitHub Releases and update k-pdf in place without uninstalling")
                .clicked()
            {
                self.update_dialog.open(ui.ctx());
                ui.close();
            }
            ui.separator();
            ui.weak("Appearance");
            let mut dark = self.dark_pages;
            if ui.checkbox(&mut dark, "Dark pages for reading").on_hover_text("Ctrl+Shift+D").changed() {
                self.set_dark_pages(dark);
            }
            let before = self.theme;
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.theme, egui::ThemePreference::System, "System");
                ui.selectable_value(&mut self.theme, egui::ThemePreference::Light, "Light");
                ui.selectable_value(&mut self.theme, egui::ThemePreference::Dark, "Dark");
            });
            if self.theme != before {
                ui.ctx().set_theme(self.theme);
            }
        });
    }

    fn images_menu(&mut self, ui: &mut egui::Ui) {
        let Some(tab_id) = self.active_tab().map(|t| t.id) else { return };
        let response = icons::button(ui, Icon::More, None, false, true).on_hover_text("More");
        egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_min_width(200.0);
            let Some(imgs) = &mut self.tabs[self.active].images else { return };
            let busy = imgs.is_saving() || imgs.page_count() == 0;
            if imgs.insert_at.is_none()
                && ui.add_enabled(!busy, egui::Button::new("Save PDF as…").shortcut_text("Ctrl+Shift+S")).clicked()
            {
                ui.close();
                self.save_images(tab_id, true, After::Nothing);
                return;
            }
            if ui.add_enabled(imgs.can_undo(), egui::Button::new("Undo").shortcut_text("Ctrl+Z")).clicked() {
                imgs.undo();
                ui.close();
            }
            if ui.add_enabled(imgs.can_redo(), egui::Button::new("Redo").shortcut_text("Ctrl+Y")).clicked() {
                imgs.redo();
                ui.close();
            }
            ui.separator();
            ui.weak("Appearance");
            let before = self.theme;
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.theme, egui::ThemePreference::System, "System");
                ui.selectable_value(&mut self.theme, egui::ThemePreference::Light, "Light");
                ui.selectable_value(&mut self.theme, egui::ThemePreference::Dark, "Dark");
            });
            if self.theme != before {
                ui.ctx().set_theme(self.theme);
            }
        });
    }

    /// The start screen, shown when no files are open or in a new empty tab.
    fn welcome(&mut self, ui: &mut egui::Ui) {
        #[derive(Clone, Copy)]
        enum Start {
            Open,
            BlankForm,
            FormFromPdf,
        }
        const TILE: Vec2 = Vec2::new(300.0, 192.0);
        const GAP: f32 = 16.0;
        let p = theme::palette(ui);
        let mut chosen = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let width = ui.available_width();
            let cols = if width >= 2.0 * TILE.x + GAP + 32.0 { 2 } else { 1 };
            let grid = if cols == 2 { Vec2::new(2.0 * TILE.x + GAP, TILE.y) } else { Vec2::new(TILE.x, 2.0 * TILE.y + GAP) };
            ui.add_space(((ui.available_height() - (64.0 + grid.y)) / 2.0).max(24.0));
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("What would you like to do?").size(24.0).color(p.text));
                ui.add_space(4.0);
                ui.label(egui::RichText::new("Or drop files anywhere in this window to open them in tabs").color(p.weak));
            });
            ui.add_space(22.0);
            let (area, _) = ui.allocate_exact_size(Vec2::new(width, grid.y), Sense::hover());
            let origin = Pos2::new(area.center().x - grid.x / 2.0, area.top());
            let tiles = [
                (
                    Icon::Open,
                    "Open a PDF or images",
                    "Read, edit, comment on and fill in PDFs. Pick several PDFs to open them in tabs, or open images as pages to scan, combine and save as one PDF.",
                ),
                (
                    Icon::Form,
                    "Create a form",
                    "Add text boxes, check boxes and drop-down lists that people can fill in, on a blank page or on a PDF you have \
                     (such as a paper form).",
                ),
            ];
            for (i, (icon, title, text)) in tiles.into_iter().enumerate() {
                let offset = if cols == 2 { Vec2::new(i as f32 * (TILE.x + GAP), 0.0) } else { Vec2::new(0.0, i as f32 * (TILE.y + GAP)) };
                let rect = Rect::from_min_size(origin + offset, TILE);
                ui.painter().rect(rect, 12.0, p.raised, egui::Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
                let badge = Pos2::new(rect.left() + 36.0, rect.top() + 36.0);
                ui.painter().circle_filled(badge, 20.0, p.accent_soft);
                icons::paint(ui.painter(), Rect::from_center_size(badge, Vec2::splat(20.0)), icon, p.accent);
                let heading = ui.painter().layout_no_wrap(title.to_string(), egui::FontId::proportional(16.0), p.text);
                ui.painter().galley(Pos2::new(rect.left() + 66.0, badge.y - heading.size().y / 2.0), heading, p.text);
                let body = ui.painter().layout(text.to_string(), egui::FontId::proportional(12.5), p.weak, TILE.x - 32.0);
                ui.painter().galley(Pos2::new(rect.left() + 16.0, rect.top() + 68.0), body, p.weak);
                let bar = Rect::from_min_max(
                    Pos2::new(rect.left() + 16.0, rect.bottom() - 48.0),
                    Pos2::new(rect.right() - 16.0, rect.bottom() - 14.0),
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                    let primary = |text: &str| {
                        egui::Button::new(egui::RichText::new(text).color(p.on_accent))
                            .fill(p.accent)
                            .corner_radius(8)
                            .min_size(Vec2::new(0.0, 32.0))
                    };
                    let plain = |text: &str| egui::Button::new(text).corner_radius(8).min_size(Vec2::new(0.0, 32.0));
                    if i == 0 {
                        if ui.add(primary("Choose files…")).on_hover_text("Open one or more PDFs, or images (Ctrl+O)").clicked() {
                            chosen = Some(Start::Open);
                        }
                    } else {
                        if ui.add(primary("Blank page")).on_hover_text("Start a new form on a blank page").clicked() {
                            chosen = Some(Start::BlankForm);
                        }
                        if ui.add(plain("From a PDF…")).on_hover_text("Add fields to a PDF you have").clicked() {
                            chosen = Some(Start::FormFromPdf);
                        }
                    }
                });
            }
        });
        match chosen {
            Some(Start::Open) => self.open_dialog(),
            Some(Start::BlankForm) => self.new_blank_form(),
            Some(Start::FormFromPdf) => {
                let dialog = dialog::FileRequest::new()
                    .set_title("Choose a PDF to add form fields to")
                    .add_filter("PDF documents", &["pdf", "PDF"]);
                self.dialog.pick(&self.ctx, Asked::OpenFor(Startup::Form), dialog);
            }
            None => {}
        }
    }

    fn new_blank_form(&mut self) {
        let (w, h) = print::default_paper_mm();
        let pt = |mm: f32| mm * 72.0 / 25.4;
        let path = canonicalize_path(self.image_files.next_named("form"));
        if let Err(e) = std::fs::write(&path, k_pdf::edit::fields::blank_document(pt(w), pt(h))) {
            if let Some(tab) = self.active_tab_mut() {
                tab.error = Some(format!("Could not make a blank form: {e}"));
            }
            return;
        }
        let target = if self.active_tab().is_some_and(Tab::is_empty) {
            self.active
        } else {
            if self.active < self.tabs.len() {
                self.deactivate_tab(self.active);
            }
            let id = self.alloc_tab_id();
            self.tabs.push(Tab::new(id, self.dark_pages));
            self.tabs.len() - 1
        };
        let tab = &mut self.tabs[target];
        tab.untitled = Some(path.clone());
        tab.startup = Some(Startup::Form);
        tab.pending_path = Some(path);
        self.active = target;
        self.sync_active_tab();
    }
}

impl eframe::App for Viewer {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Save background tabs first so the active tab stays most recent.
        for (i, tab) in self.tabs.iter().enumerate() {
            if i != self.active {
                tab.remember_position();
            }
        }
        if let Some(tab) = self.active_tab() {
            tab.remember_position();
        }
    }

    /// `--script`: the next scripted input.
    #[cfg(feature = "script")]
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let (loading, images_busy) = match self.active_tab() {
            Some(tab) => (tab.loading.is_some(), tab.images.as_ref().is_some_and(|i| i.busy())),
            None => (false, false),
        };
        if self.screenshot.is_some() || loading || images_busy {
            ctx.request_repaint();
            return;
        }
        let Some(script) = &mut self.script else { return };
        match script.feed(raw) {
            script::Next::Continue => {}
            script::Next::Shot(path) => {
                self.screenshot = Some(Screenshot { path, requested: false, settle: 3, exit: false });
            }
            script::Next::Done => {
                self.script = None;
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        ctx.request_repaint();
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frame += 1;

        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.last_active_frame = self.frame;
            let tab_id = tab.id;
            let pw_events = tab.handle_replies(&ctx, &self.pool, self.dark_pages, self.frame, &mut self.signing);
            self.handle_password_events(&ctx, tab_id, pw_events);
        }
        self.poll_all_tabs(&ctx);
        self.poll_dialog();
        self.update_title(&ctx);

        // Closing the window with unsaved changes asks for each modified tab.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            let modified: Vec<u64> = self.tabs.iter().filter(|t| t.is_modified()).map(|t| t.id).collect();
            if !modified.is_empty() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if self.prompt.is_none() && !self.closing_window {
                    self.confirm_overwrite = None;
                    self.request_close_tabs(modified, true);
                }
            }
        }

        if self.present.is_some() && self.active_tab().is_some_and(|t| t.doc.is_some()) {
            self.presentation(ui, frame);
            self.take_screenshot(&ctx);
            return;
        }
        titlebar::resize_edges(&ctx);

        // Files dropped onto the window: images/PDFs dropped on an Images tab
        // add pages to it; otherwise each file opens in a tab.
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() {
            let add_to_images = self.active_tab().is_some_and(|t| t.images.is_some())
                && dropped.iter().all(|p| images::is_image(p) || images::is_pdf(p));
            if add_to_images {
                if let Some(imgs) = self.active_tab_mut().and_then(|t| t.images.as_mut()) {
                    imgs.add(dropped, None);
                }
            } else {
                self.open_files(dropped);
            }
        }

        // Delete and Esc act on the selected form field before other shortcuts.
        if let Some(tab) = self.tabs.get_mut(self.active)
            && tab.form_mode
            && tab.doc.is_some()
            && let Some(action) = tab.designer.keys(&ctx, tab.form.fields())
        {
            tab.handle_form_action(action, &mut self.signing, &self.pool);
        }
        self.handle_keys(&ctx);

        let palette = theme::of(&ctx.global_style().visuals);
        let has_tabs = !self.tabs.is_empty();
        if has_tabs {
            egui::Panel::top("tabbar")
                .exact_size(tabs::HEIGHT)
                .frame(egui::Frame::new().fill(palette.canvas))
                .show(ui, |ui| self.tab_bar(ui));
        }
        egui::Panel::top("toolbar")
            .exact_size(if has_tabs { 42.0 } else { 46.0 })
            .frame(egui::Frame::new().fill(palette.panel))
            .show(ui, |ui| self.toolbar(ui, !has_tabs));

        egui::Panel::bottom("status")
            .exact_size(26.0)
            .frame(egui::Frame::new().fill(palette.panel).inner_margin(egui::Margin::symmetric(12, 0)))
            .show(ui, |ui| {
                if let Some(tab) = self.active_tab() {
                    tab.status_bar(ui, &self.image_files, self.highlight_fields);
                } else {
                    let p = theme::palette(ui);
                    ui.style_mut().override_text_style = Some(egui::TextStyle::Small);
                    ui.visuals_mut().override_text_color = Some(p.weak);
                    ui.horizontal_centered(|ui| {
                        ui.label("No document open");
                    });
                }
            });

        // Sidebar for the active tab (images or PDF).
        if self.show_sidebar
            && let Some(tab) = self.tabs.get_mut(self.active)
        {
            let tab_id = tab.id;
            if let Some(imgs) = &mut tab.images {
                egui::Panel::left("image-sidebar")
                    .resizable(true)
                    .default_size(sidebar::DEFAULT_WIDTH)
                    .size_range(100.0..=400.0)
                    .show(ui, |ui| {
                        ui.push_id(tab_id, |ui| imgs.sidebar(ui));
                    });
            } else if let Some(doc) = &tab.doc {
                let sizes = doc.page_sizes.clone();
                let reading = tab.reading_spot();
                let rows = if tab.sidebar.view() == sidebar::View::Comments {
                    tab.comment_rows(&self.pool)
                } else {
                    Vec::new()
                };
                let open_comment = tab.comments.open.as_ref().map(|o| o.id);
                let mut action = None;
                let (id, width) = match tab.sidebar.view() {
                    sidebar::View::Pages => ("sidebar", sidebar::DEFAULT_WIDTH),
                    sidebar::View::Sections => ("sidebar-sections", sidebar::SECTIONS_WIDTH),
                    sidebar::View::Comments => ("sidebar-comments", sidebar::SECTIONS_WIDTH),
                };
                egui::Panel::left(id)
                    .resizable(true)
                    .default_size(width)
                    .size_range(100.0..=400.0)
                    .show(ui, |ui| {
                        ui.push_id(tab_id, |ui| {
                            action = tab.sidebar.show(
                                ui,
                                &sizes,
                                &tab.order,
                                reading,
                                sidebar::CommentList { rows: &rows, open: open_comment },
                                &self.pool,
                            );
                        });
                    });
                match action {
                    Some(sidebar::Action::GoTo(pos)) => tab.go_to_page(pos),
                    Some(sidebar::Action::Section(LinkTarget::Page { page, top })) => {
                        if tab.order.contains(&page) {
                            tab.go_to(tab.position_of(page), top);
                        }
                    }
                    Some(sidebar::Action::Section(target)) => tab.follow_link(ui.ctx(), &target),
                    Some(sidebar::Action::Comment { id, page }) => {
                        if let Some(c) = tab.comments.find(&tab.editor, page, id) {
                            tab.go_to(tab.position_of(page), Some(c.rect[1]));
                            tab.open_comment(&c, false, &self.pool);
                        }
                    }
                    Some(sidebar::Action::Move { from, to }) => tab.move_page(from, to),
                    Some(sidebar::Action::Insert(pos)) => self.insert_file_dialog(tab_id, pos),
                    Some(sidebar::Action::Delete(positions)) => tab.delete_pages(&positions, &self.pool),
                    Some(sidebar::Action::DeleteDialog(pos)) => tab.delete_dialog = Some(((pos + 1).to_string(), None)),
                    None => {}
                }
            }
        }

        // Main view (active tab's pages, images, or start screen).
        let mut anchors = CommentAnchors::default();
        let mut kept_pages = Vec::new();
        let mut read_start_req: Option<read_aloud::StartTarget> = None;
        let active_tab_id = self.active_tab().map(|t| t.id);
        let active_read_hl = active_tab_id.and_then(|id| self.read_aloud.active_highlights(id));
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(palette.canvas))
            .show(ui, |ui| {
                let show_welcome = match self.tabs.get_mut(self.active) {
                    Some(tab) => {
                        let tab_id = tab.id;
                        if let Some(imgs) = &mut tab.images {
                            ui.push_id(tab_id, |ui| imgs.view(ui));
                            false
                        } else if tab.doc.is_some() {
                            let (a, k, r) = ui.push_id(tab_id, |ui| {
                                tab.pages(
                                    ui,
                                    &self.pool,
                                    &mut self.signing,
                                    &mut self.editor_fonts,
                                    self.dark_pages,
                                    self.highlight_fields,
                                    self.frame,
                                    active_read_hl.as_deref(),
                                )
                            }).inner;
                            anchors = a;
                            kept_pages = k;
                            read_start_req = r;
                            false
                        } else {
                            true
                        }
                    }
                    None => true,
                };
                if show_welcome {
                    self.welcome(ui);
                }
            });

        self.evict_textures(&kept_pages);
        self.evict_thumbs();

        // Password modal.
        if let Some((tab_id, mut prompt)) = self.password_prompt.take() {
            if let Some(answer) = prompt.show(&ctx) {
                self.password_prompt = Some((tab_id, prompt));
                self.password_answered(tab_id, answer);
            } else {
                self.password_prompt = Some((tab_id, prompt));
            }
        }

        // Active tab's floating panels, search, dialogs, and info window.
        let mut compress_start = None;
        let mut compress_open = None;
        let mut add_images_req = None;

        let file_dialog_open = self.dialog.is_in_app_open();
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let tab_id = tab.id;
            let pdf = tab.doc.is_some() && tab.images.is_none();
            if pdf && !tab.crop_mode && !tab.redact_mode && !tab.edit_mode && !self.signing.is_placing()
                && let Some(target) = tab.comment_overlays(&ctx, &anchors, &self.pool)
            {
                read_start_req = Some(target);
            }
            if pdf {
                let sig_action = self
                    .signing
                    .dialog(&ctx, tab.view_rect, file_dialog_open)
                    .or_else(|| self.signing.panel(&ctx, tab.view_rect));
                if let Some(action) = sig_action {
                    self.handle_signature_action(action);
                }
            }
            let tab = &mut self.tabs[self.active];
            if tab.crop_mode
                && pdf
                && let Some(action) = tab.crop.panel(&ctx, tab.view_rect, tab.order.len())
            {
                tab.handle_crop_action(action, &self.pool);
            }
            if tab.rotate_mode
                && pdf
                && let Some(action) = tab.rotate.panel(&ctx, tab.view_rect, tab.current_page, tab.order.len())
            {
                match action {
                    rotate::Action::Rotate { positions, degrees } => tab.rotate_pages(&positions, degrees, &self.pool),
                    rotate::Action::Done => tab.rotate_mode = false,
                }
            }
            if tab.redact_mode
                && pdf
                && let Some(action) = tab.redact.panel(&ctx, tab.view_rect)
            {
                tab.handle_redact_action(action, &self.pool);
            }
            if tab.form_mode
                && pdf
                && let Some(action) = tab.designer.panel(&ctx, tab.view_rect, tab.form.fields())
            {
                tab.handle_form_action(action, &mut self.signing, &self.pool);
            }
            if pdf {
                tab.page_pill(&ctx);
                if tab.search.dirty {
                    tab.start_search(&self.pool);
                }
                match tab.search.bar(&ctx, tab.view_rect, &tab.order, worker::ocr_available()) {
                    Some(search::Action::Changed) => tab.start_search(&self.pool),
                    Some(search::Action::Next) => tab.step_match(true),
                    Some(search::Action::Previous) => tab.step_match(false),
                    Some(search::Action::Close) => tab.close_search(&self.pool),
                    Some(search::Action::OcrModels) => self.ocr_dialog.open(),
                    None => {}
                }
            }
            if tab.doc.is_some() {
                let name = tab.doc_name();
                let sizes: Vec<Vec2> = tab.order.iter().map(|&k| tab.doc.as_ref().map_or(Vec2::ZERO, |d| d.page_sizes[k])).collect();
                let (textures, order) = (&tab.textures, &tab.order);
                let texture = |pos: usize| order.get(pos).and_then(|k| textures.get(k)).map(|t| t.texture.id());
                let view = print::DocView { title: &name, sizes: &sizes, current: tab.current_page, texture: &texture };
                if let Some(print::Action::Print(job)) = tab.print.show(&ctx, &view) {
                    tab.start_print(&ctx, job);
                }
            }
            match tab.compress.show(&ctx) {
                Some(compress::Action::Start(options)) => compress_start = Some((tab_id, options)),
                Some(compress::Action::Open(path)) => compress_open = Some(path),
                None => {}
            }
            tab.delete_dialog(&ctx, &self.pool);
            tab.info_window(&ctx);
            if let Some(at) = tab.images.as_mut().and_then(|i| i.take_add_request()) {
                add_images_req = Some((tab_id, at));
            }
        }

        if let Some((tab_id, options)) = compress_start {
            self.start_compress(tab_id, options);
        }
        if let Some(path) = compress_open {
            self.open_files(vec![path]);
        }
        if let Some((tab_id, at)) = add_images_req {
            self.add_images_dialog(tab_id, at);
        }

        if let Some(target) = read_start_req {
            self.start_read_aloud(target);
        }
        if let Some(action) = self.read_aloud.poll(&ctx, active_tab_id) {
            self.handle_read_aloud_action(action);
        }
        if let Some(tab) = self.active_tab()
            && tab.doc.is_some()
            && tab.images.is_none()
            && let Some(action) = self.read_aloud.show_bar(&ctx, tab.view_rect, tab.id, tab.current_page)
        {
            self.handle_read_aloud_action(action);
        }

        drop_highlight(&ctx);
        if let Some(action) = self.ocr_dialog.poll() {
            self.handle_ocr_dialog_action(action);
        }
        if let Some(action) = self.ocr_dialog.show(&ctx, file_dialog_open) {
            self.handle_ocr_dialog_action(action);
        }
        if let Some(action) = self.read_aloud.show_voices_modal(&ctx, file_dialog_open) {
            self.handle_read_aloud_action(action);
        }
        if let Some(action) = self.update_dialog.poll() {
            self.handle_update_action(&ctx, action);
        }
        let unsaved_names: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.is_modified())
            .map(|t| t.doc_name())
            .collect();
        if let Some(action) = self.update_dialog.show(&ctx, &unsaved_names) {
            self.handle_update_action(&ctx, action);
        }
        if let Some(tab) = self.active_tab()
            && tab.doc.is_some()
            && tab.images.is_none()
        {
            let cur = tab.current_page;
            let count = tab.order.len();
            let title = tab.doc_name();
            if let Some(action) = self.stamp_dialog.show(&ctx, cur, count, &title, file_dialog_open) {
                self.handle_stamp_action(action);
            }
        }
        self.unsaved_prompt(&ctx);
        self.overwrite_prompt(&ctx);
        self.dialog.show(&ctx, frame);
        self.take_screenshot(&ctx);
    }
}

impl Viewer {
    /// `--screenshot`: once nothing is left to render, capture and exit.
    fn take_screenshot(&mut self, ctx: &egui::Context) {
        if self.screenshot.is_none() {
            return;
        }
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let shot = self.screenshot.as_ref().unwrap();
            let [w, h] = image.size;
            let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
            for px in &image.pixels {
                ppm.extend_from_slice(&[px.r(), px.g(), px.b()]);
            }
            if let Err(e) = std::fs::write(&shot.path, ppm) {
                eprintln!("screenshot failed: {e}");
            }
            if shot.exit {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                self.screenshot = None;
                ctx.request_repaint();
            }
            return;
        }
        let (done_loading, rendered) = match self.tabs.get(self.active) {
            None => (true, true),
            Some(tab) => {
                let images = tab.images.as_ref().is_some_and(|i| !i.busy());
                let start_screen = tab.is_empty();
                let done_loading =
                    tab.loading.is_none() && (tab.doc.is_some() || tab.error.is_some() || start_screen) || images;
                let rendered = tab.last_want.0.is_empty() && !tab.textures.is_empty() && !tab.sidebar.pending()
                    || tab.error.is_some()
                    || start_screen
                    || images;
                (done_loading, rendered)
            }
        };
        let Some(shot) = &mut self.screenshot else { return };
        if done_loading && rendered && !shot.requested {
            if shot.settle > 0 {
                shot.settle -= 1;
            } else {
                shot.requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
        }
        ctx.request_repaint();
    }
}

/// The screens (monitors), in the windowing system's order, with the main
/// one marked: the primary screen, or else the one the viewer is on.
fn screens(frame: &eframe::Frame) -> Vec<present::Screen> {
    let Some(window) = frame.winit_window() else { return Vec::new() };
    let monitors: Vec<_> = window.available_monitors().collect();
    let main = window
        .primary_monitor()
        .and_then(|p| monitors.iter().position(|m| *m == p))
        .or_else(|| window.current_monitor().and_then(|c| monitors.iter().position(|m| *m == c)))
        .unwrap_or(0);
    let mut out: Vec<present::Screen> = Vec::new();
    let mut seen = Vec::new();
    for (i, m) in monitors.iter().enumerate() {
        let key = (m.name(), m.position().x, m.position().y, m.size().width, m.size().height);
        if seen.contains(&key) {
            if i == main
                && let Some(first) = seen.iter().position(|k| *k == key)
            {
                out[first].main = true;
            }
            continue;
        }
        seen.push(key);
        out.push(present::Screen {
            index: i,
            name: m.name().unwrap_or_else(|| format!("Screen {}", out.len() + 1)),
            size: (m.size().width, m.size().height),
            main: i == main,
        });
    }
    out
}

/// While files are dragged over the window: show that dropping opens them.
fn drop_highlight(ctx: &egui::Context) {
    if ctx.input(|i| i.raw.hovered_files.is_empty()) {
        return;
    }
    let p = theme::of(&ctx.global_style().visuals);
    let rect = ctx.content_rect().shrink(14.0);
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop")));
    painter.rect_filled(rect, 14.0, p.canvas.gamma_multiply(0.85));
    let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()];
    painter.extend(egui::Shape::dashed_line(&corners, egui::Stroke::new(2.0, p.accent), 10.0, 6.0));
    let icon = Rect::from_center_size(rect.center() - Vec2::new(0.0, 24.0), Vec2::splat(40.0));
    icons::paint(&painter, icon, Icon::Document, p.accent);
    painter.text(
        rect.center() + Vec2::new(0.0, 22.0),
        egui::Align2::CENTER_TOP,
        "Drop to open",
        egui::FontId::proportional(18.0),
        p.text,
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn file_sizes() {
        assert_eq!(crate::tab::file_size(512), "512 bytes");
        assert_eq!(crate::tab::file_size(1_301_234), "1.24 MB (1,301,234 bytes)");
        assert_eq!(crate::tab::file_size(45_000), "44 KB (45,000 bytes)");
    }
}
