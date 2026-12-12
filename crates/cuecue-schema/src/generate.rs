//! CUE to JSON Schema (Go's `jsonschema.Generate`, `cue def --out jsonschema`).
//!
//! The generator reads values through [`SchemaValue`], a small view of an evaluated CUE
//! value shaped like the parts of Go's `cue.Value` that `Generate` uses (`Expr`,
//! `ReferencePath`, `Fields`, ...), so that it does not depend on the evaluator's types.
//! Like Go it builds an interned item tree, collects referenced definitions, optimizes
//! (`allOf` flattening, `enum` from constants) and renders the schema as CUE syntax.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use cuecue_format::{Constraint, NodeId};
use cuecue_stdlib::text::regexp;
use cuecue_syntax::lexer::TokenKind as T;

use crate::jsonschema::Version;
use crate::lit::is_valid_ident;
use crate::out::Out;
use crate::path::{CuePath, Selector};

/// A set of CUE kinds (Go's `cue.Kind`; the bits of `cuecue::Kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Kind(pub u16);

impl Kind {
    pub const BOTTOM: Kind = Kind(0);
    pub const NULL: Kind = Kind(1);
    pub const BOOL: Kind = Kind(2);
    pub const INT: Kind = Kind(4);
    pub const FLOAT: Kind = Kind(8);
    pub const STRING: Kind = Kind(16);
    pub const BYTES: Kind = Kind(32);
    pub const LIST: Kind = Kind(128);
    pub const STRUCT: Kind = Kind(256);
    pub const NUMBER: Kind = Kind(4 | 8);
    pub const TOP: Kind = Kind(511);

    #[must_use]
    pub fn has(self, k: Kind) -> bool {
        self.0 & k.0 != 0
    }
}

/// The operator of a value's expression (Go's `cue.Op`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    /// A plain value; its one argument, if any, is the value to describe.
    None,
    And,
    Or,
    Selector,
    Spread,
    RegexMatch,
    NotRegexMatch,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    /// A call; the first argument is the function (see [`SchemaValue::func_name`]).
    Call,
    /// Anything else (arithmetic, interpolation, ...).
    Other,
}

/// How a field is declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Regular,
    Optional,
    Required,
}

/// A regular, optional or required field (definitions and hidden fields are not listed).
#[derive(Debug, Clone)]
pub struct Field<V> {
    /// The unquoted name.
    pub name: String,
    pub kind: FieldKind,
    pub value: V,
}

/// A concrete value, as Go's `Value.Syntax` renders it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Literal {
    Null,
    Bool(bool),
    /// An integer or decimal number, as CUE source.
    Int(String),
    Float(String),
    String(String),
    Bytes(Vec<u8>),
    List(Vec<Literal>),
    Struct(Vec<(String, Literal)>),
}

/// What [`generate`] needs to know about an evaluated CUE value.
pub trait SchemaValue: Clone {
    /// Go's `Value.Expr`: the top-level operator and its operands.
    fn expr(&self) -> (Op, Vec<Self>);
    /// Go's `Value.ReferencePath`: if the value is a reference, the root it is relative to
    /// and the path.
    fn reference(&self) -> Option<(Self, CuePath)>;
    /// Go's `Value.LookupPath` from a root returned by [`SchemaValue::reference`].
    fn lookup(&self, path: &CuePath) -> Option<Self>;
    /// Go's `Value.Kind` (bottom unless concrete).
    fn kind(&self) -> Kind;
    /// Go's `Value.IncompleteKind`.
    fn incomplete_kind(&self) -> Kind;
    /// The concrete value, if any (default applied).
    fn literal(&self) -> Option<Literal>;
    /// Go's `cue.IsIncomplete(v.Err())`.
    fn is_incomplete(&self) -> bool {
        false
    }
    /// Go's `fmt.Sprint` of the function operand of a call or of a builtin reference, such
    /// as `strings.MinRunes` or `list.UniqueItems()`.
    fn func_name(&self) -> Option<String>;
    /// Regular, optional and required fields, in order.
    fn fields(&self) -> Vec<Field<Self>>;
    /// Pattern constraints `[p]: v` as (pattern, value).
    fn patterns(&self) -> Vec<(Self, Self)>;
    /// Go's `LookupPath(MakePath(AnyString))`: what `...` or a universal pattern allows.
    fn any_field(&self) -> Option<Self>;
    /// The elements of a list, and what elements past them must be (`[...T]`).
    fn list(&self) -> (Vec<Self>, Option<Self>);
    fn is_closed(&self) -> bool;
    fn is_closed_recursively(&self) -> bool;
    /// Whether the value is concrete through and through (Go's `Validate(Concrete(true))`).
    fn is_fully_concrete(&self) -> bool;
    /// The doc comments of the value, trimmed.
    fn doc(&self) -> Vec<String>;
    /// The default of a disjunction (Go's `Value.Default`).
    fn default(&self) -> Option<Self> {
        None
    }
    /// The value as data if it is concrete, structs and lists included.
    fn concrete(&self) -> Option<Literal> {
        self.literal()
    }
    /// The body of field attribute `@name(...)`.
    fn attribute(&self, _name: &str) -> Option<String> {
        None
    }
    /// The definitions declared in a struct, in order (the name includes `#`).
    fn definitions(&self) -> Vec<(String, Self)> {
        Vec::new()
    }
    /// The name of the predeclared type the value is (`int32`, `float64`, `bytes`,
    /// `time.Time`, `time.Format ("2006-01-02")`), as Go prints it.
    fn type_name(&self) -> Option<String> {
        None
    }
    /// The import path of the package `self` is the root of, when it is the root returned by
    /// [`SchemaValue::reference`] (`""` if unknown).
    fn package(&self) -> String {
        String::new()
    }
    /// Whether `self` and `other` are the same value (Go's `cue.Value` equality). The
    /// `OpenAPI` generator treats a reference whose root is not the value it generates for as
    /// external. Implementations that cannot tell say yes.
    fn same_value(&self, _other: &Self) -> bool {
        true
    }
    /// Whether every instance of `other` is an instance of `self`, as written (Go's
    /// `Subsume(other, cue.Raw())`).
    fn subsumes_raw(&self, _other: &Self) -> bool {
        false
    }
    /// Whether `self` and `other` are the same value (Go's `Value.Equals`); by default, whether
    /// each subsumes the other.
    fn equals(&self, other: &Self) -> bool {
        self.subsumes_raw(other) && other.subsumes_raw(self)
    }
    /// `self` evaluated (Go's `Value.Eval`): [`SchemaValue::expr`] of an unresolved
    /// disjunction then gives its alternatives, even if `self` was written as a selector.
    #[must_use]
    fn eval(&self) -> Self {
        self.clone()
    }
    /// Go's `Value.Unify`, or `None` if the implementation cannot unify.
    fn unify(&self, _other: &Self) -> Option<Self> {
        None
    }
    /// As in Go, only take field admission from the enclosing schema.
    fn unify_accept(&self, other: &Self, _accept: &Self) -> Option<Self> {
        self.unify(other)
    }
    /// Whether this index pattern subsumes the entire CUE integer type.
    fn subsumes_int(&self) -> bool;
    /// Whether the value accepts every string once unified with `string` (Go's
    /// `acceptsAllString`): `_` and `string` do, `=~"x"` does not.
    fn accepts_all_strings(&self) -> bool {
        false
    }
    /// [`SchemaValue::subsumes`], also true when only pattern constraints could not be
    /// compared (Go's `subsume.ErrInexact`).
    fn subsumes_inexact(&self, other: &Self) -> bool {
        self.subsumes(other)
    }
    /// The values `self`'s conjuncts reference (Go's `dep.Visit`, each `Dependency.Node`).
    fn dependencies(&self) -> Vec<Self> {
        Vec::new()
    }
    /// Whether `self` and `other` are the same node (Go compares `*adt.Vertex`).
    fn same(&self, _other: &Self) -> bool {
        false
    }
    /// Go's `cue.Dereference`: the value a reference refers to, resolved where it is written;
    /// `self` if it is not a reference, `None` if it does not resolve.
    fn dereference(&self) -> Option<Self> {
        Some(self.clone())
    }
    /// Go's `Value.Path`, for messages.
    fn path(&self) -> String {
        String::new()
    }
    /// Whether every instance of `other` is an instance of `self`, ignoring closedness and
    /// optionality (Go's `Subsume(other, cue.Schema())`).
    fn subsumes(&self, _other: &Self) -> bool {
        false
    }
}

/// Names the definition for a reference path.
pub type NameFn = dyn Fn(&CuePath) -> String;
/// Names all the references at once, setting each [`CueRef::name`] (Go's `NamesFunc`).
pub type NamesFn = dyn Fn(&mut [CueRef]);

/// A reference to a definition, to be named (Go's `CUERef`).
#[derive(Debug, Clone, Default)]
pub struct CueRef {
    /// The import path of the instance holding the definition; empty for the value being
    /// generated.
    pub inst: String,
    /// The path of the definition within that instance.
    pub path: CuePath,
    /// The name, set by the names function.
    pub name: String,
}

/// Go's `DefaultNamesFunc`: the shortest selector suffix that tells the references apart,
/// qualified by package where needed.
pub fn default_names_func(refs: &mut [CueRef]) {
    let paths: Vec<CuePath> = refs.iter().map(|r| r.path.clone()).collect();
    let pkgs: Vec<String> = refs.iter().map(|r| r.inst.clone()).collect();
    for (r, n) in refs.iter_mut().zip(default_names(&paths, &pkgs)) {
        r.name = n;
    }
}
/// The description of a value from its doc comments.
pub type DescriptionFn = dyn Fn(&[String]) -> String;

/// Options for [`generate`] (Go's `GenerateConfig`).
#[derive(Default)]
#[non_exhaustive]
pub struct GenerateConfig {
    /// [`Version::Draft2020_12`] (the default), [`Version::Draft7`] or [`Version::OpenApi`].
    pub version: Version,
    /// Never add `additionalProperties: false` to closed structs.
    pub explicit_open: bool,
    /// Names the definition of a reference; Go's `DefaultNameFunc` (selectors joined by `.`,
    /// without `#`) if unset.
    pub name_func: Option<Box<NameFn>>,
    /// Names all references at once; takes precedence over `name_func`.
    pub names_func: Option<Box<NamesFn>>,
    /// The description of a value; its doc comments joined by blank lines if unset.
    pub description_func: Option<Box<DescriptionFn>>,
}

impl std::fmt::Debug for GenerateConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenerateConfig")
            .field("version", &self.version)
            .field("explicit_open", &self.explicit_open)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Open,
    Closed,
    ClosedRecursively,
}

impl Mode {
    fn descend(self) -> Mode {
        if self == Mode::ClosedRecursively {
            self
        } else {
            Mode::Open
        }
    }
}

type I = usize;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Item {
    True,
    False,
    AllOf(Vec<I>),
    AnyOf(Vec<I>),
    OneOf(Vec<I>),
    /// `if`, `then`, `else`; a missing branch is `true`.
    IfThenElse(I, Option<I>, Option<I>),
    /// `contains` with `minContains` and `maxContains`.
    Contains(I, Option<i64>, Option<i64>),
    Not(I),
    Const(Literal),
    Enum(Vec<Literal>),
    Ref(usize),
    Description(String, I),
    Type(Vec<&'static str>),
    Bytes,
    Format(String),
    SizedNumber(&'static str, &'static str),
    Pattern(String),
    Bounds(Op, String, bool),
    MultipleOf(String),
    LengthBounds(Op, i64),
    ItemsBounds(Op, i64),
    PropertyBounds(Op, i64),
    Items(Vec<I>, Option<I>),
    UniqueItems,
    Properties {
        properties: BTreeMap<String, I>,
        required: Vec<String>,
        additional: Option<I>,
        patterns: BTreeMap<String, I>,
    },
}

struct Dialect {
    schema_keyword: bool,
    ref_prefix: Vec<String>,
    type_array: bool,
    nullable: bool,
    numeric_exclusive: bool,
    supports_const: bool,
    tuples: Tuples,
    pattern_properties: bool,
    if_then_else: bool,
    /// 0: no `contains`, 1: `contains`, 2: also `minContains`/`maxContains`.
    contains: u8,
    ref_siblings: bool,
    bytes_content_encoding: bool,
    numeric_formats: bool,
}

#[derive(PartialEq)]
enum Tuples {
    PrefixItems,
    ItemsArray,
    Widen,
}

fn dialect(v: Version) -> Result<Dialect, String> {
    Ok(match v {
        Version::Draft2020_12 | Version::Unknown => Dialect {
            schema_keyword: true,
            ref_prefix: ["$defs"].map(String::from).to_vec(),
            type_array: true,
            nullable: false,
            numeric_exclusive: true,
            supports_const: true,
            tuples: Tuples::PrefixItems,
            pattern_properties: true,
            if_then_else: true,
            contains: 2,
            ref_siblings: true,
            bytes_content_encoding: true,
            numeric_formats: false,
        },
        Version::Draft7 => Dialect {
            schema_keyword: true,
            ref_prefix: ["definitions"].map(String::from).to_vec(),
            type_array: true,
            nullable: false,
            numeric_exclusive: true,
            supports_const: true,
            tuples: Tuples::ItemsArray,
            pattern_properties: true,
            if_then_else: true,
            contains: 1,
            ref_siblings: false,
            bytes_content_encoding: true,
            numeric_formats: false,
        },
        Version::OpenApi => Dialect {
            schema_keyword: false,
            ref_prefix: ["components", "schemas"].map(String::from).to_vec(),
            type_array: false,
            nullable: true,
            numeric_exclusive: false,
            supports_const: false,
            tuples: Tuples::Widen,
            pattern_properties: false,
            if_then_else: false,
            contains: 0,
            ref_siblings: false,
            bytes_content_encoding: false,
            numeric_formats: true,
        },
        v => {
            return Err(format!(
                "version {} is not supported for generating JSON Schema",
                v.as_str()
            ));
        }
    })
}

struct Gen<'c, V> {
    cfg: &'c GenerateConfig,
    d: Dialect,
    version: Version,
    items: Vec<Item>,
    interned: HashMap<Item, I>,
    /// Referenced paths and their definitions (`None` while being built).
    defs: Vec<(CuePath, Option<I>)>,
    /// The package of each of `defs`.
    def_pkgs: Vec<String>,
    errs: Vec<String>,
    /// The names of `defs`, once assigned.
    names: Vec<String>,
    /// While a definition wrapping a non-definition is regenerated: references to the
    /// wrapped path go to the definition instead (Go's `redirectFrom`/`redirectTo`).
    redirect: Option<(usize, usize)>,
    inlining_non_def: bool,
    _v: std::marker::PhantomData<V>,
}

/// Generates the JSON Schema for `v` as CUE syntax (Go's `Generate` followed by
/// `format.Node`).
pub fn generate<V: SchemaValue>(v: &V, cfg: &GenerateConfig) -> Result<String, String> {
    let mut g = Gen::new(cfg)?;
    let root = g.build_root(v);
    let names = g.assign_names()?;
    let mut o = Out::default();
    let mut fields = g.render_root(&mut o, root)?;
    if g.d.schema_keyword {
        let s = o.string(version_uri(g.version));
        fields.push(("$schema".into(), s));
    }
    if !names.is_empty() && !g.d.ref_prefix.is_empty() {
        let mut defs = Vec::new();
        for (name, i) in names {
            let def = g.optimize(i);
            let r = g.render(&mut o, def);
            let e = lit_of(&mut o, r);
            defs.push((name, e));
        }
        let mut value = build_struct(&mut o, defs, false);
        for k in g.d.ref_prefix[1..].iter().rev() {
            value = build_struct(&mut o, vec![(k.clone(), value)], false);
        }
        fields.push((g.d.ref_prefix[0].clone(), value));
    }
    let fields = g.isolate_ref(&mut o, fields);
    let st = schema_struct(&mut o, fields, true);
    if let Some(e) = g.errs.first() {
        return Err(e.clone());
    }
    Ok(o.print(st))
}

/// Schemas for several values with one shared pool of definitions (Go's `GenerateMany`).
///
/// References point under `shared_root` (a JSON Pointer such as `#/components/schemas`);
/// the referenced schemas are returned by name instead of in a definitions block. The
/// schemas carry no `$schema`.
pub fn generate_many<V: SchemaValue>(
    values: &[V],
    shared_root: &str,
    cfg: &GenerateConfig,
) -> Result<(Vec<String>, BTreeMap<String, String>), String> {
    let mut g = Gen::new(cfg)?;
    let pointer = shared_root.strip_prefix('#').unwrap_or(shared_root);
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return Err(format!(
            "invalid shared schema root {shared_root:?}: must be a JSON Pointer"
        ));
    }
    g.d.ref_prefix = pointer.split('/').skip(1).map(String::from).collect();
    let roots: Vec<I> = values.iter().map(|v| g.build_root(v)).collect();
    let names = g.assign_names()?;
    let mut exprs = Vec::with_capacity(roots.len());
    for root in roots {
        let mut o = Out::default();
        let fields = g.render_root(&mut o, root)?;
        let fields = g.isolate_ref(&mut o, fields);
        let st = schema_struct(&mut o, fields, true);
        exprs.push(o.print(st));
    }
    let mut shared = BTreeMap::new();
    for (name, i) in names {
        let mut o = Out::default();
        let def = g.optimize(i);
        let r = g.render(&mut o, def);
        let e = match r {
            R::Struct(f) => schema_struct(&mut o, f, true),
            r => lit_of(&mut o, r),
        };
        shared.insert(name, o.print(e));
    }
    if let Some(e) = g.errs.first() {
        return Err(e.clone());
    }
    Ok((exprs, shared))
}

impl<'c, V: SchemaValue> Gen<'c, V> {
    fn new(cfg: &'c GenerateConfig) -> Result<Self, String> {
        let mut version = cfg.version;
        if version == Version::Unknown {
            version = Version::Draft2020_12;
        }
        Ok(Gen {
            cfg,
            d: dialect(version)?,
            version,
            items: Vec::new(),
            interned: HashMap::new(),
            defs: Vec::new(),
            def_pkgs: Vec::new(),
            errs: Vec::new(),
            names: Vec::new(),
            redirect: None,
            inlining_non_def: false,
            _v: std::marker::PhantomData,
        })
    }

    /// Go's `buildRoot`.
    fn build_root(&mut self, v: &V) -> I {
        let mode = if v.is_closed_recursively() {
            Mode::ClosedRecursively
        } else if v.is_closed() {
            Mode::Closed
        } else {
            Mode::Open
        };
        self.make_item(v, mode)
    }

    /// Go's `renderRoot`: the fields of the optimized root schema.
    fn render_root(&mut self, o: &mut Out, root: I) -> Result<Vec<(String, NodeId)>, String> {
        let root = self.optimize(root);
        let expr = self.render(o, root);
        if let Some(e) = self.errs.first() {
            return Err(e.clone());
        }
        match expr {
            R::False => Err("schema cannot be satisfied".into()),
            R::True => Ok(Vec::new()),
            R::Struct(f) => Ok(f),
        }
    }
}

fn version_uri(v: Version) -> &'static str {
    match v {
        Version::Draft7 => "http://json-schema.org/draft-07/schema#",
        Version::OpenApi => "",
        _ => "https://json-schema.org/draft/2020-12/schema",
    }
}

/// A rendered schema: `true`, `false`, or the fields of a schema object.
enum R {
    True,
    False,
    Struct(Vec<(String, NodeId)>),
}

impl<V: SchemaValue> Gen<'_, V> {
    fn intern(&mut self, it: Item) -> I {
        if let Some(&i) = self.interned.get(&it) {
            return i;
        }
        let i = self.items.len();
        self.items.push(it.clone());
        self.interned.insert(it, i);
        i
    }

    fn item(&self, i: I) -> &Item {
        &self.items[i]
    }

    fn make_item(&mut self, v: &V, mode: Mode) -> I {
        let it = self.make_item0(v, mode);
        let mut i = self.intern(it);
        let docs = v.doc();
        let desc = match &self.cfg.description_func {
            Some(f) => f(&docs),
            None => docs.join("\n\n"),
        };
        if !desc.is_empty() {
            i = self.intern(Item::Description(desc, i));
        }
        i
    }

    fn all_of(&mut self, elems: Vec<Item>) -> Item {
        Item::AllOf(elems.into_iter().map(|e| self.intern(e)).collect())
    }

    fn make_item0(&mut self, v: &V, mode: Mode) -> Item {
        let (op, args) = v.expr();
        let mut v = v.clone();
        match op {
            Op::None | Op::Selector => {
                if op == Op::None && args.len() == 1 {
                    v = args[0].clone();
                }
                if let Some((root, path)) = v.reference() {
                    if let Some(it) = self.make_call_item(&[v.clone()], mode) {
                        return it;
                    }
                    if !path.0.is_empty() {
                        return self.make_ref(&root, path, mode);
                    }
                }
            }
            Op::And => {
                if self.d.numeric_formats
                    && matches!(v.incomplete_kind(), Kind::INT | Kind::FLOAT | Kind::NUMBER)
                    && let Some((t, f)) = v.type_name().and_then(|n| sized_number(&n))
                {
                    return Item::SizedNumber(t, f);
                }
                if v.kind() == Kind::STRUCT {
                    let st = self.make_struct_item(&v, mode);
                    return self.all_of(vec![st, Item::Type(vec!["object"])]);
                }
                if v.incomplete_kind() == Kind::LIST
                    && let Some(vs) = self.list_validators(&args, mode)
                {
                    let l = self.make_list_item(&v, mode);
                    let mut elems = vec![self.intern(l)];
                    elems.extend(vs);
                    return Item::AllOf(elems);
                }
                let elems = args.iter().map(|a| self.make_item(a, Mode::Open)).collect();
                return Item::AllOf(elems);
            }
            Op::Or => {
                let elems = args.iter().map(|a| self.make_item(a, mode)).collect();
                return Item::AnyOf(elems);
            }
            Op::Spread => {}
            Op::RegexMatch | Op::NotRegexMatch => {
                let Some(Literal::String(re)) = args.first().and_then(SchemaValue::literal) else {
                    self.errs.push("regular expression is not a string".into());
                    return Item::False;
                };
                let mut m = Item::Pattern(re);
                if op == Op::NotRegexMatch {
                    let i = self.intern(m);
                    m = Item::Not(i);
                }
                return self.all_of(vec![Item::Type(vec!["string"]), m]);
            }
            Op::Equal | Op::NotEqual if args.len() == 1 => {
                let Some(lit) = args[0].literal() else {
                    return Item::True;
                };
                if op == Op::Equal {
                    return Item::Const(lit);
                }
                let i = self.intern(Item::Const(lit));
                return Item::Not(i);
            }
            Op::Less | Op::LessEqual | Op::Greater | Op::GreaterEqual if args.len() == 1 => {
                match args[0].literal() {
                    None => return Item::True,
                    Some(Literal::Int(n)) => {
                        return self
                            .all_of(vec![Item::Bounds(op, n, true), Item::Type(vec!["number"])]);
                    }
                    Some(Literal::Float(n)) => {
                        return self
                            .all_of(vec![Item::Bounds(op, n, false), Item::Type(vec!["number"])]);
                    }
                    Some(Literal::String(_)) => return Item::Type(vec!["string"]),
                    Some(_) => {
                        self.errs.push("bad argument to unary comparison".into());
                        return Item::False;
                    }
                }
            }
            Op::Call => {
                if let Some(it) = self.make_call_item(&args, mode) {
                    return it;
                }
                if v.literal().is_none() {
                    return Item::True;
                }
            }
            _ => {}
        }
        if v.literal() != Some(Literal::Null)
            && let Some(lit) = Self::const_expr(&v, mode)
        {
            return Item::Const(lit);
        }
        let mut kind = v.incomplete_kind();
        if kind == Kind::BOTTOM && is_incomplete_struct(&v) {
            // A struct with a comprehension whose condition cannot be resolved has a bottom
            // kind; its known fields are still emitted.
            kind = Kind::STRUCT;
        }
        if kind == Kind::TOP {
            return Item::True;
        }
        let extra = if kind == Kind::STRUCT {
            Some(self.make_struct_item(&v, mode))
        } else if kind == Kind::LIST {
            Some(self.make_list_item(&v, mode))
        } else if kind == Kind::BYTES {
            Some(Item::Bytes)
        } else {
            None
        };
        let mut elems = Vec::new();
        let kinds = kind_to_types(kind);
        if !kinds.is_empty() {
            elems.push(Item::Type(kinds));
        }
        elems.extend(extra);
        match elems.len() {
            0 => Item::True,
            1 => elems.pop().unwrap_or(Item::True),
            _ => self.all_of(elems),
        }
    }

    fn make_ref(&mut self, root: &V, path: CuePath, mode: Mode) -> Item {
        let Some(target) = root.lookup(&path) else {
            self.errs.push(format!("reference {path} not found"));
            return Item::False;
        };
        let pkg = root.package();
        let found =
            (self.defs.iter().zip(&self.def_pkgs)).position(|((p, _), k)| *p == path && *k == pkg);
        if let Some(i) = found {
            if let Some((from, to)) = &self.redirect
                && mode != Mode::Open
            {
                if *from == i {
                    return Item::Ref(*to);
                }
                if !is_definition(&path) && !self.inlining_non_def {
                    return self.inline_non_def(&target, mode);
                }
            }
            return Item::Ref(i);
        }
        let i = self.defs.len();
        let is_def = is_definition(&path);
        let def_mode = if is_def {
            Mode::ClosedRecursively
        } else {
            Mode::Open
        };
        self.defs.push((path, None));
        self.def_pkgs.push(pkg);
        let mut item = self.make_item(&target, def_mode);
        if def_mode != Mode::Open
            && let Item::Ref(j) = *self.item(item)
            && !is_definition(&self.defs[j].0)
        {
            // A definition wrapping a non-definition (`#A: _a`): generate `_a` again closed,
            // with references back to it going to `#A`.
            let inner = self.defs[j].0.clone();
            if let Some(t) = root.lookup(&inner) {
                let saved = self.redirect.replace((j, i));
                item = self.make_item(&t, def_mode);
                self.redirect = saved;
            }
        }
        self.defs[i].1 = Some(item);
        if self.redirect.is_some() && mode != Mode::Open && !is_def && !self.inlining_non_def {
            return self.inline_non_def(&target, mode);
        }
        Item::Ref(i)
    }

    fn inline_non_def(&mut self, target: &V, mode: Mode) -> Item {
        self.inlining_non_def = true;
        let it = self.make_item0(target, mode);
        self.inlining_non_def = false;
        it
    }

    fn make_call_item(&mut self, args: &[V], mode: Mode) -> Option<Item> {
        let name = args.first()?.func_name()?;
        let int_arg = |g: &mut Self| match args.get(1).and_then(SchemaValue::literal) {
            Some(Literal::Int(n)) => n.parse::<i64>().ok(),
            _ => {
                g.errs.push(format!("{name} expects an integer argument"));
                None
            }
        };
        let bound = |name: &str| {
            if name.ends_with("Min") || name.contains(".Min") {
                Op::GreaterEqual
            } else {
                Op::LessEqual
            }
        };
        Some(match name.as_str() {
            "error()" | "error" => Item::False,
            "close" => {
                let mode = if mode == Mode::Open {
                    Mode::Closed
                } else {
                    mode
                };
                let i = self.make_item(args.get(1)?, mode);
                self.item(i).clone()
            }
            "strings.MinRunes" | "strings.MaxRunes" => {
                let Some(n) = int_arg(self) else {
                    return Some(Item::False);
                };
                self.all_of(vec![
                    Item::Type(vec!["string"]),
                    Item::LengthBounds(bound(&name), n),
                ])
            }
            "matchN" => {
                let (Some(n), Some(list)) = (args.get(1), args.get(2)) else {
                    return Some(Item::True);
                };
                let elems: Vec<V> = list.list().0;
                let items: Vec<I> = elems.iter().map(|e| self.make_item(e, mode)).collect();
                let int = |l: Option<Literal>| match l {
                    Some(Literal::Int(n)) => n.parse::<i64>().ok(),
                    _ => None,
                };
                match n.expr() {
                    (Op::GreaterEqual, a) => match int(a.first().and_then(SchemaValue::literal)) {
                        Some(1) if items.is_empty() => Item::False,
                        Some(1) => Item::AnyOf(items),
                        _ => Item::True,
                    },
                    _ => match int(n.literal()) {
                        Some(0) if items.len() == 1 => Item::Not(items[0]),
                        Some(1) if items.is_empty() => Item::False,
                        Some(1) => Item::OneOf(items),
                        Some(k) if usize::try_from(k).is_ok_and(|k| k == items.len()) => {
                            Item::AllOf(items)
                        }
                        _ => Item::True,
                    },
                }
            }
            "list.MatchN" => {
                let (Some(n), Some(elem)) = (args.get(1), args.get(2)) else {
                    return Some(Item::True);
                };
                let int = |v: Option<&V>| match v.and_then(SchemaValue::literal) {
                    Some(Literal::Int(n)) => n.parse::<i64>().ok(),
                    _ => None,
                };
                let bound = |v: &V, want: Op| match v.expr() {
                    (op, a) if op == want => int(a.first()),
                    _ => None,
                };
                let (min, max) = match n.expr() {
                    (Op::None, _) => (int(Some(n)), None),
                    (Op::GreaterEqual, a) => (int(a.first()), None),
                    (Op::And, a) if a.len() == 2 => {
                        let (Some(lo), Some(hi)) =
                            (bound(&a[0], Op::GreaterEqual), bound(&a[1], Op::LessEqual))
                        else {
                            return Some(Item::True);
                        };
                        (Some(lo), Some(hi))
                    }
                    _ => return Some(Item::True),
                };
                if min.is_none() {
                    return Some(Item::True);
                }
                let e = self.make_item(elem, mode);
                let c = self.intern(Item::Contains(e, min, max));
                let t = self.intern(Item::Type(vec!["array"]));
                Item::AllOf(vec![t, c])
            }
            "matchIf" => {
                let [_, c, t, e] = args else {
                    return Some(Item::True);
                };
                let c = self.make_item(c, mode);
                let mut branch = |v: &V| {
                    let i = self.make_item(v, mode);
                    (self.item(i) != &Item::True).then_some(i)
                };
                let t = branch(t);
                let e = branch(e);
                Item::IfThenElse(c, t, e)
            }
            "time.Format" => {
                let Some(Literal::String(layout)) = args.get(1).and_then(SchemaValue::literal)
                else {
                    self.errs
                        .push("time.Format expects a string argument".into());
                    return Some(Item::False);
                };
                let format = match layout.as_str() {
                    "2006-01-02T15:04:05Z07:00" | "2006-01-02T15:04:05.999999999Z07:00" => {
                        "date-time"
                    }
                    "2006-01-02" => "date",
                    "15:04:05" => "time",
                    _ => return Some(Item::Type(vec!["string"])),
                };
                self.all_of(vec![
                    Item::Type(vec!["string"]),
                    Item::Format(format.into()),
                ])
            }
            "math.MultipleOf" => {
                let Some(Literal::Int(n) | Literal::Float(n)) =
                    args.get(1).and_then(SchemaValue::literal)
                else {
                    return Some(Item::False);
                };
                self.all_of(vec![Item::Type(vec!["number"]), Item::MultipleOf(n)])
            }
            "list.UniqueItems" | "list.UniqueItems()" => {
                self.all_of(vec![Item::Type(vec!["array"]), Item::UniqueItems])
            }
            "list.MinItems" | "list.MaxItems" => {
                let Some(n) = int_arg(self) else {
                    return Some(Item::False);
                };
                self.all_of(vec![
                    Item::Type(vec!["array"]),
                    Item::ItemsBounds(bound(&name), n),
                ])
            }
            "struct.MinFields" | "struct.MaxFields" => {
                let Some(n) = int_arg(self) else {
                    return Some(Item::False);
                };
                self.all_of(vec![
                    Item::Type(vec!["object"]),
                    Item::PropertyBounds(bound(&name), n),
                ])
            }
            _ => return None,
        })
    }

    fn make_struct_item(&mut self, v: &V, mode: Mode) -> Item {
        let mut properties: BTreeMap<String, I> = BTreeMap::new();
        let mut patterns: BTreeMap<String, I> = BTreeMap::new();
        let mut required = BTreeSet::new();
        let mut all_of = Vec::new();
        let mut universal = false;
        let mut conj = Vec::new();
        conjuncts(v, &mut conj);
        for mut c in conj {
            if let Some((root, path)) = c.reference() {
                if mode != Mode::Open && !is_definition(&path) && c.kind() == Kind::STRUCT {
                    match root.lookup(&path) {
                        Some(t) => c = t,
                        None => continue,
                    }
                } else {
                    all_of.push(self.make_item(&c, Mode::Open));
                    continue;
                }
            } else if c.kind() != Kind::STRUCT && !is_incomplete_struct(&c) {
                all_of.push(self.make_item(&c, Mode::Open));
                continue;
            }
            // The pattern constraints of this conjunct with their items' conjuncts, which
            // are redundant in the fields they match.
            let mut pattern_constraints: Vec<(String, HashSet<I>)> = Vec::new();
            for (pat, val) in c.patterns() {
                let re = match pat.literal() {
                    Some(Literal::String(s)) => Some(format!("^{}$", regex_quote(&s))),
                    _ => match pat.expr() {
                        (Op::RegexMatch, a) => match a.first().and_then(SchemaValue::literal) {
                            Some(Literal::String(s)) => Some(s),
                            _ => None,
                        },
                        _ if pat.accepts_all_strings() => Some(String::new()),
                        _ => None,
                    },
                };
                // Go's `regexp.Compile` must accept it too.
                let re = re.filter(|re| regexp::match_(re, "").is_ok());
                if let Some(re) = re {
                    if re.is_empty() && pat.accepts_all_strings() {
                        universal = true;
                    }
                    let it = self.make_item(&val, mode.descend());
                    let j = join(self, patterns.get(&re).copied(), Some(it));
                    patterns.insert(re.clone(), j);
                    let mut cs = Vec::new();
                    self.item_siblings(it, &mut cs);
                    pattern_constraints.push((re, cs.into_iter().collect()));
                } else {
                    let t = self.intern(Item::True);
                    let j = join(self, patterns.get("").copied(), Some(t));
                    patterns.insert(String::new(), j);
                }
            }
            for f in c.fields() {
                match f.kind {
                    FieldKind::Optional => {}
                    FieldKind::Required => {
                        required.insert(f.name.clone());
                    }
                    FieldKind::Regular => {
                        if !f.value.is_fully_concrete() {
                            required.insert(f.name.clone());
                        }
                    }
                }
                let mut it = self.make_item(&f.value, mode.descend());
                if matches!(self.item(it), Item::AllOf(es) if es.len() > 1) {
                    let mut elems: Option<Vec<I>> = None;
                    for (re, cs) in &pattern_constraints {
                        if !regexp::match_(re, &f.name).unwrap_or(false) {
                            continue;
                        }
                        let es = elems.get_or_insert_with(|| {
                            let mut out = Vec::new();
                            self.item_siblings(it, &mut out);
                            out
                        });
                        es.retain(|e| !cs.contains(e));
                    }
                    if let Some(es) = elems {
                        it = if es.is_empty() {
                            self.intern(Item::True)
                        } else {
                            self.intern(Item::AllOf(es))
                        };
                    }
                }
                let j = join(self, properties.get(&f.name).copied(), Some(it));
                properties.insert(f.name, j);
            }
        }
        let mut additional = None;
        if let Some(e) = v.any_field()
            && !universal
        {
            let c = self.make_item(&e, mode.descend());
            if self.is_true(c) {
                let j = join(self, patterns.get("").copied(), Some(c));
                patterns.insert(String::new(), j);
            } else {
                additional = Some(c);
            }
        }
        if (patterns.get("").is_some_and(|&c| self.is_true(c)) || properties.is_empty())
            && let Some(c) = patterns.remove("")
        {
            additional = Some(join(self, additional, Some(c)));
        }
        if mode != Mode::Open
            && !self.cfg.explicit_open
            && additional.is_none()
            && (!properties.is_empty() || all_of.is_empty())
        {
            additional = Some(self.intern(Item::False));
        }
        let has = !properties.is_empty()
            || !required.is_empty()
            || !patterns.is_empty()
            || additional.is_some();
        let props = Item::Properties {
            properties,
            required: required.into_iter().collect(),
            additional,
            patterns,
        };
        if !all_of.is_empty() {
            if has {
                let p = self.intern(props);
                all_of.push(p);
            }
            return Item::AllOf(all_of);
        }
        if has { props } else { Item::True }
    }

    /// Go's `constExpr`: `v` as a constant, closed structs of required fields and closed lists
    /// included.
    fn const_expr(v: &V, mode: Mode) -> Option<Literal> {
        if let (Op::Equal, a) = v.expr()
            && a.len() == 1
        {
            return a[0].literal();
        }
        match v.kind() {
            Kind::BOTTOM => None,
            Kind::STRUCT => {
                if mode == Mode::Open || v.any_field().is_some() || !v.patterns().is_empty() {
                    return None;
                }
                let mut fs = Vec::new();
                for f in v.fields() {
                    if f.kind != FieldKind::Required {
                        return None;
                    }
                    fs.push((f.name, Self::const_expr(&f.value, mode)?));
                }
                Some(Literal::Struct(fs))
            }
            Kind::LIST => {
                let (elems, rest) = v.list();
                if rest.is_some() {
                    return None;
                }
                let xs = elems.iter().map(|e| Self::const_expr(e, mode));
                xs.collect::<Option<Vec<_>>>().map(Literal::List)
            }
            _ => v.literal(),
        }
    }

    /// Go's `makeListItem`: the fixed elements, then index patterns (`[0]: T`, `[>=n]: T`)
    /// as further `prefixItems` and the tail.
    fn make_list_item(&mut self, v: &V, mode: Mode) -> Item {
        let (elems, rest) = v.list();
        let closed = rest.is_none();
        let n = elems.len();
        let mut pos: BTreeMap<usize, Vec<V>> = BTreeMap::new();
        let mut bounds: Vec<(usize, V)> = Vec::new();
        for (filter, value) in v.patterns() {
            match index_pattern(&filter) {
                Some(IndexPattern::Exact(i)) => pos.entry(i).or_default().push(value),
                Some(IndexPattern::From(i)) => bounds.push((i, value)),
                None => {}
            }
        }
        if let Some(r) = rest
            && r.incomplete_kind() != Kind::TOP
        {
            bounds.push((n, r));
        }
        let mut prefix_len = n;
        if !closed {
            prefix_len = pos.keys().map(|i| i + 1).fold(prefix_len, usize::max);
            prefix_len = bounds.iter().map(|b| b.0).fold(prefix_len, usize::max);
        }
        let mut prefix = Vec::with_capacity(prefix_len);
        for i in 0..prefix_len {
            if let Some(e) = elems.get(i) {
                prefix.push(self.make_item(e, mode));
                continue;
            }
            let exact = pos.get(&i).into_iter().flatten();
            let suffix = bounds.iter().filter(|b| b.0 <= i).map(|(_, b)| b);
            prefix.push(self.index_item(exact.chain(suffix), mode));
        }
        let mut a = vec![self.intern(Item::Type(vec!["array"]))];
        let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        if n > 0 {
            a.push(self.intern(Item::ItemsBounds(Op::GreaterEqual, count(n))));
        }
        let mut rest_item = None;
        if closed {
            a.push(self.intern(Item::ItemsBounds(Op::LessEqual, count(prefix.len()))));
        } else if !bounds.is_empty() {
            let r = self.index_item(bounds.iter().map(|(_, b)| b), mode);
            if !self.is_true(r) {
                rest_item = Some(r);
            }
        }
        if rest_item.is_some() || !prefix.is_empty() {
            a.push(self.intern(Item::Items(prefix, rest_item)));
        }
        Item::AllOf(a)
    }

    /// Go's `unifyOptional`. Combine the CUE constraints before generating
    /// a schema so that bounds, disjunctions and references simplify together.
    fn index_item<'a>(&mut self, values: impl Iterator<Item = &'a V>, mode: Mode) -> I
    where
        V: 'a,
    {
        let mut constrained = values.filter(|v| v.incomplete_kind() != Kind::TOP);
        let Some(first) = constrained.next() else {
            return self.intern(Item::True);
        };
        let Some(value) = constrained.try_fold(first.clone(), |a, b| a.unify(b)) else {
            self.errs.push("cannot unify list index constraints".into());
            return self.intern(Item::False);
        };
        self.make_item(&value, mode)
    }

    /// Go's `listValidators`: the validator calls among the conjuncts of a list, or `None` if
    /// a conjunct is something else.
    fn list_validators(&mut self, args: &[V], mode: Mode) -> Option<Vec<I>> {
        let mut out = Vec::new();
        for a in args {
            match a.expr() {
                (Op::And, xs) => out.extend(self.list_validators(&xs, mode)?),
                (Op::Call, _) => out.push(self.make_item(a, mode)),
                (Op::None | Op::Selector, _) => {
                    if a.reference().is_none() {
                        continue;
                    }
                    let it = self.make_call_item(std::slice::from_ref(a), mode)?;
                    out.push(self.intern(it));
                }
                _ => return None,
            }
        }
        Some(out)
    }

    /// Go's `itemConjuncts`: the operands of nested `allOf`s, in order.
    fn item_siblings(&self, i: I, out: &mut Vec<I>) {
        match self.item(i) {
            Item::AllOf(es) => {
                for &e in es {
                    self.item_siblings(e, out);
                }
            }
            _ => out.push(i),
        }
    }

    fn is_true(&self, i: I) -> bool {
        matches!(self.item(i), Item::True)
    }

    fn assign_names(&mut self) -> Result<Vec<(String, I)>, String> {
        if self.defs.is_empty() {
            // Go's GenerateMany calls no names function without references.
            self.names.clear();
            return Ok(Vec::new());
        }
        let paths: Vec<CuePath> = self.defs.iter().map(|(p, _)| p.clone()).collect();
        self.names = if let Some(f) = &self.cfg.names_func {
            let mut refs: Vec<CueRef> = paths
                .iter()
                .enumerate()
                .map(|(i, p)| CueRef {
                    inst: self.def_pkgs.get(i).cloned().unwrap_or_default(),
                    path: p.clone(),
                    name: String::new(),
                })
                .collect();
            f(&mut refs);
            refs.into_iter().map(|r| r.name).collect()
        } else if let Some(f) = &self.cfg.name_func {
            paths.iter().map(&**f).collect()
        } else {
            default_names(&paths, &self.def_pkgs)
        };
        let mut out: Vec<(String, I)> = Vec::new();
        for (name, (_, item)) in self.names.iter().zip(&self.defs) {
            let name = name.clone();
            if name.is_empty() {
                return Err("NamesFunc did not set Name field in all *CUERef values".into());
            }
            out.push((name, item.unwrap_or(0)));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some(w) = out.windows(2).find(|w| w[0].0 == w[1].0) {
            return Err(format!("NamesFunc returned non-unique name {:?}", w[0].0));
        }
        Ok(out)
    }

    fn ref_name(&self, i: usize) -> String {
        self.names.get(i).cloned().unwrap_or_default()
    }

    // --- optimization ---

    fn optimize(&mut self, i: I) -> I {
        let i = self.merge_all_of(i);
        self.enum_from_const(i)
    }

    fn map_children(&mut self, i: I, f: fn(&mut Self, I) -> I) -> I {
        let it = self.item(i).clone();
        let new = match it {
            Item::AllOf(e) => Item::AllOf(e.into_iter().map(|x| f(self, x)).collect()),
            Item::AnyOf(e) => Item::AnyOf(e.into_iter().map(|x| f(self, x)).collect()),
            Item::OneOf(e) => Item::OneOf(e.into_iter().map(|x| f(self, x)).collect()),
            Item::Contains(e, lo, hi) => Item::Contains(f(self, e), lo, hi),
            Item::IfThenElse(c, t, e) => {
                Item::IfThenElse(f(self, c), t.map(|x| f(self, x)), e.map(|x| f(self, x)))
            }
            Item::Not(x) => Item::Not(f(self, x)),
            Item::Description(d, x) => Item::Description(d, f(self, x)),
            Item::Items(p, r) => Item::Items(
                p.into_iter().map(|x| f(self, x)).collect(),
                r.map(|x| f(self, x)),
            ),
            Item::Properties {
                properties,
                required,
                additional,
                patterns,
            } => Item::Properties {
                properties: properties
                    .into_iter()
                    .map(|(k, x)| (k, f(self, x)))
                    .collect(),
                required,
                additional: additional.map(|x| f(self, x)),
                patterns: patterns.into_iter().map(|(k, x)| (k, f(self, x))).collect(),
            },
            other => return self.intern(other),
        };
        self.intern(new)
    }

    fn flatten(&self, i: I, out: &mut Vec<I>) {
        match self.item(i) {
            Item::AllOf(e) => {
                for &x in e {
                    self.flatten(x, out);
                }
            }
            _ => out.push(i),
        }
    }

    fn merge_all_of(&mut self, i: I) -> I {
        if !matches!(self.item(i), Item::AllOf(_)) {
            return self.map_children(i, Self::merge_all_of);
        }
        let mut flat = Vec::new();
        self.flatten(i, &mut flat);
        let mut elems: Vec<I> = Vec::new();
        let mut type_at: Option<(usize, Kind)> = None;
        for e in flat {
            let e = self.merge_all_of(e);
            if elems.contains(&e) {
                continue;
            }
            if let Item::Type(t) = self.item(e) {
                let kind = types_to_kind(t);
                match type_at {
                    None => type_at = Some((elems.len(), kind)),
                    Some((at, k)) if k.0 & kind.0 != 0 => {
                        let k = Kind(k.0 & kind.0);
                        type_at = Some((at, k));
                        elems[at] = self.intern(Item::Type(kind_to_types(k)));
                        continue;
                    }
                    Some(_) => {}
                }
            }
            elems.push(e);
        }
        if elems.len() == 1 {
            return elems[0];
        }
        self.intern(Item::AllOf(elems))
    }

    fn enum_from_const(&mut self, i: I) -> I {
        if let Item::AnyOf(e) = self.item(i) {
            let mut values = Vec::new();
            for &x in e {
                match self.item(x) {
                    Item::Const(l) => values.push(l.clone()),
                    _ => return i,
                }
            }
            return self.intern(Item::Enum(values));
        }
        self.map_children(i, Self::enum_from_const)
    }

    // --- rendering ---

    fn render_value(&mut self, o: &mut Out, i: I) -> NodeId {
        let r = self.render(o, i);
        lit_of(o, r)
    }

    fn render(&mut self, o: &mut Out, i: I) -> R {
        let it = self.item(i).clone();
        let one = |k: &str, v: NodeId| R::Struct(vec![(k.to_owned(), v)]);
        match it {
            Item::True => R::True,
            Item::False => R::False,
            Item::AllOf(elems) => self.render_all_of(o, &elems),
            Item::AnyOf(elems) => {
                if self.d.nullable
                    && let Some(r) = self.render_nullable(o, &elems)
                {
                    return r;
                }
                let l = self.render_list(o, &elems);
                one("anyOf", l)
            }
            Item::Not(x) => {
                let v = self.render_value(o, x);
                one("not", v)
            }
            Item::OneOf(elems) => {
                let l = self.render_list(o, &elems);
                one("oneOf", l)
            }
            Item::Contains(e, lo, hi) => {
                if self.d.contains == 0 {
                    return R::Struct(Vec::new());
                }
                let mut f = vec![("contains".to_owned(), self.render_value(o, e))];
                if self.d.contains == 2 {
                    for (k, n) in [("minContains", lo), ("maxContains", hi)] {
                        if let Some(n) = n {
                            f.push((k.to_owned(), o.int(n.to_string())));
                        }
                    }
                }
                R::Struct(f)
            }
            Item::IfThenElse(c, t, e) => {
                if !self.d.if_then_else {
                    // OpenAPI 3.0 has no if/then/else: the constraint is dropped.
                    return R::Struct(Vec::new());
                }
                let mut f = vec![("if".to_owned(), self.render_value(o, c))];
                for (k, x) in [("then", t), ("else", e)] {
                    if let Some(x) = x {
                        f.push((k.to_owned(), self.render_value(o, x)));
                    }
                }
                R::Struct(f)
            }
            Item::Const(l) => {
                let v = literal(o, &l);
                if self.d.supports_const {
                    one("const", v)
                } else {
                    let l = o.list(vec![v]);
                    one("enum", l)
                }
            }
            Item::Enum(ls) => {
                let vs = ls.iter().map(|l| literal(o, l)).collect();
                let l = o.list(vs);
                one("enum", l)
            }
            Item::Ref(d) => {
                let mut uri = String::from("#");
                for t in &self.d.ref_prefix {
                    uri.push('/');
                    uri.push_str(t);
                }
                uri.push('/');
                uri.push_str(&escape_fragment(&self.ref_name(d)));
                let s = o.string(&uri);
                one("$ref", s)
            }
            Item::Description(desc, x) => match self.render(o, x) {
                R::Struct(mut f) => {
                    let s = o.string(&desc);
                    f.push(("description".into(), s));
                    R::Struct(self.isolate_ref(o, f))
                }
                R::True => {
                    let s = o.string(&desc);
                    one("description", s)
                }
                R::False => R::False,
            },
            Item::Type(kinds) => self.render_type(o, &kinds),
            Item::Format(f) => {
                let s = o.string(&f);
                one("format", s)
            }
            Item::SizedNumber(t, f) => {
                let t = o.string(t);
                let f = o.string(f);
                R::Struct(vec![("type".into(), t), ("format".into(), f)])
            }
            Item::Bytes => {
                let t = o.string("string");
                let mut f = vec![("type".to_owned(), t)];
                if self.d.bytes_content_encoding {
                    let s = o.string("base64");
                    f.push(("contentEncoding".into(), s));
                } else {
                    let s = o.string("byte");
                    f.push(("format".into(), s));
                }
                R::Struct(f)
            }
            Item::Pattern(re) => {
                let s = o.string(&re);
                one("pattern", s)
            }
            Item::Bounds(op, n, int) => {
                let num = o.lit(if int { T::Int } else { T::Float }, &n);
                if !self.d.numeric_exclusive && matches!(op, Op::Less | Op::Greater) {
                    let k = if op == Op::Less { "maximum" } else { "minimum" };
                    let t = o.lit(T::True, "true");
                    let ex = if op == Op::Less {
                        "exclusiveMaximum"
                    } else {
                        "exclusiveMinimum"
                    };
                    return R::Struct(vec![(k.into(), num), (ex.into(), t)]);
                }
                let k = match op {
                    Op::Less => "exclusiveMaximum",
                    Op::LessEqual => "maximum",
                    Op::Greater => "exclusiveMinimum",
                    _ => "minimum",
                };
                one(k, num)
            }
            Item::MultipleOf(n) => {
                let v = o.lit(T::Float, &n);
                one("multipleOf", v)
            }
            Item::LengthBounds(op, n) => {
                let v = o.int(n);
                one(min_max(op, "Length"), v)
            }
            Item::ItemsBounds(op, n) => {
                let v = o.int(n);
                one(min_max(op, "Items"), v)
            }
            Item::PropertyBounds(op, n) => {
                let v = o.int(n);
                one(min_max(op, "Properties"), v)
            }
            Item::UniqueItems => {
                let t = o.lit(T::True, "true");
                one("uniqueItems", t)
            }
            Item::Items(prefix, rest) => self.render_items(o, &prefix, rest),
            Item::Properties {
                properties,
                required,
                additional,
                patterns,
            } => {
                let mut f = Vec::new();
                if !properties.is_empty() {
                    let mut ps = Vec::new();
                    for (k, x) in properties {
                        let v = self.render_value(o, x);
                        ps.push((k, v));
                    }
                    f.push(("properties".to_owned(), build_struct(o, ps, false)));
                }
                if !required.is_empty() {
                    let rs = required.iter().map(|r| o.string(r)).collect();
                    let l = o.list(rs);
                    f.push(("required".into(), l));
                }
                if let Some(a) = additional {
                    let v = self.render_value(o, a);
                    f.push(("additionalProperties".into(), v));
                }
                if !patterns.is_empty() && self.d.pattern_properties {
                    let mut ps = Vec::new();
                    for (k, x) in patterns {
                        let v = self.render_value(o, x);
                        ps.push((k, v));
                    }
                    f.push(("patternProperties".into(), build_struct(o, ps, false)));
                }
                R::Struct(f)
            }
        }
    }

    fn render_list(&mut self, o: &mut Out, elems: &[I]) -> NodeId {
        let vs = elems.iter().map(|&e| self.render_value(o, e)).collect();
        o.list(vs)
    }

    fn render_all_of(&mut self, o: &mut Out, elems: &[I]) -> R {
        let mut unmerged: Vec<Vec<(String, NodeId)>> = Vec::new();
        let mut merged: Vec<(String, NodeId)> = Vec::new();
        for &e in elems {
            let f = match self.render(o, e) {
                R::True => continue,
                R::False => return R::False,
                R::Struct(f) => f,
            };
            let mut avoid = !self.d.ref_siblings && f.iter().any(|(k, _)| k == "$ref");
            if !avoid {
                avoid = f
                    .iter()
                    .any(|(k, _)| merged.iter().any(|(m, _)| m == k || interacts(k, m)));
            }
            if avoid {
                unmerged.push(f);
            } else {
                merged.extend(f);
            }
        }
        if unmerged.is_empty() {
            return R::Struct(merged);
        }
        if !merged.is_empty() {
            unmerged.push(merged);
        }
        if unmerged.len() == 1 {
            return R::Struct(unmerged.pop().unwrap_or_default());
        }
        let vs = unmerged
            .into_iter()
            .map(|f| schema_struct(o, f, false))
            .collect();
        let l = o.list(vs);
        R::Struct(vec![("allOf".into(), l)])
    }

    fn render_nullable(&mut self, o: &mut Out, elems: &[I]) -> Option<R> {
        let mut rest = None;
        let mut null = false;
        for &e in elems {
            if matches!(self.item(e), Item::Type(t) if t.as_slice() == ["null"]) {
                null = true;
                continue;
            }
            if rest.is_some() {
                return None;
            }
            rest = Some(e);
        }
        let rest = rest.filter(|_| null)?;
        let R::Struct(mut f) = self.render(o, rest) else {
            return None;
        };
        let t = o.lit(T::True, "true");
        f.push(("nullable".into(), t));
        Some(R::Struct(self.isolate_ref(o, f)))
    }

    fn render_type(&mut self, o: &mut Out, kinds: &[&'static str]) -> R {
        let mut kinds = kinds.to_vec();
        let mut nullable = false;
        if self.d.nullable
            && let Some(j) = kinds.iter().position(|k| *k == "null")
        {
            nullable = true;
            kinds.remove(j);
        }
        if nullable && kinds.is_empty() {
            let n = o.null();
            let l = o.list(vec![n]);
            return R::Struct(vec![("enum".into(), l)]);
        }
        let mut f = Vec::new();
        if kinds.len() == 1 {
            let s = o.string(kinds[0]);
            f.push(("type".to_owned(), s));
        } else if self.d.type_array {
            let vs = kinds.iter().map(|k| o.string(k)).collect();
            let l = o.list(vs);
            f.push(("type".into(), l));
        } else {
            let vs = kinds
                .iter()
                .map(|k| {
                    let s = o.string(k);
                    schema_struct(o, vec![("type".into(), s)], false)
                })
                .collect();
            let l = o.list(vs);
            f.push(("anyOf".into(), l));
        }
        if nullable {
            let t = o.lit(T::True, "true");
            f.push(("nullable".into(), t));
        }
        R::Struct(f)
    }

    fn render_items(&mut self, o: &mut Out, prefix: &[I], rest: Option<I>) -> R {
        let mut ps: Vec<NodeId> = prefix.iter().map(|&p| self.render_value(o, p)).collect();
        let rest = rest.map(|r| self.render_value(o, r));
        let mut f = Vec::new();
        match self.d.tuples {
            Tuples::PrefixItems => {
                if !ps.is_empty() {
                    f.push(("prefixItems".to_owned(), o.list(ps)));
                }
                if let Some(r) = rest {
                    f.push(("items".into(), r));
                }
            }
            Tuples::ItemsArray => {
                if ps.is_empty() {
                    if let Some(r) = rest {
                        f.push(("items".into(), r));
                    }
                } else {
                    f.push(("items".into(), o.list(ps)));
                    if let Some(r) = rest {
                        f.push(("additionalItems".into(), r));
                    }
                }
            }
            Tuples::Widen => {
                ps.extend(rest);
                match ps.len() {
                    0 => {}
                    1 => f.push(("items".into(), ps[0])),
                    _ => {
                        let l = o.list(ps);
                        let any = schema_struct(o, vec![("anyOf".into(), l)], false);
                        f.push(("items".into(), any));
                    }
                }
            }
        }
        R::Struct(f)
    }

    /// Go's `isolateRef`: for dialects that ignore keywords next to `$ref`, wraps it in
    /// `allOf`.
    fn isolate_ref(&self, o: &mut Out, mut f: Vec<(String, NodeId)>) -> Vec<(String, NodeId)> {
        if self.d.ref_siblings || f.len() < 2 {
            return f;
        }
        for e in &mut f {
            if e.0 == "$ref" {
                let r = schema_struct(o, vec![("$ref".into(), e.1)], false);
                *e = ("allOf".into(), o.list(vec![r]));
            }
        }
        f
    }
}

fn lit_of(o: &mut Out, r: R) -> NodeId {
    match r {
        R::True => o.lit(T::True, "true"),
        R::False => o.lit(T::False, "false"),
        R::Struct(f) => schema_struct(o, f, false),
    }
}

enum IndexPattern {
    /// `[i]: T`
    Exact(usize),
    /// `[>=i]: T`, `[int]: T` (from 0)
    From(usize),
}

/// Go's `classifyIndexPattern`.
fn index_pattern<V: SchemaValue>(p: &V) -> Option<IndexPattern> {
    if let Some(Literal::Int(n)) = p.literal() {
        return n.parse().ok().map(IndexPattern::Exact);
    }
    let int = |v: Option<&V>| match v.and_then(SchemaValue::literal) {
        Some(Literal::Int(n)) => n.parse::<i64>().ok(),
        _ => None,
    };
    if p.subsumes_int() {
        return Some(IndexPattern::From(0));
    }
    match p.expr() {
        (op @ (Op::GreaterEqual | Op::Greater), a) => {
            let i = int(a.first())?.wrapping_add(i64::from(op == Op::Greater));
            Some(IndexPattern::From(usize::try_from(i.max(0)).ok()?))
        }
        (Op::And, a) => {
            let mut index = 0;
            for x in &a {
                match index_pattern(x)? {
                    IndexPattern::From(i) => index = index.max(i),
                    IndexPattern::Exact(_) => return None,
                }
            }
            Some(IndexPattern::From(index))
        }
        _ => None,
    }
}

/// Go's `sizedNumberFormats`: the `OpenAPI` type and format of a sized number type.
fn sized_number(name: &str) -> Option<(&'static str, &'static str)> {
    Some(match name {
        "int32" => ("integer", "int32"),
        "int64" => ("integer", "int64"),
        "float32" => ("number", "float"),
        "float64" => ("number", "double"),
        _ => return None,
    })
}

fn interacts(a: &str, b: &str) -> bool {
    const GROUPS: [&[&str]; 4] = [
        &["properties", "patternProperties", "additionalProperties"],
        &["contains", "maxContains", "minContains"],
        &["items", "additionalItems", "prefixItems"],
        &["if", "then", "else"],
    ];
    GROUPS.iter().any(|g| g.contains(&a) && g.contains(&b))
}

fn label_priority(s: &str) -> usize {
    match s {
        "$schema" => 0,
        "$defs" | "definitions" | "components" => 1,
        "type" | "nullable" => 2,
        "description" => 3,
        "properties" | "patternProperties" | "additionalProperties" => 8,
        "contains" | "maxContains" | "minContains" => 9,
        "items" | "additionalItems" | "prefixItems" => 10,
        "if" | "then" | "else" => 11,
        _ => 1000,
    }
}

/// Go's `makeSchemaStructLit`: fields sorted by keyword priority, then name.
fn schema_struct(o: &mut Out, mut f: Vec<(String, NodeId)>, braces: bool) -> NodeId {
    f.sort_by(|a, b| {
        label_priority(&a.0)
            .cmp(&label_priority(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    build_struct(o, f, braces)
}

fn build_struct(o: &mut Out, f: Vec<(String, NodeId)>, braces: bool) -> NodeId {
    let elts = f
        .into_iter()
        .map(|(k, v)| {
            let label = if is_valid_ident(&k) && !k.starts_with('#') && !k.starts_with('_') {
                o.ident(&k)
            } else {
                o.string(&k)
            };
            o.field(label, Constraint::None, v)
        })
        .collect();
    if braces {
        o.struct_(elts)
    } else {
        o.struct_raw(elts)
    }
}

fn literal(o: &mut Out, l: &Literal) -> NodeId {
    match l {
        Literal::Null => o.null(),
        Literal::Bool(true) => o.lit(T::True, "true"),
        Literal::Bool(false) => o.lit(T::False, "false"),
        Literal::Int(n) => o.lit(T::Int, n),
        Literal::Float(n) => o.lit(T::Float, n),
        Literal::String(s) => o.string(s),
        Literal::Bytes(b) => o.lit(T::String, &crate::lit::quote_bytes(b, 1)),
        Literal::List(xs) => {
            let vs = xs.iter().map(|x| literal(o, x)).collect();
            o.list(vs)
        }
        Literal::Struct(fs) => {
            let fs = fs.iter().map(|(k, x)| (k.clone(), literal(o, x))).collect();
            build_struct(o, fs, true)
        }
    }
}

fn min_max(op: Op, what: &str) -> &'static str {
    match (op == Op::GreaterEqual, what) {
        (true, "Length") => "minLength",
        (false, "Length") => "maxLength",
        (true, "Items") => "minItems",
        (false, "Items") => "maxItems",
        (true, _) => "minProperties",
        (false, _) => "maxProperties",
    }
}

fn join<V: SchemaValue>(g: &mut Gen<'_, V>, a: Option<I>, b: Option<I>) -> I {
    match (a, b) {
        (None, Some(b)) => b,
        (Some(a), None) => a,
        (Some(a), Some(b)) if g.is_true(a) => b,
        (Some(a), Some(b)) if g.is_true(b) => a,
        (Some(a), Some(b)) => g.intern(Item::AllOf(vec![a, b])),
        (None, None) => g.intern(Item::True),
    }
}

/// Go's `valueConjuncts`: the operands of nested `&`.
fn conjuncts<V: SchemaValue>(v: &V, out: &mut Vec<V>) {
    match v.expr() {
        (Op::And, args) => {
            for a in &args {
                conjuncts(a, out);
            }
        }
        _ => out.push(v.clone()),
    }
}

/// Go's `isIncompleteStruct`: `v` is incomplete but has fields.
fn is_incomplete_struct<V: SchemaValue>(v: &V) -> bool {
    v.is_incomplete() && !v.fields().is_empty()
}

fn is_definition(p: &CuePath) -> bool {
    matches!(p.0.last(), Some(Selector::Def(_) | Selector::HiddenDef(_)))
}

/// Go's `defName`: the last `depth` selectors, definitions without `#` unless `raw`.
fn def_name(sels: &[Selector], depth: usize, raw: bool) -> String {
    let start = sels.len().saturating_sub(depth);
    let mut parts = Vec::new();
    for sel in &sels[start..] {
        let full = sel.to_string();
        let s = if !raw && matches!(sel, Selector::Def(_) | Selector::HiddenDef(_)) {
            full.trim_start_matches('_')
                .trim_start_matches('#')
                .to_owned()
        } else {
            full
        };
        if !s.is_empty() {
            parts.push(s);
        }
    }
    parts.join(".")
}

/// The naming state of a reference in Go's `DefaultNamesFunc`.
#[derive(Clone, Copy)]
struct NameState {
    depth: usize,
    raw: bool,
    /// 0: no package, 1: package name, 2: import path.
    pkg: u8,
}

/// Go's `DefaultNamesFunc`: the shortest selector suffix that tells the references apart,
/// then `#` kept on definitions, then qualified by package name, then by import path.
fn default_names(paths: &[CuePath], pkgs: &[String]) -> Vec<String> {
    type Move = fn(&mut NameState, &str) -> bool;
    let name = |i: usize, s: NameState| {
        let n = def_name(&paths[i].0, s.depth, s.raw);
        let pkg = pkgs.get(i).map_or("", String::as_str);
        let prefix = match s.pkg {
            1 => pkg_qualifier(pkg),
            2 => pkg_import_path(pkg),
            _ => String::new(),
        };
        match (prefix.is_empty(), n.is_empty()) {
            (true, _) => n,
            (false, true) => prefix,
            (false, false) => format!("{prefix}.{n}"),
        }
    };
    let mut st = vec![
        NameState {
            depth: 1,
            raw: false,
            pkg: 0
        };
        paths.len()
    ];
    let mut names: Vec<String> = (0..paths.len()).map(|i| name(i, st[i])).collect();
    let stats = |ns: &[String]| {
        let empty = ns.iter().filter(|n| n.is_empty()).count();
        let distinct = ns.iter().filter(|n| !n.is_empty()).collect::<BTreeSet<_>>();
        (distinct.len(), empty)
    };
    let moves: [Move; 3] = [
        |s, _| !std::mem::replace(&mut s.raw, true),
        |s, p| {
            if s.pkg >= 1 || pkg_qualifier(p).is_empty() {
                return false;
            }
            s.pkg = 1;
            true
        },
        |s, p| {
            if s.pkg >= 2 || pkg_import_path(p).is_empty() {
                return false;
            }
            s.pkg = 2;
            true
        },
    ];
    loop {
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, n) in names.iter().enumerate() {
            groups.entry(n.clone()).or_default().push(i);
        }
        let mut changed = false;
        for (n, group) in groups {
            if !n.is_empty() && group.len() <= 1 {
                continue;
            }
            let mut deepened = false;
            for &i in &group {
                if st[i].depth < paths[i].0.len() {
                    st[i].depth += 1;
                    names[i] = name(i, st[i]);
                    deepened = true;
                }
            }
            if deepened {
                changed = true;
                continue;
            }
            for mv in moves {
                let mut trial: Vec<NameState> = group.iter().map(|&i| st[i]).collect();
                let mut applied = false;
                for (t, &i) in trial.iter_mut().zip(&group) {
                    applied |= mv(t, pkgs.get(i).map_or("", String::as_str));
                }
                let before: Vec<String> = group.iter().map(|&i| name(i, st[i])).collect();
                let after: Vec<String> = trial
                    .iter()
                    .zip(&group)
                    .map(|(t, &i)| name(i, *t))
                    .collect();
                let ((d0, e0), (d1, e1)) = (stats(&before), stats(&after));
                if applied && (d1 > d0 || (d1 == d0 && e1 < e0)) {
                    for (t, &i) in trial.iter().zip(&group) {
                        st[i] = *t;
                        names[i] = name(i, *t);
                    }
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            return names;
        }
    }
}

/// The package name of an import path (`a.b/x/y` is `y`, `a.b/x:z` is `z`, `y@v1` is `y`).
fn pkg_qualifier(p: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    if let Some((_, q)) = p.rsplit_once(':') {
        return q.to_owned();
    }
    let last = p.rsplit('/').next().unwrap_or(p);
    last.split('@').next().unwrap_or(last).to_owned()
}

/// Go's `pkgImportPath`: the import path with characters other than `[A-Za-z0-9._-]` as `.`.
fn pkg_import_path(p: &str) -> String {
    p.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '.'
            }
        })
        .collect()
}

fn escape_fragment(s: &str) -> String {
    let tok = s.replace('~', "~0").replace('/', "~1");
    let mut out = String::new();
    for b in tok.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn regex_quote(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn types_to_kind(t: &[&str]) -> Kind {
    let mut k = 0;
    for t in t {
        k |= match *t {
            "null" => Kind::NULL.0,
            "boolean" => Kind::BOOL.0,
            "string" => Kind::STRING.0,
            "number" => Kind::NUMBER.0,
            "integer" => Kind::INT.0,
            "object" => Kind::STRUCT.0,
            "array" => Kind::LIST.0,
            _ => 0,
        };
    }
    Kind(k)
}

fn kind_to_types(mut k: Kind) -> Vec<&'static str> {
    let mut out = Vec::new();
    if k.has(Kind::FLOAT) {
        k.0 &= !Kind::NUMBER.0;
        out.push("number");
    }
    for (bit, name) in [
        (Kind::NULL, "null"),
        (Kind::BOOL, "boolean"),
        (Kind::INT, "integer"),
        (Kind::STRING, "string"),
        (Kind::LIST, "array"),
        (Kind::STRUCT, "object"),
    ] {
        if k.has(bit) {
            out.push(name);
        }
    }
    out
}
