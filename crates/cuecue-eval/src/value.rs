//! Runtime values: the result of evaluating an expression.
//!
//! Scalars are stored inline; anything with structure (structs, lists, disjunctions, values with
//! fields) is a [`Value::Vertex`] pointing into the store. Cloning a value is cheap.

use std::sync::Arc;

use crate::builtin::FuncId;
use crate::error::Bottom;
use crate::ir::{BoundOp, ExprId, Pos};
use crate::kind::Kind;
use crate::num::Num;
use crate::store::{EnvId, VertexId};

#[derive(Clone, Debug)]
pub(crate) enum Value {
    Top,
    Null,
    Bool(bool),
    Num(Num),
    Str(Arc<str>),
    Bytes(Arc<[u8]>),
    /// A kind constraint such as `int` or `string`.
    Basic(Kind),
    /// `<5`, `!="x"`, `=~"^a"`.
    Bound(BoundOp, Arc<Value>),
    /// A builtin used as a validator, with its extra arguments: `strings.MinRunes(3)`.
    Validator(Arc<Validator>),
    /// A builtin function value, with the function types it was unified with (Go's
    /// `Builtin.Types`): those of its signature in the package text, and any it was tightened
    /// by.
    Func(FuncId, Option<Arc<Vec<FuncType>>>),
    /// A function value or type (experiment `functions`).
    Fn(Arc<FuncValue>),
    Vertex(VertexId),
    Bottom(Arc<Bottom>),
}

/// A function literal closed over the environment it was evaluated in (Go's `FuncType`, and
/// the head of a `FuncValue`). Two are the same when both are: Go compares the pointers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FuncType {
    /// The [`Ir::Func`](crate::ir::Ir::Func) expression.
    pub lit: ExprId,
    pub env: EnvId,
}

/// A function value or type (Go's `adt.FuncValue`): its literal, the function types it was
/// unified with, and the arguments bound by partial application, by parameter.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FuncValue {
    pub head: FuncType,
    pub types: Vec<FuncType>,
    pub args: Vec<Option<(ExprId, EnvId)>>,
    /// The calls in progress when the closure was created (Go's `born`), by call id: calling
    /// it at the call site of one of them is recursion.
    pub born: Vec<u32>,
}

impl FuncValue {
    /// The head signature followed by each signature retained by unification.
    pub(crate) fn signatures(&self) -> impl Iterator<Item = FuncType> + '_ {
        std::iter::once(self.head).chain(self.types.iter().copied())
    }

    /// Go's `FuncValue.IsPartial`: arguments are bound.
    pub(crate) fn is_partial(&self) -> bool {
        self.args.iter().any(Option::is_some)
    }
}

/// A partially applied builtin acting as a constraint.
#[derive(Clone, Debug)]
pub(crate) struct Validator {
    pub func: FuncId,
    /// Reference and definition chains inherited by nested schema checks.
    pub close: crate::store::CloseCtx,
    /// Original schema expressions for validators that resolve them per check.
    pub schemas: Option<(Vec<ExprId>, EnvId)>,
    pub args: Vec<Value>,
    /// The call that made the validator (Go's `BuiltinValidator.Src`); none for a bare one.
    pub src: Pos,
    /// The source positions of `args` (Go's `Pos` of each argument value).
    pub arg_pos: Vec<Pos>,
}

impl Validator {
    /// A validator used without a call (`time.Duration`) or made by a builtin.
    pub(crate) fn bare(func: FuncId, args: Vec<Value>) -> Validator {
        let arg_pos = vec![Pos::NONE; args.len()];
        Validator {
            func,
            close: crate::store::CloseCtx::default(),
            schemas: None,
            args,
            src: Pos::NONE,
            arg_pos,
        }
    }
}

impl Value {
    pub(crate) fn int(i: i64) -> Value {
        Value::Num(Num::int(i))
    }

    pub(crate) fn str(s: &str) -> Value {
        Value::Str(Arc::from(s))
    }

    pub(crate) fn bottom(b: Bottom) -> Value {
        Value::Bottom(Arc::new(b))
    }

    /// The kind of a non-vertex value. Vertices need the store; see `Eval::kind_of`.
    pub(crate) fn scalar_kind(&self) -> Kind {
        match self {
            Value::Top => Kind::TOP,
            Value::Null => Kind::NULL,
            Value::Bool(_) => Kind::BOOL,
            Value::Num(n) => crate::num::kind(n),
            Value::Str(_) => Kind::STRING,
            Value::Bytes(_) => Kind::BYTES,
            Value::Basic(k) => *k,
            Value::Bound(op, v) => bound_kind(*op, v),
            Value::Validator(_) => Kind::TOP,
            Value::Func(..) | Value::Fn(_) => Kind::FUNC,
            Value::Vertex(_) => Kind::TOP,
            Value::Bottom(_) => Kind::BOTTOM,
        }
    }

    /// Concrete scalar (not a constraint, not a vertex).
    pub(crate) fn is_concrete_scalar(&self) -> bool {
        matches!(
            self,
            Value::Null
                | Value::Bool(_)
                | Value::Num(..)
                | Value::Str(_)
                | Value::Bytes(_)
                | Value::Func(..)
                | Value::Fn(_)
        )
    }
}

/// The kinds a bound admits.
pub(crate) fn bound_kind(op: BoundOp, v: &Value) -> Kind {
    match op {
        BoundOp::Lt | BoundOp::Le | BoundOp::Gt | BoundOp::Ge => match v {
            Value::Num(..) => Kind::NUMBER,
            Value::Str(_) => Kind::STRING,
            Value::Bytes(_) => Kind::BYTES,
            _ => Kind::NUMBER | Kind::STRING | Kind::BYTES,
        },
        BoundOp::Match | BoundOp::NotMatch => Kind::STRING,
        // Like Go: `!=null` admits everything but null; otherwise the value's kind.
        BoundOp::Ne | BoundOp::Eq => match v {
            Value::Null if op == BoundOp::Ne => Kind::NOT_NULL,
            Value::Num(..) => Kind::NUMBER,
            other => other.scalar_kind(),
        },
    }
}

/// Equality of concrete scalars (numbers compare by value and kind).
pub(crate) fn scalar_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Num(x), Value::Num(y)) => x.compare(y).is_eq(),
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Bytes(x), Value::Bytes(y)) => x == y,
        (Value::Func(x, tx), Value::Func(y, ty)) => {
            x == y && equal_builtin_types(tx.as_deref(), ty.as_deref())
        }
        (Value::Fn(x), Value::Fn(y)) => {
            x.head == y.head
                && x.types.len() == y.types.len()
                && x.types.iter().all(|t| y.types.contains(t))
                && equal_args(&x.args, &y.args)
        }
        _ => false,
    }
}

/// Go's `equalFuncArgs`: the same arguments bound to the same parameters, compared by
/// expression and environment; a missing entry is an unbound parameter.
pub(crate) fn equal_args(a: &[Option<(ExprId, EnvId)>], b: &[Option<(ExprId, EnvId)>]) -> bool {
    (0..a.len().max(b.len())).all(|i| a.get(i).copied().flatten() == b.get(i).copied().flatten())
}

/// Go's `equalFuncTypes` of the types of two builtins (`Builtin.Types`): the same set.
pub(crate) fn equal_builtin_types(a: Option<&Vec<FuncType>>, b: Option<&Vec<FuncType>>) -> bool {
    let (a, b) = (
        a.map_or(&[][..], Vec::as_slice),
        b.map_or(&[][..], Vec::as_slice),
    );
    a.len() == b.len() && a.iter().all(|t| b.contains(t))
}
