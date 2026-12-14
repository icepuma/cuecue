use super::{ArcType, Selector};

/// A label kind and its constraint, as in Go CUE's `SelectorType`.
/// Combine flags with `|`. An invalid selector has no flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SelectorType(u8);

impl SelectorType {
    pub const INVALID: Self = Self(0);
    pub const STRING: Self = Self(1);
    pub const INDEX: Self = Self(2);
    pub const DEFINITION: Self = Self(4);
    pub const HIDDEN: Self = Self(8);
    pub const HIDDEN_DEFINITION: Self = Self(16);
    pub const OPTIONAL: Self = Self(32);
    pub const REQUIRED: Self = Self(64);
    pub const PATTERN: Self = Self(128);

    #[must_use]
    pub fn label_type(self) -> Self {
        Self(self.0 & 0x1f)
    }

    #[must_use]
    pub fn constraint_type(self) -> Self {
        Self(self.0 & 0xe0)
    }

    pub fn is_hidden(self) -> bool {
        matches!(self.label_type(), Self::HIDDEN | Self::HIDDEN_DEFINITION)
    }

    pub fn is_definition(self) -> bool {
        matches!(
            self.label_type(),
            Self::DEFINITION | Self::HIDDEN_DEFINITION
        )
    }
}

impl std::ops::BitOr for SelectorType {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::fmt::Display for SelectorType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if *self == Self::INVALID {
            return f.write_str("NoLabels");
        }
        let mut separator = "";
        for (flag, name) in [
            (Self::STRING, "StringLabel"),
            (Self::INDEX, "IndexLabel"),
            (Self::DEFINITION, "DefinitionLabel"),
            (Self::HIDDEN, "HiddenLabel"),
            (Self::HIDDEN_DEFINITION, "HiddenDefinitionLabel"),
            (Self::OPTIONAL, "OptionalConstraint"),
            (Self::REQUIRED, "RequiredConstraint"),
            (Self::PATTERN, "PatternConstraint"),
        ] {
            if self.0 & flag.0 != 0 {
                write!(f, "{separator}{name}")?;
                separator = "|";
            }
        }
        Ok(())
    }
}

/// A standalone index has no brackets. Invalid selectors and pattern markers
/// without an expression have no text.
impl std::fmt::Display for Selector<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use cuecue_syntax::literal::{label_needs_quoting, quote};

        match self.unconstrained() {
            Self::Field(s) if label_needs_quoting(s) => f.write_str(&quote(s))?,
            Self::Field(s) | Self::Hidden(s, _) => f.write_str(s)?,
            Self::Definition(s) => {
                if !s.starts_with('#') && !s.starts_with("_#") {
                    f.write_str("#")?;
                }
                f.write_str(s)?;
            }
            Self::Index(i) if i <= Self::MAX_INDEX => write!(f, "{i}")?,
            Self::AnyString | Self::AnyIndex => f.write_str("[_]")?,
            Self::Filter(p) => write!(f, "[{}]", p.expression)?,
            _ => return Ok(()),
        }
        match self.arc_type() {
            ArcType::Optional => f.write_str("?"),
            ArcType::Required => f.write_str("!"),
            _ => Ok(()),
        }
    }
}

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

    /// The label and constraint flags for this selector.
    pub fn selector_type(self) -> SelectorType {
        self.label_type() | self.constraint_type()
    }

    pub fn label_type(self) -> SelectorType {
        use SelectorType as T;
        match self.unconstrained() {
            Self::Field(_) | Self::AnyString | Self::Pattern => T::STRING,
            Self::Index(i) if i <= Self::MAX_INDEX => T::INDEX,
            Self::AnyIndex => T::INDEX,
            Self::Definition(_) => T::DEFINITION,
            Self::Hidden(name, _) if name.starts_with("_#") => T::HIDDEN_DEFINITION,
            Self::Hidden(..) => T::HIDDEN,
            Self::Filter(p) if p.is_index => T::INDEX,
            Self::Filter(_) => T::STRING,
            _ => T::INVALID,
        }
    }

    pub fn constraint_type(self) -> SelectorType {
        match self.arc_type() {
            ArcType::Optional => SelectorType::OPTIONAL,
            ArcType::Required => SelectorType::REQUIRED,
            _ if matches!(
                self,
                Self::Pattern | Self::Filter(_) | Self::AnyIndex | Self::AnyString
            ) =>
            {
                SelectorType::PATTERN
            }
            _ => SelectorType::INVALID,
        }
    }

    /// Reports whether this selector specifies a constraint, including a pattern.
    pub fn is_constraint(self) -> bool {
        self.constraint_type() != SelectorType::INVALID
    }

    /// Reports whether this selects a regular string label, including optional and required fields.
    pub fn is_string(self) -> bool {
        self.label_type() == SelectorType::STRING && self.constraint_type() != SelectorType::PATTERN
    }

    /// Reports whether this selects a definition, including a hidden definition.
    pub fn is_definition(self) -> bool {
        self.label_type().is_definition()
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
            if sel.label_type() == SelectorType::INVALID {
                return Some("_|_".into());
            }
            if matches!(sel.unconstrained(), Self::Pattern) {
                return None;
            }
            let _ = write!(out, "{sel}");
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
    fn selector_formatting() {
        let filter = super::super::PatternLabel {
            expression: ">=2".into(),
            is_index: true,
        };
        for (s, expected) in [
            (Index(2), "2"),
            (OptionalIndex(2), "2?"),
            (Index(u32::MAX), ""),
            (Field("1"), r#""1""#),
            (Optional("a b"), r#""a b"?"#),
            (Required("#D"), r##""#D"!"##),
            (Definition("D"), "#D"),
            (Hidden("_#D", "pkg"), "_#D"),
            (RequiredFilter(&filter), "[>=2]!"),
            (AnyIndex, "[_]"),
        ] {
            assert_eq!(s.to_string(), expected);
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
