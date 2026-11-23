//! Makes CFF fonts with `dotsection` drawable.
//!
//! `dotsection` (operator 12 0) is a Type 1 hint that the Type 2 charstring
//! format kept only as a no-op (Adobe TN 5177, Appendix B). Fonts converted
//! from Type 1, such as those written by Nuance and some Distiller versions,
//! still contain it, often in `i`, `j`, `.`, `:` and quotes. ttf-parser
//! rejects the operator and so draws nothing for those glyphs.
//!
//! The fix rewrites each `dotsection` in place as two `vstemhm` operators
//! with an empty stack. They declare no stems and clear an already empty
//! stack, so they change nothing. The font keeps its size, so no offsets
//! need updating. Finding the operators needs a walk through each glyph's
//! charstring and the subroutines it calls, since numbers and hint masks
//! can contain the same bytes.

use std::ops::Range;

/// Calls and nesting a charstring may use (TN 5177 limits subroutine
/// nesting to 10).
const MAX_DEPTH: u8 = 10;

/// Rewrites every `dotsection` in a bare CFF font. Fonts it can't read are
/// left as they are.
pub(crate) fn patch(cff: &mut [u8]) {
    let Some(spots) = find(cff) else { return };
    for at in spots {
        cff[at] = 23;
        cff[at + 1] = 23;
    }
}

/// Where the `dotsection` operators are (the offset of their 12 byte).
fn find(cff: &[u8]) -> Option<Vec<usize>> {
    // A quick check: a font without the two bytes together has none.
    if !cff.windows(2).any(|w| w == [12, 0]) {
        return None;
    }
    let header = *cff.get(2)? as usize;
    let (_, after_names) = index(cff, header)?;
    let (tops, after_tops) = index(cff, after_names)?;
    let (_, after_strings) = index(cff, after_tops)?;
    let (globals, _) = index(cff, after_strings)?;
    let top = dict(cff.get(tops.first()?.clone())?);

    let get = |d: &[(u16, Vec<f64>)], op: u16| d.iter().find(|(o, _)| *o == op).map(|(_, v)| v.clone());
    if get(&top, 0x0c06).is_some_and(|v| v.first() != Some(&2.0)) {
        return None; // Only Type 2 charstrings.
    }
    let (glyphs, _) = index(cff, *get(&top, 17)?.first()? as usize)?;

    // Local subroutines come from the Private dict, or for CID-keyed fonts
    // from the Private dict of the glyph's font dict (FDSelect).
    let locals = |private: Option<Vec<f64>>| -> Vec<Range<usize>> {
        let Some([size, off]) = private.as_deref().map(|p| [p.first().copied(), p.get(1).copied()]) else { return Vec::new() };
        let (Some(size), Some(off)) = (size, off) else { return Vec::new() };
        let (off, size) = (off as usize, size as usize);
        let Some(bytes) = cff.get(off..off.saturating_add(size)) else { return Vec::new() };
        let Some(subrs) = get(&dict(bytes), 19).and_then(|v| v.first().copied()) else { return Vec::new() };
        index(cff, off + subrs as usize).map(|(i, _)| i).unwrap_or_default()
    };
    let (subrs, select): (Vec<Vec<Range<usize>>>, Option<Vec<u8>>) = match get(&top, 0x0c24) {
        Some(fd_array) => {
            let (fds, _) = index(cff, *fd_array.first()? as usize)?;
            let subrs = fds.iter().map(|r| locals(cff.get(r.clone()).and_then(|d| get(&dict(d), 18)))).collect();
            let select = fd_select(cff, *get(&top, 0x0c25)?.first()? as usize, glyphs.len())?;
            (subrs, Some(select))
        }
        None => (vec![locals(get(&top, 18))], None),
    };

    let mut spots = Vec::new();
    for (g, glyph) in glyphs.iter().enumerate() {
        let fd = select.as_ref().map_or(0, |s| s.get(g).copied().unwrap_or(0) as usize);
        let local = subrs.get(fd).map(Vec::as_slice).unwrap_or(&[]);
        let mut walk = Walk { cff, globals: &globals, locals: local, stack: Vec::new(), stems: 0, spots: &mut spots };
        // A glyph that can't be followed is left to the parser as it is.
        let _ = walk.run(glyph.clone(), 0);
    }
    spots.sort_unstable();
    spots.dedup();
    Some(spots)
}

/// The entries of the INDEX at `at` (as ranges of `cff`) and where it ends.
fn index(cff: &[u8], at: usize) -> Option<(Vec<Range<usize>>, usize)> {
    let count = u16::from_be_bytes([*cff.get(at)?, *cff.get(at + 1)?]) as usize;
    if count == 0 {
        return Some((Vec::new(), at + 2));
    }
    let size = *cff.get(at + 2)? as usize;
    if !(1..=4).contains(&size) {
        return None;
    }
    let offsets = at + 3;
    let base = offsets + (count + 1) * size - 1;
    let offset = |i: usize| -> Option<usize> {
        let b = cff.get(offsets + i * size..offsets + (i + 1) * size)?;
        Some(b.iter().fold(0usize, |v, &x| (v << 8) | x as usize))
    };
    let mut entries = Vec::with_capacity(count);
    let mut start = offset(0)?;
    for i in 1..=count {
        let end = offset(i)?;
        if end < start || base + end > cff.len() {
            return None;
        }
        entries.push(base + start..base + end);
        start = end;
    }
    Some((entries, base + start))
}

/// The operators of a DICT with their operands (escaped ones as 0x0cXX).
fn dict(data: &[u8]) -> Vec<(u16, Vec<f64>)> {
    let mut out = Vec::new();
    let mut operands = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        match b {
            0..=21 => {
                let op = if b == 12 {
                    i += 1;
                    0x0c00 | *data.get(i).unwrap_or(&0) as u16
                } else {
                    b as u16
                };
                out.push((op, std::mem::take(&mut operands)));
                i += 1;
            }
            28 if i + 2 < data.len() => {
                operands.push(i16::from_be_bytes([data[i + 1], data[i + 2]]) as f64);
                i += 3;
            }
            29 if i + 4 < data.len() => {
                operands.push(i32::from_be_bytes([data[i + 1], data[i + 2], data[i + 3], data[i + 4]]) as f64);
                i += 5;
            }
            30 => {
                // A real number: nibbles up to an 0xf one. Only offsets
                // and counts are needed here, so its value isn't.
                i += 1;
                while i < data.len() && data[i] & 0x0f != 0x0f && data[i] >> 4 != 0x0f {
                    i += 1;
                }
                i += 1;
                operands.push(0.0);
            }
            32..=246 => {
                operands.push(b as f64 - 139.0);
                i += 1;
            }
            247..=250 if i + 1 < data.len() => {
                operands.push((b as f64 - 247.0) * 256.0 + data[i + 1] as f64 + 108.0);
                i += 2;
            }
            251..=254 if i + 1 < data.len() => {
                operands.push(-(b as f64 - 251.0) * 256.0 - data[i + 1] as f64 - 108.0);
                i += 2;
            }
            _ => break,
        }
    }
    out
}

/// The font dict of each glyph in a CID-keyed font (FDSelect formats 0
/// and 3).
fn fd_select(cff: &[u8], at: usize, glyphs: usize) -> Option<Vec<u8>> {
    match *cff.get(at)? {
        0 => cff.get(at + 1..at + 1 + glyphs).map(<[u8]>::to_vec),
        3 => {
            let u16_at = |i: usize| Some(u16::from_be_bytes([*cff.get(i)?, *cff.get(i + 1)?]) as usize);
            let ranges = u16_at(at + 1)?;
            let mut out = vec![0; glyphs];
            for r in 0..ranges {
                let rec = at + 3 + r * 3;
                let (first, fd, next) = (u16_at(rec)?, *cff.get(rec + 2)?, u16_at(rec + 3)?);
                for slot in out.iter_mut().take(next.min(glyphs)).skip(first) {
                    *slot = fd;
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// Follows one glyph's charstring far enough to find its operators: the
/// numbers on the stack (for subroutine numbers), and the stem count (for
/// the length of hint masks).
struct Walk<'a> {
    cff: &'a [u8],
    globals: &'a [Range<usize>],
    locals: &'a [Range<usize>],
    stack: Vec<f64>,
    stems: usize,
    spots: &'a mut Vec<usize>,
}

/// Why a walk stopped early.
struct Stop;

impl Walk<'_> {
    /// Runs a charstring or subroutine. Returns true at `endchar`.
    fn run(&mut self, code: Range<usize>, depth: u8) -> Result<bool, Stop> {
        if depth > MAX_DEPTH {
            return Err(Stop);
        }
        let cff = self.cff;
        let mut i = code.start;
        let byte = |i: usize| if i < code.end { Ok(cff[i]) } else { Err(Stop) };
        while i < code.end {
            let b = cff[i];
            match b {
                // hstem, vstem, hstemhm, vstemhm: pairs of numbers, after
                // an optional width.
                1 | 3 | 18 | 23 => {
                    self.stems += self.stack.len() / 2;
                    self.stack.clear();
                    i += 1;
                }
                // hintmask, cntrmask: numbers before them are vstems; then
                // one bit per stem.
                19 | 20 => {
                    self.stems += self.stack.len() / 2;
                    self.stack.clear();
                    i += 1 + self.stems.div_ceil(8);
                }
                // callsubr, callgsubr.
                10 | 29 => {
                    let subrs = if b == 10 { self.locals } else { self.globals };
                    let n = self.stack.pop().ok_or(Stop)? as i64 + bias(subrs.len());
                    let sub = subrs.get(usize::try_from(n).map_err(|_| Stop)?).ok_or(Stop)?.clone();
                    if self.run(sub, depth + 1)? {
                        return Ok(true);
                    }
                    i += 1;
                }
                11 => return Ok(false),
                14 => return Ok(true),
                12 => {
                    match byte(i + 1)? {
                        0 => {
                            if self.stack.is_empty() {
                                self.spots.push(i);
                            }
                        }
                        // hflex, flex, hflex1, flex1.
                        34..=37 => {}
                        // Arithmetic and storage: rare, and not drawn by
                        // ttf-parser anyway.
                        _ => return Err(Stop),
                    }
                    self.stack.clear();
                    i += 2;
                }
                0 | 2 | 9 | 13 | 15..=17 => return Err(Stop),
                // Path operators.
                4..=8 | 21 | 22 | 24..=27 | 30 | 31 => {
                    self.stack.clear();
                    i += 1;
                }
                28 => {
                    self.stack.push(i16::from_be_bytes([byte(i + 1)?, byte(i + 2)?]) as f64);
                    i += 3;
                }
                32..=246 => {
                    self.stack.push(b as f64 - 139.0);
                    i += 1;
                }
                247..=250 => {
                    self.stack.push((b as f64 - 247.0) * 256.0 + byte(i + 1)? as f64 + 108.0);
                    i += 2;
                }
                251..=254 => {
                    self.stack.push(-(b as f64 - 251.0) * 256.0 - byte(i + 1)? as f64 - 108.0);
                    i += 2;
                }
                255 => {
                    let v = i32::from_be_bytes([byte(i + 1)?, byte(i + 2)?, byte(i + 3)?, byte(i + 4)?]);
                    self.stack.push(v as f64 / 65536.0);
                    i += 5;
                }
            }
            if self.stack.len() > 48 {
                return Err(Stop);
            }
        }
        Ok(false)
    }
}

/// The subroutine number bias (TN 5177, section 4.7).
fn bias(count: usize) -> i64 {
    if count < 1240 {
        107
    } else if count < 33900 {
        1131
    } else {
        32768
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bare CFF font with one glyph program, built by hand.
    fn font(charstring: &[u8]) -> Vec<u8> {
        let idx = |items: &[&[u8]]| {
            if items.is_empty() {
                return vec![0, 0];
            }
            let mut v = (items.len() as u16).to_be_bytes().to_vec();
            v.push(1);
            let mut off = 1u8;
            v.push(off);
            for it in items {
                off += it.len() as u8;
                v.push(off);
            }
            for it in items {
                v.extend_from_slice(it);
            }
            v
        };
        let header = [1, 0, 4, 1];
        let names = idx(&[b"F"]);
        // Top DICT: CharStrings at a fixed offset (filled in below).
        let mut top_len = idx(&[&[28, 0, 0, 17]]).len();
        let strings = idx(&[]);
        let globals = idx(&[]);
        let start = header.len() + names.len() + top_len + strings.len() + globals.len();
        let top = idx(&[&[28, (start >> 8) as u8, start as u8, 17]]);
        top_len = top.len();
        assert_eq!(start, header.len() + names.len() + top_len + strings.len() + globals.len());
        let glyphs = idx(&[&[14], charstring]);
        [&header[..], &names, &top, &strings, &globals, &glyphs].concat()
    }

    #[test]
    fn dotsection_becomes_no_stems() {
        // 100 100 rmoveto dotsection 10 hlineto 50 50 hstem-in-number
        // (28 12 0 pushes 3072, which must not be touched) endchar.
        let glyph = [239, 239, 21, 12, 0, 149, 6, 28, 12, 0, 149, 6, 14];
        let mut cff = font(&glyph);
        patch(&mut cff);
        let at = cff.len() - glyph.len();
        assert_eq!(&cff[at..], &[239, 239, 21, 23, 23, 149, 6, 28, 12, 0, 149, 6, 14]);
        assert!(ttf_parser::cff::Table::parse(&cff).is_some());
    }

    #[test]
    fn hint_mask_bytes_are_skipped() {
        // Two hstems, then hintmask with the mask byte 0x0c, then a
        // dotsection: only the dotsection changes.
        let glyph = [139, 149, 159, 149, 1, 19, 12, 239, 239, 21, 12, 0, 14];
        let mut cff = font(&glyph);
        patch(&mut cff);
        let at = cff.len() - glyph.len();
        assert_eq!(&cff[at..], &[139, 149, 159, 149, 1, 19, 12, 239, 239, 21, 23, 23, 14]);
    }
}
