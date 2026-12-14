//! The compiled intermediate representation.
//!
//! The compiler lowers syntax to this IR with every identifier resolved: a reference names the
//! number of enclosing scopes to walk up ([`Ir::FieldRef::up`]) and the label to look up there,
//! like Go's `adt.FieldReference`. IR nodes live in one [`Program`] arena per runtime (all files
//! of all loaded packages) and are addressed by [`ExprId`]; they are immutable once compiled and
//! shared by every evaluation of the program.

use std::sync::Arc;

use crate::builtin::FuncId;
use crate::kind::Kind;
use crate::label::{Label, Sym};
use crate::num::Num;

/// Index of an IR expression in the [`Program`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ExprId(pub u32);

/// Index of a struct literal in the [`Program`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct StructId(pub u32);

/// Identifies a `let` declaration or clause.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LetId(pub u32);

/// Index of a package in the runtime's package table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PkgId(pub u32);

/// A source position: file and byte offset. `file == u32::MAX` means unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pos {
    pub file: u32,
    pub offset: u32,
}

impl Default for Pos {
    fn default() -> Self {
        Pos::NONE
    }
}

impl Pos {
    pub const NONE: Pos = Pos {
        file: u32::MAX,
        offset: 0,
    };

    pub fn is_none(self) -> bool {
        self.file == u32::MAX
    }
}

/// Field markers and presence (Go `adt.ArcType`), ordered from most to least specific.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub(crate) enum ArcType {
    #[default]
    Member,
    Required,
    Optional,
    /// An arc created by a lookup that no declaration backs (yet).
    NotPresent,
}

impl ArcType {
    #[must_use]
    pub(crate) fn unify(self, o: ArcType) -> ArcType {
        self.min(o)
    }
}

/// Bound and comparison-validator operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BoundOp {
    Lt,
    Le,
    Gt,
    Ge,
    Ne,
    Eq,
    Match,
    NotMatch,
}

impl BoundOp {
    pub(crate) fn token(self) -> &'static str {
        match self {
            BoundOp::Lt => "<",
            BoundOp::Le => "<=",
            BoundOp::Gt => ">",
            BoundOp::Ge => ">=",
            BoundOp::Ne => "!=",
            BoundOp::Eq => "==",
            BoundOp::Match => "=~",
            BoundOp::NotMatch => "!~",
        }
    }
}

/// Binary operators other than `&` and `|`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Match,
    NotMatch,
    And,
    Or,
}

impl BinOp {
    pub(crate) fn token(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Match => "=~",
            BinOp::NotMatch => "!~",
            BinOp::And => "&&",
            BinOp::Or => "||",
        }
    }
}

/// Unary operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum UnOp {
    Neg,
    Pos,
    Not,
}

/// An IR expression.
#[derive(Clone, Debug)]
pub(crate) enum Ir {
    /// `_`
    Top,
    /// `_|_` or a compile error (with message).
    Bottom(Option<Arc<str>>),
    /// Go's `NoShareSentinel` disables sharing without supplying a value.
    NoShare,
    Null,
    Bool(bool),
    Num(Num),
    Str(Arc<str>),
    Bytes(Arc<[u8]>),
    /// `int`, `string`, `number`, ...
    Basic(Kind),
    /// `"a\(x)b"`: `parts.len() == exprs.len() + 1`.
    Interpolation {
        parts: Vec<Arc<str>>,
        exprs: Vec<ExprId>,
        bytes: bool,
    },
    Struct(StructId),
    List {
        elems: Vec<ListElem>,
        /// Open data depends on the creating file, even for a generated slice.
        open_data: bool,
        /// `...` or `...T`: the list is open; `Some(Some(t))` constrains further elements.
        rest: Option<Option<ExprId>>,
    },
    /// An existing host value with its own lexical environment.
    Vertex(crate::store::VertexId),
    /// A field in the `up`-th enclosing scope.
    FieldRef {
        up: u32,
        label: Label,
    },
    /// The label of the field a pattern constraint is applied to (`[X=string]: ...`).
    LabelRef {
        up: u32,
    },
    /// The value of the field a pattern constraint is applied to (`[string]~(K,V)`).
    ValueRef {
        up: u32,
        /// A postfix field alias of a pattern or dynamic field (Go's `DynamicReference`),
        /// not a value alias `f: X=v` (Go's `ValueReference`).
        field_alias: bool,
    },
    /// `x` evaluated in the `up`-th enclosing scope: the label expression of a dynamic field,
    /// shared by the field and the references to its aliases (`(k)~(K,V)`).
    Outer {
        up: u32,
        x: ExprId,
    },
    /// `self`: the struct the expression is evaluated in.
    SelfRef,
    /// A `let` binding in the `up`-th enclosing scope.
    LetRef {
        up: u32,
        id: LetId,
    },
    /// An imported package.
    Import(PkgId),
    /// A builtin function (predeclared or from a package).
    Builtin(FuncId),
    Selector {
        x: ExprId,
        label: Label,
    },
    Index {
        x: ExprId,
        index: ExprId,
    },
    Slice {
        x: ExprId,
        lo: Option<ExprId>,
        hi: Option<ExprId>,
    },
    Call {
        func: ExprId,
        args: Vec<ExprId>,
        /// The label of each argument (`f(a: 1)`, experiment `functions`); empty when none
        /// is labeled.
        labels: Vec<Option<Label>>,
        /// A trailing `...`: a partial application.
        partial: bool,
    },
    /// A function literal or type (experiment `functions`).
    Func(Arc<FuncLit>),
    Unary {
        op: UnOp,
        x: ExprId,
    },
    /// `<x`, `!=x`, `=~x`, ...
    Bound {
        op: BoundOp,
        x: ExprId,
    },
    Binary {
        op: BinOp,
        x: ExprId,
        y: ExprId,
    },
    /// `x & y`
    Unify(ExprId, ExprId),
    /// `a | *b | c`
    Disjunction {
        elems: Vec<(ExprId, bool)>,
        has_defaults: bool,
    },
    /// Postfix `x...`: embed without closedness.
    Open(ExprId),
}

/// A function literal (Go's `adt.Function`): a function value with a body, or a function
/// type without one. Parameter constraints, defaults and the result are compiled in the
/// closure scope; only the body sees the parameters, one scope down.
#[derive(Clone, Debug)]
pub(crate) struct FuncLit {
    pub params: Vec<FuncParam>,
    pub ret: Option<ExprId>,
    pub body: Option<ExprId>,
    /// A bodyless signature ending in `...`, which unification may extend.
    pub open: bool,
}

/// A parameter of a [`FuncLit`] (Go's `adt.FuncParam`).
#[derive(Clone, Debug)]
pub(crate) struct FuncParam {
    /// The name a labeled argument binds by.
    pub label: Option<Label>,
    /// The name the body refers to the parameter by.
    pub local: Option<Label>,
    pub value: Option<ExprId>,
    pub default: Option<ExprId>,
    /// A plain parameter, bound by position (and by label if it has one).
    pub positional: bool,
    /// Required (`a!`), optional (`a?`) or plain.
    pub arc: ArcType,
    /// Go's `FuncParam.Src.Pos()`: the label, else the constraint.
    pub pos: Pos,
}

/// A list literal element.
#[derive(Clone, Debug)]
pub(crate) enum ListElem {
    /// A runtime list literal retains the source elements of a slice.
    Vertex(crate::store::VertexId),
    Expr(ExprId),
    Comprehension(Arc<Comprehension>),
}

/// A struct literal.
#[derive(Clone, Debug, Default)]
pub(crate) struct StructLit {
    pub decls: Vec<Decl>,
    /// `#{...}`
    pub closed: bool,
    /// Language before v0.18: fields declared next to an embedded definition are allowed by it
    /// (no `explicitopen`).
    pub legacy_embed: bool,
}

/// A declaration in a struct literal.
#[derive(Clone, Debug)]
pub(crate) enum Decl {
    Field {
        label: Label,
        arc: ArcType,
        value: ExprId,
    },
    /// `(expr): value` or `"\(x)": value`.
    Dynamic {
        key: ExprId,
        arc: ArcType,
        value: ExprId,
    },
    /// `[filter]: value`
    Pattern {
        filter: ExprId,
        value: ExprId,
    },
    /// `...`
    Ellipsis,
    Embed(ExprId),
    Comprehension(Comprehension),
}

/// `for ... if ... let ... { body }`
#[derive(Clone, Debug)]
pub(crate) struct Comprehension {
    /// Position of the first clause, used for errors in embedded comprehensions.
    pub pos: Pos,
    pub clauses: Vec<Clause>,
    /// The whitespace before each clause in the source, which Go's exporter keeps.
    pub rels: Vec<cuecue_syntax::RelPos>,
    /// The struct literal body.
    pub body: ExprId,
    /// Evaluated in the outer environment if no clause chain yields a value.
    pub fallback: Option<ExprId>,
}

#[derive(Clone, Debug)]
pub(crate) enum Clause {
    Try {
        pos: Pos,
        binding: Option<(Label, ExprId)>,
    },
    For {
        key: Option<Label>,
        value: Label,
        src: ExprId,
        /// Canonical CUE for the source expression, before IR rewrites.
        source: Arc<str>,
        /// Where the clause is written.
        pos: Pos,
    },
    If(ExprId, Pos),
    Let {
        label: Label,
        expr: ExprId,
    },
}

/// A compiled expression and where it came from.
#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub ir: Ir,
    pub pos: Pos,
    /// Original expression in the file at `pos`. Nested operands can share a start offset.
    pub syntax: Option<cuecue_syntax::ExprId>,
}

/// All compiled IR of a runtime.
#[derive(Debug, Default, Clone)]
pub(crate) struct Program {
    /// Each ?-marked reference belongs to its lexically enclosing try expression.
    pub(crate) optional_refs: crate::hash::FxMap<ExprId, Pos>,
    pub(crate) exprs: Vec<Node>,
    pub(crate) structs: Vec<StructLit>,
    /// Let expressions by [`LetId`].
    pub(crate) lets: Vec<ExprId>,
    /// Doc comments and attributes of fields, by the field's value expression.
    pub(crate) meta: crate::hash::FxMap<ExprId, FieldMeta>,
    /// Label positions of fields, by the field's value expression.
    pub(crate) label_pos: crate::hash::FxMap<ExprId, Pos>,
    /// Positions of selectors (`x.sel`), by the selected expression `x` (Go reports errors
    /// there). Kept apart from `label_pos`: an inline struct selected from is not a field.
    pub(crate) sel_pos: crate::hash::FxMap<ExprId, Pos>,
    /// Canonical CUE for compound selector and index operands. Go formats
    /// `x.Source()` for invalid operands, before IR rewrites.
    pub(crate) selector_sources: crate::hash::FxMap<ExprId, Arc<str>>,
    /// Files with `@experiment(shortcircuit)`: there `&&` and `||` skip the right operand
    /// once the left decides; elsewhere both operands are evaluated.
    pub(crate) short_circuit: Vec<u32>,
    /// Files with `@experiment(testing)` (Go's `Experiment().Testing`).
    pub(crate) testing: Vec<u32>,
    /// Files with `@experiment(openlists)`: there a list literal without an ellipsis is
    /// open data, closed only like a struct (by a definition or `close`).
    pub(crate) open_lists: Vec<u32>,
    /// Files evaluated with `explicitopen` (language v0.18 or `@experiment(explicitopen)`),
    /// where `__closeAll` and `__reclose` may be used.
    pub(crate) explicit_open: Vec<u32>,
    /// Predeclared ranges (`int8`), by the conjunction they compile to: Go's `Conjunction`
    /// value, which messages name as one value.
    pub(crate) ranges: crate::hash::FxMap<ExprId, &'static str>,
    // Names for printing (`cue def`); the evaluator never reads these.
    /// Display names and configuration-local serial numbers. `LetId` is
    /// unique across the arena, including earlier builds of the same files.
    let_names: Vec<(Arc<str>, u32)>,
    pub(crate) let_serial: u32,
    /// Where each `let` clause is written (Go's `LetField` source), by [`LetId`].
    pub(crate) let_pos: Vec<Pos>,
    /// The `let` declarations of struct literals: (index in `decls` they precede, let).
    pub(crate) struct_lets: crate::hash::FxMap<StructId, Vec<(u32, LetId)>>,
    /// Value aliases (`a: X={...}`), by the field's value expression.
    pub(crate) value_aliases: crate::hash::FxMap<ExprId, Arc<str>>,
    /// Label aliases of pattern constraints (`[X=string]: v`), by the value expression.
    pub(crate) label_aliases: crate::hash::FxMap<ExprId, Arc<str>>,
    /// Field aliases of pattern constraints (`[string]~(K,V): v`), by the value expression.
    pub(crate) pattern_aliases: crate::hash::FxMap<ExprId, Arc<str>>,
    /// The struct literals of whole files (Go's `StructLit` whose `Src` is an `ast.File`).
    pub(crate) file_lits: crate::hash::FxSet<ExprId>,
    /// The experiments each of [`Program::file_lits`] names (Go's `File.Experiment`), and
    /// whether the file has a package clause (Go's `File.PackageName` is not empty).
    pub(crate) file_heads: crate::hash::FxMap<ExprId, (Vec<String>, bool)>,
    /// Field aliases (`X=a: ...`, `a~X: ...`) of fields with a fixed label, by the field's
    /// value expression.
    pub(crate) field_aliases: crate::hash::FxMap<ExprId, Arc<str>>,
    /// Alias names of [`Ir::LabelRef`] and [`Ir::ValueRef`] expressions, and of
    /// [`Ir::FieldRef`] expressions written as an alias.
    pub(crate) ref_names: crate::hash::FxMap<ExprId, Arc<str>>,
    /// The key and value variables of `for` clauses (features Go's `walk` marks).
    pub(crate) for_vars: Vec<Label>,
    /// Declaration attributes of struct literals: (index in `decls` they precede, name, body).
    pub(crate) struct_attrs: crate::hash::FxMap<StructId, Vec<DeclAttr>>,
    /// Where each of [`Program::struct_attrs`] is written, in the same order.
    pub(crate) struct_attr_pos: crate::hash::FxMap<StructId, Vec<Pos>>,
    /// The doc comment of each of [`Program::struct_attrs`], in the same order; only for
    /// literals where one has a doc comment.
    pub(crate) struct_attr_docs: crate::hash::FxMap<StructId, Vec<Option<Arc<str>>>>,
    /// Source text of literals not written in their plain form: numbers other than decimal
    /// integers (`0x0000FF`, `1_000`, `1.50`, `1e3`), strings other than `"…"` without
    /// escapes, and all bytes, by their [`Ir::Num`], [`Ir::Str`] or [`Ir::Bytes`] expression.
    pub(crate) lit_texts: crate::hash::FxMap<ExprId, Arc<str>>,
    /// Indices in `decls` of struct literals of the declarations written after a blank line
    /// (Go's `token.NewSection`).
    pub(crate) struct_sections: crate::hash::FxMap<StructId, Vec<u32>>,
    /// The struct literals whose first declaration is written after a blank line (such as
    /// the first of a file after its package clause): Go's `token.NewSection` position.
    pub(crate) first_sections: crate::hash::FxSet<StructId>,
    /// The path as imported and any non-default alias, by [`Ir::Import`]. Different
    /// import specs can resolve to the same package.
    pub(crate) import_specs: crate::hash::FxMap<ExprId, (Sym, Option<Arc<str>>)>,
    /// The source text of each [`Ir::Func`].
    pub(crate) func_srcs: crate::hash::FxMap<ExprId, Arc<str>>,
}

/// A declaration attribute of a struct literal: (index in `decls` it precedes, name, body).
pub(crate) type DeclAttr = (u32, Arc<str>, Arc<str>);

/// Doc comment and attributes of a field declaration.
#[derive(Clone, Debug, Default)]
pub(crate) struct FieldMeta {
    pub doc: Option<Arc<str>>,
    /// `(name, body)` of each `@name(body)`.
    pub attrs: Vec<(Arc<str>, Arc<str>)>,
    /// Where each of `attrs` is written.
    pub attr_pos: Vec<Pos>,
    /// Written after a blank line (Go's `token.NewSection`), measured at the doc comment if
    /// there is one; never for the first declaration of a struct.
    pub section: bool,
    /// A doc comment right before the closing brace of the struct whose last declaration
    /// this field is, and whether it follows a blank line.
    pub trailing: Option<(Arc<str>, bool)>,
}

impl Program {
    pub(crate) fn add(&mut self, ir: Ir, pos: Pos) -> ExprId {
        let id = ExprId(u32::try_from(self.exprs.len()).unwrap_or(u32::MAX));
        self.exprs.push(Node {
            ir,
            pos,
            syntax: None,
        });
        id
    }

    /// Preserve source spellings other than canonical decimal integers.
    pub(crate) fn add_number(&mut self, n: Num, text: &str, pos: Pos) -> ExprId {
        let id = self.add(Ir::Num(n), pos);
        let plain =
            text == "0" || (!text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit()));
        if !plain {
            self.lit_texts.insert(id, Arc::from(text));
        }
        id
    }

    pub(crate) fn add_struct(&mut self, s: StructLit) -> StructId {
        let id = StructId(u32::try_from(self.structs.len()).unwrap_or(u32::MAX));
        self.structs.push(s);
        id
    }

    pub(crate) fn add_let(&mut self, e: ExprId, name: &str, pos: Pos) -> LetId {
        let id = LetId(u32::try_from(self.lets.len()).unwrap_or(u32::MAX));
        self.lets.push(e);
        self.let_serial += 1;
        self.let_names.push((Arc::from(name), self.let_serial));
        self.let_pos.push(pos);
        id
    }

    /// The name of a `let`.
    pub(crate) fn let_name(&self, id: LetId) -> &str {
        self.let_names.get(id.0 as usize).map_or("_", |n| &n.0)
    }

    pub(crate) fn let_number(&self, id: LetId) -> u32 {
        self.let_names[id.0 as usize].1
    }

    /// The `let` declarations of a struct literal: (index in `decls` they precede, let).
    pub(crate) fn struct_lets(&self, id: StructId) -> &[(u32, LetId)] {
        self.struct_lets.get(&id).map_or(&[], Vec::as_slice)
    }

    /// The declaration attributes of a struct literal: (index in `decls` they precede, name,
    /// body).
    pub(crate) fn struct_attrs(&self, id: StructId) -> &[DeclAttr] {
        self.struct_attrs.get(&id).map_or(&[], Vec::as_slice)
    }

    /// The doc comment of the `i`th declaration attribute of a struct literal.
    pub(crate) fn struct_attr_doc(&self, id: StructId, i: usize) -> Option<&Arc<str>> {
        self.struct_attr_docs.get(&id)?.get(i)?.as_ref()
    }

    /// The source text of a literal, if not written in its plain form (see `lit_texts`).
    pub(crate) fn lit_text(&self, id: ExprId) -> Option<&str> {
        self.lit_texts.get(&id).map(|n| &**n)
    }

    /// The indices in `decls` of a struct literal's declarations written after a blank line.
    pub(crate) fn struct_sections(&self, id: StructId) -> &[u32] {
        self.struct_sections.get(&id).map_or(&[], Vec::as_slice)
    }

    /// The import name written for an [`Ir::Import`], if it differs from the default name.
    pub(crate) fn import_alias(&self, id: ExprId) -> Option<&str> {
        self.import_specs.get(&id)?.1.as_deref()
    }

    /// The source text of a function literal.
    pub(crate) fn func_src(&self, id: ExprId) -> &str {
        self.func_srcs.get(&id).map_or("func()", |s| s)
    }

    /// The alias name a [`Ir::LabelRef`] or [`Ir::ValueRef`] was written as.
    pub(crate) fn ref_name(&self, id: ExprId) -> Option<&str> {
        self.ref_names.get(&id).map(|n| &**n)
    }

    pub(crate) fn ir(&self, id: ExprId) -> &Ir {
        &self.exprs[id.0 as usize].ir
    }

    pub(crate) fn pos(&self, id: ExprId) -> Pos {
        self.exprs[id.0 as usize].pos
    }

    /// The position of the selector applied to `x` (see `sel_pos`); else `x`'s own.
    pub(crate) fn sel_pos(&self, x: ExprId) -> Pos {
        self.sel_pos.get(&x).copied().unwrap_or_else(|| self.pos(x))
    }

    /// The position of the label declaring field value `value`; else the expression's own
    /// position.
    pub(crate) fn label_pos(&self, id: ExprId) -> Pos {
        self.label_pos
            .get(&id)
            .copied()
            .unwrap_or_else(|| self.pos(id))
    }

    pub(crate) fn strukt(&self, id: StructId) -> &StructLit {
        &self.structs[id.0 as usize]
    }

    pub(crate) fn let_expr(&self, id: LetId) -> ExprId {
        self.lets[id.0 as usize]
    }
}
