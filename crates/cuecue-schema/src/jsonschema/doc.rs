//! Read access to the input document, with what Go reads from a `cue.Value` of the decoded
//! JSON/YAML: kinds, fields in order, paths, positions and the literal syntax of scalars.

use std::collections::HashMap;

use cuecue_encoding::{Data, FileId, Kind, NodeId, NodeRef};
use cuecue_format::RelPos;

use super::Diagnostic;
use crate::lit::{self, Form, label_needs_quoting};
use crate::path::{CuePath, Selector};

/// The encoding of a schema file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Format {
    Json,
    Yaml,
}

impl Format {
    /// YAML for `.yaml`/`.yml` file names, JSON otherwise.
    pub fn from_name(name: &str) -> Format {
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        if ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml") {
            Format::Yaml
        } else {
            Format::Json
        }
    }

    pub(crate) fn decode(
        self,
        src: &str,
        file: FileId,
    ) -> Result<Data<'_>, cuecue_encoding::Error> {
        match self {
            Format::Json => cuecue_encoding::json::decode(src, file),
            Format::Yaml => cuecue_encoding::yaml::decode(src, file),
        }
    }
}

/// Value kinds as Go's `cue.Kind` bits.
pub(crate) type Kinds = u16;
pub(crate) const NULL: Kinds = 1;
pub(crate) const BOOL: Kinds = 2;
pub(crate) const INT: Kinds = 4;
pub(crate) const FLOAT: Kinds = 8;
pub(crate) const STRING: Kinds = 16;
pub(crate) const LIST: Kinds = 128;
pub(crate) const STRUCT: Kinds = 256;
pub(crate) const NUMBER: Kinds = INT | FLOAT;

/// Go's `cue.Kind.String` for the kinds of concrete values.
pub(crate) fn kind_name(k: Kinds) -> &'static str {
    match k {
        NULL => "null",
        BOOL => "bool",
        INT => "int",
        FLOAT => "float",
        STRING => "string",
        LIST => "list",
        STRUCT => "struct",
        NUMBER => "number",
        _ => "_|_",
    }
}

/// A value of the input document.
pub(crate) type V = NodeId;

#[derive(Clone, Copy, Debug)]
struct Parent {
    of: V,
    /// The key node, for a map member.
    key: Option<V>,
    index: usize,
}

/// The input document: data, source text and a parent table for paths and positions.
#[derive(Debug)]
pub(crate) struct Doc<'d, 'a> {
    pub(crate) data: &'d Data<'a>,
    name: &'d str,
    src: &'d str,
    format: Format,
    root: V,
    parents: HashMap<V, Parent>,
}

impl<'d, 'a> Doc<'d, 'a> {
    /// The value `root` of `data` (a document, or a value in one) and what is below it.
    pub(crate) fn new(
        data: &'d Data<'a>,
        root: V,
        name: &'d str,
        src: &'d str,
        format: Format,
    ) -> Self {
        let mut doc = Doc {
            data,
            name,
            src,
            format,
            root,
            parents: HashMap::new(),
        };
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            let r = data.node(n);
            for (index, item) in r.items().enumerate() {
                doc.parents.insert(
                    item.id(),
                    Parent {
                        of: n,
                        key: None,
                        index,
                    },
                );
                stack.push(item.id());
            }
            for (index, (k, v)) in r.entries().enumerate() {
                doc.parents.entry(v.id()).or_insert(Parent {
                    of: n,
                    key: Some(k.id()),
                    index,
                });
                stack.push(v.id());
            }
        }
        doc
    }

    pub(crate) fn root(&self) -> V {
        self.root
    }

    fn r(&self, v: V) -> NodeRef<'d, 'a> {
        self.data.node(v)
    }

    pub(crate) fn kind(&self, v: V) -> Kinds {
        match self.r(v).kind() {
            Kind::Null | Kind::Empty => NULL,
            Kind::Bool(_) => BOOL,
            Kind::Int(_) => INT,
            Kind::Float(_) => FLOAT,
            Kind::List(_) => LIST,
            Kind::Map(_) => STRUCT,
            _ => STRING,
        }
    }

    pub(crate) fn as_str(&self, v: V) -> Option<&'d str> {
        self.r(v).as_str()
    }

    pub(crate) fn as_bool(&self, v: V) -> Option<bool> {
        match self.r(v).kind() {
            Kind::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The number literal text of an int or float.
    pub(crate) fn num_text(&self, v: V) -> Option<&'d str> {
        match self.r(v).kind() {
            Kind::Int(s) | Kind::Float(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn as_f64(&self, v: V) -> Option<f64> {
        let t = self.num_text(v)?.replace('_', "");
        if let Some(i) = parse_int(&t) {
            #[allow(clippy::cast_precision_loss)]
            return Some(i as f64);
        }
        t.parse().ok()
    }

    /// Go's `uint64Value`: an unsigned integer, also from a float with no fraction.
    pub(crate) fn as_u64(&self, v: V) -> Result<u64, ()> {
        let t = self.num_text(v).ok_or(())?.replace('_', "");
        if let Some(i) = parse_int(&t) {
            return u64::try_from(i).map_err(|_| ());
        }
        let f: f64 = t.parse().map_err(|_| ())?;
        #[allow(clippy::cast_precision_loss)]
        if f.fract() != 0.0 || f < 0.0 || f > u64::MAX as f64 {
            return Err(());
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok(f as u64)
    }

    /// The members of a map, in order, without duplicate keys.
    pub(crate) fn fields(&self, v: V) -> Vec<(&'d str, V)> {
        let mut out: Vec<(&'d str, V)> = Vec::new();
        for (k, val) in self.r(v).entries() {
            let k = k.as_str().unwrap_or("");
            if !out.iter().any(|(x, _)| *x == k) {
                out.push((k, val.id()));
            }
        }
        out
    }

    pub(crate) fn items(&self, v: V) -> Vec<V> {
        self.r(v).items().map(NodeRef::id).collect()
    }

    pub(crate) fn lookup(&self, v: V, key: &str) -> Option<V> {
        self.r(v)
            .entries()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v.id())
    }

    /// The path of `v` from the document root (Go's `Value.Path`).
    pub(crate) fn path(&self, mut v: V) -> CuePath {
        let mut sels = Vec::new();
        while let Some(p) = self.parents.get(&v) {
            sels.push(match p.key {
                Some(k) => Selector::Str(self.as_str(k).unwrap_or("").to_owned()),
                None => Selector::Index(p.index),
            });
            v = p.of;
        }
        sels.reverse();
        CuePath(sels)
    }

    /// The path of `v` relative to its ancestor `root` (Go's `relPath`).
    pub(crate) fn rel_path(&self, v: V, root: V) -> CuePath {
        let full = self.path(v);
        let n = self.path(root).0.len();
        CuePath(full.0.get(n..).unwrap_or_default().to_vec())
    }

    /// Go's `Value.Pos`: the label of a struct member (just past the opening quote of a JSON
    /// key that becomes an identifier), the value itself otherwise. The YAML root has only a
    /// file position.
    pub(crate) fn offset(&self, v: V) -> Option<u32> {
        match self.parents.get(&v) {
            Some(Parent { key: Some(k), .. }) => {
                let start = self.r(*k).span().start;
                let unquoted = self.format == Format::Json
                    && !label_needs_quoting(self.as_str(*k).unwrap_or(""));
                Some(start + u32::from(unquoted))
            }
            None if self.format == Format::Yaml => None,
            _ => Some(self.r(v).span().start),
        }
    }

    /// The layout hint of Go's `Value.Pos` for `v` (that of its label, for a struct member),
    /// as the JSON decoder (after `PatchExpr`, which drops hints in reflowed structs and
    /// lists) or the YAML decoder sets it.
    pub(crate) fn pos_rel(&self, v: V) -> RelPos {
        let Some(p) = self.parents.get(&v) else {
            return RelPos::None;
        };
        let tok = p.key.unwrap_or(v);
        let parent_block = self.format == Format::Yaml && !self.is_flow(p.of);
        if parent_block && p.key.is_some() {
            return RelPos::Newline;
        }
        if self.format == Format::Json && self.reflows(p.of) {
            return RelPos::None;
        }
        self.gap_rel(self.r(tok).span().start)
    }

    /// The hint the scanner gives a token at `off` from the whitespace before it.
    fn gap_rel(&self, off: u32) -> RelPos {
        let before = self.src.get(..off as usize).unwrap_or("");
        let ws = &before[before.trim_end().len()..];
        match ws.matches('\n').count() {
            0 if ws.is_empty() => RelPos::NoSpace,
            0 => RelPos::Blank,
            1 => RelPos::Newline,
            _ => RelPos::NewSection,
        }
    }

    /// Whether a YAML collection is in flow style (`{...}`, `[...]`).
    fn is_flow(&self, v: V) -> bool {
        let start = self.r(v).span().start as usize;
        matches!(self.src.as_bytes().get(start), Some(b'{' | b'['))
    }

    /// Go's `PatchExpr` reflow: a JSON struct or list over 50 bytes, or one written without
    /// spaces, loses its layout.
    fn reflows(&self, v: V) -> bool {
        let span = self.r(v).span();
        if span.end - span.start > 50 {
            return true;
        }
        let spaced = |off: u32| self.gap_rel(off) > RelPos::NoSpace;
        let r = self.r(v);
        if r.items().next().is_some() {
            return !r.items().any(|i| spaced(i.span().start));
        }
        !r.entries()
            .any(|(k, val)| spaced(k.span().start) || spaced(val.span().start))
    }

    pub(crate) fn diag_at(&self, off: u32, message: String) -> Diagnostic {
        let lc = cuecue_encoding::line_col(self.src, cuecue_encoding::Span::new(off, off));
        Diagnostic {
            message,
            position: format!("{}:{}:{}", self.name, lc.line, lc.col),
            offset: Some(off),
            has_pos: true,
        }
    }

    /// A diagnostic at `v` (or without position).
    pub(crate) fn diag(&self, v: Option<V>, message: String) -> Diagnostic {
        let Some(v) = v else {
            return Diagnostic {
                message,
                position: String::new(),
                offset: None,
                has_pos: false,
            };
        };
        match self.offset(v) {
            Some(off) => self.diag_at(off, message),
            None => Diagnostic {
                message,
                position: self.name.to_owned(),
                offset: Some(0),
                has_pos: true,
            },
        }
    }

    /// The CUE syntax of a scalar as Go's `Value.Syntax` gives it for decoded data: numbers as
    /// written, strings requoted (multi-line when they have newlines; the printer re-indents).
    pub(crate) fn literal(&self, v: V) -> String {
        match self.r(v).kind() {
            Kind::Null | Kind::Empty => "null".into(),
            Kind::Bool(b) => b.to_string(),
            Kind::Int(s) | Kind::Float(s) => s.to_string(),
            Kind::Bytes(_) => "''".into(),
            _ => lit::quote_with(
                self.as_str(v).unwrap_or(""),
                Form {
                    optional_tabs: Some(1),
                    hashes: false,
                },
            ),
        }
    }

    /// Whether the value is an int, or a float with no fraction.
    pub(crate) fn is_integral(&self, v: V) -> bool {
        match self.r(v).kind() {
            Kind::Int(_) => true,
            Kind::Float(_) => self.as_f64(v).is_some_and(|f| f.fract() == 0.0),
            _ => false,
        }
    }

    /// The `n`th item of a list (Go's index lookup).
    pub(crate) fn item(&self, v: V, n: usize) -> Option<V> {
        self.r(v).items().nth(n).map(NodeRef::id)
    }
}

fn parse_int(t: &str) -> Option<i128> {
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let v = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i128::from_str_radix(h, 16).ok()?
    } else if let Some(o) = t.strip_prefix("0o") {
        i128::from_str_radix(o, 8).ok()?
    } else if let Some(b) = t.strip_prefix("0b") {
        i128::from_str_radix(b, 2).ok()?
    } else {
        t.parse::<i128>().ok()?
    };
    Some(if neg { -v } else { v })
}
