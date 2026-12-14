//! [`SchemaValue`] over the `cuecue` facade's introspection API, so that evaluated values
//! can be exported with [`crate::generate`].

use std::cell::RefCell;
use std::rc::Rc;

use cuecue::{Constraint, Context, Value};

use crate::generate::{Field, FieldKind, Kind, Literal, Op, SchemaValue};
use crate::path::{CuePath, Selector};

/// A value of a [`Context`] seen as a schema. `root` is what references are resolved from
/// (the package or file value).
#[derive(Clone)]
pub struct CueValue<'c> {
    ctx: &'c RefCell<Context>,
    root: Value,
    node: N,
    /// The import path of the package `root` is, if it was reached through a reference.
    pkg: Option<Rc<str>>,
    resolve: Option<&'c Resolver<'c>>,
    /// [`SchemaValue::eval`]: `expr` gives the alternatives of an unresolved disjunction.
    evaluated: bool,
    /// Go's `Value.Path`, as reached from `root`.
    path: Rc<str>,
}

/// Gives the root value of an imported package by import path.
pub type Resolver<'c> = dyn Fn(&str) -> Option<Value> + 'c;

impl std::fmt::Debug for CueValue<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CueValue")
            .field("root", &self.root)
            .field("node", &self.node)
            .field("pkg", &self.pkg)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
enum N {
    Value(Value),
    Func(String),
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
            pkg: None,
            resolve: None,
            evaluated: false,
            path: "".into(),
        }
    }

    /// Resolves references into other packages with `resolve`: their definitions are then
    /// generated from those packages and named apart by package.
    #[must_use]
    pub fn with_resolver(mut self, resolve: &'c Resolver<'c>) -> Self {
        self.resolve = Some(resolve);
        self
    }

    fn with(&self, node: N) -> Self {
        CueValue {
            ctx: self.ctx,
            root: self.root,
            node,
            pkg: self.pkg.clone(),
            resolve: self.resolve,
            evaluated: false,
            path: self.path.clone(),
        }
    }

    /// The value `node` at selector `sel` below `self` (`[i]` is joined without a dot).
    fn child(&self, node: N, sel: &str) -> Self {
        let mut c = self.with(node);
        c.path = match (self.path.is_empty(), sel.starts_with('[')) {
            (true, _) | (false, true) => format!("{}{sel}", self.path).into(),
            (false, false) => format!("{}.{sel}", self.path).into(),
        };
        c
    }

    pub(crate) fn value(&self) -> Option<Value> {
        match self.node {
            N::Value(v) => Some(v),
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
        cuecue::Literal::Bytes(b) => Literal::Bytes(b),
    }
}

fn lit_kind(l: &Literal) -> Kind {
    match l {
        Literal::Null => Kind::NULL,
        Literal::Bool(_) => Kind::BOOL,
        Literal::Int(_) => Kind::INT,
        Literal::Float(_) => Kind::FLOAT,
        Literal::String(_) => Kind::STRING,
        Literal::Bytes(_) => Kind::BYTES,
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

impl SchemaValue for CueValue<'_> {
    fn same_value(&self, other: &Self) -> bool {
        match (&self.node, &other.node) {
            (N::Value(a), N::Value(b)) => a == b,
            _ => false,
        }
    }

    fn expr(&self) -> (Op, Vec<Self>) {
        match &self.node {
            N::Value(v) => {
                // Go's `v.Eval().Expr()` once evaluated.
                let (op, a) = if self.evaluated {
                    self.ctx.borrow_mut().eval_expr(*v)
                } else {
                    self.ctx.borrow_mut().expr(*v)
                };
                let op = match op {
                    cuecue::Op::None => Op::None,
                    cuecue::Op::And => Op::And,
                    cuecue::Op::Or => Op::Or,
                    cuecue::Op::Selector => Op::Selector,
                    cuecue::Op::Spread => Op::Spread,
                    cuecue::Op::RegexMatch => Op::RegexMatch,
                    cuecue::Op::NotRegexMatch => Op::NotRegexMatch,
                    cuecue::Op::Equal => Op::Equal,
                    cuecue::Op::NotEqual => Op::NotEqual,
                    cuecue::Op::Less => Op::Less,
                    cuecue::Op::LessEqual => Op::LessEqual,
                    cuecue::Op::Greater => Op::Greater,
                    cuecue::Op::GreaterEqual => Op::GreaterEqual,
                    cuecue::Op::Call => Op::Call,
                    _ => Op::Other,
                };
                // The operands of an evaluated value are evaluated: the arms of a resolved
                // disjunction are its disjuncts (Go's `Expr` of each is `NoOp`).
                let a = a.into_iter().map(|x| {
                    let mut c = self.with(N::Value(x));
                    c.evaluated = self.evaluated;
                    c
                });
                (op, a.collect())
            }
            _ => (Op::None, Vec::new()),
        }
    }

    fn reference(&self) -> Option<(Self, CuePath)> {
        let r = match &self.node {
            N::Value(v) => self.ctx.borrow_mut().reference(*v)?,
            _ => return None,
        };
        if is_builtin(&r.package) {
            let short = r.package.rsplit('/').next().unwrap_or(&r.package);
            let name = format!("{short}.{}", r.path.join("."));
            return Some((self.with(N::Func(name)), CuePath::default()));
        }
        let path = CuePath(r.path.iter().map(|s| selector(s)).collect());
        let pkg_root = match self.resolve {
            Some(f) if !r.package.is_empty() => f(&r.package),
            _ => None,
        };
        let mut root = self.with(N::Value(self.root));
        root.path = "".into();
        if let Some(p) = pkg_root {
            root.root = p;
            root.node = N::Value(p);
        }
        // `main:N` is an instance loaded without an import path: the root's own.
        if !r.package.is_empty() && !r.package.starts_with("main:") {
            root.pkg = Some(r.package.into());
        }
        Some((root, path))
    }

    fn lookup(&self, path: &CuePath) -> Option<Self> {
        let root = self.value()?;
        let p: Vec<String> = path.0.iter().map(ToString::to_string).collect();
        let v = self.ctx.borrow_mut().lookup(root, &p.join("."))?;
        let mut c = self.with(N::Value(v));
        c.path = path.to_string().into();
        Some(c)
    }

    fn kind(&self) -> Kind {
        if let Some(l) = self.literal() {
            return lit_kind(&l);
        }
        match self.value() {
            Some(v) => Kind(self.ctx.borrow_mut().kind(v).bits()),
            None => Kind::BOTTOM,
        }
    }

    fn incomplete_kind(&self) -> Kind {
        match &self.node {
            N::Value(v) => Kind(self.ctx.borrow_mut().incomplete_kind(*v).bits()),
            N::Func(name) => match name.split('.').next().unwrap_or("") {
                "strings" | "time" => Kind::STRING,
                "list" => Kind::LIST,
                "math" => Kind::NUMBER,
                "struct" => Kind::STRUCT,
                _ => Kind::TOP,
            },
            N::Top => Kind::TOP,
        }
    }

    fn literal(&self) -> Option<Literal> {
        match &self.node {
            N::Value(v) => self.ctx.borrow_mut().literal(*v).map(literal),
            _ => None,
        }
    }

    fn func_name(&self) -> Option<String> {
        match &self.node {
            N::Func(n) => Some(n.clone()),
            N::Value(v) => {
                if let Some(n) = self.ctx.borrow_mut().func_name(*v) {
                    return Some(n);
                }
                match self.reference() {
                    Some((
                        CueValue {
                            node: N::Func(n), ..
                        },
                        _,
                    )) => Some(n),
                    _ => None,
                }
            }
            N::Top => None,
        }
    }

    fn is_incomplete(&self) -> bool {
        self.value()
            .is_some_and(|v| self.ctx.borrow_mut().is_incomplete(v))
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
                value: self.child(
                    N::Value(f.value),
                    &Selector::Str(f.name.clone()).to_string(),
                ),
                name: f.name,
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
        Some(self.child(N::Value(a), "[_]"))
    }

    fn list(&self) -> (Vec<Self>, Option<Self>) {
        let Some(v) = self.value() else {
            return (Vec::new(), None);
        };
        let mut ctx = self.ctx.borrow_mut();
        let elems = ctx
            .fields(v)
            .into_iter()
            .enumerate()
            .map(|(i, f)| self.child(N::Value(f.value), &format!("[{i}]")))
            .collect();
        let rest = match ctx.list_info(v) {
            Some(false) => None,
            Some(true) => Some(ctx.any_element(v).map_or(N::Top, N::Value)),
            None => Some(N::Top),
        };
        let rest = rest.map(|n| self.child(n, "[_]"));
        (elems, rest)
    }

    fn is_closed(&self) -> bool {
        self.value()
            .is_some_and(|v| self.ctx.borrow_mut().is_closed(v))
    }

    fn is_closed_recursively(&self) -> bool {
        self.value()
            .is_some_and(|v| self.ctx.borrow_mut().is_closed_recursively(v))
    }

    fn eval(&self) -> Self {
        let mut v = self.clone();
        v.evaluated = true;
        v
    }

    fn unify(&self, other: &Self) -> Option<Self> {
        let (a, b) = (self.value()?, other.value()?);
        let u = self.ctx.borrow_mut().unify_at(a, b);
        let mut v = self.with(N::Value(u));
        v.evaluated = false;
        Some(v)
    }

    fn unify_accept(&self, other: &Self, accept: &Self) -> Option<Self> {
        let (a, b, allowed) = (self.value()?, other.value()?, accept.value()?);
        let u = self.ctx.borrow_mut().unify_accept(a, b, allowed);
        let mut v = self.with(N::Value(u));
        v.evaluated = false;
        Some(v)
    }

    fn package(&self) -> String {
        self.pkg.as_deref().unwrap_or("").to_owned()
    }

    fn subsumes_raw(&self, other: &Self) -> bool {
        match (self.value(), other.value()) {
            (Some(a), Some(b)) => self.ctx.borrow_mut().subsumes_with(
                a,
                b,
                cuecue::SubsumeOptions {
                    raw: true,
                    ..Default::default()
                },
            ),
            _ => false,
        }
    }

    fn subsumes_int(&self) -> bool {
        let Some(pattern) = self.value() else {
            return matches!(self.node, N::Top);
        };
        let mut ctx = self.ctx.borrow_mut();
        let Ok(int) = ctx.compile_str("int.cue", "int") else {
            return false;
        };
        ctx.subsumes(pattern, int)
    }

    fn accepts_all_strings(&self) -> bool {
        match &self.node {
            N::Value(v) => {
                let mut ctx = self.ctx.borrow_mut();
                let Ok(s) = ctx.compile_str("string.cue", "string") else {
                    return false;
                };
                let u = ctx.unify(&[*v, s]);
                ctx.subsumes_with(
                    u,
                    s,
                    cuecue::SubsumeOptions {
                        final_data: true,
                        ..Default::default()
                    },
                )
            }
            N::Func(_) => false,
            N::Top => true,
        }
    }

    fn subsumes_inexact(&self, other: &Self) -> bool {
        match (self.value(), other.value()) {
            (Some(a), Some(b)) => self.ctx.borrow_mut().subsumes_schema_inexact(a, b),
            _ => false,
        }
    }

    fn equals(&self, other: &Self) -> bool {
        match (self.value(), other.value()) {
            (Some(a), Some(b)) => self.ctx.borrow_mut().equals(a, b),
            _ => false,
        }
    }

    fn dependencies(&self) -> Vec<Self> {
        let Some(v) = self.value() else {
            return Vec::new();
        };
        let ds = self.ctx.borrow_mut().dependencies(v);
        ds.into_iter().map(|d| self.with(N::Value(d))).collect()
    }

    fn same(&self, other: &Self) -> bool {
        matches!((&self.node, &other.node), (N::Value(a), N::Value(b)) if a == b)
    }

    fn dereference(&self) -> Option<Self> {
        let N::Value(v) = self.node else {
            return Some(self.clone());
        };
        let d = self.ctx.borrow_mut().dereference(v)?;
        if d == v {
            return Some(self.clone());
        }
        let mut c = self.with(N::Value(d));
        if let Some((_, p)) = self.reference() {
            c.path = p.to_string().into();
        }
        Some(c)
    }

    fn path(&self) -> String {
        self.path.to_string()
    }

    fn subsumes(&self, other: &Self) -> bool {
        match (self.value(), other.value()) {
            (Some(a), Some(b)) => self.ctx.borrow_mut().subsumes_schema(a, b),
            _ => false,
        }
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
        let mut ctx = self.ctx.borrow_mut();
        if let Some(d) = ctx.default(v) {
            return Some(self.with(N::Value(d)));
        }
        // Go's `ConcreteDefault`: the default of an open list is the closed list of its
        // elements, which is what `concrete` exports.
        (ctx.list_info(v) == Some(true)).then(|| self.clone())
    }

    fn concrete(&self) -> Option<Literal> {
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
            .map(|f| {
                let v = self.child(N::Value(f.value), &f.selector);
                (f.selector, v)
            })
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

fn exported(mut e: cuecue::Exported) -> Literal {
    use std::mem::take;
    // `Exported` drops iteratively, so its parts are taken rather than moved out.
    match &mut e {
        cuecue::Exported::Null => Literal::Null,
        cuecue::Exported::Bool(b) => Literal::Bool(*b),
        cuecue::Exported::Num(n) if n.is_int() => Literal::Int(n.to_cue()),
        cuecue::Exported::Num(n) => Literal::Float(n.to_cue()),
        cuecue::Exported::String(s) => Literal::String(take(s)),
        cuecue::Exported::Bytes(b) => Literal::Bytes(take(b)),
        cuecue::Exported::List(xs) => Literal::List(take(xs).into_iter().map(exported).collect()),
        cuecue::Exported::Struct(fs) => Literal::Struct(
            take(fs)
                .into_iter()
                .map(|(k, v)| (k, exported(v)))
                .collect(),
        ),
    }
}
