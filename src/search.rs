//! Finding words in a page's text.
//!
//! The page's characters (from [`TextExtractor`](crate::TextExtractor), or
//! read from its images by `ocr`) are matched against a phrase. Spaces and
//! line breaks all count as one space, so a phrase is found when it wraps
//! onto the next line; case is ignored unless asked for. Each match comes
//! back as the rectangles it covers on the page (one per line it's on).

use crate::text::TextChar;

/// What to look for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// The phrase, normalized (see [`normalize`]).
    needle: Vec<char>,
    match_case: bool,
    whole_words: bool,
}

/// A place the phrase was found: `[left, top, right, bottom]` rectangles in
/// display points, one per line, and the character range in the page text.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub rects: Vec<[f32; 4]>,
    pub chars: std::ops::Range<usize>,
}

impl Query {
    /// `None` when the phrase is only spaces.
    pub fn new(phrase: &str, match_case: bool, whole_words: bool) -> Option<Query> {
        let mut needle = Vec::new();
        for c in phrase.chars() {
            push_normalized(&mut needle, c, match_case);
        }
        while needle.first() == Some(&' ') {
            needle.remove(0);
        }
        while needle.last() == Some(&' ') {
            needle.pop();
        }
        (!needle.is_empty()).then_some(Query { needle, match_case, whole_words })
    }

    /// The page text, normalized, with the index of the character each
    /// normalized character came from.
    fn normalized(&self, chars: &[TextChar]) -> (Vec<char>, Vec<usize>) {
        let mut text: Vec<char> = Vec::new();
        let mut from: Vec<usize> = Vec::new();
        for (i, c) in chars.iter().enumerate() {
            // Line breaks between adjacent CJK ideographs/kana don't introduce
            // a word space, so wrapped phrases like "机器\n学习" match "机器学习".
            if c.text == "\n"
                && text.last().is_some_and(|&prev| crate::bidi::is_cjk_ideograph_or_kana(prev))
                && next_non_ws_char(&chars[i + 1..]).is_some_and(crate::bidi::is_cjk_ideograph_or_kana)
            {
                continue;
            }
            for ch in c.text.chars() {
                let before = text.len();
                push_normalized(&mut text, ch, self.match_case);
                from.extend(std::iter::repeat_n(i, text.len() - before));
            }
        }
        (text, from)
    }

    /// Every place the phrase appears in `chars`, in order.
    pub fn find(&self, chars: &[TextChar]) -> Vec<Match> {
        let (text, from) = self.normalized(chars);
        let n = self.needle.len();
        let mut out = Vec::new();
        let mut i = 0;
        while i + n <= text.len() {
            if text[i..i + n] == self.needle[..]
                && (!self.whole_words || (is_boundary(&text, i) && is_boundary(&text, i + n)))
            {
                let range = from[i]..from[i + n - 1] + 1;
                out.push(Match { rects: line_rects(&chars[range.clone()]), chars: range });
                i += n;
            } else {
                i += 1;
            }
        }
        out
    }
}

impl Query {
    /// Like [`find`](Self::find), but allowing a letter in six to be
    /// wrong, missing or extra: for text read from images, where OCR
    /// misreads a letter now and then ("San Djego"). Phrases shorter than
    /// six letters must match exactly.
    pub fn find_approximately(&self, chars: &[TextChar]) -> Vec<Match> {
        let m = self.needle.len();
        let allowed = (m / 6) as u32;
        if allowed == 0 {
            return self.find(chars);
        }
        let (text, from) = self.normalized(chars);
        // Sellers' algorithm: edit distance of the phrase against text
        // ending at each position (a match may start anywhere), keeping
        // where the best alignment starts.
        let mut prev: Vec<(u32, usize)> = (0..=m).map(|i| (i as u32, 0)).collect();
        let mut cur = prev.clone();
        let mut ends: Vec<(u32, usize, usize)> = Vec::new(); // (cost, start, end)
        for j in 1..=text.len() {
            cur[0] = (0, j);
            for i in 1..=m {
                let sub = (prev[i - 1].0 + (self.needle[i - 1] != text[j - 1]) as u32, prev[i - 1].1);
                let skip = (prev[i].0 + 1, prev[i].1);
                let extra = (cur[i - 1].0 + 1, cur[i - 1].1);
                cur[i] = [sub, skip, extra].into_iter().min_by_key(|c| c.0).unwrap();
            }
            if cur[m].0 <= allowed {
                ends.push((cur[m].0, cur[m].1, j));
            }
            std::mem::swap(&mut prev, &mut cur);
        }
        // Of overlapping candidates, the closest one; then the next one
        // that starts after it.
        let mut out = Vec::new();
        let mut last_end = 0;
        let mut i = 0;
        while i < ends.len() {
            let mut best = ends[i];
            let mut k = i + 1;
            while k < ends.len() && ends[k].1 < best.2 {
                if ends[k].0 < best.0 {
                    best = ends[k];
                }
                k += 1;
            }
            i = k;
            let (_, mut start, mut end) = best;
            while start < end && text[start] == ' ' {
                start += 1;
            }
            while end > start && text[end - 1] == ' ' {
                end -= 1;
            }
            if start < last_end || end <= start {
                continue;
            }
            if self.whole_words && !(is_boundary(&text, start) && is_boundary(&text, end)) {
                continue;
            }
            last_end = end;
            let range = from[start]..from[end - 1] + 1;
            out.push(Match { rects: line_rects(&chars[range.clone()]), chars: range });
        }
        out
    }
}

/// First non-whitespace, non-control character in `chars`.
fn next_non_ws_char(chars: &[TextChar]) -> Option<char> {
    for tc in chars {
        for c in tc.text.chars() {
            if !c.is_whitespace() && !crate::bidi::is_bidi_control(c) {
                return Some(c);
            }
        }
    }
    None
}

/// Lower case (unless `match_case`), every kind of space as one space, and
/// typographic quotes, dashes, ligatures, fullwidth CJK ASCII, Arabic/Hebrew
/// presentation forms, and RTL diacritics normalized to their plain forms.
fn push_normalized(out: &mut Vec<char>, c: char, match_case: bool) {
    if c == '\u{00AD}' || crate::bidi::is_bidi_control(c) || crate::bidi::is_rtl_diacritic(c) {
        return;
    }
    if let Some(fw) = crate::bidi::normalize_fullwidth(c) {
        push_normalized(out, fw, match_case);
        return;
    }
    if let Some(repl) = crate::bidi::normalize_presentation_form(c) {
        for ch in repl.chars() {
            push_normalized(out, ch, match_case);
        }
        return;
    }
    if c.is_whitespace() {
        if out.last() != Some(&' ') {
            out.push(' ');
        }
        return;
    }
    let plain: &[char] = match c {
        '\u{2018}' | '\u{2019}' | '\u{201B}' | '\u{2032}' => &['\''],
        '\u{201C}' | '\u{201D}' | '\u{201F}' | '\u{2033}' => &['"'],
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2212}' => &['-'],
        '\u{FB00}' => &['f', 'f'],
        '\u{FB01}' => &['f', 'i'],
        '\u{FB02}' => &['f', 'l'],
        '\u{FB03}' => &['f', 'f', 'i'],
        '\u{FB04}' => &['f', 'f', 'l'],
        _ => &[],
    };
    if !plain.is_empty() {
        out.extend_from_slice(plain);
    } else if match_case {
        out.push(c);
    } else {
        let folded = crate::bidi::fold_arabic_search(c);
        out.extend(folded.to_lowercase());
    }
}

/// Whether a word can start or end at `i` in `text`.
fn is_boundary(text: &[char], i: usize) -> bool {
    if i == 0 || i == text.len() {
        return true;
    }
    let (a, b) = (text[i - 1], text[i]);
    if crate::bidi::is_cjk_ideograph_or_kana(a) || crate::bidi::is_cjk_ideograph_or_kana(b) {
        return true;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    !(word(a) && word(b))
}

/// The characters' rectangles joined into one per line (or one per vertical
/// CJK column), handling LTR, RTL, and vertical text directions.
fn line_rects(chars: &[TextChar]) -> Vec<[f32; 4]> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Dir {
        Single,
        Horizontal,
        Vertical,
    }
    let mut out: Vec<([f32; 4], Dir)> = Vec::new();
    let mut broke = false;
    for c in chars {
        let Some(r) = c.rect else {
            if c.text == "\n" {
                broke = true;
            }
            continue;
        };
        if !broke
            && let Some((last, dir)) = out.last_mut()
        {
            let y_ov = last[3].min(r[3]) - last[1].max(r[1]);
            let min_h = (last[3] - last[1]).min(r[3] - r[1]).max(0.1);
            let h_gap = (r[0] - last[2]).max(last[0] - r[2]);
            if *dir != Dir::Vertical && y_ov > 0.5 * min_h && h_gap <= 2.5 * min_h {
                *last = [last[0].min(r[0]), last[1].min(r[1]), last[2].max(r[2]), last[3].max(r[3])];
                *dir = Dir::Horizontal;
                continue;
            }
            let x_ov = last[2].min(r[2]) - last[0].max(r[0]);
            let min_w = (last[2] - last[0]).min(r[2] - r[0]).max(0.1);
            let v_gap = (r[1] - last[3]).max(last[1] - r[3]);
            if *dir != Dir::Horizontal && x_ov > 0.5 * min_w && v_gap <= 2.5 * min_w {
                *last = [last[0].min(r[0]), last[1].min(r[1]), last[2].max(r[2]), last[3].max(r[3])];
                *dir = Dir::Vertical;
                continue;
            }
        }
        broke = false;
        out.push((r, Dir::Single));
    }
    out.into_iter().map(|(r, _)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Characters 10 points wide, lines 20 points apart ('\n' starts a line).
    fn page(text: &str) -> Vec<TextChar> {
        let (mut x, mut y) = (0.0, 0.0);
        text.chars()
            .map(|c| {
                if c == '\n' {
                    (x, y) = (0.0, y + 20.0);
                    return TextChar { text: "\n".into(), rect: None };
                }
                x += 10.0;
                TextChar { text: c.to_string(), rect: Some([x - 10.0, y, x, y + 12.0]) }
            })
            .collect()
    }

    #[test]
    fn finds_phrases_ignoring_case_and_line_breaks() {
        let chars = page("The quick brown\nfox. THE END");
        let q = Query::new("the", false, false).unwrap();
        let found = q.find(&chars);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].rects, vec![[0.0, 0.0, 30.0, 12.0]]);
        // Across the line break: one rectangle per line.
        let q = Query::new("brown  fox", false, false).unwrap();
        let found = q.find(&chars);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rects.len(), 2);
        assert!(Query::new("the", true, false).unwrap().find(&chars).is_empty());
        assert_eq!(Query::new("THE", true, false).unwrap().find(&chars).len(), 1);
    }

    #[test]
    fn approximate_matches_for_text_read_from_images() {
        let chars = page("Taxi from San Djego Airport; Sun Dieso; San Diego");
        let q = Query::new("San Diego", false, false).unwrap();
        assert_eq!(q.find(&chars).len(), 1);
        // One letter in six may be off: "San Djego" (one), not "Sun Dieso" (two).
        let found = q.find_approximately(&chars);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].chars, 10..19);
        // Short words must match exactly.
        assert_eq!(Query::new("Taxi", false, false).unwrap().find_approximately(&page("Tax1 Taxi")).len(), 1);
    }

    #[test]
    fn whole_words_and_typography() {
        let chars = page("theory of the \u{FB01}eld \u{201C}it\u{2019}s\u{201D}");
        assert_eq!(Query::new("the", false, false).unwrap().find(&chars).len(), 2);
        assert_eq!(Query::new("the", false, true).unwrap().find(&chars).len(), 1);
        assert_eq!(Query::new("field", false, true).unwrap().find(&chars).len(), 1);
        assert_eq!(Query::new("\"it's\"", false, false).unwrap().find(&chars).len(), 1);
        assert!(Query::new("   ", false, false).is_none());
    }

    #[test]
    fn finds_arabic_hebrew_and_cjk_text() {
        // Vocalized Arabic with Alef variant and presentation forms:
        // "السَّلَامُ عَلَيْكُمْ" + "أهلاً" + RTL logical rects (right-to-left).
        let mut rtl_chars = Vec::new();
        let mut x = 200.0f32;
        for c in "السَّلَامُ أَهْلاً".chars() {
            if c == ' ' {
                rtl_chars.push(TextChar { text: " ".into(), rect: None });
                x -= 6.0;
            } else {
                x -= 8.0;
                rtl_chars.push(TextChar { text: c.to_string(), rect: Some([x, 10.0, x + 8.0, 22.0]) });
            }
        }
        // Unvocalized query with plain Alef matches vocalized Arabic and merges into 1 highlight rect!
        let found = Query::new("السلام اهلا", false, false).unwrap().find(&rtl_chars);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rects.len(), 1);

        // Hebrew with niqqud matched by unpointed query.
        let heb = page("שָׁלוֹם עוֹלָם");
        assert_eq!(Query::new("שלום", false, true).unwrap().find(&heb).len(), 1);

        // CJK phrase wrapped across a line break matches seamlessly, with 2 rects.
        let cjk = page("机器\n学习 ＰＤＦ");
        let m = Query::new("机器学习", false, true).unwrap().find(&cjk);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].rects.len(), 2);
        // Fullwidth Latin matches plain ASCII.
        assert_eq!(Query::new("pdf", false, true).unwrap().find(&cjk).len(), 1);

        // Vertical CJK column merges into 1 vertical highlight rect.
        let vert: Vec<TextChar> = "東京都"
            .chars()
            .enumerate()
            .map(|(i, c)| TextChar {
                text: c.to_string(),
                rect: Some([100.0, 10.0 + i as f32 * 12.0, 112.0, 22.0 + i as f32 * 12.0]),
            })
            .collect();
        let vm = Query::new("東京", false, true).unwrap().find(&vert);
        assert_eq!(vm.len(), 1);
        assert_eq!(vm[0].rects, vec![[100.0, 10.0, 112.0, 34.0]]);
    }
}
