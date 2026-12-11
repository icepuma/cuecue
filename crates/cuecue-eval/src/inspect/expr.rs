//! A value's top-level expression and its operands as values (Go's `cue.Value.Expr`).

use crate::ir::{ArcType, BinOp, BoundOp, Decl, ExprId, Ir, StructLit, UnOp};
use crate::kind::Kind;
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
    /// `x[lo:hi]`: operands are `x` and the bounds that are present.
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
        let cs = self.eng.store.v(v).conjuncts.clone();
        match cs.as_slice() {
            [] => (Op::None, vec![v]),
            [c] => self.conjunct_expr(v, c),
            _ => (
                Op::And,
                cs.into_iter().map(|c| self.remake_conj(c)).collect(),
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
            expr: ConjExpr::Value(v),
            env,
            close: CloseCtx::default(),
        })
    }

    fn conjunct_expr(&mut self, v: VertexId, c: &Conjunct) -> (Op, Vec<VertexId>) {
        let e = match &c.expr {
            ConjExpr::Expr(e) => *e,
            ConjExpr::Value(Value::Bound(op, x)) => {
                let x = self.remake_value((**x).clone());
                return (bound_op(*op), vec![x]);
            }
            ConjExpr::Value(Value::Validator(vd)) => {
                let vd = vd.clone();
                let mut a = vec![self.remake_value(Value::Func(vd.func))];
                for x in &vd.args {
                    a.push(self.remake_value(x.clone()));
                }
                return (Op::Call, a);
            }
            ConjExpr::Value(_) => return (Op::None, vec![v]),
        };
        let (env, close) = (c.env, c.close);
        let re = |rt: &mut Runtime, x: ExprId| rt.remake(x, env, close);
        match self.eng.prog.ir(e).clone() {
            Ir::Unify(x, y) => (Op::And, vec![re(self, x), re(self, y)]),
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
                    return self.expr(*x);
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
                let mut a = vec![re(self, x)];
                a.extend(lo.into_iter().chain(hi).map(|y| re(self, y)));
                (Op::Slice, a)
            }
            Ir::Call { func, args } => {
                let f = match self.eng.prog.ir(func) {
                    Ir::Builtin(f) => Some(*f),
                    _ => None,
                };
                let name = f
                    .and_then(|f| self.eng.registry.func(f))
                    .map(|f| f.name.clone());
                if let (Some(n @ ("and" | "or")), [arg]) = (name.as_deref(), args.as_slice()) {
                    let op = if n == "and" { Op::And } else { Op::Or };
                    let l = re(self, *arg);
                    let elems: Vec<VertexId> =
                        self.fields(l).into_iter().map(|f| f.value).collect();
                    return match elems.as_slice() {
                        [] => (Op::None, vec![v]),
                        _ => (op, elems),
                    };
                }
                let mut a = vec![re(self, func)];
                a.extend(args.into_iter().map(|x| re(self, x)));
                (Op::Call, a)
            }
            Ir::Struct(sid) => self.struct_expr(v, e, sid, env, close),
            _ => (Op::None, vec![v]),
        }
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
        let embeds: Vec<ExprId> = lit
            .decls
            .iter()
            .filter_map(|d| match d {
                Decl::Embed(x) => Some(*x),
                _ => None,
            })
            .collect();
        if embeds.is_empty() {
            return (Op::None, vec![v]);
        }
        let inner = self.eng.new_env(Some(env), v);
        let mut a: Vec<VertexId> = embeds
            .into_iter()
            .map(|x| self.remake(x, inner, close))
            .collect();
        let fields: Vec<Decl> = lit
            .decls
            .into_iter()
            .filter(|d| !matches!(d, Decl::Embed(_)))
            .collect();
        if !fields.is_empty() {
            // ponytail: a fresh struct literal per call; memoize per `e` if hosts call this in
            // a loop.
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
            a.push(self.remake(s, env, close));
        }
        if let [x] = a.as_slice() {
            return self.expr(*x);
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
                    if j != i && !d2 && self.subsumes(vs[j], vs[i]) {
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
        match self.eng.value_of(w) {
            Value::Func(f) => self.eng.registry.func(f).map(|f| f.name.clone()),
            _ => None,
        }
    }
}
