//! The position-preserving data tree shared by all formats.
//!
//! A [`Data`] is a flat arena: every [`Node`] lives in one `Vec` and container children are
//! contiguous ranges in a second `Vec`. Building it never recurses, dropping it is two frees, and
//! scalars borrow from the input whenever no unescaping was needed.

use std::borrow::Cow;

use cuecue_syntax::{FileId, LineCol, SourceMap, Span};

/// Index of a node in its [`Data`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(pub(crate) u32);

/// A contiguous range of child ids. For maps, keys and values alternate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Children {
    start: u32,
    len: u32,
}

/// What a TOML date/time literal was; CUE checks it with `time.Format` of the matching layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateTimeKind {
    /// `1979-05-27`: `time.RFC3339Date`.
    LocalDate,
    /// `07:32:00`: `"15:04:05"`.
    LocalTime,
    /// `1979-05-27T07:32:00`: `"2006-01-02T15:04:05"`.
    LocalDateTime,
    /// `1979-05-27T07:32:00Z`: `time.RFC3339`.
    DateTime,
}

impl DateTimeKind {
    /// Append the TOML decoder's CUE constraint using the caller's time package name.
    pub fn append_constraint(self, out: &mut String, package: &str) {
        out.push_str(" & ");
        out.push_str(package);
        out.push_str(".Format(");
        match self {
            Self::LocalDate | Self::DateTime => {
                out.push_str(package);
                out.push_str(if self == Self::LocalDate {
                    ".RFC3339Date"
                } else {
                    ".RFC3339"
                });
            }
            Self::LocalTime => out.push_str("\"15:04:05\""),
            Self::LocalDateTime => out.push_str("\"2006-01-02T15:04:05\""),
        }
        out.push(')');
    }
}

/// The value of a node.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Kind<'a> {
    Null,
    /// An empty YAML input. CUE reads it as `*null | _`.
    Empty,
    Bool(bool),
    /// An integer as CUE number literal text, e.g. `-12`, `0x1F`, `0o17`, `1_000`.
    Int(Cow<'a, str>),
    /// A float as CUE number literal text, e.g. `1.5e3`. YAML infinities and NaN decode to the
    /// texts `+Inf`, `-Inf` and `NaN`, which CUE rejects ("illegal number start").
    Float(Cow<'a, str>),
    String(Cow<'a, str>),
    Bytes(Cow<'a, [u8]>),
    /// A TOML date/time, kept as its source text. In CUE: `"text" & time.Format(layout)`.
    DateTime(Cow<'a, str>, DateTimeKind),
    List(Children),
    /// Keys (always [`Kind::String`] nodes) and values alternate. Duplicate keys are kept in
    /// order: CUE unifies them.
    Map(Children),
}

/// A node: its value and the bytes of the input it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Node<'a> {
    pub kind: Kind<'a>,
    pub span: Span,
}

/// Where a [`Comment`] goes relative to its node, as CUE attaches YAML comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentPos {
    /// Before the node; on a map key, before the field.
    Doc,
    /// At the end of the node's line; on a map key, right after the field's colon.
    Line,
    /// After everything inside a map, before its closing brace.
    End,
}

/// A comment group carried over from the input (YAML), as `cue import` prints it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub pos: CommentPos,
    /// An empty line goes before the group.
    pub section: bool,
    /// CUE comment lines, each starting with `//`.
    pub lines: Vec<String>,
}

/// A decoded input: one or more documents (YAML streams, JSON Lines) over a shared arena.
#[derive(Clone, Debug, Default)]
pub struct Data<'a> {
    file: FileId,
    nodes: Vec<Node<'a>>,
    children: Vec<NodeId>,
    docs: Vec<NodeId>,
    /// Sorted by node, stable within a node.
    comments: Vec<(NodeId, Comment)>,
    /// YAML tags (`@yaml(,tag=...)`) of encoded values, sorted by node.
    tags: Vec<(NodeId, String)>,
    /// Original CUE quote style for string literals, sorted by node.
    multiline: Vec<(NodeId, bool)>,
}

impl<'a> Data<'a> {
    pub fn file(&self) -> FileId {
        self.file
    }

    /// The first document, if any.
    pub fn root(&self) -> Option<NodeRef<'_, 'a>> {
        self.docs.first().map(|&id| self.node(id))
    }

    /// All documents in input order.
    pub fn documents(&self) -> impl ExactSizeIterator<Item = NodeRef<'_, 'a>> + '_ {
        self.docs.iter().map(|&id| self.node(id))
    }

    pub fn node(&self, id: NodeId) -> NodeRef<'_, 'a> {
        NodeRef { data: self, id }
    }

    /// Number of nodes in the arena (including nodes orphaned by YAML merge keys).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn get(&self, id: NodeId) -> &Node<'a> {
        &self.nodes[id.0 as usize]
    }

    fn children(&self, c: Children) -> &[NodeId] {
        self.children
            .get(c.start as usize..(c.start + c.len) as usize)
            .unwrap_or_default()
    }
}

/// A borrowed handle to a node with tree navigation.
#[derive(Clone, Copy, Debug)]
pub struct NodeRef<'d, 'a> {
    data: &'d Data<'a>,
    id: NodeId,
}

impl<'d, 'a> NodeRef<'d, 'a> {
    pub(crate) fn file(self) -> FileId {
        self.data.file()
    }

    pub fn id(self) -> NodeId {
        self.id
    }

    pub fn node(self) -> &'d Node<'a> {
        self.data.get(self.id)
    }

    pub fn kind(self) -> &'d Kind<'a> {
        &self.node().kind
    }

    pub fn span(self) -> Span {
        self.node().span
    }

    pub(crate) fn data(self) -> &'d Data<'a> {
        self.data
    }

    /// Child ids: list items, or alternating map keys and values.
    pub(crate) fn child_ids(self) -> &'d [NodeId] {
        match *self.kind() {
            Kind::List(c) | Kind::Map(c) => self.data.children(c),
            _ => &[],
        }
    }

    /// The comments attached to this node, in order.
    pub fn comments(self) -> impl Iterator<Item = &'d Comment> + 'd {
        let cs = &self.data.comments;
        let lo = cs.partition_point(|(n, _)| n.0 < self.id.0);
        let hi = cs.partition_point(|(n, _)| n.0 <= self.id.0);
        cs[lo..hi].iter().map(|(_, c)| c)
    }

    /// The YAML tag `cue export --out yaml` writes for this node (`@yaml(,tag="!T")`).
    pub fn tag(self) -> Option<&'d str> {
        let ts = &self.data.tags;
        let i = ts.partition_point(|(n, _)| n.0 < self.id.0);
        ts.get(i)
            .filter(|(n, _)| *n == self.id)
            .map(|(_, t)| t.as_str())
    }

    /// Whether a source string used triple quotes. Computed strings have no style.
    pub fn multiline(self) -> Option<bool> {
        let styles = &self.data.multiline;
        let i = styles.binary_search_by_key(&self.id.0, |(n, _)| n.0).ok()?;
        Some(styles[i].1)
    }

    /// The text of a string key or value; `None` for other kinds.
    pub fn as_str(self) -> Option<&'d str> {
        match self.kind() {
            Kind::String(s) | Kind::DateTime(s, _) => Some(s),
            _ => None,
        }
    }

    /// List elements; empty for non-lists.
    pub fn items(
        self,
    ) -> impl DoubleEndedIterator<Item = NodeRef<'d, 'a>> + ExactSizeIterator + 'd {
        let ids = if matches!(self.kind(), Kind::List(_)) {
            self.child_ids()
        } else {
            &[]
        };
        let data = self.data;
        ids.iter().map(move |&id| NodeRef { data, id })
    }

    /// Map entries as `(key, value)`; empty for non-maps.
    pub fn entries(
        self,
    ) -> impl DoubleEndedIterator<Item = (NodeRef<'d, 'a>, NodeRef<'d, 'a>)> + ExactSizeIterator + 'd
    {
        let ids = if matches!(self.kind(), Kind::Map(_)) {
            self.child_ids()
        } else {
            &[]
        };
        let data = self.data;
        ids.as_chunks::<2>()
            .0
            .iter()
            .map(move |&[k, v]| (NodeRef { data, id: k }, NodeRef { data, id: v }))
    }
}

/// Builds a [`Data`] bottom-up: push children first, then the container that holds them.
#[derive(Debug, Default)]
pub struct Builder<'a> {
    data: Data<'a>,
}

impl<'a> Builder<'a> {
    pub fn new(file: FileId) -> Self {
        Self {
            data: Data {
                file,
                ..Data::default()
            },
        }
    }

    /// Adds a scalar node. Containers go through [`Builder::list`] and [`Builder::map`].
    pub fn scalar(&mut self, kind: Kind<'a>, span: Span) -> NodeId {
        debug_assert!(!matches!(kind, Kind::List(_) | Kind::Map(_)));
        self.push(Node { kind, span })
    }

    pub fn string(&mut self, s: impl Into<Cow<'a, str>>, span: Span) -> NodeId {
        self.scalar(Kind::String(s.into()), span)
    }

    pub fn list(&mut self, items: &[NodeId], span: Span) -> NodeId {
        let c = self.children(items);
        self.push(Node {
            kind: Kind::List(c),
            span,
        })
    }

    /// `entries` alternates keys and values.
    pub fn map(&mut self, entries: &[NodeId], span: Span) -> NodeId {
        debug_assert!(entries.len().is_multiple_of(2));
        let c = self.children(entries);
        self.push(Node {
            kind: Kind::Map(c),
            span,
        })
    }

    /// Marks `root` as the next document.
    pub fn document(&mut self, root: NodeId) {
        self.data.docs.push(root);
    }

    /// The node built so far, e.g. to inspect a key.
    pub fn get(&self, id: NodeId) -> &Node<'a> {
        self.data.get(id)
    }

    /// Attaches a comment to `node`, after those it has.
    pub fn comment(&mut self, node: NodeId, c: Comment) {
        self.data.comments.push((node, c));
    }

    /// Sets the YAML tag of `node` (the last one set wins).
    pub fn tag(&mut self, node: NodeId, tag: impl Into<String>) {
        self.data.tags.push((node, tag.into()));
    }

    /// Record the quote style of a CUE string literal.
    pub fn multiline(&mut self, node: NodeId, multiline: bool) {
        self.data.multiline.push((node, multiline));
    }

    pub fn finish(mut self) -> Data<'a> {
        self.data.multiline.sort_unstable_by_key(|(n, _)| n.0);
        self.data.comments.sort_by_key(|(n, _)| n.0);
        // Stable, then the last tag of a node first.
        self.data.tags.reverse();
        self.data.tags.sort_by_key(|(n, _)| n.0);
        self.data
    }

    fn children(&mut self, ids: &[NodeId]) -> Children {
        let start = u32::try_from(self.data.children.len()).unwrap_or(u32::MAX);
        self.data.children.extend_from_slice(ids);
        Children {
            start,
            len: u32::try_from(ids.len()).unwrap_or(u32::MAX),
        }
    }

    fn push(&mut self, node: Node<'a>) -> NodeId {
        let id = NodeId(u32::try_from(self.data.nodes.len()).unwrap_or(u32::MAX));
        self.data.nodes.push(node);
        id
    }
}

/// 1-based line and byte column of a span's start, for diagnostics.
pub fn line_col(src: &str, span: Span) -> LineCol {
    SourceMap::new(src).line_col(span.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_and_walk() {
        let mut b = Builder::new(FileId(3));
        let key = b.string("a", Span::new(1, 4));
        let val = b.scalar(Kind::Int("1".into()), Span::new(5, 6));
        let one = b.scalar(Kind::Null, Span::new(8, 12));
        let list_id = b.list(&[one], Span::new(7, 13));
        let k2 = b.string("b", Span::new(0, 0));
        let map = b.map(&[key, val, k2, list_id], Span::new(0, 14));
        b.document(map);
        let data = b.finish();
        let root = data.root().unwrap();
        assert_eq!(data.file(), FileId(3));
        let keys: Vec<_> = root
            .entries()
            .map(|(key, _)| key.as_str().unwrap())
            .collect();
        assert_eq!(keys, ["a", "b"]);
        let (_, list) = root.entries().nth(1).unwrap();
        assert_eq!(list.items().len(), 1);
        assert_eq!(list.items().next().unwrap().span(), Span::new(8, 12));
        assert_eq!(root.items().len(), 0);
    }
}
