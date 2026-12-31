//! Right-to-left (Arabic, Hebrew, Persian, Urdu) and CJK script helpers:
//! character classification, Arabic/Hebrew presentation-form normalization,
//! fullwidth CJK normalization, and visual-to-logical BiDi line reordering.

use crate::text::TextChar;

/// True for Arabic script characters (including Persian/Urdu extensions and
/// Arabic Presentation Forms A/B).
pub(crate) fn is_arabic_char(c: char) -> bool {
    matches!(
        c as u32,
        0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x08A0..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF
    )
}

/// True for Hebrew script characters (including Hebrew Presentation Forms).
pub(crate) fn is_hebrew_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x05FF | 0xFB1D..=0xFB4F)
}

/// True for strong right-to-left script characters (Arabic, Hebrew, Syriac,
/// Thaana, NKo, Samaritan, Mandaic) excluding combining marks and digits.
pub(crate) fn is_rtl_char(c: char) -> bool {
    if is_rtl_diacritic(c) || is_arabic_indic_digit(c) {
        return false;
    }
    matches!(
        c as u32,
        0x0590..=0x05FF
            | 0x0600..=0x06FF
            | 0x0700..=0x074F
            | 0x0750..=0x07BF
            | 0x07C0..=0x08FF
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFC
    )
}

/// True for Arabic-Indic (`٠-٩`) and Extended Arabic-Indic (`۰-۹`) digits.
/// In Unicode BiDi, numbers run left-to-right even inside RTL text.
pub(crate) fn is_arabic_indic_digit(c: char) -> bool {
    matches!(c as u32, 0x0660..=0x0669 | 0x06F0..=0x06F9)
}

/// True for Arabic tashkeel/harakat/tatweel and Hebrew niqqud/cantillation.
pub(crate) fn is_rtl_diacritic(c: char) -> bool {
    matches!(
        c as u32,
        0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0640
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06ED
    )
}

/// True for invisible BiDi / zero-width formatting controls.
pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(
        c as u32,
        0x061C
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2066..=0x2069
            | 0xFEFF
    )
}

/// True for Han ideographs, Hiragana, Katakana, and Bopomofo — CJK scripts
/// written without inter-word spaces.
pub(crate) fn is_cjk_ideograph_or_kana(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF
            | 0x3100..=0x312F
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF65..=0xFF9F
            | 0x20000..=0x323AF
    )
}

/// True for Hangul syllables and Jamo.
pub(crate) fn is_hangul_char(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF)
}

/// True for Japanese Hiragana or Katakana.
pub(crate) fn is_kana_char(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F)
}

/// True for any CJK character (Han, Kana, Hangul, CJK punctuation).
pub(crate) fn is_cjk_char(c: char) -> bool {
    is_cjk_ideograph_or_kana(c)
        || is_hangul_char(c)
        || matches!(c as u32, 0x3000..=0x303F | 0xFE30..=0xFE4F | 0xFF01..=0xFF60)
}

/// True for strong left-to-right alphabetic/ideographic characters.
pub(crate) fn is_strong_ltr_char(c: char) -> bool {
    c.is_alphabetic() && !is_rtl_char(c) && !is_rtl_diacritic(c)
}

/// Counts `(rtl_chars, ltr_chars)` in a slice of `TextChar`s.
pub(crate) fn count_direction_chars(chars: &[TextChar]) -> (usize, usize) {
    let (mut rtl, mut ltr) = (0usize, 0usize);
    for tc in chars {
        for c in tc.text.chars() {
            if is_rtl_char(c) {
                rtl += 1;
            } else if is_strong_ltr_char(c) {
                ltr += 1;
            }
        }
    }
    (rtl, ltr)
}

/// True when a line or block is predominantly right-to-left.
pub(crate) fn is_predominantly_rtl(chars: &[TextChar]) -> bool {
    let (rtl, ltr) = count_direction_chars(chars);
    rtl > 0 && rtl >= ltr
}

/// Maps an Arabic or Hebrew Presentation Form code point (`U+FB1D..=U+FEFC`)
/// to its canonical Unicode string (including Lam-Alef ligatures like
/// `ﻻ` → `"لا"`). Returns `None` for non-presentation-form characters.
pub(crate) fn normalize_presentation_form(c: char) -> Option<&'static str> {
    let s = match c as u32 {
        // Hebrew Presentation Forms (U+FB1D..=U+FB4F)
        0xFB1D => "י",
        0xFB1F => "יי",
        0xFB20 => "ע",
        0xFB21 => "א",
        0xFB22 => "ד",
        0xFB23 => "ה",
        0xFB24 => "כ",
        0xFB25 => "ל",
        0xFB26 => "ם",
        0xFB27 => "ר",
        0xFB28 => "ת",
        0xFB2A..=0xFB2D => "ש",
        0xFB2E..=0xFB30 => "א",
        0xFB31 => "ב",
        0xFB32 => "ג",
        0xFB33 => "ד",
        0xFB34 => "ה",
        0xFB35 => "ו",
        0xFB36 => "ז",
        0xFB38 => "ט",
        0xFB39 => "י",
        0xFB3A => "ך",
        0xFB3B => "כ",
        0xFB3C => "ל",
        0xFB3E => "מ",
        0xFB40 => "נ",
        0xFB41 => "ס",
        0xFB43 => "ף",
        0xFB44 => "פ",
        0xFB46 => "צ",
        0xFB47 => "ק",
        0xFB48 => "ר",
        0xFB49 => "ש",
        0xFB4A => "ת",
        0xFB4B => "ו",
        0xFB4C => "ב",
        0xFB4D => "כ",
        0xFB4E => "פ",
        0xFB4F => "אל",

        // Arabic Presentation Forms-A (Persian/Urdu/Arabic contextual letters)
        0xFB50..=0xFB51 => "ٱ",
        0xFB56..=0xFB59 => "پ",
        0xFB66..=0xFB69 => "ٹ",
        0xFB7A..=0xFB7D => "چ",
        0xFB88..=0xFB89 => "ڈ",
        0xFB8A..=0xFB8B => "ژ",
        0xFB8C..=0xFB8D => "ڑ",
        0xFB8E..=0xFB91 => "ک",
        0xFB92..=0xFB95 => "گ",
        0xFB9E..=0xFB9F => "ں",
        0xFBA4..=0xFBA5 => "ۀ",
        0xFBA6..=0xFBA9 => "ہ",
        0xFBAA..=0xFBAD => "ھ",
        0xFBAE..=0xFBAF => "ے",
        0xFBFC..=0xFBFF => "ی",
        0xFDF2 => "الله",

        // Arabic Presentation Forms-B (U+FE70..=U+FEFC)
        0xFE70 | 0xFE71 => "\u{064B}",
        0xFE72 => "\u{064C}",
        0xFE74 => "\u{064D}",
        0xFE76 | 0xFE77 => "\u{064E}",
        0xFE78 | 0xFE79 => "\u{064F}",
        0xFE7A | 0xFE7B => "\u{0650}",
        0xFE7C | 0xFE7D => "\u{0651}",
        0xFE7E | 0xFE7F => "\u{0652}",
        0xFE80 => "ء",
        0xFE81..=0xFE82 => "آ",
        0xFE83..=0xFE84 => "أ",
        0xFE85..=0xFE86 => "ؤ",
        0xFE87..=0xFE88 => "إ",
        0xFE89..=0xFE8C => "ئ",
        0xFE8D..=0xFE8E => "ا",
        0xFE8F..=0xFE92 => "ب",
        0xFE93..=0xFE94 => "ة",
        0xFE95..=0xFE98 => "ت",
        0xFE99..=0xFE9C => "ث",
        0xFE9D..=0xFEA0 => "ج",
        0xFEA1..=0xFEA4 => "ح",
        0xFEA5..=0xFEA8 => "خ",
        0xFEA9..=0xFEAA => "د",
        0xFEAB..=0xFEAC => "ذ",
        0xFEAD..=0xFEAE => "ر",
        0xFEAF..=0xFEB0 => "ز",
        0xFEB1..=0xFEB4 => "س",
        0xFEB5..=0xFEB8 => "ش",
        0xFEB9..=0xFEBC => "ص",
        0xFEBD..=0xFEC0 => "ض",
        0xFEC1..=0xFEC4 => "ط",
        0xFEC5..=0xFEC8 => "ظ",
        0xFEC9..=0xFECC => "ع",
        0xFECD..=0xFED0 => "غ",
        0xFED1..=0xFED4 => "ف",
        0xFED5..=0xFED8 => "ق",
        0xFED9..=0xFEDC => "ك",
        0xFEDD..=0xFEE0 => "ل",
        0xFEE1..=0xFEE4 => "م",
        0xFEE5..=0xFEE8 => "ن",
        0xFEE9..=0xFEEC => "ه",
        0xFEED..=0xFEEE => "و",
        0xFEEF..=0xFEF0 => "ى",
        0xFEF1..=0xFEF4 => "ي",
        0xFEF5..=0xFEF6 => "لآ",
        0xFEF7..=0xFEF8 => "لأ",
        0xFEF9..=0xFEFA => "لإ",
        0xFEFB..=0xFEFC => "لا",
        _ => return None,
    };
    Some(s)
}

/// Replaces Arabic and Hebrew presentation forms in `s` with canonical Unicode.
pub(crate) fn normalize_presentation_forms(s: &str) -> String {
    if !s.chars().any(|c| matches!(c as u32, 0xFB1D..=0xFDFF | 0xFE70..=0xFEFC)) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if let Some(repl) = normalize_presentation_form(c) {
            out.push_str(repl);
        } else {
            out.push(c);
        }
    }
    out
}

/// Maps fullwidth ASCII (`U+FF01..=U+FF5E`) and ideographic space (`U+3000`)
/// to their plain ASCII equivalents.
pub(crate) fn normalize_fullwidth(c: char) -> Option<char> {
    match c as u32 {
        0x3000 => Some(' '),
        0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0),
        _ => None,
    }
}

/// Case-insensitive Arabic letter folding for search (Alef variants → `ا`,
/// Alef Maksura / Farsi Yeh → `ي`, Farsi Kaf → `ك`).
pub(crate) fn fold_arabic_search(c: char) -> char {
    match c {
        'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
        'ى' | 'ی' => 'ي',
        'ک' => 'ك',
        _ => c,
    }
}

/// Mirrors paired bracket characters when converting between visual and
/// logical RTL order.
fn mirror_bracket(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        ')' => Some('('),
        '[' => Some(']'),
        ']' => Some('['),
        '{' => Some('}'),
        '}' => Some('{'),
        '<' => Some('>'),
        '>' => Some('<'),
        '«' => Some('»'),
        '»' => Some('«'),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BiDiClass {
    Rtl,
    Ltr,
    /// Digit or numeric separator that stays LTR inside RTL text.
    Num,
    Neutral,
}

fn char_bidi_class(tc: &TextChar) -> BiDiClass {
    let mut saw_ltr = false;
    let mut saw_num = false;
    for c in tc.text.chars() {
        if is_rtl_char(c) {
            return BiDiClass::Rtl;
        }
        if is_strong_ltr_char(c) {
            saw_ltr = true;
        } else if c.is_ascii_digit() || is_arabic_indic_digit(c) {
            saw_num = true;
        }
    }
    if saw_ltr {
        BiDiClass::Ltr
    } else if saw_num {
        BiDiClass::Num
    } else {
        BiDiClass::Neutral
    }
}

fn is_ltr_joiner(tc: &TextChar) -> bool {
    matches!(tc.text.as_str(), " " | "." | "," | ":" | "-" | "/" | "_" | "+" | "%" | "'")
}

/// Converts a predominantly-RTL line segment from visual left-to-right glyph
/// order to logical reading order, keeping embedded LTR runs (English words,
/// digits, URLs) left-to-right and preserving each character's exact `rect`.
///
/// If the segment's RTL glyphs already progress right-to-left (i.e. the PDF
/// wrote logical order), it is left unchanged.
pub(crate) fn reorder_visual_rtl_segment(chars: &mut [TextChar]) {
    if chars.len() < 2 || !is_predominantly_rtl(chars) {
        return;
    }

    // Determine whether RTL glyphs in this segment progress left-to-right
    // (visual order) or right-to-left (already logical order).
    let mut prev_x: Option<f32> = None;
    let (mut rightward, mut leftward) = (0usize, 0usize);
    for tc in chars.iter() {
        if char_bidi_class(tc) != BiDiClass::Rtl {
            continue;
        }
        let Some(r) = tc.rect else { continue };
        let cx = (r[0] + r[2]) * 0.5;
        if let Some(px) = prev_x {
            if cx > px + 0.5 {
                rightward += 1;
            } else if cx < px - 0.5 {
                leftward += 1;
            }
        }
        prev_x = Some(cx);
    }

    // Already in logical right-to-left order.
    if leftward >= rightward && (leftward > 0 || rightward == 0) {
        return;
    }

    // Reverse the entire segment so rightmost RTL glyphs come first.
    chars.reverse();

    // Re-reverse embedded LTR/numeric runs (including internal spaces/punctuation
    // connecting two LTR/numeric tokens) so "Hello 2026" stays "Hello 2026".
    let classes: Vec<BiDiClass> = chars.iter().map(char_bidi_class).collect();
    let mut in_ltr_run = vec![false; chars.len()];
    let mut i = 0;
    while i < chars.len() {
        if !matches!(classes[i], BiDiClass::Ltr | BiDiClass::Num) {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i + 1;
        let mut j = end;
        while j < chars.len() {
            if matches!(classes[j], BiDiClass::Ltr | BiDiClass::Num) {
                end = j + 1;
                j += 1;
            } else if classes[j] == BiDiClass::Neutral && is_ltr_joiner(&chars[j]) {
                j += 1;
            } else {
                break;
            }
        }
        if end > start + 1 {
            chars[start..end].reverse();
        }
        for flag in &mut in_ltr_run[start..end] {
            *flag = true;
        }
        i = end;
    }

    // Mirror paired brackets outside embedded LTR runs.
    for (tc, &ltr) in chars.iter_mut().zip(&in_ltr_run) {
        if !ltr && tc.text.chars().count() == 1
            && let Some(c) = tc.text.chars().next()
            && let Some(m) = mirror_bracket(c)
        {
            tc.text = m.to_string();
        }
    }
}

/// Reorders a single RTL OCR line decoded left-to-right across the image into
/// logical reading order (same rules as [`reorder_visual_rtl_segment`],
/// assuming visual LTR input even without rect-direction voting).
pub(crate) fn reorder_visual_ltr_to_logical_rtl(chars: &mut [TextChar]) {
    if chars.len() < 2 || !is_predominantly_rtl(chars) {
        return;
    }
    chars.reverse();

    let classes: Vec<BiDiClass> = chars.iter().map(char_bidi_class).collect();
    let mut in_ltr_run = vec![false; chars.len()];
    let mut i = 0;
    while i < chars.len() {
        if !matches!(classes[i], BiDiClass::Ltr | BiDiClass::Num) {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i + 1;
        let mut j = end;
        while j < chars.len() {
            if matches!(classes[j], BiDiClass::Ltr | BiDiClass::Num) {
                end = j + 1;
                j += 1;
            } else if classes[j] == BiDiClass::Neutral && is_ltr_joiner(&chars[j]) {
                j += 1;
            } else {
                break;
            }
        }
        if end > start + 1 {
            chars[start..end].reverse();
        }
        for flag in &mut in_ltr_run[start..end] {
            *flag = true;
        }
        i = end;
    }

    for (tc, &ltr) in chars.iter_mut().zip(&in_ltr_run) {
        if !ltr && tc.text.chars().count() == 1
            && let Some(c) = tc.text.chars().next()
            && let Some(m) = mirror_bracket(c)
        {
            tc.text = m.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::chars_to_string;

    fn visual_ltr_line(s: &str) -> Vec<TextChar> {
        let mut x = 10.0f32;
        s.chars()
            .map(|c| {
                if c == ' ' {
                    x += 4.0;
                    TextChar { text: " ".into(), rect: None }
                } else {
                    let r = [x, 10.0, x + 6.0, 20.0];
                    x += 6.0;
                    TextChar { text: c.to_string(), rect: Some(r) }
                }
            })
            .collect()
    }

    fn logical_rtl_line(s: &str) -> Vec<TextChar> {
        let mut x = 200.0f32;
        s.chars()
            .map(|c| {
                if c == ' ' {
                    x -= 4.0;
                    TextChar { text: " ".into(), rect: None }
                } else {
                    x -= 6.0;
                    TextChar { text: c.to_string(), rect: Some([x, 10.0, x + 6.0, 20.0]) }
                }
            })
            .collect()
    }

    #[test]
    fn normalizes_arabic_presentation_forms_and_ligatures() {
        // Isolated/initial/medial/final "سلام" + Lam-Alef ligature "لا"
        let shaped = "\u{FEB3}\u{FEDE}\u{FE8E}\u{FEE1} \u{FEFB}";
        assert_eq!(normalize_presentation_forms(shaped), "سلام لا");
        assert_eq!(normalize_presentation_forms("Hello"), "Hello");
    }

    #[test]
    fn reorders_visual_arabic_with_embedded_english_and_numbers() {
        // Visual LTR for logical "مرحبا PDF 2026 عالم"
        let mut chars = visual_ltr_line("ملاع PDF 2026 ابحرم");
        reorder_visual_rtl_segment(&mut chars);
        assert_eq!(chars_to_string(&chars), "مرحبا PDF 2026 عالم");
        // Verify rightmost char ("م" of مرحبا) kept its rightmost rect.
        let first_x = chars[0].rect.unwrap()[0];
        let last_x = chars.last().unwrap().rect.unwrap()[0];
        assert!(first_x > last_x, "logical first RTL char should be to the right of logical last");
    }

    #[test]
    fn mirrors_brackets_in_visual_rtl() {
        // Visual LTR: "(ملاع) ابحرم" → logical "مرحبا (عالم)"
        let mut chars = visual_ltr_line("(ملاع) ابحرم");
        reorder_visual_rtl_segment(&mut chars);
        assert_eq!(chars_to_string(&chars), "مرحبا (عالم)");

        // Visual LTR: "(PDF) ابحرم" → logical "مرحبا (PDF)"
        let mut chars2 = visual_ltr_line("(PDF) ابحرم");
        reorder_visual_rtl_segment(&mut chars2);
        assert_eq!(chars_to_string(&chars2), "مرحبا (PDF)");
    }

    #[test]
    fn leaves_already_logical_rtl_untouched() {
        let mut chars = logical_rtl_line("مرحبا بالعالم");
        reorder_visual_rtl_segment(&mut chars);
        assert_eq!(chars_to_string(&chars), "مرحبا بالعالم");
    }

    #[test]
    fn hebrew_visual_to_logical() {
        // Visual LTR for "שלום 2026 עולם"
        let mut chars = visual_ltr_line("םלוע 2026 םולש");
        reorder_visual_rtl_segment(&mut chars);
        assert_eq!(chars_to_string(&chars), "שלום 2026 עולם");
    }
}
