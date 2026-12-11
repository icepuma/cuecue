//! [`SchemaValue`] over the `cuecue` facade's introspection API, so that evaluated values
//! can be exported with [`crate::generate`].

use std::cell::RefCell;

use cuecue::{Constraint, Context, Value};

use crate::generate::{Field, FieldKind, Kind, Literal, Op, SchemaValue};
use crate::path::{CuePath, Selector};

/// A value of a [`Context`] seen as a schema. `root` is what references are resolved from
/// (the package or file value).
#[derive(Clone, Debug)]
pub struct CueValue<'c> {
    ctx: &'c RefCell<Context>,
    root: Value,
    node: N,
}

#[derive(Clone, Debug)]
enum N {
    /// A value with its bounds and validators.
    Value(Value),
    /// A value without them (its constraints are listed beside it in an `&`).
    Bare(Value),
    /// A disjunct written as a reference.
    Ref(Value, cuecue::Reference),
    Bound(&'static str, Literal),
    Call(String, Vec<Value>),
    Func(String),
    Lit(Literal),
    /// `_`, the elements of a list nothing is known about.
    Top,
}

impl<'c> CueValue<'c> {
    #[must_use]
    pub fn new(ctx: &'c RefCell<Context>, root: Value, v: Value) -> Self {
        CueValue {
            ctx,
            root,
            node: N::Value(v),
        }
    }

    fn with(&self, node: N) -> Self {
        CueValue {
            ctx: self.ctx,
            root: self.root,
            node,
        }
    }

    fn value(&self) -> Option<Value> {
        match self.node {
            N::Value(v) | N::Bare(v) | N::Ref(v, _) => Some(v),
            _ => None,
        }
    }
}

fn literal(l: cuecue::Literal) -> Literal {
    match l {
        cuecue::Literal::Null => Literal::Null,
        cuecue::Literal::Bool(b) => Literal::Bool(b),
        cuecue::Literal::Num(n) if n.is_int() => Literal::Int(n.to_cue()),
        cuecue::Literal::Num(n) => Literal::Float(n.to_cue()),
        cuecue::Literal::String(s) => Literal::String(s),
        cuecue::Literal::Bytes(b) => Literal::String(String::from_utf8_lossy(&b).into_owned()),
    }
}

fn lit_kind(l: &Literal) -> Kind {
    match l {
        Literal::Null => Kind::NULL,
        Literal::Bool(_) => Kind::BOOL,
        Literal::Int(_) => Kind::INT,
        Literal::Float(_) => Kind::FLOAT,
        Literal::String(_) => Kind::STRING,
        Literal::List(_) => Kind::LIST,
        Literal::Struct(_) => Kind::STRUCT,
    }
}

fn selector(s: &str) -> Selector {
    if s.starts_with("_#") {
        Selector::HiddenDef(s.to_owned())
    } else if s.starts_with('#') {
        Selector::Def(s.to_owned())
    } else if s.starts_with('_') {
        Selector::Hidden(s.to_owned())
    } else if let Some(q) = s.strip_prefix('"').and_then(|q| q.strip_suffix('"')) {
        Selector::Str(q.to_owned())
    } else {
        Selector::Str(s.to_owned())
    }
}

/// A standard library package, whose references are builtins.
fn is_builtin(pkg: &str) -> bool {
    const STD: &[&str] = &[
        "crypto/ed25519",
        "crypto/hmac",
        "crypto/md5",
        "crypto/sha1",
        "crypto/sha256",
        "crypto/sha512",
        "encoding/base64",
        "encoding/csv",
        "encoding/hex",
        "encoding/json",
        "encoding/toml",
        "encoding/yaml",
        "html",
        "list",
        "math",
        "math/bits",
        "net",
        "path",
        "regexp",
        "strconv",
        "strings",
        "struct",
        "text/tabwriter",
        "text/template",
        "time",
        "uuid",
    ];
    STD.contains(&pkg)
}

fn bound_op(op: &str) -> Op {
    match op {
        "<" => Op::Less,
        "<=" => Op::LessEqual,
        ">" => Op::Greater,
        ">=" => Op::GreaterEqual,
        "==" => Op::Equal,
        "!=" => Op::NotEqual,
        "=~" => Op::RegexMatch,
        "!~" => Op::NotRegexMatch,
        _ => Op::Other,
    }
}

impl SchemaValue for CueValue<'_> {
    fn expr(&self) -> (Op, Vec<Self>) {
        match &self.node {
            N::Value(v) => {
                let v = *v;
                let mut ctx = self.ctx.borrow_mut();
                if ctx.reference(v).is_some() {
                    return (Op::None, Vec::new());
                }
                if let Some(d) = ctx.disjunction(v) {
                    let mut refs = d.references.into_iter();
                    let a = d
                        .values
                        .into_iter()
                        .map(|x| match refs.next().flatten() {
                            Some(r) => self.with(N::Ref(x, r)),
                            None => self.with(N::Value(x)),
                        })
                        .collect();
                    return (Op::Or, a);
                }
                let cs = ctx.constraints(v);
                if cs.is_empty() {
                    return (Op::None, Vec::new());
                }
                if let [
                    Constraint::Bound {
                        op: op @ ("==" | "!="),
                        value,
                    },
                ] = cs.as_slice()
                {
                    return (
                        bound_op(op),
                        vec![self.with(N::Lit(literal(value.clone())))],
                    );
                }
                // ponytail: the facade does not say whether the kind was written (`int & >0`)
                // or implied by the constraints (`>0`); drop it only when it adds nothing.
                let implied = cs.iter().fold(Kind::TOP.0, |k, c| {
                    k & self
                        .with(match c {
                            Constraint::Bound { op, value } => N::Bound(op, literal(value.clone())),
                            Constraint::Validator { name, .. } => N::Func(name.clone()),
                        })
                        .incomplete_kind()
                        .0
                });
                let mut vals = ctx.validators(v).into_iter();
                let mut a = Vec::new();
                let kind = ctx.incomplete_kind(v).bits();
                // A list conjunct (`[bool, bool] & list.UniqueItems()`) is kept: its elements
                // are not implied by the validators.
                let list_body = kind == Kind::LIST.0
                    && (ctx.list_info(v) == Some(false)
                        || !ctx.fields(v).is_empty()
                        || ctx.any_element(v).is_some());
                if kind != implied || list_body {
                    a.push(self.with(N::Bare(v)));
                }
                for c in cs {
                    a.push(self.with(match c {
                        Constraint::Bound { op, value } => N::Bound(op, literal(value)),
                        Constraint::Validator { name, .. } => {
                            N::Call(name, vals.next().map_or_else(Vec::new, |(_, a)| a))
                        }
                    }));
                }
                // A lone bound is the expression itself (Go: `>=1` is a unary expression).
                if let [
                    x @ CueValue {
                        node: N::Bound(..), ..
                    },
                ] = a.as_slice()
                {
                    return x.expr();
                }
                (Op::And, a)
            }
            N::Bound(op, l) => (bound_op(op), vec![self.with(N::Lit(l.clone()))]),
            N::Call(name, args) => {
                let mut a = vec![self.with(N::Func(name.clone()))];
                a.extend(args.iter().map(|&x| self.with(N::Value(x))));
                (Op::Call, a)
            }
            _ => (Op::None, Vec::new()),
        }
    }

    fn reference(&self) -> Option<(Self, CuePath)> {
        let r = match &self.node {
            N::Value(v) => self.ctx.borrow_mut().reference(*v)?,
            N::Ref(_, r) => r.clone(),
            _ => return None,
        };
        if is_builtin(&r.package) {
            let short = r.package.rsplit('/').next().unwrap_or(&r.package);
            let name = format!("{short}.{}", r.path.join("."));
            return Some((self.with(N::Func(name)), CuePath::default()));
        }
        let path = CuePath(r.path.iter().map(|s| selector(s)).collect());
        Some((self.with(N::Value(self.root)), path))
    }

    fn lookup(&self, path: &CuePath) -> Option<Self> {
        let root = self.value()?;
        let p: Vec<String> = path.0.iter().map(ToString::to_string).collect();
        let v = self.ctx.borrow_mut().lookup(root, &p.join("."))?;
        Some(self.with(N::Value(v)))
    }

    fn kind(&self) -> Kind {
        if let Some(l) = self.literal() {
            return lit_kind(&l);
        }
        let k = self.incomplete_kind();
        if self.value().is_some() && (k == Kind::STRUCT || k == Kind::LIST) {
            k
        } else {
            Kind::BOTTOM
        }
    }

    fn incomplete_kind(&self) -> Kind {
        match &self.node {
            N::Value(v) | N::Bare(v) | N::Ref(v, _) => {
                Kind(self.ctx.borrow_mut().incomplete_kind(*v).bits())
            }
            N::Bound(op, l) => match (bound_op(op), l) {
                (Op::RegexMatch | Op::NotRegexMatch, _) => Kind::STRING,
                // Go's `BoundValue.Kind`.
                (Op::NotEqual, Literal::Null) => Kind(Kind::TOP.0 & !Kind::NULL.0),
                (Op::NotEqual, Literal::Int(_) | Literal::Float(_)) => Kind::NUMBER,
                (Op::NotEqual, l) => lit_kind(l),
                (_, Literal::Int(_) | Literal::Float(_)) => Kind::NUMBER,
                (_, l) => lit_kind(l),
            },
            N::Call(name, _) | N::Func(name) => match name.split('.').next().unwrap_or("") {
                "strings" | "time" => Kind::STRING,
                "list" => Kind::LIST,
                "math" => Kind::NUMBER,
                "struct" => Kind::STRUCT,
                _ => Kind::TOP,
            },
            N::Top => Kind::TOP,
            N::Lit(l) => lit_kind(l),
        }
    }

    fn literal(&self) -> Option<Literal> {
        match &self.node {
            N::Value(v) | N::Bare(v) | N::Ref(v, _) => {
                self.ctx.borrow_mut().literal(*v).map(literal)
            }
            N::Lit(l) => Some(l.clone()),
            _ => None,
        }
    }

    fn func_name(&self) -> Option<String> {
        match &self.node {
            N::Func(n) => Some(n.clone()),
            N::Value(_) | N::Ref(..) => match self.reference() {
                Some((
                    CueValue {
                        node: N::Func(n), ..
                    },
                    _,
                )) => Some(n),
                _ => None,
            },
            _ => None,
        }
    }

    fn fields(&self) -> Vec<Field<Self>> {
        let Some(v) = self.value() else {
            return Vec::new();
        };
        let fs = self.ctx.borrow_mut().fields(v);
        fs.into_iter()
            .filter(|f| !f.is_definition() && !f.is_hidden())
            .map(|f| Field {
                kind: if f.required {
                    FieldKind::Required
                } else if f.optional {
                    FieldKind::Optional
                } else {
                    FieldKind::Regular
                },
                name: f.name,
                value: self.with(N::Value(f.value)),
            })
            .collect()
    }

    fn patterns(&self) -> Vec<(Self, Self)> {
        let Some(v) = self.value() else {
            return Vec::new();
        };
        let ps = self.ctx.borrow_mut().patterns(v);
        ps.into_iter()
            .map(|(f, x)| (self.with(N::Value(f)), self.with(N::Value(x))))
            .collect()
    }

    fn any_field(&self) -> Option<Self> {
        let v = self.value()?;
        let a = self.ctx.borrow_mut().any_field(v)?;
        Some(self.with(N::Value(a)))
    }

    fn list(&self) -> (Vec<Self>, Option<Self>) {
        let Some(v) = self.value() else {
            return (Vec::new(), None);
        };
        let mut ctx = self.ctx.borrow_mut();
        let elems = ctx
            .fields(v)
            .into_iter()
            .map(|f| self.with(N::Value(f.value)))
            .collect();
        let rest = match ctx.list_info(v) {
            Some(false) => None,
            Some(true) => Some(ctx.any_element(v).map_or(N::Top, N::Value)),
            None => Some(N::Top),
        };
        let rest = rest.map(|n| self.with(n));
        (elems, rest)
    }

    fn is_closed(&self) -> bool {
        self.value()
            .is_some_and(|v| self.ctx.borrow_mut().is_closed(v))
    }

    fn is_closed_recursively(&self) -> bool {
        false
    }

    fn is_fully_concrete(&self) -> bool {
        self.value()
            .is_some_and(|v| self.ctx.borrow_mut().validate(v, true).is_ok())
    }

    fn doc(&self) -> Vec<String> {
        let N::Value(v) = self.node else {
            return Vec::new();
        };
        self.ctx
            .borrow()
            .doc(v)
            .map_or_else(Vec::new, |d| vec![d.trim().to_owned()])
    }

    fn default(&self) -> Option<Self> {
        let v = self.value()?;
        let d = self.ctx.borrow_mut().default(v)?;
        Some(self.with(N::Value(d)))
    }

    fn concrete(&self) -> Option<Literal> {
        if let N::Lit(l) = &self.node {
            return Some(l.clone());
        }
        let v = self.value()?;
        let mut ctx = self.ctx.borrow_mut();
        ctx.validate(v, true).ok()?;
        ctx.export(v).ok().map(exported)
    }

    fn attribute(&self, name: &str) -> Option<String> {
        let N::Value(v) = self.node else { return None };
        self.ctx.borrow().attribute(v, name)
    }

    fn definitions(&self) -> Vec<(String, Self)> {
        let Some(v) = self.value() else {
            return Vec::new();
        };
        let fs = self.ctx.borrow_mut().fields(v);
        fs.into_iter()
            .filter(|f| f.is_definition() && !f.is_hidden())
            .map(|f| (f.selector, self.with(N::Value(f.value))))
            .collect()
    }

    fn type_name(&self) -> Option<String> {
        let v = self.value()?;
        let mut ctx = self.ctx.borrow_mut();
        let kind = ctx.incomplete_kind(v).bits();
        let cs = ctx.constraints(v);
        if cs.is_empty() {
            return (kind == Kind::BYTES.0).then(|| "bytes".to_owned());
        }
        if let [Constraint::Validator { name, args }] = cs.as_slice() {
            return Some(match args.as_slice() {
                [] => name.clone(),
                [cuecue::Literal::String(a)] => format!("{name} ({a:?})"),
                _ => return None,
            });
        }
        let mut lo = None;
        let mut hi = None;
        for c in &cs {
            match c {
                Constraint::Bound {
                    op: ">=",
                    value: cuecue::Literal::Num(n),
                } => lo = Some(n.to_cue()),
                Constraint::Bound {
                    op: "<=",
                    value: cuecue::Literal::Num(n),
                } => hi = Some(n.to_cue()),
                _ => return None,
            }
        }
        let (lo, hi) = (lo?, hi?);
        SIZED
            .iter()
            .find(|(_, k, l, h)| *k == kind && *l == lo && *h == hi)
            .map(|(n, ..)| (*n).to_owned())
    }
}

/// Predeclared sized number types: name, kind bits, bounds as the evaluator prints them.
const SIZED: &[(&str, u16, &str, &str)] = &[
    ("int8", 4, "-128", "127"),
    ("int16", 4, "-32768", "32767"),
    ("int32", 4, "-2147483648", "2147483647"),
    ("int64", 4, "-9223372036854775808", "9223372036854775807"),
    ("uint8", 4, "0", "255"),
    ("uint16", 4, "0", "65535"),
    ("uint32", 4, "0", "4294967295"),
    ("uint64", 4, "0", "18446744073709551615"),
    (
        "float32",
        12,
        "-340282346638528859811704183484516925440.0",
        "340282346638528859811704183484516925440.0",
    ),
    (
        "float64",
        12,
        "-1.797693134862315708145274237317043567981e+308",
        "1.797693134862315708145274237317043567981e+308",
    ),
];

fn exported(e: cuecue::Exported) -> Literal {
    match e {
        cuecue::Exported::Null => Literal::Null,
        cuecue::Exported::Bool(b) => Literal::Bool(b),
        cuecue::Exported::Num(n) if n.is_int() => Literal::Int(n.to_cue()),
        cuecue::Exported::Num(n) => Literal::Float(n.to_cue()),
        cuecue::Exported::String(s) => Literal::String(s),
        cuecue::Exported::Bytes(b) => Literal::String(String::from_utf8_lossy(&b).into_owned()),
        cuecue::Exported::List(xs) => Literal::List(xs.into_iter().map(exported).collect()),
        cuecue::Exported::Struct(fs) => {
            Literal::Struct(fs.into_iter().map(|(k, v)| (k, exported(v))).collect())
        }
    }
}
