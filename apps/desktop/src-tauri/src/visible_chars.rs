//! Characters a reader cannot see and a review must: the Rust twin of `src/lib/visible-chars.ts`,
//! for a card shown where no web code runs (a Matrix room). Both are held to
//! `shared/visible-chars-vectors.json`.

/// The format characters (Unicode `Cf`). Control characters are `char::is_control`.
const FORMAT: &[(u32, u32)] = &[
    (0x00AD, 0x00AD),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x0890, 0x0891),
    (0x08E2, 0x08E2),
    (0x180E, 0x180E),
    (0x200B, 0x200F),
    // the line and paragraph separators (`Zl`, `Zp`) and the bidi controls
    (0x2028, 0x202E),
    (0x2060, 0x2064),
    (0x2066, 0x206F),
    (0xFEFF, 0xFEFF),
    (0xFFF9, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0001, 0xE0001),
    (0xE0020, 0xE007F),
];

/// Unicode `Extended_Pictographic`: what a zero-width joiner may join into one emoji.
const PICTOGRAPH: &[(u32, u32)] = &[
    (0x00A9, 0x00A9),
    (0x00AE, 0x00AE),
    (0x203C, 0x203C),
    (0x2049, 0x2049),
    (0x2122, 0x2122),
    (0x2139, 0x2139),
    (0x2194, 0x2199),
    (0x21A9, 0x21AA),
    (0x231A, 0x231B),
    (0x2328, 0x2328),
    (0x2388, 0x2388),
    (0x23CF, 0x23CF),
    (0x23E9, 0x23F3),
    (0x23F8, 0x23FA),
    (0x24C2, 0x24C2),
    (0x25AA, 0x25AB),
    (0x25B6, 0x25B6),
    (0x25C0, 0x25C0),
    (0x25FB, 0x25FE),
    (0x2600, 0x2605),
    (0x2607, 0x2612),
    (0x2614, 0x2685),
    (0x2690, 0x2705),
    (0x2708, 0x2712),
    (0x2714, 0x2714),
    (0x2716, 0x2716),
    (0x271D, 0x271D),
    (0x2721, 0x2721),
    (0x2728, 0x2728),
    (0x2733, 0x2734),
    (0x2744, 0x2744),
    (0x2747, 0x2747),
    (0x274C, 0x274C),
    (0x274E, 0x274E),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2763, 0x2767),
    (0x2795, 0x2797),
    (0x27A1, 0x27A1),
    (0x27B0, 0x27B0),
    (0x27BF, 0x27BF),
    (0x2934, 0x2935),
    (0x2B05, 0x2B07),
    (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x3030, 0x3030),
    (0x303D, 0x303D),
    (0x3297, 0x3297),
    (0x3299, 0x3299),
    (0x1F000, 0x1F0FF),
    (0x1F10D, 0x1F10F),
    (0x1F12F, 0x1F12F),
    (0x1F16C, 0x1F171),
    (0x1F17E, 0x1F17F),
    (0x1F18E, 0x1F18E),
    (0x1F191, 0x1F19A),
    (0x1F1AD, 0x1F1E5),
    (0x1F201, 0x1F20F),
    (0x1F21A, 0x1F21A),
    (0x1F22F, 0x1F22F),
    (0x1F232, 0x1F23A),
    (0x1F23C, 0x1F23F),
    (0x1F249, 0x1F3FA),
    (0x1F400, 0x1F53D),
    (0x1F546, 0x1F64F),
    (0x1F680, 0x1F6FF),
    (0x1F774, 0x1F77F),
    (0x1F7D5, 0x1F7FF),
    (0x1F80C, 0x1F80F),
    (0x1F848, 0x1F84F),
    (0x1F85A, 0x1F85F),
    (0x1F888, 0x1F88F),
    (0x1F8AE, 0x1F8FF),
    (0x1F90C, 0x1F93A),
    (0x1F93C, 0x1F945),
    (0x1F947, 0x1FAFF),
    (0x1FC00, 0x1FFFD),
];

const ZWJ: char = '\u{200D}';

fn within(ranges: &[(u32, u32)], c: char) -> bool {
    let c = c as u32;
    ranges.iter().any(|(from, to)| (*from..=*to).contains(&c))
}

/// The variation selector or skin tone that may trail an emoji.
fn emoji_tail(c: char) -> bool {
    matches!(c, '\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}')
}

fn hidden(chars: &[char], at: usize) -> bool {
    let c = chars[at];
    if matches!(c, '\t' | '\n') {
        return false;
    }
    if c == ZWJ {
        let before = chars[..at].iter().rev().find(|c| !emoji_tail(**c));
        let joins = |c: Option<&char>| c.is_some_and(|c| within(PICTOGRAPH, *c));
        return !(joins(before) && joins(chars.get(at + 1)));
    }
    c.is_control() || within(FORMAT, c)
}

/// `text` with each hidden character replaced by its visible mark (`⟨U+202E⟩`, `⟨CR⟩`), and whether
/// there was one.
pub fn mark(text: &str) -> (String, bool) {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut any = false;
    for (at, c) in chars.iter().enumerate() {
        if !hidden(&chars, at) {
            out.push(*c);
            continue;
        }
        any = true;
        if *c == '\r' {
            out.push_str("⟨CR⟩");
        } else {
            out.push_str(&format!("⟨U+{:04X}⟩", *c as u32));
        }
    }
    (out, any)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_mark_the_same_characters() {
        #[derive(serde::Deserialize)]
        struct Vector {
            text: String,
            marked: String,
        }
        let vectors: Vec<Vector> =
            serde_json::from_str(include_str!("../../shared/visible-chars-vectors.json")).unwrap();
        assert!(vectors.len() > 8);
        for v in vectors {
            let (marked, any) = mark(&v.text);
            assert_eq!(marked, v.marked);
            assert_eq!(any, v.text != v.marked, "{marked}");
        }
    }
}
