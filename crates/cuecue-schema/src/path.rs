//! CUE paths (Go's `cue.Path`/`cue.Selector`, as far as schema locations need them) and JSON
//! Pointers.

use std::cmp::Ordering;
use std::fmt;

use crate::lit::{label_needs_quoting, quote};

/// One element of a [`CuePath`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Selector {
    /// A regular field, by its unquoted name.
    Str(String),
    /// A list index.
    Index(usize),
    /// A definition such as `#foo` (the name includes `#`).
    Def(String),
    /// A hidden field such as `_foo`.
    Hidden(String),
    /// A hidden definition such as `_#foo`.
    HiddenDef(String),
}

impl Selector {
    /// The selector for an identifier label, as Go's `cue.Label` (plus hidden labels).
    pub fn ident(name: &str) -> Selector {
        if name.starts_with("_#") {
            Selector::HiddenDef(name.to_owned())
        } else if name.starts_with('_') {
            Selector::Hidden(name.to_owned())
        } else if name.starts_with('#') {
            Selector::Def(name.to_owned())
        } else {
            Selector::Str(name.to_owned())
        }
    }

    /// Go's `SelectorType` order: string, index, definition, hidden, hidden definition.
    fn type_rank(&self) -> u8 {
        match self {
            Selector::Str(_) => 0,
            Selector::Index(_) => 1,
            Selector::Def(_) => 2,
            Selector::Hidden(_) => 3,
            Selector::HiddenDef(_) => 4,
        }
    }

    /// The name without quotes (Go's `Unquoted`, or the index as text).
    pub fn unquoted(&self) -> String {
        match self {
            Selector::Str(s) | Selector::Def(s) | Selector::Hidden(s) | Selector::HiddenDef(s) => {
                s.clone()
            }
            Selector::Index(i) => i.to_string(),
        }
    }

    pub(crate) fn is_ident_label(&self) -> bool {
        match self {
            Selector::Str(s) => !label_needs_quoting(s),
            Selector::Index(_) => false,
            _ => true,
        }
    }

    /// Go's selector ordering in `structbuilder.cmpSelector`.
    pub(crate) fn cmp_go(&self, other: &Selector) -> Ordering {
        self.type_rank()
            .cmp(&other.type_rank())
            .then_with(|| self.to_string().cmp(&other.to_string()))
    }
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Selector::Str(s) if label_needs_quoting(s) => f.write_str(&quote(s)),
            Selector::Str(s) | Selector::Def(s) | Selector::Hidden(s) | Selector::HiddenDef(s) => {
                f.write_str(s)
            }
            Selector::Index(i) => write!(f, "{i}"),
        }
    }
}

/// A CUE path such as `#x.#def."a b"[0]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CuePath(pub Vec<Selector>);

impl CuePath {
    pub fn selectors(&self) -> &[Selector] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn concat(&self, other: &CuePath) -> CuePath {
        let mut v = self.0.clone();
        v.extend(other.0.iter().cloned());
        CuePath(v)
    }
}

impl fmt::Display for CuePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, s) in self.0.iter().enumerate() {
            match s {
                Selector::Index(n) => write!(f, "[{n}]")?,
                _ => {
                    if i > 0 {
                        f.write_str(".")?;
                    }
                    write!(f, "{s}")?;
                }
            }
        }
        Ok(())
    }
}

/// Go's `json.Pointer(p).Tokens()`.
pub(crate) fn pointer_tokens(p: &str) -> Vec<String> {
    let unesc = p.contains('~');
    let mut out = Vec::new();
    let mut s = p;
    while !s.is_empty() {
        s = s.strip_prefix('/').unwrap_or(s);
        let i = s.find('/').unwrap_or(s.len());
        let tok = &s[..i];
        out.push(if unesc {
            tok.replace("~1", "/").replace("~0", "~")
        } else {
            tok.to_owned()
        });
        s = &s[i..];
    }
    out
}

/// Go's `json.PointerFromTokens`.
pub(crate) fn pointer_from_tokens<'a>(tokens: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for t in tokens {
        out.push('/');
        out.push_str(&t.replace('~', "~0").replace('/', "~1"));
    }
    out
}

/// Go's `json.PointerFromCUEPath` for paths of string and index selectors.
pub(crate) fn pointer_from_path(p: &CuePath) -> String {
    let toks: Vec<String> = p.0.iter().map(Selector::unquoted).collect();
    pointer_from_tokens(toks.iter().map(String::as_str))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        let p = CuePath(vec![
            Selector::Def("#x".into()),
            Selector::Def("#def".into()),
            Selector::Str("a b".into()),
            Selector::Index(2),
            Selector::Hidden("_y".into()),
        ]);
        assert_eq!(p.to_string(), "#x.#def.\"a b\"[2]._y");
        assert_eq!(pointer_tokens("/a~1b/~0c/"), ["a/b", "~c", ""]);
        assert_eq!(pointer_tokens("/"), [""]);
        assert_eq!(pointer_from_tokens(["a/b", "~"]), "/a~1b/~0");
    }
}
