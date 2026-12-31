//! Fast in-app file dialog, with an optional fallback to the OS file chooser.
//!
//! Opening the native XDG portal file chooser on Linux (GNOME 47+) cold-starts
//! Nautilus, Tracker3, Vulkan, and NautilusPreviewer (~300 MB, ~0.6–1.5 s) each
//! time. Showing our own modal chooser opens in a single frame (<16 ms) with
//! zero extra memory and matches the viewer's theme. A "System dialog…" button
//! in the header still lets the user open the OS chooser whenever needed (run
//! on a background thread with proper parent-window attachment so the viewer
//! stays responsive).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::UNIX_EPOCH;

use eframe::egui::{self, Align, Color32, CornerRadius, Key, Layout, Margin, Rect, RichText, Sense, Stroke, Vec2};

use crate::icons::{self, Icon};
use crate::{compress, theme};

/// One file-type filter (e.g. `"PDF documents"`, `["pdf", "PDF"]`).
#[derive(Clone, Debug)]
struct Filter {
    name: String,
    extensions: Vec<String>,
}

impl Filter {
    fn matches(&self, path: &Path) -> bool {
        if self.extensions.is_empty() || self.extensions.iter().any(|e| e == "*") {
            return true;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        self.extensions.iter().any(|allowed| allowed.eq_ignore_ascii_case(ext))
    }

    fn default_extension(&self) -> Option<&str> {
        self.extensions.first().map(String::as_str).filter(|e| !e.is_empty() && *e != "*")
    }
}

/// Parameters for opening a file or folder dialog.
#[derive(Clone, Debug, Default)]
pub struct FileRequest {
    title: Option<String>,
    directory: Option<PathBuf>,
    file_name: Option<String>,
    filters: Vec<Filter>,
}

impl FileRequest {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn set_directory(mut self, dir: impl Into<PathBuf>) -> Self {
        self.directory = Some(dir.into());
        self
    }

    pub fn set_file_name(mut self, name: impl Into<String>) -> Self {
        self.file_name = Some(name.into());
        self
    }

    pub fn add_filter(mut self, name: impl Into<String>, extensions: &[&str]) -> Self {
        self.filters.push(Filter {
            name: name.into(),
            extensions: extensions.iter().map(|s| (*s).to_string()).collect(),
        });
        self
    }

    fn to_rfd(&self, dir: &Path, file_name: Option<&str>) -> rfd::FileDialog {
        let mut d = rfd::FileDialog::new();
        if let Some(title) = &self.title {
            d = d.set_title(title);
        }
        if dir.is_dir() {
            d = d.set_directory(dir);
        }
        if let Some(name) = file_name.filter(|s| !s.is_empty()) {
            d = d.set_file_name(name);
        } else if let Some(name) = self.file_name.as_deref().filter(|s| !s.is_empty()) {
            d = d.set_file_name(name);
        }
        for f in &self.filters {
            let exts: Vec<&str> = f.extensions.iter().map(String::as_str).collect();
            d = d.add_filter(&f.name, &exts);
        }
        d
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    OpenFiles,
    SaveFile,
    PickFolder,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Name,
    Size,
    Modified,
}

struct Entry {
    name: String,
    name_lower: String,
    path: PathBuf,
    is_dir: bool,
    size: u64,
    modified: Option<i64>,
}

struct Place {
    label: String,
    path: PathBuf,
}

struct InApp {
    mode: Mode,
    request: FileRequest,
    dir: PathBuf,
    path_input: String,
    history: Vec<PathBuf>,
    entries: Vec<Entry>,
    read_error: Option<String>,
    places: Vec<Place>,
    filter_idx: usize,
    search: String,
    show_hidden: bool,
    sort_by: SortBy,
    sort_asc: bool,
    /// Selected indices into `entries`.
    selected: BTreeSet<usize>,
    /// Last clicked index into `entries` (for Shift-range & keyboard navigation).
    anchor: Option<usize>,
    file_name: String,
    focus_name: bool,
    /// Inline overwrite confirmation target (Save mode).
    confirm_overwrite: Option<PathBuf>,
    /// Inline "New folder" editor.
    new_folder: Option<String>,
    focus_new_folder: bool,
    error: Option<String>,
}

impl InApp {
    fn new(mode: Mode, request: FileRequest, fallback_dir: Option<&Path>) -> Self {
        let dir = request
            .directory
            .as_deref()
            .filter(|d| d.is_dir())
            .or_else(|| fallback_dir.filter(|d| d.is_dir()))
            .map(Path::to_path_buf)
            .or_else(home_dir)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let file_name = request.file_name.clone().unwrap_or_default();
        let mut s = InApp {
            mode,
            request,
            path_input: dir.display().to_string(),
            dir,
            history: Vec::new(),
            entries: Vec::new(),
            read_error: None,
            places: collect_places(),
            filter_idx: 0,
            search: String::new(),
            show_hidden: false,
            sort_by: SortBy::Name,
            sort_asc: true,
            selected: BTreeSet::new(),
            anchor: None,
            file_name,
            focus_name: mode == Mode::SaveFile,
            confirm_overwrite: None,
            new_folder: None,
            focus_new_folder: false,
            error: None,
        };
        s.reload();
        s
    }

    fn title(&self) -> &str {
        if let Some(t) = self.request.title.as_deref() {
            return t;
        }
        match self.mode {
            Mode::OpenFiles => "Open files",
            Mode::SaveFile => "Save as",
            Mode::PickFolder => "Choose folder",
        }
    }

    fn reload(&mut self) {
        self.entries.clear();
        self.selected.clear();
        self.anchor = None;
        self.read_error = None;
        self.confirm_overwrite = None;
        self.error = None;
        self.path_input = self.dir.display().to_string();

        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) => {
                self.read_error = Some(format!("Could not read folder: {e}"));
                return;
            }
        };
        for item in rd.flatten() {
            let path = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            let name_lower = name.to_lowercase();
            let (is_dir, size, modified) = match item.metadata() {
                Ok(m) => {
                    let secs = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64);
                    (m.is_dir(), if m.is_dir() { 0 } else { m.len() }, secs)
                }
                Err(_) => {
                    let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
                    (is_dir, 0, None)
                }
            };
            self.entries.push(Entry { name, name_lower, path, is_dir, size, modified });
        }
        self.sort_entries();
    }

    fn sort_entries(&mut self) {
        let sort_by = self.sort_by;
        let asc = self.sort_asc;
        self.entries.sort_by(|a, b| {
            // Folders always come before files.
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                let ord = match sort_by {
                    SortBy::Name => a.name_lower.cmp(&b.name_lower),
                    SortBy::Size => a.size.cmp(&b.size).then_with(|| a.name_lower.cmp(&b.name_lower)),
                    SortBy::Modified => a.modified.cmp(&b.modified).then_with(|| a.name_lower.cmp(&b.name_lower)),
                };
                if asc { ord } else { ord.reverse() }
            })
        });
    }

    fn navigate(&mut self, next: PathBuf, record_history: bool) {
        if !next.is_dir() {
            self.error = Some(format!("Folder does not exist: {}", next.display()));
            return;
        }
        if record_history && next != self.dir {
            self.history.push(self.dir.clone());
        }
        self.dir = next;
        self.search.clear();
        self.new_folder = None;
        self.reload();
    }

    fn visible_indices(&self) -> Vec<usize> {
        let query = self.search.trim().to_lowercase();
        let active_filter = self.request.filters.get(self.filter_idx);
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                if !self.show_hidden && e.name.starts_with('.') {
                    return false;
                }
                if !query.is_empty() && !e.name_lower.contains(&query) {
                    return false;
                }
                if e.is_dir {
                    return true;
                }
                match self.mode {
                    Mode::PickFolder => false,
                    Mode::OpenFiles | Mode::SaveFile => active_filter.is_none_or(|f| f.matches(&e.path)),
                }
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn resolve_save_path(&self) -> Option<PathBuf> {
        let raw = self.file_name.trim();
        if raw.is_empty() {
            return None;
        }
        let expanded = expand_tilde(raw);
        let mut path = if expanded.is_absolute() { expanded } else { self.dir.join(expanded) };
        if path.extension().is_none()
            && let Some(ext) = self.request.filters.get(self.filter_idx).and_then(Filter::default_extension)
        {
            let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
            name.push(".");
            name.push(ext);
            path.set_file_name(name);
        }
        Some(path)
    }

    fn try_confirm_save(&mut self) -> Option<Vec<PathBuf>> {
        let Some(path) = self.resolve_save_path() else {
            self.error = Some("Enter a file name.".into());
            return None;
        };
        if path.is_dir() {
            self.navigate(path, true);
            self.file_name.clear();
            return None;
        }
        if let Some(parent) = path.parent()
            && !parent.as_dir_exists()
        {
            self.error = Some(format!("Folder does not exist: {}", parent.display()));
            return None;
        }
        if path.exists() {
            self.confirm_overwrite = Some(path);
            return None;
        }
        Some(vec![path])
    }

    fn confirm_open(&mut self) -> Option<Vec<PathBuf>> {
        let files: Vec<PathBuf> = self
            .selected
            .iter()
            .filter_map(|&idx| self.entries.get(idx))
            .filter(|e| !e.is_dir)
            .map(|e| e.path.clone())
            .collect();
        if !files.is_empty() {
            return Some(files);
        }
        // If a single folder is selected, open into it.
        if self.selected.len() == 1
            && let Some(&idx) = self.selected.iter().next()
            && let Some(e) = self.entries.get(idx)
            && e.is_dir
        {
            let next = e.path.clone();
            self.navigate(next, true);
        }
        None
    }

    fn confirm_folder(&self) -> Vec<PathBuf> {
        if self.selected.len() == 1
            && let Some(&idx) = self.selected.iter().next()
            && let Some(e) = self.entries.get(idx)
            && e.is_dir
        {
            return vec![e.path.clone()];
        }
        vec![self.dir.clone()]
    }
}

trait PathDirCheck {
    fn as_dir_exists(&self) -> bool;
}

impl PathDirCheck for Path {
    fn as_dir_exists(&self) -> bool {
        self.as_os_str().is_empty() || self.is_dir()
    }
}

enum InAppOutcome {
    StillOpen,
    Cancelled,
    Chosen(Vec<PathBuf>),
    UseSystemDialog,
}

enum Active<T> {
    /// Instant in-app modal chooser.
    InApp(T, Box<InApp>),
    /// Background native OS chooser (fallback via "System dialog…" or scripted answer).
    Native(T, mpsc::Receiver<Option<Vec<PathBuf>>>),
}

/// The file dialog that is open, if one is: what it was asked for, and either
/// the fast in-app chooser or the background OS chooser.
pub struct Dialog<T> {
    active: Option<Active<T>>,
    ready: Option<(T, Option<Vec<PathBuf>>)>,
    last_dir: Option<PathBuf>,
}

impl<T> Default for Dialog<T> {
    fn default() -> Self {
        Dialog { active: None, ready: None, last_dir: None }
    }
}

impl<T> Dialog<T> {
    /// True while the in-app file chooser modal is visible on screen.
    pub fn is_in_app_open(&self) -> bool {
        matches!(self.active, Some(Active::InApp(..)))
    }

    /// Asks for files to open, for `purpose`. (Scripted runs take them from
    /// `K_PDF_SCRIPT_PICK`, separated by `|`, when set.)
    pub fn pick(&mut self, ctx: &egui::Context, purpose: T, req: FileRequest) {
        #[cfg(feature = "script")]
        if let Some(paths) = std::env::var_os("K_PDF_SCRIPT_PICK") {
            let paths = paths.to_string_lossy().split('|').map(PathBuf::from).collect();
            return self.answer_now(purpose, Some(paths));
        }
        self.open_in_app(ctx, purpose, Mode::OpenFiles, req);
    }

    /// Asks where to save, for `purpose`. (Scripted runs take the answer from
    /// `K_PDF_SCRIPT_SAVE`, when set.)
    pub fn save(&mut self, ctx: &egui::Context, purpose: T, req: FileRequest) {
        #[cfg(feature = "script")]
        if let Some(path) = std::env::var_os("K_PDF_SCRIPT_SAVE") {
            return self.answer_now(purpose, Some(vec![PathBuf::from(path)]));
        }
        self.open_in_app(ctx, purpose, Mode::SaveFile, req);
    }

    /// Asks for a folder, for `purpose`. (Scripted runs take the answer from
    /// `K_PDF_SCRIPT_DIR`, when set.)
    pub fn pick_folder(&mut self, ctx: &egui::Context, purpose: T, req: FileRequest) {
        #[cfg(feature = "script")]
        if let Some(path) = std::env::var_os("K_PDF_SCRIPT_DIR") {
            return self.answer_now(purpose, Some(vec![PathBuf::from(path)]));
        }
        self.open_in_app(ctx, purpose, Mode::PickFolder, req);
    }

    #[cfg(feature = "script")]
    fn answer_now(&mut self, purpose: T, answer: Option<Vec<PathBuf>>) {
        if self.active.is_none() && self.ready.is_none() {
            let (tx, rx) = mpsc::channel();
            tx.send(answer).ok();
            self.active = Some(Active::Native(purpose, rx));
        }
    }

    fn open_in_app(&mut self, ctx: &egui::Context, purpose: T, mode: Mode, req: FileRequest) {
        if self.active.is_some() {
            return;
        }
        let ui = InApp::new(mode, req, self.last_dir.as_deref());
        self.active = Some(Active::InApp(purpose, Box::new(ui)));
        ctx.request_repaint();
    }

    fn spawn_native(
        &mut self,
        ctx: &egui::Context,
        purpose: T,
        run: impl FnOnce() -> Option<Vec<PathBuf>> + Send + 'static,
    ) {
        if self.active.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            tx.send(run()).ok();
            ctx.request_repaint();
        });
        self.active = Some(Active::Native(purpose, rx));
    }

    /// Draws the in-app file chooser modal when open. If the user clicks
    /// "System dialog…", hands off to `rfd` with `frame` as its parent window.
    pub fn show(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let Some(Active::InApp(_, state)) = self.active.as_mut() else {
            return;
        };
        let outcome = draw_in_app(ctx, state);
        match outcome {
            InAppOutcome::StillOpen => {}
            InAppOutcome::Cancelled => {
                if let Some(Active::InApp(purpose, state)) = self.active.take() {
                    self.last_dir = Some(state.dir);
                    self.ready = Some((purpose, None));
                }
            }
            InAppOutcome::Chosen(paths) => {
                if let Some(Active::InApp(purpose, state)) = self.active.take() {
                    self.last_dir = Some(state.dir);
                    self.ready = Some((purpose, Some(paths)));
                }
            }
            InAppOutcome::UseSystemDialog => {
                if let Some(Active::InApp(purpose, state)) = self.active.take() {
                    self.last_dir = Some(state.dir.clone());
                    let file_name = (state.mode == Mode::SaveFile).then_some(state.file_name.as_str());
                    let rfd_dialog = state.request.to_rfd(&state.dir, file_name).set_parent(frame);
                    let mode = state.mode;
                    self.spawn_native(ctx, purpose, move || match mode {
                        Mode::OpenFiles => rfd_dialog.pick_files(),
                        Mode::SaveFile => rfd_dialog.save_file().map(|p| vec![p]),
                        Mode::PickFolder => rfd_dialog.pick_folder().map(|p| vec![p]),
                    });
                }
            }
        }
    }

    /// The answer, once the dialog is closed: what it was asked for, and the
    /// files chosen (`None` when cancelled).
    pub fn poll(&mut self) -> Option<(T, Option<Vec<PathBuf>>)> {
        if let Some((purpose, answer)) = self.ready.take() {
            return Some((purpose, answer.filter(|paths| !paths.is_empty())));
        }
        let Active::Native(_, rx) = self.active.as_ref()? else {
            return None;
        };
        let answer = match rx.try_recv() {
            Ok(answer) => answer.filter(|paths| !paths.is_empty()),
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        if let Some(first) = answer.as_ref().and_then(|p| p.first()) {
            let dir = if first.is_dir() { first.to_path_buf() } else { first.parent().map(Path::to_path_buf).unwrap_or_default() };
            if dir.is_dir() {
                self.last_dir = Some(dir);
            }
        }
        match self.active.take() {
            Some(Active::Native(purpose, _)) => Some((purpose, answer)),
            _ => None,
        }
    }
}

fn draw_in_app(ctx: &egui::Context, state: &mut InApp) -> InAppOutcome {
    let mut outcome = InAppOutcome::StillOpen;
    let screen = ctx.content_rect();
    let modal_w = (screen.width() - 48.0).clamp(360.0, 740.0);
    let list_h = (screen.height() - 290.0).clamp(160.0, 360.0);

    let id = egui::Id::new("file-dialog");
    let area = egui::Modal::default_area(id).order(egui::Order::Foreground).fade_in(false);
    let modal = egui::Modal::new(id).area(area).show(ctx, |ui| {
        ui.set_width(modal_w);
        let p = theme::palette(ui);

        // --- Header ---
        ui.horizontal(|ui| {
            ui.heading(state.title());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button("System dialog…")
                    .on_hover_text("Open the operating system's native file chooser instead")
                    .clicked()
                {
                    outcome = InAppOutcome::UseSystemDialog;
                }
            });
        });
        ui.add_space(8.0);

        // --- Navigation bar ---
        let mut pending_nav: Option<(PathBuf, bool)> = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!state.history.is_empty(), egui::Button::new("←"))
                .on_hover_text("Back")
                .clicked()
                && let Some(prev) = state.history.pop()
            {
                pending_nav = Some((prev, false));
            }
            let parent = state.dir.parent().map(Path::to_path_buf);
            if ui
                .add_enabled(parent.is_some(), egui::Button::new("↑"))
                .on_hover_text("Up one folder (Backspace)")
                .clicked()
                && let Some(up) = parent
            {
                pending_nav = Some((up, true));
            }

            let show_new_folder_btn = matches!(state.mode, Mode::SaveFile | Mode::PickFolder);
            let search_w = 135.0;
            let right_reserve = search_w + if show_new_folder_btn { 96.0 } else { 8.0 };
            let path_w = (ui.available_width() - right_reserve).max(120.0);
            let path_resp = ui.add(
                egui::TextEdit::singleline(&mut state.path_input)
                    .desired_width(path_w)
                    .hint_text("Folder path…"),
            );
            if path_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let target = expand_tilde(state.path_input.trim());
                pending_nav = Some((target, true));
            }

            if show_new_folder_btn
                && ui
                    .button("+ Folder")
                    .on_hover_text("Create a new folder here")
                    .clicked()
            {
                state.new_folder = Some(String::new());
                state.focus_new_folder = true;
                state.error = None;
            }

            ui.add(
                egui::TextEdit::singleline(&mut state.search)
                    .desired_width(ui.available_width().max(80.0))
                    .hint_text("Filter…"),
            );
        });

        // Inline new-folder creation row.
        if let Some(mut folder_name) = state.new_folder.take() {
            ui.add_space(6.0);
            let mut keep = true;
            ui.horizontal(|ui| {
                ui.label(RichText::new("New folder:").color(p.weak));
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut folder_name)
                        .desired_width(220.0)
                        .hint_text("Folder name"),
                );
                if state.focus_new_folder {
                    edit.request_focus();
                    state.focus_new_folder = false;
                }
                let submit = ui.button("Create").clicked()
                    || (edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)));
                if submit {
                    let trimmed = folder_name.trim();
                    if !trimmed.is_empty() {
                        let target = state.dir.join(trimmed);
                        match std::fs::create_dir(&target) {
                            Ok(()) => {
                                pending_nav = Some((target, true));
                                keep = false;
                            }
                            Err(e) => {
                                state.error = Some(format!("Could not create folder: {e}"));
                            }
                        }
                    }
                }
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
            });
            if keep {
                state.new_folder = Some(folder_name);
            }
        }

        if let Some((target, record)) = pending_nav {
            state.navigate(target, record);
        }

        ui.add_space(8.0);

        // --- Body: Places sidebar + virtualized file list ---
        let visible = state.visible_indices();
        let any_text_focused = ctx.memory(|m| m.focused().is_some());

        // Keyboard navigation inside the file list when no text field is focused.
        if !any_text_focused && state.confirm_overwrite.is_none() {
            if ctx.input(|i| i.key_pressed(Key::Backspace))
                && let Some(up) = state.dir.parent().map(Path::to_path_buf)
            {
                state.navigate(up, true);
                return;
            }
            let step = if ctx.input(|i| i.key_pressed(Key::ArrowDown)) {
                1isize
            } else if ctx.input(|i| i.key_pressed(Key::ArrowUp)) {
                -1isize
            } else {
                0isize
            };
            if step != 0 && !visible.is_empty() {
                let cur_pos = state.anchor.and_then(|a| visible.iter().position(|&idx| idx == a));
                let next_pos = match cur_pos {
                    Some(pos) => (pos as isize + step).clamp(0, visible.len() as isize - 1) as usize,
                    None => if step > 0 { 0 } else { visible.len() - 1 },
                };
                let idx = visible[next_pos];
                state.selected.clear();
                state.selected.insert(idx);
                state.anchor = Some(idx);
                if state.mode == Mode::SaveFile && !state.entries[idx].is_dir {
                    state.file_name = state.entries[idx].name.clone();
                }
            }
            if ctx.input(|i| i.key_pressed(Key::Enter)) {
                if state.selected.len() == 1
                    && let Some(&idx) = state.selected.iter().next()
                    && state.entries[idx].is_dir
                {
                    let next = state.entries[idx].path.clone();
                    state.navigate(next, true);
                    return;
                }
                match state.mode {
                    Mode::OpenFiles => {
                        if let Some(paths) = state.confirm_open() {
                            outcome = InAppOutcome::Chosen(paths);
                        }
                    }
                    Mode::SaveFile => {
                        if let Some(paths) = state.try_confirm_save() {
                            outcome = InAppOutcome::Chosen(paths);
                        }
                    }
                    Mode::PickFolder => {
                        outcome = InAppOutcome::Chosen(state.confirm_folder());
                    }
                }
            }
        }

        let show_places = modal_w >= 500.0;
        let places_w = if show_places { 142.0 } else { 0.0 };
        let mut jump_to: Option<PathBuf> = None;
        let mut double_clicked_idx: Option<usize> = None;

        ui.horizontal_top(|ui| {
            // Left: Places
            if show_places {
                egui::Frame::new()
                    .fill(p.canvas)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.set_width(places_w - 14.0);
                            ui.set_height(list_h + 24.0);
                            egui::ScrollArea::vertical().id_salt("dialog-places").show(ui, |ui| {
                                ui.label(RichText::new("Places").size(11.5).color(p.weak));
                                ui.add_space(4.0);
                                for place in &state.places {
                                    let active = state.dir == place.path;
                                    let resp = place_row(ui, &place.label, active);
                                    if resp.clicked() {
                                        jump_to = Some(place.path.clone());
                                    }
                                }
                            });
                        });
                    });
                ui.add_space(4.0);
            }

            // Right: File table
            let table_w = ui.available_width();
            egui::Frame::new()
                .fill(p.canvas)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width((table_w - 14.0).max(200.0));
                        ui.set_height(list_h + 24.0);

                        // Column headers
                        let size_col = 72.0;
                        let mod_col = 104.0;
                        let show_meta_cols = ui.available_width() >= 380.0;
                        let name_col = if show_meta_cols {
                            (ui.available_width() - size_col - mod_col - 16.0).max(140.0)
                        } else {
                            ui.available_width()
                        };

                        let mut resort = false;
                        ui.horizontal(|ui| {
                            if sort_header(ui, "Name", SortBy::Name, state.sort_by, state.sort_asc, name_col) {
                                toggle_sort(state, SortBy::Name);
                                resort = true;
                            }
                            if show_meta_cols {
                                if sort_header(ui, "Size", SortBy::Size, state.sort_by, state.sort_asc, size_col) {
                                    toggle_sort(state, SortBy::Size);
                                    resort = true;
                                }
                                if sort_header(ui, "Modified", SortBy::Modified, state.sort_by, state.sort_asc, mod_col) {
                                    toggle_sort(state, SortBy::Modified);
                                    resort = true;
                                }
                            }
                        });
                        if resort {
                            state.sort_entries();
                        }
                        ui.separator();

                        if let Some(err) = &state.read_error {
                            ui.add_space(12.0);
                            ui.colored_label(p.danger, err);
                        } else if visible.is_empty() {
                            ui.add_space(16.0);
                            ui.centered_and_justified(|ui| {
                                let msg = if !state.search.trim().is_empty() {
                                    "No matching files in this folder"
                                } else if state.mode == Mode::PickFolder {
                                    "No subfolders"
                                } else {
                                    "No matching files"
                                };
                                ui.label(RichText::new(msg).color(p.weak));
                            });
                        } else {
                            const ROW_H: f32 = 25.0;
                            let mods = ui.input(|i| i.modifiers);
                            egui::ScrollArea::vertical()
                                .id_salt("dialog-entries")
                                .auto_shrink([false, false])
                                .max_height(list_h - 4.0)
                                .show_rows(ui, ROW_H, visible.len(), |ui, row_range| {
                                    for vis_pos in row_range {
                                        let idx = visible[vis_pos];
                                        let entry = &state.entries[idx];
                                        let is_selected = state.selected.contains(&idx);
                                        let resp = file_row(
                                            ui,
                                            entry,
                                            is_selected,
                                            vis_pos % 2 == 1,
                                            ROW_H,
                                            name_col,
                                            show_meta_cols.then_some((size_col, mod_col)),
                                        );
                                        if resp.double_clicked() {
                                            double_clicked_idx = Some(idx);
                                        } else if resp.clicked() {
                                            state.confirm_overwrite = None;
                                            state.error = None;
                                            if state.mode == Mode::OpenFiles && mods.shift
                                                && let Some(anchor) = state.anchor
                                                && let Some(a_pos) = visible.iter().position(|&v| v == anchor)
                                            {
                                                let lo = a_pos.min(vis_pos);
                                                let hi = a_pos.max(vis_pos);
                                                if !mods.command {
                                                    state.selected.clear();
                                                }
                                                for &v in &visible[lo..=hi] {
                                                    if !state.entries[v].is_dir {
                                                        state.selected.insert(v);
                                                    }
                                                }
                                            } else if state.mode == Mode::OpenFiles && mods.command {
                                                if !state.selected.remove(&idx) {
                                                    state.selected.insert(idx);
                                                }
                                                state.anchor = Some(idx);
                                            } else {
                                                state.selected.clear();
                                                state.selected.insert(idx);
                                                state.anchor = Some(idx);
                                                if state.mode == Mode::SaveFile && !entry.is_dir {
                                                    state.file_name = entry.name.clone();
                                                }
                                            }
                                        }
                                    }
                                });
                        }
                    });
                });
        });

        if let Some(target) = jump_to {
            state.navigate(target, true);
        }
        if let Some(idx) = double_clicked_idx
            && let Some(entry) = state.entries.get(idx)
        {
            if entry.is_dir {
                let next = entry.path.clone();
                state.navigate(next, true);
            } else {
                match state.mode {
                    Mode::OpenFiles => {
                        outcome = InAppOutcome::Chosen(vec![entry.path.clone()]);
                    }
                    Mode::SaveFile => {
                        state.file_name = entry.name.clone();
                        if let Some(paths) = state.try_confirm_save() {
                            outcome = InAppOutcome::Chosen(paths);
                        }
                    }
                    Mode::PickFolder => {}
                }
            }
        }

        ui.add_space(10.0);

        // --- File name bar (Save mode) ---
        if state.mode == Mode::SaveFile {
            ui.horizontal(|ui| {
                ui.label("File name:");
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut state.file_name)
                        .desired_width(ui.available_width())
                        .hint_text("document.pdf"),
                );
                if state.focus_name {
                    edit.request_focus();
                    // Select just the stem so typing replaces the name while keeping `.pdf`.
                    if let Some(dot) = state.file_name.rfind('.').filter(|&i| i > 0) {
                        let chars = state.file_name[..dot].chars().count();
                        if let Some(mut ts) = egui::TextEdit::load_state(ctx, edit.id) {
                            ts.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(chars),
                            )));
                            ts.store(ctx, edit.id);
                        }
                    }
                    state.focus_name = false;
                }
                if edit.changed() {
                    state.confirm_overwrite = None;
                    state.error = None;
                }
                if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
                    && let Some(paths) = state.try_confirm_save()
                {
                    outcome = InAppOutcome::Chosen(paths);
                }
            });
            ui.add_space(6.0);
        }

        // --- Overwrite confirmation banner (Save mode) ---
        if let Some(target) = state.confirm_overwrite.clone() {
            let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            egui::Frame::new()
                .fill(p.danger.gamma_multiply(0.14))
                .stroke(Stroke::new(1.0, p.danger.gamma_multiply(0.6)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("\"{name}\" already exists. Replace it?")).color(p.text));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::danger_button(ui, "Replace", true).clicked() {
                                outcome = InAppOutcome::Chosen(vec![target.clone()]);
                            }
                            if ui.button("Cancel").clicked() {
                                state.confirm_overwrite = None;
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        }

        if let Some(err) = &state.error {
            ui.colored_label(p.danger, err);
            ui.add_space(4.0);
        }

        // --- Bottom controls ---
        ui.horizontal(|ui| {
            ui.checkbox(&mut state.show_hidden, "Hidden");

            if state.mode != Mode::PickFolder && !state.request.filters.is_empty() {
                let current_label = state
                    .request
                    .filters
                    .get(state.filter_idx)
                    .map_or("All files", |f| f.name.as_str());
                egui::ComboBox::from_id_salt("dialog-filter")
                    .selected_text(current_label)
                    .show_ui(ui, |ui| {
                        for (i, f) in state.request.filters.iter().enumerate() {
                            ui.selectable_value(&mut state.filter_idx, i, &f.name);
                        }
                        ui.selectable_value(&mut state.filter_idx, state.request.filters.len(), "All files");
                    });
            }

            if state.mode == Mode::OpenFiles {
                let file_count = state
                    .selected
                    .iter()
                    .filter(|&&i| state.entries.get(i).is_some_and(|e| !e.is_dir))
                    .count();
                if file_count > 1 {
                    ui.label(RichText::new(format!("{file_count} files selected")).color(p.weak).size(12.5));
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match state.mode {
                    Mode::OpenFiles => {
                        let can_open = state.selected.iter().any(|&i| state.entries.get(i).is_some());
                        let label = if state
                            .selected
                            .iter()
                            .filter(|&&i| state.entries.get(i).is_some_and(|e| !e.is_dir))
                            .count()
                            > 1
                        {
                            "Open files"
                        } else {
                            "Open"
                        };
                        if ui.add_enabled_ui(can_open, |ui| theme::primary_button(ui, label)).inner.clicked()
                            && let Some(paths) = state.confirm_open()
                        {
                            outcome = InAppOutcome::Chosen(paths);
                        }
                    }
                    Mode::SaveFile => {
                        let can_save = !state.file_name.trim().is_empty();
                        if ui.add_enabled_ui(can_save, |ui| theme::primary_button(ui, "Save")).inner.clicked()
                            && let Some(paths) = state.try_confirm_save()
                        {
                            outcome = InAppOutcome::Chosen(paths);
                        }
                    }
                    Mode::PickFolder => {
                        if theme::primary_button(ui, "Select folder").clicked() {
                            outcome = InAppOutcome::Chosen(state.confirm_folder());
                        }
                    }
                }
                if ui.button("Cancel").clicked() {
                    outcome = InAppOutcome::Cancelled;
                }
            });
        });
    });

    if matches!(outcome, InAppOutcome::StillOpen) && modal.should_close() {
        outcome = InAppOutcome::Cancelled;
    }
    outcome
}

fn toggle_sort(state: &mut InApp, col: SortBy) {
    if state.sort_by == col {
        state.sort_asc = !state.sort_asc;
    } else {
        state.sort_by = col;
        state.sort_asc = col == SortBy::Name;
    }
}

fn sort_header(ui: &mut egui::Ui, label: &str, col: SortBy, active: SortBy, asc: bool, width: f32) -> bool {
    let p = theme::palette(ui);
    let text = if active == col {
        format!("{label} {}", if asc { "▲" } else { "▼" })
    } else {
        label.to_string()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 20.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(4), p.hover);
    }
    let color = if active == col { p.text } else { p.weak };
    ui.painter().text(
        egui::pos2(rect.left() + 4.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(12.0),
        color,
    );
    resp.clicked()
}

fn place_row(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let p = theme::palette(ui);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), Sense::click());
    let bg = if active {
        p.accent_soft
    } else if resp.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    }
    let icon_rect = Rect::from_center_size(egui::pos2(rect.left() + 14.0, rect.center().y), Vec2::splat(13.0));
    icons::paint(ui.painter(), icon_rect, Icon::Open, if active { p.accent } else { p.weak });
    let text_color = if active { p.accent } else { p.text };
    let galley = ui.painter().layout_no_wrap(label.to_string(), egui::FontId::proportional(13.0), text_color);
    let text_rect = Rect::from_min_max(egui::pos2(rect.left() + 26.0, rect.top()), egui::pos2(rect.right() - 4.0, rect.bottom()));
    ui.painter()
        .with_clip_rect(text_rect.intersect(ui.clip_rect()))
        .galley(egui::pos2(text_rect.left(), rect.center().y - galley.size().y * 0.5), galley, text_color);
    resp
}

fn file_row(
    ui: &mut egui::Ui,
    entry: &Entry,
    selected: bool,
    zebra: bool,
    height: f32,
    name_col: f32,
    meta_cols: Option<(f32, f32)>,
) -> egui::Response {
    let p = theme::palette(ui);
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let bg = if selected {
        p.accent_soft
    } else if resp.hovered() {
        p.hover
    } else if zebra {
        p.hover.gamma_multiply(0.45)
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(5), bg);
    }
    if selected {
        ui.painter().rect_stroke(rect, CornerRadius::same(5), Stroke::new(1.0, p.accent.gamma_multiply(0.5)), egui::StrokeKind::Inside);
    }

    let icon_rect = Rect::from_center_size(egui::pos2(rect.left() + 14.0, rect.center().y), Vec2::splat(14.0));
    let icon = if entry.is_dir { Icon::Open } else { Icon::Document };
    let icon_color = if selected {
        p.accent
    } else if entry.is_dir {
        p.accent.gamma_multiply(0.85)
    } else {
        p.weak
    };
    icons::paint(ui.painter(), icon_rect, icon, icon_color);

    let text_color = p.text;
    let font = egui::FontId::proportional(13.0);
    let galley = ui.painter().layout_no_wrap(entry.name.clone(), font, text_color);
    let name_clip = Rect::from_min_max(
        egui::pos2(rect.left() + 28.0, rect.top()),
        egui::pos2((rect.left() + name_col).min(rect.right() - 4.0), rect.bottom()),
    );
    ui.painter()
        .with_clip_rect(name_clip.intersect(ui.clip_rect()))
        .galley(egui::pos2(name_clip.left(), rect.center().y - galley.size().y * 0.5), galley, text_color);

    if let Some((size_col, mod_col)) = meta_cols {
        let small = egui::FontId::proportional(11.5);
        let size_x = rect.left() + name_col + 6.0;
        let size_text = if entry.is_dir { "—".into() } else { compress::size(entry.size) };
        ui.painter().text(
            egui::pos2(size_x, rect.center().y),
            egui::Align2::LEFT_CENTER,
            size_text,
            small.clone(),
            p.weak,
        );
        if let Some(ts) = entry.modified {
            let mod_x = size_x + size_col + 6.0;
            let _ = mod_col;
            ui.painter().text(
                egui::pos2(mod_x, rect.center().y),
                egui::Align2::LEFT_CENTER,
                format_unix_date(ts),
                small,
                p.weak,
            );
        }
    }
    resp
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

fn expand_tilde(input: &str) -> PathBuf {
    if let Some(home) = home_dir() {
        if input == "~" {
            return home;
        }
        if let Some(rest) = input.strip_prefix("~/").or_else(|| input.strip_prefix("~\\")) {
            return home.join(rest);
        }
    }
    PathBuf::from(input)
}

fn collect_places() -> Vec<Place> {
    let mut places = Vec::new();
    let mut add = |label: &str, path: PathBuf| {
        if path.is_dir() && !places.iter().any(|p: &Place| p.path == path) {
            places.push(Place { label: label.to_string(), path });
        }
    };
    if let Some(home) = home_dir() {
        add("Home", home.clone());
        for name in ["Desktop", "Documents", "Downloads", "Pictures"] {
            add(name, home.join(name));
        }
    }
    #[cfg(windows)]
    {
        for letter in b'C'..=b'Z' {
            let drive = format!("{}:\\", letter as char);
            let path = PathBuf::from(&drive);
            if path.is_dir() {
                add(&drive, path);
            }
        }
    }
    #[cfg(not(windows))]
    {
        add("File system", PathBuf::from("/"));
        #[cfg(target_os = "macos")]
        let media_roots = [PathBuf::from("/Volumes")];
        #[cfg(not(target_os = "macos"))]
        let media_roots: Vec<PathBuf> = std::env::var("USER")
            .ok()
            .map(|u| vec![PathBuf::from(format!("/run/media/{u}")), PathBuf::from(format!("/media/{u}"))])
            .unwrap_or_default();
        for root in media_roots {
            if let Ok(rd) = std::fs::read_dir(root) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        let label = entry.file_name().to_string_lossy().into_owned();
                        add(&label, p);
                    }
                }
            }
        }
    }
    places
}

/// Formats a Unix timestamp (UTC seconds) as `YYYY-MM-DD`.
fn format_unix_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_caller_keeps_going_while_a_dialog_is_open() {
        let ctx = egui::Context::default();
        let mut dialog: Dialog<&str> = Dialog::default();
        let (close, closed) = mpsc::channel::<()>();
        dialog.spawn_native(&ctx, "open", move || {
            closed.recv().ok();
            Some(vec![PathBuf::from("a.jpg")])
        });
        assert!(dialog.poll().is_none());
        dialog.spawn_native(&ctx, "other", || panic!("shown while another is open"));
        close.send(()).unwrap();
        let answer = loop {
            if let Some(answer) = dialog.poll() {
                break answer;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        assert_eq!(answer, ("open", Some(vec![PathBuf::from("a.jpg")])));
        assert!(dialog.poll().is_none());
    }

    #[test]
    fn filter_matches_case_insensitively() {
        let f = Filter { name: "PDF".into(), extensions: vec!["pdf".into()] };
        assert!(f.matches(Path::new("report.pdf")));
        assert!(f.matches(Path::new("REPORT.PDF")));
        assert!(!f.matches(Path::new("notes.txt")));
    }

    #[test]
    fn save_appends_default_extension_when_missing() {
        let req = FileRequest::new()
            .set_directory(std::env::temp_dir())
            .set_file_name("report")
            .add_filter("PDF documents", &["pdf"]);
        let state = InApp::new(Mode::SaveFile, req, None);
        assert_eq!(state.resolve_save_path().unwrap().file_name().unwrap(), "report.pdf");
    }

    #[test]
    fn unix_date_formats_known_dates() {
        assert_eq!(format_unix_date(0), "1970-01-01");
        assert_eq!(format_unix_date(1_735_689_600), "2025-01-01");
    }
}
