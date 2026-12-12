//! Values as CUE syntax: the conjuncts as written (Go's `Value.Source`) and the merged
//! definition form `cue def` prints (Go's `internal/core/export` in def mode).

use crate::inspect::{Attr, Constraint, Literal};
use cuecue_syntax::RelPos;
use std::collections::{HashMap, HashSet};

use crate::ir::{
    ArcType, BoundOp, Clause as IrClause, Decl as IrDecl, ExprId, Ir, LetId, ListElem, Pos, UnOp,
};
use crate::kind::Kind;
use crate::label::Label;
use crate::num::{Num, parse_literal};
use crate::runtime::Runtime;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};

mod arcs;
mod drop;

/// A CUE expression, as written or as [`Runtime::def_syntax`] merges it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Expr {
    /// `_`
    Top,
    /// `_|_`
    Bottom,
    /// `_|_` written in the source, or a compile error: printed `_|_ // message`.
    Error(String),
    Null,
    Bool(bool),
    Num(Num),
    /// A number literal as written when not a plain decimal integer (`0x0000FF`, `1.50`).
    NumText(Num, String),
    String(String),
    Bytes(Vec<u8>),
    /// A string or bytes literal as written when not a plain `"…"` (`"a\n"`, `#"x"#`,
    /// `'b'`), as Go's export keeps it.
    LitText(String),
    /// A basic type: `int`, `string`, `int | string`.
    Kind(Kind),
    /// A predeclared sized type as written: `int32`, `uint8`, `float64`.
    Type(&'static str),
    /// `"a\(x)b"`: `parts.len() == exprs.len() + 1`.
    Interpolation {
        parts: Vec<String>,
        exprs: Vec<Expr>,
        bytes: bool,
    },
    Struct(Vec<Decl>),
    List {
        elems: Vec<Elem>,
        /// `...` (`Some(None)`) or `...T`.
        rest: Option<Option<Box<Expr>>>,
    },
    /// A field, alias or comprehension variable.
    Ident(String),
    /// A reference to a field, printed as the identifier: the number keys it in the links of
    /// [`Runtime::def_file_links`].
    Ref(String, u32),
    /// An imported package, by import path (`strings`, `mod.test/a/pkg:x`).
    Import(String),
    /// An imported package with the name written in its import spec (`import _s "strings"`):
    /// import path, name.
    ImportAs(String, String),
    /// A builtin function, qualified with its import path (`len`, `encoding/json.Marshal`).
    Builtin(String),
    Selector(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
    Call(Box<Expr>, Vec<Expr>),
    /// `-x`, `+x`, `!x`.
    Unary(&'static str, Box<Expr>),
    /// `<x`, `>=x`, `!=x`, `=~x`, ...
    Bound(&'static str, Box<Expr>),
    /// `x + y`, `x == y`, `x && y`, ...
    Binary(&'static str, Box<Expr>, Box<Expr>),
    /// `a & b & c`
    And(Vec<Expr>),
    /// `a | *b`: each term and whether it is marked default.
    Or(Vec<(Expr, bool)>),
    /// `x...`
    Open(Box<Expr>),
    /// A function literal or type, as its source text (Go exports a function literal by
    /// re-parsing its formatted source).
    Func(String),
    /// `X=value`: an old-style value alias, for targets before language version v0.18.0
    /// (see [`Runtime::def_file_for`]).
    Alias(String, Box<Expr>),
}

/// A declaration of a struct literal.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Decl {
    Field {
        /// The label as a selector (`a`, `#A`, `"a b"`).
        label: String,
        /// The field's alias (`a~(X)`, or `X=a` before language version v0.18.0).
        alias: Option<String>,
        optional: bool,
        required: bool,
        value: Expr,
        doc: Option<String>,
        attrs: Vec<Attr>,
        /// Doc comments right before the closing brace of a struct this field ends, each with
        /// whether it follows a blank line; they print after the field (Go's `extractDocs`).
        trailing: Vec<(String, bool)>,
        /// The number keying the field in the links of [`Runtime::def_file_links`], if a
        /// reference may point at it.
        link: Option<u32>,
    },
    /// `(key): value`
    Dynamic {
        key: Expr,
        optional: bool,
        required: bool,
        value: Expr,
    },
    /// `[filter]: value`, with the alias `alias` of the label (`[X=filter]`) and the
    /// postfix field alias `field_alias` (`[filter]~(K,V)`).
    Pattern {
        filter: Expr,
        value: Expr,
        alias: Option<String>,
        field_alias: Option<String>,
    },
    /// `...`
    Ellipsis,
    Embed(Expr),
    Comprehension {
        clauses: Vec<Clause>,
        /// The whitespace before each clause in the source.
        rels: Vec<RelPos>,
        body: Expr,
    },
    /// `let name = value`
    Let {
        name: String,
        value: Expr,
    },
    /// A declaration attribute `@name(body)`, with the doc comment written before it.
    Attr {
        attr: Attr,
        doc: Option<String>,
    },
    /// A blank line before the next declaration, kept from the source like Go does: before
    /// a commented or aliased field written after one.
    Blank,
}

/// A list literal element.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Elem {
    Expr(Expr),
    Comprehension {
        clauses: Vec<Clause>,
        /// The whitespace before each clause in the source.
        rels: Vec<RelPos>,
        body: Expr,
    },
}

/// A comprehension clause.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Clause {
    For {
        key: Option<String>,
        value: String,
        source: Expr,
    },
    If(Expr),
    Let {
        name: String,
        value: Expr,
    },
}

impl Expr {
    /// Calls `f` on this expression and every expression inside it.
    pub fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Interpolation { exprs, .. } => exprs.iter().for_each(|e| e.walk(f)),
            Expr::Struct(ds) => ds.iter().for_each(|d| d.walk(f)),
            Expr::List { elems, rest } => {
                for e in elems {
                    match e {
                        Elem::Expr(e) => e.walk(f),
                        Elem::Comprehension { clauses, body, .. } => {
                            for c in clauses {
                                c.walk(f);
                            }
                            body.walk(f);
                        }
                    }
                }
                if let Some(Some(r)) = rest {
                    r.walk(f);
                }
            }
            Expr::Selector(x, _)
            | Expr::Unary(_, x)
            | Expr::Bound(_, x)
            | Expr::Open(x)
            | Expr::Alias(_, x) => {
                x.walk(f);
            }
            Expr::Index(x, y) | Expr::Binary(_, x, y) => {
                x.walk(f);
                y.walk(f);
            }
            Expr::Slice(x, lo, hi) => {
                x.walk(f);
                lo.iter().chain(hi).for_each(|e| e.walk(f));
            }
            Expr::Call(x, args) => {
                x.walk(f);
                for e in args {
                    e.walk(f);
                }
            }
            Expr::And(xs) => xs.iter().for_each(|e| e.walk(f)),
            Expr::Or(xs) => xs.iter().for_each(|(e, _)| e.walk(f)),
            _ => {}
        }
    }
}

impl Decl {
    fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        match self {
            Decl::Field { value, .. } | Decl::Embed(value) | Decl::Let { value, .. } => {
                value.walk(f);
            }
            Decl::Dynamic { key, value, .. }
            | Decl::Pattern {
                filter: key, value, ..
            } => {
                key.walk(f);
                value.walk(f);
            }
            Decl::Comprehension { clauses, body, .. } => {
                for c in clauses {
                    c.walk(f);
                }
                body.walk(f);
            }
            Decl::Ellipsis | Decl::Attr { .. } | Decl::Blank => {}
        }
    }
}

impl Clause {
    fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        match self {
            Clause::For { source, .. } => source.walk(f),
            Clause::If(e) | Clause::Let { value: e, .. } => e.walk(f),
        }
    }
}

/// Predeclared sized types (the compiler expands them to `kind & >=lo & <=hi`).
const RANGES: &[(&str, &str, Option<&str>)] = &[
    ("rune", "0", Some("1114111")),
    ("int8", "-128", Some("127")),
    ("int16", "-32768", Some("32767")),
    ("int32", "-2147483648", Some("2147483647")),
    ("int64", "-9223372036854775808", Some("9223372036854775807")),
    (
        "int128",
        "-170141183460469231731687303715884105728",
        Some("170141183460469231731687303715884105727"),
    ),
    ("uint", "0", None),
    ("uint8", "0", Some("255")),
    ("uint16", "0", Some("65535")),
    ("uint32", "0", Some("4294967295")),
    ("uint64", "0", Some("18446744073709551615")),
    (
        "uint128",
        "0",
        Some("340282366920938463463374607431768211455"),
    ),
    (
        "float32",
        "-3.40282346638528859811704183484516925440e+38",
        Some("3.40282346638528859811704183484516925440e+38"),
    ),
    (
        "float64",
        "-1.797693134862315708145274237317043567981e+308",
        Some("1.797693134862315708145274237317043567981e+308"),
    ),
];

fn lit_expr(l: Literal) -> Expr {
    match l {
        Literal::Null => Expr::Null,
        Literal::Bool(b) => Expr::Bool(b),
        Literal::Num(n) => Expr::Num(n),
        Literal::String(s) => Expr::String(s),
        Literal::Bytes(b) => Expr::Bytes(b),
    }
}

/// The predeclared range type that `int` (`int`) or no kind (`number`) and the constraints
/// `cs` spell (Go's `compile.MatchBuiltinRange`): `int & >=0` is `uint`.
fn builtin_range(cs: &[Constraint], int: bool, number: bool) -> Option<&'static str> {
    if !int && !number {
        return None;
    }
    let (mut lo, mut hi) = (None, None);
    for c in cs {
        match c {
            Constraint::Bound {
                op: ">=",
                value: Literal::Num(n),
            } if lo.is_none() => lo = Some(n),
            Constraint::Bound {
                op: "<=",
                value: Literal::Num(n),
            } if hi.is_none() => hi = Some(n),
            _ => return None,
        }
    }
    let lo = lo?;
    let same = |n: &Num, s: &str| {
        parse_literal(s).is_ok_and(|m| m.compare(n) == std::cmp::Ordering::Equal)
    };
    RANGES
        .iter()
        .find(|(name, l, h)| {
            name.starts_with("float") != int
                && same(lo, l)
                && match (h, hi) {
                    (None, None) => true,
                    (Some(h), Some(n)) => same(n, h),
                    _ => false,
                }
        })
        .map(|(n, ..)| *n)
}

/// The identity of a value for self-contained export: where its path starts (a package
/// root, or the source expressions of a computed value) and the labels from there. Go's
/// exporter tracks vertices; with structure sharing a computed value is one vertex there,
/// while resolving it here makes a new one each time, so the path stands in for it.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Origin {
    Vertex(VertexId),
    Exprs(Vec<ExprId>),
}

/// A field of merged literals: label, arc type, and the value expressions with the
/// environment of their literal, in declaration order.
type MergedField = (Label, ArcType, Vec<(ExprId, EnvId)>);

/// Collected conjuncts of one value in def mode (Go's `conjuncts`).
#[derive(Default)]
struct Merge {
    values: Vec<Conjunct>,
    conjuncts: Vec<Expr>,
    embeds: Vec<Expr>,
    /// label, arc type, value expressions with the environment of their literal, in
    /// declaration order.
    fields: Vec<MergedField>,
    ellipsis: bool,
    structs: usize,
    /// The field labels of each merged literal that has fields, for their order (Go's
    /// `extractFeatures(e.structs)`).
    fronts: Vec<Vec<Label>>,
    /// `let` declarations of the merged literals, in order.
    lets: Vec<(LetId, EnvId)>,
    /// Declaration attributes of the merged literals with their doc comments, in order.
    attrs: Vec<(Attr, Option<String>)>,
    /// The declarations of files too complex to merge, spliced in rather than embedded, as
    /// files share the package scope (Go's `conjuncts.decls`).
    decls: Vec<Decl>,
}

/// A `let` that [`Runtime::def_file`] hoisted out of the exported value for references that
/// leave it (Go's self-contained export). It prints after the value as
/// `//cue:path: <pkg>.<path>` and `let <name> = <value>`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Hoisted {
    pub name: String,
    /// The package of the referenced value as an import key ([`Expr::Import`]), if imported.
    pub pkg: Option<String>,
    /// The selectors of the referenced value from its package root (`x`, `#K`, `a.b`).
    pub path: String,
    pub value: Expr,
}

struct Hoist {
    v: VertexId,
    name: String,
    /// The value is closed: it is wrapped as `{#x: value}` and referenced as `NAME.#x`.
    def: bool,
    pkg: Option<String>,
}

/// The pivot of a `cue eval` export (see [`Runtime::eval_pivot`]).
pub struct PivotSession {
    piv: Option<Pivot>,
    root: VertexId,
    postfix: bool,
}

impl std::fmt::Debug for PivotSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PivotSession")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// Self-contained export state (Go's `pivotter`).
struct Pivot {
    /// References leaving the root are external (the root is not a package root).
    nested: bool,
    /// References into imported non-builtin packages are external.
    inline_imports: bool,
    /// The first pass only counts the uses of each external value.
    counting: bool,
    counts: HashMap<VertexId, u32>,
    counted: HashSet<ExprId>,
    /// What each reference was found to stand for (Go's `refMap`, keyed by the resolver):
    /// written again in an exporter frame, where it does not resolve, it stands for the same.
    refs: HashMap<ExprId, VertexId>,
    /// The values being exported (the root, inlined and hoisted values): references into
    /// them stay as written.
    scopes: Vec<VertexId>,
    hoisted: Vec<Hoist>,
    /// The hoisted value being printed (Go's `exporting`).
    exporting: Option<VertexId>,
    /// The first vertex seen for each value identity ([`Origin`] and labels).
    canon: HashMap<(Origin, Vec<Label>), VertexId>,

    /// Labels of the exported value and the hoisted ones, which hoisted names avoid (Go's
    /// `markUsedFeatures`).
    used: HashSet<String>,
    in_def: u32,
    in_expr: u32,
    /// The vertex of the environments of literal frames, which have no vertex here.
    dummy: VertexId,
}

/// Syntax conversion, self-contained when `piv` is set.
struct Syn<'r> {
    rt: &'r mut Runtime,
    piv: Option<Pivot>,
    /// Vertices being merged into the output, to report a structural cycle rather than
    /// expand it.
    merging: HashSet<VertexId>,
    /// Aliases print in the postfix form (`a~(X)`, `let X = self`), as from language
    /// version v0.18.0, rather than as `X=`.
    postfix: bool,
    /// The value aliases being exported: the name in the source and in the output.
    aliases: Vec<(String, String)>,
    /// Names the output already uses, which value alias names avoid (Go's
    /// `usedFeature`); computed when first needed.
    used: Option<HashSet<String>>,
    /// The value being exported.
    root: Option<VertexId>,
    links: Links,
    /// The structs being exported that merge several files into one scope (Go's frames
    /// with `mergesFiles`), innermost last.
    files: Vec<FileScope>,
}

/// A struct that merges files (Go's `mergesFiles` frame): the aliases and `let`s of the
/// files are in one scope, so they are given names unique in the output.
/// A `let` of a merged file, the environment it is declared in, and its name and value
/// once referenced.
type FileLet = (LetId, EnvId, Option<(String, Expr)>);

struct FileScope {
    /// The merged value.
    node: Option<VertexId>,
    /// The names given to the field aliases of the files, by the field's value (Go's
    /// `prepareAliasedField` with `fileAliasName`).
    aliases: HashMap<ExprId, String>,
    /// The `let`s of the files, in order, with the environment they are declared in, and
    /// their name and value once referenced (Go's `markLetAlias`).
    lets: Vec<FileLet>,
}

/// What a reference of [`Runtime::def_file_links`] points at, as Go's exporter links
/// `ast.Ident.Node` for `astutil.Sanitize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkTarget {
    /// The value of the field with this [`Decl::Field`] `link`.
    Value(u32),
    /// The field with this `link` itself: one bound by an alias.
    Field(u32),
}

/// Go's exporter `references`: the fields and reference identifiers of the output, linked
/// as they are made (`linkField`, `linkIdentifier`).
#[derive(Default)]
struct Links {
    fields: u32,
    refs: u32,
    /// By vertex: the field linked first, and the references waiting for a field.
    by_vertex: HashMap<VertexId, (Option<u32>, Vec<u32>)>,
    /// References to an aliased field not made yet, by the field's arc (Go's
    /// `lookupFieldAlias`).
    aliased: HashMap<VertexId, Vec<u32>>,
    /// The first aliased field made for each arc.
    made: HashMap<VertexId, u32>,
    out: HashMap<u32, LinkTarget>,
    /// The vertex of the scopes without one (Go's `empty`).
    empty: Option<VertexId>,
    /// Go's `exporter.node()`: the vertex of the innermost frame, if any.
    node: Option<VertexId>,
    /// Go's `frame.spliced`: the fields of the innermost frame are those of a file.
    spliced: bool,
    /// The next struct literal stands for Go's `mergeValues` of `node`: each of its fields
    /// is linked as `node`'s arc.
    merged: bool,
}

impl Links {
    fn new_ref(&mut self) -> u32 {
        self.refs += 1;
        self.refs - 1
    }

    /// Go's `linkIdentifier`.
    fn ident(&mut self, v: VertexId, r: u32) {
        let e = self.by_vertex.entry(v).or_default();
        match e.0 {
            Some(f) => {
                self.out.insert(r, LinkTarget::Value(f));
            }
            None => e.1.push(r),
        }
    }

    /// Go's `linkField` for the field of arc `v`; `aliased` with the arc its alias refers to
    /// if it has a field alias. Returns the field's number.
    fn field(&mut self, v: VertexId, aliased: Option<VertexId>) -> u32 {
        let f = self.fields;
        self.fields += 1;
        match self.by_vertex.get_mut(&v) {
            None => {
                self.by_vertex.insert(v, (Some(f), Vec::new()));
            }
            Some(e) => {
                for r in e.1.drain(..) {
                    self.out.insert(r, LinkTarget::Value(f));
                }
            }
        }
        if let Some(a) = aliased {
            for r in self.aliased.remove(&a).unwrap_or_default() {
                self.out.insert(r, LinkTarget::Field(f));
            }
            self.made.entry(a).or_insert(f);
        }
        f
    }

    /// A reference to the field of arc `v` by its field alias (a value alias is not linked,
    /// as Go's `ValueReference`).
    fn alias(&mut self, v: VertexId, r: u32) {
        match self.made.get(&v) {
            Some(&f) => {
                self.out.insert(r, LinkTarget::Field(f));
            }
            None => self.aliased.entry(v).or_default().push(r),
        }
    }
}

impl Runtime {
    /// The evaluated scalar `v` as simplified export prints it (Go's `exporter.value`): its
    /// literal, or its kind and bounds, a predeclared type when they are exactly one
    /// (`int64`, `uint & >0`), and validators.
    pub fn scalar_syntax(&mut self, v: VertexId) -> Expr {
        Syn {
            rt: self,
            piv: None,
            merging: HashSet::new(),
            postfix: true,
            aliases: Vec::new(),
            used: None,
            links: Links::default(),
            files: Vec::new(),
            root: Some(v),
        }
        .value_syntax(v)
    }

    /// The conjuncts of `v` as written (Go's `Value.Source`, one per conjunct): `k: #D & {h:
    /// 1}` gives `[And([#D, {h: 1}])]`. References keep their names, struct literals all their
    /// declarations, `let`s included.
    pub fn syntax(&mut self, v: VertexId) -> Vec<Expr> {
        let cs = self.eng.store.v(v).conjuncts.clone();
        let mut s = Syn {
            rt: self,
            piv: None,
            merging: HashSet::new(),
            postfix: true,
            aliases: Vec::new(),
            used: None,
            links: Links::default(),
            files: Vec::new(),
            root: Some(v),
        };
        cs.into_iter()
            .map(|c| match c.expr {
                ConjExpr::Expr(e) => s.ir_syntax(e, c.env, 0),
                ConjExpr::Value(_) => {
                    let t = s.rt.remake_conjunct(c);
                    s.value_syntax(t)
                }
            })
            .collect()
    }

    /// An incomplete value as `cue eval` prints it (Go's fallback to expression mode in
    /// `export.vertex`): its leaf conjuncts, conjunctions split, ordered by the kind of
    /// expression and then position (Go's `cmpConjuncts`), each exported on its own and
    /// joined by `&`.
    pub fn leaf_syntax_for(&mut self, v: VertexId, postfix_aliases: bool) -> Expr {
        let leaves = self.leaf_conjuncts_sorted(v);
        let mut s = Syn {
            rt: self,
            piv: None,
            merging: HashSet::new(),
            postfix: postfix_aliases,
            aliases: Vec::new(),
            used: None,
            links: Links::default(),
            files: Vec::new(),
            root: Some(v),
        };
        s.leaf_join(leaves)
    }

    /// The leaf conjuncts of `v`, conjunctions split, in Go's `cmpConjuncts` order.
    fn leaf_conjuncts_sorted(&mut self, v: VertexId) -> Vec<Conjunct> {
        let mut leaves = Vec::new();
        let mut todo: Vec<Conjunct> = self.eng.store.v(v).conjuncts.clone();
        todo.reverse();
        while let Some(c) = todo.pop() {
            if let ConjExpr::Expr(e) = c.expr
                && let Ir::Unify(x, y) = *self.eng.prog.ir(e)
            {
                for x in [y, x] {
                    todo.push(Conjunct {
                        expr: ConjExpr::Expr(x),
                        ..c.clone()
                    });
                }
                continue;
            }
            leaves.push(c);
        }
        let order = |rt: &Self, c: &Conjunct| -> (u32, Option<crate::ir::Pos>) {
            let ConjExpr::Expr(e) = c.expr else {
                return (100, None);
            };
            let k = match rt.eng.prog.ir(e) {
                Ir::Top => 0,
                Ir::Basic(_) => 1,
                Ir::FieldRef { .. } => 2,
                Ir::Null | Ir::Bool(_) | Ir::Num(_) | Ir::Str(_) | Ir::Bytes(_) => 10,
                Ir::Bound { .. } => 20,
                Ir::Struct(_) | Ir::List { .. } => 500,
                Ir::Bottom(_) => 100,
                _ => 25,
            };
            let p = rt.eng.prog.pos(e);
            (k, (!p.is_none()).then_some(p))
        };
        // Go compares positions only when both have one; the sort is stable.
        leaves.sort_by(|a, b| {
            let ((ka, pa), (kb, pb)) = (order(self, a), order(self, b));
            ka.cmp(&kb).then_with(|| match (pa, pb) {
                (Some(pa), Some(pb)) => pa.cmp(&pb),
                _ => std::cmp::Ordering::Equal,
            })
        });
        leaves
    }
}

impl Syn<'_> {
    /// Exports the values hoisted so far, and those they hoist in turn (Go's
    /// `completePivot`).
    fn export_hoisted(&mut self) -> Vec<Hoisted> {
        let s = self;
        let mut lets = Vec::new();
        let mut i = 0;
        while let Some((hv, name, def, pkg)) = s
            .piv
            .as_ref()
            .and_then(|p| p.hoisted.get(i))
            .map(|h| (h.v, h.name.clone(), h.def, h.pkg.clone()))
        {
            i += 1;
            if let Some(p) = &mut s.piv {
                p.scopes.push(hv);
                p.exporting = Some(hv);
                (p.in_def, p.in_expr) = (0, 0);
            }
            let cs = s.rt.eng.store.v(hv).conjuncts.clone();
            let mut value = s.merge(cs, Some(hv), 0);
            if let Some(p) = &mut s.piv {
                p.scopes.pop();
            }
            if def {
                value = Expr::Struct(vec![field("#x".into(), value)]);
            }
            let mut labels = Vec::new();
            let mut x = hv;
            // Up to the root, or to a computed value (not an arc of its parent).
            while let Some(p) = s.rt.eng.store.v(x).parent
                && s.rt.eng.store.v(s.rt.eng.store.deref(p)).arcs.contains(&x)
            {
                labels.push(s.rt.eng.store.v(x).label);
                x = p;
            }
            labels.reverse();
            let path = s.rt.path_string(&labels);
            lets.push(Hoisted {
                name,
                pkg,
                path,
                value,
            });
        }
        lets
    }

    /// Go's expression-mode fallback for an incomplete value: each leaf conjunct exported
    /// on its own, joined by `&`.
    fn leaf_join(&mut self, leaves: Vec<Conjunct>) -> Expr {
        let s = self;
        let mut seen = Vec::new();
        let mut out = Vec::new();
        for c in leaves {
            let x = match c.expr {
                ConjExpr::Expr(e) => {
                    if seen.contains(&e) {
                        continue;
                    }
                    seen.push(e);
                    // Go's `expr`: a struct literal is merged on its own.
                    if matches!(s.rt.eng.prog.ir(e), Ir::Struct(_)) {
                        s.merge(vec![c], None, 0)
                    } else {
                        s.ir_syntax(e, c.env, 0)
                    }
                }
                ConjExpr::Value(_) => {
                    let t = s.rt.remake_conjunct(c);
                    s.value_syntax(t)
                }
            };
            out.push(x);
        }
        if out.len() == 1 {
            out.pop().unwrap_or(Expr::Top)
        } else {
            Expr::And(out)
        }
    }
}

impl Runtime {
    fn remake_conjunct(&mut self, c: Conjunct) -> VertexId {
        let t = self.eng.store.new_vertex(Label::index(0), None);
        let tx = self.eng.store.vm(t);
        tx.arc_type = ArcType::Member;
        tx.conjuncts.push(c);
        t
    }

    /// `v` as `cue def` prints it (Go's export in def mode): literal structs are merged field
    /// by field, self-contained values (`int`, `>=0`, `5`) unified and printed evaluated, and
    /// everything else (references, calls, disjunctions, comprehensions) kept as written:
    /// `x: #Def & {5}`, `w: widget.#Widget & {model: "r"}`.
    pub fn def_syntax(&mut self, v: VertexId) -> Expr {
        self.def_syntax_for(v, true)
    }

    /// [`Runtime::def_syntax`] for a target language version: `postfix_aliases` from
    /// v0.18.0 on, else aliases print as `X=` (Go's `Profile.TargetLanguageVersion`).
    pub fn def_syntax_for(&mut self, v: VertexId, postfix_aliases: bool) -> Expr {
        // Go's `Profile.Def` evaluates in an `OpContext` of its own.
        self.eng.new_op_context();
        self.def_syntax_links(v, postfix_aliases).0
    }

    fn def_syntax_links(&mut self, v: VertexId, postfix_aliases: bool) -> (Expr, Links) {
        let cs = self.eng.store.v(v).conjuncts.clone();
        let mut s = Syn {
            rt: self,
            piv: None,
            merging: HashSet::new(),
            postfix: postfix_aliases,
            aliases: Vec::new(),
            used: None,
            links: Links::default(),
            files: Vec::new(),
            root: Some(v),
        };
        let x = s.merge(cs, Some(v), 0);
        (x, s.links)
    }

    /// `v` as the file `cue def` prints (Go's `export.Def`): the declarations of
    /// [`Runtime::def_syntax`], self-contained when `v` is not a package root (`cue def -e x`)
    /// or `inline_imports` is set (`--inline-imports`). References that leave `v` (or point
    /// into imported non-builtin packages) are inlined when used once or simple, and
    /// otherwise hoisted into the returned `let`s. A value given as a single reference
    /// (`-e x`) is the referenced value. A closed struct is wrapped as `_#def; _#def: {...}`.
    pub fn def_file(&mut self, v: VertexId, inline_imports: bool) -> (Vec<Decl>, Vec<Hoisted>) {
        self.def_file_for(v, inline_imports, true)
    }

    /// [`Runtime::def_file`] for a target language version: `postfix_aliases` from v0.18.0
    /// on, else aliases print as `X=` (Go's `Profile.TargetLanguageVersion`).
    pub fn def_file_for(
        &mut self,
        v: VertexId,
        inline_imports: bool,
        postfix_aliases: bool,
    ) -> (Vec<Decl>, Vec<Hoisted>) {
        let (decls, lets, _) = self.def_file_links(v, inline_imports, postfix_aliases);
        (decls, lets)
    }

    /// [`Runtime::def_file_for`] with what its references point at, as Go's exporter links
    /// them for `astutil.Sanitize`: each [`Expr::Ref`] number that is linked, with its
    /// target. A reference is linked to the value of the field made for the arc it resolves
    /// to, or, written as an alias, to the aliased field.
    pub fn def_file_links(
        &mut self,
        v: VertexId,
        inline_imports: bool,
        postfix_aliases: bool,
    ) -> (Vec<Decl>, Vec<Hoisted>, Vec<(u32, LinkTarget)>) {
        let root = self.export_root(v);
        self.file_links(root, inline_imports, postfix_aliases, false)
    }

    /// The experiments the files among `v`'s conjuncts name, and whether one of them has a
    /// package clause (Go's export `carriedExperiments` and `packageName`).
    pub fn file_experiments(&self, v: VertexId) -> (Vec<String>, bool) {
        let mut names = Vec::new();
        let mut package = false;
        for c in &self.eng.store.v(v).conjuncts {
            if let ConjExpr::Expr(e) = c.expr
                && let Some((n, p)) = self.eng.prog.file_heads.get(&e)
            {
                names.extend(n.iter().cloned());
                package |= p;
            }
        }
        (names, package)
    }

    /// An incomplete value as `cue eval` prints it (Go's `Profile.Vertex` falling back to
    /// expressions): its leaf conjuncts joined by `&` (see [`Runtime::leaf_syntax_for`]),
    /// with the `let`s hoisted for references that leave it.
    pub fn eval_file_links(
        &mut self,
        v: VertexId,
        inline_imports: bool,
        postfix_aliases: bool,
    ) -> (Vec<Decl>, Vec<Hoisted>, Vec<(u32, LinkTarget)>) {
        let root = self.resolved(v);
        self.file_links(root, inline_imports, postfix_aliases, true)
    }

    fn file_links(
        &mut self,
        root: VertexId,
        inline_imports: bool,
        postfix_aliases: bool,
        leaves: bool,
    ) -> (Vec<Decl>, Vec<Hoisted>, Vec<(u32, LinkTarget)>) {
        // Go's `Profile.Def` evaluates in an `OpContext` of its own.
        self.eng.new_op_context();
        let pivot = self.eng.store.v(root).parent.is_some();
        let closed = self.rec_closed(root);
        let mut lets = Vec::new();
        let (body, links) = if pivot || inline_imports {
            let piv = self.new_pivot(root, pivot, inline_imports, closed);
            let cs = self.eng.store.v(root).conjuncts.clone();
            let lv = if leaves {
                self.leaf_conjuncts_sorted(root)
            } else {
                Vec::new()
            };
            let mut s = Syn {
                rt: self,
                piv: Some(piv),
                merging: HashSet::new(),
                postfix: postfix_aliases,
                aliases: Vec::new(),
                used: None,
                links: Links::default(),
                files: Vec::new(),
                root: Some(root),
            };
            if leaves {
                s.leaf_join(lv.clone());
            } else {
                s.merge(cs.clone(), Some(root), 0);
            }
            if let Some(p) = &mut s.piv {
                p.counting = false;
                p.counted.clear();
                p.hoisted.clear();
            }
            s.links = Links::default();
            let body = if leaves {
                s.leaf_join(lv)
            } else {
                s.merge(cs, Some(root), 0)
            };
            lets = s.export_hoisted();
            (body, s.links)
        } else if leaves {
            (
                self.leaf_syntax_for(root, postfix_aliases),
                Links::default(),
            )
        } else {
            self.def_syntax_links(root, postfix_aliases)
        };
        // Go wraps a closed struct unless it embeds a definition (`#D & {...}` still is).
        let embeds_def = matches!(&body, Expr::Struct(ds) if ds.iter().any(|d| matches!(
            d,
            Decl::Embed(Expr::Ident(n) | Expr::Ref(n, _)) if n.starts_with('#') || n.starts_with("_#")
        )));
        // Go's `Profile.Vertex` (eval) does not wrap.
        let decls = if !leaves && closed && !embeds_def && self.kind(root) == Kind::STRUCT {
            vec![
                Decl::Embed(Expr::Ident("_#def".into())),
                field("_#def".into(), body),
            ]
        } else {
            body.into_decls().unwrap_or_else(|e| vec![Decl::Embed(e)])
        };
        let mut links: Vec<_> = links.out.into_iter().collect();
        links.sort_unstable_by_key(|l| l.0);
        (decls, lets, links)
    }

    /// Go's `initPivotter` state for exporting `root`.
    fn new_pivot(
        &mut self,
        root: VertexId,
        nested: bool,
        inline_imports: bool,
        closed: bool,
    ) -> Pivot {
        let dummy = self.eng.store.new_vertex(Label::index(0), None);
        // Go's exporter frames have no node: nothing evaluated there counts.
        self.eng.stat_detached(dummy);
        Pivot {
            nested,
            inline_imports,
            counting: true,
            counts: HashMap::new(),
            counted: HashSet::new(),
            refs: HashMap::new(),
            scopes: vec![root],
            hoisted: Vec::new(),
            exporting: None,
            canon: HashMap::new(),
            used: HashSet::new(),
            in_def: u32::from(closed),
            in_expr: 0,
            dummy,
        }
    }

    /// The pivot of `cue eval` exporting `v` (Go's `Profile.Vertex` with `initPivot`): `None`
    /// for a package root without inlined imports. The incomplete values within `v` are
    /// exported with [`Runtime::leaf_syntax_in`], once to count the references that leave
    /// `v` and, after [`Runtime::pivot_counted`], once more to print them; then
    /// [`Runtime::pivot_lets`] gives the `let`s hoisted.
    pub fn eval_pivot(
        &mut self,
        v: VertexId,
        inline_imports: bool,
        postfix_aliases: bool,
    ) -> Option<PivotSession> {
        let root = self.resolved(v);
        let nested = self.eng.store.v(root).parent.is_some();
        if !nested && !inline_imports {
            return None;
        }
        self.eng.new_op_context();
        let closed = self.rec_closed(root);
        let piv = self.new_pivot(root, nested, inline_imports, closed);
        Some(PivotSession {
            piv: Some(piv),
            root,
            postfix: postfix_aliases,
        })
    }

    /// [`Runtime::leaf_syntax_for`] within the pivot `s`.
    pub fn leaf_syntax_in(&mut self, s: &mut PivotSession, v: VertexId) -> Expr {
        let leaves = self.leaf_conjuncts_sorted(v);
        let mut syn = self.pivot_syn(s);
        let e = syn.leaf_join(leaves);
        s.piv = syn.piv.take();
        e
    }

    /// Ends the counting pass of `s`.
    pub fn pivot_counted(&mut self, s: &mut PivotSession) {
        if let Some(p) = &mut s.piv {
            p.counting = false;
            p.counted.clear();
            p.hoisted.clear();
        }
    }

    /// The `let`s hoisted by the printing pass of `s`.
    pub fn pivot_lets(&mut self, s: &mut PivotSession) -> Vec<Hoisted> {
        let mut syn = self.pivot_syn(s);
        let lets = syn.export_hoisted();
        s.piv = syn.piv.take();
        lets
    }

    fn pivot_syn(&mut self, s: &mut PivotSession) -> Syn<'_> {
        Syn {
            rt: self,
            piv: s.piv.take(),
            merging: HashSet::new(),
            postfix: s.postfix,
            aliases: Vec::new(),
            used: None,
            links: Links::default(),
            files: Vec::new(),
            root: Some(s.root),
        }
    }

    /// The value `cue def -e` exports: the target of a detached single reference, else `v`.
    fn export_root(&mut self, v: VertexId) -> VertexId {
        let x = self.eng.store.v(v);
        if x.parent.is_none()
            && let [c] = x.conjuncts.as_slice()
            && let ConjExpr::Expr(e) = c.expr
            && matches!(
                self.eng.prog.ir(e),
                Ir::FieldRef { .. } | Ir::Selector { .. } | Ir::Index { .. }
            )
            && let Ok(Some(t)) = self.eng.resolve(e, c.env)
        {
            return self.resolved(t);
        }
        self.resolved(v)
    }

    /// Whether `v` is closed recursively in Go's sense: it is or lies in a definition, or is
    /// unified with a reference to one.
    fn rec_closed(&mut self, v: VertexId) -> bool {
        let mut x = Some(self.eng.store.deref(v));
        while let Some(y) = x {
            let vx = self.eng.store.v(y);
            if vx.label.is_def() {
                return true;
            }
            x = vx.parent;
        }
        let cs = self.eng.store.v(v).conjuncts.clone();
        let mut stack: Vec<ExprId> = cs
            .iter()
            .filter_map(|c| match c.expr {
                ConjExpr::Expr(e) => Some(e),
                ConjExpr::Value(_) => None,
            })
            .collect();
        while let Some(e) = stack.pop() {
            match self.eng.prog.ir(e) {
                Ir::Unify(a, b) => stack.extend([*a, *b]),
                Ir::FieldRef { label, .. } | Ir::Selector { label, .. } if label.is_def() => {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Whether `v` lies in `scope` (or is it).
    fn under(&self, v: VertexId, scope: VertexId) -> bool {
        let scope = self.eng.store.deref(scope);
        let mut x = Some(v);
        while let Some(y) = x {
            if self.eng.store.deref(y) == scope {
                return true;
            }
            x = self.eng.store.v(y).parent;
        }
        false
    }
}

/// Whether a declaration attribute is printed: not an injection kind (`@embed`), whose
/// value is part of the output already (Go's `isInjectionKind`).
fn shown(name: &str) -> bool {
    name != "embed"
}

fn field(label: String, value: Expr) -> Decl {
    Decl::Field {
        label,
        alias: None,
        optional: false,
        required: false,
        value,
        doc: None,
        attrs: Vec::new(),
        trailing: Vec::new(),
        link: None,
    }
}

impl Syn<'_> {
    /// A new frame for a literal (fields, list elements, comprehension variables).
    fn frame(&mut self, env: EnvId, v: Option<VertexId>) -> EnvId {
        let v = match (v, &self.piv, self.links.empty) {
            (Some(v), ..) => v,
            (None, Some(p), _) => p.dummy,
            (None, None, Some(e)) => e,
            (None, None, None) => {
                let e = self.rt.eng.store.new_vertex(Label::index(0), None);
                // Go's exporter frames have no node: nothing evaluated there counts.
                self.rt.eng.stat_detached(e);
                self.links.empty = Some(e);
                e
            }
        };
        self.rt.eng.new_env(Some(env), v)
    }

    /// The reference `e` to `label` `up` scopes out, linked as Go's exporter does: to the
    /// field of an alias it is written as, else to the field of the arc it resolves to.
    fn field_ref(&mut self, e: ExprId, env: EnvId, up: u32, label: Label) -> Expr {
        let r = self.links.new_ref();
        let env = self.rt.eng.env_up(env, up);
        let scope = self.rt.eng.store.env(env).vertex;
        self.rt.eng.expand(scope);
        // Go's `Lookup`: the arc of the evaluated scope, its shared value followed.
        let arc = (self.rt.eng.store.arc(scope, label)).map(|a| self.rt.resolved(a));
        match self.rt.eng.prog.ref_name(e) {
            Some(n) => {
                if let Some(a) = arc {
                    self.links.alias(a, r);
                }
                Expr::Ref(self.alias_name(n), r)
            }
            None => {
                if let Some(a) = arc {
                    self.links.ident(a, r);
                }
                Expr::Ref(label.selector(&self.rt.eng.int), r)
            }
        }
    }

    /// `e` as an operand (Go's `innerExpr`): referenced values are inlined only when simple.
    fn inner(&mut self, e: ExprId, env: EnvId, depth: u32) -> Expr {
        if let Some(p) = &mut self.piv {
            p.in_expr += 1;
        }
        let r = self.ir_syntax(e, env, depth);
        if let Some(p) = &mut self.piv {
            p.in_expr -= 1;
        }
        r
    }

    /// The name the source alias `name` is printed as: that of the innermost value alias
    /// being exported, else the name itself (Go keeps it then, failing to resolve rather
    /// than binding to another field).
    fn alias_name(&self, name: &str) -> String {
        self.aliases
            .iter()
            .rev()
            .find(|(s, _)| s == name)
            .map_or_else(|| name.to_owned(), |(_, o)| o.clone())
    }

    /// A name from `base` the output does not use yet (Go's `uniqueAlias`): `base`, else
    /// `base_1`, `base_2`, ... It is used from then on.
    fn unique_alias(&mut self, base: &str) -> String {
        if self.used.is_none() {
            let mut used = HashSet::new();
            if let Some(r) = self.root {
                self.labels_into(r, &mut used);
            }
            // Go's `markUsedFeatures` also counts the names references are written with.
            let prog = &self.rt.eng.prog;
            // The feature Go's `walk` marks for each reference: a field reference's label
            // (also when written with a field alias), a value alias `f: X=v` (a
            // `ValueReference`). A label reference, the field alias of a pattern or dynamic
            // field (a `DynamicReference`) and a let (a let feature) mark none.
            used.extend(
                prog.ref_names
                    .iter()
                    .filter_map(|(e, n)| match prog.ir(*e) {
                        Ir::FieldRef { label, .. } => Some(label.name(&self.rt.eng.int)),
                        Ir::LabelRef { .. }
                        | Ir::LetRef { .. }
                        | Ir::ValueRef {
                            field_alias: true, ..
                        } => None,
                        _ => Some(n.to_string()),
                    }),
            );
            let int = &self.rt.eng.int;
            used.extend(prog.for_vars.iter().map(|l| l.name(int)));
            // A let's feature is not an identifier's, so let names are not taken.
            self.used = Some(used);
        }
        let used = self.used.get_or_insert_default();
        let mut name = base.to_owned();
        let mut i = 0;
        while used.contains(&name) {
            i += 1;
            name = format!("{base}_{i}");
        }
        used.insert(name.clone());
        name
    }

    /// `value` with the value alias `name` bound to it (Go's `bindValueAlias`): `name=value`
    /// before v0.18.0, else a `let name = self` in the struct (wrapping a non-struct value),
    /// left out when nothing refers to it (Go's `filterUnusedLets`).
    fn bind_value_alias(&self, name: String, value: Expr) -> Expr {
        if !self.postfix {
            return Expr::Alias(name, Box::new(value));
        }
        let mut used = false;
        value.walk(&mut |e| {
            if matches!(e, Expr::Ident(n) | Expr::Ref(n, _) if *n == name) {
                used = true;
            }
        });
        if !used {
            return value;
        }
        let let_self = Decl::Let {
            name,
            value: Expr::Ident("self".into()),
        };
        match value.into_decls() {
            Ok(mut ds) => {
                ds.insert(0, let_self);
                Expr::Struct(ds)
            }
            Err(v) => Expr::Struct(vec![let_self, Decl::Embed(v)]),
        }
    }

    fn with_def<T>(&mut self, def: bool, f: impl FnOnce(&mut Self) -> T) -> T {
        if def && let Some(p) = &mut self.piv {
            p.in_def += 1;
        }
        let r = f(self);
        if def && let Some(p) = &mut self.piv {
            p.in_def -= 1;
        }
        r
    }

    /// The replacement of a reference that leaves the exported value (Go's `refExpr`):
    /// the referenced value inlined, or a reference to a hoisted `let`.
    fn pivot_ref(&mut self, e: ExprId, env: EnvId, depth: u32) -> Option<Expr> {
        let p = self.piv.as_ref()?;
        let prog = &self.rt.eng.prog;
        let mut base = e;
        while let Ir::Selector { x, .. } | Ir::Index { x, .. } = prog.ir(base) {
            base = *x;
        }
        let mut known = None;
        let pkg = match prog.ir(base) {
            Ir::FieldRef { up, .. } => {
                let fe = self.rt.eng.env_up(env, *up);
                if !p.nested {
                    return None;
                }
                known = p.refs.get(&e).copied();
                if known.is_none() && self.rt.eng.store.env(fe).vertex == p.dummy {
                    return None;
                }
                None
            }
            Ir::Import(pk) => {
                let entry = self.rt.eng.pkgs.get(pk.0 as usize)?;
                if !p.inline_imports || entry.builtin.is_some() {
                    return None;
                }
                Some(entry.path.clone())
            }
            // A selection from a computed value: `(#b & {x: _}).x`.
            _ if base != e && p.nested => None,
            _ => return None,
        };
        let mut t = match known {
            Some(t) => t,
            None => {
                let t = self.rt.eng.resolve(e, env).ok()??;
                self.rt.resolved(t)
            }
        };
        // Go's `reportDependency` under a top reference: a field of a value computed in
        // place stands for the first rooted value its conjuncts reference.
        if known.is_none() && self.rt.is_detached(t) {
            let cs = self.rt.eng.store.v(t).conjuncts.clone();
            for c in cs {
                let ConjExpr::Expr(x) = c.expr else { continue };
                if !matches!(
                    self.rt.eng.prog.ir(x),
                    Ir::FieldRef { .. } | Ir::Selector { .. } | Ir::Index { .. }
                ) {
                    continue;
                }
                if let Ok(Some(d)) = self.rt.eng.resolve(x, c.env)
                    && !self.rt.is_detached(d)
                {
                    t = self.rt.resolved(d);
                    break;
                }
            }
            // Nothing rooted: Go reports no dependency, and the reference stays as written.
            if self.rt.is_detached(t) {
                return None;
            }
        }
        let t = self.canonical(t);
        if let Some(p) = &mut self.piv {
            p.refs.insert(e, t);
        }
        let p = self.piv.as_ref()?;
        // References into the values being exported stay; one to an inlined value itself
        // is hoisted instead (Go's `inlining` guard for recursive definitions).
        let (root, rest) = p.scopes.split_first()?;
        if self.rt.under(t, *root) || rest.iter().any(|&s| s != t && self.rt.under(t, s)) {
            return None;
        }
        let recursive = rest.contains(&t);
        let Some(p) = &mut self.piv else {
            return None;
        };
        if p.counting {
            if p.counted.insert(e) {
                let n = p.counts.entry(t).or_default();
                *n += 1;
                if *n == 1 && !recursive {
                    // Count the references of the value too (Go's `Recurse`).
                    p.scopes.push(t);
                    let cs = self.rt.eng.store.v(t).conjuncts.clone();
                    self.merge(cs, Some(t), depth + 1);
                    if let Some(p) = &mut self.piv {
                        p.scopes.pop();
                    }
                }
            }
            return Some(Expr::Top);
        }
        let (n, in_def, in_expr) = (p.counts.get(&t).copied().unwrap_or(1), p.in_def, p.in_expr);
        let exporting = p.exporting;
        let closed = self.rt.rec_closed(t);
        let concrete = self.rt.literal(t).is_some() || {
            let x = self.rt.eng.store.v(t);
            x.is_struct || x.is_list
        };
        let x = self.rt.eng.store.v(t);
        let (err, no_arcs) = (x.err.is_some(), x.arcs.is_empty());
        if closed && exporting == Some(t) {
            // A hoisted definition refers to itself by its inner label.
            return Some(Expr::Ident("#x".into()));
        }
        let inline = !recursive
            && (in_def > 0 || !closed)
            && !err
            && (concrete || in_expr == 0)
            && ((n == 1 && in_expr == 0) || (concrete && no_arcs));
        if inline {
            if let Some(p) = &mut self.piv {
                p.scopes.push(t);
            }
            let cs = self.rt.eng.store.v(t).conjuncts.clone();
            let r = self.merge(cs, Some(t), depth + 1);
            if let Some(p) = &mut self.piv {
                p.scopes.pop();
            }
            return Some(r);
        }
        let name = self.hoist(t, closed, pkg);
        Some(if closed {
            Expr::Selector(Box::new(Expr::Ident(name)), "#x".into())
        } else {
            Expr::Ident(name)
        })
    }

    /// The name of the `let` holding `t` (Go's `makeParentPath`): its label, upper case,
    /// made unique against the labels of the output (Go's `uniqueFeature`).
    /// The first vertex seen with the identity of `t` ([`Origin`]).
    fn canonical(&mut self, t: VertexId) -> VertexId {
        let mut labels = Vec::new();
        let mut x = t;
        // Up to the root, or to a computed value (not an arc of its parent).
        while let Some(p) = self.rt.eng.store.v(x).parent
            && self
                .rt
                .eng
                .store
                .v(self.rt.eng.store.deref(p))
                .arcs
                .contains(&x)
        {
            labels.push(self.rt.eng.store.v(x).label);
            x = p;
        }
        labels.reverse();
        let origin = if self.rt.eng.store.v(x).parent.is_none()
            && self.rt.eng.pkgs.iter().any(|p| p.root == Some(x))
        {
            Origin::Vertex(x)
        } else {
            Origin::Exprs(
                self.rt
                    .eng
                    .store
                    .v(x)
                    .conjuncts
                    .iter()
                    .filter_map(|c| match c.expr {
                        ConjExpr::Expr(e) => Some(e),
                        ConjExpr::Value(_) => None,
                    })
                    .collect(),
            )
        };
        let Some(p) = &mut self.piv else { return t };
        *p.canon.entry((origin, labels)).or_insert(t)
    }

    fn hoist(&mut self, t: VertexId, def: bool, pkg: Option<String>) -> String {
        let p = self.piv.as_ref();
        if let Some(h) = p.and_then(|p| p.hoisted.iter().find(|h| h.v == t)) {
            return h.name.clone();
        }
        let x = self.rt.eng.store.v(t);
        let base = if let Some(i) = x.label.as_index().filter(|_| x.parent.is_some()) {
            format!("Index{i}")
        } else {
            let raw = if x.parent.is_some() {
                x.label.name(&self.rt.eng.int)
            } else {
                // A package root: its name.
                pkg.as_deref()
                    .map_or("", |k| k.rsplit([':', '/']).next().unwrap_or(k))
                    .to_owned()
            };
            let s: String = raw
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '$' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let s = s.trim_start_matches('_').to_uppercase();
            if crate::label::is_identifier(&s) {
                s
            } else {
                format!("X{s}")
            }
        };
        if p.is_some_and(|p| p.used.is_empty()) {
            let root = p.and_then(|p| p.scopes.first().copied());
            let mut used = HashSet::new();
            if let Some(r) = root {
                self.labels_into(r, &mut used);
            }
            used.insert(String::new());
            if let Some(p) = &mut self.piv {
                p.used = used;
            }
        }
        let mut used = self
            .piv
            .as_mut()
            .map_or_default(|p| std::mem::take(&mut p.used));
        self.labels_into(t, &mut used);
        let p = self.piv.as_ref();
        let taken =
            |n: &str| used.contains(n) || p.is_some_and(|p| p.hoisted.iter().any(|h| h.name == n));
        let mut name = base.clone();
        let mut i = 0;
        while taken(&name) {
            i += 1;
            name = format!("{base}_{i}");
        }
        if let Some(p) = &mut self.piv {
            p.used = used;
            p.hoisted.push(Hoist {
                v: t,
                name: name.clone(),
                def,
                pkg,
            });
        }
        name
    }

    /// Adds the labels of the fields under `v` to `out`.
    fn labels_into(&mut self, v: VertexId, out: &mut HashSet<String>) {
        let mut seen = HashSet::new();
        let mut stack = vec![v];
        while let Some(x) = stack.pop() {
            let x = self.rt.resolved(x);
            if !seen.insert(x) {
                continue;
            }
            for &a in &self.rt.eng.store.v(x).arcs {
                out.insert(self.rt.eng.store.v(a).label.name(&self.rt.eng.int));
                stack.push(a);
            }
        }
    }

    /// Nested values recurse here; it runs on a grown stack, as Go's goroutine stacks grow.
    fn merge(&mut self, cs: Vec<Conjunct>, src: Option<VertexId>, depth: u32) -> Expr {
        crate::engine::grow_stack(|| self.merge_inner(cs, src, depth))
    }

    fn merge_inner(&mut self, cs: Vec<Conjunct>, src: Option<VertexId>, depth: u32) -> Expr {
        // A value that contains itself is a structural cycle, as Go's evaluator reports. One
        // sharing another stands for itself (it is not inside the value it shares).
        let key = src.map(|v| {
            self.rt.resolved(v);
            self.rt.eng.store.deref_unshared(v)
        });
        if let Some(k) = key {
            if self.merging.contains(&k) {
                return Expr::Error("structural cycle".into());
            }
            self.merging.insert(k);
        }
        // Go's `pushFrame(src)`.
        let saved = (self.links.node, self.links.spliced);
        (self.links.node, self.links.spliced) = (src, false);
        let r = self.merge_conjuncts(cs, src, depth);
        (self.links.node, self.links.spliced) = saved;
        if let Some(k) = key {
            self.merging.remove(&k);
        }
        r
    }

    fn merge_conjuncts(&mut self, cs: Vec<Conjunct>, src: Option<VertexId>, depth: u32) -> Expr {
        // Go's `mergesFiles`: more than one file is merged into this scope.
        let files: Vec<(ExprId, EnvId)> = cs
            .iter()
            .filter_map(|c| match c.expr {
                ConjExpr::Expr(e) if self.rt.eng.prog.file_lits.contains(&e) => Some((e, c.env)),
                _ => None,
            })
            .collect();
        let merges_files = files.len() > 1;
        if merges_files {
            self.files.push(FileScope {
                node: src,
                aliases: HashMap::new(),
                lets: Vec::new(),
            });
            for (e, env) in files {
                self.mark_file_lets(e, env, src);
            }
        }
        let mut r = self.merge_conjuncts_inner(cs, src, depth);
        if merges_files && let Some(scope) = self.files.pop() {
            // The lets referenced, first (Go's `markLetAlias` adds them to the scope before
            // the fields; `filterUnusedLets` drops the others).
            let lets: Vec<Decl> = scope
                .lets
                .into_iter()
                .filter_map(|(_, _, l)| l.map(|(name, value)| Decl::Let { name, value }))
                .collect();
            if !lets.is_empty() {
                if let Expr::Struct(ds) = &mut r {
                    ds.splice(0..0, lets);
                } else {
                    let mut ds = lets;
                    ds.push(Decl::Embed(std::mem::replace(&mut r, Expr::Top)));
                    r = Expr::Struct(ds);
                }
            }
        }
        r
    }

    /// Go's `markLetDecls` for the top level of file `e`: its field aliases are named
    /// uniquely and its `let`s are declared in the merged scope.
    fn mark_file_lets(&mut self, e: ExprId, env: EnvId, src: Option<VertexId>) {
        let Ir::Struct(sid) = self.rt.eng.prog.ir(e).clone() else {
            return;
        };
        let lit = self.rt.eng.prog.strukt(sid).clone();
        for d in &lit.decls {
            let IrDecl::Field { value, .. } = d else {
                continue;
            };
            let Some(a) = self
                .rt
                .eng
                .prog
                .field_aliases
                .get(value)
                .map(ToString::to_string)
            else {
                continue;
            };
            let name = self.unique_alias(&a);
            if let Some(scope) = self.files.last_mut() {
                scope.aliases.insert(*value, name);
            }
        }
        let lets = self.rt.eng.prog.struct_lets(sid).to_vec();
        let f = self.frame(env, src);
        if let Some(scope) = self.files.last_mut() {
            scope
                .lets
                .extend(lets.into_iter().map(|(_, id)| (id, f, None)));
        }
    }

    /// The name of `let` `id` of a merged file, exporting it where first referenced (Go's
    /// `resolveLet` with `uniqueLetIdent`); `None` for any other `let`.
    fn file_let(&mut self, id: LetId, depth: u32) -> Option<String> {
        let (i, j) = self
            .files
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, s)| s.lets.iter().position(|l| l.0 == id).map(|j| (i, j)))?;
        if let Some((name, _)) = &self.files[i].lets[j].2 {
            return Some(name.clone());
        }
        let env = self.files[i].lets[j].1;
        let base = self.rt.eng.prog.let_name(id).to_owned();
        let name = self.unique_alias(&base);
        // Named before its value is exported, which may refer to it.
        self.files[i].lets[j].2 = Some((name.clone(), Expr::Top));
        let x = self.rt.eng.prog.let_expr(id);
        let value = self.ir_syntax(x, env, depth + 1);
        if let Some(l) = self.files.get_mut(i).and_then(|s| s.lets.get_mut(j)) {
            l.2 = Some((name.clone(), value));
        }
        Some(name)
    }

    /// The name given to the field alias `a` of the field with value `value` (Go's
    /// `fileAliasName`): unique at the top level of merged files, and nested in them
    /// unique if named like a field of the merged value.
    fn file_alias(&mut self, value: ExprId, a: &str) -> Option<String> {
        let scope = self.files.last()?;
        if let Some(n) = scope.aliases.get(&value) {
            return Some(n.clone());
        }
        let node = scope.node?;
        let label = Label::ident(&mut self.rt.eng.int, a, "");
        self.rt.eng.expand(node);
        let n = self.rt.eng.store.deref(node);
        self.rt.eng.store.arc(n, label)?;
        let name = self.unique_alias(a);
        if let Some(scope) = self.files.last_mut() {
            scope.aliases.insert(value, name.clone());
        }
        Some(name)
    }

    fn merge_conjuncts_inner(
        &mut self,
        cs: Vec<Conjunct>,
        src: Option<VertexId>,
        depth: u32,
    ) -> Expr {
        let mut m = Merge::default();
        let mut seen = Vec::new();
        for c in cs {
            match c.expr {
                ConjExpr::Expr(e) => {
                    if seen.contains(&e) {
                        continue;
                    }
                    seen.push(e);
                    self.add_expr(&mut m, e, c.env, src, false, depth);
                }
                ConjExpr::Value(_) => m.values.push(c),
            }
        }
        if !m.values.is_empty() {
            // A number keeps its source text (Go's `extractBasic`): `0x0000FF`.
            let texts: Vec<(Num, String)> = m
                .values
                .iter()
                .filter_map(|c| match c.expr {
                    ConjExpr::Expr(e) => match self.rt.eng.prog.ir(e) {
                        Ir::Num(n) => self
                            .rt
                            .eng
                            .prog
                            .lit_text(e)
                            .map(|t| (n.clone(), t.to_owned())),
                        _ => None,
                    },
                    ConjExpr::Value(_) => None,
                })
                .collect();
            let t = self.rt.eng.store.new_vertex(Label::index(0), None);
            let tx = self.rt.eng.store.vm(t);
            tx.arc_type = ArcType::Member;
            tx.conjuncts = std::mem::take(&mut m.values);
            // Go's `e.values.Finalize`.
            self.rt.eng.finalize(t);
            let mut e = self.value_syntax(t);
            if let Expr::Num(n) = &e
                && let Some((_, text)) = texts
                    .into_iter()
                    .find(|(x, _)| x.compare(n) == std::cmp::Ordering::Equal)
            {
                e = Expr::NumText(n.clone(), text);
            }
            // `_` adds nothing to other conjuncts (Go skips `Top`).
            if !matches!(e, Expr::Top) || m.structs + m.conjuncts.len() + m.embeds.len() == 0 {
                m.embeds.push(e);
            }
        }
        if m.fields.is_empty()
            && !m.ellipsis
            && m.lets.is_empty()
            && m.attrs.is_empty()
            && m.decls.is_empty()
        {
            match m.embeds.len() + m.conjuncts.len() {
                0 if m.structs > 0 => return Expr::Struct(Vec::new()),
                0 => return Expr::Top,
                1 => {
                    return m
                        .conjuncts
                        .pop()
                        .or_else(|| m.embeds.pop())
                        .unwrap_or(Expr::Top);
                }
                _ => {}
            }
        }
        let mut decls: Vec<Decl> = std::mem::take(&mut m.attrs)
            .into_iter()
            .map(|(attr, doc)| Decl::Attr { attr, doc })
            .collect();
        for (id, env) in std::mem::take(&mut m.lets) {
            decls.push(self.let_decl(id, env, depth));
        }
        decls.append(&mut m.decls);
        decls.extend(m.embeds.into_iter().map(Decl::Embed));
        if let Some(s) = src {
            self.rt.eng.expand(s);
        }
        let src = src.map(|s| self.rt.eng.store.deref(s));
        // Go's `sortArcs(extractFeatures(e.structs))`, the highest rank first: fields of no
        // literal go last.
        let rank = arcs::sort_arcs(m.fronts.iter().map(Vec::as_slice).collect());
        m.fields
            .sort_by_key(|f| std::cmp::Reverse(rank.get(&f.0).copied().unwrap_or(i64::MIN)));
        for (label, arc, exprs) in m.fields {
            let arc_v = src.and_then(|s| self.rt.eng.store.arc(s, label));
            // Go's `mergeValues`: a field of the exported vertex takes the evaluated arc's
            // type (`x.arcType = a.ArcType`), so `#A & {f?: x}` shows `f!` if `#A` has `f!`.
            let arc = arc_v.map_or(arc, |a| self.rt.eng.store.v(a).arc_type);
            let (mut doc, mut attrs) = (None::<String>, Vec::new());
            let mut trailing: Vec<(String, bool)> = Vec::new();
            let mut section = false;
            for (e, _) in &exprs {
                if let Some(meta) = self.rt.eng.prog.meta.get(e) {
                    if let Some((d, blank)) = &meta.trailing
                        && !trailing.iter().any(|(t, _)| **t == **d)
                    {
                        trailing.push((d.to_string(), *blank));
                    }
                    if let Some(d) = &meta.doc {
                        section |= doc.is_none() && meta.section;
                        match &mut doc {
                            // Go's format joins a field's doc comment groups with an empty
                            // `//` line (`mergeDocComments`).
                            Some(s) => {
                                s.push_str("\n\n");
                                s.push_str(d);
                            }
                            None => doc = Some(d.to_string()),
                        }
                    }
                    attrs.extend(
                        meta.attrs
                            .iter()
                            .filter(|a| shown(&a.0))
                            .map(|(n, b)| Attr {
                                name: n.to_string(),
                                body: b.to_string(),
                            }),
                    );
                }
            }
            let prog = &self.rt.eng.prog;
            let alias = exprs
                .iter()
                .find_map(|(e, _)| prog.field_aliases.get(e))
                .map(ToString::to_string);
            // Go's `prepareAliasedField` copies the label of an aliased field, and with it its
            // position: after a blank line, it starts a section.
            section |= exprs.iter().any(|(e, _)| {
                prog.field_aliases.contains_key(e) && prog.meta.get(e).is_some_and(|m| m.section)
            });
            // Go's `mergeValues`: the value alias of the field's declarations, all bound to
            // one unique name.
            let valias = exprs
                .iter()
                .find_map(|(e, _)| prog.value_aliases.get(e))
                .map(ToString::to_string)
                .map(|a| {
                    let out = self.unique_alias(&a);
                    (a, out)
                });
            if let Some(a) = &valias {
                self.aliases.push(a.clone());
            }
            let cs = exprs
                .into_iter()
                .map(|(e, env)| Conjunct {
                    expr: ConjExpr::Expr(e),
                    env,
                    close: CloseCtx::default(),
                })
                .collect();
            let mut value = self.with_def(label.is_def(), |s| s.merge(cs, arc_v, depth + 1));
            if let Some((_, out)) = valias {
                self.aliases.pop();
                value = self.bind_value_alias(out, value);
            }
            if section {
                decls.push(Decl::Blank);
            }
            let link = arc_v.map(|a| {
                let key = alias.is_some().then(|| self.rt.resolved(a));
                self.links.field(a, key)
            });
            decls.push(Decl::Field {
                label: label.selector(&self.rt.eng.int),
                alias,
                optional: arc == ArcType::Optional,
                required: arc == ArcType::Required,
                value,
                doc,
                attrs,
                trailing,
                link,
            });
        }
        if m.ellipsis {
            decls.push(Decl::Ellipsis);
        }
        let elts = !decls.is_empty();
        let mut s = Expr::Struct(decls);
        // Go's `wrapCloseIfNecessary`: a struct closed by `close()` (`ClosedNonRecursive`)
        // and without `...` prints wrapped in `close()`.
        if !m.ellipsis
            && let Some(v) = src
            && (self.rt.eng.store.v(v).allowed().iter())
                .any(|a| self.rt.eng.groups.closes_once(a.group))
        {
            s = Expr::Call(Box::new(Expr::Builtin("close".into())), vec![s]);
        }
        if m.conjuncts.is_empty() {
            return s;
        }
        if m.structs > 0 || elts {
            m.conjuncts.push(s);
        }
        if m.conjuncts.len() == 1 {
            return m.conjuncts.pop().unwrap_or(Expr::Top);
        }
        Expr::And(m.conjuncts)
    }

    fn add_expr(
        &mut self,
        m: &mut Merge,
        e: ExprId,
        env: EnvId,
        src: Option<VertexId>,
        embed: bool,
        depth: u32,
    ) {
        match self.rt.eng.prog.ir(e).clone() {
            Ir::Struct(sid) => {
                let lit = self.rt.eng.prog.strukt(sid).clone();
                if self.complex(sid) {
                    // Go's `pushFrame(src)`, spliced for a file.
                    let saved = (self.links.node, self.links.spliced);
                    self.links.node = src;
                    self.links.spliced = self.rt.eng.prog.file_lits.contains(&e);
                    let s = self.ir_syntax(e, env, depth);
                    (self.links.node, self.links.spliced) = saved;
                    match s.into_decls() {
                        Ok(ds) if self.rt.eng.prog.file_lits.contains(&e) => m.decls.extend(ds),
                        Ok(ds) => m.embeds.push(Expr::Struct(ds)),
                        Err(s) => m.embeds.push(s),
                    }
                    return;
                }
                m.structs += 1;
                let labels: Vec<Label> = (lit.decls.iter())
                    .filter_map(|d| match d {
                        IrDecl::Field { label, .. } => Some(*label),
                        _ => None,
                    })
                    .collect();
                if !labels.is_empty() {
                    m.fronts.push(labels);
                }
                let prog = &self.rt.eng.prog;
                for (i, (_, n, b)) in prog.struct_attrs(sid).iter().enumerate() {
                    if shown(n)
                        && !m
                            .attrs
                            .iter()
                            .any(|(a, _)| *a.name == **n && *a.body == **b)
                    {
                        let attr = Attr {
                            name: n.to_string(),
                            body: b.to_string(),
                        };
                        let doc = prog.struct_attr_doc(sid, i).map(ToString::to_string);
                        m.attrs.push((attr, doc));
                    }
                }
                let f = self.frame(env, src);
                for &(_, id) in self.rt.eng.prog.struct_lets(sid) {
                    // The lets of a merged file are declared in the merged scope.
                    let in_files = self.files.iter().any(|s| s.lets.iter().any(|l| l.0 == id));
                    if !in_files && !m.lets.iter().any(|l| l.0 == id) {
                        m.lets.push((id, f));
                    }
                }
                for d in lit.decls {
                    match d {
                        IrDecl::Field { label, arc, value } => {
                            match m.fields.iter_mut().find(|x| x.0 == label) {
                                Some(x) => {
                                    x.1 = x.1.unify(arc);
                                    x.2.push((value, f));
                                }
                                None => m.fields.push((label, arc, vec![(value, f)])),
                            }
                        }
                        IrDecl::Ellipsis => m.ellipsis = true,
                        IrDecl::Embed(x) => self.add_expr(m, x, f, src, true, depth),
                        _ => {}
                    }
                }
            }
            Ir::Unify(x, y) if !embed => {
                self.add_expr(m, x, env, src, false, depth);
                self.add_expr(m, y, env, src, false, depth);
            }
            _ if self.self_contained(e) => m.values.push(Conjunct {
                expr: ConjExpr::Expr(e),
                env,
                close: CloseCtx::default(),
            }),
            _ => {
                let s = self.ir_syntax(e, env, depth);
                if embed {
                    m.embeds.push(s);
                } else {
                    m.conjuncts.push(s);
                }
            }
        }
    }

    /// Go's `cmpLeafNodes` key of operand `x` of conjunction `e`: its `typeOrder` and position.
    fn leaf_order(&self, e: ExprId, x: ExprId) -> (u16, Pos) {
        let prog = &self.rt.eng.prog;
        // A predeclared range is an `adt.Conjunction` and an injected value a vertex: no
        // position of their own.
        if self.injected(e, x) || self.predeclared(x).is_some() {
            return (25, Pos::NONE);
        }
        let t = match prog.ir(x) {
            Ir::Top => 0,
            Ir::Basic(_) => 1,
            Ir::FieldRef { .. } => 2,
            Ir::Null | Ir::Bool(_) | Ir::Num(_) | Ir::Str(_) | Ir::Bytes(_) => 10,
            Ir::Bound { .. } => 20,
            Ir::Struct(_) | Ir::List { .. } => 500,
            _ => 25,
        };
        (t, prog.pos(x))
    }

    /// Whether `x`, beside `e`, is a value the host injected (`@embed`): it comes from
    /// another file.
    fn injected(&self, e: ExprId, x: ExprId) -> bool {
        let prog = &self.rt.eng.prog;
        let (a, b) = (prog.pos(e), prog.pos(x));
        a != crate::ir::Pos::NONE && b != crate::ir::Pos::NONE && a.file != b.file
    }

    /// Go's `isComplexStruct`: also a field with an alias (`a~X`), whose references the
    /// merged fields could not keep.
    fn complex(&self, sid: crate::ir::StructId) -> bool {
        let prog = &self.rt.eng.prog;
        prog.strukt(sid).decls.iter().any(|d| match d {
            IrDecl::Pattern { .. } | IrDecl::Dynamic { .. } | IrDecl::Comprehension(_) => true,
            IrDecl::Field { value, .. } => prog.field_aliases.contains_key(value),
            _ => false,
        })
    }

    fn self_contained(&self, e: ExprId) -> bool {
        match self.rt.eng.prog.ir(e) {
            Ir::Top
            | Ir::Null
            | Ir::Bool(_)
            | Ir::Num(_)
            | Ir::Str(_)
            | Ir::Bytes(_)
            | Ir::Basic(_) => true,
            Ir::Binary { x, y, .. } | Ir::Unify(x, y) => {
                self.self_contained(*x) && self.self_contained(*y)
            }
            Ir::Unary { x, .. } | Ir::Bound { x, .. } => self.self_contained(*x),
            _ => false,
        }
    }

    /// An evaluated scalar value as syntax: its literal, or its kind and constraints
    /// (`int & >=0`, `>=0` when the bound implies the kind).
    fn value_syntax(&mut self, v: VertexId) -> Expr {
        let rt = &mut *self.rt;
        if let Some(l) = rt.literal(v) {
            // Go's `extractBasic`: the first literal conjunct as written.
            if let Literal::String(_) | Literal::Bytes(_) = l {
                let cs = &rt.eng.store.v(v).conjuncts;
                let text = cs.iter().find_map(|c| match c.expr {
                    ConjExpr::Expr(e) if matches!(rt.eng.prog.ir(e), Ir::Str(_) | Ir::Bytes(_)) => {
                        Some(rt.eng.prog.lit_text(e))
                    }
                    _ => None,
                });
                if let Some(Some(t)) = text {
                    return Expr::LitText(t.to_owned());
                }
            }
            return lit_expr(l);
        }
        let k = rt.incomplete_kind(v);
        let cs = rt.constraints(v);
        if cs.is_empty() {
            return if k == Kind::BOTTOM {
                Expr::Bottom
            } else if k == Kind::TOP {
                Expr::Top
            } else {
                Expr::Kind(k)
            };
        }
        let implied = cs.iter().fold(Kind::BOTTOM, |acc, c| match c {
            Constraint::Bound { op, value } => match (*op, value) {
                ("=~" | "!~", _) | (_, Literal::String(_)) => acc | Kind::STRING,
                ("!=" | "==", _) => acc,
                _ => acc | Kind::NUMBER,
            },
            Constraint::Validator { .. } => acc,
        });
        let int = k == Kind::INT;
        if let Some(t) = builtin_range(&cs, int, k == Kind::NUMBER) {
            return Expr::Type(t);
        }
        let mut out = Vec::new();
        // Go's `boundSimplifier`: an int with a lower and an upper bound is `int` or `uint`
        // and the bounds (`>=0` folded into `uint`).
        let num = |c: &Constraint, ops: [&str; 2]| match c {
            Constraint::Bound {
                op,
                value: Literal::Num(n),
            } if ops.contains(op) => Some(n.clone()),
            _ => None,
        };
        let min = cs.iter().position(|c| num(c, [">", ">="]).is_some());
        let max = cs.iter().position(|c| num(c, ["<", "<="]).is_some());
        let mut skip = None;
        if int && let (Some(lo), Some(_)) = (min, max) {
            let n = cs.get(lo).and_then(|c| num(c, [">", ">="]));
            let zero = parse_literal("0").ok();
            let sign = match (n, zero) {
                (Some(n), Some(z)) => n.compare(&z),
                _ => std::cmp::Ordering::Equal,
            };
            out.push(Expr::Type(if sign.is_lt() { "int" } else { "uint" }));
            if sign.is_eq() && matches!(cs.get(lo), Some(Constraint::Bound { op: ">=", .. })) {
                skip = Some(lo);
            }
        } else if implied != Kind::BOTTOM && implied != k {
            out.push(Expr::Kind(k));
        }
        let mut vals = rt.validators(v).into_iter();
        for (i, c) in cs.into_iter().enumerate() {
            if skip == Some(i) {
                continue;
            }
            out.push(match c {
                Constraint::Bound { op, value } => Expr::Bound(op, Box::new(lit_expr(value))),
                Constraint::Validator { name, .. } => {
                    let args = vals.next().map_or_else(Vec::new, |(_, a)| a);
                    let args = args
                        .into_iter()
                        .map(|a| match rt.literal(a) {
                            Some(l) => lit_expr(l),
                            // Within the same `OpContext` as the definition around it.
                            None => rt.def_syntax_links(a, true).0,
                        })
                        .collect();
                    Expr::Call(Box::new(Expr::Builtin(name)), args)
                }
            });
        }
        if out.len() == 1 {
            return out.pop().unwrap_or(Expr::Top);
        }
        Expr::And(out)
    }

    /// The predeclared type a compiler-expanded `kind & >=lo & <=hi` came from.
    fn predeclared(&self, e: ExprId) -> Option<&'static str> {
        let prog = &self.rt.eng.prog;
        let pos = prog.pos(e);
        let mut leaves = Vec::new();
        let mut stack = vec![e];
        while let Some(x) = stack.pop() {
            if prog.pos(x) != pos {
                return None;
            }
            match prog.ir(x) {
                Ir::Unify(a, b) => {
                    stack.push(*b);
                    stack.push(*a);
                }
                _ => leaves.push(x),
            }
        }
        let num = |x: ExprId, want: BoundOp| match prog.ir(x) {
            Ir::Bound { op, x } if *op == want => match prog.ir(*x) {
                Ir::Num(n) => Some(n.clone()),
                _ => None,
            },
            _ => None,
        };
        let same = |n: &Num, s: &str| {
            parse_literal(s).is_ok_and(|m| m.compare(n) == std::cmp::Ordering::Equal)
        };
        let (lo, hi) = match leaves.as_slice() {
            [k, lo] if matches!(prog.ir(*k), Ir::Basic(_)) => (num(*lo, BoundOp::Ge)?, None),
            [k, lo, hi] if matches!(prog.ir(*k), Ir::Basic(_)) => {
                (num(*lo, BoundOp::Ge)?, Some(num(*hi, BoundOp::Le)?))
            }
            _ => return None,
        };
        RANGES
            .iter()
            .find(|(_, l, h)| {
                same(&lo, l)
                    && match (h, &hi) {
                        (None, None) => true,
                        (Some(h), Some(n)) => same(n, h),
                        _ => false,
                    }
            })
            .map(|(n, ..)| *n)
    }

    /// Comprehension clauses, and the environment of the body.
    fn clauses(&mut self, cs: &[IrClause], mut env: EnvId, depth: u32) -> (Vec<Clause>, EnvId) {
        let mut out = Vec::with_capacity(cs.len());
        for c in cs {
            out.push(match c {
                IrClause::For {
                    key, value, src, ..
                } => {
                    let source = self.inner(*src, env, depth + 1);
                    env = self.frame(env, None);
                    Clause::For {
                        key: key.map(|k| k.selector(&self.rt.eng.int)),
                        value: value.selector(&self.rt.eng.int),
                        source,
                    }
                }
                IrClause::If(x) => Clause::If(self.inner(*x, env, depth + 1)),
                IrClause::Let { label, expr } => {
                    let value = self.inner(*expr, env, depth + 1);
                    env = self.frame(env, None);
                    Clause::Let {
                        name: label.selector(&self.rt.eng.int),
                        value,
                    }
                }
            });
        }
        (out, env)
    }

    fn comprehension(&mut self, c: &crate::ir::Comprehension, env: EnvId, d: u32) -> Decl {
        let (clauses, env) = self.clauses(&c.clauses, env, d);
        // Go's `pushFrame(empty)` for the clauses.
        let saved = (self.links.node, self.links.spliced);
        (self.links.node, self.links.spliced) = (None, false);
        let body = self.ir_syntax(c.body, env, d);
        (self.links.node, self.links.spliced) = saved;
        Decl::Comprehension {
            clauses,
            rels: c.rels.clone(),
            body,
        }
    }

    fn let_decl(&mut self, id: LetId, env: EnvId, depth: u32) -> Decl {
        let x = self.rt.eng.prog.let_expr(id);
        Decl::Let {
            name: self.rt.eng.prog.let_name(id).to_owned(),
            value: self.ir_syntax(x, env, depth + 1),
        }
    }

    /// An IR expression evaluated in `env` as syntax.
    #[allow(clippy::too_many_lines)] // one arm per kind of expression
    fn ir_syntax(&mut self, e: ExprId, env: EnvId, depth: u32) -> Expr {
        let d = depth + 1;
        let b = |s: &mut Self, x: ExprId| Box::new(s.inner(x, env, d));
        match self.rt.eng.prog.ir(e).clone() {
            Ir::Top => Expr::Top,
            Ir::Bottom(msg) => Expr::Error(msg.map_or_else(
                || "explicit error (_|_ literal) in source".to_owned(),
                |m| m.to_string(),
            )),
            Ir::Null => Expr::Null,
            Ir::Bool(x) => Expr::Bool(x),
            // Go's expression path exports a value without its conjuncts: canonically.
            Ir::Num(n) => Expr::Num(n),
            Ir::Str(s) => Expr::String(s.to_string()),
            Ir::Bytes(x) => Expr::Bytes(x.to_vec()),
            Ir::Basic(k) => Expr::Kind(k),
            Ir::Interpolation {
                parts,
                exprs,
                bytes,
            } => Expr::Interpolation {
                parts: parts.iter().map(ToString::to_string).collect(),
                exprs: exprs.into_iter().map(|x| self.inner(x, env, d)).collect(),
                bytes,
            },
            Ir::Struct(sid) => {
                let lit = self.rt.eng.prog.strukt(sid).clone();
                // The lets of a merged file are declared in the merged scope.
                let mut lets = self.rt.eng.prog.struct_lets(sid).to_vec();
                lets.retain(|(_, id)| {
                    !self.files.iter().any(|s| s.lets.iter().any(|l| l.0 == *id))
                });
                // The field aliases named apart in merged files, which references to them
                // use while the literal is exported.
                let mut renamed = 0;
                for decl in &lit.decls {
                    let IrDecl::Field { value, .. } = decl else {
                        continue;
                    };
                    let Some(a) = self
                        .rt
                        .eng
                        .prog
                        .field_aliases
                        .get(value)
                        .map(ToString::to_string)
                    else {
                        continue;
                    };
                    let name = self.file_alias(*value, &a).unwrap_or_else(|| a.clone());
                    self.aliases.push((a, name));
                    renamed += 1;
                }
                let prog = &self.rt.eng.prog;
                let attrs: Vec<(u32, Decl)> = (prog.struct_attrs(sid).iter().enumerate())
                    .filter(|(_, a)| shown(&a.1))
                    .map(|(i, (at, n, b))| {
                        let attr = Attr {
                            name: n.to_string(),
                            body: b.to_string(),
                        };
                        let doc = prog.struct_attr_doc(sid, i).map(ToString::to_string);
                        (*at, Decl::Attr { attr, doc })
                    })
                    .collect();
                // Go's `Environment{Up: env, Vertex: e.node()}`.
                let f = self.frame(env, self.links.node);
                let merged = std::mem::take(&mut self.links.merged);
                let attr = |(_, d): &(u32, Decl)| d.clone();
                let sections = self.rt.eng.prog.struct_sections(sid).to_vec();
                let mut out = Vec::with_capacity(lit.decls.len() + lets.len());
                let mut tail = Vec::new();
                let n = lit.decls.len();
                for (i, decl) in lit.decls.into_iter().enumerate() {
                    out.extend(attrs.iter().filter(|a| a.0 as usize == i).map(attr));
                    for &(_, id) in lets.iter().filter(|(at, _)| *at as usize == i) {
                        out.push(self.let_decl(id, f, d));
                    }
                    let commented = |x: &ExprId| {
                        self.rt
                            .eng
                            .prog
                            .meta
                            .get(x)
                            .is_some_and(|m| m.doc.is_some())
                    };
                    // Go copies the label of a field with an alias (`prepareAliasedField`),
                    // and with it its position: after a blank line, it starts a section.
                    let aliased = |x: &ExprId| self.rt.eng.prog.field_aliases.contains_key(x);
                    let section = u32::try_from(i).is_ok_and(|i| sections.contains(&i));
                    let first = i == 0 && self.rt.eng.prog.first_sections.contains(&sid);
                    if match &decl {
                        IrDecl::Field { value, .. } => {
                            (section || first) && (commented(value) || aliased(value))
                        }
                        _ => false,
                    } {
                        out.push(Decl::Blank);
                    }
                    out.push(match decl {
                        IrDecl::Field { label, arc, value } => {
                            let prog = &self.rt.eng.prog;
                            let meta = prog.meta.get(&value).cloned();
                            let alias = prog.field_aliases.get(&value).map(|a| self.alias_name(a));
                            // Go's export of a struct literal binds a value alias by its own
                            // name.
                            let valias = prog.value_aliases.get(&value).map(ToString::to_string);
                            // Go's `decl`: a struct value, or a field of a file, is linked as
                            // the arc of the frame's vertex (`Lookup`); a struct value is
                            // exported by `mergeValues` of that arc. A field merged so is
                            // linked as the arc (`src.Arcs`).
                            let sv = match prog.ir(value) {
                                Ir::Struct(sid) => Some(*sid),
                                _ => None,
                            };
                            if let Some(n) = self.links.node
                                && (merged || sv.is_some() || self.links.spliced)
                            {
                                self.rt.eng.expand(n);
                            }
                            let node_arc = (self.links.node).and_then(|n| {
                                let n = self.rt.eng.store.deref(n);
                                self.rt.eng.store.arc(n, label)
                            });
                            let src = if merged {
                                node_arc
                            } else if sv.is_some() || self.links.spliced {
                                node_arc.map(|a| self.rt.resolved(a))
                            } else {
                                None
                            };
                            let saved = (self.links.node, self.links.spliced);
                            if let Some(sid) = sv {
                                (self.links.node, self.links.spliced) = (src, false);
                                self.links.merged = !self.complex(sid);
                            }
                            let mut x = self.with_def(label.is_def(), |s| s.ir_syntax(value, f, d));
                            (self.links.node, self.links.spliced) = saved;
                            let link = src.map(|a| {
                                let key = alias.is_some().then(|| self.rt.resolved(a));
                                self.links.field(a, key)
                            });
                            if let Some(a) = valias {
                                x = self.bind_value_alias(a, x);
                            }
                            Decl::Field {
                                label: label.selector(&self.rt.eng.int),
                                alias,
                                optional: arc == ArcType::Optional,
                                required: arc == ArcType::Required,
                                value: x,
                                doc: meta
                                    .as_ref()
                                    .and_then(|m| m.doc.as_ref().map(ToString::to_string)),
                                trailing: (meta.as_ref())
                                    .and_then(|m| m.trailing.as_ref())
                                    .map(|(d, blank)| (d.to_string(), *blank))
                                    .into_iter()
                                    .collect(),
                                attrs: meta.map_or_else(Vec::new, |m| {
                                    m.attrs
                                        .iter()
                                        .filter(|a| shown(&a.0))
                                        .map(|(n, b)| Attr {
                                            name: n.to_string(),
                                            body: b.to_string(),
                                        })
                                        .collect()
                                }),
                                link,
                            }
                        }
                        IrDecl::Dynamic {
                            key, arc, value, ..
                        } => Decl::Dynamic {
                            key: self.inner(key, f, d),
                            optional: arc == ArcType::Optional,
                            required: arc == ArcType::Required,
                            value: self.ir_syntax(value, f, d),
                        },
                        IrDecl::Pattern { filter, value } => {
                            let valias = self
                                .rt
                                .eng
                                .prog
                                .value_aliases
                                .get(&value)
                                .map(ToString::to_string);
                            let filter = self.inner(filter, f, d);
                            // Go's `setLabelAlias(f, uniqueAlias(x.Label))`.
                            let label = self
                                .rt
                                .eng
                                .prog
                                .label_aliases
                                .get(&value)
                                .map(ToString::to_string)
                                .map(|a| {
                                    let out = self.unique_alias(&a);
                                    (a, out)
                                });
                            if let Some(a) = &label {
                                self.aliases.push(a.clone());
                            }
                            let mut x = self.ir_syntax(value, f, d);
                            // Go's `getFieldAlias`: the field alias is named, uniquely, once
                            // a reference to it is exported.
                            let mut field_alias = None;
                            if let Some(a) = self
                                .rt
                                .eng
                                .prog
                                .pattern_aliases
                                .get(&value)
                                .map(ToString::to_string)
                            {
                                let mut used = false;
                                x.walk(&mut |e| used |= matches!(e, Expr::Ident(n) if *n == a));
                                if used {
                                    let out = self.unique_alias(&a);
                                    if out != a {
                                        self.aliases.push((a, out.clone()));
                                        x = self.ir_syntax(value, f, d);
                                        self.aliases.pop();
                                    }
                                    field_alias = Some(out);
                                }
                            }
                            if label.is_some() {
                                self.aliases.pop();
                            }
                            if let Some(a) = valias {
                                x = self.bind_value_alias(a, x);
                            }
                            Decl::Pattern {
                                filter,
                                value: x,
                                alias: label.map(|(_, out)| out),
                                field_alias,
                            }
                        }
                        IrDecl::Ellipsis => Decl::Ellipsis,
                        IrDecl::Embed(x) if self.injected(e, x) => {
                            match self.ir_syntax(x, f, d).into_decls() {
                                // Its fields follow the literal's own declarations, as in Go.
                                Ok(ds) => {
                                    tail.extend(ds);
                                    continue;
                                }
                                Err(x) => Decl::Embed(x),
                            }
                        }
                        IrDecl::Embed(x) => Decl::Embed(self.ir_syntax(x, f, d)),
                        IrDecl::Comprehension(c) => self.comprehension(&c, f, d),
                    });
                }
                out.extend(attrs.iter().filter(|a| a.0 as usize >= n).map(attr));
                for &(_, id) in lets.iter().filter(|(at, _)| *at as usize >= n) {
                    out.push(self.let_decl(id, f, d));
                }
                out.extend(tail);
                self.aliases.truncate(self.aliases.len() - renamed);
                Expr::Struct(out)
            }
            Ir::List { elems, rest } => {
                let f = self.frame(env, None);
                Expr::List {
                    elems: elems
                        .into_iter()
                        .map(|el| match el {
                            ListElem::Expr(x) => Elem::Expr(self.ir_syntax(x, f, d)),
                            ListElem::Comprehension(c) => match self.comprehension(&c, f, d) {
                                Decl::Comprehension {
                                    clauses,
                                    rels,
                                    body,
                                } => Elem::Comprehension {
                                    clauses,
                                    rels,
                                    body,
                                },
                                _ => Elem::Expr(Expr::Top),
                            },
                        })
                        .collect(),
                    rest: rest.map(|r| r.map(|x| Box::new(self.ir_syntax(x, f, d)))),
                }
            }
            Ir::FieldRef { label, up } => match self.pivot_ref(e, env, depth) {
                Some(x) => x,
                None => self.field_ref(e, env, up, label),
            },
            Ir::LabelRef { .. } | Ir::ValueRef { .. } => match self.rt.eng.prog.ref_name(e) {
                Some(n) => Expr::Ident(self.alias_name(n)),
                None => Expr::Top,
            },
            Ir::SelfRef => Expr::Ident("self".into()),
            Ir::Outer { up, x } => {
                let env = self.rt.eng.env_up(env, up);
                self.inner(x, env, d)
            }
            Ir::LetRef { id, .. } => Expr::Ident(
                self.file_let(id, depth)
                    .unwrap_or_else(|| self.rt.eng.prog.let_name(id).to_owned()),
            ),
            Ir::Import(p) => self.pivot_ref(e, env, depth).unwrap_or_else(|| {
                let path = self
                    .rt
                    .eng
                    .pkgs
                    .get(p.0 as usize)
                    .map_or_else(String::new, |p| p.path.clone());
                match self.rt.eng.prog.import_alias(e) {
                    Some(a) => Expr::ImportAs(path, a.to_owned()),
                    None => Expr::Import(path),
                }
            }),
            Ir::Builtin(f) => Expr::Builtin(
                self.rt
                    .eng
                    .registry
                    .func(f)
                    .map_or_else(String::new, |f| f.name.clone()),
            ),
            Ir::Selector { x, label } => match self.pivot_ref(e, env, depth) {
                Some(r) => r,
                None => Expr::Selector(b(self, x), label.selector(&self.rt.eng.int)),
            },
            Ir::Index { x, index } => match self.pivot_ref(e, env, depth) {
                Some(r) => r,
                None => Expr::Index(b(self, x), b(self, index)),
            },
            Ir::Slice { x, lo, hi } => {
                Expr::Slice(b(self, x), lo.map(|y| b(self, y)), hi.map(|y| b(self, y)))
            }
            Ir::Call { func, args, .. } => Expr::Call(
                b(self, func),
                args.into_iter().map(|x| self.inner(x, env, d)).collect(),
            ),
            Ir::Unary { op, x } => {
                let t = match op {
                    UnOp::Neg => "-",
                    UnOp::Pos => "+",
                    UnOp::Not => "!",
                };
                Expr::Unary(t, b(self, x))
            }
            Ir::Bound { op, x } => Expr::Bound(op.token(), b(self, x)),
            Ir::Binary { op, x, y } => Expr::Binary(op.token(), b(self, x), b(self, y)),
            Ir::Unify(x, y) => {
                if let Some(n) = self.predeclared(e) {
                    return Expr::Type(n);
                }
                // Go's `sortBinaryTree`: the operands flattened, ordered by kind and then by
                // position, without `_`.
                let mut leaves = Vec::new();
                let mut stack = vec![y, x];
                while let Some(z) = stack.pop() {
                    match self.rt.eng.prog.ir(z) {
                        Ir::Unify(a, b) if self.predeclared(z).is_none() => {
                            stack.push(*b);
                            stack.push(*a);
                        }
                        _ => leaves.push(z),
                    }
                }
                let keys: Vec<(u16, Pos)> = leaves.iter().map(|&z| self.leaf_order(e, z)).collect();
                let mut order: Vec<usize> = (0..leaves.len()).collect();
                order.sort_by(|&i, &j| {
                    let ((ta, pa), (tb, pb)) = (keys[i], keys[j]);
                    ta.cmp(&tb).then_with(|| cmp_pos(pa, pb))
                });
                let mut out = Vec::new();
                for i in order {
                    let z = leaves[i];
                    match self.rt.eng.prog.ir(z) {
                        Ir::Top => {}
                        Ir::Basic(k) if *k == Kind::TOP => {}
                        // An injected value is a vertex, exported by merging its conjuncts.
                        _ if self.injected(e, z) => out.push(self.merge(
                            vec![Conjunct {
                                expr: ConjExpr::Expr(z),
                                env,
                                close: CloseCtx::default(),
                            }],
                            None,
                            d,
                        )),
                        _ => out.push(self.inner(z, env, d)),
                    }
                }
                match out.len() {
                    0 => Expr::Top,
                    1 => out.remove(0),
                    _ => Expr::And(out),
                }
            }
            Ir::Disjunction { elems, .. } => Expr::Or(
                elems
                    .into_iter()
                    .map(|(x, def)| (self.ir_syntax(x, env, d), def))
                    .collect(),
            ),
            Ir::Open(x) => Expr::Open(b(self, x)),
            Ir::Func(_) => Expr::Func(self.rt.eng.prog.func_src(e).to_owned()),
        }
    }
}

/// Go's `token.Pos.Compare`: unknown positions last. Files compare by their order in the
/// program, which follows the order Go sorts their names in.
fn cmp_pos(a: Pos, b: Pos) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a == Pos::NONE, b == Pos::NONE) {
        _ if a == b => Ordering::Equal,
        (true, _) => Ordering::Greater,
        (_, true) => Ordering::Less,
        _ => (a.file, a.offset).cmp(&(b.file, b.offset)),
    }
}
