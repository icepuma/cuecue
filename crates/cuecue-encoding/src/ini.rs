//! INI, as CUE's experimental `encoding/ini` reads and writes it.
//!
//! There is no INI specification: a [`Config`] selects every flavor difference, and the
//! flavors of git, Python's configparser, systemd and the Windows profile API are named
//! configs ([`Config::flavor`]). The default config reads the subset every flavor shares:
//! `[section]` headers, `key = value` properties with values trimmed and otherwise literal,
//! and whole-line `;` or `#` comments. Properties before the first header are top-level
//! fields; each section is a struct field.
//!
//! Decoding is in `ini/decode.rs`, encoding (`cue export --out ini`) in `ini/encode.rs`.

mod decode;
mod encode;

use cuecue_syntax::FileId;

pub use decode::decode;
pub use encode::{EncodeError, encode};

/// Where a comment may start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Comments {
    /// Only a line whose first non-blank character is `;` or `#`.
    #[default]
    WholeLine,
    /// Also a `;` or `#` outside quotes that follows a space or tab.
    Inline,
    /// Also any `;` or `#` outside quotes.
    Anywhere,
}

/// How quotation marks in a value are treated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Quotes {
    /// Ordinary characters.
    #[default]
    Literal,
    /// A value enclosed in matching quotes loses them.
    Stripped,
    /// git's quoting: `"` opens and closes quoted parts, backslash escapes are interpreted.
    Escaped,
}

/// The case of keys and section names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Case {
    #[default]
    Preserve,
    LowerKeys,
    Lower,
    /// Names compare regardless of case, keeping their first spelling.
    Insensitive,
}

/// A key repeated within a section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Duplicates {
    #[default]
    Error,
    List,
    First,
    Last,
}

/// A repeated section header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DuplicateSections {
    #[default]
    Merge,
    Error,
    First,
}

/// How a value may span several lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Continuations {
    #[default]
    None,
    /// A trailing backslash is dropped and the next line joined on.
    Backslash,
    /// A trailing backslash becomes a space; comment lines between are skipped.
    BackslashSpace,
    /// A line indented further than the key continues its value.
    Indented,
}

/// A line holding a key and no delimiter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BareKeys {
    #[default]
    Error,
    Null,
    True,
}

/// An INI flavor: Go's `ini.Config`. The default is the generic flavor.
// Go's options, one bool each.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// The bytes splitting a key from its value; empty means `=`.
    pub delimiters: String,
    pub comments: Comments,
    pub quotes: Quotes,
    pub case: Case,
    pub dotted_sections: bool,
    pub quoted_subsections: bool,
    pub trailing_header_text: bool,
    pub duplicate_keys: Duplicates,
    pub duplicate_sections: DuplicateSections,
    pub continuations: Continuations,
    pub bare_keys: BareKeys,
    /// Unquoted booleans and numbers decode as such (Go's `ValuesTyped`).
    pub typed: bool,
    /// With `typed`, also yes, no, on, off, 1 and 0 are booleans.
    pub extended_booleans: bool,
}

/// The flavor names `cue` accepts in `ini+flavor=<name>`.
pub const FLAVORS: &[&str] = &["git", "python", "systemd", "windows"];

impl Config {
    /// The named flavor (see [`FLAVORS`]).
    pub fn flavor(name: &str) -> Option<Config> {
        let d = Config::default();
        Some(match name {
            "git" => Config {
                comments: Comments::Anywhere,
                quotes: Quotes::Escaped,
                case: Case::Lower,
                dotted_sections: true,
                quoted_subsections: true,
                duplicate_keys: Duplicates::List,
                continuations: Continuations::Backslash,
                bare_keys: BareKeys::True,
                ..d
            },
            "python" => Config {
                delimiters: "=:".into(),
                case: Case::LowerKeys,
                trailing_header_text: true,
                duplicate_sections: DuplicateSections::Error,
                continuations: Continuations::Indented,
                ..d
            },
            "systemd" => Config {
                duplicate_keys: Duplicates::List,
                continuations: Continuations::BackslashSpace,
                ..d
            },
            "windows" => Config {
                quotes: Quotes::Stripped,
                case: Case::Insensitive,
                trailing_header_text: true,
                duplicate_keys: Duplicates::First,
                duplicate_sections: DuplicateSections::First,
                ..d
            },
            _ => return None,
        })
    }

    fn with_defaults(&self) -> Config {
        let mut c = self.clone();
        if c.delimiters.is_empty() {
            c.delimiters = "=".into();
        }
        c
    }

    fn key_name(&self, key: &str) -> String {
        match self.case {
            Case::LowerKeys | Case::Lower => key.to_lowercase(),
            _ => key.to_owned(),
        }
    }

    fn section_name(&self, name: &str) -> String {
        if self.case == Case::Lower {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    }

    fn fold(&self, name: &str) -> String {
        if self.case == Case::Insensitive {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    }

    fn section_key(&self, part: &str, quoted: bool) -> String {
        if quoted {
            part.to_owned()
        } else {
            self.fold(&self.section_name(part))
        }
    }

    fn backslash_joins(&self) -> bool {
        matches!(
            self.continuations,
            Continuations::Backslash | Continuations::BackslashSpace
        )
    }

    fn inline_comments(&self) -> bool {
        self.comments != Comments::WholeLine
    }

    fn comment_after(&self, prev: u8) -> bool {
        match self.comments {
            Comments::Anywhere => true,
            Comments::Inline => prev == b' ' || prev == b'\t',
            Comments::WholeLine => false,
        }
    }

    fn key_comment(&self, s: &[u8]) -> Option<usize> {
        (1..s.len()).find(|&i| matches!(s[i], b';' | b'#') && self.comment_after(s[i - 1]))
    }

    /// Go's `commentStart`: the comment start in a value fragment and the quote left open.
    fn comment_start(
        &self,
        text: &[u8],
        mut prev: u8,
        open: u8,
        closes_later: &mut dyn FnMut(u8) -> bool,
    ) -> (Option<usize>, u8) {
        let escaped = self.quotes == Quotes::Escaped;
        let mut i = 0;
        if open != 0 {
            match self.closing_quote(text, 0, open) {
                None => return (None, open),
                Some(end) => i = end + 1,
            }
        }
        while i < text.len() {
            if i > 0 {
                prev = text[i - 1];
            }
            let c = text[i];
            if c == b'\\' && escaped {
                i += 1;
            } else if c == b'"' || (c == b'\'' && !escaped) {
                if let Some(end) = self.closing_quote(text, i + 1, c) {
                    i = end;
                } else if escaped || (i == 0 && prev == 0) || closes_later(c) {
                    return (None, c);
                }
            } else if matches!(c, b';' | b'#') && self.comment_after(prev) {
                return (Some(i), 0);
            }
            i += 1;
        }
        (None, 0)
    }

    fn closing_quote(&self, text: &[u8], from: usize, quote: u8) -> Option<usize> {
        let mut i = from;
        while i < text.len() {
            if text[i] == b'\\' && self.quotes == Quotes::Escaped {
                i += 2;
                continue;
            }
            if text[i] == quote {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    /// Go's `applyQuotes`: the value and whether a quote was removed.
    fn apply_quotes(&self, value: &str) -> Result<(String, bool), String> {
        match self.quotes {
            Quotes::Stripped => {
                let b = value.as_bytes();
                if b.len() >= 2 && matches!(b[0], b'"' | b'\'') && b[b.len() - 1] == b[0] {
                    return Ok((value[1..value.len() - 1].to_owned(), true));
                }
                Ok((value.to_owned(), false))
            }
            Quotes::Escaped => unquote(value),
            Quotes::Literal => Ok((value.to_owned(), false)),
        }
    }

    fn parse_bool(&self, s: &str) -> Option<bool> {
        match s.to_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            "yes" | "on" | "1" if self.extended_booleans => Some(true),
            "no" | "off" | "0" if self.extended_booleans => Some(false),
            _ => None,
        }
    }
}

const ESCAPES: [(u8, u8); 5] = [
    (b'\\', b'\\'),
    (b'"', b'"'),
    (b'\n', b'n'),
    (b'\t', b't'),
    (8, b'b'),
];

fn unquote(value: &str) -> Result<(String, bool), String> {
    if !value.contains(['"', '\\']) {
        return Ok((value.to_owned(), false));
    }
    let b = value.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let (mut open, mut quoted) = (false, false);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                open = !open;
                quoted = true;
            }
            b'\\' => {
                i += 1;
                let Some(&e) = b.get(i) else {
                    return Err(format!("value ends with a backslash: {value}"));
                };
                let Some(&(c, _)) = ESCAPES.iter().find(|p| p.1 == e) else {
                    let ch = value[i..].chars().next().unwrap_or_default();
                    return Err(format!("unknown escape sequence: \\{ch}"));
                };
                out.push(c);
            }
            c => out.push(c),
        }
        i += 1;
    }
    if open {
        return Err(format!("unterminated quoted value: {value}"));
    }
    Ok((String::from_utf8_lossy(&out).into_owned(), quoted))
}

/// Go's `jsonNumber`: the CUE literal text of a JSON number and whether it is an integer.
fn json_number(s: &str) -> Option<(&str, bool)> {
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    let b = unsigned.as_bytes();
    if b.is_empty() || !b[0].is_ascii_digit() || !b[b.len() - 1].is_ascii_digit() {
        return None;
    }
    if crate::json::decode(unsigned, FileId(0)).is_err() {
        return None;
    }
    Some((
        s.strip_prefix('+').unwrap_or(s),
        !unsigned.contains(['.', 'e', 'E']),
    ))
}

fn continues(text: &[u8]) -> bool {
    text.iter().rev().take_while(|&&c| c == b'\\').count() % 2 == 1
}

fn is_comment(trimmed: &str) -> bool {
    trimmed.starts_with([';', '#'])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ini(src: &str, flavor: &str) -> String {
        let cfg = Config::flavor(flavor).unwrap_or_default();
        match decode(src, FileId(0), &cfg) {
            Ok(d) => crate::json::encode(d.root().unwrap(), "", false),
            Err(e) => e.message,
        }
    }

    #[test]
    fn flavors() {
        assert_eq!(
            ini("[S]\nA=/bin/echo one ; two\nf = -a #b\n", ""),
            r#"{"S":{"A":"/bin/echo one ; two","f":"-a #b"}}"#
        );
        assert_eq!(
            ini(
                "[remote \"origin\"]\n\tfetch = a\n\tfetch = b\n[Core]\n\tsparse\n\tx = ~/y ; c\n[alias]\n\tlg = log \\\n\t\t--one\n[user]\n\tname = \"J \\\"D\\\" D\"\n",
                "git"
            ),
            r#"{"remote":{"origin":{"fetch":["a","b"]}},"core":{"sparse":true,"x":"~/y"},"alias":{"lg":"log \t\t--one"},"user":{"name":"J \"D\" D"}}"#
        );
        assert_eq!(
            ini("[m]\nL = first\n    second\nk: v\n", "python"),
            r#"{"m":{"l":"first\nsecond","k":"v"}}"#
        );
        assert_eq!(
            ini("[S]\nE=1\nE=2\nX=a \\\n# c\n\t--t 5\n", "systemd"),
            r#"{"S":{"E":["1","2"],"X":"a  \t--t 5"}}"#
        );
        assert_eq!(
            ini("[S]\nT=\"My\"\nT=2\n", "windows"),
            r#"{"S":{"T":"My"}}"#
        );
        assert_eq!(ini("a\n", ""), "invalid line: a");
    }
}
