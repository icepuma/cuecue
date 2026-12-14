//! A value's top-level expression and its operands as values (Go's `cue.Value.Expr`).

use crate::ir::{ArcType, BinOp, BoundOp, Decl, ExprId, Ir, Pos, StructLit, UnOp};
use crate::kind::{DefaultMode, Kind};
use crate::label::Label;
use crate::runtime::Runtime;
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};
use crate::value::Value;

/// The operator of a value's expression (Go's `cue.Op`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Op {
    /// Not an operation: the single operand, if any, is the value itself.
    None,
    /// `a & b`, or several conjuncts.
    And,
    /// `a | b`.
    Or,
    /// `x.sel` or a plain identifier: operands are the scope and the selector as a string.
    Selector,
    /// `x[i]`
    Index,
    /// `x[lo:hi]`: operands are `x`, `lo` and `hi`. Omitted bounds do not exist.
    Slice,
    /// `f(args)` or a validator: the first operand is the function.
    Call,
    /// `"a\(x)b"`: operands are the parts, strings and expressions alternating.
    Interpolation,
    /// `x...`
    Spread,
    /// `!x`
    Not,
    /// `&&`
    BoolAnd,
    /// `||`
    BoolOr,
    /// `==`, or the bound `==x`.
    Equal,
    /// `!=`
    NotEqual,
    /// `<`
    Less,
    /// `<=`
    LessEqual,
    /// `>`
    Greater,
    /// `>=`
    GreaterEqual,
    /// `=~`
    RegexMatch,
    /// `!~`
    NotRegexMatch,
    /// `+`, also unary.
    Add,
    /// `-`, also unary.
    Subtract,
    /// `*`
    Multiply,
    /// `/`
    Divide,
}

impl Op {
    /// The operator token (`&`, `>=`, ...), or `""` for `None`, selectors, calls and the like.
    #[must_use]
    pub fn token(self) -> &'static str {
        match self {
            Op::And => "&",
            Op::Or => "|",
            Op::Not => "!",
            Op::BoolAnd => "&&",
            Op::BoolOr => "||",
            Op::Equal => "==",
            Op::NotEqual => "!=",
            Op::Less => "<",
            Op::LessEqual => "<=",
            Op::Greater => ">",
            Op::GreaterEqual => ">=",
            Op::RegexMatch => "=~",
            Op::NotRegexMatch => "!~",
            Op::Add => "+",
            Op::Subtract => "-",
            Op::Multiply => "*",
            Op::Divide => "/",
            Op::Spread => "...",
            _ => "",
        }
    }
}

fn bound_op(op: BoundOp) -> Op {
    match op {
        BoundOp::Lt => Op::Less,
        BoundOp::Le => Op::LessEqual,
        BoundOp::Gt => Op::Greater,
        BoundOp::Ge => Op::GreaterEqual,
        BoundOp::Ne => Op::NotEqual,
        BoundOp::Eq => Op::Equal,
        BoundOp::Match => Op::RegexMatch,
        BoundOp::NotMatch => Op::NotRegexMatch,
    }
}

fn bin_op(op: BinOp) -> Op {
    match op {
        BinOp::Add => Op::Add,
        BinOp::Sub => Op::Subtract,
        BinOp::Mul => Op::Multiply,
        BinOp::Div => Op::Divide,
        BinOp::Eq => Op::Equal,
        BinOp::Ne => Op::NotEqual,
        BinOp::Lt => Op::Less,
        BinOp::Le => Op::LessEqual,
        BinOp::Gt => Op::Greater,
        BinOp::Ge => Op::GreaterEqual,
        BinOp::Match => Op::RegexMatch,
        BinOp::NotMatch => Op::NotRegexMatch,
        BinOp::And => Op::BoolAnd,
        BinOp::Or => Op::BoolOr,
    }
}

impl Runtime {
    /// The top-level operation of `v` as written and its operands as values (Go's
    /// `Value.Expr`): `#Score & >0` is `(And, [#Score, >0])`, `>0` is `(Greater, [0])`,
    /// `strings.MinRunes(3)` is `(Call, [strings.MinRunes, 3])`. A value with several
    /// conjuncts is `And` of them. Operands are detached values: their references resolve
    /// where `v`'s did, so [`Runtime::reference`] works on them.
    pub fn expr(&mut self, v: VertexId) -> (Op, Vec<VertexId>) {
        if self.eng.store.zero == Some(v) {
            return (Op::None, Vec::new());
        }
        if self.eng.store.v(v).evaluated_data() {
            return self.eval_expr(v);
        }
        let cs = self.eng.store.v(v).conjuncts.clone();
        let start = self.eng.store.vertices.len();
        let (op, xs) = match cs.as_slice() {
            [] => return (Op::None, vec![v]),
            [c] => self.conjunct_expr(v, c),
            _ => (
                Op::And,
                cs.into_iter().map(|c| self.remake_conj(c)).collect(),
            ),
        };
        self.place_operands(v, start, &xs);
        (op, xs)
    }

    // Only reparent detached operands made by this call. Remaking an
    // existing vertex would change other references and can create a cycle.
    fn place_operands(&mut self, v: VertexId, start: usize, xs: &[VertexId]) {
        let owner = self.declaration_vertex(v);
        for &x in xs {
            let y = self.eng.store.v(x);
            if x.0 as usize >= start
                && self.eng.store.zero != Some(x)
                && y.parent.is_none()
                && y.label == Label::index(0)
            {
                self.place_result(owner, x);
            }
        }
    }

    /// The top-level operation of `v`'s evaluated value and its operands (Go's
    /// `v.Eval().Expr()`): an unresolved disjunction is `Or` of its alternatives (a default
    /// that another alternative subsumes left out), a value with bounds or validators is
    /// `And` of those, simplified as evaluated, then the kind if they admit more
    /// (`int32 & >10` is `(And, [>10, int])`), a single bound is that bound, a single
    /// validator its call (`(Call, [list.UniqueItems])`); anything else is `(None, [v])`.
    pub fn eval_expr(&mut self, v: VertexId) -> (Op, Vec<VertexId>) {
        if self.eng.store.zero == Some(v) {
            return (Op::None, Vec::new());
        }
        let w = self.resolved(v);
        let start = self.eng.store.vertices.len();
        let (op, xs) = self.evaluated_operands(v, w);
        self.place_operands(v, start, &xs);
        (op, xs)
    }

    fn evaluated_operands(&mut self, v: VertexId, w: VertexId) -> (Op, Vec<VertexId>) {
        let x = self.eng.store.v(w);
        if x.err.is_some() || x.scalar.as_ref().is_some_and(Value::is_concrete_scalar) {
            return (Op::None, vec![v]);
        }
        if x.is_disjunction {
            let ds = x.disjunction_values();
            let values: Vec<VertexId> = ds
                .iter()
                .map(|d| self.eng.value_vertex(d.value.clone()))
                .collect();
            let mut a = Vec::new();
            for (i, d) in ds.iter().enumerate() {
                // Go: a default that a regular alternative subsumes adds nothing.
                if d.mode == DefaultMode::Is
                    && (0..ds.len())
                        .filter(|&j| ds[j].mode != DefaultMode::Is)
                        .any(|j| self.simplifies(values[j], values[i]))
                {
                    continue;
                }
                a.push(values[i]);
            }
            return match a.as_slice() {
                [x] => self.eval_expr(*x),
                _ => (Op::Or, a),
            };
        }
        let cs: Vec<Value> = x.constraints().iter().map(|c| c.0.clone()).collect();
        // Go: a struct or list keeps its validators beside its value (`[...int] &
        // list.MinItems(1)` is the list itself).
        if cs.is_empty() || x.is_struct || x.is_list {
            return match self.eng.value_of(w) {
                Value::Bound(op, b, ..) => {
                    let b = self.eng.value_vertex((*b).clone());
                    (bound_op(op), vec![b])
                }
                _ => (Op::None, vec![v]),
            };
        }
        // Go's `getValidators`: the bounds and validators, then the kind if they admit more
        // than it (`int32 & >10` is `>10 & int`; `list.UniqueItems()` is the validator).
        let nk = self.incomplete_kind(w);
        let kind = cs.iter().fold(Kind::TOP, |k, c| {
            k & match c {
                Value::Bound(op, b, ..) => crate::value::bound_kind(*op, b),
                Value::Validator(vd) => self
                    .eng
                    .registry
                    .func(vd.func)
                    .and_then(|f| f.params.first().copied())
                    .unwrap_or(Kind::TOP),
                other => other.scalar_kind(),
            }
        });
        let mut a = cs;
        // Go stores the lower and upper bounds separately from the other checks.
        a.sort_by_key(|c| match c {
            Value::Bound(BoundOp::Gt | BoundOp::Ge, ..) => 0,
            Value::Bound(BoundOp::Lt | BoundOp::Le, ..) => 1,
            _ => 2,
        });
        if !kind.leq(nk) {
            a.push(Value::Basic(nk));
        }
        match a.as_slice() {
            [Value::Bound(op, b, ..)] => {
                let b = self.eng.value_vertex((**b).clone());
                (bound_op(*op), vec![b])
            }
            // Go: a lone validator is its call.
            [Value::Validator(vd)] => {
                let vd = vd.clone();
                let mut xs = vec![self.eng.value_vertex(Value::Func(vd.func, None))];
                for (i, x) in vd.args.iter().enumerate() {
                    // An argument value is where it is written (Go's `Pos` of its `Src`).
                    let fresh = !matches!(x, Value::Vertex(_));
                    let w = self.eng.value_vertex(x.clone());
                    if let Some(&p) = vd.arg_pos.get(i)
                        && fresh
                        && !p.is_none()
                    {
                        self.eng.expand(w);
                        let x = self.eng.store.vm(w);
                        if x.scalar_pos.is_none() {
                            x.scalar_pos = p;
                        }
                    }
                    xs.push(w);
                }
                (Op::Call, xs)
            }
            _ => (
                Op::And,
                a.into_iter().map(|x| self.eng.value_vertex(x)).collect(),
            ),
        }
    }

    /// A detached vertex holding one conjunct.
    fn remake_conj(&mut self, c: Conjunct) -> VertexId {
        let t = self.eng.store.new_vertex(Label::index(0), None);
        let tx = self.eng.store.vm(t);
        tx.arc_type = ArcType::Member;
        tx.conjuncts.push(c);
        t
    }

    pub(crate) fn remake(&mut self, e: ExprId, env: EnvId, close: CloseCtx) -> VertexId {
        self.remake_conj(Conjunct {
            expr: ConjExpr::Expr(e),
            env,
            close,
        })
    }

    fn remake_value(&mut self, v: Value) -> VertexId {
        let env = self.eng.root_env();
        self.remake_conj(Conjunct {
            expr: ConjExpr::value(v),
            env,
            close: CloseCtx::default(),
        })
    }

    fn conjunct_expr(&mut self, v: VertexId, c: &Conjunct) -> (Op, Vec<VertexId>) {
        let e = match &c.expr {
            ConjExpr::Expr(e) => *e,
            ConjExpr::Value(Value::Bound(op, x, ..), _) => {
                let x = self.remake_value((**x).clone());
                return (bound_op(*op), vec![x]);
            }
            ConjExpr::Value(Value::Validator(vd), _) => {
                let vd = vd.clone();
                let mut a = vec![self.remake_value(Value::Func(vd.func, None))];
                for x in &vd.args {
                    a.push(self.remake_value(x.clone()));
                }
                return (Op::Call, a);
            }
            ConjExpr::Value(..) => return (Op::None, vec![v]),
        };
        let (env, close) = (c.env, c.close);
        let re = |rt: &mut Runtime, x: ExprId| rt.remake(x, env, close);
        match self.eng.prog.ir(e).clone() {
            Ir::Unify(x, y) => {
                // Predeclared ranges are one conjunction in Go's ADT.
                if self.eng.prog.ranges.contains_key(&e)
                    && let Ir::Unify(k, lo) = *self.eng.prog.ir(x)
                {
                    let mut args = Vec::new();
                    if matches!(self.eng.prog.ir(k), Ir::Basic(Kind::INT)) {
                        args.push(re(self, k));
                    }
                    args.extend([re(self, lo), re(self, y)]);
                    return (Op::And, args);
                }
                (Op::And, vec![re(self, x), re(self, y)])
            }
            Ir::Binary { op, x, y } => (bin_op(op), vec![re(self, x), re(self, y)]),
            Ir::Unary { op, x } => {
                let op = match op {
                    UnOp::Neg => Op::Subtract,
                    UnOp::Pos => Op::Add,
                    UnOp::Not => Op::Not,
                };
                (op, vec![re(self, x)])
            }
            Ir::Bound { op, x } => (bound_op(op), vec![re(self, x)]),
            Ir::Open(x) => (Op::Spread, vec![re(self, x)]),
            Ir::Disjunction { elems, .. } => {
                let keep = self.surviving(&elems, env, close);
                let a: Vec<VertexId> = keep.into_iter().map(|x| re(self, x)).collect();
                if let [x] = a.as_slice() {
                    return self.nested_expr(v, *x);
                }
                (Op::Or, a)
            }
            Ir::Interpolation { parts, exprs, .. } => {
                let mut a = Vec::new();
                for (i, p) in parts.iter().enumerate() {
                    a.push(self.remake_value(Value::Str(p.clone())));
                    if let Some(&x) = exprs.get(i) {
                        a.push(re(self, x));
                    }
                }
                (Op::Interpolation, a)
            }
            Ir::FieldRef { up, label } => {
                let scope = self.eng.env_up(env, up);
                let scope = self.eng.store.env(scope).vertex;
                // Go remakes a NodeLink here. The operand takes the referring
                // field's path but still points to the original lexical frame.
                self.eng.finalize(scope);
                let scope = if self.eng.fault(scope).is_some() {
                    // A NodeLink cannot import the fields of a failed frame.
                    self.remake_value(Value::Top)
                } else {
                    let link = self.eng.prog.add(Ir::Vertex(scope), Pos::NONE);
                    self.remake(link, env, CloseCtx::default())
                };
                let s = label.selector(&self.eng.int);
                (
                    Op::Selector,
                    vec![scope, self.remake_value(Value::Str(s.into()))],
                )
            }
            Ir::Selector { x, label } => {
                let s = label.selector(&self.eng.int);
                (
                    Op::Selector,
                    vec![re(self, x), self.remake_value(Value::Str(s.into()))],
                )
            }
            Ir::Index { x, index } => (Op::Index, vec![re(self, x), re(self, index)]),
            Ir::Slice { x, lo, hi } => {
                let bound = |rt: &mut Self, index| match index {
                    Some(y) => re(rt, y),
                    None => rt.eng.store.zero_value(),
                };
                (
                    Op::Slice,
                    vec![re(self, x), bound(self, lo), bound(self, hi)],
                )
            }
            Ir::Call { func, args, .. } => {
                if let (Ir::Builtin(f), [arg]) = (self.eng.prog.ir(func), args.as_slice()) {
                    let op = if self.eng.registry.lookup("", "and") == Some(*f) {
                        Some(Op::And)
                    } else if self.eng.registry.lookup("", "or") == Some(*f) {
                        Some(Op::Or)
                    } else {
                        None
                    };
                    if let Some(op) = op {
                        let list = re(self, *arg);
                        self.place_result(self.declaration_vertex(v), list);
                        return self.list_operands(list, op, self.eng.prog.pos(func));
                    }
                }
                let mut a = vec![re(self, func)];
                a.extend(args.into_iter().map(|x| re(self, x)));
                (Op::Call, a)
            }
            Ir::Struct(sid) => self.struct_expr(v, e, sid, env, close),
            _ => (Op::None, vec![v]),
        }
    }

    // A surviving term or sole embedding takes the field's path before
    // we inspect its own operands, which can include list elements.
    fn nested_expr(&mut self, v: VertexId, term: VertexId) -> (Op, Vec<VertexId>) {
        self.place_result(self.declaration_vertex(v), term);
        crate::engine::grow_stack(|| self.expr(term))
    }

    /// Go's `Value.Expr` interprets `and` and `or` through the list iterator.
    /// Empty and non-list arguments yield a single identity or error operand.
    fn list_operands(&mut self, list: VertexId, op: Op, pos: Pos) -> (Op, Vec<VertexId>) {
        let list = self.concrete_default(list).unwrap_or(list);
        if self.kind(list) == Kind::LIST {
            let (_, elements) = self.walk_members(list);
            if !elements.is_empty() {
                return (op, elements);
            }
        }
        let value = if op == Op::And {
            Value::Top
        } else {
            Value::bottom(crate::Bottom::incomplete("empty list in call to or").at(pos))
        };
        (Op::None, vec![self.remake_value(value)])
    }

    /// Go's embedding split: `{#A, b: 1}` is `And` of `#A` and `{b: 1}`.
    fn struct_expr(
        &mut self,
        v: VertexId,
        e: ExprId,
        sid: crate::ir::StructId,
        env: EnvId,
        close: CloseCtx,
    ) -> (Op, Vec<VertexId>) {
        let lit = self.eng.prog.strukt(sid).clone();
        // As in Go, an embedded value (`int`, `1`, `_`: an `adt.Value`) is a declaration
        // like the fields; only embedded expressions split the literal. The kind added to
        // the fields below is such a value, so the remade literal does not split again.
        let embedding = |rt: &Self, d: &Decl| matches!(d, Decl::Embed(x) if !is_value(rt.eng.prog.ir(*x)) && !rt.eng.prog.ranges.contains_key(x));
        let embeds: Vec<ExprId> = lit
            .decls
            .iter()
            .filter_map(|d| match d {
                Decl::Embed(x) if embedding(self, d) => Some(*x),
                _ => None,
            })
            .collect();
        if embeds.is_empty() {
            return (Op::None, vec![v]);
        }
        let fields: Vec<Decl> = lit
            .decls
            .into_iter()
            .filter(|d| !embedding(self, d))
            .collect();
        let rest = if fields.is_empty() {
            None
        } else {
            let k = self.incomplete_kind(v);
            let mut decls = Vec::new();
            if k != Kind::STRUCT && k != Kind::BOTTOM {
                let pos = self.eng.prog.pos(e);
                decls.push(Decl::Embed(self.eng.prog.add(Ir::Basic(k), pos)));
            }
            decls.extend(fields);
            let sid = self.eng.prog.add_struct(StructLit {
                decls,
                closed: lit.closed,
                legacy_embed: lit.legacy_embed,
            });
            let pos = self.eng.prog.pos(e);
            let s = self.eng.prog.add(Ir::Struct(sid), pos);
            Some(self.remake(s, env, close))
        };
        // Go: the embeddings see the fields through the struct of the fields alone, not
        // through `v`, which may be a disjunction they make (`#D: {{} | {c: #H}, #H: ...}`).
        let inner = self.eng.new_env(Some(env), rest.unwrap_or(v));
        let mut a: Vec<VertexId> = embeds
            .into_iter()
            .map(|x| self.remake(x, inner, close))
            .collect();
        a.extend(rest);
        if let [x] = a.as_slice() {
            return self.nested_expr(v, *x);
        }
        (Op::And, a)
    }

    /// The terms of a disjunction without the defaults another term subsumes (Go's
    /// `survivingDisjuncts`: `*1 | int` is `int`).
    pub(crate) fn surviving(
        &mut self,
        elems: &[(ExprId, bool)],
        env: EnvId,
        close: CloseCtx,
    ) -> Vec<ExprId> {
        let vs: Vec<VertexId> = elems
            .iter()
            .map(|&(x, _)| self.remake(x, env, close))
            .collect();
        let mut out = Vec::new();
        'outer: for (i, &(x, def)) in elems.iter().enumerate() {
            if def {
                for (j, &(_, d2)) in elems.iter().enumerate() {
                    if j != i && !d2 && self.simplifies(vs[j], vs[i]) {
                        continue 'outer;
                    }
                }
            }
            out.push(x);
        }
        out
    }

    /// The name of the builtin function `v` is, if any (`strings.MinRunes`, `close`).
    pub fn func_name(&mut self, v: VertexId) -> Option<String> {
        let w = self.resolved(v);
        let value = self.eng.value_of(w);
        let x = self.eng.store.v(w);
        let id = match (value, x.conjuncts.len(), x.constraints()) {
            (Value::Func(f, _), _, _) => f,
            // A unary builtin becomes a bare validator when inserted as a conjunct.
            (Value::Vertex(_), 1, [(Value::Validator(vd), _)])
                if vd.args.is_empty() && vd.src.is_none() =>
            {
                vd.func
            }
            _ => return None,
        };
        self.eng.registry.func(id).map(|f| f.name.clone())
    }
}

/// Whether `x` is a value (Go's `adt.Value`) rather than an expression to evaluate.
fn is_value(x: &Ir) -> bool {
    matches!(
        x,
        Ir::Basic(_)
            | Ir::Top
            | Ir::Null
            | Ir::Bool(_)
            | Ir::Num(_)
            | Ir::Str(_)
            | Ir::Bytes(_)
            | Ir::Bottom(_)
    )
}
