//! Per-tab document state: one open PDF (with its edits, forms, comments,
//! search, sidebar and page textures), a set of images being made into a PDF,
//! or an empty "New tab" showing the start screen.
//!
//! Background tabs created when opening several files at once stay unloaded
//! (`pending_path`) until the user switches to them, keeping startup time and
//! memory low.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CursorIcon, Key, Pos2, Rect, Sense, Vec2};
use k_pdf::{Link, LinkTarget, TextChar};

use crate::icons::{self, Icon};
use crate::selection::{Caret, CaretStep, Move, Selection};
use crate::worker::{DocInfo, Pool, Reply};
use crate::{comments, compress, crop, editor, fields, form, images, links, password, positions, print, read_aloud, redact, rotate, search, selection, sidebar, signature, tabs, theme};

/// Space around and between pages (points).
pub const MARGIN: f32 = 16.0;
pub const GAP: f32 = 14.0;
pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 8.0;
pub const ZOOM_STEP: f32 = 1.2;
/// After zooming, wait this long before re-rendering at the new size.
const ZOOM_SETTLE: Duration = Duration::from_millis(150);
/// rgb(50, 120, 255) at about 31% opacity, premultiplied.
const SELECTION_COLOR: Color32 = Color32::from_rgba_premultiplied(16, 38, 80, 80);
/// A bitmap rendered within this relative distance of the wanted scale is
/// kept and drawn pixel for pixel (less than a pixel off across a page).
const SCALE_TOLERANCE: f32 = 0.001;

#[derive(Clone, Copy, PartialEq)]
pub enum Fit {
    None,
    Width,
    Page,
}

pub struct PageTexture {
    pub texture: egui::TextureHandle,
    pub scale: f32,
    pub bytes: usize,
    pub last_used: u64,
}

/// One step Ctrl+Z can take back.
pub enum Undo {
    /// The page order before a move or an insertion.
    Order(Vec<usize>),
    /// The text edits and crops before an edit or crop.
    Text(k_pdf::Changes),
}

/// Where comment controls attach on screen this frame.
#[derive(Default)]
pub struct CommentAnchors {
    /// The comment whose box is open.
    pub open: Option<Rect>,
    /// The first line of the selection (for the highlight bar).
    pub selection: Option<Rect>,
}

/// Something chosen on the start screen, done once the file is open.
#[derive(Clone, Copy)]
pub enum Startup {
    /// Making a form: form mode.
    Form,
}

/// What to do once unsaved changes have been saved or discarded.
#[derive(Clone, Copy)]
pub enum After {
    Nothing,
    CloseTab(u64),
}

pub struct Saving {
    pub target: PathBuf,
    pub result: std::sync::mpsc::Receiver<Result<(), String>>,
    pub after: After,
}

/// Normalizes a path to an absolute form (without Windows `\\?\` prefixes)
/// so file dialogs and open-tab deduplication compare paths consistently.
pub fn canonicalize_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        std::path::absolute(&path).unwrap_or(path)
    }
    #[cfg(not(windows))]
    {
        std::fs::canonicalize(&path).or_else(|_| std::path::absolute(&path)).unwrap_or(path)
    }
}

/// Label/value rows; long values (paths, titles, keywords) wrap within the
/// window's width.
pub fn info_rows(ui: &mut egui::Ui, rows: &[(String, String)]) {
    const LABEL_WIDTH: f32 = 100.0;
    for (label, value) in rows {
        ui.horizontal_top(|ui| {
            ui.add_sized([LABEL_WIDTH, 0.0], egui::Label::new(egui::RichText::new(label).weak()).halign(egui::Align::LEFT));
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(value).wrap());
            });
        });
        ui.add_space(4.0);
    }
}

/// Where to draw a page bitmap so it stays sharp. When the bitmap was
/// rendered for (about) the current zoom, it is drawn at its exact pixel
/// size on a whole-pixel position, so every bitmap pixel lands on one screen
/// pixel. Otherwise (while a zoom settles) it is stretched over the page.
fn crisp_rect(page: Rect, t: &PageTexture, target_scale: f32, ppp: f32) -> Rect {
    if (t.scale / target_scale - 1.0).abs() > SCALE_TOLERANCE {
        return page;
    }
    let snap = |v: f32| (v * ppp).round() / ppp;
    let [w, h] = t.texture.size();
    Rect::from_min_size(
        Pos2::new(snap(page.min.x), snap(page.min.y)),
        Vec2::new(w as f32 / ppp, h as f32 / ppp),
    )
}

/// Writes a PDF made of `pages` ((file, page) pairs; file 0 is the base
/// document, whose metadata, outline and form are kept), with the text
/// edits in `text_changes` and the form fields in `form_edits`, to `target`.
pub fn save_pages(
    files: &[PathBuf],
    pages: &[(usize, usize)],
    form_edits: &[(k_pdf::ObjRef, k_pdf::FieldValue)],
    text_changes: &k_pdf::Changes,
    target: &Path,
) -> Result<(), String> {
    write_atomically(target, |file| build_pdf(files, pages, form_edits, text_changes, false, file))
}

/// Writes the PDF described as for [`save_pages`] to `out`.
pub fn build_pdf(
    files: &[PathBuf],
    pages: &[(usize, usize)],
    form_edits: &[(k_pdf::ObjRef, k_pdf::FieldValue)],
    text_changes: &k_pdf::Changes,
    decrypt: bool,
    out: impl std::io::Write,
) -> Result<(), String> {
    let mut docs: Vec<Option<k_pdf::Document>> = Vec::new();
    for (i, path) in files.iter().enumerate() {
        let used = i == 0 || pages.iter().any(|&(d, _)| d == i);
        docs.push(if used { Some(password::open(path).map_err(|e| e.to_string())?) } else { None });
    }
    let base = docs[0].as_ref().expect("the base document is always opened");
    let refs: Vec<&k_pdf::Document> = docs.iter().map(|d| d.as_ref().unwrap_or(base)).collect();
    base.set_overlay(text_changes);
    let mut changes = text_changes.clone();
    if !form_edits.is_empty() {
        let fields = k_pdf::form_fields(base).map_err(|e| e.to_string())?;
        let form = k_pdf::fill_form(base, &fields, form_edits).map_err(|e| e.to_string())?;
        changes.replace.extend(form.replace);
        changes.added.extend(form.added);
    }
    let options = k_pdf::WriteOptions { decrypt, ..Default::default() };
    k_pdf::write_document_with_options(&refs, pages, &changes, &options, out).map_err(|e| e.to_string())
}

/// Prints pages (as for [`save_pages`]): writes them to a temporary PDF,
/// leaves out the comments if asked, and sends it to the printer.
fn print_job(
    files: &[PathBuf],
    pages: &[(usize, usize)],
    form_edits: &[(k_pdf::ObjRef, k_pdf::FieldValue)],
    text_changes: &k_pdf::Changes,
    job: &print::Job,
) -> Result<String, String> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = |part: &str| std::env::temp_dir().join(format!("k-pdf-print-{}-{n}{part}.pdf", std::process::id()));
    let (file, bare) = (temp(""), temp("-bare"));
    let result = (|| {
        let mut out = std::io::BufWriter::new(std::fs::File::create(&file).map_err(|e| e.to_string())?);
        build_pdf(files, pages, form_edits, text_changes, true, &mut out)?;
        std::io::Write::flush(&mut out).map_err(|e| e.to_string())?;
        drop(out);
        let mut to_print = &file;
        if !job.settings.comments {
            let doc = k_pdf::Document::open(&file).map_err(|e| e.to_string())?;
            let count = doc.page_count().map_err(|e| e.to_string())?;
            let mut changes = k_pdf::Changes::default();
            for p in 0..count {
                k_pdf::edit::annotate::remove_comments(&doc, p, &mut changes).map_err(|e| e.to_string())?;
            }
            let all: Vec<(usize, usize)> = (0..count).map(|p| (0, p)).collect();
            let out = std::fs::File::create(&bare).map_err(|e| e.to_string())?;
            k_pdf::write_document_with_changes(&[&doc], &all, &changes, std::io::BufWriter::new(out)).map_err(|e| e.to_string())?;
            to_print = &bare;
        }
        print::send(to_print, job)
    })();
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_file(&bare);
    result
}

/// Writes `target` through `write`: into a file next to it that is then
/// renamed over it, so the target is never left half-written.
pub fn write_atomically(
    target: &Path,
    write: impl FnOnce(&mut std::io::BufWriter<&std::fs::File>) -> Result<(), String>,
) -> Result<(), String> {
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = target.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let write = || -> Result<(), String> {
        let file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut buffered = std::io::BufWriter::new(&file);
        write(&mut buffered)?;
        std::io::Write::flush(&mut buffered).map_err(|e| e.to_string())?;
        drop(buffered);
        file.sync_all().map_err(|e| e.to_string())?;
        if let Ok(meta) = std::fs::metadata(target) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        std::fs::rename(&tmp, target).map_err(|e| e.to_string())
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// "1.24 MB (1,301,234 bytes)".
pub fn file_size(bytes: u64) -> String {
    let digits = bytes.to_string();
    let mut grouped = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    if bytes < 1024 { format!("{grouped} bytes") } else { format!("{} ({grouped} bytes)", compress::size(bytes)) }
}

fn redaction_summary(done: &k_pdf::edit::Redacted) -> String {
    let count = |n: usize, one: &str, many: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {many}")),
    };
    let parts: Vec<String> = [
        count(done.chars, "character", "characters"),
        count(done.images + done.images_removed, "image", "images"),
        count(done.shapes, "shape", "shapes"),
        count(done.annotations, "link or note", "links and notes"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        "blacked out (nothing was under the marks) — save to keep it".into()
    } else {
        format!("removed {} — save to keep it", parts.join(", "))
    }
}

/// A thin vertical line between groups of controls.
pub fn divider(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(9.0, 18.0), Sense::hover());
    let color = theme::palette(ui).border;
    ui.painter().vline(rect.center().x, rect.y_range(), egui::Stroke::new(1.0, color));
}

/// One open tab in the viewer.
pub struct Tab {
    pub id: u64,
    /// A file waiting to be opened lazily the first time this tab is selected.
    pub pending_path: Option<PathBuf>,
    /// Frame number when this tab was last active (for evicting background
    /// thumbnails).
    pub last_active_frame: u64,
    /// Whether this tab's cached textures and thumbnails were rendered with
    /// dark pages enabled.
    pub dark_rendered: bool,

    pub doc: Option<DocInfo>,
    pub loading: Option<PathBuf>,
    pub error: Option<String>,

    pub zoom: f32,
    pub fit: Fit,
    pub zoomed_at: Option<Instant>,
    pub textures: HashMap<usize, PageTexture>,
    pub failed: HashMap<usize, String>,
    /// Last render request sent, to avoid resending it every frame.
    pub last_want: (Vec<usize>, f32),

    /// Positioned text per page, for selection.
    pub chars: HashMap<usize, Arc<Vec<TextChar>>>,
    pub chars_requested: HashSet<usize>,
    /// Ctrl+F: the search bar and its results.
    pub search: search::Search,
    /// Text read from pages' images (OCR), by page key.
    pub ocr_text: HashMap<usize, Arc<Vec<k_pdf::TextChar>>>,
    pub ocr_requested: HashSet<usize>,
    /// Links per page (arrive together with the text).
    pub links: HashMap<usize, Arc<Vec<Link>>>,
    /// Scroll positions to return to after following links (Alt+←).
    pub back: Vec<Vec2>,
    pub selection: Option<Selection>,
    pub dragging: bool,
    /// Ctrl+A was pressed before this page's text arrived.
    pub select_all_pending: Option<usize>,
    /// Ctrl+C was pressed while some pages of a multi-page selection were
    /// still having their text extracted.
    pub copy_pending: bool,

    pub current_page: usize,
    pub page_input: String,
    /// Scroll offset to apply on the next frame.
    pub pending_offset: Option<Vec2>,
    pub last_offset: Vec2,
    pub scrolling_down: bool,
    pub viewport_size: Vec2,

    pub show_info: bool,
    pub sidebar: sidebar::Sidebar,
    /// Pages by position, as page keys.
    pub order: Vec<usize>,
    /// For each page key: (document, page in that document).
    pub sources: Vec<(usize, usize)>,
    /// Files opened to insert their pages.
    pub added: Vec<PathBuf>,
    /// Insertions waiting for their file to open: (file, position).
    pub inserting: Vec<(PathBuf, usize)>,
    /// Number of pages in the open file.
    pub base_count: usize,
    /// The open file's form fields and their (edited) values.
    pub form: form::Form,
    pub edit_mode: bool,
    pub crop_mode: bool,
    pub rotate_mode: bool,
    pub rotate: rotate::Rotate,
    pub crop: crop::Crop,
    pub redact_mode: bool,
    pub redact: redact::Redact,
    pub form_mode: bool,
    pub designer: fields::Designer,
    /// A new document not saved yet (a blank form): its temporary file.
    pub untitled: Option<PathBuf>,
    /// What to do once the file being opened is open.
    pub startup: Option<Startup>,
    pub comments: comments::Comments,
    pub compress: compress::Compress,
    pub compressing: Option<std::sync::mpsc::Receiver<Result<(u64, k_pdf::compress::CompressReport), String>>>,
    pub images: Option<images::Images>,
    /// Cleaned-up pages waiting for their PDF to open: (PDF, keys of old pages).
    pub replacing: Vec<(PathBuf, Vec<usize>)>,
    pub images_after: Option<After>,
    pub delete_dialog: Option<(String, Option<String>)>,
    pub print: print::Print,
    pub printing: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    pub view_rect: Rect,
    pub editor: editor::Editor,
    pub undo: Vec<Undo>,
    pub redo: Vec<Undo>,
    pub saving: Option<Saving>,
    pub start_page: Option<usize>,
    pub start_spot: Option<f32>,
    pub jump: Option<(usize, Option<f32>)>,
    /// Page position + display point where the user right-clicked on a page.
    pub context_spot: Option<(usize, f32, f32)>,
}

/// A password prompt requested while handling a tab's worker replies.
pub enum PasswordEvent {
    Needs { path: PathBuf, purpose: password::Purpose },
    Resolved(PathBuf),
}

impl Tab {
    pub fn new(id: u64, dark_pages: bool) -> Tab {
        Tab {
            id,
            pending_path: None,
            last_active_frame: 0,
            dark_rendered: dark_pages,
            doc: None,
            loading: None,
            error: None,
            zoom: 1.0,
            fit: Fit::Width,
            zoomed_at: None,
            textures: HashMap::new(),
            failed: HashMap::new(),
            last_want: (Vec::new(), 0.0),
            chars: HashMap::new(),
            chars_requested: HashSet::new(),
            search: search::Search::default(),
            ocr_text: HashMap::new(),
            ocr_requested: HashSet::new(),
            links: HashMap::new(),
            back: Vec::new(),
            selection: None,
            dragging: false,
            select_all_pending: None,
            copy_pending: false,
            current_page: 0,
            page_input: String::new(),
            pending_offset: None,
            last_offset: Vec2::ZERO,
            scrolling_down: true,
            viewport_size: Vec2::new(800.0, 600.0),
            show_info: false,
            sidebar: sidebar::Sidebar::default(),
            order: Vec::new(),
            sources: Vec::new(),
            added: Vec::new(),
            inserting: Vec::new(),
            base_count: 0,
            form: form::Form::default(),
            edit_mode: false,
            crop_mode: false,
            rotate_mode: false,
            rotate: rotate::Rotate::default(),
            crop: crop::Crop::default(),
            redact_mode: false,
            redact: redact::Redact::default(),
            form_mode: false,
            designer: fields::Designer::default(),
            untitled: None,
            startup: None,
            comments: comments::Comments::default(),
            compress: compress::Compress::default(),
            compressing: None,
            images: None,
            replacing: Vec::new(),
            images_after: None,
            delete_dialog: None,
            print: print::Print::default(),
            printing: None,
            view_rect: Rect::NOTHING,
            editor: editor::Editor::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            saving: None,
            start_page: None,
            start_spot: None,
            jump: None,
            context_spot: None,
        }
    }

    pub fn lazy(id: u64, path: PathBuf, start_page: Option<usize>, dark_pages: bool) -> Tab {
        let mut tab = Tab::new(id, dark_pages);
        tab.pending_path = Some(canonicalize_path(path));
        tab.start_page = start_page;
        tab
    }

    /// True when this tab is an empty "New tab" showing the start screen.
    pub fn is_empty(&self) -> bool {
        self.doc.is_none() && self.loading.is_none() && self.pending_path.is_none() && self.images.is_none()
    }

    /// The canonical file path of this tab's PDF (if it represents a saved
    /// file on disk, whether loaded, loading, or lazy).
    pub fn file_path(&self) -> Option<&Path> {
        if self.is_untitled() {
            return None;
        }
        self.doc
            .as_ref()
            .map(|d| d.path.as_path())
            .or(self.loading.as_deref())
            .or(self.pending_path.as_deref())
    }

    /// Whether the open document is new (a blank form) and not saved yet.
    pub fn is_untitled(&self) -> bool {
        let untitled = self.untitled.as_ref();
        untitled.is_some()
            && (self.doc.as_ref().is_some_and(|d| Some(&d.path) == untitled)
                || self.loading.as_ref() == untitled
                || self.pending_path.as_ref() == untitled)
    }

    /// The open document's name, for titles: its file's, or "Untitled form".
    pub fn doc_name(&self) -> String {
        if self.is_untitled() {
            return "Untitled form".into();
        }
        self.file_path()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Short title shown in the tab strip.
    pub fn tab_title(&self) -> String {
        if self.doc.is_none()
            && let Some(images) = &self.images
        {
            return images.title();
        }
        let name = self.doc_name();
        if !name.is_empty() { name } else { "New tab".into() }
    }

    /// Hover tooltip for this tab in the tab strip.
    pub fn tab_tooltip(&self) -> String {
        let base = if self.doc.is_none()
            && let Some(images) = &self.images
        {
            images.saved_to.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| images.title())
        } else if self.is_untitled() {
            "Untitled form".into()
        } else if let Some(path) = self.file_path() {
            path.display().to_string()
        } else {
            "New tab".into()
        };
        if self.is_modified() { format!("{base} (unsaved changes)") } else { base }
    }

    pub fn tab_kind(&self) -> tabs::TabKind {
        if self.doc.is_none() && self.images.is_some() {
            tabs::TabKind::Images
        } else if self.doc.as_ref().is_some_and(|d| d.protection.is_some()) {
            tabs::TabKind::Protected
        } else if self.doc.is_some() || self.loading.is_some() || self.pending_path.is_some() {
            tabs::TabKind::Pdf
        } else {
            tabs::TabKind::Empty
        }
    }

    pub fn is_busy(&self) -> bool {
        self.loading.is_some()
            || self.saving.is_some()
            || self.compressing.is_some()
            || self.printing.is_some()
            || !self.inserting.is_empty()
            || !self.replacing.is_empty()
            || self.images.as_ref().is_some_and(|i| i.is_saving())
    }

    /// Whether pages were moved or inserted, or form fields filled in,
    /// since the file was opened or saved.
    pub fn is_modified(&self) -> bool {
        if let Some(images) = &self.images
            && self.doc.is_none()
        {
            return images.is_modified();
        }
        self.pages_modified() || self.form.is_modified() || self.editor.is_modified()
    }

    pub fn pages_modified(&self) -> bool {
        self.order.len() != self.base_count || self.order.iter().enumerate().any(|(pos, &page)| pos != page)
    }

    /// Treats the current state as saved.
    pub fn mark_unchanged(&mut self) {
        self.base_count = self.order.len();
        self.order = (0..self.order.len()).collect();
        self.form.mark_saved();
        self.editor.restore(k_pdf::Changes::default());
    }

    /// Closes the open PDF (to show images instead).
    pub fn close_document(&mut self) {
        self.search.open = false;
        self.search.query = None;
        self.search.clear_results();
        self.comments.open = None;
        self.doc = None;
        self.loading = None;
        self.pending_path = None;
        self.error = None;
        self.textures.clear();
        self.failed.clear();
        self.chars.clear();
        self.chars_requested.clear();
        self.ocr_text.clear();
        self.ocr_requested.clear();
        self.links.clear();
        self.sidebar.clear();
        self.comments.reset();
        self.back.clear();
        self.order.clear();
        self.sources.clear();
        self.added.clear();
        self.inserting.clear();
        self.base_count = 0;
        self.form = form::Form::default();
        self.undo.clear();
        self.redo.clear();
        self.selection = None;
        self.edit_mode = false;
        self.crop_mode = false;
        self.rotate_mode = false;
        self.redact_mode = false;
        self.form_mode = false;
        self.show_info = false;
        self.delete_dialog = None;
        self.last_want = (Vec::new(), 0.0);
    }

    pub fn open_images(&mut self, paths: Vec<PathBuf>) {
        self.startup = None;
        self.close_document();
        self.images = Some(images::Images::open(paths));
    }

    pub fn load(&mut self, path: PathBuf, pool: &Pool, dark_pages: bool) {
        let path = canonicalize_path(path);
        self.remember_position();
        self.start_spot = None;
        if self.start_page.is_none()
            && let Some(at) = positions::get(&path)
        {
            self.start_page = Some(at.page);
            self.start_spot = Some(at.spot);
        }
        self.comments.open = None;
        self.comments.placing = false;
        if self.doc.as_ref().is_none_or(|d| d.path != path) {
            self.form_mode = false;
        }
        self.designer.clear();
        if self.untitled.as_ref() != Some(&path) {
            self.untitled = None;
        }
        self.editor.open(&path);
        self.redact = redact::Redact::default();
        self.images = None;
        self.pending_path = None;
        self.dark_rendered = dark_pages;
        self.loading = Some(path.clone());
        self.error = None;
        pool.set_dark_pages(dark_pages);
        pool.open(path);
    }

    /// Shows the open document's pages in the image editor to clean up scans.
    pub fn clean_up_pages(&mut self, signing: &mut signature::Signing, pool: &Pool) {
        let Some(doc) = &self.doc else { return };
        let overlay = self.editor.is_modified().then(|| Arc::new(self.editor.changes().clone()));
        let items: Vec<images::Item> = self
            .order
            .iter()
            .map(|&key| {
                let (d, page) = self.sources[key];
                let path = if d == 0 { doc.path.clone() } else { self.added[d - 1].clone() };
                images::Item { path, page: Some(page), key: Some(key), overlay: if d == 0 { overlay.clone() } else { None } }
            })
            .collect();
        self.close_comment(pool);
        self.comments.placing = false;
        self.set_edit_mode(false, signing, pool);
        self.set_crop_mode(false, signing, pool);
        self.set_rotate_mode(false, signing, pool);
        self.set_redact_mode(false, signing, pool);
        self.form_mode = false;
        signing.cancel();
        let mut imgs = images::Images::cleaning(items);
        imgs.select_position(self.current_page);
        self.images = Some(imgs);
    }

    /// Cleaning up: makes the changed pages and turns pages kept as they are.
    pub fn finish_cleaning(&mut self, image_files: &mut images::TempFiles, pool: &Pool) -> bool {
        let target = image_files.next();
        let Some(imgs) = &mut self.images else { return false };
        let turned = imgs.apply(target);
        let pending = imgs.is_saving();
        for (key, turns) in turned {
            let pos = self.position_of(key);
            self.rotate_pages(&[pos], 90 * turns as i32, pool);
        }
        if !pending {
            self.cancel_inserting();
            return true;
        }
        false
    }

    /// Inserts the chosen PDFs' pages, and images, at `position`.
    pub fn insert_files(&mut self, paths: Vec<PathBuf>, position: usize, signing: &mut signature::Signing, pool: &Pool) -> bool {
        let (pictures, pdfs): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| images::is_image(p));
        self.error = None;
        let mut switched_to_images = false;
        if !pictures.is_empty() {
            self.edit_images_to_insert(pictures, position, signing, pool);
            switched_to_images = true;
        }
        for path in pdfs {
            self.inserting.push((path.clone(), position));
            pool.add_document(path);
        }
        switched_to_images
    }

    pub fn edit_images_to_insert(&mut self, paths: Vec<PathBuf>, position: usize, signing: &mut signature::Signing, pool: &Pool) {
        self.close_comment(pool);
        self.comments.placing = false;
        self.set_edit_mode(false, signing, pool);
        self.set_crop_mode(false, signing, pool);
        self.set_rotate_mode(false, signing, pool);
        self.set_redact_mode(false, signing, pool);
        self.images = Some(images::Images::inserting(paths, position));
    }

    pub fn finish_inserting(&mut self, image_files: &mut images::TempFiles) {
        let target = image_files.next();
        if let Some(imgs) = &mut self.images {
            imgs.save(target);
        }
    }

    pub fn cancel_inserting(&mut self) {
        self.images = None;
    }

    fn take_insert_position(&mut self, path: &PathBuf) -> Option<usize> {
        let i = self.inserting.iter().position(|(p, _)| p == path)?;
        Some(self.inserting.remove(i).1)
    }

    /// Position of a page in the current order.
    pub fn position_of(&self, page: usize) -> usize {
        self.order.iter().position(|&p| p == page).unwrap_or(page)
    }

    /// Deletes the pages at `positions` (one undo step). At least one page stays.
    pub fn delete_pages(&mut self, positions: &[usize], pool: &Pool) {
        let mut positions: Vec<usize> = positions.iter().copied().filter(|&p| p < self.order.len()).collect();
        positions.sort_unstable();
        positions.dedup();
        if positions.is_empty() {
            return;
        }
        if positions.len() >= self.order.len() {
            self.error = Some("Can't delete every page: a PDF needs at least one page.".into());
            return;
        }
        self.close_comment(pool);
        let viewing = self.order.get(self.current_page).copied();
        let before_current = positions.iter().filter(|&&p| p < self.current_page).count();
        self.record(Undo::Order(self.order.clone()));
        for &p in positions.iter().rev() {
            self.order.remove(p);
        }
        self.selection = None;
        self.back.clear();
        let target = viewing
            .and_then(|k| self.order.iter().position(|&x| x == k))
            .unwrap_or(self.current_page.saturating_sub(before_current))
            .min(self.order.len() - 1);
        self.go_to_page(target);
    }

    /// The "Delete pages" dialog: a list or range of pages.
    pub fn delete_dialog(&mut self, ctx: &egui::Context, pool: &Pool) {
        let Some((text, error)) = &mut self.delete_dialog else { return };
        let count = self.order.len();
        let parsed = crop::parse_pages(text, count);
        let mut delete = None;
        let mut close = false;
        let modal = theme::modal("delete-pages").show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading("Delete pages");
            ui.add_space(8.0);
            ui.label("Pages to delete:");
            let field = ui.add(egui::TextEdit::singleline(text).hint_text("e.g. 2, 5-7").desired_width(f32::INFINITY));
            field.request_focus();
            let p = theme::palette(ui);
            match (&parsed, error.as_ref()) {
                (_, Some(e)) => {
                    ui.colored_label(p.danger, e.as_str());
                }
                (Ok(pages), None) if pages.len() >= count => {
                    ui.colored_label(p.danger, "That's every page: a PDF needs at least one.");
                }
                (Ok(pages), None) => {
                    let n = pages.len();
                    ui.label(
                        egui::RichText::new(format!(
                            "Deletes {n} of {count} {}. Ctrl+Z brings them back until you save.",
                            if count == 1 { "page" } else { "pages" }
                        ))
                        .color(p.weak),
                    );
                }
                (Err(e), None) if !text.trim().is_empty() => {
                    ui.colored_label(p.weak, e.as_str());
                }
                _ => {}
            }
            ui.add_space(10.0);
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            ui.horizontal(|ui| {
                let ok = matches!(&parsed, Ok(pages) if pages.len() < count);
                if theme::danger_button(ui, "Delete", ok).clicked() || (ok && enter) {
                    delete = parsed.clone().ok();
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
            if field.changed() {
                *error = None;
            }
        });
        if let Some(positions) = delete {
            self.delete_dialog = None;
            self.delete_pages(&positions, pool);
        } else if close || modal.should_close() {
            self.delete_dialog = None;
        }
    }

    pub fn move_page(&mut self, from: usize, to: usize) {
        let viewing = self.order.get(self.current_page).copied();
        self.record(Undo::Order(self.order.clone()));
        sidebar::move_item(&mut self.order, from, to);
        self.back.clear();
        if let Some(page) = viewing {
            self.go_to_page(self.position_of(page));
        }
    }

    pub fn record(&mut self, step: Undo) {
        self.undo.push(step);
        self.redo.clear();
    }

    pub fn undo(&mut self, pool: &Pool) {
        self.close_comment(pool);
        if let Some(step) = self.undo.pop() {
            let current = self.apply_step(step, pool);
            self.redo.push(current);
        }
    }

    pub fn redo(&mut self, pool: &Pool) {
        self.close_comment(pool);
        if let Some(step) = self.redo.pop() {
            let current = self.apply_step(step, pool);
            self.undo.push(current);
        }
    }

    fn apply_step(&mut self, step: Undo, pool: &Pool) -> Undo {
        match step {
            Undo::Order(order) => {
                let viewing = self.order.get(self.current_page).copied();
                let current = std::mem::replace(&mut self.order, order);
                self.back.clear();
                if let Some(page) = viewing {
                    self.go_to_page(self.position_of(page));
                }
                Undo::Order(current)
            }
            Undo::Text(changes) => {
                let current = self.editor.changes().clone();
                self.editor.restore(changes);
                self.content_changed(pool);
                Undo::Text(current)
            }
        }
    }

    /// Re-renders a page of the open file after a text edit (`None`: all).
    pub fn refresh_pages(&mut self, page: Option<usize>) {
        let keys: Vec<usize> = (0..self.sources.len())
            .filter(|&k| self.sources[k].0 == 0 && page.is_none_or(|p| self.sources[k].1 == p))
            .collect();
        for key in keys {
            if let Some(t) = self.textures.get_mut(&key) {
                t.scale = -1.0;
            }
            self.failed.remove(&key);
            self.chars.remove(&key);
            self.links.remove(&key);
            self.chars_requested.remove(&key);
            self.ocr_text.remove(&key);
            self.ocr_requested.remove(&key);
            self.sidebar.invalidate(key);
        }
        if self.search.query.is_some() {
            self.search.dirty = true;
        }
        if self.selection.is_some_and(|s| {
            page.is_none_or(|p| s.pages(&self.order).iter().any(|&k| self.sources.get(k) == Some(&(0, p))))
        }) {
            self.selection = None;
            self.copy_pending = false;
        }
        self.last_want = (Vec::new(), 0.0);
    }

    pub fn content_changed(&mut self, pool: &Pool) {
        self.comments.invalidate();
        pool.set_overlay(Arc::new(self.editor.changes().clone()));
        let mut resized = Vec::new();
        if let (Some(sizes), Some(doc)) = (self.editor.page_sizes(), self.doc.as_mut()) {
            for (key, &(d, p)) in self.sources.iter().enumerate() {
                if d == 0
                    && let (Some(size), Some(slot)) = (sizes.get(p), doc.page_sizes.get_mut(key))
                    && *slot != *size
                {
                    *slot = *size;
                    resized.push(key);
                }
            }
        }
        self.form.update_layout(&self.editor.form_fields());
        self.refresh_pages(None);
        if !resized.is_empty() {
            self.go_to_page(self.current_page);
        }
        for key in resized {
            self.textures.remove(&key);
        }
    }

    /// Marks every cached page and thumbnail for re-rendering after dark pages
    /// was toggled.
    pub fn invalidate_for_dark_pages(&mut self, dark: bool) {
        if self.dark_rendered == dark {
            return;
        }
        self.dark_rendered = dark;
        for key in 0..self.sources.len() {
            if let Some(t) = self.textures.get_mut(&key) {
                t.scale = -1.0;
            }
            self.failed.remove(&key);
            self.sidebar.invalidate(key);
        }
        self.last_want = (Vec::new(), 0.0);
    }

    pub fn handle_crop_action(&mut self, action: crop::Action, pool: &Pool) {
        let base_pages: Vec<usize> = (0..self.base_count).collect();
        let result = match action {
            crop::Action::Page { page, rect } => self.editor.crop(&[page], Some(rect)),
            crop::Action::All { rect } => self.editor.crop(&base_pages, Some(rect)),
            crop::Action::Pages { positions, rect } => {
                let pages: Vec<usize> = positions
                    .iter()
                    .filter_map(|&pos| self.order.get(pos).and_then(|&key| self.sources.get(key)))
                    .filter(|(d, _)| *d == 0)
                    .map(|&(_, p)| p)
                    .collect();
                if pages.is_empty() {
                    self.error = Some("Those pages come from inserted files and can't be cropped yet.".into());
                    return;
                }
                self.editor.crop(&pages, Some(rect))
            }
            crop::Action::ResetPage { page } => self.editor.crop(&[page], None),
            crop::Action::ResetAll => self.editor.crop(&base_pages, None),
            crop::Action::Done => {
                self.crop_mode = false;
                return;
            }
        };
        match result {
            Ok(before) => {
                self.record(Undo::Text(before));
                self.content_changed(pool);
            }
            Err(e) => self.error = Some(format!("Could not crop: {e}")),
        }
    }

    pub fn set_crop_mode(&mut self, on: bool, signing: &mut signature::Signing, pool: &Pool) {
        if on {
            self.rotate_mode = false;
            self.close_comment(pool);
            self.comments.placing = false;
            self.set_edit_mode(false, signing, pool);
            self.redact_mode = false;
            self.form_mode = false;
            signing.cancel();
        }
        self.crop_mode = on;
        self.crop.clear();
        self.selection = None;
    }

    pub fn set_rotate_mode(&mut self, on: bool, signing: &mut signature::Signing, pool: &Pool) {
        if on {
            self.close_comment(pool);
            self.comments.placing = false;
            self.set_edit_mode(false, signing, pool);
            self.set_crop_mode(false, signing, pool);
            self.redact_mode = false;
            self.form_mode = false;
            signing.cancel();
        }
        self.rotate_mode = on;
    }

    pub fn rotate_pages(&mut self, positions: &[usize], degrees: i32, pool: &Pool) {
        let pages: Vec<usize> = positions
            .iter()
            .filter_map(|&pos| self.order.get(pos).and_then(|&key| self.sources.get(key)))
            .filter(|(d, _)| *d == 0)
            .map(|&(_, p)| p)
            .collect();
        if pages.is_empty() {
            self.error = Some("Pages inserted from other files can't be rotated until the file is saved.".into());
            return;
        }
        match self.editor.rotate(&pages, degrees) {
            Ok(before) => {
                self.record(Undo::Text(before));
                self.content_changed(pool);
            }
            Err(e) => self.error = Some(format!("Could not rotate: {e}")),
        }
    }

    fn base_pages_for(&self, positions: &[usize]) -> Vec<usize> {
        positions
            .iter()
            .filter_map(|&pos| self.order.get(pos).and_then(|&key| self.sources.get(key)))
            .filter(|(d, _)| *d == 0)
            .map(|&(_, p)| p)
            .collect()
    }

    pub fn apply_watermark(&mut self, positions: &[usize], wm: &k_pdf::edit::Watermark, pool: &Pool) {
        let pages = self.base_pages_for(positions);
        if pages.is_empty() {
            self.error = Some("Save the file first to stamp pages inserted from other documents.".into());
            return;
        }
        match self.editor.watermark(&pages, wm) {
            Ok(before) => {
                self.record(Undo::Text(before));
                self.content_changed(pool);
            }
            Err(e) => self.error = Some(format!("Could not add watermark: {e}")),
        }
    }

    pub fn apply_header_footer(&mut self, positions: &[usize], hf: &k_pdf::edit::HeaderFooter, pool: &Pool) {
        let pages = self.base_pages_for(positions);
        if pages.is_empty() {
            self.error = Some("Save the file first to stamp pages inserted from other documents.".into());
            return;
        }
        let total = self.order.len().max(1);
        match self.editor.header_footer(&pages, hf, total) {
            Ok(before) => {
                self.record(Undo::Text(before));
                self.content_changed(pool);
            }
            Err(e) => self.error = Some(format!("Could not add header/footer: {e}")),
        }
    }

    pub fn apply_page_numbers(&mut self, positions: &[usize], pn: &k_pdf::edit::PageNumbers, pool: &Pool) {
        let pages = self.base_pages_for(positions);
        if pages.is_empty() {
            self.error = Some("Save the file first to number pages inserted from other documents.".into());
            return;
        }
        let total = self.order.len().max(1);
        match self.editor.page_numbers(&pages, pn, total) {
            Ok(before) => {
                self.record(Undo::Text(before));
                self.content_changed(pool);
            }
            Err(e) => self.error = Some(format!("Could not add page numbers: {e}")),
        }
    }

    pub fn set_redact_mode(&mut self, on: bool, signing: &mut signature::Signing, pool: &Pool) {
        if on {
            self.rotate_mode = false;
            self.close_comment(pool);
            self.comments.placing = false;
            self.mark_selection_for_redaction();
            self.set_edit_mode(false, signing, pool);
            self.crop_mode = false;
            self.crop.clear();
            self.form_mode = false;
            signing.cancel();
        }
        self.redact_mode = on;
        self.selection = None;
    }

    fn mark_selection_for_redaction(&mut self) {
        let Some(sel) = self.selection.filter(|s| !s.is_empty()) else { return };
        let mut marks = Vec::new();
        let mut marked_pages = HashSet::new();
        let mut skipped_inserted = false;
        for key in sel.pages(&self.order) {
            let Some(&(0, page)) = self.sources.get(key) else {
                skipped_inserted = true;
                continue;
            };
            let Some(chars) = self.chars.get(&key) else { continue };
            let Some(range) = sel.range_on(key, chars.len(), &self.order) else { continue };
            for rect in selection::highlight_rects(chars, range) {
                marks.push(redact::Mark { page, rect: rect.expand(0.5) });
                marked_pages.insert(page);
            }
        }
        if marks.is_empty() {
            if skipped_inserted {
                self.redact.message = Some("pages inserted from other files can't be redacted until the file is saved".into());
            }
            return;
        }
        let lines = marks.len();
        let page_count = marked_pages.len();
        let new = self.redact.add(marks);
        self.redact.message = Some(match (lines, new, page_count) {
            (0, _, _) => return,
            (_, 0, _) => "the selected text was already marked".into(),
            (1, _, _) => "marked the selected text — Apply redacts it".into(),
            (n, _, p) if p > 1 => format!("marked the selected text ({n} lines across {p} pages) — Apply redacts it"),
            (n, _, _) => format!("marked the selected text ({n} lines) — Apply redacts it"),
        });
    }

    pub fn handle_redact_action(&mut self, action: redact::Action, pool: &Pool) {
        match action {
            redact::Action::Apply => {
                let marks: Vec<(usize, [f32; 4])> = self
                    .redact
                    .marks
                    .iter()
                    .map(|m| (m.page, [m.rect.left(), m.rect.top(), m.rect.right(), m.rect.bottom()]))
                    .collect();
                match self.editor.redact(&marks) {
                    Ok((before, done)) => {
                        self.record(Undo::Text(before));
                        self.content_changed(pool);
                        self.redact.marks.clear();
                        self.redact.message = Some(redaction_summary(&done));
                    }
                    Err(e) => self.error = Some(format!("Could not redact: {e}")),
                }
            }
            redact::Action::Find(words) => {
                let found = self.editor.find_text(&words);
                let pages: HashSet<usize> = found.iter().map(|&(p, _)| p).collect();
                let new = self.redact.add(found.iter().map(|&(page, [l, t, r, b])| redact::Mark {
                    page,
                    rect: Rect::from_min_max(Pos2::new(l, t), Pos2::new(r, b)).expand(0.5),
                }));
                self.redact.message = Some(match (found.len(), new) {
                    (0, _) => format!("\"{words}\" wasn't found"),
                    (n, 0) => format!("all {n} places were already marked"),
                    (n, _) => format!(
                        "marked {n} {} on {} {}",
                        if n == 1 { "place" } else { "places" },
                        pages.len(),
                        if pages.len() == 1 { "page" } else { "pages" }
                    ),
                });
                if let Some(&(page, _)) = found.first()
                    && let Some(key) = self.sources.iter().position(|&s| s == (0, page))
                {
                    self.go_to_page(self.position_of(key));
                }
            }
            redact::Action::Done => self.redact_mode = false,
        }
    }

    pub fn set_form_mode(&mut self, on: bool, signing: &mut signature::Signing, pool: &Pool) {
        if on {
            self.close_comment(pool);
            self.comments.placing = false;
            self.set_edit_mode(false, signing, pool);
            self.set_crop_mode(false, signing, pool);
            self.rotate_mode = false;
            self.redact_mode = false;
            signing.cancel();
        } else {
            self.designer.clear();
        }
        self.form_mode = on;
        self.selection = None;
    }

    pub fn handle_form_action(&mut self, action: fields::Action, signing: &mut signature::Signing, pool: &Pool) {
        self.designer.message = None;
        let (page, result) = match action {
            fields::Action::Add { page, rect, kind, multiline } => match self.editor.add_field(page, rect, kind, multiline) {
                Ok((before, id)) => {
                    self.designer.select(id, id);
                    (page, Ok(before))
                }
                Err(e) => (page, Err(e)),
            },
            fields::Action::Move { page, widget, rect } => (page, self.editor.move_field(widget, rect)),
            fields::Action::Update { page, id, spec } => (page, self.editor.update_field(id, &spec)),
            fields::Action::Delete { page, id } => (page, self.editor.delete_field(id)),
            fields::Action::Done => {
                self.set_form_mode(false, signing, pool);
                return;
            }
        };
        match result {
            Ok(before) => {
                self.record(Undo::Text(before));
                self.form.update_layout(&self.editor.form_fields());
                self.annotations_changed(page, pool);
            }
            Err(e) => self.designer.message = Some(format!("Could not change the form: {e}.")),
        }
    }

    pub fn handle_editor_event(&mut self, event: editor::Event, pool: &Pool) {
        match event {
            editor::Event::Applied { page, before } => {
                self.record(Undo::Text(before));
                pool.set_overlay(Arc::new(self.editor.changes().clone()));
                self.refresh_pages(Some(page));
            }
            editor::Event::Failed(e) => self.error = Some(format!("Could not change the text: {e}")),
        }
    }

    pub fn set_edit_mode(&mut self, on: bool, signing: &mut signature::Signing, pool: &Pool) {
        if !on && let Some(event) = self.editor.commit() {
            self.handle_editor_event(event, pool);
        }
        if on {
            self.close_comment(pool);
            self.comments.placing = false;
            self.crop_mode = false;
            self.crop.clear();
            self.redact_mode = false;
            self.form_mode = false;
            signing.cancel();
            self.rotate_mode = false;
        }
        self.edit_mode = on;
        self.selection = None;
    }

    pub fn set_placing_note(&mut self, on: bool, signing: &mut signature::Signing, pool: &Pool) {
        if on {
            self.rotate_mode = false;
            self.close_comment(pool);
            self.set_edit_mode(false, signing, pool);
            self.set_crop_mode(false, signing, pool);
            self.redact_mode = false;
            self.form_mode = false;
            signing.cancel();
        }
        self.comments.placing = on;
    }

    pub fn annotations_changed(&mut self, page: usize, pool: &Pool) {
        self.comments.invalidate();
        pool.set_overlay(Arc::new(self.editor.changes().clone()));
        self.refresh_pages(Some(page));
    }

    pub fn highlight_selection(&mut self, color: [u8; 3], comment: bool, pool: &Pool) {
        let Some(sel) = self.selection.filter(|s| !s.is_empty()) else { return };
        let mut page_areas: Vec<(usize, Vec<[f32; 4]>)> = Vec::new();
        let mut skipped_inserted = false;
        for key in sel.pages(&self.order) {
            let Some(&(0, page)) = self.sources.get(key) else {
                skipped_inserted = true;
                continue;
            };
            let Some(chars) = self.chars.get(&key) else { continue };
            let Some(range) = sel.range_on(key, chars.len(), &self.order) else { continue };
            let areas: Vec<[f32; 4]> = selection::highlight_rects(chars, range)
                .iter()
                .map(|r| [r.left(), r.top(), r.right(), r.bottom()])
                .collect();
            if !areas.is_empty() {
                page_areas.push((page, areas));
            }
        }
        if page_areas.is_empty() {
            if skipped_inserted {
                self.error = Some("Pages inserted from other files can't be highlighted yet.".into());
            }
            return;
        }
        if comment && page_areas.len() == 1 {
            let (page, areas) = &page_areas[0];
            let existing = self
                .comments
                .on_page(&self.editor, *page)
                .iter()
                .rev()
                .find(|c| {
                    c.kind == k_pdf::edit::annotate::CommentKind::Highlight
                        && areas.iter().all(|&[l, t, r, b]| {
                            let (x, y) = ((l + r) / 2.0, (t + b) / 2.0);
                            c.areas.iter().any(|a| x >= a[0] - 1.0 && x <= a[2] + 1.0 && y >= a[1] - 1.0 && y <= a[3] + 1.0)
                        })
                })
                .cloned();
            if let Some(c) = existing {
                self.selection = None;
                self.copy_pending = false;
                self.close_comment(pool);
                let before = self.editor.changes().clone();
                self.comments.start(&c, before, false, true);
                return;
            }
        }
        let author = comments::author();
        let added = self.editor.annotate(|doc, changes| {
            let mut first = None;
            for (page, areas) in &page_areas {
                let id = k_pdf::edit::annotate::add_highlight(doc, *page, areas, color, "", &author, changes)?;
                if first.is_none() {
                    first = Some((*page, id));
                }
            }
            Ok(first.expect("page_areas is non-empty"))
        });
        match added {
            Ok((before, (first_page, first_id))) => {
                self.comments.color = color;
                self.comments.invalidate();
                pool.set_overlay(Arc::new(self.editor.changes().clone()));
                for &(page, _) in &page_areas {
                    self.refresh_pages(Some(page));
                }
                self.selection = None;
                self.copy_pending = false;
                match self.comments.find(&self.editor, first_page, first_id).filter(|_| comment) {
                    Some(c) => self.comments.start(&c, before, true, true),
                    None => self.record(Undo::Text(before)),
                }
            }
            Err(e) => self.error = Some(format!("Could not highlight: {e}")),
        }
    }

    pub fn place_note(&mut self, page: usize, at: Pos2, pool: &Pool) {
        self.comments.placing = false;
        let author = comments::author();
        let color = k_pdf::edit::annotate::HIGHLIGHT_YELLOW;
        let added = self.editor.annotate(|doc, changes| {
            k_pdf::edit::annotate::add_note(doc, page, [at.x - 3.0, at.y - 3.0], color, "", &author, changes)
        });
        match added {
            Ok((before, id)) => {
                self.annotations_changed(page, pool);
                if let Some(c) = self.comments.find(&self.editor, page, id) {
                    self.comments.start(&c, before, true, true);
                } else {
                    self.record(Undo::Text(before));
                }
            }
            Err(e) => self.error = Some(format!("Could not add the note: {e}")),
        }
    }

    pub fn open_comment(&mut self, c: &k_pdf::edit::annotate::Comment, focus: bool, pool: &Pool) {
        if self.comments.open.as_ref().is_some_and(|o| o.id == c.id) {
            return;
        }
        self.close_comment(pool);
        let before = self.editor.changes().clone();
        self.comments.start(c, before, false, focus);
    }

    pub fn close_comment(&mut self, pool: &Pool) {
        let Some(mut open) = self.comments.open.take() else { return };
        let trimmed = open.text.trim_end().to_string();
        if trimmed != open.text {
            open.text = trimmed;
            self.set_comment_text(&open);
        }
        let note = self.comments.find(&self.editor, open.page, open.id).map(|c| c.kind);
        if open.created && open.text.is_empty() && note == Some(k_pdf::edit::annotate::CommentKind::Note) {
            self.editor.restore(open.before);
            self.annotations_changed(open.page, pool);
            return;
        }
        if open.created || open.changed() {
            self.record(Undo::Text(open.before));
            pool.set_overlay(Arc::new(self.editor.changes().clone()));
        }
    }

    fn delete_open_comment(&mut self, pool: &Pool) {
        let Some(open) = self.comments.open.take() else { return };
        if open.created {
            self.editor.restore(open.before);
        } else {
            let (page, id) = (open.page, open.id);
            match self.editor.annotate(|doc, changes| k_pdf::edit::annotate::delete_comment(doc, page, id, changes)) {
                Ok(_) => self.record(Undo::Text(open.before)),
                Err(e) => self.error = Some(format!("Could not delete the comment: {e}")),
            }
        }
        self.annotations_changed(open.page, pool);
    }

    fn set_comment_text(&mut self, open: &comments::Open) {
        let (id, text) = (open.id, open.text.clone());
        match self.editor.annotate(|doc, changes| k_pdf::edit::annotate::set_comment_text(doc, id, &text, changes)) {
            Ok(_) => self.comments.update_text(id, &text),
            Err(e) => self.error = Some(format!("Could not change the comment: {e}")),
        }
    }

    pub fn comment_rows(&mut self, pool: &Pool) -> Vec<sidebar::CommentRow> {
        let all = self.comments.all(&self.editor);
        let mut rows = Vec::with_capacity(all.len());
        let shown: HashSet<usize> = self.order.iter().copied().collect();
        for c in all.iter().filter(|c| shown.contains(&c.page)) {
            let chars = self.chars.get(&c.page).cloned();
            let excerpt = self.comments.excerpt(c, chars.as_deref().map(|v| v.as_slice()));
            if excerpt.is_none() && c.kind == k_pdf::edit::annotate::CommentKind::Highlight {
                self.request_chars(c.page, pool);
            }
            let mut by = c.author.clone();
            if let Some(d) = &c.modified {
                if !by.is_empty() {
                    by += " · ";
                }
                by += &comments::short_date(d);
            }
            rows.push(sidebar::CommentRow {
                id: c.id,
                page: c.page,
                position: self.position_of(c.page),
                color: comments::color32(c.color),
                kind: comments::kind_name(&c.kind),
                excerpt,
                text: c.text.clone(),
                by,
            });
        }
        rows.sort_by_key(|r| r.position);
        rows
    }

    pub fn comment_overlays(&mut self, ctx: &egui::Context, anchors: &CommentAnchors, pool: &Pool) -> Option<read_aloud::StartTarget> {
        let view = self.view_rect;
        if let Some(open) = &self.comments.open {
            let (page, id) = (open.page, open.id);
            let Some(comment) = self.comments.find(&self.editor, page, id) else {
                self.comments.open = None;
                return None;
            };
            let mut open = self.comments.open.take().expect("checked above");
            let action = comments::popup(ctx, &mut open, &comment, anchors.open, view);
            self.comments.open = Some(open);
            match action {
                comments::PopupAction::None => {}
                comments::PopupAction::Edited => {
                    let open = self.comments.open.take().expect("still open");
                    self.set_comment_text(&open);
                    self.comments.open = Some(open);
                }
                comments::PopupAction::Close => self.close_comment(pool),
                comments::PopupAction::Delete => self.delete_open_comment(pool),
            }
        } else if let Some(anchor) = anchors.selection
            && let Some(action) = comments::selection_bar(ctx, anchor, view, self.comments.color)
        {
            match action {
                comments::BarAction::Highlight(color) => self.highlight_selection(color, false, pool),
                comments::BarAction::Comment => self.highlight_selection(self.comments.color, true, pool),
                comments::BarAction::ReadFromHere => {
                    if let Some((pos, offset)) = self.selection_start() {
                        return Some(read_aloud::StartTarget::Char(pos, offset));
                    }
                    return Some(read_aloud::StartTarget::Page(self.current_page));
                }
            }
        }
        None
    }

    /// Returns `(page_pos, char_offset)` for the start of any active selection.
    pub fn selection_start(&self) -> Option<(usize, usize)> {
        let sel = self.selection?;
        if sel.is_empty() {
            return None;
        }
        let (start, _, start_pos, _) = sel.ordered(&self.order)?;
        Some((start_pos, start.offset))
    }

    /// Smoothly scrolls the view so `rect` (display points) on `position` (0-based)
    /// is comfortably visible.
    pub fn scroll_to_rect(&mut self, position: usize, r: [f32; 4]) {
        if position >= self.order.len() {
            return;
        }
        let (tops, _) = self.layout();
        let offset = self.pending_offset.unwrap_or(self.last_offset);
        let (top, bottom) = (tops[position] + r[1] * self.zoom, tops[position] + r[3] * self.zoom);
        let visible = top >= offset.y + 8.0 && bottom <= offset.y + self.viewport_size.y - 110.0;
        if !visible {
            let spot = r[1] - (self.viewport_size.y / 3.0 - 2.0 * MARGIN) / self.zoom;
            self.go_to(position, Some(spot));
        }
    }

    /// Builds a snapshot of this tab's pages and cached text for Read Aloud planning.
    pub fn read_aloud_source(&self) -> Option<read_aloud::PlanSource> {
        let doc = self.doc.as_ref()?;
        let mut files = vec![doc.path.clone()];
        files.extend(self.added.iter().cloned());
        let page_sizes: Vec<(f32, f32)> = doc.page_sizes.iter().map(|s| (s.x, s.y)).collect();
        let cached_chars = self
            .chars
            .iter()
            .map(|(&k, v)| (k, v.clone()))
            .collect();
        Some(read_aloud::PlanSource {
            tab_id: self.id,
            files,
            order: self.order.clone(),
            sources: self.sources.clone(),
            page_sizes,
            cached_chars,
        })
    }

    pub fn save(&mut self, ctx: &egui::Context, target: PathBuf, after: After, pool: &Pool) {
        self.close_comment(pool);
        let Some(doc) = &self.doc else { return };
        if self.saving.is_some() {
            return;
        }
        let mut files = vec![doc.path.clone()];
        files.extend(self.added.iter().cloned());
        let pages: Vec<(usize, usize)> = self.order.iter().map(|&key| self.sources[key]).collect();
        let form_edits = self.form.edits();
        let text_changes = self.editor.changes().clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let dest = target.clone();
        std::thread::spawn(move || {
            let _ = tx.send(save_pages(&files, &pages, &form_edits, &text_changes, &dest));
            ctx.request_repaint();
        });
        self.error = None;
        self.saving = Some(Saving { target, result: rx, after });
    }

    pub fn open_print_dialog(&mut self, ctx: &egui::Context, pool: &Pool) {
        if self.doc.is_none() {
            return;
        }
        self.close_comment(pool);
        self.print.open(ctx);
    }

    pub fn start_print(&mut self, ctx: &egui::Context, job: print::Job) {
        let Some(doc) = &self.doc else { return };
        let mut files = vec![doc.path.clone()];
        files.extend(self.added.iter().cloned());
        let pages: Vec<(usize, usize)> = job.positions.iter().map(|&pos| self.sources[self.order[pos]]).collect();
        let form_edits = self.form.edits();
        let text_changes = self.editor.changes().clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = print_job(&files, &pages, &form_edits, &text_changes, &job);
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.printing = Some(rx);
    }

    pub fn poll_print(&mut self) {
        let Some(rx) = &self.printing else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.printing = None;
        self.print.state = print::State::Done(result);
    }

    pub fn compress_to(&mut self, ctx: &egui::Context, target: PathBuf, options: k_pdf::compress::CompressOptions) {
        let Some(doc) = &self.doc else { return };
        let mut files = vec![doc.path.clone()];
        files.extend(self.added.iter().cloned());
        let pages: Vec<(usize, usize)> = self.order.iter().map(|&key| self.sources[key]).collect();
        let form_edits = self.form.edits();
        let text_changes = self.editor.changes().clone();
        let before = std::fs::metadata(&doc.path).map(|m| m.len()).unwrap_or(0);
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let dest = target.clone();
        std::thread::spawn(move || {
            let run = || -> Result<(u64, k_pdf::compress::CompressReport), String> {
                let mut current = Vec::new();
                build_pdf(&files, &pages, &form_edits, &text_changes, false, &mut current)?;
                let doc = password::from_bytes(current, &files[0]).map_err(|e| e.to_string())?;
                let mut report = None;
                write_atomically(&dest, |out| {
                    report = Some(k_pdf::compress::compress(&doc, &options, out).map_err(|e| e.to_string())?);
                    Ok(())
                })?;
                Ok((before, report.expect("set when writing succeeded")))
            };
            let _ = tx.send(run());
            ctx.request_repaint();
        });
        self.error = None;
        self.compress.state = compress::State::Working(target);
        self.compressing = Some(rx);
    }

    pub fn poll_compress(&mut self, pool: &Pool, is_active: bool, dark_pages: bool) {
        let Some(rx) = &self.compressing else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.compressing = None;
        let compress::State::Working(target) = std::mem::replace(&mut self.compress.state, compress::State::Closed) else {
            return;
        };
        match result {
            Ok((before, report)) => {
                let brotli = self.compress.brotli_chosen();
                let same = self.doc.as_ref().is_some_and(|d| {
                    std::fs::canonicalize(&d.path).ok() == std::fs::canonicalize(&target).ok()
                });
                if same {
                    self.undo.clear();
                    self.redo.clear();
                    self.mark_unchanged();
                    self.start_page = Some(self.current_page);
                    if is_active {
                        self.load(target.clone(), pool, dark_pages);
                    } else {
                        self.close_document();
                        self.start_page = Some(self.current_page);
                        self.pending_path = Some(canonicalize_path(target.clone()));
                    }
                }
                self.compress.state = compress::State::Done { target, before, report, brotli };
            }
            Err(e) => self.error = Some(format!("Could not compress: {e}")),
        }
    }

    /// Processes worker replies for this (active) tab. Returns any password
    /// events so the viewer can show or clear the password dialog.
    pub fn handle_replies(
        &mut self,
        ctx: &egui::Context,
        pool: &Pool,
        dark_pages: bool,
        frame: u64,
        signing: &mut signature::Signing,
    ) -> Vec<PasswordEvent> {
        let mut pw_events = Vec::new();
        for reply in pool.poll() {
            match reply {
                Reply::Opened(mut info) => {
                    pw_events.push(PasswordEvent::Resolved(info.path.clone()));
                    let page_count = info.page_sizes.len();
                    self.form = form::Form::new(std::mem::take(&mut info.fields));
                    let outline = std::mem::take(&mut info.outline);
                    let view = self.doc.as_ref().filter(|d| d.path == info.path).map(|_| self.sidebar.view());
                    self.doc = Some(*info);
                    self.loading = None;
                    self.dark_rendered = dark_pages;
                    self.textures.clear();
                    self.failed.clear();
                    self.chars.clear();
                    self.chars_requested.clear();
                    self.ocr_text.clear();
                    self.ocr_requested.clear();
                    self.search.dirty = self.search.open;
                    self.search.clear_results();
                    self.links.clear();
                    self.sidebar.clear();
                    self.sidebar.set_outline(outline, page_count, view);
                    self.comments.reset();
                    self.back.clear();
                    self.order = (0..page_count).collect();
                    self.sources = (0..page_count).map(|p| (0, p)).collect();
                    self.added.clear();
                    self.inserting.clear();
                    self.base_count = page_count;
                    self.undo.clear();
                    self.redo.clear();
                    self.selection = None;
                    self.last_want = (Vec::new(), 0.0);
                    self.current_page = 0;
                    self.page_input = "1".into();
                    self.pending_offset = Some(Vec2::ZERO);
                    self.fit = Fit::Width;
                    self.jump = self.start_page.take().map(|p| (p, self.start_spot.take()));
                    if let Some(Startup::Form) = self.startup.take() {
                        self.set_form_mode(true, signing, pool);
                    }
                }
                Reply::NeedsPassword(path) => {
                    self.loading = None;
                    pw_events.push(PasswordEvent::Needs { path, purpose: password::Purpose::Open });
                }
                Reply::OpenFailed(path, e) => {
                    self.loading = None;
                    self.startup = None;
                    self.error = Some(format!("Could not open {}: {e}", path.display()));
                }
                Reply::Page { dark, .. } | Reply::Thumb { dark, .. } if dark != dark_pages => {}
                Reply::Page { page, scale, image, .. } => {
                    let bytes = image.width() * image.height() * 4;
                    let texture = ctx.load_texture(format!("tab-{}-page-{page}", self.id), image, egui::TextureOptions::LINEAR);
                    self.textures.insert(page, PageTexture { texture, scale, bytes, last_used: frame });
                    if let Some(&(0, p)) = self.sources.get(page) {
                        self.editor.page_rendered(p);
                    }
                    self.failed.remove(&page);
                }
                Reply::Thumb { page, image, .. } => self.sidebar.insert(ctx, page, image),
                Reply::Added { path, first, page_sizes } => {
                    pw_events.push(PasswordEvent::Resolved(path.clone()));
                    self.added.push(path.clone());
                    let d = self.added.len();
                    let position = self.take_insert_position(&path);
                    let replaced = self.replacing.iter().position(|(p, _)| *p == path).map(|i| self.replacing.remove(i).1);
                    if let Some(doc) = &mut self.doc
                        && first == doc.page_sizes.len()
                    {
                        let n = page_sizes.len();
                        if let Some(old) = replaced {
                            doc.page_sizes.extend(page_sizes);
                            self.sources.extend((0..n).map(|p| (d, p)));
                            self.record(Undo::Order(self.order.clone()));
                            for (i, key) in old.iter().enumerate().take(n) {
                                if let Some(pos) = self.order.iter().position(|k| k == key) {
                                    self.order[pos] = first + i;
                                }
                            }
                            if self.search.query.is_some() {
                                self.search.dirty = true;
                            }
                            self.back.clear();
                            continue;
                        }
                        doc.page_sizes.extend(page_sizes);
                        self.sources.extend((0..n).map(|p| (d, p)));
                        if self.search.query.is_some() {
                            self.search.dirty = true;
                        }
                        if let Some(pos) = position
                            && n > 0
                        {
                            self.record(Undo::Order(self.order.clone()));
                            let pos = pos.min(self.order.len());
                            self.order.splice(pos..pos, first..first + n);
                            self.back.clear();
                            self.go_to_page(pos);
                        }
                    }
                }
                Reply::AddFailed(path, e, needs_password) => {
                    self.added.push(path.clone());
                    let position = self.take_insert_position(&path);
                    self.replacing.retain(|(p, _)| *p != path);
                    if needs_password {
                        let at = position.unwrap_or(self.order.len());
                        pw_events.push(PasswordEvent::Needs { path, purpose: password::Purpose::Insert(at) });
                    } else {
                        self.error = Some(format!("Could not insert {}: {e}", path.display()));
                    }
                }
                Reply::PageFailed { page, error } => {
                    self.failed.insert(page, error);
                }
                Reply::Chars { page, chars, links } => {
                    self.links.insert(page, links);
                    if self.select_all_pending == Some(page) {
                        self.select_all_pending = None;
                        self.selection = Some(Selection::single(page, 0, chars.len()));
                    }
                    let chars = if chars.iter().any(|c| c.rect.is_some()) {
                        chars
                    } else if let Some(read) = self.ocr_text.get(&page).filter(|r| !r.is_empty()) {
                        read.clone()
                    } else {
                        if crate::worker::ocr_available() && self.ocr_requested.insert(page) {
                            pool.want_ocr(page);
                        }
                        chars
                    };
                    self.chars.insert(page, chars);
                    if self.copy_pending && self.all_selected_chars_loaded() {
                        self.copy_pending = false;
                        if let Some(text) = self.selected_text() {
                            ctx.copy_text(text);
                        }
                    }
                }
                Reply::Found { page, id, matches, images } => {
                    if id == self.search.id {
                        self.search.searched += 1;
                        self.search.searched_keys.insert(page);
                        if !matches.is_empty() {
                            self.search.in_text.insert(page, matches);
                        }
                        if images && !self.search.skip_images && crate::worker::ocr_available() {
                            if let Some(read) = self.ocr_text.get(&page).cloned() {
                                self.found_in_images(page, &read);
                            } else {
                                self.search.reading.insert(page);
                                if self.ocr_requested.insert(page) {
                                    pool.want_ocr(page);
                                }
                            }
                        }
                        self.seek_match();
                    }
                }
                Reply::Ocr { page, chars } => {
                    self.ocr_text.insert(page, chars.clone());
                    if self.search.reading.remove(&page) {
                        self.found_in_images(page, &chars);
                        self.seek_match();
                    }
                    if !chars.is_empty()
                        && self.chars.get(&page).is_some_and(|c| !c.iter().any(|c| c.rect.is_some()))
                    {
                        self.chars.insert(page, chars);
                    }
                }
                Reply::OcrFailed { page, error } => {
                    self.search.reading.remove(&page);
                    if self.search.query.is_some() {
                        self.search.ocr_error = Some(error);
                    }
                }
            }
        }
        pw_events
    }

    pub fn page_count(&self) -> usize {
        self.order.len()
    }

    pub fn layout(&self) -> (Vec<f32>, Vec2) {
        let Some(doc) = &self.doc else { return (Vec::new(), Vec2::ZERO) };
        let mut tops = Vec::with_capacity(doc.page_sizes.len());
        let mut y = MARGIN;
        let mut max_w: f32 = 0.0;
        for &page in &self.order {
            let size = doc.page_sizes[page];
            tops.push(y);
            y += size.y * self.zoom + GAP;
            max_w = max_w.max(size.x * self.zoom);
        }
        (tops, Vec2::new(max_w + 2.0 * MARGIN, y - GAP + MARGIN))
    }

    pub fn reading_spot(&self) -> (usize, f32) {
        let (tops, _) = self.layout();
        let y = self.pending_offset.unwrap_or(self.last_offset).y + (self.viewport_size.y / 4.0).max(2.0 * MARGIN);
        let pos = tops.partition_point(|&t| t <= y).saturating_sub(1);
        let within = tops.get(pos).map_or(0.0, |&t| (y - t) / self.zoom);
        (pos, within.max(0.0))
    }

    pub fn remember_position(&self) {
        let Some(doc) = &self.doc else { return };
        if self.images.is_some() || self.untitled.as_ref() == Some(&doc.path) || self.loading.is_some() {
            return;
        }
        let (tops, _) = self.layout();
        if tops.is_empty() {
            return;
        }
        let y = self.pending_offset.unwrap_or(self.last_offset).y + 2.0 * MARGIN;
        let page = tops.partition_point(|&t| t <= y).saturating_sub(1);
        let spot = ((y - tops[page]) / self.zoom).max(0.0);
        positions::set(&doc.path, positions::Position { page, spot });
    }

    pub fn go_to_page(&mut self, page: usize) {
        self.go_to(page, None);
    }

    pub fn go_to(&mut self, page: usize, top: Option<f32>) {
        let count = self.page_count();
        if count == 0 {
            return;
        }
        let page = page.min(count - 1);
        let (tops, _) = self.layout();
        let y = match top {
            Some(t) => tops[page] + t * self.zoom - 2.0 * MARGIN,
            None => tops[page] - MARGIN / 2.0,
        };
        self.pending_offset = Some(Vec2::new(self.last_offset.x, y.max(0.0)));
        self.current_page = page;
        self.page_input = (page + 1).to_string();
    }

    pub fn set_zoom(&mut self, zoom: f32) {
        let anchor = if self.view_rect.is_positive() { self.view_rect.center_top() } else { Pos2::ZERO };
        self.zoom_around(zoom, anchor);
    }

    pub fn zoom_around(&mut self, zoom: f32, anchor: Pos2) {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if (zoom - self.zoom).abs() < 1e-4 {
            return;
        }
        let base = self.pending_offset.unwrap_or(self.last_offset);
        if !self.view_rect.is_positive() {
            self.pending_offset = Some(base * (zoom / self.zoom));
            self.zoom = zoom;
            self.zoomed_at = Some(Instant::now());
            return;
        }
        let at = anchor.clamp(self.view_rect.min, self.view_rect.max) - self.view_rect.min;
        let spot = base + at;
        let view_w = self.view_rect.width();
        let (old_tops, old_content) = self.layout();
        let old_zoom = self.zoom;
        self.zoom = zoom;
        let (tops, content) = self.layout();
        let ratio = zoom / old_zoom;

        let x = content.x.max(view_w) / 2.0 + (spot.x - old_content.x.max(view_w) / 2.0) * ratio;
        let y = match old_tops.partition_point(|&t| t <= spot.y).checked_sub(1) {
            None => spot.y,
            Some(i) => {
                let height = self.doc.as_ref().map_or(0.0, |d| d.page_sizes[self.order[i]].y);
                let within = spot.y - old_tops[i];
                if within <= height * old_zoom {
                    tops[i] + within * ratio
                } else {
                    tops[i] + height * zoom + (within - height * old_zoom)
                }
            }
        };
        self.pending_offset = Some((Vec2::new(x, y) - at).max(Vec2::ZERO));
        self.zoomed_at = Some(Instant::now());
    }

    pub fn apply_fit(&mut self) {
        let Some(doc) = &self.doc else { return };
        let max_w = doc.page_sizes.iter().map(|s| s.x).fold(1.0, f32::max);
        let width_zoom = (self.viewport_size.x - 2.0 * MARGIN - 12.0) / max_w;
        let zoom = match self.fit {
            Fit::None => return,
            Fit::Width => width_zoom,
            Fit::Page => {
                let page = self.order.get(self.current_page).copied().unwrap_or(0);
                let size = doc.page_sizes.get(page).copied().unwrap_or(Vec2::splat(1.0));
                width_zoom.min((self.viewport_size.y - 2.0 * MARGIN) / size.y.max(1.0))
            }
        };
        let page = self.current_page;
        let changed = (zoom.clamp(MIN_ZOOM, MAX_ZOOM) - self.zoom).abs() > 1e-3;
        self.set_zoom(zoom);
        if changed && self.fit == Fit::Page {
            self.go_to_page(page);
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection.filter(|s| !s.is_empty())?;
        let mut parts = Vec::new();
        for page in sel.pages(&self.order) {
            let Some(chars) = self.chars.get(&page) else { continue };
            let Some(range) = sel.range_on(page, chars.len(), &self.order) else { continue };
            let part = selection::selected_text(chars, range);
            if !part.is_empty() {
                parts.push(part);
            }
        }
        (!parts.is_empty()).then(|| parts.join("\n"))
    }

    fn all_selected_chars_loaded(&self) -> bool {
        let Some(sel) = self.selection.filter(|s| !s.is_empty()) else { return true };
        sel.pages(&self.order).iter().all(|p| self.chars.contains_key(p))
    }

    /// Copies the selection across all spanned pages, waiting briefly if any
    /// middle pages' text is still being extracted.
    pub fn copy_selection(&mut self, ctx: &egui::Context, pool: &Pool) {
        let Some(sel) = self.selection.filter(|s| !s.is_empty()) else { return };
        let pages = sel.pages(&self.order);
        let mut missing = false;
        for page in pages {
            if !self.chars.contains_key(&page) {
                self.request_chars(page, pool);
                missing = true;
            }
        }
        if missing {
            self.copy_pending = true;
        } else if let Some(text) = self.selected_text() {
            self.copy_pending = false;
            ctx.copy_text(text);
        }
    }

    pub fn select_all(&mut self, page: usize, pool: &Pool) {
        self.copy_pending = false;
        match self.chars.get(&page) {
            Some(chars) => self.selection = Some(Selection::single(page, 0, chars.len())),
            None => {
                self.select_all_pending = Some(page);
                self.request_chars(page, pool);
            }
        }
    }

    pub fn extend_selection(&mut self, m: Move, pool: &Pool) {
        let page = self
            .selection
            .map_or_else(|| self.order.get(self.current_page).copied().unwrap_or(0), |s| s.focus.page);
        let Some(chars) = self.chars.get(&page) else {
            self.request_chars(page, pool);
            return;
        };
        let mut sel = self.selection.unwrap_or_else(|| Selection::single(page, 0, 0));
        match selection::step_caret(chars, sel.focus.offset, m) {
            CaretStep::Same(offset) => sel.focus.offset = offset,
            CaretStep::PrevPage(x_bits) => {
                let pos = self.position_of(page);
                for prev_pos in (0..pos).rev() {
                    let prev_page = self.order[prev_pos];
                    let Some(prev_chars) = self.chars.get(&prev_page) else {
                        self.request_chars(prev_page, pool);
                        return;
                    };
                    if prev_chars.is_empty() {
                        continue;
                    }
                    sel.focus = Caret { page: prev_page, offset: selection::land_on_page(prev_chars, false, x_bits) };
                    self.ensure_position_visible(prev_pos);
                    break;
                }
            }
            CaretStep::NextPage(x_bits) => {
                let pos = self.position_of(page);
                for next_pos in (pos + 1)..self.order.len() {
                    let next_page = self.order[next_pos];
                    let Some(next_chars) = self.chars.get(&next_page) else {
                        self.request_chars(next_page, pool);
                        return;
                    };
                    if next_chars.is_empty() {
                        continue;
                    }
                    sel.focus = Caret { page: next_page, offset: selection::land_on_page(next_chars, true, x_bits) };
                    self.ensure_position_visible(next_pos);
                    break;
                }
            }
        }
        self.copy_pending = false;
        self.selection = Some(sel);
    }

    /// Scrolls gently to bring page at `pos` into view when keyboard selection
    /// crosses a page boundary.
    fn ensure_position_visible(&mut self, pos: usize) {
        let Some(doc) = &self.doc else { return };
        let (tops, _) = self.layout();
        let Some(&top) = tops.get(pos) else { return };
        let height = doc.page_sizes[self.order[pos]].y * self.zoom;
        let offset = self.pending_offset.unwrap_or(self.last_offset);
        if top + height < offset.y + MARGIN || top > offset.y + self.viewport_size.y - MARGIN {
            self.go_to_page(pos);
        }
    }

    pub fn follow_link(&mut self, ctx: &egui::Context, target: &LinkTarget) {
        match target {
            LinkTarget::Uri(uri) => {
                if let Some(url) = links::openable_url(uri) {
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                }
            }
            LinkTarget::Page { page, top } => {
                self.back.push(self.pending_offset.unwrap_or(self.last_offset));
                if self.back.len() > 100 {
                    self.back.remove(0);
                }
                self.go_to(self.position_of(*page), *top);
            }
        }
    }

    pub fn go_back(&mut self) {
        if let Some(offset) = self.back.pop() {
            self.pending_offset = Some(offset);
        }
    }

    pub fn start_search(&mut self, pool: &Pool) {
        self.search.dirty = false;
        self.search.id += 1;
        self.search.clear_results();
        let query = k_pdf::search::Query::new(&self.search.text, self.search.match_case, self.search.whole_words);
        self.search.query = query.clone();
        self.search.seek_from = Some(self.current_page);
        let near: HashSet<usize> =
            self.order.iter().copied().skip(self.current_page.saturating_sub(1)).take(4).collect();
        pool.cancel_ocr(&near);
        let ocr_text = &self.ocr_text;
        self.ocr_requested.retain(|k| near.contains(k) || ocr_text.contains_key(k));
        for &k in &near {
            if self.ocr_requested.contains(&k) && !self.ocr_text.contains_key(&k) {
                pool.want_ocr(k);
            }
        }
        let n = self.order.len();
        let keys: Vec<usize> = (0..n).map(|i| self.order[(self.current_page + i) % n.max(1)]).collect();
        self.search.total = if query.is_some() { keys.len() } else { 0 };
        pool.search(self.search.id, query, &keys);
    }

    pub fn close_search(&mut self, pool: &Pool) {
        self.search.open = false;
        self.search.query = None;
        self.search.clear_results();
        self.search.id += 1;
        pool.search(self.search.id, None, &[]);
        let near: HashSet<usize> =
            self.order.iter().copied().skip(self.current_page.saturating_sub(1)).take(4).collect();
        pool.cancel_ocr(&near);
        let ocr_text = &self.ocr_text;
        self.ocr_requested.retain(|k| near.contains(k) || ocr_text.contains_key(k));
    }

    fn found_in_images(&mut self, page: usize, read: &[k_pdf::TextChar]) {
        if let Some(query) = &self.search.query {
            let found = query.find_approximately(read);
            if !found.is_empty() {
                self.search.in_images.insert(page, found);
            }
        }
    }

    fn seek_match(&mut self) {
        let Some(from) = self.search.seek_from else { return };
        if let Some(found) = self.search.step(&self.order, true, from) {
            let target = self.order.iter().position(|&k| k == found.0).unwrap_or(from);
            let n = self.order.len().max(1);
            let span = (target + n - from) % n;
            if !(0..=span).all(|i| self.search.searched_keys.contains(&self.order[(from + i) % n])) {
                return;
            }
            self.search.seek_from = None;
            self.search.current = Some(found);
            self.show_match(found);
        }
    }

    pub fn step_match(&mut self, forward: bool) {
        if !self.search.open {
            self.search.show();
            return;
        }
        if let Some(found) = self.search.step(&self.order, forward, self.current_page) {
            self.search.seek_from = None;
            self.search.current = Some(found);
            self.show_match(found);
        }
    }

    fn show_match(&mut self, (key, index): (usize, usize)) {
        let Some(&(m, _)) = self.search.on_page(key).get(index) else { return };
        let Some(r) = m.rects.first().copied() else { return };
        let Some(position) = self.order.iter().position(|&k| k == key) else { return };
        let (tops, _) = self.layout();
        let offset = self.pending_offset.unwrap_or(self.last_offset);
        let (top, bottom) = (tops[position] + r[1] * self.zoom, tops[position] + r[3] * self.zoom);
        let visible = top >= offset.y + 8.0 && bottom <= offset.y + self.viewport_size.y - 70.0;
        if !visible {
            let spot = r[1] - (self.viewport_size.y / 3.0 - 2.0 * MARGIN) / self.zoom;
            self.go_to(position, Some(spot));
        }
    }

    pub fn request_chars(&mut self, page: usize, pool: &Pool) {
        if !self.chars.contains_key(&page) && self.chars_requested.insert(page) {
            pool.want_chars(page);
        }
    }

    pub fn page_pill(&mut self, ctx: &egui::Context) {
        let view = self.view_rect;
        if !view.is_positive() || view.width() < 260.0 {
            return;
        }
        egui::Area::new(egui::Id::new("page-pill"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(view.center().x, view.bottom() - 14.0))
            .pivot(egui::Align2::CENTER_BOTTOM)
            .show(ctx, |ui| {
                theme::floating_frame(ui).inner_margin(egui::Margin::symmetric(6, 4)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        self.page_controls(ui);
                        divider(ui);
                        self.zoom_controls(ui);
                    });
                });
            });
    }

    fn page_controls(&mut self, ui: &mut egui::Ui) {
        let count = self.page_count();
        if icons::button(ui, Icon::Left, None, false, self.current_page > 0).on_hover_text("Previous page").clicked() {
            self.go_to_page(self.current_page - 1);
        }
        let input = ui.add(
            egui::TextEdit::singleline(&mut self.page_input)
                .desired_width(34.0)
                .horizontal_align(egui::Align::Center)
                .margin(egui::Margin::symmetric(4, 4)),
        );
        if input.lost_focus() {
            match self.page_input.trim().parse::<usize>() {
                Ok(n) if n >= 1 => self.go_to_page(n - 1),
                _ => self.page_input = (self.current_page + 1).to_string(),
            }
        }
        ui.label(egui::RichText::new(format!("/ {count}")).color(theme::palette(ui).weak));
        if icons::button(ui, Icon::Right, None, false, self.current_page + 1 < count).on_hover_text("Next page").clicked() {
            self.go_to_page(self.current_page + 1);
        }
    }

    fn zoom_controls(&mut self, ui: &mut egui::Ui) {
        if icons::button(ui, Icon::Minus, None, false, true).on_hover_text("Zoom out (Ctrl+-)").clicked() {
            self.fit = Fit::None;
            self.set_zoom(self.zoom / ZOOM_STEP);
        }
        let label = format!("{:.0}%", self.zoom * 100.0);
        let zoom = ui
            .add(egui::Button::new(label).frame(false).min_size(Vec2::new(52.0, 30.0)))
            .on_hover_text("Zoom options");
        egui::Popup::menu(&zoom).show(|ui| {
            ui.set_min_width(150.0);
            if ui.selectable_label(self.fit == Fit::Width, "Fit width").clicked() {
                self.fit = Fit::Width;
            }
            if ui.selectable_label(self.fit == Fit::Page, "Fit page").clicked() {
                self.fit = Fit::Page;
            }
            ui.separator();
            for z in [0.5, 0.75, 1.0, 1.5, 2.0, 3.0] {
                let current = self.fit == Fit::None && (self.zoom - z).abs() < 1e-3;
                if ui.selectable_label(current, format!("{:.0}%", z * 100.0)).clicked() {
                    self.fit = Fit::None;
                    self.set_zoom(z);
                }
            }
        });
        if icons::button(ui, Icon::Plus, None, false, true).on_hover_text("Zoom in (Ctrl++)").clicked() {
            self.fit = Fit::None;
            self.set_zoom(self.zoom * ZOOM_STEP);
        }
        divider(ui);
        for (fit, icon, tip) in [
            (Fit::Width, Icon::FitWidth, "Fit width: the pages fill the window from side to side (Ctrl+0)"),
            (Fit::Page, Icon::FitPage, "Fit page: the whole page fits in the window (Ctrl+9)"),
        ] {
            let on = self.fit == fit;
            if icons::button(ui, icon, None, on, true).on_hover_text(tip).clicked() {
                self.fit = if on { Fit::None } else { fit };
            }
        }
    }

    pub fn status_bar(&self, ui: &mut egui::Ui, image_files: &images::TempFiles, highlight_fields: bool) {
        let p = theme::palette(ui);
        ui.style_mut().override_text_style = Some(egui::TextStyle::Small);
        ui.visuals_mut().override_text_color = Some(p.weak);
        ui.horizontal_centered(|ui| {
            if let Some(err) = &self.error {
                ui.colored_label(p.danger, err);
                return;
            }
            if let Some(path) = &self.loading {
                ui.spinner();
                ui.label(format!("Opening {}…", path.display()));
                return;
            }
            if let Some(imgs) = &self.images {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let n = imgs.page_count();
                    ui.label(format!("{n} page{}", if n == 1 { "" } else { "s" }));
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| imgs.status(ui));
                });
                return;
            }
            let Some(doc) = &self.doc else {
                ui.label("No document open");
                return;
            };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!("PDF {} · {} pages", doc.version, self.order.len()));
                if doc.repaired {
                    ui.colored_label(p.warning, "damaged file (repaired)");
                }
                if let Some(how) = &doc.protection {
                    let tip = format!("Protected by a password (encrypted with {how}). Saved copies keep the password.");
                    ui.label(egui::RichText::new("Protected").color(p.weak)).on_hover_text(&tip);
                    let (rect, response) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                    icons::paint(ui.painter(), rect, Icon::Lock, p.weak);
                    response.on_hover_text(tip);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    self.status_message(ui, image_files, highlight_fields);
                });
            });
        });
    }

    fn status_message(&self, ui: &mut egui::Ui, image_files: &images::TempFiles, highlight_fields: bool) {
        if let Some((path, _)) = self.inserting.first() {
            ui.spinner();
            if image_files.contains(path) {
                ui.label("Adding the images…");
            } else {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                ui.label(format!("Adding {name}…"));
            }
        } else if let Some(saving) = &self.saving {
            ui.spinner();
            ui.label(format!("Saving {}…", saving.target.display()));
        } else if self.crop_mode {
            ui.label("Crop — drag on a page to choose the area to keep");
        } else if self.redact_mode {
            ui.label("Redact — mark what to hide, then click Redact");
        } else if self.form_mode {
            ui.label("Form — drag on a page to place a field; click a field to move, resize or change it");
        } else if self.edit_mode {
            ui.label(if self.editor.is_editing() {
                "Editing — click outside the text to apply, Esc to cancel"
            } else {
                "Edit text — click text to edit it, or an empty spot to add text"
            });
        } else if let Some(text) = self.selected_text() {
            let chars = text.chars().count();
            let pages = self.selection.map_or(1, |s| s.pages(&self.order).len());
            if pages > 1 {
                ui.label(format!("{chars} characters selected across {pages} pages — Ctrl+C to copy"));
            } else {
                ui.label(format!("{chars} characters selected — Ctrl+C to copy"));
            }
        } else if self.is_modified() {
            ui.label(if self.pages_modified() || self.editor.is_modified() {
                "Unsaved changes — Ctrl+S to save, Ctrl+Z to undo"
            } else {
                "Form filled in — Ctrl+S to save"
            });
        } else if self.form.fillable_count() > 0 && highlight_fields {
            let n = self.form.fillable_count();
            ui.label(format!(
                "This form has {n} {} to fill in, shown in blue (red border: required)",
                if n == 1 { "field" } else { "fields" }
            ));
        }
    }

    pub fn info_window(&mut self, ctx: &egui::Context) {
        if !self.show_info {
            return;
        }
        let Some(doc) = &self.doc else { return };
        let mut rows: Vec<(String, String)> = vec![
            ("File".into(), doc.path.display().to_string()),
            ("File size".into(), file_size(doc.file_size)),
            ("PDF version".into(), doc.version.clone()),
            ("Pages".into(), self.order.len().to_string()),
        ];
        if let Some(how) = &doc.protection {
            rows.push(("Protection".into(), format!("Password ({how})")));
        }
        if let Some(size) = self.order.get(self.current_page).and_then(|&p| doc.page_sizes.get(p)) {
            rows.push((
                "Page size".into(),
                format!(
                    "{:.0} × {:.0} pt ({:.0} × {:.0} mm)",
                    size.x,
                    size.y,
                    size.x * 25.4 / 72.0,
                    size.y * 25.4 / 72.0
                ),
            ));
        }
        rows.extend(doc.metadata.iter().map(|(k, v)| (k.to_string(), v.clone())));

        let mut close = false;
        let max_h = (ctx.content_rect().height() - 150.0).clamp(160.0, 380.0);
        let modal = theme::modal("document-info").show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 64.0).clamp(280.0, 480.0));
            ui.heading("Document info");
            ui.add_space(8.0);
            egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                info_rows(ui, &rows);
            });
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        });
        if close || modal.should_close() {
            self.show_info = false;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pages(
        &mut self,
        ui: &mut egui::Ui,
        pool: &Pool,
        signing: &mut signature::Signing,
        editor_fonts: &mut editor::FontCache,
        dark_pages: bool,
        highlight_fields: bool,
        frame: u64,
        read_highlights: Option<&[read_aloud::PageHighlights]>,
    ) -> (CommentAnchors, Vec<usize>, Option<read_aloud::StartTarget>) {
        let mut anchors = CommentAnchors::default();
        let mut read_request: Option<read_aloud::StartTarget> = None;
        let (zoom_delta, pointer) = ui.input(|i| (i.zoom_delta(), i.pointer.hover_pos()));
        if zoom_delta != 1.0 && ui.ui_contains_pointer() {
            self.fit = Fit::None;
            match pointer {
                Some(p) => self.zoom_around(self.zoom * zoom_delta, p),
                None => self.set_zoom(self.zoom * zoom_delta),
            }
        }
        self.viewport_size = ui.available_size();
        self.apply_fit();
        if let Some((page, spot)) = self.jump.take() {
            self.go_to(page, spot);
        }

        let (tops, content) = self.layout();
        let Some(doc) = &self.doc else { return (anchors, Vec::new(), None) };
        let sizes: Vec<Vec2> = self.order.iter().map(|&p| doc.page_sizes[p] * self.zoom).collect();

        let mut area = egui::ScrollArea::both().id_salt(("pages-scroll", self.id)).auto_shrink(false);
        if let Some(offset) = self.pending_offset.take() {
            area = area.scroll_offset(offset);
        }
        let ppp = ui.ctx().pixels_per_point();
        let zoom = self.zoom;
        let mut visible: Vec<(usize, Rect)> = Vec::new();
        let mut visible_positions: Vec<usize> = Vec::new();
        let order = self.order.clone();
        let mut current = self.current_page;
        let mut screen_viewport = Rect::NOTHING;

        let output = area.show_viewport(ui, |ui, viewport| {
            let width = content.x.max(viewport.width());
            ui.set_min_size(Vec2::new(width, content.y));
            let origin = ui.max_rect().min;
            screen_viewport = viewport.translate(origin.to_vec2());
            let painter = ui.painter().clone();
            let page_shadow = theme::palette(ui).shadow;

            let first = tops.partition_point(|&t| t < viewport.min.y).saturating_sub(1);
            for i in first..tops.len() {
                let top = tops[i];
                if top > viewport.max.y {
                    break;
                }
                let size = sizes[i];
                if top + size.y < viewport.min.y {
                    continue;
                }
                let rect = Rect::from_min_size(origin + Vec2::new((width - size.x) / 2.0, top), size);
                let page = order[i];
                visible.push((page, rect));
                visible_positions.push(i);
                painter.add(egui::epaint::Shadow { offset: [0, 3], blur: 14, spread: 0, color: page_shadow }.as_shape(rect, 1));
                painter.rect_filled(rect, 0.0, theme::paper(dark_pages));
                if let Some(t) = self.textures.get_mut(&page) {
                    t.last_used = frame;
                    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                    painter.image(t.texture.id(), crisp_rect(rect, t, zoom * ppp, ppp), uv, Color32::WHITE);
                } else {
                    let (msg, color) = match self.failed.get(&page) {
                        Some(err) => (format!("Could not render page {}\n{err}", i + 1), Color32::from_rgb(180, 60, 60)),
                        None => (String::new(), Color32::GRAY),
                    };
                    painter.text(rect.center(), egui::Align2::CENTER_CENTER, msg, egui::FontId::proportional(14.0), color);
                }
                if let Some(hl_list) = read_highlights {
                    let accent = theme::palette(ui).accent;
                    let fill = accent.gamma_multiply(0.26);
                    let stroke = egui::Stroke::new(1.0, accent.gamma_multiply(0.55));
                    for (pos, rects) in hl_list {
                        if *pos == i {
                            for &[l, t, r, b] in rects {
                                let r = Rect::from_min_max(rect.min + Vec2::new(l, t) * zoom, rect.min + Vec2::new(r, b) * zoom);
                                painter.rect_filled(r.expand(1.5), 3.0, fill);
                                painter.rect_stroke(r.expand(1.5), 3.0, stroke, egui::StrokeKind::Inside);
                            }
                        }
                    }
                }
                if self.search.open {
                    for (index, (m, _)) in self.search.on_page(page).into_iter().enumerate() {
                        let current = self.search.current == Some((page, index));
                        for &[l, t, r, b] in &m.rects {
                            let r = Rect::from_min_max(rect.min + Vec2::new(l, t) * zoom, rect.min + Vec2::new(r, b) * zoom);
                            painter.rect_filled(r.expand(1.0), 2.0, if current { search::CURRENT_COLOR } else { search::MATCH_COLOR });
                        }
                    }
                }
                if let (Some(sel), Some(chars)) = (self.selection, self.chars.get(&page))
                    && let Some(range) = sel.range_on(page, chars.len(), &self.order)
                {
                    for r in selection::highlight_rects(chars, range) {
                        let r = Rect::from_min_max(rect.min + r.min.to_vec2() * zoom, rect.min + r.max.to_vec2() * zoom);
                        painter.rect_filled(r.expand(0.5), 1.0, SELECTION_COLOR);
                        if !self.dragging && anchors.selection.is_none() {
                            anchors.selection = Some(r);
                        }
                    }
                }
                if let Some(open) = &self.comments.open
                    && self.sources.get(page) == Some(&(0, open.page))
                    && let Some(c) = self.comments.find(&self.editor, open.page, open.id)
                {
                    let accent = theme::palette(ui).accent;
                    let mut all = Rect::NOTHING;
                    for &[l, t, r, b] in &c.areas {
                        let r = Rect::from_min_max(rect.min + Vec2::new(l, t) * zoom, rect.min + Vec2::new(r, b) * zoom);
                        painter.rect_stroke(r.expand(2.0), 3.0, egui::Stroke::new(2.0, accent), egui::StrokeKind::Outside);
                        all = all.union(r);
                    }
                    anchors.open = Some(all);
                }
            }
            let probe = viewport.min.y + viewport.height() / 3.0;
            current = tops.partition_point(|&t| t <= probe).saturating_sub(1);

            if signing.is_placing() {
                let pages: Vec<(usize, Rect)> = visible
                    .iter()
                    .filter_map(|&(key, rect)| match self.sources.get(key) {
                        Some(&(0, page)) => Some((page, rect)),
                        _ => None,
                    })
                    .collect();
                let start = self
                    .order
                    .get(current)
                    .and_then(|&k| self.sources.get(k))
                    .and_then(|&(d, p)| (d == 0).then_some(p));
                signing.show_pages(ui, &pages, zoom, start);
            } else if self.crop_mode {
                for (&(key, rect), &position) in visible.iter().zip(&visible_positions) {
                    if let Some(&(0, page)) = self.sources.get(key) {
                        self.crop.show_page(ui, page, position, rect, zoom);
                    }
                }
            } else if self.redact_mode {
                for (&(key, rect), &position) in visible.iter().zip(&visible_positions) {
                    if let Some(&(0, page)) = self.sources.get(key) {
                        self.redact.show_page(ui, page, position, rect, zoom);
                    }
                }
            } else if self.form_mode {
                let mut action = None;
                for (&(key, rect), &position) in visible.iter().zip(&visible_positions) {
                    if let Some(&(0, page)) = self.sources.get(key)
                        && let Some(a) = self.designer.show_page(ui, page, position, rect, zoom, self.form.fields())
                    {
                        action = Some(a);
                    }
                }
                if let Some(action) = action {
                    self.handle_form_action(action, signing, pool);
                }
            } else if self.edit_mode {
                for &(key, rect) in &visible {
                    if let Some(&(0, page)) = self.sources.get(key)
                        && let Some(event) = self.editor.show_page(ui, page, rect, zoom, editor_fonts)
                    {
                        self.handle_editor_event(event, pool);
                    }
                }
            } else if self.comments.placing {
                let response = ui.interact(screen_viewport, ui.id().with("place-note"), Sense::click());
                let at = response.hover_pos().and_then(|p| visible.iter().find(|(_, r)| r.contains(p)).map(|&(k, r)| (k, r, p)));
                if let Some((key, rect, p)) = at
                    && let Some(&(0, page)) = self.sources.get(key)
                {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                    let response = response.on_hover_text_at_pointer("Click to place a comment here (Esc: cancel)");
                    if response.clicked() {
                        self.place_note(page, ((p - rect.min) / zoom).to_pos2(), pool);
                    }
                }
            } else {
                let response = ui.interact(screen_viewport, ui.id().with("pages"), Sense::click_and_drag());
                self.pointer_selection(ui, &response, &visible, pool);
                if response.secondary_clicked() {
                    self.context_spot = ui.input(|i| i.pointer.interact_pos()).and_then(|p| {
                        visible
                            .iter()
                            .zip(&visible_positions)
                            .find(|((_, r), _)| r.contains(p))
                            .map(|(&(_, r), &pos)| (pos, (p.x - r.min.x) / zoom, (p.y - r.min.y) / zoom))
                    });
                }
                let ctx_spot = self.context_spot;
                let sel_start = self.selection_start();
                response.context_menu(|ui| {
                    ui.set_min_width(180.0);
                    if let Some((pos, offset)) = sel_start
                        && ui.button("Read from selected text").clicked()
                    {
                        read_request = Some(read_aloud::StartTarget::Char(pos, offset));
                        ui.close();
                    }
                    if let Some((pos, px, py)) = ctx_spot {
                        if ui.button("Read from here").clicked() {
                            read_request = Some(read_aloud::StartTarget::Point(pos, px, py));
                            ui.close();
                        }
                        if ui.button(format!("Read from page {}", pos + 1)).clicked() {
                            read_request = Some(read_aloud::StartTarget::Page(pos));
                            ui.close();
                        }
                    }
                });
                let hit = response.hover_pos().and_then(|p| {
                    let &(key, rect) = visible.iter().find(|(_, r)| r.contains(p))?;
                    let &(0, page) = self.sources.get(key)? else { return None };
                    self.comments.at(&self.editor, page, ((p - rect.min) / zoom).to_pos2())
                });
                if let Some(c) = hit
                    && !self.dragging
                {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    if self.comments.open.as_ref().is_none_or(|o| o.id != c.id) {
                        let tip = if c.text.trim().is_empty() {
                            format!("{} — click to add a comment", comments::kind_name(&c.kind))
                        } else {
                            c.text.clone()
                        };
                        response.clone().on_hover_text_at_pointer(tip);
                    }
                    if response.clicked() && self.selection.is_none_or(|s| s.is_empty()) {
                        self.open_comment(&c, false, pool);
                    }
                }
            }

            for &(key, rect) in visible.iter().filter(|_| !self.form_mode) {
                if let Some(&(0, page)) = self.sources.get(key) {
                    self.form.show_page(ui, page, rect, zoom, highlight_fields);
                }
            }
        });

        self.view_rect = screen_viewport;
        if output.state.offset.y != self.last_offset.y {
            self.scrolling_down = output.state.offset.y > self.last_offset.y;
        }
        self.last_offset = output.state.offset;
        if current != self.current_page {
            self.current_page = current;
            if !ui.ctx().egui_wants_keyboard_input() {
                self.page_input = (current + 1).to_string();
            }
        }
        if self.dragging
            && let Some(p) = ui.input(|i| i.pointer.interact_pos())
        {
            let dy = if p.y < screen_viewport.top() {
                p.y - screen_viewport.top()
            } else if p.y > screen_viewport.bottom() {
                p.y - screen_viewport.bottom()
            } else {
                0.0
            };
            if dy != 0.0 {
                self.pending_offset = Some(self.last_offset + Vec2::new(0.0, dy * 0.5));
                ui.ctx().request_repaint_after(crate::FRAME);
            }
        }
        let kept = self.request_pages(ui.ctx(), &visible_positions, ppp, pool);
        (anchors, kept, read_request)
    }

    fn pointer_selection(&mut self, ui: &egui::Ui, response: &egui::Response, visible: &[(usize, Rect)], pool: &Pool) {
        let zoom = self.zoom;
        let to_page = |rect: Rect, p: Pos2| ((p - rect.min) / zoom).to_pos2();
        let page_at = |p: Pos2| visible.iter().find(|(_, r)| r.contains(p)).copied();

        let ctrl = ui.input(|i| i.modifiers.command);
        let hovered_link = response
            .hover_pos()
            .and_then(|p| page_at(p).map(|(i, rect)| (i, to_page(rect, p))))
            .and_then(|(i, p)| links::link_at(self.links.get(&i)?, p).cloned());
        let internal = hovered_link.as_ref().is_some_and(|l| matches!(l.target, LinkTarget::Page { .. }));
        if let Some(link) = &hovered_link {
            let double_clicked = ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
            if internal && double_clicked && !ctrl {
                self.selection = None;
                self.dragging = false;
                self.follow_link(ui.ctx(), &link.target);
                return;
            }
            if !self.dragging {
                let shown = match link.target {
                    LinkTarget::Page { page, top } => LinkTarget::Page { page: self.position_of(page), top },
                    ref other => other.clone(),
                };
                response.clone().on_hover_text_at_pointer(links::tooltip(&shown));
                if ctrl {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    if ui.input(|i| i.pointer.primary_pressed()) {
                        self.follow_link(ui.ctx(), &link.target);
                    }
                    return;
                }
            }
        }

        if let Some(p) = response.hover_pos()
            && let Some((i, rect)) = page_at(p)
        {
            match self.chars.get(&i) {
                _ if hovered_link.is_some() && !self.dragging => ui.ctx().set_cursor_icon(CursorIcon::PointingHand),
                Some(chars) if selection::is_over_text(chars, to_page(rect, p)) => {
                    ui.ctx().set_cursor_icon(CursorIcon::Text);
                }
                Some(_) => {}
                None => self.request_chars(i, pool),
            }
        }

        let (pressed, shift, clicks) = ui.input(|i| {
            let clicks = if i.pointer.button_triple_clicked(egui::PointerButton::Primary) {
                3
            } else if i.pointer.button_double_clicked(egui::PointerButton::Primary) {
                2
            } else {
                0
            };
            (i.pointer.primary_pressed(), i.modifiers.shift, clicks)
        });
        let Some(p) = response.interact_pointer_pos().or(response.hover_pos()) else { return };

        if pressed && response.contains_pointer() {
            self.copy_pending = false;
            match page_at(p) {
                Some((i, rect)) => match self.chars.get(&i) {
                    Some(chars) => {
                        let caret = selection::caret_at(chars, to_page(rect, p)).unwrap_or(0);
                        match self.selection {
                            Some(mut sel) if shift => {
                                sel.focus = Caret { page: i, offset: caret };
                                self.selection = Some(sel);
                                for key in sel.pages(&self.order) {
                                    self.request_chars(key, pool);
                                }
                            }
                            _ => self.selection = Some(Selection::single(i, caret, caret)),
                        }
                        self.dragging = true;
                    }
                    None => {
                        self.selection = None;
                        self.request_chars(i, pool);
                    }
                },
                None => self.selection = None,
            }
        }
        if clicks >= 2
            && let Some((i, rect)) = page_at(p)
            && let Some(chars) = self.chars.get(&i)
            && let Some(caret) = selection::caret_at(chars, to_page(rect, p))
        {
            let at = caret.min(chars.len().saturating_sub(1));
            let range = if clicks == 3 { selection::line_at(chars, at) } else { selection::word_at(chars, at) };
            self.copy_pending = false;
            self.selection = Some(Selection::single(i, range.start, range.end));
            self.dragging = false;
        }

        if self.dragging {
            if !ui.input(|i| i.pointer.primary_down()) {
                self.dragging = false;
            } else if let Some(mut sel) = self.selection {
                // Target the page under the pointer, or the visible page
                // closest vertically (when dragging through a gap, margin,
                // or past the top/bottom edge while autoscrolling).
                let target = page_at(p).or_else(|| {
                    visible
                        .iter()
                        .min_by(|(_, a), (_, b)| {
                            let da = (a.top() - p.y).max(p.y - a.bottom()).max(0.0);
                            let db = (b.top() - p.y).max(p.y - b.bottom()).max(0.0);
                            da.total_cmp(&db)
                        })
                        .copied()
                });
                if let Some((target_page, rect)) = target {
                    if let Some(chars) = self.chars.get(&target_page) {
                        let offset = selection::caret_at(chars, to_page(rect, p)).unwrap_or(0);
                        sel.focus = Caret { page: target_page, offset };
                        self.selection = Some(sel);
                        if sel.is_multi_page() {
                            for key in sel.pages(&self.order) {
                                self.request_chars(key, pool);
                            }
                        }
                    } else {
                        self.request_chars(target_page, pool);
                    }
                }
            }
        }
    }

    /// Tells the workers which pages to render, prefetching ahead in the
    /// scroll direction. Returns the page keys that must not be evicted.
    pub fn request_pages(&mut self, ctx: &egui::Context, visible: &[usize], ppp: f32, pool: &Pool) -> Vec<usize> {
        let count = self.page_count();
        if count == 0 || visible.is_empty() {
            return Vec::new();
        }
        let scale = ((self.zoom * ppp) * 1000.0).round() / 1000.0;
        let (first, last) = (visible[0], visible[visible.len() - 1]);

        let mid = (first + last) / 2;
        let mut order: Vec<usize> = visible.to_vec();
        order.sort_by_key(|&p| p.abs_diff(mid));
        let down = self.scrolling_down;
        let ahead = |k: usize| if down { last.checked_add(k) } else { first.checked_sub(k) };
        let behind = |k: usize| if down { first.checked_sub(k) } else { last.checked_add(k) };
        order.extend([ahead(1), ahead(2), behind(1)].into_iter().flatten().filter(|&p| p < count));
        let order: Vec<usize> = order.iter().map(|&pos| self.order[pos]).collect();

        for &pos in visible {
            self.request_chars(self.order[pos], pool);
        }

        let settling = self.zoomed_at.is_some_and(|t| t.elapsed() < ZOOM_SETTLE);
        if settling {
            ctx.request_repaint_after(ZOOM_SETTLE);
        }
        let want: Vec<usize> = order
            .iter()
            .copied()
            .filter(|p| !self.failed.contains_key(p))
            .filter(|p| match self.textures.get(p) {
                None => true,
                Some(t) => !settling && (t.scale / scale - 1.0).abs() > SCALE_TOLERANCE,
            })
            .collect();
        if (want.clone(), scale) != self.last_want {
            self.last_want = (want.clone(), scale);
            pool.want_pages(&want, scale);
        }

        let selected_pages: HashSet<usize> = self
            .selection
            .map(|s| s.pages(&self.order).into_iter().collect())
            .unwrap_or_default();
        for &p in &selected_pages {
            self.request_chars(p, pool);
        }
        let keep_text = |p: &usize| order.contains(p) || selected_pages.contains(p);
        self.chars.retain(|p, _| keep_text(p));
        self.chars_requested.retain(keep_text);
        order
    }
}
