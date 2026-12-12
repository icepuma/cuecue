//! Unicode predicates and UTF-8 decoding for Go templates.

pub(crate) fn is_print(r: u32) -> bool {
    char::from_u32(r).is_some_and(cuecue_syntax::literal::is_print)
}

pub(crate) fn is_letter(r: u32) -> bool {
    char::from_u32(r).is_some_and(cuecue_syntax::literal::is_letter)
}

pub(crate) fn is_digit(r: u32) -> bool {
    char::from_u32(r).is_some_and(cuecue_syntax::literal::is_digit)
}

/// Decodes one UTF-8 rune like Go's `utf8.DecodeRune`: invalid input yields (U+FFFD, 1).
pub(crate) fn decode_rune(s: &[u8]) -> (u32, usize) {
    let n = match s.first() {
        None => return (0xFFFD, 0),
        Some(b) if *b < 0x80 => return (u32::from(*b), 1),
        Some(b) if *b >= 0xF0 => 4,
        Some(b) if *b >= 0xE0 => 3,
        Some(_) => 2,
    };
    match s.get(..n).and_then(|p| std::str::from_utf8(p).ok()) {
        Some(p) => (p.chars().next().map_or(0xFFFD, u32::from), n),
        None => (0xFFFD, 1),
    }
}
