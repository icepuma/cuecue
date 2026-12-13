//! Go's `unicode` simple case mappings, from tables generated out of the Go toolchain `cue`
//! v0.18.0 was built with (Unicode 17).

#[path = "unicode_tables.rs"]
mod tables;

fn map(table: &[(u32, u32)], c: char) -> Option<char> {
    let i = table.binary_search_by_key(&u32::from(c), |e| e.0).ok()?;
    char::from_u32(table[i].1)
}

/// Go's `unicode.ToUpper`.
pub(crate) fn to_upper(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    map(tables::TO_UPPER, c).unwrap_or(c)
}

/// Go's `unicode.ToLower`.
pub(crate) fn to_lower(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    map(tables::TO_LOWER, c).unwrap_or(c)
}

/// Go's `unicode.SimpleFold` visits a case class in ascending order and wraps.
pub(crate) fn simple_fold(c: char) -> char {
    map(tables::FOLD_ORBIT, c).unwrap_or_else(|| {
        let lower = to_lower(c);
        if lower == c { to_upper(c) } else { lower }
    })
}

/// Go's `unicode.ToTitle`.
pub(crate) fn to_title(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    map(tables::TO_TITLE, c).unwrap_or_else(|| to_upper(c))
}

/// Go's `unicode.IsSpace`; Rust's `White_Space` property is the same set.
pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_mappings() {
        assert_eq!(to_upper('ß'), 'ß');
        assert_eq!(to_lower('İ'), 'i');
        assert_eq!(to_title('ǆ'), 'ǅ');
        assert_eq!(to_upper('ǆ'), 'Ǆ');
    }
}
