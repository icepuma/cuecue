//! Comments, in two side tables:
//!
//! - [`CommentGroup`]s ([`Ast::comments`]): every comment, grouped and classified relative to
//!   declarations (doc, line, free). Cheap, always built.
//! - [`NodeComment`]s ([`Ast::node_comments`]): exactly what Go's parser attaches to each node
//!   (`ast.Node.Comments()`), with Go's `Position`, `Doc` and `Line`. Built only with
//!   [`crate::ParseOptions::node_comments`]; the formatter needs it to match `cue fmt`.

use super::{Ast, Decl, DeclId, ImportSpec, Slice};
use crate::{RelPos, Span};

/// How a comment group relates to the code around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentKind {
    /// Ends on the line right before a declaration: documents it.
    Doc,
    /// Follows a declaration on the same line.
    Line,
    /// Anything else (e.g. separated from the next declaration by a blank line).
    Free,
}

/// Adjacent `//` comments with no blank line between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentGroup {
    /// From the first comment's `//` to the end of the last comment.
    pub span: Span,
    /// The individual comments.
    pub comments: Slice<Span>,
    pub kind: CommentKind,
    /// The declaration a [`CommentKind::Doc`] or [`CommentKind::Line`] group belongs to.
    pub decl: Option<DeclId>,
}

/// Which kind of node a [`NodeKey`] names. Together with the span this identifies a node of
/// Go's `cue/ast` (some, like an embedding and its expression, share a span).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum NodeKind {
    /// Any expression, including identifiers (labels, selectors, clause variables), literals,
    /// string interpolation fragments, comprehensions and `...`.
    Expr,
    /// A [`crate::Field`], spanning its whole chain `a: b: c` and attributes.
    Field,
    /// An embedded expression ([`Decl::Embed`]); the span of the expression.
    Embed,
    /// A comprehension clause, a `let` declaration, or an `else`/`otherwise` clause (from its
    /// keyword to the end of its struct).
    Clause,
    /// A function parameter, from its first token to its last.
    Param,
    /// An [`crate::Attribute`].
    Attribute,
    /// An [`ImportSpec`].
    ImportSpec,
    /// An [`ImportDecl`].
    ImportDecl,
    /// The package clause, from `package` to the end of the name.
    Package,
    /// The file itself; its span is empty.
    File,
    /// Unparsable input.
    Bad,
}

/// Identifies a node for [`Ast::node_comments`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeKey {
    pub kind: NodeKind,
    pub span: Span,
}

impl NodeKey {
    pub const fn new(kind: NodeKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// A comment group as Go's parser attaches it to a node (`ast.CommentGroup`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeComment {
    /// The `//` comments.
    pub comments: Slice<Span>,
    /// Go's `Doc`: the group ends on the line before the node.
    pub doc: bool,
    /// Go's `Line`: the group follows code on the same line.
    pub line: bool,
    /// Go's `Position`: the number of the node's tokens (and child nodes) before the group.
    pub position: i8,
    /// Go's relative position of the first comment, from the line distance to the previous
    /// token (`Blank`, `Newline` or `NewSection`).
    pub rel: RelPos,
}

/// An `import` declaration: `import "a"` or `import ( ... )`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportDecl {
    /// From `import` to the end of the declaration.
    pub span: Span,
    /// Offsets of `(` and `)` for the parenthesised form.
    pub lparen: Option<u32>,
    pub rparen: Option<u32>,
    pub specs: Slice<ImportSpec>,
}

impl Ast {
    /// The comment groups Go's parser attaches to the node `key`, in Go's order. Empty unless
    /// parsed with [`crate::ParseOptions::node_comments`].
    pub fn node_comments(&self, key: NodeKey) -> &[NodeComment] {
        match self
            .node_comment_index
            .binary_search_by(|&(k, _, _)| k.cmp(&key))
        {
            Ok(i) => {
                let (_, start, len) = self.node_comment_index[i];
                &self.node_comment_list[start as usize..(start + len) as usize]
            }
            Err(_) => &[],
        }
    }

    /// Whether Go-style node comments were recorded: the parse used
    /// [`crate::ParseOptions::node_comments`] and the file has comments.
    pub fn has_node_comments(&self) -> bool {
        !self.node_comment_index.is_empty()
    }

    /// The `import` declarations, grouping [`crate::File::imports`] as written.
    pub fn import_decls(&self) -> &[ImportDecl] {
        &self.import_decls
    }

    /// All comment groups, in source order.
    pub fn comments(&self) -> &[CommentGroup] {
        &self.comment_groups
    }

    /// The doc comment of a declaration.
    pub fn doc_comment(&self, decl: DeclId) -> Option<&CommentGroup> {
        self.attached(decl, CommentKind::Doc)
    }

    /// The trailing line comment of a declaration.
    pub fn line_comment(&self, decl: DeclId) -> Option<&CommentGroup> {
        self.attached(decl, CommentKind::Line)
    }

    fn attached(&self, decl: DeclId, kind: CommentKind) -> Option<&CommentGroup> {
        let i = self.comment_index.partition_point(|&(d, _)| d < decl);
        self.comment_index[i..]
            .iter()
            .take_while(|&&(d, _)| d == decl)
            .map(|&(_, g)| &self.comment_groups[g as usize])
            .find(|g| g.kind == kind)
    }

    /// The declaration with the given id.
    pub fn decl(&self, id: DeclId) -> &Decl {
        &self.decls[id.0 as usize]
    }

    /// The source span of a declaration.
    pub fn decl_span(&self, d: &Decl) -> Span {
        match *d {
            Decl::Field(f) => f.span,
            Decl::Embed(e) | Decl::Comprehension(e) => self[e].span,
            Decl::Let { span, .. } | Decl::Ellipsis(span) | Decl::Bad(span) => span,
            Decl::Attribute(a) => a.span,
        }
    }
}

impl Slice<Decl> {
    /// The ids of the declarations in this slice.
    pub fn ids(self) -> impl Iterator<Item = DeclId> {
        (self.start..self.start + self.len).map(DeclId)
    }
}
