//! Values as CUE syntax: the conjuncts as written (Go's `Value.Source`) and the merged
//! definition form `cue def` prints (Go's `internal/core/export` in def mode).

use crate::inspect::{Attr, Constraint, Literal};
use crate::ir::{ArcType, BoundOp, Clause as IrClause, Decl as IrDecl, ExprId, Ir, ListElem, UnOp};
use crate::kind::Kind;
use crate::label::Label;
use crate::num::{Num, parse_literal};
use crate::runtime::Runtime;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};

/// A CUE expression, as written or as [`Runtime::def_syntax`] merges it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Expr {
    /// `_`
    Top,
    /// `_|_`
    Bottom,
    Null,
    Bool(bool),
    Num(Num),
    String(String),
    Bytes(Vec<u8>),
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
    /// An imported package, by import path (`strings`, `mod.test/a/pkg:x`).
    Import(String),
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
}

/// A declaration of a struct literal.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Decl {
    Field {
        /// The label as a selector (`a`, `#A`, `"a b"`).
        label: String,
        optional: bool,
        required: bool,
        value: Expr,
        doc: Option<String>,
        attrs: Vec<Attr>,
    },
    /// `(key): value`
    Dynamic {
        key: Expr,
        optional: bool,
        required: bool,
        value: Expr,
    },
    /// `[filter]: value`
    Pattern {
        filter: Expr,
        value: Expr,
    },
    /// `...`
    Ellipsis,
    Embed(Expr),
    Comprehension {
        clauses: Vec<Clause>,
        body: Expr,
    },
    /// `let name = value`
    Let {
        name: String,
        value: Expr,
    },
}

/// A list literal element.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Elem {
    Expr(Expr),
    Comprehension { clauses: Vec<Clause>, body: Expr },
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
                        Elem::Comprehension { clauses, body } => {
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
            Expr::Selector(x, _) | Expr::Unary(_, x) | Expr::Bound(_, x) | Expr::Open(x) => {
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
            Decl::Dynamic { key, value, .. } | Decl::Pattern { filter: key, value } => {
                key.walk(f);
                value.walk(f);
            }
            Decl::Comprehension { clauses, body } => {
                for c in clauses {
                    c.walk(f);
                }
                body.walk(f);
            }
            Decl::Ellipsis => {}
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

/// How deep syntax conversion follows lets and nested literals.
const MAX_DEPTH: u32 = 64;

/// Collected conjuncts of one value in def mode (Go's `conjuncts`).
#[derive(Default)]
struct Merge {
    values: Vec<Conjunct>,
    conjuncts: Vec<Expr>,
    embeds: Vec<Expr>,
    /// label, arc type, value expressions in declaration order.
    fields: Vec<(Label, ArcType, Vec<ExprId>)>,
    ellipsis: bool,
    structs: usize,
    /// `let` declarations of the merged literals, in order.
    lets: Vec<crate::ir::LetId>,
}

impl Runtime {
    /// The conjuncts of `v` as written (Go's `Value.Source`, one per conjunct): `k: #D & {h:
    /// 1}` gives `[And([#D, {h: 1}])]`. References keep their names, struct literals all their
    /// declarations, `let`s included.
    pub fn syntax(&mut self, v: VertexId) -> Vec<Expr> {
        let cs = self.eng.store.v(v).conjuncts.clone();
        cs.into_iter()
            .map(|c| match c.expr {
                ConjExpr::Expr(e) => self.ir_syntax(e, 0),
                ConjExpr::Value(_) => {
                    let t = self.remake_conjunct(c);
                    self.value_syntax(t, 0)
                }
            })
            .collect()
    }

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
        let cs = self.eng.store.v(v).conjuncts.clone();
        self.merge(cs, Some(v), 0)
    }

    fn merge(&mut self, cs: Vec<Conjunct>, src: Option<VertexId>, depth: u32) -> Expr {
        if depth > MAX_DEPTH {
            return Expr::Top;
        }
        let mut m = Merge::default();
        let mut seen = Vec::new();
        for c in cs {
            match c.expr {
                ConjExpr::Expr(e) => {
                    if seen.contains(&e) {
                        continue;
                    }
                    seen.push(e);
                    self.add_expr(&mut m, e, c.env, false, depth);
                }
                ConjExpr::Value(_) => m.values.push(c),
            }
        }
        if !m.values.is_empty() {
            let t = self.eng.store.new_vertex(Label::index(0), None);
            let tx = self.eng.store.vm(t);
            tx.arc_type = ArcType::Member;
            tx.conjuncts = std::mem::take(&mut m.values);
            let e = self.value_syntax(t, depth);
            m.embeds.push(e);
        }
        if m.fields.is_empty() && !m.ellipsis && m.lets.is_empty() {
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
        let mut decls: Vec<Decl> = Vec::new();
        for id in std::mem::take(&mut m.lets) {
            decls.push(self.let_decl(id, depth));
        }
        decls.extend(m.embeds.into_iter().map(Decl::Embed));
        if let Some(s) = src {
            self.eng.expand(s);
        }
        let src = src.map(|s| self.eng.store.deref(s));
        for (label, arc, exprs) in m.fields {
            let arc_v = src.and_then(|s| self.eng.store.arc(s, label));
            let (mut doc, mut attrs) = (None::<String>, Vec::new());
            for e in &exprs {
                if let Some(meta) = self.eng.prog.meta.get(e) {
                    if let Some(d) = &meta.doc {
                        match &mut doc {
                            Some(s) => {
                                s.push('\n');
                                s.push_str(d);
                            }
                            None => doc = Some(d.to_string()),
                        }
                    }
                    attrs.extend(meta.attrs.iter().map(|(n, b)| Attr {
                        name: n.to_string(),
                        body: b.to_string(),
                    }));
                }
            }
            // Self-contained values do not need an environment; references are kept as
            // written, so any environment does.
            let env = self.eng.root_env();
            let cs = exprs
                .into_iter()
                .map(|e| Conjunct {
                    expr: ConjExpr::Expr(e),
                    env,
                    close: CloseCtx::default(),
                })
                .collect();
            let value = self.merge(cs, arc_v, depth + 1);
            decls.push(Decl::Field {
                label: label.selector(&self.eng.int),
                optional: arc == ArcType::Optional,
                required: arc == ArcType::Required,
                value,
                doc,
                attrs,
            });
        }
        if m.ellipsis {
            decls.push(Decl::Ellipsis);
        }
        let s = Expr::Struct(decls);
        if m.conjuncts.is_empty() {
            return s;
        }
        if m.structs > 0 || matches!(&s, Expr::Struct(d) if !d.is_empty()) {
            m.conjuncts.push(s);
        }
        if m.conjuncts.len() == 1 {
            return m.conjuncts.pop().unwrap_or(Expr::Top);
        }
        Expr::And(m.conjuncts)
    }

    fn add_expr(&mut self, m: &mut Merge, e: ExprId, env: EnvId, embed: bool, depth: u32) {
        match self.eng.prog.ir(e).clone() {
            Ir::Struct(sid) => {
                let lit = self.eng.prog.strukt(sid).clone();
                let complex = lit.decls.iter().any(|d| {
                    matches!(
                        d,
                        IrDecl::Pattern { .. } | IrDecl::Dynamic { .. } | IrDecl::Comprehension(_)
                    )
                });
                if complex {
                    let s = self.ir_syntax(e, depth);
                    m.embeds.push(s);
                    return;
                }
                m.structs += 1;
                for &(_, id) in self.eng.prog.struct_lets(sid) {
                    if !m.lets.contains(&id) {
                        m.lets.push(id);
                    }
                }
                for d in lit.decls {
                    match d {
                        IrDecl::Field { label, arc, value } => {
                            match m.fields.iter_mut().find(|f| f.0 == label) {
                                Some(f) => {
                                    f.1 = f.1.unify(arc);
                                    f.2.push(value);
                                }
                                None => m.fields.push((label, arc, vec![value])),
                            }
                        }
                        IrDecl::Ellipsis => m.ellipsis = true,
                        IrDecl::Embed(x) => self.add_expr(m, x, env, true, depth),
                        _ => {}
                    }
                }
            }
            Ir::Unify(x, y) if !embed => {
                self.add_expr(m, x, env, false, depth);
                self.add_expr(m, y, env, false, depth);
            }
            _ if self.self_contained(e) => m.values.push(Conjunct {
                expr: ConjExpr::Expr(e),
                env,
                close: CloseCtx::default(),
            }),
            _ => {
                let s = self.ir_syntax(e, depth);
                if embed {
                    m.embeds.push(s);
                } else {
                    m.conjuncts.push(s);
                }
            }
        }
    }

    fn self_contained(&self, e: ExprId) -> bool {
        match self.eng.prog.ir(e) {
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
    fn value_syntax(&mut self, v: VertexId, depth: u32) -> Expr {
        if let Some(l) = self.literal(v) {
            return lit_expr(l);
        }
        let k = self.incomplete_kind(v);
        let cs = self.constraints(v);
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
        let mut out = Vec::new();
        if implied != Kind::BOTTOM && implied != k {
            out.push(Expr::Kind(k));
        }
        let mut vals = self.validators(v).into_iter();
        for c in cs {
            out.push(match c {
                Constraint::Bound { op, value } => Expr::Bound(op, Box::new(lit_expr(value))),
                Constraint::Validator { name, .. } => {
                    let args = vals.next().map_or_else(Vec::new, |(_, a)| a);
                    let args = args
                        .into_iter()
                        .map(|a| match self.literal(a) {
                            Some(l) => lit_expr(l),
                            None if depth < MAX_DEPTH => self.def_syntax(a),
                            None => Expr::Top,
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
        let pos = self.eng.prog.pos(e);
        let mut leaves = Vec::new();
        let mut stack = vec![e];
        while let Some(x) = stack.pop() {
            if self.eng.prog.pos(x) != pos {
                return None;
            }
            match self.eng.prog.ir(x) {
                Ir::Unify(a, b) => {
                    stack.push(*b);
                    stack.push(*a);
                }
                _ => leaves.push(x),
            }
        }
        let num = |x: ExprId, want: BoundOp| match self.eng.prog.ir(x) {
            Ir::Bound { op, x } if *op == want => match self.eng.prog.ir(*x) {
                Ir::Num(n) => Some(n.clone()),
                _ => None,
            },
            _ => None,
        };
        let same = |n: &Num, s: &str| {
            parse_literal(s).is_ok_and(|m| m.compare(n) == std::cmp::Ordering::Equal)
        };
        let (lo, hi) = match leaves.as_slice() {
            [k, lo] if matches!(self.eng.prog.ir(*k), Ir::Basic(_)) => {
                (num(*lo, BoundOp::Ge)?, None)
            }
            [k, lo, hi] if matches!(self.eng.prog.ir(*k), Ir::Basic(_)) => {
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

    fn clauses(&mut self, cs: &[IrClause], depth: u32) -> Vec<Clause> {
        cs.iter()
            .map(|c| match c {
                IrClause::For { key, value, src } => Clause::For {
                    key: key.map(|k| k.selector(&self.eng.int)),
                    value: value.selector(&self.eng.int),
                    source: self.ir_syntax(*src, depth + 1),
                },
                IrClause::If(x) => Clause::If(self.ir_syntax(*x, depth + 1)),
                IrClause::Let { label, expr } => Clause::Let {
                    name: label.selector(&self.eng.int),
                    value: self.ir_syntax(*expr, depth + 1),
                },
            })
            .collect()
    }

    fn let_decl(&mut self, id: crate::ir::LetId, depth: u32) -> Decl {
        let x = self.eng.prog.let_expr(id);
        Decl::Let {
            name: self.eng.prog.let_name(id).to_owned(),
            value: self.ir_syntax(x, depth + 1),
        }
    }

    /// An IR expression as syntax.
    pub(crate) fn ir_syntax(&mut self, e: ExprId, depth: u32) -> Expr {
        if depth > MAX_DEPTH {
            return Expr::Top;
        }
        let d = depth + 1;
        let b = |rt: &mut Runtime, x: ExprId| Box::new(rt.ir_syntax(x, d));
        match self.eng.prog.ir(e).clone() {
            Ir::Top => Expr::Top,
            Ir::Bottom(_) => Expr::Bottom,
            Ir::Null => Expr::Null,
            Ir::Bool(x) => Expr::Bool(x),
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
                exprs: exprs.into_iter().map(|x| self.ir_syntax(x, d)).collect(),
                bytes,
            },
            Ir::Struct(sid) => {
                let lit = self.eng.prog.strukt(sid).clone();
                let lets = self.eng.prog.struct_lets(sid).to_vec();
                let mut out = Vec::with_capacity(lit.decls.len() + lets.len());
                let n = lit.decls.len();
                for (i, decl) in lit.decls.into_iter().enumerate() {
                    for &(_, id) in lets.iter().filter(|(at, _)| *at as usize == i) {
                        out.push(self.let_decl(id, d));
                    }
                    out.push(match decl {
                        IrDecl::Field { label, arc, value } => {
                            let meta = self.eng.prog.meta.get(&value).cloned();
                            Decl::Field {
                                label: label.selector(&self.eng.int),
                                optional: arc == ArcType::Optional,
                                required: arc == ArcType::Required,
                                value: self.ir_syntax(value, d),
                                doc: meta
                                    .as_ref()
                                    .and_then(|m| m.doc.as_ref().map(ToString::to_string)),
                                attrs: meta.map_or_else(Vec::new, |m| {
                                    m.attrs
                                        .iter()
                                        .map(|(n, b)| Attr {
                                            name: n.to_string(),
                                            body: b.to_string(),
                                        })
                                        .collect()
                                }),
                            }
                        }
                        IrDecl::Dynamic {
                            key, arc, value, ..
                        } => Decl::Dynamic {
                            key: self.ir_syntax(key, d),
                            optional: arc == ArcType::Optional,
                            required: arc == ArcType::Required,
                            value: self.ir_syntax(value, d),
                        },
                        IrDecl::Pattern { filter, value } => Decl::Pattern {
                            filter: self.ir_syntax(filter, d),
                            value: self.ir_syntax(value, d),
                        },
                        IrDecl::Ellipsis => Decl::Ellipsis,
                        IrDecl::Embed(x) => Decl::Embed(self.ir_syntax(x, d)),
                        IrDecl::Comprehension(c) => Decl::Comprehension {
                            clauses: self.clauses(&c.clauses, d),
                            body: self.ir_syntax(c.body, d),
                        },
                    });
                }
                for &(_, id) in lets.iter().filter(|(at, _)| *at as usize >= n) {
                    out.push(self.let_decl(id, d));
                }
                Expr::Struct(out)
            }
            Ir::List { elems, rest } => Expr::List {
                elems: elems
                    .into_iter()
                    .map(|el| match el {
                        ListElem::Expr(x) => Elem::Expr(self.ir_syntax(x, d)),
                        ListElem::Comprehension(c) => Elem::Comprehension {
                            clauses: self.clauses(&c.clauses, d),
                            body: self.ir_syntax(c.body, d),
                        },
                    })
                    .collect(),
                rest: rest.map(|r| r.map(|x| b(self, x))),
            },
            Ir::FieldRef { label, .. } => Expr::Ident(label.selector(&self.eng.int)),
            Ir::LabelRef { .. } | Ir::ValueRef { .. } => match self.eng.prog.ref_name(e) {
                Some(n) => Expr::Ident(n.to_owned()),
                None => Expr::Top,
            },
            Ir::SelfRef => Expr::Ident("self".into()),
            Ir::LetRef { id, .. } => Expr::Ident(self.eng.prog.let_name(id).to_owned()),
            Ir::Import(p) => Expr::Import(
                self.eng
                    .pkgs
                    .get(p.0 as usize)
                    .map_or_else(String::new, |p| p.path.clone()),
            ),
            Ir::Builtin(f) => Expr::Builtin(
                self.eng
                    .registry
                    .func(f)
                    .map_or_else(String::new, |f| f.name.clone()),
            ),
            Ir::Selector { x, label } => Expr::Selector(b(self, x), label.selector(&self.eng.int)),
            Ir::Index { x, index } => Expr::Index(b(self, x), b(self, index)),
            Ir::Slice { x, lo, hi } => {
                Expr::Slice(b(self, x), lo.map(|y| b(self, y)), hi.map(|y| b(self, y)))
            }
            Ir::Call { func, args } => Expr::Call(
                b(self, func),
                args.into_iter().map(|x| self.ir_syntax(x, d)).collect(),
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
                let mut out = Vec::new();
                for z in [x, y] {
                    match self.ir_syntax(z, d) {
                        Expr::And(xs) if matches!(self.eng.prog.ir(z), Ir::Unify(..)) => {
                            out.extend(xs);
                        }
                        other => out.push(other),
                    }
                }
                Expr::And(out)
            }
            Ir::Disjunction { elems, .. } => Expr::Or(
                elems
                    .into_iter()
                    .map(|(x, def)| (self.ir_syntax(x, d), def))
                    .collect(),
            ),
            Ir::Open(x) => Expr::Open(b(self, x)),
        }
    }
}
