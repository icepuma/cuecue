use std::cmp::Ordering;

use super::Selector;

// The declaration order follows Go's selectorOrd and compareSel.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Key<'a> {
    Field(Constraint, &'a str),
    Definition(Constraint, bool, &'a str),
    Hidden(Constraint, &'a str, &'a str),
    Index(Constraint, u32),
    Any(Constraint, bool),
    Pattern(Constraint, bool),
    Error,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Constraint {
    Plain,
    Optional,
    Required,
}

impl<'a> Selector<'a> {
    fn key(self) -> Key<'a> {
        let constraint = match self.arc_type() {
            super::ArcType::Optional => Constraint::Optional,
            super::ArcType::Required => Constraint::Required,
            _ => Constraint::Plain,
        };
        match self.unconstrained() {
            Self::Field(s) => Key::Field(constraint, s),
            // Def inserts a leading # unless the name starts with # or _#.
            // Compare that prefix separately to avoid allocating a new string.
            Self::Definition(s) => Key::Definition(
                constraint,
                s.starts_with("_#"),
                s.strip_prefix('#').unwrap_or(s),
            ),
            Self::Hidden(s, pkg) => Key::Hidden(constraint, s, pkg),
            Self::Index(i) if i <= Self::MAX_INDEX => Key::Index(constraint, i),
            Self::AnyString => Key::Any(constraint, false),
            Self::AnyIndex => Key::Any(constraint, true),
            Self::Pattern => Key::Pattern(constraint, false),
            Self::Filter(p) => Key::Pattern(constraint, p.is_index),
            _ => Key::Error,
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
            OptionalDefinition("A"),
            OptionalDefinition("_#A"),
            RequiredDefinition("A"),
            Hidden("_a", "p"),
            Hidden("_a", "q"),
            Hidden("_b", "p"),
            OptionalHidden("_a", "p"),
            RequiredHidden("_a", "p"),
            Index(2),
            Index(10),
            OptionalIndex(0),
            RequiredIndex(0),
            AnyString,
            AnyIndex,
            OptionalAnyString,
            OptionalAnyIndex,
            RequiredAnyString,
            RequiredAnyIndex,
            Pattern,
            OptionalPattern,
            RequiredPattern,
            Index(u32::MAX),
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
