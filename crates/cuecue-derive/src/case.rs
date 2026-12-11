//! serde's `rename_all` rules (a port of `serde_derive`'s `case.rs`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    Lower,
    Upper,
    Pascal,
    Camel,
    Snake,
    ScreamingSnake,
    Kebab,
    ScreamingKebab,
}

impl Rule {
    pub(crate) fn parse(s: &str) -> Option<Rule> {
        Some(match s {
            "lowercase" => Rule::Lower,
            "UPPERCASE" => Rule::Upper,
            "PascalCase" => Rule::Pascal,
            "camelCase" => Rule::Camel,
            "snake_case" => Rule::Snake,
            "SCREAMING_SNAKE_CASE" => Rule::ScreamingSnake,
            "kebab-case" => Rule::Kebab,
            "SCREAMING-KEBAB-CASE" => Rule::ScreamingKebab,
            _ => return None,
        })
    }

    /// Renames a `PascalCase` variant name.
    pub(crate) fn variant(self, v: &str) -> String {
        match self {
            Rule::Pascal => v.to_owned(),
            Rule::Lower => v.to_ascii_lowercase(),
            Rule::Upper => v.to_ascii_uppercase(),
            Rule::Camel => lower_first(v),
            Rule::Snake => {
                let mut s = String::new();
                for (i, c) in v.char_indices() {
                    if i > 0 && c.is_uppercase() {
                        s.push('_');
                    }
                    s.push(c.to_ascii_lowercase());
                }
                s
            }
            Rule::ScreamingSnake => Rule::Snake.variant(v).to_ascii_uppercase(),
            Rule::Kebab => Rule::Snake.variant(v).replace('_', "-"),
            Rule::ScreamingKebab => Rule::ScreamingSnake.variant(v).replace('_', "-"),
        }
    }

    /// Renames a `snake_case` field name.
    pub(crate) fn field(self, f: &str) -> String {
        match self {
            Rule::Lower | Rule::Snake => f.to_owned(),
            Rule::Upper | Rule::ScreamingSnake => f.to_ascii_uppercase(),
            Rule::Pascal => {
                let mut s = String::new();
                let mut up = true;
                for c in f.chars() {
                    if c == '_' {
                        up = true;
                    } else if up {
                        s.extend(c.to_uppercase());
                        up = false;
                    } else {
                        s.push(c);
                    }
                }
                s
            }
            Rule::Camel => lower_first(&Rule::Pascal.field(f)),
            Rule::Kebab => f.replace('_', "-"),
            Rule::ScreamingKebab => Rule::ScreamingSnake.field(f).replace('_', "-"),
        }
    }
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or_else(String::new, |f| f.to_lowercase().chain(c).collect())
}

#[cfg(test)]
mod tests {
    use super::Rule::*;

    #[test]
    fn rules() {
        assert_eq!(Snake.variant("VeryTasty"), "very_tasty");
        assert_eq!(ScreamingKebab.variant("VeryTasty"), "VERY-TASTY");
        assert_eq!(Camel.variant("VeryTasty"), "veryTasty");
        assert_eq!(Camel.field("very_tasty"), "veryTasty");
        assert_eq!(Pascal.field("very_tasty"), "VeryTasty");
        assert_eq!(ScreamingSnake.field("very_tasty"), "VERY_TASTY");
        assert_eq!(Kebab.field("very_tasty"), "very-tasty");
    }
}
