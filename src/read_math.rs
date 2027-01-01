//! Converts mathematical equations, scientific notation, Greek letters,
//! superscripts/subscripts, set notation, and symbolic operators into natural
//! spoken English for Read Aloud neural TTS engines.
//!
//! Input may contain explicit `^{...}` / `_{...}` markers emitted by geometric
//! superscript/subscript detection in [`crate::read`], as well as raw Unicode
//! math characters, LaTeX combining-solidus sequences (`\u{0338}`), scientific
//! notation (`1.5e-6`, `6.02 × 10^23`), and ASCII math operators (`==`, `<=`,
//! `->`, `|V|`, `O(...)`).

/// Returns true when `raw` (pre-spoken, geometrically script-tagged text)
/// contains mathematical equations, symbols, scientific notation, Greek letters,
/// scripts, chemical/unit notation, or technical abbreviations that benefit from
/// hybrid LLM verbalization. Plain English prose returns `false` so the hybrid
/// reader bypasses the LLM with zero latency and zero hallucination risk.
pub(crate) fn contains_math_or_symbols(raw: &str) -> bool {
    if raw.contains("^{") || raw.contains("_{") {
        return true;
    }
    for c in raw.chars() {
        let cp = c as u32;
        if (0x0370..=0x03FF).contains(&cp) // Greek
            || (0x1D400..=0x1D7FF).contains(&cp) // Math alphanumerics
            || (0x2070..=0x209F).contains(&cp) // Unicode super/subscripts
            || (0x2100..=0x22FF).contains(&cp) // Letterlike (ℝ, ℤ, ℕ), arrows, math operators
            || (0x2308..=0x230B).contains(&cp) // Floor / ceiling
            || matches!(c, '=' | '<' | '>' | '+' | '×' | '÷' | '±' | '·' | '°' | 'µ' | 'μ' | '{' | '}' | '|' | '^' | '\u{0338}')
        {
            return true;
        }
    }
    // Scientific e-notation (`1.5e-6`, `6.02E23`), asymptotic `O(...)`, `lg `, `ln `,
    // or dot-member math identifiers (`v.d`, `G.E`, `v.N`) or dense STEM abbreviations.
    let bytes = raw.as_bytes();
    for i in 0..bytes.len() {
        if matches!(bytes[i], b'e' | b'E')
            && i > 0
            && bytes[i - 1].is_ascii_digit()
            && i + 1 < bytes.len()
            && (bytes[i + 1].is_ascii_digit()
                || (matches!(bytes[i + 1], b'+' | b'-')
                    && i + 2 < bytes.len()
                    && bytes[i + 2].is_ascii_digit()))
        {
            return true;
        }
        // Single-letter function call like `d(v)`, `w(u, v)`, `O(...)`, `N(v)`.
        if bytes[i] == b'('
            && i > 0
            && bytes[i - 1].is_ascii_alphabetic()
            && (i == 1 || !bytes[i - 2].is_ascii_alphanumeric())
        {
            return true;
        }
    }
    let lower = raw.to_ascii_lowercase();
    for abbr in ["w.r.t.", "w.l.o.g.", " iff ", " s.t. ", "m/s", "km/h", "mol/l"] {
        if lower.contains(abbr) {
            return true;
        }
    }
    false
}

/// Converts mathematical and scientific notation inside `input` into natural
/// spoken English while leaving ordinary prose untouched.
pub(crate) fn speak_math(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }

    // 1. Normalize LaTeX combining solidus (`̸=`, `≠`, `̸∈`, etc.) and
    //    Unicode Mathematical Alphanumeric Symbols (U+1D400..=U+1D7FF) into
    //    canonical Unicode math characters + ASCII letters.
    let s = normalize_math_unicode(input);

    // 2. Convert Unicode superscript/subscript characters (`²`, `⁻⁶`, `ᵢ`, etc.)
    //    into explicit `^{...}` / `_{...}` markers so all downstream rules handle
    //    geometric and Unicode scripts uniformly.
    let s = normalize_unicode_scripts(&s);

    // 3. Expand scientific notation (`1.5e-6`, `6.02 × 10^{23}`), degrees, units,
    //    percentages, and multi-char ASCII operators (`<=>`, `=>`, `!=`, `<=`, `>=`, `==`, `->`).
    let s = expand_scientific_and_units(&s);

    // 4. Expand `w : E → Z` function-signature arrows, set-builder notation
    //    `{ x ∈ S | P(x) }`, singleton/short sets `{ (u, v) }`, norms `||v||`,
    //    cardinality / absolute value `|V|`, `|x - y|`, floor `⌊x⌋`, ceiling `⌈x⌉`.
    let s = expand_delimited_math(&s);

    // 5. Expand big-operator limits (`∑_{...}^{...}`, `∏_{...}^{...}`, `∫_{...}^{...}`, `lim_{...}`).
    let s = expand_big_operators(&s);

    // 6. Expand member dot notation (`v.d`, `G.E`, `v.N`, `G^{s}.Adj[u]`) and
    //    array/indexed brackets (`Adj[u]`) before function-call expansion.
    let s = expand_dot_and_index_notation(&s);

    // 7. Expand `^{...}` superscripts and `_{...}` subscripts.
    let s = expand_scripts(&s);

    // 7b. Detect parenthetical acronym introductions (`Full Expansion (ACR)`)
    //     and phrase them naturally in the reading flow (`Full Expansion, or ACR,`).
    let s = expand_acronym_parentheticals(&s);

    // 8. Expand function application (`O(...)`, `δ(s, v)`, `d(v)`, `w(u, v)`,
    //    `N(v)`, `Dijkstra(G, w, s)`), math function words (`lg`, `ln`, `sin`,
    //    `cos`, `tan`, `exp`, `sqrt`), and implicit multiplication (`10(...)`,
    //    `1.1 δ(...)`, `) lg`).
    let s = expand_functions_and_parens(&s);

    // 9. Expand Greek letters, blackboard-bold sets, and remaining math symbols
    //    and binary/unary operators (`+`, `−`, `-`, `=`, `<`, `>`, `∈`, `∞`, `∅`, `·`, ...).
    let s = expand_symbols_and_operators(&s);

    // 10. Clean up spacing and punctuation for smooth TTS cadence.
    tidy_spoken_math(&s)
}

// ---------------------------------------------------------------------------
// Stage 1: Unicode math alphanumeric & combining-solidus normalization
// ---------------------------------------------------------------------------

pub(crate) fn normalize_math_unicode(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // LaTeX PDFs often encode `\neq` / `\notin` as U+0338 (COMBINING LONG
        // SOLIDUS OVERLAY) either before or after the base operator (`̸=` or `≠`).
        if c == '\u{0338}' && i + 1 < chars.len() {
            if let Some(neg) = negate_relation(chars[i + 1]) {
                out.push(neg);
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if i + 1 < chars.len()
            && chars[i + 1] == '\u{0338}'
            && let Some(neg) = negate_relation(c)
        {
            out.push(neg);
            i += 2;
            continue;
        }
        // Combining slash / overlay accents that sometimes wrap `=` (`/` over `=`).
        if c == '\u{20D2}' && i + 1 < chars.len() {
            if let Some(neg) = negate_relation(chars[i + 1]) {
                out.push(neg);
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(mapped) = map_math_alnum(c) {
            out.push(mapped);
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

fn negate_relation(c: char) -> Option<char> {
    match c {
        '=' => Some('≠'),
        '∈' => Some('∉'),
        '⊂' => Some('⊄'),
        '⊆' => Some('⊈'),
        '⊃' => Some('⊅'),
        '⊇' => Some('⊉'),
        '≡' => Some('≢'),
        '≈' => Some('≉'),
        '∼' | '~' => Some('≁'),
        '<' => Some('≮'),
        '>' => Some('≯'),
        '≤' => Some('≰'),
        '≥' => Some('≱'),
        '∣' | '|' => Some('∤'),
        _ => None,
    }
}

/// Maps Unicode Mathematical Alphanumeric Symbols (`U+1D400..=U+1D7FF`) to
/// ordinary ASCII or Greek letters, while keeping blackboard bold sets
/// (`ℝ`, `ℤ`, `ℕ`, `ℚ`, `ℂ`) distinguishable.
fn map_math_alnum(c: char) -> Option<char> {
    let cp = c as u32;
    // Blackboard-bold uppercase letters in U+1D538..=U+1D550 (except C,H,N,P,Q,R,Z in BMP).
    if (0x1D538..=0x1D550).contains(&cp) {
        return char::from_u32(b'A' as u32 + (cp - 0x1D538));
    }
    // Latin uppercase/lowercase styles (bold, italic, bold italic, script, fraktur, sans, mono).
    const LATIN_RANGES: &[(u32, u32, u32)] = &[
        (0x1D400, 0x1D419, b'A' as u32),
        (0x1D41A, 0x1D433, b'a' as u32),
        (0x1D434, 0x1D44D, b'A' as u32),
        (0x1D44E, 0x1D467, b'a' as u32),
        (0x1D468, 0x1D481, b'A' as u32),
        (0x1D482, 0x1D49B, b'a' as u32),
        (0x1D49C, 0x1D4B5, b'A' as u32),
        (0x1D4B6, 0x1D4CF, b'a' as u32),
        (0x1D4D0, 0x1D4E9, b'A' as u32),
        (0x1D4EA, 0x1D503, b'a' as u32),
        (0x1D504, 0x1D51D, b'A' as u32),
        (0x1D51E, 0x1D537, b'a' as u32),
        (0x1D552, 0x1D56B, b'a' as u32),
        (0x1D56C, 0x1D585, b'A' as u32),
        (0x1D586, 0x1D59F, b'a' as u32),
        (0x1D5A0, 0x1D5B9, b'A' as u32),
        (0x1D5BA, 0x1D5D3, b'a' as u32),
        (0x1D5D4, 0x1D5ED, b'A' as u32),
        (0x1D5EE, 0x1D607, b'a' as u32),
        (0x1D608, 0x1D621, b'A' as u32),
        (0x1D622, 0x1D63B, b'a' as u32),
        (0x1D63C, 0x1D655, b'A' as u32),
        (0x1D656, 0x1D66F, b'a' as u32),
        (0x1D670, 0x1D689, b'A' as u32),
        (0x1D68A, 0x1D6A3, b'a' as u32),
    ];
    for &(lo, hi, base) in LATIN_RANGES {
        if (lo..=hi).contains(&cp) {
            return char::from_u32(base + (cp - lo));
        }
    }
    // Mathematical digits (bold, double-struck, sans, mono).
    const DIGIT_RANGES: &[(u32, u32)] = &[
        (0x1D7CE, 0x1D7D7),
        (0x1D7D8, 0x1D7E1),
        (0x1D7E2, 0x1D7EB),
        (0x1D7EC, 0x1D7F5),
        (0x1D7F6, 0x1D7FF),
    ];
    for &(lo, hi) in DIGIT_RANGES {
        if (lo..=hi).contains(&cp) {
            return char::from_u32(b'0' as u32 + (cp - lo));
        }
    }
    // Mathematical Greek bold/italic/bold-italic/sans (+ nabla and variant symbols).
    const GREEK_UPPER: &[u32] = &[0x1D6A8, 0x1D6E2, 0x1D71C, 0x1D756, 0x1D790];
    for &start in GREEK_UPPER {
        if (start..start + 25).contains(&cp) {
            return char::from_u32(0x0391 + (cp - start));
        }
        if cp == start + 25 {
            return Some('∇');
        }
    }
    const GREEK_LOWER: &[u32] = &[0x1D6C2, 0x1D6FC, 0x1D736, 0x1D770, 0x1D7AA];
    const GREEK_VARIANTS: [char; 7] = ['∂', 'ε', 'θ', 'κ', 'φ', 'ρ', 'π'];
    for &start in GREEK_LOWER {
        if (start..start + 25).contains(&cp) {
            return char::from_u32(0x03B1 + (cp - start));
        }
        if (start + 25..start + 32).contains(&cp) {
            return Some(GREEK_VARIANTS[(cp - (start + 25)) as usize]);
        }
    }
    match c {
        'ℎ' => Some('h'),
        'ℓ' => Some('l'),
        '𝚤' => Some('i'),
        '𝚥' => Some('j'),
        // BMP Letterlike holes in Unicode Mathematical Alphanumeric blocks.
        'ℬ' => Some('B'),
        'ℰ' => Some('E'),
        'ℱ' => Some('F'),
        'ℋ' | 'ℌ' | 'ℍ' => Some('H'),
        'ℐ' | 'ℑ' => Some('I'),
        'ℒ' => Some('L'),
        'ℳ' => Some('M'),
        'ℛ' | 'ℜ' => Some('R'),
        'ℭ' => Some('C'),
        'ℨ' => Some('Z'),
        'ℯ' => Some('e'),
        'ℊ' => Some('g'),
        'ℴ' => Some('o'),
        '−' => Some('−'),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Stage 2: Unicode superscript/subscript characters -> `^{...}` / `_{...}`
// ---------------------------------------------------------------------------

fn unicode_sup_char(c: char) -> Option<char> {
    match c {
        '⁰' => Some('0'),
        '¹' => Some('1'),
        '²' => Some('2'),
        '³' => Some('3'),
        '⁴' => Some('4'),
        '⁵' => Some('5'),
        '⁶' => Some('6'),
        '⁷' => Some('7'),
        '⁸' => Some('8'),
        '⁹' => Some('9'),
        '⁺' => Some('+'),
        '⁻' => Some('-'),
        '⁼' => Some('='),
        '⁽' => Some('('),
        '⁾' => Some(')'),
        'ⁿ' => Some('n'),
        'ⁱ' => Some('i'),
        'ᵀ' => Some('T'),
        _ => None,
    }
}

fn unicode_sub_char(c: char) -> Option<char> {
    match c {
        '₀' => Some('0'),
        '₁' => Some('1'),
        '₂' => Some('2'),
        '₃' => Some('3'),
        '₄' => Some('4'),
        '₅' => Some('5'),
        '₆' => Some('6'),
        '₇' => Some('7'),
        '₈' => Some('8'),
        '₉' => Some('9'),
        '₊' => Some('+'),
        '₋' => Some('-'),
        '₌' => Some('='),
        '₍' => Some('('),
        '₎' => Some(')'),
        'ₐ' => Some('a'),
        'ₑ' => Some('e'),
        'ₕ' => Some('h'),
        'ᵢ' => Some('i'),
        'ⱼ' => Some('j'),
        'ₖ' => Some('k'),
        'ₗ' => Some('l'),
        'ₘ' => Some('m'),
        'ₙ' => Some('n'),
        'ₒ' => Some('o'),
        'ₚ' => Some('p'),
        'ᵣ' => Some('r'),
        'ₛ' => Some('s'),
        'ₜ' => Some('t'),
        'ᵤ' => Some('u'),
        'ᵥ' => Some('v'),
        'ₓ' => Some('x'),
        _ => None,
    }
}

fn normalize_unicode_scripts(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if unicode_sup_char(chars[i]).is_some() {
            let mut run = String::new();
            while i < chars.len()
                && let Some(ch) = unicode_sup_char(chars[i])
            {
                run.push(ch);
                i += 1;
            }
            out.push_str("^{");
            out.push_str(&run);
            out.push('}');
            continue;
        }
        if unicode_sub_char(chars[i]).is_some() {
            let mut run = String::new();
            while i < chars.len()
                && let Some(ch) = unicode_sub_char(chars[i])
            {
                run.push(ch);
                i += 1;
            }
            out.push_str("_{");
            out.push_str(&run);
            out.push('}');
            continue;
        }
        // Normalize ASCII `x^2` or `10^-5` into `x^{2}` / `10^{-5}` when not already braced.
        if chars[i] == '^' && i + 1 < chars.len() && chars[i + 1] != '{' {
            let mut j = i + 1;
            if j < chars.len() && matches!(chars[j], '+' | '-' | '−') {
                j += 1;
            }
            let start = j;
            while j < chars.len() && chars[j].is_ascii_alphanumeric() {
                j += 1;
            }
            if j > start {
                out.push_str("^{");
                for &c in &chars[i + 1..j] {
                    out.push(c);
                }
                out.push('}');
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Stage 3: Scientific notation, degrees, SI units, percentages, multi-char ops
// ---------------------------------------------------------------------------

fn expand_scientific_and_units(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len() + 32);
    let mut i = 0;

    while i < n {
        // Multi-character ASCII math/logic/comparison operators.
        if chars[i..].starts_with(&['<', '=', '>']) {
            out.push_str(" if and only if ");
            i += 3;
            continue;
        }
        if chars[i..].starts_with(&['=', '>']) {
            out.push_str(" implies ");
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['!', '=']) {
            out.push_str(" is not equal to ");
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['<', '=']) {
            out.push_str(" is less than or equal to ");
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['>', '=']) {
            out.push_str(" is greater than or equal to ");
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['=', '=']) {
            out.push_str(" equals ");
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['-', '>']) {
            out.push_str(" to ");
            i += 2;
            continue;
        }
        if chars[i..].starts_with(&['<', '-']) {
            out.push_str(" gets ");
            i += 2;
            continue;
        }
        // Ellipsis inside math lists (`u, π_t(u), ..., t`).
        if chars[i..].starts_with(&['.', '.', '.'])
            || (chars[i] == '.' && chars[i..].starts_with(&['.', ' ', '.', ' ', '.']))
        {
            let step = if chars[i..].starts_with(&['.', '.', '.']) { 3 } else { 5 };
            out.push_str(" dot dot dot ");
            i += step;
            continue;
        }

        // Number-anchored scientific notation (`1.5e-6`, `6.02E23`), percentage (`10%`),
        // degrees (`98.6°C`, `90°`), and common SI units (`10 µm`, `5 m/s`, `10 Ω`).
        let at_num_start = chars[i].is_ascii_digit()
            && (i == 0 || !chars[i - 1].is_ascii_alphanumeric() && chars[i - 1] != '_');
        if at_num_start {
            let num_start = i;
            let mut j = i;
            while j < n && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j + 1 < n && chars[j] == '.' && chars[j + 1].is_ascii_digit() {
                j += 1;
                while j < n && chars[j].is_ascii_digit() {
                    j += 1;
                }
            }
            let num_str: String = chars[num_start..j].iter().collect();

            // `1.5e-6` / `6.02E+23` / `3e8`
            if j < n && matches!(chars[j], 'e' | 'E') {
                let mut k = j + 1;
                let mut neg = false;
                if k < n && matches!(chars[k], '+' | '-' | '−') {
                    neg = matches!(chars[k], '-' | '−');
                    k += 1;
                }
                let exp_start = k;
                while k < n && chars[k].is_ascii_digit() {
                    k += 1;
                }
                let boundary_ok = k == n || !chars[k].is_ascii_alphabetic();
                if k > exp_start && boundary_ok {
                    let exp_str: String = chars[exp_start..k].iter().collect();
                    out.push_str(&num_str);
                    out.push_str(" times 10 to the ");
                    if neg {
                        out.push_str("negative ");
                    }
                    out.push_str(&exp_str);
                    i = k;
                    continue;
                }
            }

            // `10%`
            if j < n && chars[j] == '%' {
                out.push_str(&num_str);
                out.push_str(" percent");
                i = j + 1;
                continue;
            }

            // `98.6°C`, `72°F`, `90°`
            if j < n && chars[j] == '°' {
                out.push_str(&num_str);
                if j + 1 < n && chars[j + 1] == 'C' && (j + 2 == n || !chars[j + 2].is_ascii_alphabetic()) {
                    out.push_str(" degrees Celsius");
                    i = j + 2;
                } else if j + 1 < n && chars[j + 1] == 'F' && (j + 2 == n || !chars[j + 2].is_ascii_alphabetic()) {
                    out.push_str(" degrees Fahrenheit");
                    i = j + 2;
                } else {
                    out.push_str(" degrees");
                    i = j + 1;
                }
                continue;
            }

            // Optional single space before SI units (`10 µm`, `10 Ω`, `5 m/s`, `3 Å`).
            let mut u = j;
            while u < n && chars[u] == ' ' {
                u += 1;
            }
            if let Some((spoken_unit, consumed)) = match_si_unit(&chars[u..]) {
                out.push_str(&num_str);
                out.push(' ');
                out.push_str(spoken_unit);
                i = u + consumed;
                continue;
            }

            out.push_str(&num_str);
            i = j;
            continue;
        }

        out.push(chars[i]);
        i += 1;
    }

    out
}

fn match_si_unit(slice: &[char]) -> Option<(&'static str, usize)> {
    const UNITS: &[(&str, &str)] = &[
        ("m/s^{2}", "meters per second squared"),
        ("kg/m^{3}", "kilograms per cubic meter"),
        ("g/cm^{3}", "grams per cubic centimeter"),
        ("W/m^{2}", "watts per square meter"),
        ("m/s", "meters per second"),
        ("km/h", "kilometers per hour"),
        ("cm/s", "centimeters per second"),
        ("rad/s", "radians per second"),
        ("mol/L", "moles per liter"),
        ("J/mol", "joules per mole"),
        ("mg/mL", "milligrams per milliliter"),
        ("µm", "micrometers"),
        ("μm", "micrometers"),
        ("µs", "microseconds"),
        ("μs", "microseconds"),
        ("µg", "micrograms"),
        ("μg", "micrograms"),
        ("µL", "microliters"),
        ("μL", "microliters"),
        ("µM", "micromolar"),
        ("μM", "micromolar"),
        ("µA", "microamps"),
        ("μA", "microamps"),
        ("µV", "microvolts"),
        ("μV", "microvolts"),
        ("µW", "microwatts"),
        ("μW", "microwatts"),
        ("µJ", "microjoules"),
        ("μJ", "microjoules"),
        ("µF", "microfarads"),
        ("μF", "microfarads"),
        ("kΩ", "kiloohms"),
        ("MΩ", "megaohms"),
        ("Ω", "ohms"),
        ("Å", "angstroms"),
    ];
    for &(pat, spoken) in UNITS {
        let p: Vec<char> = pat.chars().collect();
        if slice.len() >= p.len() && slice[..p.len()] == p[..] {
            let after = slice.get(p.len()).copied();
            if after.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '(') {
                return Some((spoken, p.len()));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Stage 4: Delimited math (`{... | ...}`, `||v||`, `|V|`, `⌊x⌋`, `⌈x⌉`, `w: E → Z`)
// ---------------------------------------------------------------------------

fn expand_delimited_math(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len() + 32);
    let mut i = 0;

    while i < n {
        // Leave `^{...}` and `_{...}` script braces intact for Stages 5–7.
        if (chars[i] == '^' || chars[i] == '_')
            && i + 1 < n
            && chars[i + 1] == '{'
            && let Some(close) = find_matching_brace(&chars, i + 1)
        {
            for &c in &chars[i..=close] {
                out.push(c);
            }
            i = close + 1;
            continue;
        }

        // Set-builder `{ expr | cond }` or enumerated set `{ a, b }`.
        if chars[i] == '{'
            && let Some(close) = find_matching_brace(&chars, i)
        {
            let inner: String = chars[i + 1..close].iter().collect();
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                if let Some(bar) = find_top_level_char(trimmed, '|') {
                    let lhs = trimmed[..bar].trim();
                    let rhs = trimmed[bar + 1..].trim();
                    let lhs_exp = expand_delimited_math(lhs);
                    let rhs_exp = expand_delimited_math(rhs);
                    out.push_str(" the set of all ");
                    out.push_str(&lhs_exp);
                    out.push_str(", such that ");
                    out.push_str(&rhs_exp);
                    out.push(' ');
                    i = close + 1;
                    continue;
                } else {
                    let inner_exp = expand_delimited_math(trimmed);
                    out.push_str(" the set ");
                    out.push_str(&inner_exp);
                    out.push(' ');
                    i = close + 1;
                    continue;
                }
            }
        }

        // Norm `‖v‖` or `||v||`.
        if chars[i] == '‖'
            && let Some(close) = chars[i + 1..].iter().position(|&c| c == '‖')
        {
            let inner: String = chars[i + 1..i + 1 + close].iter().collect();
            let inner_exp = expand_delimited_math(inner.trim());
            out.push_str(" the norm of ");
            out.push_str(&inner_exp);
            out.push(' ');
            i = i + 1 + close + 1;
            continue;
        }
        if chars[i..].starts_with(&['|', '|'])
            && let Some(rel) = find_double_bar(&chars[i + 2..])
        {
            let inner: String = chars[i + 2..i + 2 + rel].iter().collect();
            let inner_exp = expand_delimited_math(inner.trim());
            out.push_str(" the norm of ");
            out.push_str(&inner_exp);
            out.push(' ');
            i = i + 2 + rel + 2;
            continue;
        }

        // Cardinality / absolute value `|V|`, `|E|`, `|x - y|`.
        if chars[i] == '|'
            && let Some(close) = find_closing_abs_bar(&chars, i)
        {
            let inner: String = chars[i + 1..close].iter().collect();
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                let is_set_card = is_set_symbol_name(trimmed);
                let inner_exp = expand_delimited_math(trimmed);
                if is_set_card {
                    out.push_str(" the size of ");
                } else {
                    out.push_str(" the absolute value of ");
                }
                out.push_str(&inner_exp);
                out.push(' ');
                i = close + 1;
                continue;
            }
        }

        // Floor `⌊x⌋` and ceiling `⌈x⌉`.
        if chars[i] == '⌊'
            && let Some(close) = chars[i + 1..].iter().position(|&c| c == '⌋')
        {
            let inner: String = chars[i + 1..i + 1 + close].iter().collect();
            out.push_str(" the floor of ");
            out.push_str(&expand_delimited_math(inner.trim()));
            out.push(' ');
            i = i + 1 + close + 1;
            continue;
        }
        if chars[i] == '⌈'
            && let Some(close) = chars[i + 1..].iter().position(|&c| c == '⌉')
        {
            let inner: String = chars[i + 1..i + 1 + close].iter().collect();
            out.push_str(" the ceiling of ");
            out.push_str(&expand_delimited_math(inner.trim()));
            out.push(' ');
            i = i + 1 + close + 1;
            continue;
        }

        // Function signature `w : E → Z` or `w: E → Z`: replace `:` with `" from "`
        // when followed closely by `→`.
        if chars[i] == ':' && looks_like_fn_signature_colon(&chars, i) {
            out.push_str(" from ");
            i += 1;
            continue;
        }

        out.push(chars[i]);
        i += 1;
    }

    out
}

fn find_matching_brace(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, &c) in chars.iter().enumerate().skip(open) {
        match c {
            '{' => depth += 1,
            '}' => {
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

fn find_top_level_char(s: &str, needle: char) -> Option<usize> {
    let mut depth = 0usize;
    for (bi, c) in s.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            c if c == needle && depth == 0 => return Some(bi),
            _ => {}
        }
    }
    None
}

fn find_double_bar(slice: &[char]) -> Option<usize> {
    (0..slice.len().saturating_sub(1)).find(|&i| slice[i] == '|' && slice[i + 1] == '|')
}

fn find_closing_abs_bar(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let limit = (open + 48).min(chars.len());
    for (idx, &c) in chars.iter().enumerate().take(limit).skip(open + 1) {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            '|' if depth == 0 => {
                let inner: String = chars[open + 1..idx].iter().collect();
                let t = inner.trim();
                // Reject empty or multi-word prose between pipes.
                if !t.is_empty() && t.split_whitespace().count() <= 5 {
                    return Some(idx);
                }
                return None;
            }
            _ => {}
        }
    }
    None
}

fn is_set_symbol_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else { return false };
    if !first.is_ascii_uppercase() {
        return false;
    }
    let rest: String = chars.collect();
    rest.is_empty() || rest.starts_with("^{") || rest.starts_with("_{") || rest == "'" || rest == "′"
}

fn looks_like_fn_signature_colon(chars: &[char], colon: usize) -> bool {
    // Must be preceded (skipping optional spaces) by a single letter or Greek letter.
    let mut l = colon;
    while l > 0 && chars[l - 1] == ' ' {
        l -= 1;
    }
    if l == 0 {
        return false;
    }
    let prev = chars[l - 1];
    let single_ident = (prev.is_ascii_alphabetic() || is_greek(prev))
        && (l < 2 || !chars[l - 2].is_ascii_alphabetic());
    if !single_ident {
        return false;
    }
    // Look ahead up to 24 chars for `→` before any sentence end.
    let end = (colon + 24).min(chars.len());
    for &c in &chars[colon + 1..end] {
        if c == '→' {
            return true;
        }
        if matches!(c, '.' | ';' | '!' | '?') {
            return false;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Stage 5: Big operators (`∑`, `∏`, `∫`, `lim`) with sub/superscript limits
// ---------------------------------------------------------------------------

fn expand_big_operators(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len() + 32);
    let mut i = 0;

    while i < n {
        let big_op = match chars[i] {
            '∑' => Some(("the sum", 1)),
            '∏' => Some(("the product", 1)),
            '∫' => Some(("the integral", 1)),
            '∬' => Some(("the double integral", 1)),
            '∮' => Some(("the contour integral", 1)),
            '⋃' => Some(("the union", 1)),
            '⋂' => Some(("the intersection", 1)),
            _ if chars[i..].starts_with(&['l', 'i', 'm'])
                && (i == 0 || !chars[i - 1].is_ascii_alphabetic())
                && (i + 3 == n || !chars[i + 3].is_ascii_alphabetic()) =>
            {
                Some(("the limit", 3))
            }
            _ => None,
        };

        if let Some((word, len)) = big_op {
            let is_lim = len == 3;
            let mut j = i + len;
            let mut sub: Option<String> = None;
            let mut sup: Option<String> = None;

            for _ in 0..2 {
                let mut k = j;
                while k < n && chars[k] == ' ' {
                    k += 1;
                }
                if k + 1 < n && chars[k] == '_' && chars[k + 1] == '{'
                    && let Some(close) = find_matching_brace(&chars, k + 1)
                {
                    sub = Some(chars[k + 2..close].iter().collect());
                    j = close + 1;
                    continue;
                }
                if k + 1 < n && chars[k] == '^' && chars[k + 1] == '{'
                    && let Some(close) = find_matching_brace(&chars, k + 1)
                {
                    sup = Some(chars[k + 2..close].iter().collect());
                    j = close + 1;
                    continue;
                }
                break;
            }

            out.push(' ');
            out.push_str(word);
            match (sub, sup) {
                (Some(lo), Some(hi)) => {
                    out.push_str(" from ");
                    out.push_str(&lo);
                    out.push_str(" to ");
                    out.push_str(&hi);
                    out.push_str(" of ");
                }
                (Some(lo), None) => {
                    if is_lim {
                        let lo_lim = lo.replace('→', " approaches ");
                        out.push_str(" as ");
                        out.push_str(&lo_lim);
                        out.push_str(" of ");
                    } else {
                        out.push_str(" over ");
                        out.push_str(&lo);
                        out.push_str(" of ");
                    }
                }
                (None, Some(hi)) => {
                    out.push_str(" up to ");
                    out.push_str(&hi);
                    out.push_str(" of ");
                }
                (None, None) => {
                    // Check if a condition immediately follows `∑` on the same line
                    // (e.g. `∑ (u,v) ∈ E^{s} N(u)`).
                    out.push(' ');
                }
            }
            i = j;
            continue;
        }

        out.push(chars[i]);
        i += 1;
    }

    out
}

// ---------------------------------------------------------------------------
// Stage 6: Dot member notation (`v.d`, `G.E`, `v.N`, `G^{s}.Adj[u]`)
// ---------------------------------------------------------------------------

fn expand_dot_and_index_notation(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len() + 16);
    let mut i = 0;

    while i < n {
        if chars[i] == '.' && i > 0 && i + 1 < n {
            // Check right side: either a single ASCII letter (not followed by another
            // dot like `e.g.` or another letter unless it's a known field like `Adj`),
            // or a short field identifier followed by `[`.
            let right_is_single_letter = chars[i + 1].is_ascii_alphabetic()
                && (i + 2 == n || !chars[i + 2].is_ascii_alphanumeric());
            let right_is_indexed_field = chars[i + 1].is_ascii_alphabetic() && {
                let mut k = i + 1;
                while k < n && chars[k].is_ascii_alphanumeric() {
                    k += 1;
                }
                k > i + 1 && k - (i + 1) <= 8 && k < n && chars[k] == '['
            };

            if right_is_single_letter || right_is_indexed_field {
                // Check left side: single ASCII letter, Greek letter, or `}` closing `^{...}` / `_{...}`.
                let left_ok = if chars[i - 1] == '}' {
                    true
                } else if chars[i - 1].is_ascii_alphabetic() || is_greek(chars[i - 1]) {
                    i < 2 || !chars[i - 2].is_ascii_alphanumeric()
                } else {
                    false
                };

                // Exclude common two-letter Latin abbreviations (`e.g.`, `i.e.`, `a.m.`, `p.m.`, `u.s.`, `u.k.`).
                let is_abbrev = right_is_single_letter
                    && i + 2 < n
                    && chars[i + 2] == '.'
                    && chars[i - 1].is_ascii_alphabetic()
                    && matches!(
                        (chars[i - 1].to_ascii_lowercase(), chars[i + 1].to_ascii_lowercase()),
                        ('e', 'g') | ('i', 'e') | ('a', 'm') | ('p', 'm') | ('u', 's') | ('u', 'k')
                    );

                if left_ok && !is_abbrev {
                    out.push_str(" dot ");
                    i += 1;
                    continue;
                }
            }
        }

        // Array indexing `Adj[u]`, `B[i, k]`, `A[0, 1]` -> `"Adj of u"`, `"B of i, k"`.
        if chars[i] == '['
            && i > 0
            && (chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_' || chars[i - 1] == '}')
            && let Some(rel_close) = chars[i + 1..].iter().position(|&c| c == ']')
        {
            let inner: String = chars[i + 1..i + 1 + rel_close].iter().collect();
            let t = inner.trim();
            if !t.is_empty() && t.len() <= 24 && !t.contains('[') {
                out.push_str(" of ");
                out.push_str(t);
                i = i + 1 + rel_close + 1;
                continue;
            }
        }

        out.push(chars[i]);
        i += 1;
    }

    out
}

// ---------------------------------------------------------------------------
// Stage 7: Superscripts `^{...}` and subscripts `_{...}`
// ---------------------------------------------------------------------------

fn expand_scripts(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len() + 32);
    let mut i = 0;

    while i < n {
        if (chars[i] == '^' || chars[i] == '_') && i + 1 < n && chars[i + 1] == '{'
            && let Some(close) = find_matching_brace(&chars, i + 1)
        {
            let is_sup = chars[i] == '^';
            let raw_inner: String = chars[i + 2..close].iter().collect();
            let inner = expand_scripts(raw_inner.trim());
            let inner = inner.trim();

            if !inner.is_empty() {
                if is_sup {
                    let prev_char = out.trim_end().chars().next_back();
                    let after_number = prev_char.is_some_and(|c| c.is_ascii_digit());
                    let after_upper = prev_char.is_some_and(|c| c.is_ascii_uppercase());

                    let spoken = match inner {
                        "2" => " squared".to_string(),
                        "3" => " cubed".to_string(),
                        "T" | "⊤" => " transpose".to_string(),
                        "*" | "∗" => " star".to_string(),
                        "'" | "′" => " prime".to_string(),
                        "-1" | "−1" => {
                            if after_number {
                                " to the negative 1".to_string()
                            } else {
                                " inverse".to_string()
                            }
                        }
                        other => {
                            let is_neg = other.starts_with('-') || other.starts_with('−');
                            let body = other.trim_start_matches(['-', '−']).trim();
                            let is_single_lower = body.len() == 1 && body.chars().all(|c| c.is_ascii_lowercase());
                            if after_upper && !is_neg && is_single_lower {
                                format!(" superscript {body}")
                            } else if is_neg {
                                format!(" to the negative {body}")
                            } else {
                                format!(" to the {body}")
                            }
                        }
                    };
                    out.push_str(&spoken);
                    // Ensure separation if immediately followed by a letter/digit/paren.
                    if close + 1 < n && (chars[close + 1].is_ascii_alphanumeric() || is_greek(chars[close + 1])) {
                        out.push(' ');
                    }
                } else {
                    out.push_str(" sub ");
                    out.push_str(inner);
                    if close + 1 < n && (chars[close + 1].is_ascii_alphanumeric() || is_greek(chars[close + 1])) {
                        out.push(' ');
                    }
                }
            }
            i = close + 1;
            continue;
        }

        out.push(chars[i]);
        i += 1;
    }

    out
}

// ---------------------------------------------------------------------------
// Stage 7b: Parenthetical acronym introduction detection (`Term (ACR)`)
// ---------------------------------------------------------------------------

/// Detects parenthetical acronym definitions like `"Sparse general matrix-matrix
/// multiplication (SpGEMM)"` or `"machine learning (ML)"` by aligning the
/// acronym letters against the immediately preceding words (Schwartz–Hearst
/// word-initial alignment), and rewrites them as `", or ACR,"` so neural TTS
/// introduces the acronym clearly in the reading flow instead of running the
/// words and acronym together.
fn expand_acronym_parentheticals(s: &str) -> String {
    if !s.contains('(') {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len() + 24);
    let mut i = 0;

    while i < n {
        if chars[i] == '('
            && i > 0
            && chars[i - 1].is_whitespace()
            && let Some(rel_close) = find_matching_paren(&chars[i..])
        {
            let inner: String = chars[i + 1..i + rel_close].iter().collect();
            let trimmed = inner.trim();
            if is_acronym_of_preceding(trimmed, &out) {
                while out.ends_with(' ') {
                    out.pop();
                }
                if out.ends_with(',') {
                    out.push_str(" or ");
                } else {
                    out.push_str(", or ");
                }
                out.push_str(trimmed);

                let after_idx = i + rel_close + 1;
                let next_non_ws = chars[after_idx..].iter().find(|c| !c.is_whitespace()).copied();
                let followed_by_punct = next_non_ws
                    .is_none_or(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '"' | '\''));
                if !followed_by_punct {
                    out.push(',');
                }
                i = after_idx;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }

    out
}

fn is_acronym_of_preceding(candidate: &str, preceding: &str) -> bool {
    let Some(core) = acronym_core_letters(candidate) else {
        return false;
    };
    // Extract preceding words within the same clause (stop at sentence/clause boundaries).
    let clause = preceding
        .rsplit(['.', ';', ':', '!', '?', '(', ')'])
        .next()
        .unwrap_or("");
    let words: Vec<String> = clause
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect();
    if words.len() < 2 {
        return false;
    }

    let max_span = (core.len() + 4).clamp(4, 10).min(words.len());
    let first_ch = core[0];

    // Try every suffix `words[start..]` starting with a word whose initial matches `core[0]`.
    for start in words.len() - max_span..words.len() {
        let span = &words[start..];
        if span.len() < 2 {
            continue;
        }
        if !span[0].starts_with(first_ch) {
            continue;
        }
        // Require at least one genuine multi-letter word (>= 3 chars) in the expansion
        // so math pairs like `"a and b (AB)"` aren't treated as acronyms.
        if !span.iter().any(|w| w.len() >= 3) {
            continue;
        }
        if align_acronym_to_span(&core, span, 0, 0, 0, 0) {
            return true;
        }
    }
    false
}

/// Validates candidate shape and returns its normalized lowercase alphanumeric
/// letters (stripping an optional trailing plural `'s'` after an uppercase letter,
/// e.g. `GPUs` -> `['g', 'p', 'u']`).
fn acronym_core_letters(candidate: &str) -> Option<Vec<char>> {
    if candidate.is_empty() || candidate.len() > 14 {
        return None;
    }
    if candidate.chars().any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '/'))) {
        return None;
    }
    // Strip optional trailing plural `s` when preceded by an uppercase letter (`GPUs`, `CNNs`, `SMs`).
    let core_str = if candidate.len() >= 3
        && candidate.ends_with('s')
        && candidate.as_bytes()[candidate.len() - 2].is_ascii_uppercase()
    {
        &candidate[..candidate.len() - 1]
    } else {
        candidate
    };
    let upper = core_str.chars().filter(|c| c.is_ascii_uppercase()).count();
    let alpha = core_str.chars().filter(|c| c.is_ascii_alphabetic()).count();
    // Require >= 2 uppercase letters and >= 40% uppercase among letters
    // (accepts `ML`, `GPU`, `SpGEMM`, `SpMV`, `LoRA`, `SoC`, `IoT`, `2D-FFT`,
    // while rejecting Title Case words like `California`, `Section`, `A100`).
    if upper < 2 || alpha < 2 || upper * 100 < alpha * 40 {
        return None;
    }
    let letters: Vec<char> = core_str
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    (2..=12).contains(&letters.len()).then_some(letters)
}

fn is_acronym_stopword(w: &str) -> bool {
    matches!(
        w,
        "a" | "an" | "the" | "of" | "in" | "on" | "for" | "to" | "and" | "or" | "by" | "with" | "per" | "from" | "at" | "as"
    )
}

/// Aligns `core[ci..]` across `span[wi..]` requiring:
/// - `span[0]` contributes its initial letter (`wi == 0` cannot be skipped),
/// - `span[span.len() - 1]` is matched (the acronym immediately follows its expansion),
/// - at least 2 distinct words contribute their initial letter, and
/// - at most 1 non-stopword inside the span is skipped (e.g. `"point"` in
///   `"floating-point operations per second (FLOPS)"`).
fn align_acronym_to_span(
    core: &[char],
    span: &[String],
    ci: usize,
    wi: usize,
    initials: usize,
    skipped_content: usize,
) -> bool {
    if ci == core.len() {
        return wi == span.len() && initials >= 2;
    }
    if wi >= span.len() {
        return false;
    }

    let word = span[wi].as_bytes();
    // Branch 1: Match 1..=4 characters of `core[ci..]` in order inside `word`,
    // starting at `word[0]` (counts as a word-initial match).
    if !word.is_empty() && word[0] as char == core[ci] {
        // Consume first letter at `pos = 0`, then try consuming additional
        // in-order characters from the same word (e.g. `Sp` in `sparse`, `GE` in `general`,
        // `MEM` in `memory`, `FL` in `floating`, `Lo` in `low`).
        let mut positions = vec![(ci + 1, 0usize)];
        let mut cur_ci = ci + 1;
        let mut search_from = 1usize;
        while cur_ci < core.len() && cur_ci - ci < 4 && search_from < word.len() {
            if let Some(rel) = word[search_from..].iter().position(|&b| b as char == core[cur_ci]) {
                search_from += rel + 1;
                cur_ci += 1;
                positions.push((cur_ci, search_from));
            } else {
                break;
            }
        }
        // Prefer consuming fewer letters per word first so multi-word initials win naturally.
        for (next_ci, _) in positions {
            if align_acronym_to_span(core, span, next_ci, wi + 1, initials + 1, skipped_content) {
                return true;
            }
        }
    }

    // Branch 2: Skip an interior word (never skip the first or last word of the expansion).
    if wi > 0 && wi + 1 < span.len() {
        let next_skipped = if is_acronym_stopword(&span[wi]) {
            skipped_content
        } else {
            skipped_content + 1
        };
        if next_skipped <= 1
            && align_acronym_to_span(core, span, ci, wi + 1, initials, next_skipped)
        {
            return true;
        }
    }

    false
}

// ---------------------------------------------------------------------------
// Stage 8: Function calls, math function names, and parentheses
// ---------------------------------------------------------------------------

fn expand_functions_and_parens(s: &str) -> String {
    // Pass 8a: Expand standalone math function keywords (`lg`, `ln`, `sin`, `cos`, ...).
    let s = expand_math_func_words(s);

    // Pass 8b: Expand function applications (`O(...)`, `δ(s, v)`, `d(v)`, `d sub s(t)`,
    // `w transpose(y, x)`), implicit multiplication (`10(...)`, `1.1 δ(...)`, `) log`),
    // and clean math grouping parentheses.
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len() + 32);
    let mut i = 0;

    while i < n {
        if chars[i] == '(' {
            let trimmed_out = out.trim_end();
            let space_before = out.ends_with(' ');

            // Check for plural marker `word(s)` / `word(es)` — keep untouched!
            if !space_before
                && let Some(rel_close) = find_matching_paren(&chars[i..])
            {
                let inside: String = chars[i + 1..i + rel_close].iter().collect();
                if matches!(inside.as_str(), "s" | "es")
                    && trimmed_out
                        .split_whitespace()
                        .last()
                        .is_some_and(|w| w.len() >= 2 && w.chars().all(|c| c.is_ascii_lowercase()))
                {
                    out.push('(');
                    out.push_str(&inside);
                    out.push(')');
                    i += rel_close + 1;
                    continue;
                }
            }

            // Asymptotic notation `O(...)`, `Θ(...)`, `Ω(...)` (not part of a word like `NO(`).
            if !space_before && let Some(last_ch) = trimmed_out.chars().next_back() {
                let prev_before = trimmed_out.chars().rev().nth(1);
                let is_standalone_sym = prev_before.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
                if is_standalone_sym && matches!(last_ch, 'O' | 'Θ' | 'Ω') {
                    // Replace the trailing `O`/`Θ`/`Ω` with `"big O of "` / `"big Theta of "` / `"big Omega of "`.
                    let ch_len = last_ch.len_utf8();
                    let new_len = trimmed_out.len() - ch_len;
                    out.truncate(new_len);
                    let name = match last_ch {
                        'O' => "big O of ",
                        'Θ' => "big Theta of ",
                        _ => "big Omega of ",
                    };
                    if !out.is_empty() && !out.ends_with(' ') {
                        out.push(' ');
                    }
                    out.push_str(name);
                    if let Some(rel_close) = find_matching_paren(&chars[i..]) {
                        let inner: String = chars[i + 1..i + rel_close].iter().collect();
                        let inner_exp = expand_functions_and_parens(&inner);
                        out.push_str(&inner_exp);
                        i += rel_close + 1;
                        continue;
                    }
                    i += 1;
                    continue;
                }
            }

            // Number immediately followed by `(`: distinguish subfigure/subitem labels
            // (`Fig. 1(a)`, `Table 2(b)`, `Section 3(ii)`) from implicit multiplication
            // (`10(δ(s, u) + δ(u, t))` -> `"10 times, ...,"`).
            if !space_before
                && trimmed_out.chars().next_back().is_some_and(|c| c.is_ascii_digit())
                && let Some(rel_close) = find_matching_paren(&chars[i..])
            {
                let inner: String = chars[i + 1..i + rel_close].iter().collect();
                let t = inner.trim();
                let is_sublabel = (t.len() == 1 && t.chars().all(|c| c.is_ascii_lowercase()))
                    || matches!(t, "ii" | "iii" | "iv");
                if is_sublabel {
                    out.push(' ');
                    out.push_str(t);
                    i += rel_close + 1;
                    continue;
                }
                let inner_exp = expand_functions_and_parens(&inner);
                out.push_str(" times, ");
                out.push_str(&inner_exp);
                out.push_str(", ");
                i += rel_close + 1;
                continue;
            }

            // Function application: single letter / Greek letter / scripted symbol
            // (`d sub s`, `pi sub t`, `w transpose`) or pseudocode function name
            // (`Dijkstra`, `Short-Graph`) immediately followed by `(`.
            let is_fn_call = (!space_before && ends_with_callable_ident(trimmed_out))
                || ends_with_scripted_math_head(trimmed_out);
            if is_fn_call && let Some(rel_close) = find_matching_paren(&chars[i..]) {
                let inner: String = chars[i + 1..i + rel_close].iter().collect();
                let inner_exp = expand_functions_and_parens(&inner);
                out.push_str(" of ");
                out.push_str(&inner_exp);
                // If followed closely by another math operator or word, keep clean spacing.
                if i + rel_close + 1 < n
                    && (chars[i + rel_close + 1].is_alphanumeric() || is_greek(chars[i + rel_close + 1]))
                {
                    out.push(' ');
                }
                i += rel_close + 1;
                continue;
            }

            // Grouping/tuple parentheses inside math (e.g. `(u, v)`, `(V, E)`,
            // `((|V| + |E|) lg |V|)`): speak inner content with natural comma pause
            // instead of silent/awkward nested parens; keep prose parens like
            // `(Cao Sections)` or `(Here, too inconvenient...)` as parens.
            if let Some(rel_close) = find_matching_paren(&chars[i..]) {
                let inner: String = chars[i + 1..i + rel_close].iter().collect();
                if looks_like_math_paren_content(&inner) {
                    let inner_exp = expand_functions_and_parens(&inner);
                    // Separate parenthetical dimensions/expressions right after a number
                    // (`64 (8 × 8)` -> `"64, 8 times 8,"`) so digits don't run together.
                    let after_standalone_num = space_before
                        && trimmed_out.chars().next_back().is_some_and(|c| c.is_ascii_digit());
                    if after_standalone_num {
                        while out.ends_with(' ') {
                            out.pop();
                        }
                        out.push_str(", ");
                        out.push_str(&inner_exp);
                        let after = i + rel_close + 1;
                        let next_non_ws = chars[after..].iter().find(|c| !c.is_whitespace()).copied();
                        if !next_non_ws.is_none_or(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')')) {
                            out.push(',');
                        }
                        i = after;
                        continue;
                    }
                    out.push_str(&inner_exp);
                    // Implicit multiplication after closing paren: `(|V| + |E|) log ...` or `(a)(b)`.
                    let after = i + rel_close + 1;
                    if follows_implicit_mul(&chars[after..]) {
                        out.push_str(", times ");
                    } else if after < n && chars[after] == '(' {
                        out.push_str(" times ");
                    }
                    i = after;
                    continue;
                }
            }
        }

        // Implicit multiplication between a number and a Greek letter or single-letter
        // math function (`1.1 δ(s, t)` -> `"1.1 times δ(s, t)"`, `11 d sub s(t)` -> `"11 times d sub s(t)"`).
        if chars[i] == ' ' && i > 0 && chars[i - 1].is_ascii_digit() {
            let rest = &chars[i + 1..];
            if starts_with_math_factor(rest) {
                out.push_str(" times ");
                i += 1;
                continue;
            }
        }

        out.push(chars[i]);
        i += 1;
    }

    // Pass 8c: Insert `" times "` between `the size of X` and an immediately
    // following `log` / `natural log` (e.g. `O(|V| lg |V|)`).
    insert_times_before_log(&out)
}

fn insert_times_before_log(s: &str) -> String {
    if !s.contains(" log") && !s.contains(" natural log") {
        return s.to_string();
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out = String::with_capacity(s.len() + 16);
    for (i, &w) in words.iter().enumerate() {
        if i > 0 {
            let is_log_start = w == "log" || (w == "natural" && words.get(i + 1) == Some(&"log"));
            let prev_was_card = i >= 4
                && words[i - 4] == "the"
                && words[i - 3] == "size"
                && words[i - 2] == "of";
            if is_log_start && prev_was_card {
                out.push_str(" times");
            }
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

fn expand_math_func_words(s: &str) -> String {
    const FUNCS: &[(&str, &str)] = &[
        ("arcsin", "arc sine"),
        ("arccos", "arc cosine"),
        ("arctan", "arc tangent"),
        ("sinh", "hyperbolic sine"),
        ("cosh", "hyperbolic cosine"),
        ("tanh", "hyperbolic tangent"),
        ("sqrt", "square root"),
        ("sin", "sine"),
        ("cos", "cosine"),
        ("tan", "tangent"),
        ("csc", "cosecant"),
        ("sec", "secant"),
        ("cot", "cotangent"),
        ("exp", "exponential"),
        ("ln", "natural log"),
        ("lg", "log"),
        ("log", "log"),
    ];

    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len() + 16);
    let mut i = 0;

    while i < n {
        let at_word_start = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
        let mut matched = false;
        if at_word_start && chars[i].is_ascii_lowercase() {
            for &(kw, spoken) in FUNCS {
                let kw_len = kw.len();
                if i + kw_len <= n
                    && chars[i..i + kw_len].iter().zip(kw.chars()).all(|(&a, b)| a == b)
                    && (i + kw_len == n || !chars[i + kw_len].is_ascii_alphanumeric())
                {
                    // Check what follows `kw` to ensure it's used as a math function
                    // (not prose like `"in a sec"`, `"commit a sin"`, `"log file"`).
                    let rest = &chars[i + kw_len..];
                    if is_math_func_operand(rest) {
                        out.push_str(spoken);
                        // Add `" of "` before `the size of` / `the absolute value of` or single var/Greek
                        // when not followed directly by `(` (Stage 8b adds `" of "` for `(`) or `sub`.
                        let mut k = 0;
                        while k < rest.len() && rest[k] == ' ' {
                            k += 1;
                        }
                        if rest.get(k) == Some(&'(') {
                            // Let Stage 8b expand `func(...)` -> `func of ...`.
                        } else if rest[k..].starts_with(&['t', 'h', 'e', ' ']) {
                            out.push_str(" of");
                        } else if rest[k..].starts_with(&['s', 'u', 'b', ' ']) {
                            // e.g. `log sub 2 n` -> `log base 2`!
                            out.push_str(" base ");
                            // Skip `" sub "` in `rest`.
                            i = i + kw_len + k + 4;
                            matched = true;
                            break;
                        }
                        i += kw_len;
                        matched = true;
                        break;
                    }
                }
            }
        }
        if !matched {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn is_math_func_operand(rest: &[char]) -> bool {
    let mut k = 0;
    while k < rest.len() && rest[k] == ' ' {
        k += 1;
    }
    let Some(&ch) = rest.get(k) else { return false };
    if ch == '(' || ch == '|' || is_greek(ch) || ch.is_ascii_digit() || matches!(ch, '-' | '−') {
        return true;
    }
    // `lg the size of V`, `log sub 2 n`.
    if rest[k..].starts_with(&['t', 'h', 'e', ' ', 's', 'i', 'z', 'e', ' '])
        || rest[k..].starts_with(&['t', 'h', 'e', ' ', 'a', 'b', 's', 'o', 'l', 'u', 't', 'e', ' '])
        || rest[k..].starts_with(&['s', 'u', 'b', ' '])
    {
        return true;
    }
    // Single-letter variable operand (`lg n`, `sin x`, `ln k`).
    if ch.is_ascii_alphabetic() {
        let next = rest.get(k + 1).copied();
        if next.is_none_or(|c| !c.is_ascii_alphabetic()) {
            return true;
        }
    }
    false
}

fn find_matching_paren(chars: &[char]) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, &c) in chars.iter().enumerate() {
        match c {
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

fn ends_with_callable_ident(s: &str) -> bool {
    let Some(last) = s.chars().next_back() else { return false };
    if is_greek(last) || matches!(last, '′' | '″') {
        return true;
    }
    if !last.is_ascii_alphabetic() {
        return false;
    }
    // Find the trailing word/identifier (may contain `-` like `Short-Graph` or `Count-Shortest-Paths`).
    let word = s
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '{' | ',' | ';' | ':' | '=' | '+' | '−'))
        .next()
        .unwrap_or("");
    if word.is_empty() {
        return false;
    }
    // Single-letter math function: `d(v)`, `w(u, v)`, `N(v)`, `f(x)`, `P(x)`.
    if word.len() == 1 {
        return true;
    }
    // Known expanded math function names right before `(`: `sine(x)`, `cosine(x)`, `log(n)`, `exponential(x)`, `root(x)`.
    if matches!(
        word,
        "log" | "sine" | "cosine" | "tangent" | "cosecant" | "secant" | "cotangent" | "exponential" | "root" | "max" | "min" | "det" | "gcd" | "lcm"
    ) {
        return true;
    }
    // Algorithm / pseudocode function call like `Dijkstra(G, w, s)`, `Short-Graph(G, w, s)`, `Convenient-Stop(...)`.
    word.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && (word.contains('-') || word.chars().any(|c| c.is_ascii_lowercase()))
}

fn ends_with_scripted_math_head(s: &str) -> bool {
    // e.g. `w transpose`, `d sub s`, `pi sub t`, `E superscript s` immediately before `(`.
    let words: Vec<&str> = s.split_whitespace().collect();
    if words.len() >= 2 && matches!(words[words.len() - 1], "transpose" | "inverse" | "star" | "prime") {
        return true;
    }
    if words.len() >= 3 && matches!(words[words.len() - 2], "sub" | "superscript") {
        return true;
    }
    false
}

fn looks_like_math_paren_content(inner: &str) -> bool {
    let t = inner.trim();
    if t.is_empty() || t.len() > 140 {
        return false;
    }
    // Short tuple like `(u, v)`, `(V, E)`, `(x, y)`, `(d sub s, π sub s)`, `(V, E superscript s)`.
    if t.contains(',') {
        let parts: Vec<&str> = t.split(',').map(str::trim).collect();
        if parts.len() <= 5
            && parts.iter().all(|p| {
                let wc = p.split_whitespace().count();
                (1..=4).contains(&wc)
                    && (p.len() <= 2
                        || p.chars().any(|c| is_greek(c) || matches!(c, '·' | '⋅' | '+' | '−' | '='))
                        || p.contains("sub ")
                        || p.contains("superscript ")
                        || p.contains("transpose"))
            })
        {
            return true;
        }
    }
    // Algebraic expression inside parens: `(|V| + |E|)`, `(δ(s, u) + δ(u, t))`, `(n - 1)`.
    if t.contains("the size of")
        || t.contains("the absolute value of")
        || t.chars().any(|c| matches!(c, '+' | '−' | '=' | '≤' | '≥' | '≠' | '∈' | '∪' | '∩' | '×' | '÷'))
    {
        let long_prose_words = t
            .split_whitespace()
            .filter(|w| w.len() >= 4 && w.chars().all(|c| c.is_ascii_alphabetic()))
            .filter(|w| !matches!(*w, "size" | "absolute" | "value" | "plus" | "minus" | "times" | "over" | "equals" | "transpose" | "superscript" | "inverse"))
            .count();
        return long_prose_words <= 2;
    }
    false
}

fn follows_implicit_mul(rest: &[char]) -> bool {
    let mut k = 0;
    while k < rest.len() && rest[k] == ' ' {
        k += 1;
    }
    let tail = &rest[k..];
    tail.starts_with(&['l', 'o', 'g'])
        || tail.starts_with(&['n', 'a', 't', 'u', 'r', 'a', 'l', ' ', 'l', 'o', 'g'])
        || tail.starts_with(&['s', 'i', 'n', 'e'])
        || tail.starts_with(&['c', 'o', 's', 'i', 'n', 'e'])
        || tail.starts_with(&['t', 'a', 'n', 'g', 'e', 'n', 't'])
        || tail.starts_with(&['t', 'h', 'e', ' ', 's', 'i', 'z', 'e', ' '])
        || tail.starts_with(&['t', 'h', 'e', ' ', 'a', 'b', 's', 'o', 'l', 'u', 't', 'e', ' '])
        || tail.first().is_some_and(|&c| is_greek(c))
}

fn starts_with_math_factor(rest: &[char]) -> bool {
    let Some(&first) = rest.first() else { return false };
    if is_greek(first) {
        return true;
    }
    // Single-letter function call (`d(v)`, `d sub s(t)`): e.g. `11 d sub s(t)`.
    if first.is_ascii_alphabetic() && rest.get(1) == Some(&'(') {
        return true;
    }
    if first.is_ascii_alphabetic()
        && rest.get(1) == Some(&' ')
        && (rest[2..].starts_with(&['s', 'u', 'b', ' '])
            || rest[2..].starts_with(&['s', 'u', 'p', 'e', 'r', 's', 'c', 'r', 'i', 'p', 't', ' '])
            || rest[2..].starts_with(&['t', 'r', 'a', 'n', 's', 'p', 'o', 's', 'e']))
    {
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Stage 9: Greek letters, blackboard bold sets, and remaining math operators
// ---------------------------------------------------------------------------

fn expand_symbols_and_operators(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(s.len() + 32);
    let mut i = 0;

    while i < n {
        let c = chars[i];

        if let Some(greek) = greek_name(c) {
            push_word(&mut out, greek);
            i += 1;
            continue;
        }

        if let Some(bb) = blackboard_name(c) {
            push_word(&mut out, bb);
            i += 1;
            continue;
        }

        // Middle dot (`·` / `⋅`): `"dot"` inside argument placeholders like `δ(s, ·)` / `δ(·, t)`,
        // otherwise `"times"`.
        if matches!(c, '·' | '⋅') {
            let prev_non_ws = chars[..i].iter().rev().find(|ch| !ch.is_whitespace()).copied();
            let next_non_ws = chars[i + 1..].iter().find(|ch| !ch.is_whitespace()).copied();
            let is_placeholder = matches!(prev_non_ws, Some(',' | '('))
                || matches!(next_non_ws, Some(',' | ')' | ':'))
                || out.trim_end().ends_with(" of");
            if is_placeholder {
                push_word(&mut out, "dot");
            } else {
                push_word(&mut out, "times");
            }
            i += 1;
            continue;
        }

        // Unicode minus `−` (U+2212): `"negative"` when unary, `"minus"` when binary.
        if c == '−' {
            let prev_non_ws = chars[..i].iter().rev().find(|ch| !ch.is_whitespace()).copied();
            let unary = prev_non_ws.is_none_or(|p| {
                matches!(p, '(' | '[' | '{' | ',' | '=' | '+' | '−' | '<' | '>' | '≤' | '≥' | '≠' | '×' | '÷' | ':')
            });
            push_word(&mut out, if unary { "negative" } else { "minus" });
            i += 1;
            continue;
        }

        // ASCII `-` in clear math context (never touching hyphenated English words).
        if c == '-' {
            let space_before = i > 0 && chars[i - 1] == ' ';
            let space_after = i + 1 < n && chars[i + 1] == ' ';
            let prev_non_ws = chars[..i].iter().rev().find(|ch| !ch.is_whitespace()).copied();
            let next_non_ws = chars[i + 1..].iter().find(|ch| !ch.is_whitespace()).copied();

            // Binary ` - ` between math operands (`d(v) - d(s)`, `n - 1`, `x - y`).
            if space_before && space_after && is_math_side(prev_non_ws) && is_math_side(next_non_ws) {
                push_word(&mut out, "minus");
                i += 1;
                continue;
            }
            // Unary `-5` right after an operator/paren/comma/equals (`= -1`, `(-5)`).
            if next_non_ws.is_some_and(|ch| ch.is_ascii_digit())
                && !space_after
                && prev_non_ws.is_some_and(|p| matches!(p, '(' | '[' | ',' | '=' | '<' | '>' | '≤' | '≥' | '≠' | '+'))
            {
                push_word(&mut out, "negative");
                i += 1;
                continue;
            }
            out.push('-');
            i += 1;
            continue;
        }

        // ASCII `+`: leave `C++` intact, otherwise read as `"plus"`.
        if c == '+' {
            let is_cpp = (i > 0 && chars[i - 1] == '+') || (i + 1 < n && chars[i + 1] == '+');
            if is_cpp {
                out.push('+');
            } else {
                push_word(&mut out, "plus");
            }
            i += 1;
            continue;
        }

        if let Some(sym) = math_symbol_name(c) {
            push_word(&mut out, sym);
            i += 1;
            continue;
        }

        out.push(c);
        i += 1;
    }

    out
}

fn is_math_side(ch: Option<char>) -> bool {
    ch.is_some_and(|c| c.is_ascii_alphanumeric() || is_greek(c) || matches!(c, ')' | ']' | '|'))
}

fn push_word(out: &mut String, word: &str) {
    if !out.is_empty() && !out.ends_with([' ', '(', '[']) {
        out.push(' ');
    }
    out.push_str(word);
    out.push(' ');
}

fn is_greek(c: char) -> bool {
    greek_name(c).is_some()
}

fn greek_name(c: char) -> Option<&'static str> {
    match c {
        'α' => Some("alpha"),
        'β' => Some("beta"),
        'γ' => Some("gamma"),
        'δ' => Some("delta"),
        'ε' | 'ϵ' => Some("epsilon"),
        'ζ' => Some("zeta"),
        'η' => Some("eta"),
        'θ' | 'ϑ' => Some("theta"),
        'ι' => Some("iota"),
        'κ' => Some("kappa"),
        'λ' => Some("lambda"),
        'μ' | 'µ' => Some("mu"),
        'ν' => Some("nu"),
        'ξ' => Some("xi"),
        'π' | 'ϖ' => Some("pi"),
        'ρ' | 'ϱ' => Some("rho"),
        'σ' | 'ς' => Some("sigma"),
        'τ' => Some("tau"),
        'υ' => Some("upsilon"),
        'φ' | 'ϕ' => Some("phi"),
        'χ' => Some("chi"),
        'ψ' => Some("psi"),
        'ω' => Some("omega"),
        'Γ' => Some("Gamma"),
        'Δ' => Some("Delta"),
        'Θ' => Some("Theta"),
        'Λ' => Some("Lambda"),
        'Ξ' => Some("Xi"),
        'Π' => Some("Pi"),
        'Σ' => Some("Sigma"),
        'Φ' => Some("Phi"),
        'Ψ' => Some("Psi"),
        'Ω' => Some("Omega"),
        _ => None,
    }
}

fn blackboard_name(c: char) -> Option<&'static str> {
    match c {
        'ℝ' => Some("the real numbers"),
        'ℤ' => Some("the integers"),
        'ℕ' => Some("the natural numbers"),
        'ℚ' => Some("the rational numbers"),
        'ℂ' => Some("the complex numbers"),
        'ℙ' => Some("P"),
        '𝔼' => Some("E"),
        _ => None,
    }
}

fn math_symbol_name(c: char) -> Option<&'static str> {
    match c {
        '=' => Some("equals"),
        '≠' => Some("is not equal to"),
        '≈' => Some("is approximately equal to"),
        '≉' => Some("is not approximately equal to"),
        '≡' => Some("is equivalent to"),
        '≢' => Some("is not equivalent to"),
        '≅' => Some("is congruent to"),
        '∼' => Some("is similar to"),
        '≁' => Some("is not similar to"),
        '∝' => Some("is proportional to"),
        '≤' | '⩽' => Some("is less than or equal to"),
        '≥' | '⩾' => Some("is greater than or equal to"),
        '≰' => Some("is not less than or equal to"),
        '≱' => Some("is not greater than or equal to"),
        '<' => Some("is less than"),
        '>' => Some("is greater than"),
        '≮' => Some("is not less than"),
        '≯' => Some("is not greater than"),
        '≪' => Some("is much less than"),
        '≫' => Some("is much greater than"),
        '×' => Some("times"),
        '÷' => Some("divided by"),
        '±' => Some("plus or minus"),
        '∓' => Some("minus or plus"),
        '∞' => Some("infinity"),
        '∅' => Some("the empty set"),
        '∈' => Some("in"),
        '∉' => Some("not in"),
        '⊂' => Some("is a proper subset of"),
        '⊆' => Some("is a subset of"),
        '⊄' => Some("is not a subset of"),
        '⊈' => Some("is not a subset of"),
        '⊃' => Some("is a proper superset of"),
        '⊇' => Some("is a superset of"),
        '∪' => Some("union"),
        '∩' => Some("intersect"),
        '∖' => Some("set minus"),
        '∀' => Some("for all"),
        '∃' => Some("there exists"),
        '∄' => Some("there does not exist"),
        '∧' => Some("and"),
        '∨' => Some("or"),
        '¬' => Some("not"),
        '→' | '⟶' => Some("to"),
        '←' | '⟵' => Some("from"),
        '↑' => Some("up"),
        '↓' => Some("down"),
        '✓' | '✔' => Some("check"),
        '✗' | '✘' => Some("cross"),
        '↔' | '⟷' => Some("if and only if"),
        '⇒' | '⟹' => Some("implies"),
        '⇐' | '⟸' => Some("is implied by"),
        '⇔' | '⟺' => Some("if and only if"),
        '↦' => Some("maps to"),
        '⊕' => Some("o-plus"),
        '⊗' => Some("tensor"),
        '∘' => Some("composed with"),
        '⊥' => Some("perpendicular to"),
        '∥' => Some("parallel to"),
        '∠' => Some("angle"),
        '△' => Some("triangle"),
        '√' => Some("square root of"),
        '∛' => Some("cube root of"),
        '∂' => Some("partial"),
        '∇' => Some("gradient"),
        '′' => Some("prime"),
        '″' => Some("double prime"),
        '∴' => Some("therefore"),
        '∵' => Some("because"),
        '⋯' | '…' => Some("dot dot dot"),
        '°' => Some("degrees"),
        '∤' => Some("does not divide"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Stage 10: Final punctuation & whitespace cleanup
// ---------------------------------------------------------------------------

fn tidy_spoken_math(s: &str) -> String {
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
            // Collapse accidental double commas like `", ,"` after paren expansion.
            if c == ',' && out.ends_with(',') {
                continue;
            }
            // Drop stray comma immediately before sentence punctuation (`, .` -> `.`).
            if matches!(c, '.' | ';' | ':' | '!' | '?') && out.ends_with(',') {
                out.pop();
            }
            // Ensure a space after a comma before a letter (`u,v` -> `u, v`),
            // while keeping numeric thousands separators (`1,000`) intact.
            if c.is_alphabetic() && out.ends_with(',') {
                out.push(' ');
            }
            out.push(c);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaks_graph_theory_and_complexity_equations() {
        assert_eq!(
            speak_math("Directed graph G = (V, E); edge weight function w : E → ℤ; source vertex s ∈ V."),
            "Directed graph G equals V, E; edge weight function w from E to the integers; source vertex s in V."
        );
        assert_eq!(
            speak_math("For each v ∈ V, δ(s, v)."),
            "For each v in V, delta of s, v."
        );
        assert_eq!(
            speak_math("E^{s} = {(u, v) ∈ E | (u, v) is short}."),
            "E superscript s equals the set of all u, v in E, such that u, v is short."
        );
        assert_eq!(
            speak_math("An edge (u, v) ∈ E is short if and only if d(u) \u{0338}= ∞ and d(u) + w(u, v) = d(v)."),
            "An edge u, v in E is short if and only if d of u is not equal to infinity and d of u plus w of u, v equals d of v."
        );
        assert_eq!(
            speak_math("Dijkstra with a binary min-heap takes O((|V | + |E|) lg |V |)."),
            "Dijkstra with a binary min-heap takes big O of the size of V plus the size of E, times log of the size of V."
        );
        assert_eq!(
            speak_math("Each edge adds exactly d(y)−d(x), so the sum telescopes to d(v) − d(s) = d(v)."),
            "Each edge adds exactly d of y minus d of x, so the sum telescopes to d of v minus d of s equals d of v."
        );
        assert_eq!(
            speak_math("10(δ(s, u) + δ(u, t)) ≤ 11 δ(s, t)."),
            "10 times, delta of s, u plus delta of u, t, is less than or equal to 11 times delta of s, t."
        );
        assert_eq!(
            speak_math("δ(s, ·): run Dijkstra on G from s. δ(·, t): let G^{T} be G with w^{T}(y, x) = w(x, y)."),
            "delta of s, dot: run Dijkstra on G from s. delta of dot, t: let G transpose be G with w transpose of y, x equals w of x, y."
        );
        assert_eq!(
            speak_math("stored as v.N. N(s) = 1, and v.d = δ(s, v)."),
            "stored as v dot N. N of s equals 1, and v dot d equals delta of s, v."
        );
    }

    #[test]
    fn speaks_scientific_notation_calculus_and_units() {
        assert_eq!(
            speak_math("Avogadro's number is 6.02 × 10^{23} and tolerance is 1.5e-6 at 25°C."),
            "Avogadro's number is 6.02 times 10 to the 23 and tolerance is 1.5 times 10 to the negative 6 at 25 degrees Celsius."
        );
        assert_eq!(
            speak_math("Speed is 9.8 m/s² with 10% error (± 0.5 µm) and resistance 100 Ω."),
            "Speed is 9.8 meters per second squared with 10 percent error (plus or minus 0.5 micrometers) and resistance 100 ohms."
        );
        assert_eq!(
            speak_math("∑_{i=1}^{n} x_{i}^{2} ≤ ‖v‖ + √(x + 1)"),
            "the sum from i equals 1 to n of x sub i squared is less than or equal to the norm of v plus square root of x plus 1"
        );
        assert_eq!(
            speak_math("f^{-1}(x) = sin(θ) + ln(x) and lim_{x→∞} 2^{-x} = 0."),
            "f inverse of x equals sine of theta plus natural log of x and the limit as x approaches infinity of 2 to the negative x equals 0."
        );
        assert_eq!(
            speak_math("Keep single-source, min-heap, e.g. node(s), C++ and CS 4104 (Cao Sections) intact."),
            "Keep single-source, min-heap, e.g. node(s), C++ and CS 4104 (Cao Sections) intact."
        );
    }

    #[test]
    fn expands_parenthetical_acronyms_without_false_positives() {
        assert_eq!(
            speak_math("Sparse general matrix-matrix multiplication (SpGEMM) computes the product of two sparse matrices, 𝐴 and 𝐵."),
            "Sparse general matrix-matrix multiplication, or SpGEMM, computes the product of two sparse matrices, A and B."
        );
        assert_eq!(
            speak_math("We propose FlexSpGEMM, a Flexible machine learning (ML) guided framework."),
            "We propose FlexSpGEMM, a Flexible machine learning, or ML, guided framework."
        );
        assert_eq!(
            speak_math("Graphics Processing Units (GPUs) use High-Bandwidth Memory (HBM)."),
            "Graphics Processing Units, or GPUs, use High-Bandwidth Memory, or HBM."
        );
        assert_eq!(
            speak_math("Compressed Sparse Row (CSR), System on a Chip (SoC), and Low-Rank Adaptation (LoRA): all supported."),
            "Compressed Sparse Row, or CSR, System on a Chip, or SoC, and Low-Rank Adaptation, or LoRA: all supported."
        );
        assert_eq!(
            speak_math("Measured in floating-point operations per second (FLOPS) on Shared Memory (SMEM)."),
            "Measured in floating-point operations per second, or FLOPS, on Shared Memory, or SMEM."
        );
        // Non-acronyms must stay untouched.
        assert_eq!(
            speak_math("Stanford University (California) runs NVIDIA GPUs (A100) in Section (II) for CS 4104 (Cao Sections)."),
            "Stanford University (California) runs NVIDIA GPUs (A100) in Section (II) for CS 4104 (Cao Sections)."
        );
        // Subfigure labels and parenthetical dimensions after a number.
        assert_eq!(
            speak_math("Fig. 1(a) shows that 64 (8 × 8) beats 1024 (32 × 32) on Fig. 1(b)."),
            "Fig. 1 a shows that 64, 8 times 8, beats 1024, 32 times 32, on Fig. 1 b."
        );
    }
}
