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

pub(crate) use cuecue_syntax::go::decode_rune;
