//! Comments, grouped like Go's `ast.CommentGroup` and attached to declarations in a side table.

use super::{Ast, Decl, DeclId, Slice};
use crate::Span;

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

impl Ast {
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
