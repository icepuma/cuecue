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
        }
    }

    fn value(&self) -> Option<Value> {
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
    fn expr(&self) -> (Op, Vec<Self>) {
        match &self.node {
            N::Value(v) => {
                let d = if self.evaluated {
                    self.ctx.borrow_mut().disjunction(*v)
                } else {
                    None
                };
                if let Some(d) = d {
                    // Go's `Value.Expr` of a disjunction: a default another alternative
                    // subsumes is dropped, and a sole survivor is reported as itself.
                    let mut ctx = self.ctx.borrow_mut();
                    let a: Vec<Value> = (d.values.iter().enumerate())
                        .filter(|&(i, &x)| {
                            d.default != Some(i)
                                || !(d.values.iter().enumerate())
                                    .any(|(j, &n)| j != i && ctx.subsumes(n, x))
                        })
                        .map(|(_, &x)| x)
                        .collect();
                    drop(ctx);
                    if let [x] = a[..] {
                        return self.with(N::Value(x)).expr();
                    }
                    return (
                        Op::Or,
                        a.into_iter().map(|x| self.with(N::Value(x))).collect(),
                    );
                }
                let (op, a) = self.ctx.borrow_mut().expr(*v);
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
                (op, a.into_iter().map(|x| self.with(N::Value(x))).collect())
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
        Some(self.with(N::Value(v)))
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
        let mut ctx = self.ctx.borrow_mut();
        match ctx.any_field(v) {
            Some(a) => Some(self.with(N::Value(a))),
            // `...` is Go's `LookupPath(AnyString)` giving `_`.
            None => ctx.is_explicitly_open(v).then(|| self.with(N::Top)),
        }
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
        self.value()
            .is_some_and(|v| self.ctx.borrow_mut().is_closed_recursively(v))
    }

    fn eval(&self) -> Self {
        let mut v = self.clone();
        v.evaluated = true;
        v
    }

    fn package(&self) -> String {
        self.pkg.as_deref().unwrap_or("").to_owned()
    }

    fn subsumes_raw(&self, other: &Self) -> bool {
        match (self.value(), other.value()) {
            (Some(a), Some(b)) => self.ctx.borrow_mut().subsumes(a, b),
            _ => false,
        }
    }

    fn accepts_all_strings(&self) -> bool {
        match &self.node {
            N::Value(v) => {
                let mut ctx = self.ctx.borrow_mut();
                let Ok(s) = ctx.compile_str("string.cue", "string") else {
                    return false;
                };
                let u = ctx.unify(&[*v, s]);
                ctx.subsumes(u, s)
            }
            N::Func(_) => false,
            N::Top => true,
        }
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
        cuecue::Exported::Bytes(b) => Literal::Bytes(b),
        cuecue::Exported::List(xs) => Literal::List(xs.into_iter().map(exported).collect()),
        cuecue::Exported::Struct(fs) => {
            Literal::Struct(fs.into_iter().map(|(k, v)| (k, exported(v))).collect())
        }
    }
}
