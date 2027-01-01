//! Document reading planner for Read Aloud: **Read everything** and
//! **Read content**.
//!
//! - [`ReadMode::Everything`] reads all extracted text in reading order across
//!   pages (headers, footers, captions, tables, footnotes and references
//!   included), only joining hyphenated line wraps and expanding ligatures so
//!   words aren't broken mid-syllable.
//! - [`ReadMode::Content`] performs cross-page structural analysis to read
//!   only the main prose of a document (for example, a research paper's title,
//!   abstract, section headings and body paragraphs):
//!   - strips all inline citations: numeric (`[1]`, `[1, 2–4]`), alphanumeric
//!     BibTeX keys (`[Kjo17]`, `[Smith et al. 2024]`), parenthetical author-year
//!     (`(Smith et al., 2024)`, `(Kjolstad et al., 2017; Bik et al., 2022)`),
//!     author-followed years (`Blelloch (1990)` → `Blelloch`), and elevated
//!     superscript citation/footnote numbers (`kernel¹.` → `kernel.`);
//!   - skips tables (both top-captioned and bottom-captioned, plus multi-column
//!     tabular grids and table footnotes), charts/plots/axes/legends, figures,
//!     diagrams/flowcharts, subcaptions (`(a) ...`), code listings, and
//!     standalone display equations;
//!   - detects and removes repeated running headers and footers across pages,
//!     page and margin line numbers, rotated margin stamps (e.g. arXiv),
//!     copyright/permission/DOI/ACM boilerplate, small-font footnotes, and the
//!     References / Bibliography section;
//!   - de-hyphenates and joins sentences seamlessly across line breaks, column
//!     breaks, and page breaks while keeping per-page highlight rectangles so
//!     the viewer can highlight and jump to any text.

use std::collections::{HashMap, HashSet};

use crate::text::TextChar;

/// What parts of a document to read aloud.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ReadMode {
    /// Only the document's main prose content (title, abstract, headings, body).
    #[default]
    Content,
    /// All extracted text in reading order.
    Everything,
}

impl ReadMode {
    pub fn label(self) -> &'static str {
        match self {
            ReadMode::Content => "Content",
            ReadMode::Everything => "Everything",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            ReadMode::Content => "content",
            ReadMode::Everything => "everything",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "content" => Some(ReadMode::Content),
            "everything" | "all" => Some(ReadMode::Everything),
            _ => None,
        }
    }
}

/// Structural role of a spoken unit (used for natural pacing / pauses).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitKind {
    Title,
    Heading,
    Paragraph,
    Raw,
}

/// Input for one page in display space (origin top-left, y down).
pub struct PageInput<'a> {
    pub width: f32,
    pub height: f32,
    pub chars: &'a [TextChar],
}

/// Highlight rectangles and source character range for one page of a [`SpeechUnit`].
#[derive(Clone, Debug, PartialEq)]
pub struct SpeechSpan {
    /// 0-based page index in the `pages` slice passed to [`plan_document`].
    pub page: usize,
    /// Merged line bounding boxes `[left, top, right, bottom]` in display points.
    pub rects: Vec<[f32; 4]>,
    /// Inclusive start index in that page's `TextChar` slice.
    pub char_start: usize,
    /// Exclusive end index in that page's `TextChar` slice.
    pub char_end: usize,
}

/// One speakable unit (usually a single sentence, title, or section heading).
#[derive(Clone, Debug, PartialEq)]
pub struct SpeechUnit {
    /// Deterministic speech-ready text (de-hyphenated, ligatures expanded,
    /// citations stripped in Content mode, and math/symbols verbalized).
    pub text: String,
    /// Pre-verbalized cleaned source text (preserving math symbols and
    /// geometric `^{...}` / `_{...}` markers) for optional hybrid LLM rewriting.
    pub raw_text: String,
    /// True when `raw_text` contains math symbols, equations, scripts, or
    /// scientific notation that the optional hybrid LLM reader should verbalize.
    pub has_math: bool,
    /// First page on which this unit appears (0-based index into `pages`).
    pub page: usize,
    /// Visual highlight spans (may cover two columns or two pages when a sentence wraps).
    pub spans: Vec<SpeechSpan>,
    /// Structural role of this unit.
    pub kind: UnitKind,
}

/// Builds the ordered list of speakable units for `pages` in `mode`.
pub fn plan_document(pages: &[PageInput<'_>], mode: ReadMode) -> Vec<SpeechUnit> {
    if pages.is_empty() {
        return Vec::new();
    }
    match mode {
        ReadMode::Everything => plan_everything(pages),
        ReadMode::Content => plan_content(pages),
    }
}

/// Index of the first speech unit on or after `page`.
pub fn unit_for_page(units: &[SpeechUnit], page: usize) -> Option<usize> {
    units
        .iter()
        .position(|u| u.page >= page || u.spans.iter().any(|s| s.page >= page))
}

/// Index of the speech unit containing `(page, char_idx)`, or the nearest
/// following unit on that page (or later) if `char_idx` fell in skipped text.
pub fn unit_for_char(units: &[SpeechUnit], page: usize, char_idx: usize) -> Option<usize> {
    if let Some(i) = units.iter().position(|u| {
        u.spans
            .iter()
            .any(|s| s.page == page && char_idx >= s.char_start && char_idx < s.char_end)
    }) {
        return Some(i);
    }
    if let Some((i, _)) = units
        .iter()
        .enumerate()
        .filter_map(|(i, u)| {
            u.spans
                .iter()
                .filter(|s| s.page == page && s.char_start >= char_idx)
                .map(|s| (i, s.char_start))
                .min_by_key(|&(_, start)| start)
        })
        .min_by_key(|&(_, start)| start)
    {
        return Some(i);
    }
    if let Some((i, _)) = units
        .iter()
        .enumerate()
        .filter_map(|(i, u)| {
            u.spans
                .iter()
                .filter(|s| s.page == page)
                .map(|s| (i, char_idx.abs_diff(s.char_start)))
                .min_by_key(|&(_, d)| d)
        })
        .min_by_key(|&(_, d)| d)
    {
        return Some(i);
    }
    unit_for_page(units, page)
}

/// Index of the speech unit closest to display point `(x, y)` on `page`.
pub fn unit_for_point(units: &[SpeechUnit], page: usize, x: f32, y: f32) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (i, u) in units.iter().enumerate() {
        for s in &u.spans {
            if s.page != page {
                continue;
            }
            for &[l, t, r, b] in &s.rects {
                let dx = if x < l {
                    l - x
                } else if x > r {
                    x - r
                } else {
                    0.0
                };
                let dy = if y < t {
                    t - y
                } else if y > b {
                    y - b
                } else {
                    0.0
                };
                let dist2 = dx * dx + dy * dy;
                if best.is_none_or(|(_, d)| dist2 < d) {
                    best = Some((i, dist2));
                }
            }
        }
    }
    best.map(|(i, _)| i).or_else(|| unit_for_page(units, page))
}

// ---------------------------------------------------------------------------
// Internal geometry & block extraction
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct BBox {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl BBox {
    fn from_arr([left, top, right, bottom]: [f32; 4]) -> Self {
        BBox { left, top, right, bottom }
    }
    fn to_arr(self) -> [f32; 4] {
        [self.left, self.top, self.right, self.bottom]
    }
    fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }
    fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }
    fn union(&mut self, o: BBox) {
        self.left = self.left.min(o.left);
        self.top = self.top.min(o.top);
        self.right = self.right.max(o.right);
        self.bottom = self.bottom.max(o.bottom);
    }
    fn x_overlap(self, o: BBox) -> f32 {
        self.right.min(o.right) - self.left.max(o.left)
    }
    fn y_overlap(self, o: BBox) -> f32 {
        self.bottom.min(o.bottom) - self.top.max(o.top)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptionKind {
    Figure,
    Table,
    Listing,
}

/// One visual line extracted from a page's `TextChar` slice.
struct Line {
    char_start: usize,
    char_end: usize,
    text: String,
    bbox: BBox,
    median_h: f32,
}

/// One logical text block on a page (paragraph, heading, caption, header, etc.).
struct PageBlock {
    page: usize,
    lines: Vec<Line>,
    bbox: BBox,
    median_h: f32,
    text: String,
    norm_key: String,
    caption: Option<CaptionKind>,
    is_subcaption: bool,
    is_title: bool,
}

impl PageBlock {
    fn is_numbering(&self) -> bool {
        !self.lines.is_empty()
            && self.lines.iter().all(|l| {
                let t = l.text.trim();
                !t.is_empty() && t.len() <= 4 && t.chars().all(|c| c.is_ascii_digit())
            })
    }

    fn word_count(&self) -> usize {
        self.text.split_whitespace().count()
    }

    fn alpha_count(&self) -> usize {
        self.text.chars().filter(|c| c.is_alphabetic()).count()
    }
}

/// Raw line fragment before geometric math reassembly (inline split-delimiter
/// joining, big-operator attachment, script tagging, and piecewise braces).
struct RawLine {
    char_start: usize,
    char_end: usize,
    items: Vec<(String, Option<BBox>)>,
    bbox: BBox,
    median_h: f32,
}

impl RawLine {
    fn recompute_metrics(&mut self) {
        let mut heights: Vec<f32> = self
            .items
            .iter()
            .filter_map(|(t, r)| {
                let r = (*r)?;
                t.chars().any(|ch| ch.is_alphabetic()).then_some(r.height())
            })
            .collect();
        if heights.is_empty() {
            heights = self.items.iter().filter_map(|(_, r)| r.map(BBox::height)).collect();
        }
        // Use the 75th percentile height so mixed normal+script fragments
        // (e.g. `a_{ij}` or `∑_{(u,v)∈E^s} N(u)`) keep the body glyph height
        // rather than the smaller script height.
        if heights.is_empty() {
            self.median_h = 0.0;
        } else {
            heights.sort_by(|a, b| a.total_cmp(b));
            self.median_h = heights[(heights.len() * 3) / 4];
        }
    }

    fn raw_text(&self) -> String {
        let mut s = String::new();
        for (t, _) in &self.items {
            s.push_str(t);
        }
        s.trim().to_string()
    }
}

/// Exact glyph baseline y-coordinate in display space (`TextExtractor` emits
/// glyph boxes spanning `[-0.2 em, +0.8 em]` around the baseline).
fn glyph_baseline(r: BBox) -> f32 {
    r.bottom - 0.2 * r.height()
}

/// Splits a page's positioned `TextChar`s (already in reading order) into lines,
/// rejoining TeX/PDF inline math fragments split by shifted delimiters or scripts,
/// tagging geometric math superscripts (`^{...}`) and subscripts (`_{...}`),
/// reconstructing piecewise `{` equations and big-operator (`∑`, `∏`, `∫`) limits,
/// and (in `ReadMode::Content`) stripping prose superscript footnote/citation markers.
fn extract_lines(chars: &[TextChar], strip_superscript_cites: bool) -> Vec<Line> {
    let mut raw: Vec<RawLine> = Vec::new();
    let mut start: Option<usize> = None;
    let mut end: usize = 0;
    let mut items: Vec<(String, Option<BBox>)> = Vec::new();
    let mut bbox: Option<BBox> = None;
    let mut prev_rect: Option<BBox> = None;

    let flush = |raw: &mut Vec<RawLine>,
                 start: &mut Option<usize>,
                 end: usize,
                 items: &mut Vec<(String, Option<BBox>)>,
                 bbox: &mut Option<BBox>| {
        let Some(s) = *start else {
            items.clear();
            *bbox = None;
            return;
        };
        let Some(b) = bbox.take() else {
            *start = None;
            items.clear();
            return;
        };
        let has_non_ws = items.iter().any(|(t, _)| !t.trim().is_empty());
        if has_non_ws {
            let mut rl = RawLine {
                char_start: s,
                char_end: end,
                items: std::mem::take(items),
                bbox: b,
                median_h: 0.0,
            };
            rl.recompute_metrics();
            raw.push(rl);
        } else {
            items.clear();
        }
        *start = None;
    };

    for (idx, c) in chars.iter().enumerate() {
        if c.text == "\n" {
            flush(&mut raw, &mut start, end, &mut items, &mut bbox);
            prev_rect = None;
            continue;
        }
        if let Some(r_arr) = c.rect {
            let r = BBox::from_arr(r_arr);
            if let Some(pr) = prev_rect {
                let h = pr.height().max(r.height()).max(1.0);
                let y_jump = (r.top - pr.top).abs() > 0.85 * h && r.y_overlap(pr) <= 0.0;
                let x_back = r.left < pr.left - 0.6 * h;
                let x_gap = r.left - pr.right > 2.2 * h;
                if y_jump || x_back || x_gap {
                    flush(&mut raw, &mut start, end, &mut items, &mut bbox);
                }
            }
            if start.is_none() {
                start = Some(idx);
            }
            end = idx + 1;
            items.push((c.text.clone(), Some(r)));
            match &mut bbox {
                Some(b) => b.union(r),
                None => bbox = Some(r),
            }
            prev_rect = Some(r);
        } else if start.is_some() {
            end = idx + 1;
            items.push((c.text.clone(), None));
        }
    }
    flush(&mut raw, &mut start, end, &mut items, &mut bbox);

    // Pass 1: Re-attach inline math fragments that PDF/LaTeX split with `\n`
    // around superscripts (`E^s`, `w^T`), subscripts (`d_s`, `π_s`), or tall
    // `CMEX10` delimiters (`10( δ(s, u) + δ(u, t) ) ≤ 11 δ(s, t)`).
    let mut merged: Vec<RawLine> = Vec::with_capacity(raw.len());
    for rl in raw {
        let can_join = merged.last().is_some_and(|prev| should_join_inline_fragment(prev, &rl));
        if can_join {
            let prev = merged.last_mut().unwrap();
            let h = prev.median_h.max(rl.median_h).max(1.0);
            let gap = rl.bbox.left - prev.bbox.right;
            let is_tiny_script = rl.median_h > 0.0 && prev.median_h > 0.0 && rl.median_h < prev.median_h * 0.85;
            if gap > 0.22 * h && !(is_tiny_script && gap < 0.5 * h) {
                prev.items.push((" ".into(), None));
            }
            prev.items.extend(rl.items);
            prev.bbox.union(rl.bbox);
            prev.char_start = prev.char_start.min(rl.char_start);
            prev.char_end = prev.char_end.max(rl.char_end);
            prev.recompute_metrics();
        } else {
            merged.push(rl);
        }
    }

    // Pass 2: Re-attach out-of-order TeX big operators (`∑`, `∏`, `∫`, ...)
    // emitted on a separate line right next to their subscript/summand row.
    let mut consumed = vec![false; merged.len()];
    for i in 0..merged.len() {
        if consumed[i] {
            continue;
        }
        let op_text = merged[i].raw_text();
        if !matches!(op_text.as_str(), "∑" | "∏" | "∫" | "∬" | "∮" | "⋃" | "⋂") {
            continue;
        }
        let op_box = merged[i].bbox;
        let op_cy = 0.5 * (op_box.top + op_box.bottom);
        let best_target = (0..merged.len())
            .filter(|&j| j != i && !consumed[j])
            .filter(|&j| {
                let tb = merged[j].bbox;
                let h = merged[j].median_h.max(8.0);
                let t_cy = 0.5 * (tb.top + tb.bottom);
                (t_cy - op_cy).abs() <= 1.8 * h
                    && tb.left >= op_box.left - 0.8 * h
                    && tb.left <= op_box.right + 2.8 * h
            })
            .min_by(|&a, &b| {
                let da = (merged[a].bbox.left - op_box.right).abs();
                let db = (merged[b].bbox.left - op_box.right).abs();
                da.total_cmp(&db)
            });
        if let Some(ti) = best_target {
            let op_items = merged[i].items.clone();
            let op_cs = merged[i].char_start;
            let op_ce = merged[i].char_end;
            let target = &mut merged[ti];
            let mut combined = op_items;
            combined.extend(std::mem::take(&mut target.items));
            target.items = combined;
            target.bbox.union(op_box);
            target.char_start = target.char_start.min(op_cs);
            target.char_end = target.char_end.max(op_ce);
            target.recompute_metrics();
            consumed[i] = true;
        }
    }

    // Pass 3: Emit text with geometric superscript `^{...}` and subscript `_{...}`
    // markers (while still stripping prose footnote superscripts in Content mode).
    let mut lines: Vec<Line> = Vec::with_capacity(merged.len());
    for (idx, rl) in merged.into_iter().enumerate() {
        if consumed[idx] {
            continue;
        }
        let text = render_raw_line_with_scripts(&rl, strip_superscript_cites);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            lines.push(Line {
                char_start: rl.char_start,
                char_end: rl.char_end,
                text: trimmed.to_string(),
                bbox: rl.bbox,
                median_h: rl.median_h,
            });
        }
    }

    // Pass 4: Assemble piecewise `{` equations (`N(v) = { 1 if v = s ; ... }`).
    assemble_piecewise_equations(lines)
}

fn should_join_inline_fragment(prev: &RawLine, cur: &RawLine) -> bool {
    let h = prev.median_h.max(cur.median_h).max(1.0);
    let gap = cur.bbox.left - prev.bbox.right;
    if gap < -0.8 * h || gap > 1.75 * h {
        return false;
    }
    // Never join a standalone left-margin line number (`1`..`99`) onto an indented
    // pseudocode/body line across a column gap.
    let pt = prev.raw_text();
    let prev_is_line_num = !pt.is_empty() && pt.len() <= 3 && pt.chars().all(|c| c.is_ascii_digit());
    if prev_is_line_num && gap > 0.75 * h {
        return false;
    }
    // Do not pull a piecewise brace `{` directly onto `N(v) =` yet; Pass 4
    // handles piecewise braces together with all their stacked case rows.
    let ct = cur.raw_text();
    if ct == "{" && pt.ends_with('=') {
        return false;
    }
    // Must sit vertically within the same line band (allowing superscripts,
    // subscripts, and tall `CMEX10` delimiters).
    let vert_ok = cur.bbox.top <= prev.bbox.bottom + 0.5 * h && cur.bbox.bottom >= prev.bbox.top - 0.55 * h;
    if !vert_ok {
        return false;
    }
    // Check baseline or center proximity so two separate rows of a stacked case
    // or table don't merge.
    let prev_cy = 0.5 * (prev.bbox.top + prev.bbox.bottom);
    let cur_cy = 0.5 * (cur.bbox.top + cur.bbox.bottom);
    let is_script = cur.median_h > 0.0 && prev.median_h > 0.0 && cur.median_h < prev.median_h * 0.85;
    let is_tall_delim = matches!(pt.as_str(), "(" | ")" | "[" | "]" | "|")
        || matches!(ct.as_str(), "(" | ")" | "[" | "]" | "|");
    if is_script {
        gap <= 1.25 * h && (cur_cy - prev_cy).abs() <= 0.95 * h
    } else if is_tall_delim {
        gap <= 1.75 * h && (cur_cy - prev_cy).abs() <= 1.2 * h
    } else {
        gap <= 1.25 * h && (cur_cy - prev_cy).abs() <= 0.65 * h
    }
}

fn render_raw_line_with_scripts(rl: &RawLine, strip_superscript_cites: bool) -> String {
    let mh = rl.median_h;
    let mut baselines: Vec<f32> = rl
        .items
        .iter()
        .filter_map(|(t, r)| {
            let r = (*r)?;
            (t.chars().any(|ch| ch.is_alphabetic()) && r.height() >= mh * 0.84).then_some(glyph_baseline(r))
        })
        .collect();
    if baselines.is_empty() {
        baselines = rl
            .items
            .iter()
            .filter_map(|(_, r)| {
                let r = (*r)?;
                (r.height() >= mh * 0.84).then_some(glyph_baseline(r))
            })
            .collect();
    }
    let line_baseline = if baselines.is_empty() {
        glyph_baseline(rl.bbox)
    } else {
        median(&mut baselines)
    };
    let baseline_bottom = line_baseline + 0.2 * mh;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Normal,
        Sup,
        Sub,
        SubSup,
    }

    let mut text = String::new();
    let mut mode = Mode::Normal;
    let mut sub_h = mh * 0.73;
    let mut sub_baseline = line_baseline;

    let close_mode = |mode: &mut Mode, text: &mut String| {
        match *mode {
            Mode::Normal => {}
            Mode::Sup | Mode::Sub => text.push('}'),
            Mode::SubSup => text.push_str("}}"),
        }
        *mode = Mode::Normal;
    };

    for (i, (tok, rect)) in rl.items.iter().enumerate() {
        if strip_superscript_cites
            && mh > 2.0
            && let Some(r) = *rect
            && is_superscript_marker(tok, r, mh, baseline_bottom, &rl.items, i)
        {
            continue;
        }

        let Some(r) = *rect else {
            // Space token: keep inside an active subscript only if the next glyph
            // continues the subscript (e.g. `i = 1`), otherwise close the script.
            let next_is_sub = mode == Mode::Sub
                && rl.items[i + 1..]
                    .iter()
                    .find(|(t, _)| !t.trim().is_empty())
                    .and_then(|(t, rr)| rr.map(|rb| is_math_subscript_glyph(t, rb, mh, line_baseline)))
                    .unwrap_or(false);
            if next_is_sub {
                text.push_str(tok);
            } else {
                close_mode(&mut mode, &mut text);
                text.push_str(tok);
            }
            continue;
        };

        if mh > 2.0 {
            let gb = glyph_baseline(r);
            // Nested superscript inside an active subscript (`∑_{(u,v)∈E^s}`):
            // smaller scriptscript glyph raised above the subscript's own baseline.
            if matches!(mode, Mode::Sub | Mode::SubSup)
                && r.height() < sub_h * 0.86
                && gb < sub_baseline - sub_h * 0.12
                && is_script_token(tok)
            {
                if mode == Mode::Sub {
                    text.push_str("^{");
                    mode = Mode::SubSup;
                }
                text.push_str(tok);
                continue;
            }
            if mode == Mode::SubSup {
                text.push('}');
                mode = Mode::Sub;
            }

            if is_math_superscript_glyph(tok, r, mh, line_baseline)
                && (mode == Mode::Sup || has_math_script_base(&rl.items, i, r, mh, true))
            {
                if mode != Mode::Sup {
                    close_mode(&mut mode, &mut text);
                    text.push_str("^{");
                    mode = Mode::Sup;
                }
                text.push_str(tok);
                continue;
            }

            if is_math_subscript_glyph(tok, r, mh, line_baseline)
                && (mode == Mode::Sub || has_math_script_base(&rl.items, i, r, mh, false))
            {
                if mode != Mode::Sub {
                    close_mode(&mut mode, &mut text);
                    text.push_str("_{");
                    mode = Mode::Sub;
                    sub_h = r.height();
                    sub_baseline = gb;
                }
                text.push_str(tok);
                continue;
            }
        }

        close_mode(&mut mode, &mut text);
        text.push_str(tok);
    }
    close_mode(&mut mode, &mut text);
    text
}

fn is_script_token(tok: &str) -> bool {
    !tok.is_empty()
        && tok.chars().all(|c| {
            c.is_alphanumeric()
                || matches!(
                    c,
                    '+' | '-' | '−' | '*' | '∗' | '⊤' | '⊥' | '=' | '∈' | '∉' | '≤' | '≥' | '≠' | '→' | '(' | ')' | ',' | '′' | '∞'
                )
        })
}

fn is_math_superscript_glyph(tok: &str, r: BBox, mh: f32, line_baseline: f32) -> bool {
    if !is_script_token(tok) {
        return false;
    }
    let smaller = r.height() < mh * 0.84;
    let raised = glyph_baseline(r) < line_baseline - mh * 0.14;
    smaller && raised
}

fn is_math_subscript_glyph(tok: &str, r: BBox, mh: f32, line_baseline: f32) -> bool {
    if !is_script_token(tok) {
        return false;
    }
    let smaller = r.height() < mh * 0.84;
    let lowered = glyph_baseline(r) > line_baseline + mh * 0.08;
    smaller && lowered
}

fn has_math_script_base(items: &[(String, Option<BBox>)], idx: usize, cur_r: BBox, mh: f32, is_sup: bool) -> bool {
    if idx == 0 {
        return false;
    }
    // Find the immediately preceding non-empty glyph.
    let mut k = idx;
    let mut saw_space = false;
    while k > 0 {
        k -= 1;
        let (t, r) = &items[k];
        if t.trim().is_empty() {
            saw_space = true;
            continue;
        }
        let Some(pr) = *r else { return false };
        let gap = cur_r.left - pr.right;
        if gap > 0.75 * mh {
            return false;
        }
        // Big operators (`∑`, `∏`, `∫`) can have a slightly wider gap to their subscript.
        if matches!(t.as_str(), "∑" | "∏" | "∫" | "∬" | "∮" | "⋃" | "⋂") {
            return true;
        }
        if saw_space && gap > 0.45 * mh {
            return false;
        }
        let last_ch = t.chars().next_back().unwrap_or(' ');
        if last_ch.is_alphanumeric() || matches!(last_ch, ')' | ']' | '|') {
            // For superscripts after a multi-letter lowercase English word (not a math
            // unit like `m/s` or `cm` or `log`), avoid tagging stray small glyphs.
            if is_sup && !last_ch.is_ascii_digit() {
                let mut letters = 0usize;
                let mut p = k + 1;
                while p > 0 {
                    p -= 1;
                    let pt = items[p].0.as_str();
                    if pt.trim().is_empty() {
                        break;
                    }
                    if pt.chars().all(|c| c.is_ascii_lowercase()) {
                        letters += pt.chars().count();
                    } else {
                        break;
                    }
                }
                if letters >= 4 {
                    return false;
                }
            }
            return true;
        }
        return false;
    }
    false
}

/// Reconstructs piecewise equations of the form `N(v) = { case1 ; case2 }` where
/// LaTeX places a tall `{` brace to the right of `lhs =` with 2–5 stacked rows.
fn assemble_piecewise_equations(lines: Vec<Line>) -> Vec<Line> {
    let n = lines.len();
    let mut consumed = vec![false; n];
    let mut out: Vec<Line> = Vec::with_capacity(n);

    for i in 0..n {
        if consumed[i] {
            continue;
        }
        // Look for `lhs =` followed shortly by a standalone `{` brace line.
        let lt = lines[i].text.trim();
        let brace_idx = if lt.ends_with('=') {
            (i + 1..n.min(i + 4)).find(|&j| !consumed[j] && lines[j].text.trim() == "{")
        } else {
            None
        };

        if let Some(bi) = brace_idx {
            let brace_box = lines[bi].bbox;
            let h = lines[i].median_h.max(8.0);
            let y_lo = brace_box.top - 2.6 * h;
            let y_hi = brace_box.bottom + 2.6 * h;
            let mut case_indices: Vec<usize> = (0..n)
                .filter(|&j| {
                    j != i
                        && j != bi
                        && !consumed[j]
                        && lines[j].bbox.left >= brace_box.left - 0.5 * h
                        && lines[j].bbox.top >= y_lo
                        && lines[j].bbox.bottom <= y_hi
                })
                .collect();

            if !case_indices.is_empty() && case_indices.len() <= 10 {
                // Sort case fragments top-to-bottom by vertical center (grouping
                // fragments on the same row within 0.65 * h), then left-to-right.
                case_indices.sort_by(|&a, &b| {
                    let ba = lines[a].bbox;
                    let bb = lines[b].bbox;
                    let ca = 0.5 * (ba.top + ba.bottom);
                    let cb = 0.5 * (bb.top + bb.bottom);
                    if (ca - cb).abs() <= 0.65 * h {
                        ba.left.total_cmp(&bb.left)
                    } else {
                        ca.total_cmp(&cb)
                    }
                });

                // Group fragments sharing the same visual row inside the brace.
                let mut rows: Vec<(f32, String)> = Vec::new();
                for &ci in &case_indices {
                    let cb = lines[ci].bbox;
                    let cy = 0.5 * (cb.top + cb.bottom);
                    let ct = lines[ci].text.trim();
                    let same_row = rows.last().is_some_and(|&(row_cy, _)| (row_cy - cy).abs() <= 0.65 * h);
                    if same_row {
                        let (_, rt) = rows.last_mut().unwrap();
                        rt.push(' ');
                        rt.push_str(ct);
                    } else {
                        rows.push((cy, ct.to_string()));
                    }
                }

                let mut combined = lt.to_string();
                combined.push(' ');
                for (ri, (_, row_text)) in rows.iter().enumerate() {
                    if ri > 0 {
                        combined.push_str("; or ");
                    }
                    combined.push_str(row_text.trim());
                }

                let mut bbox = lines[i].bbox;
                bbox.union(brace_box);
                let mut char_start = lines[i].char_start.min(lines[bi].char_start);
                let mut char_end = lines[i].char_end.max(lines[bi].char_end);
                consumed[bi] = true;
                for &ci in &case_indices {
                    bbox.union(lines[ci].bbox);
                    char_start = char_start.min(lines[ci].char_start);
                    char_end = char_end.max(lines[ci].char_end);
                    consumed[ci] = true;
                }

                out.push(Line {
                    char_start,
                    char_end,
                    text: combined,
                    bbox,
                    median_h: lines[i].median_h,
                });
                consumed[i] = true;
                continue;
            }
        }

        out.push(Line {
            char_start: lines[i].char_start,
            char_end: lines[i].char_end,
            text: lines[i].text.clone(),
            bbox: lines[i].bbox,
            median_h: lines[i].median_h,
        });
        consumed[i] = true;
    }

    out
}

/// True when `tok` is an elevated, smaller-font superscript footnote or citation
/// marker (e.g. `kernel¹.`, `word²⁻⁴`, `text†`) attached to prose rather than a
/// math exponent (`2²²`, `x²`).
fn is_superscript_marker(
    tok: &str,
    r: BBox,
    line_h: f32,
    baseline_bottom: f32,
    items: &[(String, Option<BBox>)],
    idx: usize,
) -> bool {
    let is_sup_char = !tok.is_empty()
        && tok.chars().all(|c| {
            c.is_ascii_digit() || matches!(c, ',' | '-' | '–' | '—' | '*' | '†' | '‡' | '§' | '¶')
        });
    if !is_sup_char {
        return false;
    }
    let smaller = r.height() < line_h * 0.82;
    let elevated = r.bottom < baseline_bottom - line_h * 0.14;
    if !(smaller && elevated) {
        return false;
    }
    // Check what sits directly before the superscript run: if it's a multi-letter
    // word or sentence punctuation (not a single math variable or digit like `2^22`),
    // it is a footnote/citation superscript!
    let mut j = idx;
    while j > 0 {
        let (prev_t, prev_r) = &items[j - 1];
        let prev_is_sup = prev_r.is_some_and(|pr| {
            pr.height() < line_h * 0.82
                && pr.bottom < baseline_bottom - line_h * 0.14
                && prev_t.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | '-' | '–' | '—'))
        });
        if prev_is_sup {
            j -= 1;
        } else {
            break;
        }
    }
    if j == 0 {
        return false;
    }
    // Walk back through preceding non-space tokens to see if we follow a real word or punctuation.
    let mut letters = 0usize;
    let mut saw_punct = false;
    let mut k = j;
    while k > 0 {
        k -= 1;
        let t = items[k].0.as_str();
        if t.trim().is_empty() {
            if letters > 0 || saw_punct {
                break;
            }
            continue;
        }
        if t.chars().all(|c| matches!(c, '.' | ',' | ';' | ':' | ')' | '"' | '”' | '’' | '\'')) {
            saw_punct = true;
            continue;
        }
        if t.chars().all(|c| c.is_ascii_alphabetic()) {
            letters += t.chars().count();
        } else {
            break;
        }
    }
    letters >= 2 || (saw_punct && letters >= 1)
}

/// Groups consecutive visual lines into logical blocks (splitting at column
/// shifts, paragraph gaps, first-line indents, font-size changes, captions,
/// subcaptions, and code-listing boundaries).
fn group_blocks(page: usize, lines: Vec<Line>) -> Vec<PageBlock> {
    let mut raw_blocks: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        let lt = line.text.trim();
        let is_cap_start = detect_caption_kind(lt).is_some();
        let is_heading_start =
            looks_like_numbered_heading_line(lt) || split_run_in_numbered_heading(lt).is_some();
        let starts_new_special = looks_like_subcaption(lt) || looks_like_table_footnote(lt);
        let attach = !starts_new_special
            && raw_blocks.last().is_some_and(|grp| {
                let prev = grp.last().unwrap();
                let pt = prev.text.trim();
                // Don't glue normal prose onto a single-line heading/subcaption/caption unless it's continuing a multi-line caption.
                let prev_is_cap = detect_caption_kind(grp[0].text.trim()).is_some();
                let prev_is_standalone_heading = looks_like_numbered_heading_line(grp[0].text.trim());
                if looks_like_subcaption(pt) && !grp.is_empty() && ends_sentence(pt) {
                    return false;
                }
                let h = prev.median_h.max(line.median_h).max(1.0);
                let same_size = (prev.median_h - line.median_h).abs() <= 0.16 * h;
                let vertical_gap = line.bbox.top - prev.bbox.bottom;
                let below = line.bbox.top >= prev.bbox.top + 0.4 * prev.median_h.min(line.median_h);
                let close_y = below && vertical_gap <= 0.85 * h;
                let overlap_x = line.bbox.x_overlap(prev.bbox) > 0.0;
                // A line starting with `Fig. 14.` / `Table 2.` normally starts a new
                // caption block — EXCEPT when the previous line ends mid-sentence at
                // the same font size and line spacing (e.g. "as shown in\nFig. 14.").
                if is_cap_start && (prev_is_cap || ends_sentence(pt) || !same_size || !close_y || !overlap_x) {
                    return false;
                }
                // Start a fresh block before a numbered section/subsection heading
                // whenever we're not mid-sentence in a wrapped paragraph.
                if is_heading_start
                    && (prev_is_standalone_heading
                        || prev_is_cap
                        || ends_sentence(pt)
                        || !same_size
                        || !close_y
                        || !overlap_x)
                {
                    return false;
                }
                if prev_is_cap {
                    // Captions may wrap across multiple lines OR split mid-line on an
                    // inline math symbol (e.g. `∑` in `Figure 14: ... (A_ij = ∑_k ...)`).
                    let mut cap_box = grp[0].bbox;
                    for l in grp {
                        cap_box.union(l.bbox);
                    }
                    let inline_cont = line.bbox.y_overlap(prev.bbox) > 0.0
                        && line.bbox.left >= prev.bbox.right - h
                        && line.bbox.left - prev.bbox.right <= 5.0 * h;
                    let cap_h = grp[0].median_h.max(line.median_h).max(1.0);
                    let cap_same_size = (grp[0].median_h - line.median_h).abs() <= 0.25 * cap_h;
                    let wrapped_cont =
                        cap_same_size && below && vertical_gap <= 0.85 * h && line.bbox.x_overlap(cap_box) > 0.0;
                    return inline_cont || wrapped_cont;
                }
                // Don't glue body prose onto a standalone numbered heading line
                // (`2.1 Preliminaries` followed by `Although prior works...`, or
                // `2.1.1 GPU Foundations.` followed by the first paragraph). Run-in
                // headings (`7.5.4 Sources of Speedup. To identify...`) DO keep their
                // wrapped paragraph lines attached so plan_content can split head + body.
                if prev_is_standalone_heading {
                    if ends_sentence(pt) || grp.len() >= 2 {
                        return false;
                    }
                    let next_words = lt.split_whitespace().count();
                    let next_has_sentence_punct = lt.contains(',') || lt.contains(';') || lt.contains(". ");
                    let looks_like_wrapped_heading = same_size
                        && below
                        && vertical_gap <= 0.35 * h
                        && overlap_x
                        && next_words <= 5
                        && !next_has_sentence_punct
                        && !ends_sentence(lt);
                    return looks_like_wrapped_heading;
                }
                // Don't glue a code line onto a prose line or vice versa, and keep
                // individual pseudocode statements on their own spoken units.
                if looks_like_code_line(pt) != looks_like_code_line(lt)
                    || looks_like_pseudocode_line(pt)
                    || looks_like_pseudocode_line(lt)
                {
                    return false;
                }
                let block_left = grp.iter().map(|l| l.bbox.left).fold(f32::INFINITY, f32::min);
                let indented_new_para = line.bbox.left > block_left + 0.8 * h
                    && prev.bbox.left <= block_left + 0.4 * h
                    && ends_sentence(pt);
                let block_right = grp.iter().map(|l| l.bbox.right).fold(f32::NEG_INFINITY, f32::max);
                let block_w = (block_right - block_left).max(1.0);
                let short_prev_para = grp.len() >= 2
                    && block_w > 120.0
                    && prev.bbox.width() < block_w * 0.78
                    && ends_sentence(pt)
                    && line.bbox.left <= block_left + 0.5 * h
                    && starts_with_upper(lt);
                same_size && close_y && overlap_x && !indented_new_para && !short_prev_para
            });
        if attach {
            raw_blocks.last_mut().unwrap().push(line);
        } else {
            raw_blocks.push(vec![line]);
        }
    }

    raw_blocks
        .into_iter()
        .map(|lines| {
            let mut bbox = lines[0].bbox;
            let mut hs = Vec::with_capacity(lines.len());
            for l in &lines {
                bbox.union(l.bbox);
                if l.median_h > 0.0 {
                    hs.push(l.median_h);
                }
            }
            let median_h = median(&mut hs);
            let text = join_lines_text(&lines);
            let norm_key = normalize_header_key(&text);
            let caption = detect_caption_kind(&text);
            let is_subcaption = looks_like_subcaption(&text);
            PageBlock {
                page,
                lines,
                bbox,
                median_h,
                text,
                norm_key,
                caption,
                is_subcaption,
                is_title: false,
            }
        })
        .collect()
}

fn median(vals: &mut [f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    vals[vals.len() / 2]
}

fn join_lines_text(lines: &[Line]) -> String {
    let mut out = String::new();
    for l in lines {
        let t = expand_ligatures(l.text.trim());
        if t.is_empty() {
            continue;
        }
        append_joining_hyphen(&mut out, &t);
    }
    out
}

fn append_joining_hyphen(out: &mut String, next: &str) {
    if out.is_empty() {
        out.push_str(next);
        return;
    }
    let next_starts_lower = next.chars().next().is_some_and(|c| c.is_lowercase());
    let next_starts_upper = next.chars().next().is_some_and(|c| c.is_uppercase());
    let ends_soft_hyphen = out.ends_with('\u{00AD}');
    let ends_word_hyphen = (out.ends_with('-') || out.ends_with('\u{2010}'))
        && out.chars().rev().nth(1).is_some_and(|c| c.is_alphabetic());
    if next_starts_lower && (ends_soft_hyphen || ends_word_hyphen) {
        out.pop();
        out.push_str(next);
    } else if next_starts_upper && ends_word_hyphen {
        // Line-wrapped hyphenated compound or CamelCase name (`Tile-\nSpGEMM`,
        // `Light-\nGBM`, `Needleman-\nWunsch`): keep hyphen without inserting a space.
        out.push_str(next);
    } else {
        if !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(next);
    }
}

// ---------------------------------------------------------------------------
// ReadMode::Everything
// ---------------------------------------------------------------------------

fn plan_everything(pages: &[PageInput<'_>]) -> Vec<SpeechUnit> {
    let mut units = Vec::new();
    for (page_idx, page) in pages.iter().enumerate() {
        let lines = extract_lines(page.chars, false);
        let blocks = group_blocks(page_idx, lines);
        for block in blocks {
            let raw_clean = clean_source_text(&block.text, false);
            if !has_speakable_content(&raw_clean) {
                continue;
            }
            let span = block_span(&block);
            for raw_sent in split_sentences(&raw_clean) {
                let spoken = crate::read_math::speak_math(&raw_sent);
                if has_speakable_content(&spoken) {
                    let has_math = crate::read_math::contains_math_or_symbols(&raw_sent);
                    units.push(SpeechUnit {
                        text: spoken,
                        raw_text: raw_sent,
                        has_math,
                        page: page_idx,
                        spans: vec![span.clone()],
                        kind: UnitKind::Raw,
                    });
                }
            }
        }
    }
    units
}

// ---------------------------------------------------------------------------
// ReadMode::Content — sophisticated document-aware content extraction
// ---------------------------------------------------------------------------

fn plan_content(pages: &[PageInput<'_>]) -> Vec<SpeechUnit> {
    let mut all_blocks: Vec<Vec<PageBlock>> = pages
        .iter()
        .enumerate()
        .map(|(p, page)| group_blocks(p, extract_lines(page.chars, true)))
        .collect();

    // 1. Estimate dominant body font height across the whole document.
    let body_h = estimate_body_height(&all_blocks);

    // 2. Detect repeated running headers & footers across pages.
    let repeated_margins = detect_repeated_margins(&all_blocks, pages);

    // 3. Identify page-1 title and where main body starts on page 1.
    let mut title_bottom_p0: Option<f32> = None;
    let mut first_body_top_p0: Option<f32> = None;
    if let Some(p0_blocks) = all_blocks.first_mut() {
        let p0_h = pages[0].height.max(1.0);
        let title_idx = p0_blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                b.bbox.top < p0_h * 0.45
                    && b.median_h >= body_h * 1.22
                    && b.alpha_count() >= 4
                    && !looks_like_boilerplate(&b.text)
                    && !is_vertical_stamp(b, pages[0].width)
            })
            .max_by(|(_, a), (_, b)| a.median_h.total_cmp(&b.median_h))
            .map(|(i, _)| i);
        if let Some(ti) = title_idx {
            p0_blocks[ti].is_title = true;
            title_bottom_p0 = Some(p0_blocks[ti].bbox.bottom);
        }
        for b in p0_blocks.iter() {
            let t = b.text.trim();
            if is_abstract_heading(t)
                || (is_genuine_body_prose(b, body_h)
                    && b.word_count() >= 18
                    && !looks_like_boilerplate(t))
            {
                first_body_top_p0 = Some(first_body_top_p0.map_or(b.bbox.top, |v| v.min(b.bbox.top)));
            }
        }
    }

    // 4. Filter blocks page by page, skipping floats (figures, charts, tables,
    //    diagrams, code listings), headers/footers, equations, footnotes, and references.
    let mut kept: Vec<KeptBlock> = Vec::new();
    let mut reached_references = false;

    for (page_idx, page_blocks) in all_blocks.iter_mut().enumerate() {
        if reached_references {
            break;
        }
        let page_w = pages[page_idx].width.max(1.0);
        let page_h = pages[page_idx].height.max(1.0);

        // Dominant body column left edges on this page (for heading alignment checks).
        let body_lefts: Vec<f32> = page_blocks
            .iter()
            .filter(|b| is_genuine_body_prose(b, body_h) && b.word_count() >= 12 && !looks_like_boilerplate(&b.text))
            .map(|b| b.bbox.left)
            .collect();

        // Mark all blocks belonging to figures, charts, tables, diagrams, and
        // multi-column tabular grids on this page.
        let float_excluded = detect_float_and_table_blocks(page_blocks, body_h, page_w, &body_lefts);

        let mut skip_ccs_keywords = false;
        let block_count = page_blocks.len();

        for bi in 0..block_count {
            let b = &page_blocks[bi];
            let text = b.text.trim();
            if text.is_empty() {
                continue;
            }

            // Always keep the paper title.
            if b.is_title {
                kept.push(KeptBlock {
                    kind: UnitKind::Title,
                    text: b.text.clone(),
                    span: block_span(b),
                });
                continue;
            }

            // Stop at References / Bibliography once we've read body content.
            if is_references_heading(text) && (kept.len() >= 3 || page_idx > 0) {
                reached_references = true;
                break;
            }

            // Repeated running headers / footers.
            let top_frac = b.bbox.top / page_h;
            let bot_frac = b.bbox.bottom / page_h;
            if top_frac < 0.14 && repeated_margins.contains(&(MarginBand::Top, b.norm_key.clone())) {
                continue;
            }
            if bot_frac > 0.86 && repeated_margins.contains(&(MarginBand::Bottom, b.norm_key.clone())) {
                continue;
            }

            // Standalone page numbers in top/bottom margins.
            if (top_frac < 0.15 || bot_frac > 0.85) && is_page_number(text) {
                continue;
            }

            // Margin line numbers (e.g. draft review line numbers 1..50).
            if b.is_numbering() {
                continue;
            }

            // Rotated / vertical margin stamps (e.g. arXiv:2501.xxxxx on left margin).
            if is_vertical_stamp(b, page_w) {
                continue;
            }

            // Single-line tiny running header/footer at extreme top/bottom edge on short docs.
            if (top_frac < 0.075 || bot_frac > 0.925)
                && b.lines.len() <= 2
                && b.median_h < body_h * 0.95
                && !ends_sentence(text)
            {
                continue;
            }

            // Copyright, ACM Reference Format, DOI, permission notices, arXiv footers.
            if looks_like_boilerplate(text) {
                continue;
            }

            // CCS Concepts / Keywords metadata on page 1.
            if page_idx == 0 && is_ccs_or_keywords_heading(text) {
                skip_ccs_keywords = true;
                continue;
            }
            if skip_ccs_keywords {
                if is_section_heading(b, body_h, &body_lefts) || is_abstract_heading(text) || b.word_count() >= 25 {
                    skip_ccs_keywords = false;
                } else {
                    continue;
                }
            }

            // Front-matter between Title and Abstract on page 1.
            if page_idx == 0
                && let (Some(tb), Some(fbt)) = (title_bottom_p0, first_body_top_p0)
                && b.bbox.top >= tb - 4.0
                && b.bbox.bottom <= fbt + 4.0
                && !is_abstract_heading(text)
                && b.word_count() < 18
            {
                continue;
            }

            // Figure / Table / Chart / Diagram / Listing regions and captions.
            if float_excluded[bi] || b.caption.is_some() || b.is_subcaption || looks_like_table_footnote(text) {
                continue;
            }

            // Footnotes near the bottom of a page/column (smaller font than body).
            if bot_frac > 0.74 && b.median_h < body_h * 0.87 && b.median_h > 0.0 {
                continue;
            }

            // Code listings / pseudocode / IR blocks.
            if looks_like_code_block(b) {
                continue;
            }

            // Dense numeric tables (keep mathematical equations so Read Aloud speaks them).
            if looks_like_numeric_table(text) {
                continue;
            }

            // Legitimate section heading?
            let heading = is_section_heading(b, body_h, &body_lefts)
                || is_abstract_heading(text)
                || (b.median_h >= body_h * 1.12
                    && b.lines.len() <= 2
                    && b.word_count() <= 14
                    && !looks_like_code_line(text)
                    && has_following_body(page_blocks, bi, body_h));

            if heading {
                kept.push(KeptBlock {
                    kind: UnitKind::Heading,
                    text: b.text.clone(),
                    span: block_span(b),
                });
                continue;
            }

            // Short isolated non-sentence chart/table/diagram noise fragments.
            if is_short_noise_fragment(b, body_h, page_w) {
                continue;
            }

            // Email or URL-only lines.
            if looks_like_email_or_url_only(text) {
                continue;
            }

            // Run-in numbered subsubsection heading on the same line as the opening
            // sentence (e.g. `2.1.1 GPU Foundations. GPUs have become...`).
            if let Some((head, body)) = split_run_in_numbered_heading(text) {
                let span = block_span(b);
                kept.push(KeptBlock {
                    kind: UnitKind::Heading,
                    text: head.to_string(),
                    span: span.clone(),
                });
                kept.push(KeptBlock {
                    kind: UnitKind::Paragraph,
                    text: body.to_string(),
                    span,
                });
                continue;
            }

            kept.push(KeptBlock {
                kind: UnitKind::Paragraph,
                text: b.text.clone(),
                span: block_span(b),
            });
        }
    }

    // Fallback: if Content filtered everything out (e.g. a poster or receipt),
    // fall back to Everything so Read Aloud never stays silent.
    if kept.is_empty() {
        return plan_everything(pages);
    }

    assemble_units(kept)
}

/// Identifies blocks on a page belonging to tables, charts, figures, diagrams,
/// flowcharts, or listings so Read Content skips them cleanly.
fn detect_float_and_table_blocks(
    blocks: &[PageBlock],
    body_h: f32,
    page_w: f32,
    body_lefts: &[f32],
) -> Vec<bool> {
    let n = blocks.len();
    let mut skip = vec![false; n];

    let is_prose_boundary = |b: &PageBlock| -> bool {
        if b.is_title || b.caption.is_some() || b.is_subcaption || looks_like_table_footnote(&b.text) {
            return false;
        }
        if looks_like_code_block(b) || looks_like_numeric_table(&b.text) || looks_like_display_equation(&b.text) {
            return false;
        }
        if is_section_heading(b, body_h, body_lefts) || is_abstract_heading(&b.text) {
            return true;
        }
        if !is_genuine_body_prose(b, body_h) {
            return false;
        }
        let words = b.word_count();
        if words >= 18 {
            return true;
        }
        // Shorter body paragraphs (1-2 sentences) or full-column wrapped lines
        // (e.g. a paragraph continuing from the previous page right next to a
        // table in the adjacent column).
        let aligned = body_lefts.is_empty()
            || body_lefts.iter().any(|&l| (b.bbox.left - l).abs() <= body_h * 2.5);
        let ends_sent = b.text.trim_end().ends_with(['.', '!', '?', ':']);
        let full_col_prose = aligned && b.bbox.width() >= page_w * 0.34 && words >= 7;
        full_col_prose || (aligned && ends_sent && (words >= 10 || (b.lines.len() >= 2 && words >= 7)))
    };

    // Pass A: Multi-column tabular / chart / flowchart rows (3+ horizontally
    // disjoint non-prose cells sharing the same vertical band).
    // Track (top, bottom, left, right) so a single-column table doesn't absorb
    // prose in an adjacent column of a multi-column layout.
    let is_column_prose = |b: &PageBlock| -> bool {
        is_prose_boundary(b)
            || (is_genuine_body_prose(b, body_h)
                && !looks_like_numeric_table(&b.text)
                && b.word_count() >= 4
                && (body_lefts.is_empty()
                    || body_lefts.iter().any(|&l| (b.bbox.left - l).abs() <= body_h * 2.5)))
    };
    let mut tabular_bands: Vec<(f32, f32, f32, f32)> = Vec::new();
    for i in 0..n {
        if blocks[i].is_numbering() || is_column_prose(&blocks[i]) {
            continue;
        }
        let mut row_indices = vec![i];
        let bi = blocks[i].bbox;
        for (j, bj_blk) in blocks.iter().enumerate() {
            if j == i || bj_blk.is_numbering() || is_column_prose(bj_blk) {
                continue;
            }
            let bj = bj_blk.bbox;
            let min_h = bi.height().min(bj.height()).max(1.0);
            if bi.y_overlap(bj) >= min_h * 0.35 && bi.x_overlap(bj) <= 4.0 {
                row_indices.push(j);
            }
        }
        // 3+ distinct horizontal cells on the same y-row = table row, chart x-axis, or diagram row!
        if row_indices.len() >= 3 {
            let mut band_top = f32::INFINITY;
            let mut band_bot = f32::NEG_INFINITY;
            let mut band_left = f32::INFINITY;
            let mut band_right = f32::NEG_INFINITY;
            for idx in row_indices {
                skip[idx] = true;
                band_top = band_top.min(blocks[idx].bbox.top);
                band_bot = band_bot.max(blocks[idx].bbox.bottom);
                band_left = band_left.min(blocks[idx].bbox.left);
                band_right = band_right.max(blocks[idx].bbox.right);
            }
            tabular_bands.push((band_top, band_bot, band_left, band_right));
        }
    }

    // Absorb table header / label blocks sitting directly above or below a tabular band
    // within the same horizontal span (tight horizontal margin so column gutters aren't crossed).
    if !tabular_bands.is_empty() {
        let mut changed = true;
        while changed {
            changed = false;
            for i in 0..n {
                if skip[i] || blocks[i].is_title || is_column_prose(&blocks[i]) {
                    continue;
                }
                let b = blocks[i].bbox;
                let near_band = tabular_bands.iter().any(|&(t, bot, l, r)| {
                    b.bottom >= t - body_h * 3.0
                        && b.top <= bot + body_h * 3.0
                        && b.right >= l - body_h
                        && b.left <= r + body_h
                });
                if near_band {
                    skip[i] = true;
                    tabular_bands.push((b.top, b.bottom, b.left, b.right));
                    changed = true;
                }
            }
        }
    }

    // Pass B: Caption-anchored float regions (Figures, Charts, Tables, Listings).
    for (ci, cap) in blocks.iter().enumerate() {
        let Some(kind) = cap.caption else { continue };
        skip[ci] = true;
        let cap_box = cap.bbox;
        let full_width = cap_box.width() > page_w * 0.50
            || (cap_box.left < page_w * 0.45 && cap_box.right > page_w * 0.55);
        let in_float_x = |b: BBox| -> bool {
            full_width || b.x_overlap(cap_box) > 0.0
        };

        // Sweep UPWARD from the caption (figures, charts, diagrams, code listings,
        // and bottom-captioned tables all live above their caption).
        let mut upper_limit = 0.0f32;
        for b in blocks {
            if is_prose_boundary(b) && in_float_x(b.bbox) && b.bbox.bottom <= cap_box.top + 4.0 {
                upper_limit = upper_limit.max(b.bbox.bottom);
            }
        }
        // Only sweep up to 420pt above caption (typical half-page figure/table max) unless
        // bounded closer by a body prose paragraph.
        let floor_top = (cap_box.top - 420.0).max(upper_limit - 2.0);
        for (i, b) in blocks.iter().enumerate() {
            if skip[i] || b.is_title || is_prose_boundary(b) {
                continue;
            }
            if in_float_x(b.bbox) && b.bbox.top >= floor_top && b.bbox.bottom <= cap_box.top + 8.0 {
                skip[i] = true;
            }
        }

        // For Tables and Listings (which may be top-captioned) and table footnotes
        // right below any caption, also sweep DOWNWARD until the next body prose paragraph.
        let mut lower_limit = f32::INFINITY;
        for b in blocks {
            if is_prose_boundary(b) && in_float_x(b.bbox) && b.bbox.top >= cap_box.bottom - 4.0 {
                lower_limit = lower_limit.min(b.bbox.top);
            }
        }
        let max_down = match kind {
            CaptionKind::Table | CaptionKind::Listing => 360.0,
            CaptionKind::Figure => 60.0, // catch figure footnotes/sub-notes directly beneath
        };
        let ceil_bot = (cap_box.bottom + max_down).min(lower_limit + 2.0);
        for (i, b) in blocks.iter().enumerate() {
            if skip[i] || b.is_title || is_prose_boundary(b) {
                continue;
            }
            if in_float_x(b.bbox) && b.bbox.top >= cap_box.bottom - 4.0 && b.bbox.bottom <= ceil_bot {
                if kind == CaptionKind::Figure && !looks_like_table_footnote(&b.text) && !b.is_subcaption {
                    continue;
                }
                skip[i] = true;
            }
        }
    }

    skip
}

fn is_genuine_body_prose(b: &PageBlock, body_h: f32) -> bool {
    if b.median_h < body_h * 0.86 || b.median_h > body_h * 1.18 {
        return false;
    }
    let non_ws = b.text.chars().filter(|c| !c.is_whitespace()).count();
    if non_ws == 0 {
        return false;
    }
    // Count regular Latin prose letters (excluding Unicode math italic/bold letters
    // `U+1D400..=U+1D7FF` and formal math operators so denotational semantics /
    // identity boxes inside figures are not mistaken for body prose paragraphs).
    let mut prose_alpha = 0usize;
    let mut math_syms = 0usize;
    for c in b.text.chars() {
        let cp = c as u32;
        if (0x1D400..=0x1D7FF).contains(&cp)
            || matches!(
                c,
                '⊕' | '⊗' | '⊖' | '⊙' | '≤' | '≥' | '≠' | '∑' | '∏' | '∫' | '∀' | '∃' | '∈' | '→' | '↦' | '⊤' | '⊥' | 'λ' | '𝜆' | 'τ' | '𝜏' | 'σ' | '𝜎' | '='
            )
        {
            math_syms += 1;
        } else if c.is_alphabetic() {
            prose_alpha += 1;
        }
    }
    prose_alpha * 100 / non_ws >= 50 && math_syms * 100 / non_ws < 25
}

struct KeptBlock {
    kind: UnitKind,
    text: String,
    span: SpeechSpan,
}

fn assemble_units(blocks: Vec<KeptBlock>) -> Vec<SpeechUnit> {
    struct MergedBlock {
        kind: UnitKind,
        text: String,
        spans: Vec<SpeechSpan>,
    }

    let mut merged: Vec<MergedBlock> = Vec::with_capacity(blocks.len());
    for blk in blocks {
        let can_merge = blk.kind == UnitKind::Paragraph
            && merged.last().is_some_and(|prev| {
                prev.kind == UnitKind::Paragraph && continues_sentence(&prev.text, &blk.text)
            });
        if can_merge {
            let prev = merged.last_mut().unwrap();
            append_joining_hyphen(&mut prev.text, blk.text.trim());
            merge_span(&mut prev.spans, blk.span);
        } else {
            merged.push(MergedBlock { kind: blk.kind, text: blk.text, spans: vec![blk.span] });
        }
    }

    let mut units = Vec::new();
    for blk in merged {
        let mut raw_clean = clean_source_text(&blk.text, true);
        if blk.kind == UnitKind::Heading {
            raw_clean = strip_leading_section_number(&raw_clean).to_string();
        }
        if !has_speakable_content(&raw_clean) {
            continue;
        }
        let first_page = blk.spans.first().map_or(0, |s| s.page);
        match blk.kind {
            UnitKind::Title | UnitKind::Heading => {
                let spoken = crate::read_math::speak_math(&raw_clean);
                if !has_speakable_content(&spoken) {
                    continue;
                }
                let has_math = crate::read_math::contains_math_or_symbols(&raw_clean);
                units.push(SpeechUnit {
                    text: spoken,
                    raw_text: raw_clean,
                    has_math,
                    page: first_page,
                    spans: blk.spans,
                    kind: blk.kind,
                });
            }
            UnitKind::Paragraph | UnitKind::Raw => {
                let sentences = split_sentences(&raw_clean);
                let total_sents = sentences.len().max(1);
                for (si, raw_sent) in sentences.into_iter().enumerate() {
                    let spoken = crate::read_math::speak_math(&raw_sent);
                    if !has_speakable_content(&spoken) {
                        continue;
                    }
                    let has_math = crate::read_math::contains_math_or_symbols(&raw_sent);
                    let spans = slice_spans_for_sentence(&blk.spans, si, total_sents);
                    let page = spans.first().map_or(first_page, |s| s.page);
                    units.push(SpeechUnit {
                        text: spoken,
                        raw_text: raw_sent,
                        has_math,
                        page,
                        spans,
                        kind: blk.kind,
                    });
                }
            }
        }
    }
    units
}

fn slice_spans_for_sentence(spans: &[SpeechSpan], si: usize, total: usize) -> Vec<SpeechSpan> {
    if total <= 1 || spans.is_empty() {
        return spans.to_vec();
    }
    let total_rects: usize = spans.iter().map(|s| s.rects.len()).sum();
    if total_rects <= 1 {
        return spans.to_vec();
    }
    let lo = (si * total_rects) / total;
    let hi = (((si + 1) * total_rects) / total).max(lo + 1).min(total_rects);

    let mut out = Vec::new();
    let mut cursor = 0usize;
    for s in spans {
        let len = s.rects.len();
        let s_lo = lo.saturating_sub(cursor).min(len);
        let s_hi = hi.saturating_sub(cursor).min(len);
        if s_hi > s_lo {
            let char_len = s.char_end.saturating_sub(s.char_start);
            let c_lo = s.char_start + (s_lo * char_len) / len.max(1);
            let c_hi = (s.char_start + (s_hi * char_len) / len.max(1)).max(c_lo + 1).min(s.char_end);
            out.push(SpeechSpan {
                page: s.page,
                rects: s.rects[s_lo..s_hi].to_vec(),
                char_start: c_lo,
                char_end: c_hi,
            });
        }
        cursor += len;
    }
    if out.is_empty() { spans.to_vec() } else { out }
}

fn merge_span(spans: &mut Vec<SpeechSpan>, next: SpeechSpan) {
    if let Some(last) = spans.last_mut()
        && last.page == next.page
    {
        last.rects.extend(next.rects);
        last.char_start = last.char_start.min(next.char_start);
        last.char_end = last.char_end.max(next.char_end);
    } else {
        spans.push(next);
    }
}

fn block_span(block: &PageBlock) -> SpeechSpan {
    let char_start = block.lines.iter().map(|l| l.char_start).min().unwrap_or(0);
    let char_end = block.lines.iter().map(|l| l.char_end).max().unwrap_or(0);
    let rects: Vec<[f32; 4]> = block.lines.iter().map(|l| l.bbox.to_arr()).collect();
    SpeechSpan { page: block.page, rects, char_start, char_end }
}

// ---------------------------------------------------------------------------
// Document-wide & block-level classifiers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum MarginBand {
    Top,
    Bottom,
}

fn estimate_body_height(all_blocks: &[Vec<PageBlock>]) -> f32 {
    let mut bins: HashMap<i32, usize> = HashMap::new();
    for page_blocks in all_blocks {
        for b in page_blocks {
            if b.median_h <= 1.0 || b.median_h > 40.0 || b.is_numbering() {
                continue;
            }
            let alpha = b.alpha_count();
            if alpha < 10 {
                continue;
            }
            let bin = (b.median_h * 2.0).round() as i32;
            *bins.entry(bin).or_insert(0) += alpha;
        }
    }
    bins.into_iter()
        .max_by_key(|&(_, weight)| weight)
        .map(|(bin, _)| bin as f32 * 0.5)
        .unwrap_or(10.0)
}

fn detect_repeated_margins(
    all_blocks: &[Vec<PageBlock>],
    pages: &[PageInput<'_>],
) -> HashSet<(MarginBand, String)> {
    if pages.len() < 2 {
        return HashSet::new();
    }
    let mut counts: HashMap<(MarginBand, String), HashSet<usize>> = HashMap::new();
    for (p, page_blocks) in all_blocks.iter().enumerate() {
        let h = pages[p].height.max(1.0);
        for b in page_blocks {
            if b.norm_key.is_empty() || b.lines.len() > 3 {
                continue;
            }
            if b.bbox.top / h < 0.14 {
                counts.entry((MarginBand::Top, b.norm_key.clone())).or_default().insert(p);
            }
            if b.bbox.bottom / h > 0.86 {
                counts.entry((MarginBand::Bottom, b.norm_key.clone())).or_default().insert(p);
            }
        }
    }
    counts
        .into_iter()
        .filter(|(_, seen_pages)| seen_pages.len() >= 2)
        .map(|(k, _)| k)
        .collect()
}

fn normalize_header_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for c in text.chars() {
        if c.is_ascii_digit() {
            if !out.ends_with('#') {
                out.push('#');
            }
            prev_space = false;
        } else if c.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn is_page_number(text: &str) -> bool {
    let t = text.trim().trim_matches(|c: char| matches!(c, '-' | '–' | '—' | '[' | ']' | '(' | ')' | ' '));
    if t.is_empty() {
        return false;
    }
    if t.len() <= 5 && t.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("page").or_else(|| lower.strip_prefix("p.")) {
        let rest = rest.trim();
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '/' || c == ' ' || c == 'o' || c == 'f') {
            return true;
        }
    }
    if let Some((a, b)) = lower.split_once('/').or_else(|| lower.split_once(" of "))
        && !a.trim().is_empty()
        && !b.trim().is_empty()
        && a.trim().chars().all(|c| c.is_ascii_digit())
        && b.trim().chars().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    t.len() <= 6 && lower.chars().all(|c| matches!(c, 'i' | 'v' | 'x'))
}

fn is_vertical_stamp(b: &PageBlock, page_w: f32) -> bool {
    b.bbox.width() < page_w * 0.06 && b.bbox.height() > b.bbox.width() * 2.5
}

fn detect_caption_kind(text: &str) -> Option<CaptionKind> {
    let lower = text.trim().to_ascii_lowercase();
    let checks: &[(&[&str], CaptionKind)] = &[
        (&["figure ", "fig. ", "fig ", "chart ", "plot ", "diagram ", "graph "], CaptionKind::Figure),
        (&["table ", "tab. ", "tab "], CaptionKind::Table),
        (&["listing ", "algorithm ", "alg. ", "alg ", "code "], CaptionKind::Listing),
    ];
    for &(prefixes, kind) in checks {
        for &prefix in prefixes {
            if let Some(rest) = lower.strip_prefix(prefix) {
                let rest = rest.trim_start();
                let mut chars = rest.chars();
                let first = chars.next();
                if first.is_some_and(|c| c.is_ascii_digit() || c == 's') {
                    // Require caption punctuation (`.` `:` `—` `–`) or short label right after the number
                    // so prose like "Figure 2c provides the complete lowering..." is NOT treated as a caption!
                    let after_num = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '.');
                    let has_caption_delim = rest
                        .split_whitespace()
                        .next()
                        .is_some_and(|tok| tok.ends_with('.') || tok.ends_with(':'))
                        || after_num.starts_with(':')
                        || after_num.starts_with(" —")
                        || after_num.starts_with(" –")
                        || after_num.starts_with(" -");
                    if has_caption_delim {
                        return Some(kind);
                    }
                }
            }
        }
    }
    None
}

fn looks_like_subcaption(text: &str) -> bool {
    let t = text.trim();
    let bytes = t.as_bytes();
    bytes.len() >= 5
        && bytes[0] == b'('
        && bytes[1].is_ascii_lowercase()
        && bytes[2] == b')'
        && bytes[3] == b' '
        && t.split_whitespace().count() <= 16
}

fn looks_like_table_footnote(text: &str) -> bool {
    let t = text.trim();
    t.starts_with('†') || t.starts_with('‡') || t.starts_with('§') || t.starts_with("* ")
}

fn prose_word_count(line: &str) -> usize {
    const CODE_KW: &[&str] = &[
        "if", "else", "for", "while", "return", "int", "double", "float", "void", "bool", "char",
        "const", "auto", "let", "fn", "def", "var", "mut", "pub", "struct", "class", "index",
        "then", "yield", "true", "false", "null", "none", "br", "cond", "args", "iter", "step",
    ];
    line.split_whitespace()
        .filter(|w| {
            let clean = w.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '(' | ')' | '"' | '\''));
            clean.len() >= 2
                && clean.chars().all(|c| c.is_ascii_alphabetic())
                && !CODE_KW.contains(&clean.to_ascii_lowercase().as_str())
        })
        .count()
}

fn looks_like_code_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    // Line-numbered code/IR (`1 %x = ...`, `3 %b_4 = ...`, `2...`, `10 }`)
    let mut parts = t.splitn(2, ' ');
    if let (Some(first), Some(rest)) = (parts.next(), parts.next())
        && first.len() <= 3
        && first.chars().all(|c| c.is_ascii_digit())
        && (rest.starts_with('%')
            || rest.starts_with("//")
            || rest.starts_with("/*")
            || rest.starts_with('}')
            || rest.starts_with('^')
            || rest.contains(" = ")
            || rest.contains("->"))
    {
        return true;
    }
    // Unambiguous code line prefixes (comments, SSA assignment, basic-block labels, preprocessor).
    if t.starts_with("//")
        || t.starts_with("/*")
        || t.starts_with("^bb")
        || t.starts_with("#include")
        || (t.starts_with('%') && t.contains('='))
    {
        return true;
    }
    // Normal prose sentences frequently mention inline identifiers like `scf.while`,
    // `linalg.generic`, or `arith.mulf`. Never treat a line with >= 3 real English
    // prose words as a code listing line!
    if prose_word_count(t) >= 3 {
        return false;
    }
    const CODE_MARKERS: &[&str] = &[
        "scf.", "memref.", "vector.", "arith.", "linalg.", "func.", "llvm.", "^bb", "// ", "/*", "*/", "&&", "||",
        "-> (", "=> {", "};", ": index", ": f64", ": f32", ": i32", ": i64", "#include", "std::", "def ", "fn ",
        "struct ", "public ", "private ", "static ",
    ];
    if CODE_MARKERS.iter().any(|m| t.contains(m)) {
        return true;
    }
    // Multiple `%var` SSA identifiers on a short non-prose line.
    let ssa_vars = t.split_whitespace().filter(|w| w.starts_with('%') && w.len() >= 2).count();
    ssa_vars >= 2
}

fn looks_like_code_block(b: &PageBlock) -> bool {
    if b.lines.is_empty() {
        return false;
    }
    let code_lines = b.lines.iter().filter(|l| looks_like_code_line(&l.text)).count();
    if code_lines > 0 && code_lines * 2 >= b.lines.len() {
        return true;
    }
    // Single-line code snippets or type-grammar blocks (`TimeInv2D: [[ Number ]] -> Kernel2D`).
    let t = b.text.trim();
    if t.contains("->") && (t.contains("[[") || t.contains(": [") || t.contains('%')) {
        return true;
    }
    // Lines like `2...` or `10 } 11...`
    if t.split_whitespace().all(|w| {
        w.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '{' | '}' | '(' | ')' | ';' | ','))
    }) {
        return true;
    }
    false
}

fn looks_like_pseudocode_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || ends_sentence(t) || t.contains(". ") {
        return false;
    }
    // Algorithm header or call like `Short-Graph(G, w, s)` or `Dijkstra(G, w, s)`.
    if t.ends_with(')')
        && let Some(paren) = t.find('(')
    {
        let head = t[..paren].trim();
        if !head.is_empty()
            && !head.contains(' ')
            && head.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && head.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return true;
        }
    }
    let prose_words = prose_word_count(t);
    // Short assignment statement (`E^{s} = ∅`, `v.N = 0`, `(d_{s}, π_{s}) = Dijkstra(...)`),
    // excluding wrapped English prose lines containing inline equations (`where α = 0.01 and β = 0.9 are the`).
    if (t.contains(" = ") || t.contains(" == ")) && prose_words <= 4 && t.split_whitespace().count() <= 14 {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    let starts_kw = lower.starts_with("for each ")
        || lower.starts_with("for all ")
        || lower.starts_with("while ")
        || lower.starts_with("return ")
        || lower.starts_with("if ")
        || lower.starts_with("else")
        || lower.starts_with("sort ")
        || lower.starts_with("build ");
    if !starts_kw || prose_words > 4 {
        return false;
    }
    // Require genuine mathematical/pseudocode structure (operators, scripts,
    // brackets, member-dot identifiers like `G.V`/`v.d`, or very short keyword line
    // like `return nil`) so wrapped prose lines in any paper are never split.
    let has_math_or_member = t.contains("^{")
        || t.contains("_{")
        || t.chars().any(|c| {
            matches!(
                c,
                '=' | '∈' | '∉' | '≤' | '≥' | '≠' | '<' | '>' | '∞' | '∅' | '∪' | '∩' | '[' | ']' | '(' | ')' | 'π' | 'δ'
            )
        })
        || has_member_dot_ident(t);
    has_math_or_member || prose_words <= 2
}

fn has_member_dot_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i] == b'.'
            && bytes[i - 1].is_ascii_alphabetic()
            && bytes[i + 1].is_ascii_alphabetic()
            && (i < 2 || !bytes[i - 2].is_ascii_alphanumeric())
            && (i + 2 >= bytes.len() || !bytes[i + 2].is_ascii_alphanumeric())
        {
            return true;
        }
    }
    false
}

fn looks_like_display_equation(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let tokens: Vec<&str> = t.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }
    // Count real English words (>= 3 ASCII letters) vs math/symbol tokens.
    let english_words = tokens
        .iter()
        .filter(|w| {
            let clean = w.trim_matches(|c: char| !c.is_alphanumeric());
            clean.len() >= 3 && clean.chars().all(|c| c.is_ascii_alphabetic())
        })
        .count();
    let math_chars = t
        .chars()
        .filter(|&c| {
            let cp = c as u32;
            (0x1D400..=0x1D7FF).contains(&cp)
                || matches!(
                    c,
                    '=' | '+' | '−' | '×' | '·' | '⊗' | '⊕' | '⊖' | '≤' | '≥' | '≠' | '∑' | '∏' | '∫' | '∀' | '∃' | '∈' | '∉' | '∪' | '∩' | '⊂' | '⊆' | '∅' | '∞' | '→' | '↦' | '⊤' | '⊥' | 'λ' | 'τ' | 'σ' | 'α' | 'β' | 'γ' | 'δ' | 'π' | '|'
                )
        })
        .count()
        + usize::from(t.contains("^{"))
        + usize::from(t.contains("_{"));
    // Standalone formula or assignment: math symbols present and very few prose words.
    (math_chars >= 2 && english_words <= 3 && tokens.len() <= 24)
        || (t.contains(" = ") && english_words <= 2 && tokens.len() <= 12)
}

fn looks_like_boilerplate(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "permission to make digital",
        "acm reference format",
        "copyright held by",
        "all rights reserved",
        "https://doi.org/",
        "http://dx.doi.org/",
        "10.1145/",
        "10.1109/",
        "creative commons attribution",
        "licensed under a creative commons",
        "this work is licensed under",
        "artifacts available",
        "artifacts evaluated",
        "results reproduced",
        "preprint. under review",
        "arxiv:",
        "isbn ",
        "issn ",
        "© 19",
        "© 20",
        "copyright ©",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

fn is_ccs_or_keywords_heading(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.starts_with("ccs concepts")
        || lower.starts_with("keywords")
        || lower.starts_with("index terms")
        || lower.starts_with("acm classification")
}

fn is_abstract_heading(text: &str) -> bool {
    let lower = text.trim().trim_end_matches([':', '.']).to_ascii_lowercase();
    lower == "abstract" || lower.starts_with("abstract ") || lower.starts_with("abstract—") || lower.starts_with("abstract:")
}

fn is_references_heading(text: &str) -> bool {
    let lower = text.trim().trim_end_matches([':', '.']).to_ascii_lowercase();
    let stripped = lower.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ' ');
    matches!(stripped, "references" | "bibliography" | "works cited")
}

/// Parses a leading section/subsection/subsubsection number (`1`, `2.1`, `2.1.1`,
/// `7.5.2`, `A.1`, `IV.`) and returns `(is_hierarchical, rest_of_heading)`.
fn parse_section_number_prefix(text: &str) -> Option<(bool, &str)> {
    let t = text.trim();
    let mut parts = t.splitn(2, char::is_whitespace);
    let num = parts.next()?;
    let rest = parts.next()?.trim_start();
    if rest.is_empty() || num.ends_with([')', ',', ':', ';', '%']) {
        return None;
    }
    let had_dot = num.ends_with('.');
    let core = num.strip_suffix('.').unwrap_or(num);
    if core.is_empty() || core.len() > 9 {
        return None;
    }
    let is_hierarchical = if core.contains('.') {
        let segs: Vec<&str> = core.split('.').collect();
        if segs.len() < 2 || segs.len() > 4 {
            return None;
        }
        let first_ok = (segs[0].len() == 1 && segs[0].chars().all(|c| c.is_ascii_uppercase()))
            || (!segs[0].is_empty()
                && segs[0].len() <= 2
                && segs[0].chars().all(|c| c.is_ascii_digit()));
        let rest_ok = segs[1..].iter().all(|s| !s.is_empty() && s.len() <= 2 && s.chars().all(|c| c.is_ascii_digit()));
        if !(first_ok && rest_ok) {
            return None;
        }
        true
    } else if core.chars().all(|c| c.is_ascii_digit()) {
        let val: u32 = core.parse().ok()?;
        if !(1..=39).contains(&val) {
            return None;
        }
        false
    } else if core.len() <= 5 && core.chars().all(|c| matches!(c, 'I' | 'V' | 'X')) {
        // Avoid matching the English pronoun `I` unless followed by a dot (`I. Introduction`).
        if core == "I" && !had_dot {
            return None;
        }
        false
    } else {
        return None;
    };

    // Heading title must begin with an uppercase letter (not a lowercase word or math operator).
    let first_ch = rest.chars().next()?;
    if !first_ch.is_uppercase() {
        return None;
    }
    Some((is_hierarchical, rest))
}

/// Strips the leading section/subsection number from a spoken heading so Read Aloud
/// reads "Background and Motivation" instead of "2 Background and Motivation" or
/// "2.1.1 GPU Foundations".
fn strip_leading_section_number(heading: &str) -> &str {
    match parse_section_number_prefix(heading) {
        Some((_, rest)) => rest,
        None => heading.trim(),
    }
}

/// True when a single visual line looks like a standalone numbered section,
/// subsection, or subsubsection heading (`1 Introduction`, `2.1 Preliminaries`,
/// `2.1.1 GPU Foundations.`).
fn looks_like_numbered_heading_line(line: &str) -> bool {
    let t = line.trim();
    if looks_like_code_line(t) || looks_like_display_equation(t) {
        return false;
    }
    let Some((is_hier, rest)) = parse_section_number_prefix(t) else {
        return false;
    };
    let words: Vec<&str> = rest.split_whitespace().collect();
    if words.is_empty() || words.len() > 11 {
        return false;
    }
    // Reject obvious metric/measurement fragments (`2.5 GFLOPS`, `16 KB`).
    if words.len() == 1 && matches!(words[0].trim_end_matches('.'), "GFLOPS" | "FLOPS" | "GB" | "MB" | "KB" | "TB" | "ms" | "ns" | "MHz" | "GHz" | "SM" | "SMs" | "K" | "M" | "B") {
        return false;
    }
    // Standalone headings never contain an internal sentence break (`. ` followed by
    // another sentence); run-in headings are handled separately by `split_run_in_numbered_heading`.
    let without_trailing_dot = rest.strip_suffix('.').unwrap_or(rest);
    if without_trailing_dot.contains(". ") {
        return false;
    }
    // For simple integer prefixes (`1 Introduction`), don't match ordinary sentences
    // ending with a period (`2 GPUs are used in our evaluation.`) unless hierarchical (`2.1.1 GPU Foundations.`).
    if !is_hier && ends_sentence(t) {
        return false;
    }
    true
}

/// Splits a run-in numbered heading like `2.1.1 GPU Foundations. GPUs have become...`
/// into `("2.1.1 GPU Foundations.", "GPUs have become...")`.
fn split_run_in_numbered_heading(text: &str) -> Option<(&str, &str)> {
    let t = text.trim();
    let (is_hier, rest) = parse_section_number_prefix(t)?;
    if !is_hier {
        return None;
    }
    let dot_pos = rest.find(". ")?;
    let title = &rest[..dot_pos];
    let body = rest[dot_pos + 2..].trim_start();
    let title_words = title.split_whitespace().count();
    if title_words == 0 || title_words > 9 || body.is_empty() {
        return None;
    }
    if !body.chars().next().is_some_and(|c| c.is_uppercase()) {
        return None;
    }
    let prefix_len = t.len() - rest.len();
    let head = &t[..prefix_len + dot_pos + 1];
    Some((head, body))
}

fn is_section_heading(b: &PageBlock, body_h: f32, body_lefts: &[f32]) -> bool {
    let t = b.text.trim();
    if b.lines.len() > 2 || b.word_count() > 14 || b.median_h < body_h * 0.94 || b.caption.is_some() {
        return false;
    }
    if looks_like_code_line(t) || looks_like_display_equation(t) {
        return false;
    }
    // Numbered section/subsection/subsubsection heading:
    // "1 Introduction", "2.1 Preliminaries", "2.1.1 GPU Foundations.", "A.1 Proof", "IV. Evaluation"
    if let Some((is_hier, rest)) = parse_section_number_prefix(t) {
        let without_trailing_dot = rest.strip_suffix('.').unwrap_or(rest);
        if !without_trailing_dot.contains(". ") && (is_hier || !ends_sentence(t)) {
            return true;
        }
    }
    let lower = t.trim_end_matches([':', '.']).to_ascii_lowercase();
    const KNOWN_HEADINGS: &[&str] = &[
        "introduction",
        "background",
        "motivation",
        "overview",
        "preliminaries",
        "problem formulation",
        "problem statement",
        "notation",
        "methodology",
        "method",
        "methods",
        "materials and methods",
        "design",
        "architecture",
        "implementation",
        "setup",
        "experimental setup",
        "evaluation",
        "experiments",
        "experimental results",
        "empirical results",
        "results",
        "findings",
        "analysis",
        "theoretical analysis",
        "case study",
        "ablation study",
        "discussion",
        "limitations",
        "related work",
        "conclusion",
        "conclusions",
        "future work",
        "summary",
        "broader impact",
        "ethics statement",
        "acknowledgments",
        "acknowledgements",
        "funding",
        "data availability",
        "author contributions",
        "supplementary material",
        "proofs",
        "appendix",
    ];
    if KNOWN_HEADINGS.contains(&lower.as_str()) {
        return true;
    }
    let aligned = body_lefts.iter().any(|&l| (b.bbox.left - l).abs() <= 14.0);
    aligned && b.median_h >= body_h * 1.12 && b.word_count() >= 2 && !ends_sentence(t)
}

fn has_following_body(blocks: &[PageBlock], idx: usize, body_h: f32) -> bool {
    let cur = &blocks[idx];
    blocks[idx + 1..].iter().take(3).any(|next| {
        next.word_count() >= 10
            && is_genuine_body_prose(next, body_h)
            && next.bbox.x_overlap(cur.bbox) > 0.0
    })
}

fn is_short_noise_fragment(b: &PageBlock, body_h: f32, page_w: f32) -> bool {
    let t = b.text.trim();
    // Preserve mathematical equations, asymptotic expressions, and clean pseudocode statements.
    if looks_like_display_equation(t) || looks_like_pseudocode_line(t) {
        return false;
    }
    let words = b.word_count();
    let has_period = ends_sentence(t);
    // Standalone number or metric label (`304.`, `746.`, `1458.`, `Insn.`, `1.08×`).
    let alpha = b.alpha_count();
    if alpha <= 4 && words <= 2 {
        return true;
    }
    // Circled numbers or chart config ticks (`Baseline ① ② ③ ④ ⑤ ⑥ ⑦ ⑧ Configuration`).
    if t.chars().any(|c| ('\u{2460}'..='\u{2473}').contains(&c)) {
        return true;
    }
    // Short non-sentence label with narrow width or smaller font (chart/table/diagram labels).
    if words <= 6
        && b.lines.len() <= 2
        && !has_period
        && (b.bbox.width() < page_w * 0.28 || b.median_h < body_h * 0.94)
    {
        return true;
    }
    // Flowchart decision-box questions (`Is 2D Recurrence?`, `Is Ring?`).
    if words <= 4 && t.ends_with('?') && b.bbox.width() < page_w * 0.26 {
        return true;
    }
    false
}

fn looks_like_numeric_table(text: &str) -> bool {
    if looks_like_display_equation(text) {
        return false;
    }
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() < 4 {
        return false;
    }
    let non_ws: usize = text.chars().filter(|c| !c.is_whitespace()).count();
    if non_ws == 0 {
        return false;
    }
    let digits: usize = text.chars().filter(char::is_ascii_digit).count();
    if digits >= 6 && digits * 100 / non_ws >= 42 {
        return true;
    }
    // Table metric header/data rows (e.g. "Implementation Melem/s × Melem/s × parasail_striped 2611.8 ...").
    let numeric_tokens = tokens
        .iter()
        .filter(|w| {
            let clean = w.trim_matches(|c: char| matches!(c, '(' | ')' | '%' | '×' | ',' | '.' | 's' | 'x'));
            !clean.is_empty() && clean.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-')
        })
        .count();
    numeric_tokens >= 3 && numeric_tokens * 100 / tokens.len() >= 30
}

fn looks_like_email_or_url_only(text: &str) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    !tokens.is_empty()
        && tokens.iter().all(|t| {
            t.contains('@')
                || t.starts_with("http://")
                || t.starts_with("https://")
                || t.starts_with("www.")
        })
}

fn ends_sentence(s: &str) -> bool {
    let t = s.trim_end_matches(['"', '\'', '”', '’', ')', ']']);
    t.ends_with('.') || t.ends_with('!') || t.ends_with('?')
}

fn starts_with_upper(s: &str) -> bool {
    s.chars().find(|c| c.is_alphabetic()).is_some_and(|c| c.is_uppercase())
}

fn continues_sentence(prev: &str, next: &str) -> bool {
    let p = prev.trim_end();
    let n = next.trim_start();
    if p.is_empty() || n.is_empty() {
        return false;
    }
    if ends_sentence(p) || p.ends_with(':') {
        return false;
    }
    // Keep individual pseudocode statements separated so each line is read with a natural pause.
    if looks_like_pseudocode_line(p) || looks_like_pseudocode_line(n) {
        return false;
    }
    let next_first = n.chars().next().unwrap();
    next_first.is_lowercase()
        || looks_like_display_equation(n)
        || p.ends_with('-')
        || p.ends_with('\u{00AD}')
        || p.ends_with(',')
        || p.ends_with(';')
}

// ---------------------------------------------------------------------------
// Comprehensive citation stripping & speech text normalization
// ---------------------------------------------------------------------------

fn expand_ligatures(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{FB00}' => out.push_str("ff"),
            '\u{FB01}' => out.push_str("fi"),
            '\u{FB02}' => out.push_str("fl"),
            '\u{FB03}' => out.push_str("ffi"),
            '\u{FB04}' => out.push_str("ffl"),
            '\u{00A0}' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// Cleans extracted source text (ligatures, citations in Content mode, stray PDF
/// glyphs, dashes, quotes) while preserving mathematical symbols and geometric
/// `^{...}` / `_{...}` markers for either deterministic or hybrid-LLM verbalization.
fn clean_source_text(raw: &str, strip_citations: bool) -> String {
    // Normalize Unicode Mathematical Alphanumeric letters (e.g. `𝐴`, `𝐵`, `𝐶`, `𝑥`)
    // and LaTeX combining solidus sequences upfront so both deterministic and
    // Hybrid AI modes see clean letters instead of `U+1D434` codepoints.
    let expanded = crate::read_math::normalize_math_unicode(&expand_ligatures(raw));
    let mut s = if strip_citations {
        strip_all_citations(&expanded)
    } else {
        expanded
    };
    // Strip Unicode tall-matrix bracket pieces (both standard U+239B..=U+23B3 and
    // Adobe/LaTeX PUA U+E000..=U+F8FF), box-drawing chars, QED squares, and stray
    // ToUnicode summation artifacts (`˝`) that TTS should never try to read.
    s = s
        .chars()
        .filter(|&c| {
            let cp = c as u32;
            !(0x239B..=0x23B3).contains(&cp)
                && !(0x2500..=0x257F).contains(&cp)
                && !(0xE000..=0xF8FF).contains(&cp)
                && !matches!(c, '□' | '■' | '∎' | '˝')
        })
        .collect();
    s = replace_en_dashes(&s);
    s = s
        .replace('—', ", ")
        .replace(['•', '▪', '◦', '‣'], " ")
        .replace(['“', '”'], "\"")
        .replace(['‘', '’'], "'");

    // Remove empty parens or brackets left behind after stripping citations.
    loop {
        let next = s
            .replace("()", "")
            .replace("( )", "")
            .replace("(,)", "")
            .replace("(;)", "")
            .replace("[]", "");
        if next == s {
            break;
        }
        s = next;
    }

    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space && !out.ends_with('(') {
                out.push(' ');
                prev_space = true;
            }
        } else {
            if matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')') && out.ends_with(' ') {
                out.pop();
            }
            out.push(c);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
fn normalize_speech_text(raw: &str, strip_citations: bool) -> String {
    let cleaned = clean_source_text(raw, strip_citations);
    crate::read_math::speak_math(&cleaned)
}

/// Replaces en-dash (`–`) with `" to "` only for numeric ranges (`15–20`, `1.5–2.0`),
/// and with `"-"` between words/names (`Needleman–Wunsch` → `Needleman-Wunsch`,
/// `VecRec–generated` → `VecRec-generated`).
fn replace_en_dashes(s: &str) -> String {
    if !s.contains('–') {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        if c == '–' {
            let prev_digit = chars[..i].iter().rev().find(|ch| !ch.is_whitespace()).is_some_and(char::is_ascii_digit);
            let next_digit = chars[i + 1..].iter().find(|ch| !ch.is_whitespace()).is_some_and(char::is_ascii_digit);
            if prev_digit && next_digit {
                out.push_str(" to ");
            } else {
                out.push('-');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Strips all inline citation styles while preserving normal prose & array/math syntax:
/// - numeric brackets: `[1]`, `[1, 2, 5]`, `[1–4]`, `[3; 7–9]`
/// - BibTeX / author-year brackets: `[Kjo17]`, `[Smi24, Jon23]`, `[Smith et al. 2024]`
/// - parenthetical author-year citations: `(Smith, 2024)`, `(Smith et al., 2024; Lee 2021)`,
///   `(see Kjolstad et al., 2017)`, `(e.g., Smith 2020)`
/// - year-only citations right after an author name: `Blelloch (1990)` → `Blelloch`,
///   `Smith et al. (2024)` → `Smith et al.`
/// - Unicode superscript digits (`¹`, `²`, `³`, `⁴`..`⁹`, `⁰`) attached to words.
pub fn strip_all_citations(s: &str) -> String {
    // 1. Strip Unicode superscript footnote digits (`kernel¹.`, `method²⁻⁴`) attached
    //    to prose words or punctuation, while keeping math exponents (`x²`, `10⁶`, `m/s²`).
    let no_sup = strip_prose_superscript_digits(s);

    // 2. Strip square-bracket citations `[...]`.
    let no_brackets = strip_bracket_citations(&no_sup);

    // 3. Strip parenthetical citations `(...)`.
    strip_paren_citations(&no_brackets)
}

fn strip_prose_superscript_digits(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < n {
        if matches!(chars[i], '⁰' | '¹' | '²' | '³' | '⁴' | '⁵' | '⁶' | '⁷' | '⁸' | '⁹') {
            let start = i;
            while i < n && matches!(chars[i], '⁰' | '¹' | '²' | '³' | '⁴' | '⁵' | '⁶' | '⁷' | '⁸' | '⁹') {
                i += 1;
            }
            // Check preceding context: strip only when following a multi-letter
            // lowercase word (>= 3 letters, excluding SI units like `cm`/`mm`/`km`)
            // or sentence punctuation, NOT after digits (`10⁶`), single variables (`x²`),
            // slashes (`m/s²`), or closing parens (`(a+b)²`).
            let prev = out.chars().next_back();
            let is_prose_footnote = if prev.is_some_and(|c| matches!(c, '.' | ',' | ';' | ':' | '"' | '”' | '’')) {
                true
            } else if prev.is_some_and(|c| c.is_ascii_lowercase()) {
                let word = out
                    .rsplit(|c: char| !c.is_ascii_alphabetic() && c != '/')
                    .next()
                    .unwrap_or("");
                word.len() >= 3
                    && !word.contains('/')
                    && !matches!(word, "cm" | "mm" | "km" | "nm" | "ms" | "ns" | "kg" | "mg" | "sec")
            } else {
                false
            };
            if !is_prose_footnote {
                for &c in &chars[start..i] {
                    out.push(c);
                }
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn strip_bracket_citations(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some(rel_end) = s[i + 1..].find(']')
        {
            let inner = &s[i + 1..i + 1 + rel_end];
            // Array indexing like `B[i, k]` or `pos[p]` or `A[0]` is immediately
            // preceded by an identifier char; math literals like `A = [0, 1]` are
            // preceded by `= `. Still strip citations authors forgot to space before
            // (`procedure[54, 57]`, `A[45, 66]`, `method[1–4]`, `work[Kjo17]`).
            let prev_char = out.chars().next_back();
            let prev_trimmed = out.trim_end();
            let is_math_assign = prev_trimmed.ends_with('=') || prev_trimmed.ends_with("kernel");
            let glued_to_ident = prev_char.is_some_and(|c| c.is_alphanumeric() || c == '_');
            let allow_strip = !is_math_assign
                && is_bracket_citation_inner(inner)
                && (!glued_to_ident || is_glued_citation(prev_trimmed, inner));
            if allow_strip {
                let after = i + rel_end + 2;
                // Avoid `Blelloch [4]-style` becoming `Blelloch -style`.
                if s[after..].starts_with('-') && out.ends_with(' ') {
                    out.pop();
                }
                i = after;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_glued_citation(prev_trimmed: &str, inner: &str) -> bool {
    let t = inner.trim();
    // Ranges (`1–4`, `1-4`), semicolons (`1; 2`), or BibTeX keys (`Kjo17`) are never array indices.
    if t.contains('–') || t.contains('-') || t.contains(';') || t.chars().any(|c| c.is_alphabetic()) {
        return true;
    }
    let nums: Vec<u32> = t
        .split(',')
        .filter_map(|p| p.trim().parse::<u32>().ok())
        .collect();
    if nums.is_empty() {
        return false;
    }
    // Multi-citation list with larger citation numbers (`procedure[54, 57]`, `A[45, 66]`),
    // while preserving small literal 2D indexing like `A[0, 1]` or `M[1, 2]`.
    if nums.len() >= 2 && nums.iter().any(|&n| n >= 4) {
        return true;
    }
    // Single citation glued to a normal English prose word (`procedure[12]`, `work[3]`),
    // while preserving short code/array names (`A[0]`, `K[1]`, `buf[16]`, `pos[0]`, `row_ptr[2]`).
    let prev_word = prev_trimmed.split_whitespace().last().unwrap_or("");
    let is_prose_word = prev_word.len() >= 5
        && prev_word.chars().all(|c| c.is_ascii_alphabetic())
        && !matches!(
            prev_word.to_ascii_lowercase().as_str(),
            "array" | "table" | "index" | "stack" | "queue" | "cache" | "block" | "slice" | "bytes" | "chars" | "lanes" | "nodes" | "edges" | "cells" | "tiles" | "words" | "items" | "value" | "values" | "buffer" | "vector" | "matrix" | "tensor" | "kernel" | "signal" | "stream" | "offset" | "bucket"
        );
    is_prose_word && nums.iter().all(|&n| n >= 1)
}

fn is_bracket_citation_inner(inner: &str) -> bool {
    let t = inner.trim();
    if t.is_empty() || t.len() > 512 {
        return false;
    }
    // Numeric list / range: `12`, `1, 2, 5`, `1–4`, `3; 7-9`
    if t.chars().any(|c| c.is_ascii_digit())
        && t.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | ' ' | '-' | '–' | '—' | ';'))
    {
        return true;
    }
    // Author-year or BibTeX key list inside brackets: `[Kjo17]`, `[Smi24, Jon23]`, `[Smith et al. 2024]`
    if t.split([';', ',']).all(|part| is_cite_item(part.trim())) && contains_year_or_two_digits(t) {
        return true;
    }
    false
}

fn strip_paren_citations(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'('
            && let Some(rel_end) = find_matching_paren(&s[i..])
        {
            let inner = &s[i + 1..i + rel_end];
            if is_paren_citation_inner(inner, &out) {
                i += rel_end + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_paren_citation_inner(inner: &str, preceding: &str) -> bool {
    let t = inner.trim();
    if t.is_empty() || t.len() > 400 {
        return false;
    }
    // Year-only citation right after an author name or `et al.`: `Blelloch (1990)`, `Smith et al. (2024a)`.
    if is_year_list(t) {
        let prev = preceding.trim_end();
        let after_et_al = prev.ends_with("et al.") || prev.ends_with("et al");
        let after_capitalized_name = prev
            .split_whitespace()
            .last()
            .is_some_and(|w| {
                let clean = w.trim_matches(|c: char| !c.is_alphabetic());
                clean.len() >= 2 && clean.chars().next().is_some_and(|c| c.is_uppercase())
            });
        if after_et_al || after_capitalized_name {
            return true;
        }
    }
    // Must contain a 4-digit publication year (19xx / 20xx) to be an author-year citation.
    if !contains_pub_year(t) {
        return false;
    }
    // Strip optional leading citation cue (`see`, `e.g.,`, `cf.`, `i.e.,`).
    let stripped = strip_cite_cue(t);
    // Split multiple semicolon-separated citations: `(Smith 2020; Jones et al., 2021)`.
    let parts: Vec<&str> = stripped.split(';').map(str::trim).filter(|p| !p.is_empty()).collect();
    !parts.is_empty()
        && parts.iter().all(|part| {
            let p = strip_cite_cue(part);
            contains_pub_year(p) && is_author_year_clause(p)
        })
}

fn strip_cite_cue(s: &str) -> &str {
    let lower = s.to_ascii_lowercase();
    for cue in ["see also ", "see ", "e.g., ", "e.g. ", "cf. ", "cf., ", "for example, "] {
        if lower.starts_with(cue) {
            return s[cue.len()..].trim_start();
        }
    }
    s
}

fn is_year_list(s: &str) -> bool {
    let parts: Vec<&str> = s.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()).collect();
    !parts.is_empty() && parts.iter().all(|p| is_single_pub_year(p))
}

fn is_single_pub_year(s: &str) -> bool {
    let core = s.trim_end_matches(|c: char| c.is_ascii_lowercase());
    core.len() == 4
        && core.chars().all(|c| c.is_ascii_digit())
        && (core.starts_with("19") || core.starts_with("20"))
}

fn contains_pub_year(s: &str) -> bool {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .any(is_single_pub_year)
}

fn contains_year_or_two_digits(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.windows(2).any(|w| w[0].is_ascii_digit() && w[1].is_ascii_digit())
}

fn is_cite_item(part: &str) -> bool {
    if part.is_empty() {
        return false;
    }
    // BibTeX key like `Kjo17`, `Smi+21`, `ACM'24`, or author-year `Smith et al. 2024`
    let first = part.chars().next().unwrap();
    first.is_uppercase() || first.is_ascii_digit()
}

fn is_author_year_clause(s: &str) -> bool {
    let words: Vec<&str> = s.split_whitespace().collect();
    if words.len() < 2 || words.len() > 14 {
        return false;
    }
    // Author-year citations begin with a capitalized surname (or `van`/`de` + Surname)
    // and end with a year (or page ref like `p. 42`).
    let first_ok = words[0]
        .chars()
        .find(|c| c.is_alphabetic())
        .is_some_and(|c| c.is_uppercase());
    let last_clean = words.last().unwrap().trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let ends_with_year_or_num = is_single_pub_year(last_clean)
        || (!last_clean.is_empty() && last_clean.chars().all(|c| c.is_ascii_digit()));
    // Reject full sentences with verbs like "is", "are", "was", "were", "have" inside parens.
    let has_sentence_verb = words.iter().any(|w| {
        matches!(
            w.to_ascii_lowercase().as_str(),
            "is" | "are" | "was" | "were" | "have" | "has" | "been" | "which" | "that" | "because" | "since"
        )
    });
    first_ok && ends_with_year_or_num && !has_sentence_verb
}

fn has_speakable_content(s: &str) -> bool {
    s.chars().any(|c| c.is_alphanumeric())
}

/// Splits `text` into natural sentences suitable for expressive TTS synthesis
/// (avoiding false splits on abbreviations like `e.g.`, `i.e.`, `Fig. 1`,
/// `et al.`, `Dr.`, `vs.`, or decimal numbers like `1.96`), and splits overly
/// long run-on sentences into balanced clauses so first-audio latency stays low.
pub fn split_sentences(text: &str) -> Vec<String> {
    const MAX_SENT_CHARS: usize = 260;
    const ABBREVS: &[&str] = &[
        "e.g.", "i.e.", "et al.", "al.", "fig.", "figs.", "tab.", "sec.", "eq.", "eqs.", "ref.", "refs.",
        "dr.", "mr.", "mrs.", "ms.", "prof.", "sr.", "jr.", "vs.", "etc.", "no.", "vol.", "pp.", "ch.",
        "inc.", "ltd.", "corp.", "dept.", "st.", "u.s.", "ph.d.", "cf.",
    ];

    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut sentences = Vec::new();
    let mut start = 0usize;

    let mut i = 0;
    while i < chars.len() {
        let (_byte_i, ch) = chars[i];
        if matches!(ch, '.' | '!' | '?') {
            let mut end_idx = i + 1;
            while end_idx < chars.len()
                && matches!(chars[end_idx].1, '.' | '!' | '?' | '"' | '\'' | '”' | '’' | ')')
            {
                end_idx += 1;
            }
            let at_end = end_idx >= chars.len();
            let followed_by_space = !at_end && chars[end_idx].1.is_whitespace();
            if at_end || followed_by_space {
                let end_byte = if at_end { text.len() } else { chars[end_idx].0 };
                let slice = &text[start..end_byte];
                let lower_slice = slice.to_ascii_lowercase();
                let is_abbrev = ch == '.'
                    && (ABBREVS.iter().any(|a| lower_slice.ends_with(a))
                        || ends_with_single_initial(slice)
                        || ends_with_list_number(slice));
                let is_decimal = ch == '.'
                    && i > 0
                    && chars[i - 1].1.is_ascii_digit()
                    && i + 1 < chars.len()
                    && chars[i + 1].1.is_ascii_digit();
                if !is_abbrev && !is_decimal {
                    push_capped(&mut sentences, slice.trim(), MAX_SENT_CHARS);
                    start = end_byte;
                    while start < text.len() && text[start..].chars().next().is_some_and(char::is_whitespace) {
                        start += text[start..].chars().next().unwrap().len_utf8();
                    }
                    i = end_idx;
                    continue;
                }
            }
        }
        i += 1;
    }

    if start < text.len() {
        push_capped(&mut sentences, text[start..].trim(), MAX_SENT_CHARS);
    }
    sentences
}

fn ends_with_single_initial(slice: &str) -> bool {
    let t = slice.trim_end();
    let Some(without_dot) = t.strip_suffix('.') else { return false };
    let mut rev = without_dot.chars().rev();
    let Some(letter) = rev.next() else { return false };
    let before = rev.next();
    if !(letter.is_ascii_uppercase() && before.is_none_or(|c| c.is_whitespace() || c == '.')) {
        return false;
    }
    // Member field ending a sentence (`stored as v.N.`) is NOT a person initial.
    if before == Some('.') {
        let before_dot = without_dot[..without_dot.len() - letter.len_utf8() - 1].chars().next_back();
        if before_dot.is_some_and(|c| c.is_ascii_lowercase()) {
            return false;
        }
    }
    // Single uppercase math variables at the end of a sentence (`size of V.`,
    // `in V.`, `∈ V.`, `→ Z.`, `v dot N.`, `on G.`, `from E to Z.`) are NOT person initials.
    let prefix = without_dot[..without_dot.len() - letter.len_utf8()].trim_end();
    let prev_word = prefix.split_whitespace().last().unwrap_or("");
    if matches!(
        prev_word.to_ascii_lowercase().as_str(),
        "of" | "in" | "to" | "on" | "is" | "at" | "by" | "for" | "dot" | "sub" | "superscript" | "from" | "equals" | "plus" | "minus" | "times" | "union" | "intersect" | "and" | "or"
    ) || prev_word.chars().next_back().is_some_and(|c| matches!(c, '∈' | '∉' | '→' | '=' | '≠' | '≤' | '≥' | '<' | '>' | '+' | '−' | '∪' | '∩'))
    {
        return false;
    }
    true
}

/// True when `slice` is just a leading problem/list number like `"1."` or `"12."`
/// so `"1. The single-source..."` stays one sentence instead of splitting after `"1."`.
fn ends_with_list_number(slice: &str) -> bool {
    let t = slice.trim();
    let Some(core) = t.strip_suffix('.') else { return false };
    !core.is_empty() && core.len() <= 3 && core.chars().all(|c| c.is_ascii_digit())
}

fn push_capped(out: &mut Vec<String>, s: &str, max_chars: usize) {
    if s.is_empty() {
        return;
    }
    let total = s.chars().count();
    if total <= max_chars {
        out.push(s.to_string());
        return;
    }
    let mut rest = s;
    while rest.chars().count() > max_chars {
        let remaining = rest.chars().count();
        let target = if remaining <= max_chars * 2 { remaining / 2 + 20 } else { max_chars };
        let split_at = find_clause_break(rest, target.min(max_chars));
        let (head, tail) = rest.split_at(split_at);
        if !head.trim().is_empty() {
            out.push(head.trim().to_string());
        }
        rest = tail.trim_start();
    }
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
}

fn find_clause_break(s: &str, max_chars: usize) -> usize {
    let limit = s
        .char_indices()
        .nth(max_chars)
        .map_or(s.len(), |(b, _)| b);
    let min_pos = limit / 2;
    let window = &s[..limit];
    for delim in ["; ", ": ", ", "] {
        if let Some(p) = window.rfind(delim)
            && p >= min_pos
        {
            return p + delim.len();
        }
    }
    if let Some(p) = window.rfind(' ')
        && p >= min_pos
    {
        return p + 1;
    }
    limit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add_line(out: &mut Vec<TextChar>, text: &str, x: f32, y: f32, h: f32) {
        let mut x = x;
        let cw = h * 0.52;
        for ch in text.chars() {
            if ch == ' ' {
                out.push(TextChar { text: " ".into(), rect: None });
                x += cw * 0.6;
            } else {
                out.push(TextChar { text: ch.into(), rect: Some([x, y, x + cw, y + h]) });
                x += cw;
            }
        }
        out.push(TextChar { text: "\n".into(), rect: None });
    }

    #[test]
    fn content_mode_skips_headers_footers_page_numbers_diagrams_tables_and_references() {
        let mut p1 = Vec::new();
        add_line(&mut p1, "ASPLOS 2026 Conference Proceedings", 60.0, 25.0, 8.0);
        add_line(&mut p1, "Fast Sparse Tensor Vectorization", 80.0, 70.0, 16.0);
        add_line(&mut p1, "alice@university.edu", 150.0, 100.0, 9.0);
        add_line(&mut p1, "Abstract", 50.0, 140.0, 11.0);
        add_line(&mut p1, "Sparse tensor algebra is widely used in scientific compu-", 50.0, 160.0, 10.0);
        add_line(&mut p1, "tation [1, 2] (Smith et al., 2024). Our method achieves 2x speedup.", 50.0, 173.0, 10.0);
        // Floating diagram labels + subcaption above a figure caption.
        add_line(&mut p1, "Linalg", 360.0, 200.0, 8.5);
        add_line(&mut p1, "LLVM-IR", 360.0, 225.0, 8.5);
        add_line(&mut p1, "(a) Pipeline overview.", 330.0, 240.0, 8.5);
        add_line(&mut p1, "Figure 1: Compilation pipeline overview.", 330.0, 255.0, 8.5);
        // Copyright footer + page number.
        add_line(&mut p1, "Permission to make digital copies for personal use.", 50.0, 720.0, 7.5);
        add_line(&mut p1, "Page 1", 280.0, 755.0, 8.0);

        let mut p2 = Vec::new();
        add_line(&mut p2, "ASPLOS 2026 Conference Proceedings", 60.0, 25.0, 8.0);
        add_line(&mut p2, "1 Introduction", 50.0, 70.0, 12.0);
        add_line(&mut p2, "We evaluate our compiler on diverse workloads, e.g. sparse", 50.0, 92.0, 10.0);
        add_line(&mut p2, "matrices and graphs [Kjo17, Bik22]. Everything runs cleanly.", 50.0, 105.0, 10.0);
        // A 3-column table above a bottom caption.
        add_line(&mut p2, "Kernel", 60.0, 200.0, 9.0);
        add_line(&mut p2, "Baseline", 220.0, 200.0, 9.0);
        add_line(&mut p2, "Speedup", 380.0, 200.0, 9.0);
        add_line(&mut p2, "SpMV", 60.0, 215.0, 9.0);
        add_line(&mut p2, "12.4 ms", 220.0, 215.0, 9.0);
        add_line(&mut p2, "2.38x", 380.0, 215.0, 9.0);
        add_line(&mut p2, "Table 1. Performance across sparse kernels.", 60.0, 232.0, 9.0);
        add_line(&mut p2, "References", 50.0, 400.0, 12.0);
        add_line(&mut p2, "[1] J. Smith. Sparse Compilers, 2024.", 50.0, 422.0, 9.0);
        add_line(&mut p2, "Page 2", 280.0, 755.0, 8.0);

        let pages = [
            PageInput { width: 612.0, height: 792.0, chars: &p1 },
            PageInput { width: 612.0, height: 792.0, chars: &p2 },
        ];

        let content = plan_document(&pages, ReadMode::Content);
        let joined: String = content.iter().map(|u| u.text.as_str()).collect::<Vec<_>>().join(" | ");

        assert!(joined.contains("Fast Sparse Tensor Vectorization"), "missing title: {joined}");
        assert!(joined.contains("Sparse tensor algebra is widely used in scientific computation."), "de-hyphenation/citation failed: {joined}");
        assert!(joined.contains("Introduction") && !joined.contains("1 Introduction"), "section number should be stripped from heading: {joined}");
        assert!(joined.contains("e.g. sparse matrices and graphs."), "BibTeX citation strip failed: {joined}");

        assert!(!joined.contains("ASPLOS 2026"), "header leaked: {joined}");
        assert!(!joined.contains("Page 1") && !joined.contains("Page 2"), "page number leaked: {joined}");
        assert!(!joined.contains("alice@university.edu"), "email leaked: {joined}");
        assert!(!joined.contains("Linalg") && !joined.contains("LLVM-IR"), "diagram labels leaked: {joined}");
        assert!(!joined.contains("Pipeline overview") && !joined.contains("Figure 1"), "caption leaked: {joined}");
        assert!(!joined.contains("Table 1") && !joined.contains("SpMV") && !joined.contains("12.4 ms"), "table leaked: {joined}");
        assert!(!joined.contains("Smith et al."), "author-year citation leaked: {joined}");
        assert!(!joined.contains("Kjo17") && !joined.contains("[1, 2]"), "bracket citation leaked: {joined}");
        assert!(!joined.contains("J. Smith"), "references leaked: {joined}");

        let everything = plan_document(&pages, ReadMode::Everything);
        let all_joined: String = everything.iter().map(|u| u.text.as_str()).collect::<Vec<_>>().join(" | ");
        assert!(all_joined.contains("ASPLOS 2026"));
        assert!(all_joined.contains("Figure 1"));
        assert!(all_joined.contains("Table 1"));
        assert!(all_joined.contains("J. Smith"));
    }

    #[test]
    fn strips_all_citation_formats_but_keeps_prose_and_indexing() {
        let s = "Prior compilers [1, 2–4] and frameworks [Kjo17; Bik22] by Blelloch (1990) and others (Smith et al., 2024; see Lee 2021) access B[i, k] in kernel¹.";
        assert!(strip_all_citations(s).contains("B[i, k]"));
        let cleaned = normalize_speech_text(s, true);
        assert_eq!(
            cleaned,
            "Prior compilers and frameworks by Blelloch and others access B of i, k in kernel."
        );

        let dash_and_misc = "Needleman–Wunsch runs Blelloch [4]-style alignment in 15–20 cycles ( 2, 4)  □";
        assert_eq!(
            normalize_speech_text(dash_and_misc, true),
            "Needleman-Wunsch runs Blelloch-style alignment in 15 to 20 cycles 2, 4"
        );

        let lengthy_and_glued = "Workloads such as SpGEMM [2, 11, 14, 19, 20, 23, 31, 32, 37, 40, 44, 48, 50, 51, 53, 56, 58, 61, 63–65, 71, 73, 74] follow the setup procedure[54, 57] on A[45, 66] while keeping A[0, 1] and buf[16].";
        assert!(strip_all_citations(lengthy_and_glued).contains("A[0, 1] and buf[16]"));
        assert_eq!(
            normalize_speech_text(lengthy_and_glued, true),
            "Workloads such as SpGEMM follow the setup procedure on A while keeping A of 0, 1 and buf of 16."
        );

        // Prose mentioning inline IR identifiers must NOT be misclassified as a code listing.
        assert!(!looks_like_code_line("defined using linalg.generic operations coupled with per-tensor"));
        assert!(!looks_like_code_line("scf.while loop structures (i.e., sparse coiteration loop) generated"));
        assert!(looks_like_code_line("1 %b0_coord = memref.load %B_coord[%pB] : memref<?xindex>"));
        assert!(looks_like_code_line("scf.yield %acc : f64"));
    }

    #[test]
    fn strips_geometric_superscript_footnote_numbers() {
        let mut p1 = Vec::new();
        // Normal word "kernel" at y=100..110, followed by elevated superscript "1" at y=98..104, then "." at y=100..110.
        let mut x = 50.0;
        for ch in "This is a weighted sum by the kernel".chars() {
            if ch == ' ' {
                p1.push(TextChar { text: " ".into(), rect: None });
                x += 3.0;
            } else {
                p1.push(TextChar { text: ch.into(), rect: Some([x, 100.0, x + 5.0, 110.0]) });
                x += 5.0;
            }
        }
        p1.push(TextChar { text: "1".into(), rect: Some([x, 98.0, x + 3.5, 104.5]) });
        x += 3.5;
        p1.push(TextChar { text: ".".into(), rect: Some([x, 100.0, x + 3.0, 110.0]) });
        p1.push(TextChar { text: "\n".into(), rect: None });

        let pages = [PageInput { width: 612.0, height: 792.0, chars: &p1 }];
        let units = plan_document(&pages, ReadMode::Content);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].text, "This is a weighted sum by the kernel.");
    }

    #[test]
    fn sentence_continues_across_page_break() {
        let mut p1 = Vec::new();
        add_line(&mut p1, "This sentence starts on the first page and contin-", 50.0, 700.0, 10.0);
        let mut p2 = Vec::new();
        add_line(&mut p2, "ues smoothly onto the second page.", 50.0, 120.0, 10.0);
        let pages = [
            PageInput { width: 612.0, height: 792.0, chars: &p1 },
            PageInput { width: 612.0, height: 792.0, chars: &p2 },
        ];
        let units = plan_document(&pages, ReadMode::Content);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].text, "This sentence starts on the first page and continues smoothly onto the second page.");
        assert_eq!(units[0].spans.len(), 2);

        // Wrapped prose lines starting with `"for all ..."` or `"while ..."` across a page break
        // next to a table in the adjacent column must stay part of the paragraph, not be split/skipped.
        let mut q1 = Vec::new();
        add_line(&mut q1, "TileSpGEMM fixes the parameter to 16x16. However,", 320.0, 720.0, 10.0);
        let mut q2 = Vec::new();
        add_line(&mut q2, "we find that such a fixed tile parameter is not always suitable", 50.0, 200.0, 10.0);
        add_line(&mut q2, "for all workloads. To better characterize its impact, we define", 50.0, 213.0, 10.0);
        add_line(&mut q2, "two metrics that control the amount of work assigned to each tile.", 50.0, 226.0, 10.0);
        // Adjacent-column 3-cell table row at the same Y band as the top two lines of column 1.
        add_line(&mut q2, "SiO2", 330.0, 200.0, 8.7);
        add_line(&mut q2, "80.94", 390.0, 200.0, 8.7);
        add_line(&mut q2, "87.37", 450.0, 200.0, 8.7);
        let pages2 = [
            PageInput { width: 612.0, height: 792.0, chars: &q1 },
            PageInput { width: 612.0, height: 792.0, chars: &q2 },
        ];
        let u2 = plan_document(&pages2, ReadMode::Content);
        let j2: String = u2.iter().map(|u| u.text.as_str()).collect::<Vec<_>>().join(" | ");
        assert!(
            j2.contains("However, we find that such a fixed tile parameter is not always suitable for all workloads."),
            "cross-page continuation dropped: {j2}"
        );
        assert!(
            j2.contains("To better characterize its impact, we define two metrics"),
            "second sentence dropped: {j2}"
        );
        assert!(!j2.contains("80.94"), "adjacent table leaked: {j2}");
    }

    #[test]
    fn generalizes_across_math_physics_and_biomedical_papers() {
        // Math/ML prose with inline equations and keywords (`where α = 0.01...`, `if the loss L(x)...`)
        // must stay smoothly joined as one paragraph, while biomedical headings, acronyms, and SI units work too.
        let mut p1 = Vec::new();
        add_line(&mut p1, "Materials and Methods", 50.0, 70.0, 11.5);
        add_line(&mut p1, "We performed polymerase chain reaction (PCR) and magnetic", 50.0, 92.0, 10.0);
        add_line(&mut p1, "resonance imaging (MRI) at 37°C with 5 µM buffer.", 50.0, 105.0, 10.0);
        add_line(&mut p1, "We optimize the objective over each minibatch,", 50.0, 128.0, 10.0);
        add_line(&mut p1, "where α = 0.01 and β = 0.9 are the momentum terms,", 50.0, 141.0, 10.0);
        add_line(&mut p1, "if the loss function L(x) decreases across epochs.", 50.0, 154.0, 10.0);
        let pages = [PageInput { width: 612.0, height: 792.0, chars: &p1 }];
        let units = plan_document(&pages, ReadMode::Content);
        assert_eq!(units[0].kind, UnitKind::Heading);
        assert_eq!(units[0].text, "Materials and Methods");
        let joined: String = units.iter().map(|u| u.text.as_str()).collect::<Vec<_>>().join(" | ");
        assert!(
            joined.contains("polymerase chain reaction, or PCR, and magnetic resonance imaging, or MRI, at 37 degrees Celsius with 5 micromolar buffer."),
            "biomedical acronyms/units failed: {joined}"
        );
        assert!(
            joined.contains("where alpha equals 0.01 and beta equals 0.9 are the momentum terms, if the loss function L of x decreases across epochs."),
            "math prose paragraph got split: {joined}"
        );
    }

    #[test]
    fn strips_section_numbers_and_splits_subsection_headings() {
        assert_eq!(strip_leading_section_number("1 Introduction"), "Introduction");
        assert_eq!(strip_leading_section_number("2 Background and Motivation"), "Background and Motivation");
        assert_eq!(strip_leading_section_number("2.1 Preliminaries"), "Preliminaries");
        assert_eq!(strip_leading_section_number("2.1.1 GPU Foundations."), "GPU Foundations.");
        assert_eq!(strip_leading_section_number("7.5.2 Offline Pre-Processing"), "Offline Pre-Processing");
        assert_eq!(strip_leading_section_number("A.1 Additional Proofs"), "Additional Proofs");
        assert_eq!(strip_leading_section_number("IV. Evaluation"), "Evaluation");
        assert_eq!(strip_leading_section_number("Abstract"), "Abstract");
        assert_eq!(strip_leading_section_number("3D Reconstruction"), "3D Reconstruction");
        assert_eq!(strip_leading_section_number("I think so"), "I think so");
        assert_eq!(strip_leading_section_number("2026 Roadmap"), "2026 Roadmap");

        let mut p1 = Vec::new();
        add_line(&mut p1, "2 Background and Motivation", 50.0, 70.0, 12.0);
        add_line(&mut p1, "2.1 Preliminaries", 50.0, 90.0, 10.5);
        add_line(&mut p1, "2.1.1 GPU Foundations.", 50.0, 104.0, 10.0);
        add_line(&mut p1, "GPUs have become the primary platform for sparse computing.", 50.0, 118.0, 10.0);
        add_line(&mut p1, "2.2 Performance Issues", 50.0, 138.0, 10.0);
        add_line(&mut p1, "Although prior works improved efficiency, bottlenecks remain.", 50.0, 152.0, 10.0);
        add_line(&mut p1, "7.5.4 Sources of Speedup. To identify the sources of speedup,", 50.0, 172.0, 10.0);
        add_line(&mut p1, "we profile our kernels on a modern GPU.", 50.0, 185.0, 10.0);

        let pages = [PageInput { width: 612.0, height: 792.0, chars: &p1 }];
        let units = plan_document(&pages, ReadMode::Content);
        let summary: Vec<(UnitKind, &str)> = units.iter().map(|u| (u.kind, u.text.as_str())).collect();
        assert_eq!(
            summary,
            vec![
                (UnitKind::Heading, "Background and Motivation"),
                (UnitKind::Heading, "Preliminaries"),
                (UnitKind::Heading, "GPU Foundations."),
                (UnitKind::Paragraph, "GPUs have become the primary platform for sparse computing."),
                (UnitKind::Heading, "Performance Issues"),
                (UnitKind::Paragraph, "Although prior works improved efficiency, bottlenecks remain."),
                (UnitKind::Heading, "Sources of Speedup."),
                (UnitKind::Paragraph, "To identify the sources of speedup, we profile our kernels on a modern GPU."),
            ]
        );
    }

    #[test]
    fn jump_to_page_char_and_point() {
        let mut p1 = Vec::new();
        add_line(&mut p1, "First sentence here. Second sentence follows.", 50.0, 120.0, 10.0);
        let pages = [PageInput { width: 612.0, height: 792.0, chars: &p1 }];
        let units = plan_document(&pages, ReadMode::Content);
        assert_eq!(units.len(), 2);
        assert_eq!(unit_for_page(&units, 0), Some(0));
        assert_eq!(unit_for_char(&units, 0, 2), Some(0));
        assert_eq!(unit_for_point(&units, 0, 80.0, 124.0), Some(0));
    }

    #[test]
    fn reconstructs_geometric_math_scripts_and_display_equations() {
        let mut p1 = Vec::new();
        // Body text line introducing a display equation.
        add_line(&mut p1, "We define the set of short edges by letting", 50.0, 100.0, 10.9);
        // Display equation with geometric superscript `E^s` split by `\n` (as LaTeX PDFs emit).
        // Normal baseline y0 = 130.0 (top = 121.28, bottom = 132.18, h = 10.9).
        p1.push(TextChar { text: "E".into(), rect: Some([180.0, 121.28, 188.0, 132.18]) });
        p1.push(TextChar { text: "\n".into(), rect: None });
        // Raised 7.97pt superscript `s` (baseline y0 - 4.0 = 126.0, top = 119.62, bottom = 127.59).
        p1.push(TextChar { text: "s".into(), rect: Some([188.5, 119.62, 193.0, 127.59]) });
        p1.push(TextChar { text: " ".into(), rect: None });
        let mut x = 197.0;
        for ch in "= {(u, v) ∈ E | (u, v) is short}.".chars() {
            if ch == ' ' {
                p1.push(TextChar { text: " ".into(), rect: None });
                x += 3.2;
            } else {
                p1.push(TextChar { text: ch.into(), rect: Some([x, 121.28, x + 5.5, 132.18]) });
                x += 5.5;
            }
        }
        p1.push(TextChar { text: "\n".into(), rect: None });
        // Sentence with geometric subscript `d_s(t) == ∞`.
        p1.push(TextChar { text: "d".into(), rect: Some([50.0, 151.28, 56.0, 162.18]) });
        p1.push(TextChar { text: "s".into(), rect: Some([56.2, 155.62, 60.5, 163.59]) });
        let mut x2 = 61.0;
        for ch in "(t) == ∞.".chars() {
            if ch == ' ' {
                p1.push(TextChar { text: " ".into(), rect: None });
                x2 += 3.2;
            } else {
                p1.push(TextChar { text: ch.into(), rect: Some([x2, 151.28, x2 + 5.5, 162.18]) });
                x2 += 5.5;
            }
        }
        p1.push(TextChar { text: "\n".into(), rect: None });

        let pages = [PageInput { width: 612.0, height: 792.0, chars: &p1 }];
        let units = plan_document(&pages, ReadMode::Content);
        let joined: String = units.iter().map(|u| u.text.as_str()).collect::<Vec<_>>().join(" | ");
        assert!(
            joined.contains("We define the set of short edges by letting E superscript s equals the set of all u, v in E, such that u, v is short."),
            "unexpected joined: {joined}"
        );
        assert!(joined.contains("d sub s of t equals infinity."), "unexpected joined: {joined}");
    }
}
