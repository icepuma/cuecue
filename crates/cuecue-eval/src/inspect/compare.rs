use std::cmp::Ordering;

use super::Selector;

impl<'a> Selector<'a> {
    // Go's cue/path.go compares selector type and constraint before the
    // raw name, hidden package or numeric index. Def adds # unless a
    // definition already starts with # or _#.
    fn key(self) -> (u8, &'a str, &'a str, u32) {
        match self {
            Self::Field(s) => (0, s, "", 0),
            Self::Optional(s) => (1, s, "", 0),
            Self::Required(s) => (2, s, "", 0),
            Self::Definition(s) if s.starts_with("_#") => (4, s, "", 0),
            Self::Definition(s) => (3, s.strip_prefix('#').unwrap_or(s), "", 0),
            Self::Hidden(s, pkg) => (5, s, pkg, 0),
            Self::Index(i) => (6, "", "", i),
            Self::OptionalIndex(i) => (7, "", "", i),
            Self::RequiredIndex(i) => (8, "", "", i),
            Self::AnyString => (9, "", "", 0),
            Self::AnyIndex => (10, "", "", 0),
            Self::Pattern => (11, "", "", 0),
        }
    }

    /// Compare selectors in CUE order. Both spellings of a definition,
    /// such as `Definition("A")` and `Definition("#A")`, compare equal.
    pub fn compare(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }

    /// Compare paths in CUE order. A prefix precedes all of its extensions.
    pub fn compare_paths(left: &[Self], right: &[Self]) -> Ordering {
        left.iter()
            .copied()
            .map(Self::key)
            .cmp(right.iter().copied().map(Self::key))
    }
}

#[cfg(test)]
mod tests {
    use super::Selector::{self, *};
    use std::cmp::Ordering;

    #[test]
    fn selector_order() {
        let ordered = [
            Field("a"),
            Field("z"),
            Optional("a"),
            Required("a"),
            Definition("A"),
            Definition("#Z"),
            Definition("_#A"),
            Hidden("_a", "p"),
            Hidden("_a", "q"),
            Hidden("_b", "p"),
            Index(2),
            Index(10),
            OptionalIndex(0),
            RequiredIndex(0),
            AnyString,
            AnyIndex,
            Pattern,
        ];
        for (i, a) in ordered.iter().enumerate() {
            for (j, b) in ordered.iter().enumerate() {
                assert_eq!(a.compare(b), i.cmp(&j), "{a:?} and {b:?}");
            }
        }
        assert_eq!(Definition("#A").compare(&Definition("A")), Ordering::Equal);
    }

    #[test]
    fn path_order() {
        let ordered: &[&[Selector<'_>]] = &[
            &[],
            &[Field("a")],
            &[Field("a"), Field("b")],
            &[Field("a"), Definition("X")],
            &[Field("a"), Index(0)],
            &[Field("b")],
            &[Definition("A")],
            &[Definition("#A"), Field("a")],
            &[Index(2), Field("a")],
            &[Index(10)],
        ];
        for (i, a) in ordered.iter().enumerate() {
            for (j, b) in ordered.iter().enumerate() {
                assert_eq!(Selector::compare_paths(a, b), i.cmp(&j), "{a:?} and {b:?}");
            }
        }
    }
}
