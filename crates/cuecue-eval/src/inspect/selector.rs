use super::{ArcType, Selector};

impl<'a> Selector<'a> {
    /// Largest list index. Go's adt.Feature reserves four tag bits and the wildcard.
    pub const MAX_INDEX: u32 = (1 << 28) - 2;

    /// Check a signed index against the CUE label range.
    pub fn checked_index(i: i64) -> Result<u32, String> {
        let last = Self::MAX_INDEX;
        u32::try_from(i)
            .ok()
            .filter(|&n| n <= last)
            .ok_or_else(|| format!("int label out of range ({i} not >=0 and <= {last})"))
    }

    /// Reports whether this selector specifies a constraint, including a pattern.
    pub fn is_constraint(self) -> bool {
        !matches!(
            self,
            Self::Field(_)
                | Self::Definition(_)
                | Self::Hidden(..)
                | Self::Index(_)
                | Self::Invalid(_)
        )
    }

    /// Reports whether this selects a regular string label, including optional and required fields.
    pub fn is_string(self) -> bool {
        matches!(
            self,
            Self::Field(_)
                | Self::Optional(_)
                | Self::Required(_)
                | Self::OptionalAnyString
                | Self::RequiredAnyString
        ) || matches!(self, Self::OptionalFilter(p) | Self::RequiredFilter(p) if !p.is_index)
    }

    /// Reports whether this selects a definition, including a hidden definition.
    pub fn is_definition(self) -> bool {
        match self.unconstrained() {
            Self::Definition(_) => true,
            Self::Hidden(name, _) => name.starts_with("_#"),
            _ => false,
        }
    }

    /// The unquoted name of a concrete string selector.
    pub fn unquoted(self) -> Option<&'a str> {
        match self.unconstrained() {
            Self::Field(name) => Some(name),
            _ => None,
        }
    }

    /// Format a CUE path. A pattern marker has no filter value to print.
    pub fn format_path(path: &[Self]) -> Option<String> {
        Self::format_selectors(path.iter().copied())
    }

    pub(crate) fn format_selectors(path: impl IntoIterator<Item = Self>) -> Option<String> {
        use cuecue_syntax::literal::{append_quote, label_needs_quoting};
        use std::fmt::Write as _;

        let mut out = String::new();
        for sel in path {
            if let Some(i) = sel.as_index() {
                let _ = write!(out, "[{i}]");
                continue;
            }
            if !out.is_empty() {
                out.push('.');
            }
            match sel.unconstrained() {
                Self::Field(s) if label_needs_quoting(s) => append_quote(&mut out, s),
                Self::Field(s) | Self::Hidden(s, _) => out.push_str(s),
                Self::Definition(s) => {
                    if !s.starts_with('#') && !s.starts_with("_#") {
                        out.push('#');
                    }
                    out.push_str(s);
                }
                Self::Invalid(_) => return Some("_|_".into()),
                Self::Index(i) if i > Self::MAX_INDEX => return Some("_|_".into()),
                Self::Index(i) => {
                    let _ = write!(out, "{i}");
                }
                Self::AnyString | Self::AnyIndex => out.push_str("[_]"),
                Self::Filter(p) => {
                    out.push('[');
                    out.push_str(&p.expression);
                    out.push(']');
                }
                _ => return None,
            }
            match sel.arc_type() {
                ArcType::Optional => out.push('?'),
                ArcType::Required => out.push('!'),
                _ => {}
            }
        }
        Some(out)
    }

    /// The package of a hidden label, or the empty string for other labels.
    pub fn package_path(self) -> &'a str {
        match self.unconstrained() {
            Self::Hidden(_, pkg) => pkg,
            _ => "",
        }
    }

    /// The index of a valid, unconstrained list selector.
    pub fn as_index(self) -> Option<u32> {
        match self {
            Self::Index(i) if i <= Self::MAX_INDEX => Some(i),
            _ => None,
        }
    }

    /// Set the optional constraint, replacing a required constraint if present.
    #[must_use]
    pub fn optional(self) -> Self {
        self.forms().1
    }

    /// Set the required constraint, replacing an optional constraint if present.
    #[must_use]
    pub fn required(self) -> Self {
        self.forms().2
    }

    /// Remove an optional or required constraint from this selector.
    #[must_use]
    pub fn unconstrained(self) -> Self {
        self.forms().0
    }

    pub(crate) fn arc_type(self) -> ArcType {
        match self {
            Self::Optional(_)
            | Self::OptionalDefinition(_)
            | Self::OptionalHidden(..)
            | Self::OptionalIndex(_)
            | Self::OptionalAnyString
            | Self::OptionalAnyIndex
            | Self::OptionalPattern
            | Self::OptionalFilter(_) => ArcType::Optional,
            Self::Required(_)
            | Self::RequiredDefinition(_)
            | Self::RequiredHidden(..)
            | Self::RequiredIndex(_)
            | Self::RequiredAnyString
            | Self::RequiredAnyIndex
            | Self::RequiredPattern
            | Self::RequiredFilter(_) => ArcType::Required,
            _ => ArcType::Member,
        }
    }

    // Keep the plain, optional and required forms together. Like Go's wrapConstraint,
    // a second constraint replaces the first and an invalid index stays invalid.
    fn forms(self) -> (Self, Self, Self) {
        match self {
            Self::Field(s) | Self::Optional(s) | Self::Required(s) => {
                (Self::Field(s), Self::Optional(s), Self::Required(s))
            }
            Self::Definition(s) | Self::OptionalDefinition(s) | Self::RequiredDefinition(s) => (
                Self::Definition(s),
                Self::OptionalDefinition(s),
                Self::RequiredDefinition(s),
            ),
            Self::Hidden(s, p) | Self::OptionalHidden(s, p) | Self::RequiredHidden(s, p) => (
                Self::Hidden(s, p),
                Self::OptionalHidden(s, p),
                Self::RequiredHidden(s, p),
            ),
            Self::Invalid(_) => (self, self, self),
            Self::Index(i) if i > Self::MAX_INDEX => (self, self, self),
            Self::Index(i) | Self::OptionalIndex(i) | Self::RequiredIndex(i) => (
                Self::Index(i),
                Self::OptionalIndex(i),
                Self::RequiredIndex(i),
            ),
            Self::AnyString | Self::OptionalAnyString | Self::RequiredAnyString => (
                Self::AnyString,
                Self::OptionalAnyString,
                Self::RequiredAnyString,
            ),
            Self::AnyIndex | Self::OptionalAnyIndex | Self::RequiredAnyIndex => (
                Self::AnyIndex,
                Self::OptionalAnyIndex,
                Self::RequiredAnyIndex,
            ),
            Self::Filter(p) | Self::OptionalFilter(p) | Self::RequiredFilter(p) => (
                Self::Filter(p),
                Self::OptionalFilter(p),
                Self::RequiredFilter(p),
            ),
            Self::Pattern | Self::OptionalPattern | Self::RequiredPattern => {
                (Self::Pattern, Self::OptionalPattern, Self::RequiredPattern)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ArcType,
        Selector::{self, *},
    };

    #[test]
    fn constraints_replace_each_other() {
        for (plain, optional, required) in [
            (Field("_a"), Optional("_a"), Required("_a")),
            (
                Definition("A"),
                OptionalDefinition("A"),
                RequiredDefinition("A"),
            ),
            (
                Hidden("_a", "p"),
                OptionalHidden("_a", "p"),
                RequiredHidden("_a", "p"),
            ),
            (Index(3), OptionalIndex(3), RequiredIndex(3)),
            (AnyString, OptionalAnyString, RequiredAnyString),
            (AnyIndex, OptionalAnyIndex, RequiredAnyIndex),
            (Pattern, OptionalPattern, RequiredPattern),
        ] {
            for s in [plain, optional, required] {
                assert_eq!(s.unconstrained(), plain);
                assert_eq!(s.optional(), optional);
                assert_eq!(s.required(), required);
                assert_eq!(
                    s.is_constraint(),
                    s != plain || matches!(plain, AnyString | AnyIndex | Pattern)
                );
            }
            assert_eq!(plain.arc_type(), ArcType::Member);
            assert_eq!(optional.arc_type(), ArcType::Optional);
            assert_eq!(required.arc_type(), ArcType::Required);
        }
    }

    #[test]
    fn path_formatting() {
        let path = [
            Field("a"),
            Index(2),
            Index(3),
            OptionalIndex(4),
            Required("#x"),
            Definition("D"),
            Hidden("_#D", "pkg"),
            OptionalAnyString,
            AnyIndex,
        ];
        assert_eq!(
            Selector::format_path(&path).as_deref(),
            Some(r##"a[2][3].4?."#x"!.#D._#D.[_]?.[_]"##)
        );
        assert_eq!(Selector::format_path(&[]).as_deref(), Some(""));
        assert_eq!(
            Selector::format_path(&[Index(u32::MAX)]).as_deref(),
            Some("_|_")
        );
        assert_eq!(Selector::format_path(&[Pattern]), None);
        assert_eq!(Required("#x").unquoted(), Some("#x"));
        assert_eq!(OptionalAnyString.unquoted(), None);
    }

    #[test]
    fn selector_properties() {
        for s in [Field("#x"), Optional("_x"), Required("x")] {
            assert!(s.is_string());
            assert!(!s.is_definition());
            assert_eq!(s.package_path(), "");
        }
        assert!(!AnyString.is_string());
        assert!(AnyString.optional().is_string());
        assert!(!AnyIndex.required().is_string());
        assert!(Definition("A").required().is_definition());
        assert!(!Hidden("_a", "p").optional().is_definition());
        let hidden = Hidden("_#A", "p").optional().required();
        assert!(hidden.is_definition());
        assert_eq!(hidden.package_path(), "p");
        assert_eq!(
            Index(Selector::MAX_INDEX).as_index(),
            Some(Selector::MAX_INDEX)
        );
        assert_eq!(Index(1).optional().as_index(), None);
        let invalid = Index(Selector::MAX_INDEX + 1);
        assert_eq!(invalid.as_index(), None);
        assert_eq!(invalid.required(), invalid);
    }
}
