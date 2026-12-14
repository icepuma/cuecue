//! The CUE syntax tree.
//!
//! Index based: an [`Ast`] owns flat arenas, nodes refer to each other by [`ExprId`] and to child
//! lists by [`Slice`]; index the [`Ast`] with either (`ast[id]`, `&ast[slice]`). Literal values are
//! kept as spans; decode them with [`crate::literal`]. Identifiers are interned: resolve a
//! [`Symbol`] with [`Ast::name`]. Comments live in a side table, see [`Ast::comments`].

mod comment;

pub use comment::{CommentGroup, CommentKind, ImportDecl, NodeComment, NodeKey, NodeKind};

use crate::Span;
use std::marker::PhantomData;
use std::ops::Index;

/// Index of an [`Expr`] in its [`Ast`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExprId(pub u32);

/// Index of a [`Decl`] in its [`Ast`]; see [`Slice::ids`] and [`Ast::decl`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeclId(pub u32);

/// An interned identifier; see [`Ast::name`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Symbol(pub u32);

/// A contiguous run of `T`s in an [`Ast`] arena.
pub struct Slice<T> {
    pub start: u32,
    pub len: u32,
    _t: PhantomData<fn() -> T>,
}

impl<T> Slice<T> {
    pub const EMPTY: Self = Self::new(0, 0);

    pub(crate) const fn new(start: u32, len: u32) -> Self {
        Self {
            start,
            len,
            _t: PhantomData,
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn range(self) -> std::ops::Range<usize> {
        self.start as usize..(self.start + self.len) as usize
    }
}

impl<T> Clone for Slice<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Slice<T> {}
impl<T> PartialEq for Slice<T> {
    fn eq(&self, o: &Self) -> bool {
        self.start == o.start && self.len == o.len
    }
}
impl<T> Eq for Slice<T> {}
impl<T> std::fmt::Debug for Slice<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Slice({}..+{})", self.start, self.len)
    }
}

/// An identifier occurrence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ident {
    pub name: Symbol,
    pub span: Span,
}

/// An attribute such as `@go(Name)`; see [`Attribute::name`] and [`Attribute::body`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attribute {
    pub span: Span,
}

impl Attribute {
    /// The name, e.g. `go` for `@go(Name)`.
    pub fn name(self, src: &str) -> &str {
        self.split(src).0
    }

    /// The raw text between the parentheses.
    pub fn body(self, src: &str) -> &str {
        self.split(src).1
    }

    fn split(self, src: &str) -> (&str, &str) {
        let t = self.span.text(src);
        match (t.strip_prefix('@'), t.ends_with(')')) {
            (Some(rest), true) => match rest.split_once('(') {
                Some((name, body)) => (name, &body[..body.len() - 1]),
                None => ("", ""),
            },
            _ => ("", ""),
        }
    }
}

/// A source file.
#[derive(Clone, Debug, Default)]
pub struct File {
    /// File attributes: those before the package clause, plus those between the package
    /// clause and the first import declaration.
    pub attrs: Slice<Attribute>,
    /// `package name`.
    pub package: Option<Ident>,
    /// All import specs, flattened from `import` declarations.
    pub imports: Slice<ImportSpec>,
    /// The remaining declarations.
    pub decls: Slice<Decl>,
}

impl<T> Default for Slice<T> {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// `[name] "path"` in an import declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportSpec {
    pub name: Option<Ident>,
    /// Span of the path string literal.
    pub path: Span,
    pub span: Span,
}

/// A declaration in a struct literal or at file level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decl {
    Field(Field),
    /// An embedded expression.
    Embed(ExprId),
    /// `let x = expr`.
    Let {
        ident: Ident,
        expr: ExprId,
        span: Span,
    },
    /// Points to an [`ExprKind::Comprehension`].
    Comprehension(ExprId),
    /// `...` (open struct).
    Ellipsis(Span),
    Attribute(Attribute),
    /// Unparsable input.
    Bad(Span),
}

/// Optional (`?`) or required (`!`) field marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Constraint {
    #[default]
    Regular,
    Optional,
    Required,
}

/// `label: value`. Chained labels `a: b: c` nest: the value of `a` is a struct literal holding
/// field `b`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub label: Label,
    /// Old-style alias `X=label` (rejected as of language version v0.18.0).
    pub alias: Option<Ident>,
    /// Postfix alias `label~X` or `label~(K,V)`.
    pub postfix_alias: Option<PostfixAlias>,
    pub constraint: Constraint,
    pub value: ExprId,
    pub attrs: Slice<Attribute>,
    pub span: Span,
}

/// Postfix alias `~X` (`label: None`) or `~(K,V)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostfixAlias {
    pub label: Option<Ident>,
    pub field: Ident,
    pub span: Span,
}

/// A field label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Label {
    /// `foo`, `#foo`, `_foo`, `_#foo`, or a keyword used as a label (`if`, `null`, ...).
    Ident(Ident),
    /// A string label; an [`ExprKind::String`] or [`ExprKind::Interpolation`].
    String(ExprId),
    /// `(expr)`; the inner expression.
    Dynamic(ExprId),
    /// `[expr]` pattern constraint; the element (possibly an [`ExprKind::Alias`] for `[X=expr]`).
    Pattern(ExprId),
    Bad(Span),
}

/// A comprehension clause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Clause {
    /// `for [key,] value in source`.
    For {
        key: Option<Ident>,
        value: Ident,
        source: ExprId,
        span: Span,
    },
    /// `if condition`.
    If { condition: ExprId, span: Span },
    /// `let ident = expr`.
    Let {
        ident: Ident,
        expr: ExprId,
        span: Span,
    },
    /// `try` or `try ident = expr` (experiment `try`).
    Try {
        binding: Option<(Ident, ExprId)>,
        span: Span,
    },
}

/// A comprehension: clauses followed by a struct literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Comprehension {
    pub clauses: Slice<Clause>,
    /// The struct literal.
    pub value: ExprId,
    /// `else {...}` / `otherwise {...}` body (experiment `try`).
    pub fallback: Option<ExprId>,
}

/// A call argument; `label: value` with experiment `functions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arg {
    pub label: Option<Ident>,
    pub value: ExprId,
}

/// A function literal parameter (experiment `functions`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Param {
    pub label: Option<Ident>,
    pub alias: Option<PostfixAlias>,
    pub constraint: Constraint,
    pub value: ExprId,
    pub default: Option<ExprId>,
    pub attrs: Slice<Attribute>,
}

/// `func(params) -> ret: body` (experiment `functions`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Func {
    pub params: Slice<Param>,
    /// Trailing `...` in the parameter list.
    pub open: bool,
    pub ret: Option<ExprId>,
    pub body: Option<ExprId>,
}

/// Prefix operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UnaryOp {
    /// `+x`
    Pos,
    /// `-x`
    Neg,
    /// `!x`
    Not,
    /// `*x`: default marker.
    Default,
    /// `<x`
    Lss,
    /// `<=x`
    Leq,
    /// `>x`
    Gtr,
    /// `>=x`
    Geq,
    /// `!=x`
    Neq,
    /// `==x` (structcmp)
    Eql,
    /// `=~x`
    Mat,
    /// `!~x`
    NMat,
}

/// Binary operators. `div`, `mod`, `quo` and `rem` are builtin functions, not operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BinaryOp {
    /// `|` (disjunction)
    Or,
    /// `&` (unification)
    And,
    /// `||`
    LOr,
    /// `&&`
    LAnd,
    Eql,
    Neq,
    Lss,
    Leq,
    Gtr,
    Geq,
    Mat,
    NMat,
    Add,
    Sub,
    Mul,
    Quo,
}

/// An expression node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

/// The kinds of expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExprKind {
    /// Unparsable input.
    Bad,
    /// `_|_`
    Bottom,
    Null,
    Bool(bool),
    /// Integer literal (decimal, `0x`, `0o`, `0b`, or with an SI multiplier such as `1Ki`); see
    /// the span for its text.
    Int,
    Float,
    /// A string or bytes literal; decode with [`crate::literal::unquote`].
    String,
    /// `"a\(x)b"`: `segments.len == exprs.len + 1`; decode segments with
    /// [`crate::literal::unquote_interpolation`].
    Interpolation {
        segments: Slice<Span>,
        exprs: Slice<ExprId>,
    },
    Ident(Symbol),
    /// `{...}`; `closed` for `#{...}` (experiment `openlists`).
    Struct {
        decls: Slice<Decl>,
        closed: bool,
    },
    /// `[...]`; elements may be [`ExprKind::Comprehension`] and a final [`ExprKind::Ellipsis`].
    /// `closed` for `#[...]` (experiment `openlists`).
    List {
        elems: Slice<ExprId>,
        closed: bool,
    },
    /// Only as a list element.
    Comprehension(Comprehension),
    /// `...` or `...T`, only as a list element.
    Ellipsis(Option<ExprId>),
    /// `(x)`
    Paren(ExprId),
    /// `x.sel`; for `x."sel"`, `quoted` is set and `sel.name` is the raw literal text.
    Selector {
        x: ExprId,
        sel: Ident,
        quoted: bool,
    },
    /// `x[index]`
    Index {
        x: ExprId,
        index: ExprId,
    },
    /// `x[lo:hi]`
    Slice {
        x: ExprId,
        lo: Option<ExprId>,
        hi: Option<ExprId>,
    },
    /// `f(args)`; `partial` for a trailing `...` (experiment `functions`).
    Call {
        func: ExprId,
        args: Slice<Arg>,
        partial: bool,
    },
    Unary {
        op: UnaryOp,
        x: ExprId,
    },
    Binary {
        op: BinaryOp,
        x: ExprId,
        y: ExprId,
    },
    /// `x?`
    Optional(ExprId),
    /// Postfix `x...`
    Open(ExprId),
    /// Old-style alias `X=expr` (rejected as of language version v0.18.0).
    Alias {
        ident: Ident,
        expr: ExprId,
    },
    Func(Func),
}

/// A parsed file plus the arenas its nodes live in.
#[derive(Clone, Debug, Default)]
pub struct Ast {
    pub file: File,
    /// The file wraps an expression from a stream decoder. Its embedding
    /// keeps the source position of the original document.
    pub embedded_document: bool,
    pub(crate) file_start: u32,
    pub(crate) exprs: Vec<Expr>,
    pub(crate) unclosed: Vec<ExprId>,
    pub(crate) function_starts: Vec<(ExprId, u32)>,
    pub(crate) decls: Vec<Decl>,
    pub(crate) ids: Vec<ExprId>,
    pub(crate) clauses: Vec<Clause>,
    pub(crate) spans: Vec<Span>,
    pub(crate) attrs: Vec<Attribute>,
    pub(crate) args: Vec<Arg>,
    pub(crate) params: Vec<Param>,
    pub(crate) imports: Vec<ImportSpec>,
    pub(crate) symbols: Vec<Box<str>>,
    pub(crate) comment_groups: Vec<CommentGroup>,
    /// (decl, index into `comment_groups`), sorted.
    pub(crate) comment_index: Vec<(DeclId, u32)>,
    /// Sorted (node, start, len) into `node_comment_list`.
    pub(crate) node_comment_index: Vec<(NodeKey, u32, u32)>,
    pub(crate) node_comment_list: Vec<NodeComment>,
    pub(crate) import_decls: Vec<ImportDecl>,
    /// The language version and experiments the file was parsed with.
    pub(crate) experiments: Option<crate::version::FileExperiments>,
    /// Whether the file has the `aliasv2` experiment (by language version or attribute).
    pub(crate) alias_v2: bool,
}

impl Ast {
    /// Byte offset of the first declaration, including file attributes and
    /// the package clause. An empty file starts at zero (Go's `File.Pos`).
    pub fn file_start(&self) -> u32 {
        self.file_start
    }

    /// The experiments that apply to the file and the language version it was parsed at
    /// (Go's `File.Experiment`); empty if parsing stopped before the file's attributes were read.
    pub fn experiments(&self) -> crate::version::FileExperiments {
        self.experiments.clone().unwrap_or_default()
    }

    /// Whether the file has the `aliasv2` experiment (`self`, postfix aliases): language
    /// version v0.18.0 or later, or `@experiment(aliasv2)`.
    pub fn alias_v2(&self) -> bool {
        self.alias_v2
    }

    /// The text of an interned identifier.
    pub fn name(&self, sym: Symbol) -> &str {
        &self.symbols[sym.0 as usize]
    }

    /// Restore the float literals a data decoder supplied in generated source.
    /// A CUE lexer otherwise reads non-finite numbers as identifiers, possibly
    /// with a unary sign. The compiler must check the original literal spelling.
    /// Supply the exact expression spans in increasing source order.
    pub fn mark_float_literals(&mut self, spans: &[Span]) {
        if spans.is_empty() {
            return;
        }
        for expr in &mut self.exprs {
            if spans.binary_search(&expr.span).is_ok() {
                expr.kind = ExprKind::Float;
            }
        }
    }

    /// Names used as expressions. Excludes comments, literal text and selector labels.
    pub fn identifier_expressions(&self) -> impl Iterator<Item = &str> {
        self.exprs.iter().filter_map(|e| match e.kind {
            ExprKind::Ident(sym) => Some(self.name(sym)),
            _ => None,
        })
    }

    /// A recovered struct, list, call or parenthesized expression can have a
    /// source span even when the parser did not find its closing delimiter.
    pub fn is_unclosed(&self, id: ExprId) -> bool {
        self.unclosed.contains(&id)
    }

    /// Byte offset after the delimiter that introduces a function parameter
    /// constraint, default, return type or body. Includes leading whitespace.
    pub fn function_start(&self, id: ExprId) -> Option<u32> {
        self.function_starts
            .binary_search_by_key(&id.0, |(expr, _)| expr.0)
            .ok()
            .map(|i| self.function_starts[i].1)
    }

    /// Number of declarations, including declarations inside struct literals.
    pub fn decl_count(&self) -> usize {
        self.decls.len()
    }

    /// Number of expression nodes.
    pub fn expr_count(&self) -> usize {
        self.exprs.len()
    }
}

impl Index<ExprId> for Ast {
    type Output = Expr;
    fn index(&self, id: ExprId) -> &Expr {
        &self.exprs[id.0 as usize]
    }
}

macro_rules! slice_index {
    ($($t:ty => $f:ident),*) => {$(
        impl Index<Slice<$t>> for Ast {
            type Output = [$t];
            fn index(&self, s: Slice<$t>) -> &[$t] {
                &self.$f[s.range()]
            }
        }
    )*};
}
slice_index!(Decl => decls, ExprId => ids, Clause => clauses, Span => spans,
    Attribute => attrs, Arg => args, Param => params, ImportSpec => imports);
