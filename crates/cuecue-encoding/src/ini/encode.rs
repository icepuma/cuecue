//! `cue export --out ini`: Go's `ini.Encoder`.
//!
//! The root's scalar and list fields come first, then one section per struct, in order. A
//! struct holding only structs gets no header of its own. What is written decodes back to the
//! same data under the same [`Config`]; anything else is an [`EncodeError`].

use std::collections::HashMap;
use std::fmt::Write as _;

use super::{
    BareKeys, Comments, Config, Continuations, Duplicates, Quotes, continues, is_comment,
    json_number,
};
use crate::data::{Kind, NodeRef};

/// A value the flavor cannot write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodeError {
    /// `cannot write <what> at <path>: <reason>[; set <option> to allow it]`.
    pub message: String,
    /// The CUE path of the value (`a.b[0]`), empty for the root.
    pub path: String,
}

/// Writes `root`, a map, as an INI document in the flavor `cfg`.
///
/// # Errors
///
/// A value the flavor has no spelling for; nothing is written then.
pub fn encode(root: NodeRef<'_, '_>, cfg: &Config) -> Result<String, EncodeError> {
    let e = Enc {
        cfg: cfg.with_defaults(),
    };
    if !matches!(root.kind(), Kind::Map(_)) {
        return Err(error(
            &[],
            kind_name(root.kind()),
            "an INI document is a struct",
            "",
        ));
    }
    let mut secs = vec![Sec {
        node: root,
        path: Vec::new(),
        parent: None,
        keys: Some(Vec::new()),
        taken: HashMap::new(),
    }];
    let mut buf = String::new();
    let children = e.fields(&mut buf, &mut secs, 0)?;
    for c in children {
        e.section(&mut buf, &mut secs, c)?;
    }
    Ok(buf)
}

#[derive(Clone)]
enum Sel {
    Field(String),
    Index(usize),
}

struct Sec<'d, 'a> {
    node: NodeRef<'d, 'a>,
    path: Vec<Sel>,
    parent: Option<usize>,
    keys: Option<Vec<String>>,
    taken: HashMap<String, Vec<Sel>>,
}

fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_alphabetic() || c == '$')
        && cs.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

fn path_string(path: &[Sel]) -> String {
    let mut out = String::new();
    for s in path {
        match s {
            Sel::Field(f) => {
                if !out.is_empty() {
                    out.push('.');
                }
                if is_ident(f) {
                    out.push_str(f);
                } else {
                    out.push_str(&crate::json::scanner::go_quote(f));
                }
            }
            Sel::Index(i) => {
                let _ = write!(out, "[{i}]");
            }
        }
    }
    out
}

fn error(path: &[Sel], what: &str, reason: &str, hint: &str) -> EncodeError {
    let p = path_string(path);
    let at = if p.is_empty() { "the root" } else { &p };
    let mut message = format!("cannot write {what} at {at}: {reason}");
    if !hint.is_empty() {
        let _ = write!(message, "; set {hint} to allow it");
    }
    EncodeError { message, path: p }
}

fn kind_name(k: &Kind<'_>) -> &'static str {
    match k {
        Kind::Null | Kind::Empty => "null",
        Kind::Bool(_) => "bool",
        Kind::Int(_) => "int",
        Kind::Float(_) => "float",
        Kind::String(_) | Kind::DateTime(..) => "string",
        Kind::Bytes(_) => "bytes",
        Kind::List(_) => "list",
        Kind::Map(_) => "struct",
    }
}

struct Enc {
    cfg: Config,
}

type R<T> = Result<T, EncodeError>;

impl Enc {
    fn claim(secs: &mut [Sec<'_, '_>], s: usize, key: String, path: &[Sel]) -> R<()> {
        if let Some(other) = secs[s].taken.get(&key) {
            return Err(error(
                path,
                "name",
                &format!("{} has the same name under Config.Case", path_string(other)),
                "Config.Case to CasePreserve",
            ));
        }
        secs[s].taken.insert(key, path.to_vec());
        Ok(())
    }

    fn fields(&self, buf: &mut String, secs: &mut Vec<Sec<'_, '_>>, s: usize) -> R<Vec<usize>> {
        let mut children = Vec::new();
        let node = secs[s].node;
        for (k, v) in node.entries() {
            let name = k.as_str().unwrap_or_default().to_owned();
            let mut path = secs[s].path.clone();
            path.push(Sel::Field(name.clone()));
            if matches!(v.kind(), Kind::Map(_)) {
                children.push(secs.len());
                secs.push(Sec {
                    node: v,
                    path,
                    parent: Some(s),
                    keys: None,
                    taken: HashMap::new(),
                });
                continue;
            }
            let key = self.cfg.fold(&self.cfg.key_name(&name));
            Self::claim(secs, s, key, &path)?;
            self.property(buf, &path, &name, v)?;
        }
        Ok(children)
    }

    fn section(&self, buf: &mut String, secs: &mut Vec<Sec<'_, '_>>, s: usize) -> R<()> {
        let node = secs[s].node;
        let headed = node.entries().len() == 0
            || node
                .entries()
                .any(|(_, v)| !matches!(v.kind(), Kind::Map(_)));
        if headed {
            let line = self.header(secs, s)?;
            if !buf.is_empty() {
                buf.push('\n');
            }
            buf.push_str(&line);
            buf.push('\n');
        }
        for c in self.fields(buf, secs, s)? {
            self.section(buf, secs, c)?;
        }
        Ok(())
    }

    fn header(&self, secs: &mut [Sec<'_, '_>], s: usize) -> R<String> {
        let path = secs[s].path.clone();
        let names: Vec<String> = path
            .iter()
            .map(|p| match p {
                Sel::Field(f) => f.clone(),
                Sel::Index(i) => i.to_string(),
            })
            .collect();
        let last = names.len() - 1;
        let quoted = names.len() == 2 && self.cfg.quoted_subsections;
        let text = if last == 0 {
            names[0].clone()
        } else if quoted {
            format!(
                "{} \"{}\"",
                names[0],
                names[1].replace('\\', "\\\\").replace('"', "\\\"")
            )
        } else if self.cfg.dotted_sections {
            names.join(".")
        } else if self.cfg.quoted_subsections {
            return Err(error(
                &path,
                "section",
                "sections nested more than two deep need dotted headers",
                "Config.DottedSections to true",
            ));
        } else {
            return Err(error(
                &path,
                "section",
                "nested sections need a nesting option",
                "Config.QuotedSubsections or Config.DottedSections to true",
            ));
        };
        let mut keys = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let sub = quoted && i == last;
            if (sub && name.contains(['\r', '\n'])) || (!sub && !self.plain_segment(name)) {
                return Err(error(
                    &path,
                    "section",
                    "its header would not decode back to it",
                    "",
                ));
            }
            keys.push(self.cfg.section_key(name, sub));
        }
        let parent = secs[s].parent.unwrap_or(0);
        if let Some(pk) = &secs[parent].keys
            && pk.as_slice() != &keys[..last]
        {
            return Err(error(
                &path,
                "section",
                "its header would not decode back to it",
                "",
            ));
        }
        secs[s].keys = Some(keys.clone());
        Self::claim(secs, parent, keys[last].clone(), &path)?;
        let mut p = parent;
        while secs[p].keys.is_none() {
            let n = secs[p].path.len();
            secs[p].keys = Some(keys[..n].to_vec());
            let pp = secs[p].parent.unwrap_or(0);
            let ppath = secs[p].path.clone();
            Self::claim(secs, pp, keys[n - 1].clone(), &ppath)?;
            p = pp;
        }
        Ok(format!("[{text}]"))
    }

    fn property(&self, buf: &mut String, path: &[Sel], key: &str, v: NodeRef<'_, '_>) -> R<()> {
        if !self.plain_key(key) {
            return Err(error(path, "key", "no spelling decodes back to it", ""));
        }
        if !matches!(v.kind(), Kind::List(_)) {
            return self.line(buf, path, key, v);
        }
        if self.cfg.duplicate_keys != Duplicates::List {
            return Err(error(
                path,
                "list",
                "lists are repeated keys",
                "Config.DuplicateKeys to DuplicatesList",
            ));
        }
        let mut n = 0;
        for (i, elem) in v.items().enumerate() {
            if matches!(elem.kind(), Kind::Map(_) | Kind::List(_)) {
                return Err(error(
                    path,
                    "list",
                    &format!("element {i} is a {}", kind_name(elem.kind())),
                    "",
                ));
            }
            let mut p = path.to_vec();
            p.push(Sel::Index(i));
            self.line(buf, &p, key, elem)?;
            n += 1;
        }
        if n == 0 {
            return Err(error(
                path,
                "empty list",
                "no lines would decode back to it",
                "",
            ));
        }
        Ok(())
    }

    fn line(&self, buf: &mut String, path: &[Sel], key: &str, v: NodeRef<'_, '_>) -> R<()> {
        let value = match v.kind() {
            Kind::String(s) => {
                let Some(v) = self.string_value(s) else {
                    let hint = if self.cfg.quotes == Quotes::Escaped {
                        ""
                    } else {
                        "Config.Quotes to QuotesEscaped"
                    };
                    return Err(error(
                        path,
                        "string",
                        "no spelling decodes back to it",
                        hint,
                    ));
                };
                v
            }
            Kind::Bool(b) => b.to_string(),
            Kind::Int(t) | Kind::Float(t) => {
                if self.cfg.typed && self.cfg.parse_bool(t).is_some() {
                    return Err(error(
                        path,
                        "number",
                        "it would decode as a boolean",
                        "Config.Booleans to BooleansTrueFalse",
                    ));
                }
                t.to_string()
            }
            Kind::Null => {
                if self.cfg.bare_keys != BareKeys::Null {
                    return Err(error(
                        path,
                        "null",
                        "null is a bare key",
                        "Config.BareKeys to BareKeysNull",
                    ));
                }
                buf.push_str(key);
                buf.push('\n');
                return Ok(());
            }
            k => {
                let n = kind_name(k);
                return Err(error(path, n, &format!("INI has no {n} values"), ""));
            }
        };
        buf.push_str(key);
        buf.push(' ');
        buf.push(self.cfg.delimiters.chars().next().unwrap_or('='));
        if !value.is_empty() && !value.starts_with('\n') {
            buf.push(' ');
        }
        buf.push_str(&value);
        buf.push('\n');
        Ok(())
    }

    fn plain_key(&self, key: &str) -> bool {
        !(key.is_empty()
            || key.trim() != key
            || key.contains(['\r', '\n'])
            || key.starts_with('[')
            || is_comment(key)
            || key.contains(|c| self.cfg.delimiters.contains(c))
            || self.cfg.key_comment(key.as_bytes()).is_some())
    }

    fn plain_segment(&self, name: &str) -> bool {
        !(name.is_empty()
            || name.trim() != name
            || name.contains(['\r', '\n'])
            || (name.contains(']') && !self.cfg.trailing_header_text)
            || (name.contains('"') && self.cfg.quoted_subsections)
            || (name.contains('.') && self.cfg.dotted_sections))
    }

    fn string_value(&self, s: &str) -> Option<String> {
        if self.plain_value(s) {
            return Some(s.to_owned());
        }
        if self.cfg.continuations == Continuations::Indented
            && s.contains('\n')
            && let Some(v) = self.indented_value(s)
        {
            return Some(v);
        }
        match self.cfg.quotes {
            Quotes::Stripped => {
                if s.contains('\n') {
                    return None;
                }
                ["\"", "'"].into_iter().find_map(|q| {
                    let t = format!("{q}{s}{q}");
                    let (start, _) = self.cfg.comment_start(t.as_bytes(), 0, 0, &mut |_| false);
                    start.is_none().then_some(t)
                })
            }
            Quotes::Escaped => {
                let esc = escape(s);
                if esc.trim() == esc && !self.comment_in(&esc) && !self.typed_reading(s) {
                    Some(esc)
                } else {
                    Some(format!("\"{esc}\""))
                }
            }
            Quotes::Literal => None,
        }
    }

    fn indented_value(&self, s: &str) -> Option<String> {
        let lines: Vec<&str> = s.split('\n').collect();
        if lines.last().is_some_and(|l| l.is_empty()) {
            return None;
        }
        for (i, l) in lines.iter().enumerate() {
            if l.trim() != *l || (i > 0 && is_comment(l)) {
                return None;
            }
        }
        if !self.quotes_inert(s) {
            return None;
        }
        if self.cfg.inline_comments() {
            let mut open = 0;
            for (i, l) in lines.iter().enumerate() {
                let mut prev = 0;
                if i > 0 {
                    if l.is_empty() {
                        continue;
                    }
                    prev = b'\t';
                }
                let later = &lines[i + 1..];
                let (start, o) = self.cfg.comment_start(l.as_bytes(), prev, open, &mut |q| {
                    later
                        .iter()
                        .any(|x| self.cfg.closing_quote(x.as_bytes(), 0, q).is_some())
                });
                open = o;
                if start.is_some() {
                    return None;
                }
            }
        }
        let mut out = lines[0].to_owned();
        for l in &lines[1..] {
            out.push('\n');
            if !l.is_empty() {
                out.push('\t');
                out.push_str(l);
            }
        }
        Some(out)
    }

    fn plain_value(&self, s: &str) -> bool {
        !(s.contains('\n')
            || s.trim() != s
            || self.comment_in(s)
            || !self.quotes_inert(s)
            || (self.cfg.backslash_joins() && continues(s.as_bytes()))
            || self.typed_reading(s))
    }

    fn comment_in(&self, s: &str) -> bool {
        self.cfg.comments != Comments::WholeLine
            && self
                .cfg
                .comment_start(s.as_bytes(), 0, 0, &mut |_| false)
                .0
                .is_some()
    }

    fn typed_reading(&self, s: &str) -> bool {
        self.cfg.typed && (self.cfg.parse_bool(s).is_some() || json_number(s).is_some())
    }

    fn quotes_inert(&self, s: &str) -> bool {
        matches!(self.cfg.apply_quotes(s), Ok((v, false)) if v == s)
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FileId;

    fn ini(json: &str, flavor: &str) -> String {
        let d = crate::json::decode(json, FileId(0)).unwrap();
        let cfg = Config::flavor(flavor).unwrap_or_default();
        encode(d.root().unwrap(), &cfg).unwrap_or_else(|e| e.message)
    }

    #[test]
    fn flavors() {
        assert_eq!(
            ini(r#"{"a":"x","s":{"p":3000},"d":{"t":"pg"}}"#, ""),
            "a = x\n\n[s]\np = 3000\n\n[d]\nt = pg\n"
        );
        assert_eq!(
            ini(
                r#"{"core":{"autoCRLF":true},"remote":{"origin":{"fetch":["a","b"]}},"user":{"s":"l1\nl2"}}"#,
                "git"
            ),
            "[core]\nautoCRLF = true\n\n[remote \"origin\"]\nfetch = a\nfetch = b\n\n[user]\ns = l1\\nl2\n"
        );
        assert_eq!(
            ini(r#"{"o":{"r":"\nrequests\nclick"}}"#, "python"),
            "[o]\nr =\n\trequests\n\tclick\n"
        );
        assert_eq!(
            ini(r#"{"S":{"T":"  My  ","D":"C:\\P"}}"#, "windows"),
            "[S]\nT = \"  My  \"\nD = C:\\P\n"
        );
        assert_eq!(
            ini(r#"{"n":"a","r":{"o":{"u":"x"}}}"#, ""),
            "cannot write section at r.o: nested sections need a nesting option; set Config.QuotedSubsections or Config.DottedSections to true to allow it"
        );
    }
}
