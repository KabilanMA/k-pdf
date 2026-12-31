//! Text selection across one or more pages: hit-testing, word/line ranges,
//! multi-page ranges and caret movement over the positioned characters from
//! `TextExtractor`.
//!
//! Positions are *carets*: `(page, offset)` sits before character `offset` on
//! `page` (a page key). Ordering across pages follows the viewer's current
//! `order` (on-screen position → page key).

use std::ops::Range;

use eframe::egui::{Pos2, Rect};
use k_pdf::TextChar;

/// A caret position on a specific page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
    /// Page key (stable across reordering).
    pub page: usize,
    /// Character offset within that page's `TextChar` slice (`0..=chars.len()`).
    pub offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    /// Where the selection started (stays fixed while extending).
    pub anchor: Caret,
    /// The moving end.
    pub focus: Caret,
}

impl Selection {
    /// A selection on a single page.
    pub fn single(page: usize, anchor: usize, focus: usize) -> Selection {
        Selection { anchor: Caret { page, offset: anchor }, focus: Caret { page, offset: focus } }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.focus
    }

    /// Returns `(start, end, start_pos, end_pos)` ordered by on-screen
    /// position in `order`, then character offset. Returns `None` if either
    /// endpoint's page is no longer in `order`.
    pub fn ordered(&self, order: &[usize]) -> Option<(Caret, Caret, usize, usize)> {
        let a_pos = order.iter().position(|&k| k == self.anchor.page)?;
        let f_pos = order.iter().position(|&k| k == self.focus.page)?;
        if (a_pos, self.anchor.offset) <= (f_pos, self.focus.offset) {
            Some((self.anchor, self.focus, a_pos, f_pos))
        } else {
            Some((self.focus, self.anchor, f_pos, a_pos))
        }
    }

    /// All page keys spanned by this selection, in on-screen order.
    pub fn pages(&self, order: &[usize]) -> Vec<usize> {
        let Some((_, _, start_pos, end_pos)) = self.ordered(order) else { return Vec::new() };
        order[start_pos..=end_pos].to_vec()
    }

    /// Selected character range on `page` (whose text has `char_len` items),
    /// or `None` if `page` is outside the selection or the range is empty.
    pub fn range_on(&self, page: usize, char_len: usize, order: &[usize]) -> Option<Range<usize>> {
        if self.is_empty() {
            return None;
        }
        let (start, end, start_pos, end_pos) = self.ordered(order)?;
        let pos = order.iter().position(|&k| k == page)?;
        if pos < start_pos || pos > end_pos {
            return None;
        }
        let range = if start_pos == end_pos {
            start.offset.min(char_len)..end.offset.min(char_len)
        } else if pos == start_pos {
            start.offset.min(char_len)..char_len
        } else if pos == end_pos {
            0..end.offset.min(char_len)
        } else {
            0..char_len
        };
        (!range.is_empty()).then_some(range)
    }

    /// Whether this selection spans more than one page.
    pub fn is_multi_page(&self) -> bool {
        self.anchor.page != self.focus.page
    }
}

fn rect_of(c: &TextChar) -> Option<Rect> {
    c.rect.map(|[l, t, r, b]| Rect::from_min_max(Pos2::new(l, t), Pos2::new(r, b)))
}

/// Caret closest to point `p` (display points), or `None` if the page has
/// no positioned text.
pub fn caret_at(chars: &[TextChar], p: Pos2) -> Option<usize> {
    let mut best: Option<(f32, usize, Rect)> = None;
    for (i, c) in chars.iter().enumerate() {
        let Some(r) = rect_of(c) else { continue };
        // Distance to the box; vertical distance counts more, so a point
        // between two lines picks the line it is closest to.
        let dx = (r.left() - p.x).max(p.x - r.right()).max(0.0);
        let dy = (r.top() - p.y).max(p.y - r.bottom()).max(0.0);
        let d = dx + 4.0 * dy;
        if best.is_none_or(|(bd, _, _)| d < bd) {
            best = Some((d, i, r));
        }
    }
    let (_, i, r) = best?;
    Some(if p.x > r.center().x { i + 1 } else { i })
}

/// Whether `p` is over a character (for the text cursor).
pub fn is_over_text(chars: &[TextChar], p: Pos2) -> bool {
    chars.iter().filter_map(rect_of).any(|r| r.expand(1.0).contains(p))
}

fn is_word_char(c: &TextChar) -> bool {
    c.text.chars().any(|ch| ch.is_alphanumeric() || ch == '_' || ch == '\'' || ch == '’')
}

/// The word around character `i` (or just that character if it isn't
/// part of a word).
pub fn word_at(chars: &[TextChar], i: usize) -> Range<usize> {
    if i >= chars.len() {
        return chars.len()..chars.len();
    }
    if !is_word_char(&chars[i]) {
        return i..i + 1;
    }
    let mut start = i;
    while start > 0 && is_word_char(&chars[start - 1]) {
        start -= 1;
    }
    let mut end = i + 1;
    while end < chars.len() && is_word_char(&chars[end]) {
        end += 1;
    }
    start..end
}

/// The line containing character `i`, without its line break.
pub fn line_at(chars: &[TextChar], i: usize) -> Range<usize> {
    if chars.is_empty() {
        return 0..0;
    }
    let i = i.min(chars.len() - 1);
    let start = chars[..i].iter().rposition(|c| c.text == "\n").map_or(0, |p| p + 1);
    let end = chars[i..].iter().position(|c| c.text == "\n").map_or(chars.len(), |p| i + p);
    start..end
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
}

/// Result of moving a caret when it may cross a page boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaretStep {
    /// Stayed on the same page at this offset.
    Same(usize),
    /// Crossed before the start of the page (carry desired x for `Up`).
    PrevPage(Option<u32>),
    /// Crossed past the end of the page (carry desired x for `Down`).
    NextPage(Option<u32>),
}

/// Moves a caret on one page, reporting when the motion crosses onto the
/// previous or next page.
pub fn step_caret(chars: &[TextChar], caret: usize, m: Move) -> CaretStep {
    let n = chars.len();
    let caret = caret.min(n);
    match m {
        Move::Left => {
            if caret > 0 {
                CaretStep::Same(caret - 1)
            } else {
                CaretStep::PrevPage(None)
            }
        }
        Move::Right => {
            if caret < n {
                CaretStep::Same(caret + 1)
            } else {
                CaretStep::NextPage(None)
            }
        }
        Move::LineStart => CaretStep::Same(line_at(chars, caret).start),
        Move::LineEnd => CaretStep::Same(line_at(chars, caret).end),
        Move::Up | Move::Down => {
            if n == 0 {
                return if m == Move::Up { CaretStep::PrevPage(None) } else { CaretStep::NextPage(None) };
            }
            let line = line_at(chars, caret.min(n - 1));
            let x = caret_x(chars, caret);
            let target = match m {
                Move::Up if line.start > 0 => line_at(chars, line.start - 1),
                Move::Down if line.end + 1 < n => line_at(chars, line.end + 1),
                Move::Up => return CaretStep::PrevPage(x.map(f32::to_bits)),
                Move::Down => return CaretStep::NextPage(x.map(f32::to_bits)),
                _ => unreachable!(),
            };
            CaretStep::Same(closest_in_line(chars, target, x))
        }
    }
}

/// Lands a caret entering `chars` from an adjacent page: on the first line
/// when entering from above (`from_prev == true`), or on the last line when
/// entering from below (`from_prev == false`).
pub fn land_on_page(chars: &[TextChar], from_prev: bool, x_bits: Option<u32>) -> usize {
    let n = chars.len();
    if n == 0 {
        return 0;
    }
    match x_bits.map(f32::from_bits) {
        Some(x) => {
            let line = if from_prev { line_at(chars, 0) } else { line_at(chars, n - 1) };
            closest_in_line(chars, line, Some(x))
        }
        None => {
            if from_prev {
                1.min(n)
            } else {
                n.saturating_sub(1)
            }
        }
    }
}

fn closest_in_line(chars: &[TextChar], target: Range<usize>, x: Option<f32>) -> usize {
    let Some(x) = x else { return target.start };
    (target.start..=target.end)
        .min_by(|&a, &b| {
            let da = caret_x(chars, a).map_or(f32::MAX, |v| (v - x).abs());
            let db = caret_x(chars, b).map_or(f32::MAX, |v| (v - x).abs());
            da.total_cmp(&db)
        })
        .unwrap_or(target.start)
}

/// Horizontal position of a caret (left edge of the next character, or the
/// right edge of the previous one).
fn caret_x(chars: &[TextChar], caret: usize) -> Option<f32> {
    chars.get(caret).and_then(|c| c.rect).map(|r| r[0]).or_else(|| {
        let prev = caret.checked_sub(1)?;
        chars.get(prev).and_then(|c| c.rect).map(|r| r[2])
    })
}

/// The selected text, with surrounding whitespace trimmed.
pub fn selected_text(chars: &[TextChar], range: Range<usize>) -> String {
    let end = range.end.min(chars.len());
    let start = range.start.min(end);
    k_pdf::chars_to_string(&chars[start..end]).trim().to_string()
}

/// Highlight rectangles for a range: neighbouring characters on the same
/// line are merged so the highlight has no seams between letters.
pub fn highlight_rects(chars: &[TextChar], range: Range<usize>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    let mut current: Option<Rect> = None;
    for c in chars.get(range).unwrap_or_default() {
        if c.text == "\n" {
            out.extend(current.take());
            continue;
        }
        let Some(r) = rect_of(c) else { continue };
        current = Some(match current {
            // Same line: the boxes overlap vertically by more than half.
            Some(cur) if overlap(cur, r) > 0.5 * r.height().min(cur.height()) => cur.union(r),
            Some(cur) => {
                out.push(cur);
                r
            }
            None => r,
        });
    }
    out.extend(current);
    out
}

fn overlap(a: Rect, b: Rect) -> f32 {
    (a.bottom().min(b.bottom()) - a.top().max(b.top())).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "ab cd\nef": 10pt-wide letters, lines at y 0–10 and 20–30.
    fn sample() -> Vec<TextChar> {
        let ch = |t: &str, x: f32, y: f32| TextChar { text: t.into(), rect: Some([x, y, x + 10.0, y + 10.0]) };
        let sep = |t: &str| TextChar { text: t.into(), rect: None };
        vec![
            ch("a", 0.0, 0.0),
            ch("b", 10.0, 0.0),
            sep(" "),
            ch("c", 30.0, 0.0),
            ch("d", 40.0, 0.0),
            sep("\n"),
            ch("e", 0.0, 20.0),
            ch("f", 10.0, 20.0),
        ]
    }

    #[test]
    fn hit_testing() {
        let c = sample();
        assert_eq!(caret_at(&c, Pos2::new(2.0, 5.0)), Some(0)); // left half of "a"
        assert_eq!(caret_at(&c, Pos2::new(8.0, 5.0)), Some(1)); // right half of "a"
        assert_eq!(caret_at(&c, Pos2::new(100.0, 5.0)), Some(5)); // past the line end
        assert_eq!(caret_at(&c, Pos2::new(12.0, 27.0)), Some(7)); // second line
        assert_eq!(caret_at(&[], Pos2::ZERO), None);
        assert!(is_over_text(&c, Pos2::new(35.0, 5.0)));
        assert!(!is_over_text(&c, Pos2::new(35.0, 15.0)));
    }

    #[test]
    fn words_lines_and_text() {
        let c = sample();
        assert_eq!(word_at(&c, 4), 3..5);
        assert_eq!(word_at(&c, 2), 2..3); // the space itself
        assert_eq!(line_at(&c, 1), 0..5);
        assert_eq!(line_at(&c, 7), 6..8);
        assert_eq!(selected_text(&c, 0..8), "ab cd\nef");
        assert_eq!(selected_text(&c, 1..4), "b c");
    }

    #[test]
    fn caret_movement() {
        let c = sample();
        assert_eq!(step_caret(&c, 0, Move::Left), CaretStep::PrevPage(None));
        assert_eq!(step_caret(&c, 0, Move::Right), CaretStep::Same(1));
        assert_eq!(step_caret(&c, 8, Move::Right), CaretStep::NextPage(None));
        assert_eq!(step_caret(&c, 1, Move::Down), CaretStep::Same(7)); // x = 10 → before "f"
        assert_eq!(step_caret(&c, 7, Move::Up), CaretStep::Same(1));
        assert_eq!(step_caret(&c, 7, Move::Down), CaretStep::NextPage(Some(10.0f32.to_bits())));
        assert_eq!(step_caret(&c, 1, Move::Up), CaretStep::PrevPage(Some(10.0f32.to_bits())));
        assert_eq!(step_caret(&c, 3, Move::LineStart), CaretStep::Same(0));
        assert_eq!(step_caret(&c, 3, Move::LineEnd), CaretStep::Same(5));
        // Landing on another page preserves the x column.
        assert_eq!(land_on_page(&c, true, Some(10.0f32.to_bits())), 1);
        assert_eq!(land_on_page(&c, false, Some(10.0f32.to_bits())), 7);
        assert_eq!(land_on_page(&c, true, None), 1);
        assert_eq!(land_on_page(&c, false, None), 7);
    }

    #[test]
    fn cross_page_ranges_and_reordering() {
        // Reordered pages: key 2 first, then key 0, then key 1.
        let order = [2, 0, 1];
        // Forward from key 2 offset 3 to key 1 offset 5.
        let sel = Selection { anchor: Caret { page: 2, offset: 3 }, focus: Caret { page: 1, offset: 5 } };
        assert_eq!(sel.pages(&order), vec![2, 0, 1]);
        assert_eq!(sel.range_on(2, 10, &order), Some(3..10));
        assert_eq!(sel.range_on(0, 8, &order), Some(0..8)); // full middle page
        assert_eq!(sel.range_on(1, 12, &order), Some(0..5));

        // Backward (anchor on key 1, focus dragged up to key 2) gives identical ranges.
        let rev = Selection { anchor: Caret { page: 1, offset: 5 }, focus: Caret { page: 2, offset: 3 } };
        assert_eq!(rev.pages(&order), vec![2, 0, 1]);
        assert_eq!(rev.range_on(2, 10, &order), Some(3..10));
        assert_eq!(rev.range_on(0, 8, &order), Some(0..8));
        assert_eq!(rev.range_on(1, 12, &order), Some(0..5));

        // Single-page selection does not spill onto neighbors.
        let one = Selection::single(0, 6, 2);
        assert_eq!(one.range_on(2, 10, &order), None);
        assert_eq!(one.range_on(0, 8, &order), Some(2..6));
        assert_eq!(one.range_on(1, 12, &order), None);
    }

    #[test]
    fn highlights_merge_per_line() {
        let c = sample();
        let r = highlight_rects(&c, 0..8);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].left(), r[0].right()), (0.0, 50.0));
        assert_eq!((r[1].top(), r[1].right()), (20.0, 20.0));
    }
}
