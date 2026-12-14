//! YAML, as `cue` reads and writes it.
//!
//! Decoding is a port of the `go.yaml.in/yaml/v3` scanner and parser (itself a port of libyaml)
//! followed by the rules of CUE's `internal/encoding/yaml` decoder: YAML 1.2 core schema tag
//! resolution with go-yaml's quirks (`yes`/`no` stay strings, `0777` is octal, integers beyond
//! 64 bits stay integers, `.inf`/`.nan` decode but are not CUE numbers), anchors and aliases
//! (anchors persist across the documents of a stream), merge keys `<<`, `!!binary`, and the same
//! error messages and line numbers.

mod comments;
mod encode;
mod parser;
mod resolve;
mod scanner;

use std::borrow::Cow;

use cuecue_syntax::{FileId, Span};

use crate::data::{Builder, Data, Kind, NodeId};
use crate::error::{Error, Location};
use crate::fxhash::FxHashMap;
use crate::json::scanner::go_quote;
pub use encode::goccy_tag;
use parser::{Ev, Event, EventComments, Parser};
pub use resolve::is_yaml_style_float;
use resolve::{BOOL, FLOAT, INT, MERGE, NULL, STR};
use scanner::{ScalarStyle, YamlError};

// The preview codec is a process-wide CUE experiment, including for
// encoding/yaml builtins and data files loaded outside the CLI.
/// Whether CUE selected the preview YAML codec for this process.
pub fn goccy() -> bool {
    std::env::var("CUE_EXPERIMENT").is_ok_and(|env| {
        cuecue_syntax::version::global_experiments(&env)
            .is_ok_and(|enabled| enabled.contains(&"yamlgoccy"))
    })
}

/// Encodes one document exactly as `cue export --out yaml` (and CUE's `yaml.Marshal`) does,
/// ending in a newline. Strings that YAML 1.1 readers would misread are double-quoted, strings
/// with newlines use literal style, bytes are `!!binary`. Use `indent_sequences: true` unless
/// emulating `yaml+indentSequences=false`.
pub fn encode(node: crate::NodeRef<'_, '_>, indent_sequences: bool) -> String {
    encode::encode(node, indent_sequences)
}

/// Encodes documents separated by `---`, like CUE's `yaml.MarshalStream`.
pub fn encode_stream<'d, 'a: 'd>(docs: impl IntoIterator<Item = crate::NodeRef<'d, 'a>>) -> String {
    let mut out = String::new();
    for (i, d) in docs.into_iter().enumerate() {
        if i > 0 {
            out.push_str("---\n");
        }
        out.push_str(&encode::encode(d, true));
    }
    out
}

/// The limit on nodes produced by alias expansion (CUE's `yamlbase.MaxAliasNodes`).
const MAX_ALIAS_NODES: usize = 50_000;

/// Decodes a YAML stream: one [`Data::documents`] entry per document. An input without
/// documents (empty, or only comments) yields a single [`Kind::Empty`] document, which `cue`
/// reads as `*null | _`.
///
/// # Errors
///
/// Syntax errors and values CUE cannot represent, located by line like `cue` reports them
/// ([`Location::FileLine`], or [`Location::FileName`] where go-yaml gives no line).
pub fn decode_stream(src: &str, file: FileId) -> Result<Data<'_>, Error> {
    decode_docs(src, file, false)
}

/// Decodes the documents of `src`; with `single`, a second document is an error, as in
/// CUE's `yaml.Unmarshal`, which decodes the next one to find out.
fn decode_docs(src: &str, file: FileId, single: bool) -> Result<Data<'_>, Error> {
    let src = crate::strip_bom(src);
    let mut c = Composer {
        p: Parser::new(src),
        src,
        legacy_line: (0, 0),
        nodes: Vec::new(),
        anchors: FxHashMap::default(),
        file,
        started: false,
        doc: EventComments::default(),
    };
    let mut x = Extractor {
        goccy: c.p.goccy(),
        b: Builder::new(file),
        file,
        alias_nodes: 0,
        extracting: Vec::new(),
        pending: Vec::new(),
        pending_section: false,
        last_line: None,
    };
    let mut any = false;
    loop {
        let root = match c.document() {
            Ok(Some(root)) => root,
            Ok(None) => break,
            Err(mut e) if single && any => {
                e.context = Some("expected a single YAML document");
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        if single && any {
            // Go: `fmt.Errorf("%s: expected a single YAML document", n2.Pos())`, once the
            // next document decoded.
            let id = x.extract(&c.nodes, root).map_err(|mut e| {
                e.context = Some("expected a single YAML document");
                e
            })?;
            let sp = x.b.get(id).span;
            let lc = crate::line_col(src, sp);
            let mut e = Error::at(file, sp.start as usize, "expected a single YAML document");
            e.span = Some(sp);
            e.location = Location::LineCol(lc.line, lc.col);
            return Err(e);
        }
        any = true;
        x.add_head(&c.doc.head, c.nodes[root].line);
        let id = x.extract(&c.nodes, root)?;
        let is_struct = matches!(x.b.get(id).kind, Kind::Map(_));
        x.add_comments(Some(id), &c.doc.line, &c.doc.foot, is_struct);
        x.b.document(id);
    }
    if !any {
        let id = x.b.scalar(Kind::Empty, Span::new(0, 0));
        x.b.document(id);
    }
    Ok(x.b.finish())
}

/// Decodes a single YAML document, like CUE's `yaml.Unmarshal`.
///
/// # Errors
///
/// As [`decode_stream`], and `expected a single YAML document` for streams.
pub fn decode(src: &str, file: FileId) -> Result<Data<'_>, Error> {
    decode_docs(src, file, true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum YKind {
    Scalar,
    Seq,
    Map,
    Alias,
}

/// A composed node, like go-yaml's `yaml.Node`.
#[derive(Debug)]
struct YNode<'a> {
    kind: YKind,
    /// The short tag: explicit, or the default/resolved one.
    tag: Cow<'a, str>,
    tagged: bool,
    style: ScalarStyle,
    /// Scalar value, or the alias name.
    value: Cow<'a, str>,
    /// 1-based, for error messages.
    line: usize,
    span: Span,
    children: Vec<usize>,
    alias: usize,
    /// A flow (`[...]`, `{...}`) collection.
    flow: bool,
    /// go-yaml's `HeadComment`, `LineComment` and `FootComment`, `#` included.
    head: String,
    line_comment: String,
    foot: String,
}

fn span(start: usize, end: usize) -> Span {
    Span::new(
        u32::try_from(start).unwrap_or(u32::MAX),
        u32::try_from(end).unwrap_or(u32::MAX),
    )
}

fn line_error(file: FileId, line: usize, sp: Span, message: String) -> Error {
    Error {
        file,
        span: Some(sp),
        message,
        location: match u32::try_from(line) {
            Ok(l) if l > 0 => Location::FileLine(l),
            _ => Location::FileName,
        },
        context: None,
    }
}

fn yaml_error(file: FileId, e: &YamlError) -> Error {
    // Keep the start of the offending token as well as the point where
    // parsing failed. Editors can still decode the preceding token prefix.
    let start = e.context_mark.unwrap_or(e.problem_mark).byte;
    line_error(
        file,
        e.line(),
        span(start, e.problem_mark.byte),
        e.problem.clone(),
    )
}

struct Composer<'a> {
    p: Parser<'a>,
    src: &'a str,
    /// Last line and its byte offset, for go-yaml's rune columns.
    legacy_line: (usize, usize),
    nodes: Vec<YNode<'a>>,
    anchors: FxHashMap<Cow<'a, str>, usize>,
    file: FileId,
    started: bool,
    /// The comments of the current document node.
    doc: EventComments,
}

impl<'a> Composer<'a> {
    fn next(&mut self) -> Result<Event<'a>, Error> {
        self.p.next().map_err(|e| yaml_error(self.file, &e))
    }

    fn unexpected(&self, at: scanner::Mark, got: &Ev<'a>, what: &str) -> Error {
        line_error(
            self.file,
            0,
            span(at.byte, at.byte),
            format!("expected {what} event but got {got:?}"),
        )
    }

    /// An alias node for `name`.
    fn alias(
        &mut self,
        name: Cow<'a, str>,
        anchor: Option<Cow<'a, str>>,
        start: scanner::Mark,
        end: scanner::Mark,
    ) -> Result<usize, Error> {
        if anchor.as_ref() == Some(&name) {
            return Err(line_error(
                self.file,
                start.line + 1,
                span(start.byte, end.byte),
                format!("anchor {} value contains itself", go_quote(&name)),
            ));
        }
        let Some(&target) = self.anchors.get(&name) else {
            // goccy completes syntax analysis before resolving aliases.
            // A malformed document therefore reports the syntax error first.
            if self.p.goccy() {
                while !matches!(self.next()?.ev, Ev::DocumentEnd | Ev::StreamEnd) {}
            }
            return Err(line_error(
                self.file,
                if self.p.goccy() { start.line + 1 } else { 0 },
                span(start.byte, end.byte),
                format!("unknown anchor '{name}' referenced"),
            ));
        };
        let id = self.push(
            YKind::Alias,
            Cow::Borrowed(""),
            false,
            ScalarStyle::Plain,
            name,
            anchor,
            start,
            end,
        );
        self.nodes[id].alias = target;
        Ok(id)
    }

    /// The preview parser groups reserved scalar tags with the scalar.
    /// Other secondary tags before the first block key apply to the map.
    fn goccy_tagged_scalar(&mut self, id: usize, parent: Option<usize>) -> Result<(), Error> {
        let (parents, nodes) = self.nodes.split_at_mut(id);
        let n = &mut nodes[0];
        let key = parent
            .map(|p| &parents[p])
            .filter(|p| p.kind == YKind::Map && p.children.len().is_multiple_of(2));
        let tag = n.tag.as_ref();
        if tag == "!<tag:yaml.org,2002:merge>" && n.value == "<<" && key.is_some() {
            // CUE normalizes a verbatim merge tag only on a merge key.
            n.tag = Cow::Borrowed(MERGE);
            return Ok(());
        }
        if !tag.starts_with("!!")
            || matches!(
                tag,
                STR | BOOL | NULL | INT | FLOAT | MERGE | "!!timestamp" | "!!binary"
            )
        {
            return Ok(());
        }
        let err = |message: &str| line_error(self.file, n.line, n.span, message.into());
        if let Some(map) = key {
            if map.flow {
                return Err(err("could not find flow map content"));
            }
            if !map.children.is_empty() {
                return Err(err("non-map value is specified"));
            }
            if !matches!(tag, "!!seq" | "!!omap") {
                n.tag = Cow::Borrowed(if n.style == ScalarStyle::Plain && n.value == "<<" {
                    MERGE
                } else if n.style == ScalarStyle::Plain && matches!(tag, "!!map" | "!!set") {
                    resolve::goccy_token(&n.value)
                } else {
                    // Unknown tags force the next scalar token to a string.
                    STR
                });
                n.tagged = false;
                return Ok(());
            }
        }
        if n.style == ScalarStyle::Plain && n.value.is_empty() {
            if matches!(tag, "!!map" | "!!seq") {
                n.tag = Cow::Borrowed(NULL);
                n.tagged = false;
            }
            return Ok(());
        }
        match tag {
            "!!map" | "!!set" => Err(err("could not find map")),
            "!!seq" | "!!omap" => Err(err("value is not allowed in this context")),
            _ => Ok(()),
        }
    }

    fn next_node(&mut self, parent: Option<usize>) -> Result<Event<'a>, Error> {
        self.next().map_err(|mut err| {
            // With no first element the parser reports the missing
            // token. Include the unmatched opener in the error span.
            if let Some(id) = parent
                && self.nodes[id].flow
                && self.nodes[id].children.is_empty()
                && let Some(span) = &mut err.span
            {
                span.start = span.start.min(self.nodes[id].span.start);
            }
            err
        })
    }

    /// Composes the next document, returning its root.
    fn document(&mut self) -> Result<Option<usize>, Error> {
        if !self.started {
            let ev = self.next()?;
            if ev.ev != Ev::StreamStart {
                return Err(self.unexpected(ev.start, &ev.ev, "STREAM-START"));
            }
            self.started = true;
        }
        let ev = self.next()?;
        self.doc = std::mem::take(&mut self.p.comments);
        match ev.ev {
            Ev::StreamEnd => return Ok(None),
            Ev::DocumentStart => {}
            other => return Err(self.unexpected(ev.start, &other, "DOCUMENT-START")),
        }
        if self.p.goccy() {
            self.anchors.clear();
        }
        let mut stack: Vec<usize> = Vec::new();
        let root = loop {
            let ev = self.next_node(stack.last().copied())?;
            let (start, end) = (ev.start, ev.end);
            let new = match ev.ev {
                Ev::Scalar {
                    anchor,
                    tag,
                    value,
                    value_start,
                    style,
                } => {
                    let (tag, tagged) = match tag {
                        Some(t) if t != "!" => (Cow::Owned(resolve::short_tag(&t)), true),
                        _ if style != ScalarStyle::Plain => (Cow::Borrowed(STR), false),
                        _ if value == "<<" => (Cow::Borrowed(MERGE), false),
                        _ if self.p.goccy() => (Cow::Borrowed(resolve::goccy_token(&value)), false),
                        _ => (Cow::Borrowed(resolve::resolve(&value)), false),
                    };
                    let id =
                        self.push(YKind::Scalar, tag, tagged, style, value, anchor, start, end);
                    if self.p.goccy() {
                        // Tag errors point to the tag, but conversion errors
                        // point to the inner value, even on a separate line.
                        self.nodes[id].span = span(value_start.byte, end.byte);
                        if tagged {
                            self.goccy_tagged_scalar(id, stack.last().copied())?;
                        } else {
                            self.nodes[id].line = value_start.line + 1;
                        }
                    }
                    id
                }
                Ev::Alias(name, anchor) => self.alias(name, anchor, start, end)?,
                Ev::SequenceStart {
                    anchor, tag, flow, ..
                } => self.collection(YKind::Seq, anchor, tag, flow, start, end),
                Ev::MappingStart {
                    anchor, tag, flow, ..
                } => self.collection(YKind::Map, anchor, tag, flow, start, end),
                Ev::SequenceEnd | Ev::MappingEnd => {
                    let Some(id) = stack.pop() else {
                        return Err(self.unexpected(start, &Ev::SequenceEnd, "node"));
                    };
                    let n = &mut self.nodes[id];
                    n.span = span(n.span.start as usize, end.byte);
                    self.end_comments(id);
                    let Some(&parent) = stack.last() else {
                        break id;
                    };
                    self.completed(parent, id);
                    continue;
                }
                other => return Err(self.unexpected(start, &other, "node")),
            };
            if let Some(&parent) = stack.last() {
                self.nodes[parent].children.push(new);
                if !matches!(self.nodes[new].kind, YKind::Seq | YKind::Map) {
                    self.completed(parent, new);
                }
            }
            if matches!(self.nodes[new].kind, YKind::Seq | YKind::Map) {
                stack.push(new);
            } else if stack.is_empty() {
                break new;
            }
        };
        let ev = self.next()?;
        if ev.ev != Ev::DocumentEnd {
            return Err(self.unexpected(ev.start, &ev.ev, "DOCUMENT-END"));
        }
        self.doc.foot = std::mem::take(&mut self.p.comments.foot);
        Ok(Some(root))
    }

    fn collection(
        &mut self,
        kind: YKind,
        anchor: Option<Cow<'a, str>>,
        tag: Option<String>,
        flow: bool,
        start: scanner::Mark,
        end: scanner::Mark,
    ) -> usize {
        // A stream decoder embeds a map when its opening brace and first
        // key differ in position. The anchor itself is not the opening brace.
        let mut offset = self.node_offset(start);
        if !flow && let Some(name) = &anchor {
            // Both codecs stop just after the first newline following a
            // block anchor, before any indentation on the next line.
            offset = (offset + 1 + name.len()).min(self.src.len());
            while matches!(self.src.as_bytes().get(offset), Some(b' ' | b'\t')) {
                offset += 1;
            }
            if matches!(self.src.as_bytes().get(offset), Some(b'\r' | b'\n')) {
                offset += 1;
            }
        } else if flow && anchor.is_some() || self.p.goccy() && tag.is_some() {
            offset = end.byte.saturating_sub(usize::from(flow));
            // The preview scanner does not advance its column for a tag's
            // leading '!'. On the same line the opening token is one rune earlier.
            if self.p.goccy() && tag.is_some() && start.line == end.line {
                offset = self.src[..offset]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i);
            }
        }
        let (tag, tagged) = match tag {
            Some(t) if t != "!" => (Cow::Owned(resolve::short_tag(&t)), true),
            _ if kind == YKind::Seq => (Cow::Borrowed("!!seq"), false),
            _ => (Cow::Borrowed("!!map"), false),
        };
        let plain = ScalarStyle::Plain;
        let id = self.push(
            kind,
            tag,
            tagged,
            plain,
            Cow::Borrowed(""),
            anchor,
            start,
            end,
        );
        self.nodes[id].flow = flow;
        self.nodes[id].span = span(offset, end.byte);
        id
    }

    /// Legacy yamlOffset adds a rune-based column directly to the line's
    /// byte offset. The two units differ after a non-ASCII character.
    fn node_offset(&mut self, mark: scanner::Mark) -> usize {
        if self.p.goccy() || mark.byte == mark.index {
            return mark.byte;
        }
        let (line, offset) = &mut self.legacy_line;
        if *line != mark.line {
            *line = mark.line;
            *offset = self.src.as_bytes()[..mark.byte]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |i| i + 1);
        }
        *offset + mark.column
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        kind: YKind,
        tag: Cow<'a, str>,
        tagged: bool,
        style: ScalarStyle,
        value: Cow<'a, str>,
        anchor: Option<Cow<'a, str>>,
        start: scanner::Mark,
        end: scanner::Mark,
    ) -> usize {
        let id = self.nodes.len();
        let c = std::mem::take(&mut self.p.comments);
        let offset = self.node_offset(start);
        self.nodes.push(YNode {
            kind,
            tag,
            tagged,
            style,
            value,
            line: start.line + 1,
            span: span(offset, end.byte),
            children: Vec::new(),
            alias: 0,
            flow: false,
            head: c.head,
            line_comment: c.line,
            foot: c.foot,
        });
        if let Some(a) = anchor {
            self.anchors.insert(a, id);
        }
        id
    }
}

/// Turns composed nodes into [`Data`] with CUE's rules.
struct Extractor<'a> {
    goccy: bool,
    b: Builder<'a>,
    file: FileId,
    alias_nodes: usize,
    /// The aliases being expanded, innermost last.
    extracting: Vec<usize>,
    /// CUE's `pendingHeadComments`: comment lines for the next node built.
    pending: Vec<String>,
    /// An empty line goes before the pending comments.
    pending_section: bool,
    /// The line of the last node positioned (CUE's `lastOffset`), 1-based.
    last_line: Option<usize>,
}

struct Field<'a> {
    label: Cow<'a, str>,
    key: NodeId,
    value: NodeId,
    /// The destination map defines this key directly, outside any merge.
    own: bool,
}

enum Pending<'a> {
    /// The value replaces that of `fields[i]` (after a merge key).
    Replace(usize),
    New(Cow<'a, str>, NodeId),
}

impl<'a> Pending<'a> {
    fn finish(self, fields: &mut Vec<Field<'a>>, value: NodeId, own: bool) {
        match self {
            Self::Replace(i) => {
                fields[i].value = value;
                fields[i].own = own;
            }
            Self::New(label, key) => fields.push(Field {
                label,
                key,
                value,
                own,
            }),
        }
    }
}

/// A container being extracted, or an alias being expanded.
enum Frame<'a> {
    Seq {
        id: usize,
        next: usize,
        items: Vec<NodeId>,
    },
    Map {
        id: usize,
        next: usize,
        fields: Vec<Field<'a>>,
        merge_values: bool,
        pending: Option<Pending<'a>>,
        /// Whether to build a map node, or hand the fields back to a merge.
        build: bool,
    },
    /// The alias node, and the position tracking to restore after it.
    Alias(usize, Option<usize>),
}

impl<'a> Extractor<'a> {
    fn err(&self, n: &YNode<'a>, message: String) -> Error {
        line_error(self.file, n.line, n.span, message)
    }

    fn count(&mut self, n: &YNode<'a>) -> Result<(), Error> {
        if !self.extracting.is_empty() {
            self.alias_nodes += 1;
            if self.alias_nodes > MAX_ALIAS_NODES {
                return Err(self.err(
                    n,
                    format!("aliases expand to more than {MAX_ALIAS_NODES} nodes"),
                ));
            }
        }
        Ok(())
    }

    fn enter(&mut self, nodes: &[YNode<'a>], id: usize) -> Result<(), Error> {
        if self.extracting.contains(&id) {
            let n = &nodes[id];
            return Err(self.err(
                n,
                format!("anchor {} value contains itself", go_quote(&n.value)),
            ));
        }
        self.extracting.push(id);
        Ok(())
    }

    /// Extracts the node `id`. Iterative, so that deep nesting cannot overflow the stack; only
    /// merge keys recurse.
    fn extract(&mut self, nodes: &[YNode<'a>], id: usize) -> Result<NodeId, Error> {
        let mut stack = Vec::new();
        let ret = self.begin(nodes, id, &mut stack)?;
        Ok(self
            .run(nodes, stack, ret, &mut Vec::new())?
            .unwrap_or(NodeId(0)))
    }

    /// go-yaml's `insertMap`: adds the fields of map `id` to `fields`.
    fn insert_map(
        &mut self,
        nodes: &[YNode<'a>],
        id: usize,
        fields: &mut Vec<Field<'a>>,
        merge_values: bool,
    ) -> Result<(), Error> {
        let stack = vec![Frame::Map {
            id,
            next: 0,
            fields: std::mem::take(fields),
            merge_values,
            pending: None,
            build: false,
        }];
        self.run(nodes, stack, None, fields)?;
        Ok(())
    }

    /// Starts extracting `id`: a finished scalar, or a frame pushed on `stack`.
    fn begin(
        &mut self,
        nodes: &[YNode<'a>],
        id: usize,
        stack: &mut Vec<Frame<'a>>,
    ) -> Result<Option<NodeId>, Error> {
        let n = &nodes[id];
        self.count(n)?;
        self.add_head(&n.head, n.line);
        match n.kind {
            YKind::Scalar => {
                let (kind, _) = self.scalar(n)?;
                self.last_line = Some(n.line);
                let s = self.b.scalar(kind, n.span);
                self.node_comments(s, n);
                Ok(Some(s))
            }
            YKind::Seq => {
                if self.last_line.is_none_or(|l| n.line >= l) {
                    self.last_line = Some(n.line);
                }
                stack.push(Frame::Seq {
                    id,
                    next: 0,
                    items: Vec::with_capacity(n.children.len()),
                });
                Ok(None)
            }
            YKind::Map => {
                stack.push(Frame::Map {
                    id,
                    next: 0,
                    fields: Vec::with_capacity(n.children.len() / 2),
                    merge_values: false,
                    pending: None,
                    build: true,
                });
                Ok(None)
            }
            YKind::Alias => {
                self.enter(nodes, id)?;
                stack.push(Frame::Alias(id, self.last_line.take()));
                self.begin(nodes, n.alias, stack)
            }
        }
    }

    fn finish_map(&mut self, n: &YNode<'a>, fields: &[Field<'a>]) -> NodeId {
        let mut entries = Vec::with_capacity(fields.len() * 2);
        for field in fields {
            entries.extend([field.key, field.value]);
        }
        let map = self.b.map(&entries, n.span);
        self.node_comments(map, n);
        map
    }

    /// Runs `stack` to completion, starting by delivering `ret` to its top. A finished map
    /// frame that does not build a node hands its fields to `out`.
    fn run(
        &mut self,
        nodes: &[YNode<'a>],
        mut stack: Vec<Frame<'a>>,
        mut ret: Option<NodeId>,
        out: &mut Vec<Field<'a>>,
    ) -> Result<Option<NodeId>, Error> {
        loop {
            if let Some(v) = ret.take() {
                match stack.last_mut() {
                    None => return Ok(Some(v)),
                    Some(Frame::Seq { items, .. }) => items.push(v),
                    Some(Frame::Map {
                        fields,
                        pending,
                        build,
                        ..
                    }) => {
                        if let Some(field) = pending.take() {
                            field.finish(fields, v, *build);
                        }
                    }
                    Some(&mut Frame::Alias(alias, saved)) => {
                        stack.pop();
                        self.extracting.pop();
                        self.last_line = saved;
                        self.node_comments(v, &nodes[alias]);
                        ret = Some(v);
                        continue;
                    }
                }
            }
            let Some(top) = stack.last_mut() else {
                return Ok(None);
            };
            match top {
                Frame::Seq { id, next, items } => {
                    let n = &nodes[*id];
                    if let Some(&c) = n.children.get(*next) {
                        *next += 1;
                        ret = self.begin(nodes, c, &mut stack)?;
                    } else {
                        let list = self.b.list(items, n.span);
                        self.node_comments(list, n);
                        stack.pop();
                        ret = Some(list);
                    }
                }
                Frame::Map {
                    id,
                    next,
                    fields,
                    merge_values,
                    pending,
                    build,
                } => {
                    let n = &nodes[*id];
                    let Some(pair) = n.children.get(*next..*next + 2) else {
                        if *build {
                            ret = Some(self.finish_map(n, fields));
                        } else {
                            *out = std::mem::take(fields);
                        }
                        stack.pop();
                        continue;
                    };
                    *next += 2;
                    let (k, v) = (pair[0], pair[1]);
                    let kn = &nodes[k];
                    self.add_head(&kn.head, kn.line);
                    if kn.kind == YKind::Scalar && kn.value == "<<" && kn.tag == MERGE {
                        *merge_values = true;
                        self.merge(nodes, v, fields)?;
                        continue;
                    }
                    let label = self.label(nodes, k)?;
                    let replace = if *merge_values {
                        fields.iter().position(|f| f.label == label)
                    } else {
                        None
                    };
                    if self.goccy && !*build && replace.is_some_and(|i| fields[i].own) {
                        continue;
                    }
                    self.last_line = Some(kn.line);
                    let (field, key) = if let Some(i) = replace {
                        (Pending::Replace(i), None)
                    } else {
                        let key = self.b.string(label.clone(), kn.span);
                        (Pending::New(label, key), Some(key))
                    };
                    self.add_comments(key, &kn.line_comment, &kn.foot, false);
                    *pending = Some(field);
                    ret = self.begin(nodes, v, &mut stack)?;
                }
                // Alias frames complete when their value is delivered.
                Frame::Alias(_, saved) => {
                    self.last_line = *saved;
                    stack.pop();
                    self.extracting.pop();
                }
            }
        }
    }

    fn merge(
        &mut self,
        nodes: &[YNode<'a>],
        id: usize,
        fields: &mut Vec<Field<'a>>,
    ) -> Result<(), Error> {
        let n = &nodes[id];
        self.count(n)?;
        match n.kind {
            YKind::Map => {
                // A merged anchor can precede the destination in the source.
                let saved = self.goccy.then(|| self.last_line.take());
                self.insert_map(nodes, id, fields, true)?;
                if let Some(line) = saved {
                    self.last_line = line;
                }
                Ok(())
            }
            YKind::Alias => {
                self.enter(nodes, id)?;
                self.merge(nodes, n.alias, fields)?;
                self.extracting.pop();
                Ok(())
            }
            YKind::Seq => {
                for &c in n.children.iter().rev() {
                    self.merge(nodes, c, fields)?;
                }
                Ok(())
            }
            YKind::Scalar => Err(self.err(
                n,
                "map merge requires map or sequence of maps as the value".into(),
            )),
        }
    }

    fn label(&mut self, nodes: &[YNode<'a>], id: usize) -> Result<Cow<'a, str>, Error> {
        let n = &nodes[id];
        let (target, kind, number_and) = match n.kind {
            YKind::Scalar => {
                let (kind, na) = self.key_scalar(n)?;
                (n, kind, na)
            }
            YKind::Alias => {
                let t = &nodes[n.alias];
                if t.kind != YKind::Scalar {
                    return Err(self.err(n, format!("invalid map key: {}", t.tag)));
                }
                self.enter(nodes, id)?;
                self.count(t)?;
                let (kind, na) = self.key_scalar(t)?;
                self.extracting.pop();
                (t, kind, na)
            }
            YKind::Seq | YKind::Map => {
                return Err(self.err(n, format!("invalid map key: {}", n.tag)));
            }
        };
        match kind {
            Kind::String(_) | Kind::Bytes(_) => Ok(target.value.clone()),
            Kind::Null => Ok(Cow::Borrowed("null")),
            Kind::Bool(b) => Ok(Cow::Borrowed(if b { "true" } else { "false" })),
            Kind::Int(v) | Kind::Float(v) if !number_and && !v.starts_with('-') => Ok(v),
            _ if self.goccy && number_and => Err(self.err(n, "invalid map key: !!str".into())),
            Kind::Int(v) | Kind::Float(v) if self.goccy && !target.tagged => {
                Err(self.err(target, format!("invalid label {v}")))
            }
            _ => Err(self.err(n, format!("invalid label {}", target.value))),
        }
    }

    /// The preview decoder uses the token spelling for untagged numeric
    /// keys without parsing the number as a CUE expression.
    fn key_scalar(&self, n: &YNode<'a>) -> Result<(Kind<'a>, bool), Error> {
        if self.goccy && !n.tagged {
            match n.tag.as_ref() {
                STR => return Ok((Kind::String(n.value.clone()), false)),
                INT => {
                    let v = resolve::yaml11_octal_to_cue(&n.value)
                        .map_or_else(|| n.value.clone(), Cow::Owned);
                    return Ok((Kind::Int(v), false));
                }
                FLOAT if n.value.contains(|c: char| c.is_ascii_digit()) => {
                    return Ok((Kind::Float(n.value.clone()), false));
                }
                _ => {}
            }
        }
        self.scalar(n)
    }

    /// CUE's `decoder.scalar`. The flag marks `!!float 1`, which CUE decodes as `number & 1`.
    fn scalar(&self, n: &YNode<'a>) -> Result<(Kind<'a>, bool), Error> {
        let mut tag: &str = &n.tag;
        let plain = !n.tagged && n.style == ScalarStyle::Plain;
        let plain_string = self.goccy && plain && tag == STR;
        if self.goccy {
            if plain_string {
                tag = resolve::goccy_string(&n.value);
            }
        } else if plain && (tag == FLOAT || tag == STR) && resolve::is_big_int(&n.value) {
            tag = INT;
        } else if !n.tagged && tag == FLOAT && resolve::is_any_octal_yaml11(&n.value) {
            tag = STR;
        }
        let number = |name: &str| -> Result<(Cow<'a, str>, bool), Error> {
            let v = match resolve::yaml11_octal_to_cue(&n.value) {
                Some(o) => Cow::Owned(o),
                None => n.value.clone(),
            };
            match resolve::parse_num(&v) {
                Ok(is_float) => Ok((v, is_float)),
                Err(e) => {
                    let mut err =
                        self.err(n, format!("cannot decode {} as {name}: {e}", go_quote(&v)));
                    if plain_string {
                        // scalarString returns literal errors without a position.
                        err.location = Location::Span;
                        err.span = None;
                    }
                    Err(err)
                }
            }
        };
        let kind = match tag {
            "!!timestamp" | STR => Kind::String(n.value.clone()),
            // Only a mapping key triggers a merge in the preview codec.
            MERGE if self.goccy && !n.tagged => Kind::String(n.value.clone()),
            "!!binary" => match crate::base64::decode(&n.value) {
                Some(b) => Kind::Bytes(Cow::Owned(b)),
                None => {
                    return Err(self.err(n, "!!binary value contains invalid base64 data".into()));
                }
            },
            BOOL => Kind::Bool(matches!(&*n.value, "true" | "True" | "TRUE")),
            NULL => Kind::Null,
            INT => {
                let (v, is_float) = number(INT)?;
                if is_float {
                    return Err(self.err(
                        n,
                        format!(
                            "cannot decode {} as !!int: not a literal number",
                            go_quote(&v)
                        ),
                    ));
                }
                Kind::Int(v)
            }
            FLOAT => {
                // An explicit float tag only preserves infinity and NaN if
                // the preview lexer classified the inner token that way.
                let special = match &*n.value {
                    _ if self.goccy
                        && n.tagged
                        && (n.style != ScalarStyle::Plain || n.value.starts_with('+')) =>
                    {
                        None
                    }
                    ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => Some("+Inf"),
                    "-.inf" | "-.Inf" | "-.INF" => Some("-Inf"),
                    ".nan" | ".NaN" | ".NAN" => Some("NaN"),
                    _ => None,
                };
                if let Some(s) = special {
                    Kind::Float(Cow::Borrowed(s))
                } else {
                    let (v, _) = number(FLOAT)?;
                    if n.tagged && !v.contains(['.', 'e', 'E', 'i', 'I', 'n', 'N']) {
                        return Ok((Kind::Float(v), true));
                    }
                    Kind::Float(v)
                }
            }
            _ => return Err(self.err(n, format!("cannot unmarshal tag {}", go_quote(tag)))),
        };
        Ok((kind, false))
    }
}

#[cfg(test)]
mod single_document_tests {
    use super::decode;
    use cuecue_syntax::FileId;

    /// Go's `yaml.Unmarshal`: the next document's position, or the error decoding it.
    #[test]
    fn trailing_input() {
        let e = decode("1\n---\n2", FileId(0)).unwrap_err();
        assert_eq!(e.cue_message(""), "3:1: expected a single YAML document");
        let e = decode("1\n---\n}invalid yaml", FileId(0)).unwrap_err();
        assert_eq!(
            e.cue_message(""),
            "expected a single YAML document: :2: did not find expected node content"
        );
    }
}
