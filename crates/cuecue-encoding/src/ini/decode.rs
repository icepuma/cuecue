//! INI decoding: Go's `ini.Decoder`.

use std::collections::HashMap;

use cuecue_syntax::{FileId, Span};

use super::{
    BareKeys, Config, Continuations, DuplicateSections, Duplicates, continues, is_comment,
    json_number,
};
use crate::data::{Builder, Data, Kind, NodeId};
use crate::error::{Error, Location};

fn indent_of(text: &str) -> usize {
    text.len() - text.trim_start().len()
}

fn span(at: usize) -> Span {
    let o = u32::try_from(at).unwrap_or(u32::MAX);
    Span::new(o, o)
}

/// A decoded value, before it is built into [`Data`].
enum Val {
    Scalar(Kind<'static>, Span),
    List(Vec<Val>, Span),
    Section(usize),
}

impl Val {
    fn span(&self) -> Span {
        match self {
            Val::Scalar(_, s) | Val::List(_, s) => *s,
            Val::Section(_) => Span::new(0, 0),
        }
    }
}

#[derive(Default)]
struct Section {
    fields: Vec<(String, Span, Val)>,
    props: HashMap<String, usize>,
    children: HashMap<String, usize>,
    headed: bool,
}

struct Line<'s> {
    text: &'s str,
    offset: usize,
}

struct Prop {
    sec: usize,
    key: String,
    key_pos: usize,
    value_pos: usize,
    indent: usize,
    bare: bool,
    parts: Vec<String>,
    prev: u8,
    open: u8,
}

struct Dec<'s> {
    cfg: Config,
    file: FileId,
    lines: Vec<Line<'s>>,
    sep: &'static str,
    secs: Vec<Section>,
}

/// Decodes INI text under the flavor `cfg`.
///
/// # Errors
///
/// Lines the flavor rejects, with the position of the offending line, as `cue` reports them.
pub fn decode<'a>(src: &'a str, file: FileId, cfg: &Config) -> Result<Data<'a>, Error> {
    let bom = src.len() - crate::strip_bom(src).len();
    let cfg = cfg.with_defaults();
    let sep = match cfg.continuations {
        Continuations::BackslashSpace => " ",
        Continuations::Indented => "\n",
        _ => "",
    };
    let mut offset = bom;
    let lines = crate::strip_bom(src)
        .split('\n')
        .map(|t| {
            let l = Line {
                text: t.strip_suffix('\r').unwrap_or(t),
                offset,
            };
            offset += t.len() + 1;
            l
        })
        .collect();
    let mut d = Dec {
        cfg,
        file,
        lines,
        sep,
        secs: vec![Section::default()],
    };
    d.run()?;
    let mut b = Builder::new(file);
    let root = d.build(&mut b, 0, Span::new(0, 0));
    b.document(root);
    Ok(b.finish())
}

impl Dec<'_> {
    fn err(&self, at: usize, msg: String) -> Error {
        Error {
            file: self.file,
            span: Some(span(at)),
            message: msg,
            location: Location::Span,
            context: None,
        }
    }

    fn run(&mut self) -> Result<(), Error> {
        let mut cur = 0;
        let mut i = 0;
        while i < self.lines.len() {
            let Line { text, offset } = self.lines[i];
            let trimmed = text.trim();
            let indent = indent_of(text);
            if trimmed.is_empty() || is_comment(trimmed) {
                i += 1;
                continue;
            }
            if trimmed.starts_with('[') {
                cur = self.open_section(trimmed, offset)?;
                i += 1;
                continue;
            }
            let Some((key, value, value_idx, bare)) = self.parse_key_value(&text[indent..]) else {
                return Err(self.err(offset, format!("invalid line: {trimmed}")));
            };
            let mut p = Prop {
                sec: cur,
                key: self.cfg.key_name(&key),
                key_pos: offset,
                value_pos: offset + indent + value_idx,
                indent,
                bare,
                parts: Vec::new(),
                prev: 0,
                open: 0,
            };
            let continued = self.add_fragment(&mut p, value, i);
            i = if self.cfg.continuations == Continuations::Indented {
                self.join_indented(&mut p, i)
            } else {
                self.join_continuations(&mut p, continued, i)
            };
            self.add_property(p)?;
            i += 1;
        }
        Ok(())
    }

    fn parse_key_value<'t>(&self, text: &'t str) -> Option<(String, &'t str, usize, bool)> {
        let mut i = text.find(|c| self.cfg.delimiters.contains(c));
        let mut key_end = i.unwrap_or(text.len());
        if let Some(c) = self.cfg.key_comment(&text.as_bytes()[..key_end]) {
            i = None;
            key_end = c;
        }
        let key = text[..key_end].trim();
        let Some(i) = i else {
            return match self.cfg.bare_keys {
                BareKeys::Null | BareKeys::True => Some((key.to_owned(), "", key.len(), true)),
                BareKeys::Error => None,
            };
        };
        if key.is_empty() {
            return None;
        }
        let value = text[i + 1..].trim_start_matches([' ', '\t']);
        Some((key.to_owned(), value, text.len() - value.len(), false))
    }

    fn add_fragment(&self, p: &mut Prop, text: &str, line: usize) -> bool {
        let mut text = text.to_owned();
        if self.cfg.inline_comments() {
            let prev = if p.parts.is_empty() || self.sep.is_empty() {
                p.prev
            } else {
                self.sep.as_bytes()[self.sep.len() - 1]
            };
            let t = text.clone();
            let (start, open) = self
                .cfg
                .comment_start(t.as_bytes(), prev, p.open, &mut |q| {
                    self.closes_later(p, &t, line, q)
                });
            p.open = open;
            if let Some(s) = start {
                t[..s].trim_end_matches([' ', '\t']).clone_into(&mut text);
            }
        }
        let mut continued = false;
        if self.cfg.backslash_joins() && continues(text.as_bytes()) {
            text.pop();
            continued = true;
        }
        if let Some(&c) = text.as_bytes().last() {
            p.prev = c;
        }
        p.parts.push(text);
        continued
    }

    fn value(&self, p: &mut Prop) -> String {
        match self.cfg.continuations {
            Continuations::Indented => {
                let parts: Vec<&str> = p.parts.iter().map(|s| s.trim()).collect();
                parts.join(self.sep).trim_end().to_owned()
            }
            Continuations::Backslash => {
                if let Some(last) = p.parts.last_mut() {
                    let n = last.trim_end().len();
                    last.truncate(n);
                }
                p.parts.join(self.sep).trim_start().to_owned()
            }
            _ => p.parts.join(self.sep).trim().to_owned(),
        }
    }

    fn join_indented(&self, p: &mut Prop, mut i: usize) -> usize {
        while let Some(next) = self.next_indented(p, i) {
            i += 1;
            while i < next {
                if self.lines[i].text.trim().is_empty() {
                    p.parts.push(String::new());
                }
                i += 1;
            }
            self.add_fragment(p, self.lines[i].text, i);
            p.bare = false;
        }
        i
    }

    fn next_indented(&self, p: &Prop, i: usize) -> Option<usize> {
        for (next, l) in self.lines.iter().enumerate().skip(i + 1) {
            let text = l.text;
            let trimmed = text.trim();
            if trimmed.is_empty() || is_comment(trimmed) {
                continue;
            }
            if indent_of(text) <= p.indent {
                break;
            }
            return Some(next);
        }
        None
    }

    fn join_continuations(&self, p: &mut Prop, mut continued: bool, mut i: usize) -> usize {
        while continued {
            let Some(next) = self.next_backslashed(i) else {
                p.parts.push(String::new());
                break;
            };
            i = next;
            continued = self.add_fragment(p, self.lines[i].text, i);
        }
        i
    }

    fn next_backslashed(&self, i: usize) -> Option<usize> {
        for next in i + 1..self.lines.len() {
            let trimmed = self.lines[next].text.trim();
            if trimmed.is_empty() {
                return None;
            }
            if self.cfg.continuations != Continuations::BackslashSpace || !is_comment(trimmed) {
                return Some(next);
            }
        }
        None
    }

    fn closes_later(&self, p: &Prop, text: &str, mut i: usize, quote: u8) -> bool {
        match self.cfg.continuations {
            Continuations::Indented => {
                let mut next = self.next_indented(p, i);
                while let Some(n) = next {
                    if self
                        .cfg
                        .closing_quote(self.lines[n].text.as_bytes(), 0, quote)
                        .is_some()
                    {
                        return true;
                    }
                    next = self.next_indented(p, n);
                }
            }
            Continuations::Backslash | Continuations::BackslashSpace => {
                let mut text = text;
                while continues(text.as_bytes()) {
                    let Some(n) = self.next_backslashed(i) else {
                        return false;
                    };
                    i = n;
                    text = self.lines[i].text;
                    if self.cfg.closing_quote(text.as_bytes(), 0, quote).is_some() {
                        return true;
                    }
                }
            }
            Continuations::None => {}
        }
        false
    }

    fn add_property(&mut self, mut p: Prop) -> Result<(), Error> {
        let v = self.decode_value(&mut p)?;
        let name = self.cfg.fold(&p.key);
        let sec = &mut self.secs[p.sec];
        if sec.children.contains_key(&name) {
            return Err(self.err(
                p.key_pos,
                format!("property {} conflicts with section of the same name", p.key),
            ));
        }
        if let Some(&f) = sec.props.get(&name) {
            let field = &mut sec.fields[f].2;
            match self.cfg.duplicate_keys {
                Duplicates::List => {
                    if let Val::List(xs, _) = field {
                        xs.push(v);
                    } else {
                        let sp = field.span();
                        let first = std::mem::replace(field, Val::List(Vec::new(), sp));
                        *field = Val::List(vec![first, v], sp);
                    }
                }
                Duplicates::First => {}
                Duplicates::Last => *field = v,
                Duplicates::Error => {
                    return Err(self.err(p.key_pos, format!("duplicate key: {}", p.key)));
                }
            }
            return Ok(());
        }
        sec.props.insert(name, sec.fields.len());
        sec.fields.push((p.key, span(p.key_pos), v));
        Ok(())
    }

    fn decode_value(&self, p: &mut Prop) -> Result<Val, Error> {
        let sp = span(p.value_pos);
        if p.bare {
            let k = if self.cfg.bare_keys == BareKeys::True {
                Kind::Bool(true)
            } else {
                Kind::Null
            };
            return Ok(Val::Scalar(k, sp));
        }
        let raw = self.value(p);
        let (value, quoted) = self
            .cfg
            .apply_quotes(&raw)
            .map_err(|e| self.err(p.value_pos, e))?;
        if !self.cfg.typed || quoted {
            return Ok(Val::Scalar(Kind::String(value.into()), sp));
        }
        if let Some(b) = self.cfg.parse_bool(&value) {
            return Ok(Val::Scalar(Kind::Bool(b), sp));
        }
        if let Some((text, is_int)) = json_number(&value) {
            let text = text.to_owned().into();
            return Ok(Val::Scalar(
                if is_int {
                    Kind::Int(text)
                } else {
                    Kind::Float(text)
                },
                sp,
            ));
        }
        Ok(Val::Scalar(Kind::String(value.into()), sp))
    }

    fn section_close(&self, t: &str) -> Option<usize> {
        if self.cfg.trailing_header_text {
            return t.rfind(']');
        }
        if !self.cfg.quoted_subsections {
            return t.find(']');
        }
        let b = t.as_bytes();
        let mut quoted = false;
        let mut i = 1;
        while i < b.len() {
            match b[i] {
                b'\\' if quoted => i += 1,
                b'"' => quoted = !quoted,
                b']' if !quoted => return Some(i),
                _ => {}
            }
            i += 1;
        }
        None
    }

    fn open_section(&mut self, trimmed: &str, pos: usize) -> Result<usize, Error> {
        let Some(close) = self.section_close(trimmed) else {
            return Err(self.err(pos, "missing closing bracket for section header".into()));
        };
        let rest = trimmed[close + 1..].trim();
        if !rest.is_empty()
            && !self.cfg.trailing_header_text
            && (!self.cfg.inline_comments() || !is_comment(rest))
        {
            return Err(self.err(pos, format!("unexpected text after section header: {rest}")));
        }
        let name = trimmed[1..close].trim();
        if name.is_empty() {
            return Err(self.err(pos, "empty section name".into()));
        }
        let (parts, quoted) = self.section_path(name, pos)?;
        self.nested_section(&parts, quoted, pos)
    }

    fn section_path(&self, name: &str, pos: usize) -> Result<(Vec<String>, bool), Error> {
        let (mut base, mut sub, mut quoted) = (name, None, false);
        if self.cfg.quoted_subsections
            && let Some(i) = name.find('"')
        {
            sub = Some(subsection(&name[i..]).map_err(|e| self.err(pos, format!("{e}: {name}")))?);
            base = name[..i].trim();
            quoted = true;
        }
        let mut parts: Vec<String> = if self.cfg.dotted_sections {
            base.split('.').map(str::to_owned).collect()
        } else {
            vec![base.to_owned()]
        };
        for p in &mut parts {
            if p.is_empty() {
                return Err(self.err(pos, "empty section name".into()));
            }
            *p = self.cfg.section_name(p);
        }
        parts.extend(sub);
        Ok((parts, quoted))
    }

    fn nested_section(
        &mut self,
        parts: &[String],
        quoted: bool,
        pos: usize,
    ) -> Result<usize, Error> {
        let mut cur = 0;
        for (i, part) in parts.iter().enumerate() {
            let name = self.cfg.section_key(part, quoted && i == parts.len() - 1);
            if let Some(&c) = self.secs[cur].children.get(&name) {
                cur = c;
                continue;
            }
            if self.secs[cur].props.contains_key(&name) {
                return Err(self.err(
                    pos,
                    format!("section {part} conflicts with property of the same name"),
                ));
            }
            let child = self.secs.len();
            self.secs.push(Section::default());
            let s = &mut self.secs[cur];
            s.fields
                .push((part.clone(), span(pos), Val::Section(child)));
            s.children.insert(name, child);
            cur = child;
        }
        if self.secs[cur].headed {
            match self.cfg.duplicate_sections {
                DuplicateSections::Error => {
                    return Err(self.err(pos, format!("duplicate section: {}", parts.join("."))));
                }
                DuplicateSections::First => {
                    self.secs.push(Section::default());
                    return Ok(self.secs.len() - 1);
                }
                DuplicateSections::Merge => {}
            }
        }
        self.secs[cur].headed = true;
        Ok(cur)
    }

    fn build(&mut self, b: &mut Builder<'_>, sec: usize, sp: Span) -> NodeId {
        let fields = std::mem::take(&mut self.secs[sec].fields);
        let mut ids = Vec::with_capacity(fields.len() * 2);
        for (k, ksp, v) in fields {
            ids.push(b.string(k, ksp));
            ids.push(self.build_val(b, v, ksp));
        }
        b.map(&ids, sp)
    }

    fn build_val(&mut self, b: &mut Builder<'_>, v: Val, at: Span) -> NodeId {
        match v {
            Val::Scalar(k, sp) => b.scalar(k, sp),
            Val::List(xs, sp) => {
                let ids: Vec<NodeId> = xs.into_iter().map(|x| self.build_val(b, x, sp)).collect();
                b.list(&ids, sp)
            }
            Val::Section(s) => self.build(b, s, at),
        }
    }
}

fn subsection(s: &str) -> Result<String, &'static str> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'\\' => {
                i += 1;
                if let Some(&c) = b.get(i) {
                    out.push(c);
                }
            }
            b'"' => {
                if i != b.len() - 1 {
                    return Err("text after subsection name");
                }
                return Ok(String::from_utf8_lossy(&out).into_owned());
            }
            c => out.push(c),
        }
        i += 1;
    }
    Err("missing closing quote in subsection name")
}
