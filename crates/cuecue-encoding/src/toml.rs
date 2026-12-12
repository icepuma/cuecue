//! TOML, as `cue` reads and writes it.
//!
//! Decoding ports go-toml v2's `unstable` parser and CUE's `encoding/toml` decoder: dotted
//! keys and table headers become nested maps (repeated prefixes are separate entries, which
//! CUE unifies), arrays of tables become lists, datetimes become [`Kind::DateTime`] (CUE checks
//! them with `time.Format`), and numbers stay text for CUE to judge, `inf` and `nan` included.
//! Redeclarations are rejected with CUE's messages. Encoding follows go-toml's encoder.

mod encode;
mod number;
mod parser;

use std::borrow::Cow;

use cuecue_syntax::{FileId, Span};

use crate::data::{Builder, Data, Kind, NodeId};
use crate::error::Error;
use crate::fxhash::FxHashMap;
use crate::json::scanner::go_quote;
use parser::{Expr, Key, PVal, Parser};

/// Encodes a map exactly as `cue export --out toml` (and CUE's `toml.Marshal`) does.
///
/// # Errors
///
/// go-toml's: a root that is not a map, or a null inside a list.
pub fn encode(node: crate::NodeRef<'_, '_>) -> Result<String, Error> {
    encode::encode(node)
}

/// Decodes a TOML document into a single map document.
///
/// # Errors
///
/// go-toml's syntax errors and CUE's redeclaration errors, at the offset `cue` reports.
pub fn decode(src: &str, file: FileId) -> Result<Data<'_>, Error> {
    let src = crate::strip_bom(src);
    let mut d = Decoder {
        file,
        nodes: vec![TNode {
            kind: TKind::Map(Vec::new()),
            span: Span::new(0, u32::try_from(src.len()).unwrap_or(u32::MAX)),
        }],
        seen: FxHashMap::default(),
        arrays: Vec::new(),
        current_key: String::new(),
        current_table: None,
    };
    let mut p = Parser::new(src);
    loop {
        match p.next_expression() {
            Ok(Some(e)) => d.expression(e, &mut p.vals)?,
            Ok(None) => break,
            Err((at, msg)) => return Err(Error::at(file, at, msg)),
        }
    }
    Ok(d.finish())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyKind {
    ImplicitTable,
    Declared,
    TableArray,
}

enum TKind<'a> {
    Scalar(Kind<'a>),
    Map(Vec<(Cow<'a, str>, Span, usize)>),
    List(Vec<usize>),
}

struct TNode<'a> {
    kind: TKind<'a>,
    span: Span,
}

enum Task<'a> {
    Field {
        map: usize,
        rkey: String,
        keys: Vec<Key<'a>>,
        v: usize,
    },
    Value {
        v: usize,
        rkey: String,
        slot: usize,
    },
}

struct OpenArray {
    /// Without element indices: `foo.bar`.
    rkey: String,
    /// With the element indices of enclosing arrays: `foo.3.bar`.
    seen_key: String,
    level: usize,
    list: usize,
    last_table: usize,
}

struct Decoder<'a> {
    file: FileId,
    /// Node 0 is the top-level map.
    nodes: Vec<TNode<'a>>,
    seen: FxHashMap<String, KeyKind>,
    arrays: Vec<OpenArray>,
    current_key: String,
    current_table: Option<usize>,
}

/// CUE's `quoteLabelIfNeeded`.
fn label(name: &str) -> Cow<'_, str> {
    let ident = !name.is_empty()
        && !name.starts_with(['#', '_'])
        && !name.starts_with(|c: char| c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric()))
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$');
    if ident {
        Cow::Borrowed(name)
    } else {
        Cow::Owned(go_quote(name))
    }
}

fn append_key(rkey: &str, name: &str) -> String {
    if rkey.is_empty() {
        label(name).into_owned()
    } else {
        format!("{rkey}.{}", label(name))
    }
}

fn root_key(keys: &[Key<'_>]) -> String {
    keys.iter()
        .fold(String::new(), |k, e| append_key(&k, &e.name))
}

impl OpenArray {
    fn last_elem_key(&self, nodes: &[TNode<'_>]) -> String {
        let n = match &nodes[self.list].kind {
            TKind::List(l) => l.len(),
            _ => 0,
        };
        format!("{}.{}", self.seen_key, n.saturating_sub(1))
    }
}

impl<'a> Decoder<'a> {
    fn err(&self, key: &Key<'_>, msg: String) -> Error {
        Error::at(self.file, key.span.start as usize, msg)
    }

    fn push(&mut self, kind: TKind<'a>, span: Span) -> usize {
        self.nodes.push(TNode { kind, span });
        self.nodes.len() - 1
    }

    fn add_field(&mut self, map: usize, key: &Key<'a>, value: usize) {
        if let TKind::Map(m) = &mut self.nodes[map].kind {
            m.push((key.name.clone(), key.span, value));
        }
    }

    /// CUE's `inlineFields`: `a.b.c` around `leaf` as `a: {b: {c: leaf}}`, added to `map`.
    fn inline_fields(&mut self, map: usize, keys: &[Key<'a>], leaf: usize) {
        let mut value = leaf;
        let span = self.nodes[leaf].span;
        for k in keys[1..].iter().rev() {
            value = self.push(TKind::Map(vec![(k.name.clone(), k.span, value)]), span);
        }
        self.add_field(map, &keys[0], value);
    }

    fn declare_key(&mut self, mut rkey: String, keys: &[Key<'_>]) -> String {
        for (i, k) in keys.iter().enumerate() {
            rkey = append_key(&rkey, &k.name);
            if i + 1 < keys.len() {
                self.seen
                    .entry(rkey.clone())
                    .or_insert(KeyKind::ImplicitTable);
            }
        }
        rkey
    }

    fn header_key(&mut self, array: Option<usize>, keys: &[Key<'_>]) -> String {
        match array {
            None => self.declare_key(String::new(), keys),
            Some(a) => {
                let base = self.arrays[a].last_elem_key(&self.nodes);
                let level = self.arrays[a].level;
                self.declare_key(base, &keys[level..])
            }
        }
    }

    /// CUE's `findArrayPrefix`.
    fn find_array_prefix(&mut self, rkey: &str) -> Option<usize> {
        if self.arrays.iter().any(|a| a.rkey == rkey) {
            let nested = format!("{rkey}.");
            self.arrays.retain(|a| !a.rkey.starts_with(&nested));
            return self.arrays.iter().position(|a| a.rkey == rkey);
        }
        let mut best: Option<usize> = None;
        for (i, a) in self.arrays.iter().enumerate() {
            if rkey.starts_with(&format!("{}.", a.rkey))
                && best.is_none_or(|b| a.level > self.arrays[b].level)
            {
                best = Some(i);
            }
        }
        best
    }

    fn expression(&mut self, e: Expr<'a>, vals: &mut [Option<PVal<'a>>]) -> Result<(), Error> {
        match e {
            Expr::KeyVal(keys, v) => {
                let rkey = self.current_key.clone();
                let map = self.current_table.unwrap_or(0);
                self.run(vals, vec![Task::Field { map, rkey, keys, v }])
            }
            Expr::Table(keys) => {
                let key = root_key(&keys);
                let array = self.find_array_prefix(&key);
                if array.is_some_and(|a| self.arrays[a].rkey == key) {
                    return Err(self.err(
                        &keys[0],
                        format!("cannot redeclare table array {} as a table", go_quote(&key)),
                    ));
                }
                let seen_key = self.header_key(array, &keys);
                if self.seen.get(&seen_key) == Some(&KeyKind::Declared) {
                    return Err(self.err(&keys[0], format!("duplicate key: {key}")));
                }
                self.seen.insert(seen_key.clone(), KeyKind::Declared);
                let span = keys[0].span;
                let table = self.push(TKind::Map(Vec::new()), span);
                match array {
                    Some(a) => {
                        let (level, parent) = (self.arrays[a].level, self.arrays[a].last_table);
                        self.inline_fields(parent, &keys[level..], table);
                    }
                    None => self.inline_fields(0, &keys, table),
                }
                self.current_table = Some(table);
                self.current_key = seen_key;
                Ok(())
            }
            Expr::ArrayTable(keys) => {
                let key = root_key(&keys);
                let span = keys[0].span;
                let table = self.push(TKind::Map(Vec::new()), span);
                self.current_table = Some(table);
                let array = self.find_array_prefix(&key);
                if let Some(a) = array.filter(|&a| self.arrays[a].level == keys.len()) {
                    let list = self.arrays[a].list;
                    if let TKind::List(l) = &mut self.nodes[list].kind {
                        l.push(table);
                    }
                    self.arrays[a].last_table = table;
                    self.current_key = self.arrays[a].last_elem_key(&self.nodes);
                    return Ok(());
                }
                let seen_key = self.header_key(array, &keys);
                if self.seen.contains_key(&seen_key) {
                    return Err(self.err(
                        &keys[0],
                        format!("cannot redeclare key {} as a table array", go_quote(&key)),
                    ));
                }
                self.seen.insert(seen_key.clone(), KeyKind::TableArray);
                let list = self.push(TKind::List(vec![table]), span);
                match array {
                    Some(a) => {
                        let (level, parent) = (self.arrays[a].level, self.arrays[a].last_table);
                        self.inline_fields(parent, &keys[level..], list);
                    }
                    None => self.inline_fields(0, &keys, list),
                }
                self.current_key = format!("{seen_key}.0");
                self.arrays.push(OpenArray {
                    rkey: key,
                    seen_key,
                    level: keys.len(),
                    list,
                    last_table: table,
                });
                Ok(())
            }
        }
    }

    /// CUE's `decodeField` and value decoding, with an explicit stack in the same order.
    fn run(
        &mut self,
        vals: &mut [Option<PVal<'a>>],
        mut stack: Vec<Task<'a>>,
    ) -> Result<(), Error> {
        while let Some(t) = stack.pop() {
            match t {
                Task::Field { map, rkey, keys, v } => {
                    let rkey = self.declare_key(rkey, &keys);
                    match self.seen.get(&rkey) {
                        Some(KeyKind::TableArray) => {
                            return Err(self.err(
                                &keys[0],
                                format!(
                                    "cannot redeclare table array {} as a table",
                                    go_quote(&rkey)
                                ),
                            ));
                        }
                        Some(KeyKind::Declared) => {
                            return Err(self.err(&keys[0], format!("duplicate key: {rkey}")));
                        }
                        _ => {}
                    }
                    self.seen.insert(rkey.clone(), KeyKind::Declared);
                    let span = match &vals[v] {
                        Some(PVal::Scalar(_, s) | PVal::Array(_, s) | PVal::Inline(_, s)) => *s,
                        None => Span::new(0, 0),
                    };
                    let slot = self.push(TKind::Scalar(Kind::Null), span);
                    self.inline_fields(map, &keys, slot);
                    stack.push(Task::Value { v, rkey, slot });
                }
                Task::Value { v, rkey, slot } => match vals[v].take() {
                    Some(PVal::Scalar(k, _)) => self.nodes[slot].kind = TKind::Scalar(k),
                    Some(PVal::Array(items, span)) => {
                        // Each element at its own position, as Go's `nodePos`.
                        let ids: Vec<usize> = items
                            .iter()
                            .map(|&v| {
                                let at = match &vals[v] {
                                    Some(
                                        PVal::Scalar(_, s) | PVal::Array(_, s) | PVal::Inline(_, s),
                                    ) => *s,
                                    None => span,
                                };
                                self.push(TKind::Scalar(Kind::Null), at)
                            })
                            .collect();
                        for (i, (&v, &slot)) in items.iter().zip(&ids).enumerate().rev() {
                            stack.push(Task::Value {
                                v,
                                rkey: format!("{rkey}.{i}"),
                                slot,
                            });
                        }
                        self.nodes[slot].kind = TKind::List(ids);
                    }
                    Some(PVal::Inline(kvs, _)) => {
                        self.nodes[slot].kind = TKind::Map(Vec::new());
                        for (keys, v) in kvs.into_iter().rev() {
                            stack.push(Task::Field {
                                map: slot,
                                rkey: rkey.clone(),
                                keys,
                                v,
                            });
                        }
                    }
                    None => {}
                },
            }
        }
        Ok(())
    }

    /// Builds the [`Data`] bottom-up without recursion.
    fn finish(self) -> Data<'a> {
        let mut b = Builder::new(self.file);
        let mut nodes: Vec<Option<TNode<'a>>> = self.nodes.into_iter().map(Some).collect();
        let mut built: Vec<Option<NodeId>> = vec![None; nodes.len()];
        let mut stack = vec![(0usize, false)];
        let mut ids = Vec::new();
        while let Some((i, expanded)) = stack.pop() {
            if !expanded {
                match nodes[i].as_ref().map(|n| &n.kind) {
                    Some(TKind::Map(m)) if !m.is_empty() => {
                        stack.push((i, true));
                        stack.extend(m.iter().map(|f| (f.2, false)));
                        continue;
                    }
                    Some(TKind::List(l)) if !l.is_empty() => {
                        stack.push((i, true));
                        stack.extend(l.iter().map(|&c| (c, false)));
                        continue;
                    }
                    _ => {}
                }
            }
            let Some(n) = nodes[i].take() else { continue };
            let child = |c: usize| built[c].unwrap_or(NodeId(0));
            let id = match n.kind {
                TKind::Scalar(k) => b.scalar(k, n.span),
                TKind::List(l) => {
                    ids.clear();
                    ids.extend(l.iter().map(|&c| child(c)));
                    b.list(&ids, n.span)
                }
                TKind::Map(m) => {
                    ids.clear();
                    for (name, span, v) in m {
                        let k = b.string(name, span);
                        ids.push(k);
                        ids.push(child(v));
                    }
                    b.map(&ids, n.span)
                }
            };
            built[i] = Some(id);
        }
        b.document(built[0].unwrap_or(NodeId(0)));
        b.finish()
    }
}
