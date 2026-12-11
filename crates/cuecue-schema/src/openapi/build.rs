//! CUE definitions to an `OpenAPI` 3 document (Go's `openapi.Generate`/`Gen`, the builder of
//! `encoding/openapi/build.go`), over [`SchemaValue`].

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::generate::{FieldKind, Kind, Literal, Op, SchemaValue};
use crate::path::{CuePath, Selector};

/// Options for [`generate`] (Go's `openapi.Config`).
#[derive(Default)]
#[non_exhaustive]
pub struct GenConfig {
    /// `3.0.0` (the default) or `3.1.0`.
    pub version: String,
    /// Inline referenced schemas instead of `$ref`.
    pub expand_references: bool,
    /// Leaves out `<Schema>/<keyword>` entries matching this regular expression, e.g.
    /// `min.*|max.*`.
    pub field_filter: String,
    /// The schema name of a definition path; the selectors joined by `.` (without `#`) if
    /// unset. An empty name leaves the definition out.
    pub name_func: Option<Box<crate::generate::NameFn>>,
    /// The description of a value, instead of its doc comments.
    pub description_func: Option<Box<crate::generate::DescriptionFn>>,
    /// The info section, instead of the one the root value declares or implies (Go's
    /// `Config.Info`, as marshalled to JSON).
    pub info: Option<Literal>,
    /// Go's deprecated `Config.SelfContained`, which has no effect.
    pub self_contained: bool,
}

impl std::fmt::Debug for GenConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenConfig")
            .field("version", &self.version)
            .field("expand_references", &self.expand_references)
            .field("field_filter", &self.field_filter)
            .finish_non_exhaustive()
    }
}

/// A JSON value with ordered members.
#[derive(Clone, Debug, PartialEq)]
enum J {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    List(Vec<J>),
    Obj(Obj),
}

type Obj = Vec<(String, J)>;

fn set(m: &mut Obj, k: &str, v: J) {
    match m.iter_mut().find(|(n, _)| n == k) {
        Some(e) => e.1 = v,
        None => m.push((k.to_owned(), v)),
    }
}

fn exists(m: &Obj, k: &str) -> bool {
    m.iter().any(|(n, _)| n == k)
}

fn kv(k: &str, v: J) -> J {
    J::Obj(vec![(k.to_owned(), v)])
}

fn lit(l: &Literal) -> J {
    match l {
        Literal::Null => J::Null,
        Literal::Bool(b) => J::Bool(*b),
        Literal::Int(n) | Literal::Float(n) => J::Num(n.clone()),
        Literal::String(s) => J::Str(s.clone()),
        Literal::Bytes(b) => J::Str(base64(b)),
        Literal::List(xs) => J::List(xs.iter().map(lit).collect()),
        Literal::Struct(fs) => J::Obj(fs.iter().map(|(k, v)| (k.clone(), lit(v))).collect()),
    }
}

/// Generates the `OpenAPI` document for the definitions of `root` as JSON indented like Go's
/// test (`json.Encoder` with a three-space indent).
pub fn generate<V: SchemaValue>(root: &V, cfg: &GenConfig) -> Result<String, String> {
    let top = document(root, cfg).map_err(|e| e.to_string())?;
    let mut out = String::new();
    write_json(&mut out, &top, 0);
    out.push('\n');
    Ok(out)
}

/// The `OpenAPI` document as compact JSON without HTML escaping (Go's `internal/encoding/json`
/// `Marshal` of the generated value, as `encoding/openapi.MarshalSchema` returns it).
///
/// # Errors
///
/// As [`generate`].
pub fn generate_compact<V: SchemaValue>(root: &V, cfg: &GenConfig) -> Result<String, GenError<V>> {
    let top = document(root, cfg)?;
    let mut out = String::new();
    write_compact(&mut out, &top);
    Ok(out)
}

/// Why generation failed (Go's `openapiError`): a message and, for one about a value (Go's
/// `builder.failf`), the value, whose error and positions complete it.
#[derive(Debug)]
pub struct GenError<V> {
    pub msg: String,
    pub at: Option<V>,
}

impl<V: SchemaValue> std::fmt::Display for GenError<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.at {
            Some(v) => write!(f, "{}: {}", self.msg, v.path()),
            None => f.write_str(&self.msg),
        }
    }
}

impl<V> From<String> for GenError<V> {
    fn from(msg: String) -> Self {
        GenError { msg, at: None }
    }
}

fn document<V: SchemaValue>(root: &V, cfg: &GenConfig) -> Result<J, GenError<V>> {
    let version = if cfg.version.is_empty() {
        "3.0.0"
    } else {
        cfg.version.as_str()
    };
    let exclusive_bool = match version {
        "3.0.0" => true,
        "3.1.0" => false,
        v => return Err(format!("unsupported version {v}").into()),
    };
    let filter = if cfg.field_filter.is_empty() {
        None
    } else {
        let re = regex_lite(&cfg.field_filter)?;
        for f in [
            "version",
            "title",
            "allOf",
            "anyOf",
            "not",
            "enum",
            "Schema/properties",
            "Schema/itemsnullable",
            "type",
        ] {
            if re.is_match(f) {
                return Err(format!("field filter may not exclude {f:?}").into());
            }
        }
        Some(re)
    };
    let mut c = Ctx {
        top: root.clone(),
        cfg,
        exclusive_bool,
        filter,
        schemas: Vec::new(),
        path: Vec::new(),
        errs: Vec::new(),
        cycle_nodes: Vec::new(),
        externals: BTreeMap::new(),
        expand_next: false,
    };
    for (name, v) in root.definitions() {
        if name.ends_with("_value") {
            continue;
        }
        let sel = Selector::Def(name);
        let r = c.make_ref(&CuePath(vec![sel.clone()]));
        if r.is_empty() {
            continue;
        }
        let s = c.build(sel, &v);
        set(&mut c.schemas, &r, J::Obj(s));
    }
    let mut done = BTreeSet::new();
    while done.len() != c.externals.len() {
        let todo: Vec<_> = c
            .externals
            .iter()
            .filter(|(k, _)| !done.contains(*k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (name, (v, builtin)) in todo {
            done.insert(name.clone());
            c.expand_next = builtin;
            let mut s = c.build(Selector::Str(name.clone()), &v);
            if builtin {
                // The doc comment is that of the field referring to the builtin.
                s.retain(|(k, _)| k != "description");
            }
            set(&mut c.schemas, &name, J::Obj(s));
        }
    }
    c.schemas.sort_by(|a, b| a.0.cmp(&b.0));
    if !c.errs.is_empty() {
        return Err(c.errs.swap_remove(0));
    }
    let schemas = std::mem::take(&mut c.schemas);
    Ok(J::Obj(compose(root, version, cfg.info.as_ref(), schemas)?))
}

/// Go's `Config.compose`.
fn compose<V: SchemaValue>(
    root: &V,
    version: &str,
    given: Option<&Literal>,
    schemas: Obj,
) -> Result<Obj, String> {
    let mut title = String::new();
    let mut ver = String::new();
    let mut info: Option<Obj> = None;
    for f in root.fields() {
        let label = f
            .value
            .attribute("openapi")
            .map(|a| a.split(',').next().unwrap_or("").trim().to_owned())
            .filter(|a| !a.is_empty())
            .unwrap_or(f.name.clone());
        match label.as_str() {
            "$version" | "-" => {}
            "info" => {
                match f.value.concrete() {
                    Some(Literal::Struct(fs)) => {
                        info = Some(fs.iter().map(|(k, v)| (k.clone(), lit(v))).collect());
                    }
                    _ => return Err("info must be a struct".into()),
                }
                let get = |k: &str| match &info {
                    Some(m) => m.iter().find(|(n, _)| n == k).and_then(|(_, v)| match v {
                        J::Str(s) => Some(s.clone()),
                        _ => None,
                    }),
                    None => None,
                };
                title = get("title").unwrap_or_default();
                ver = get("version").unwrap_or_default();
            }
            other => return Err(format!("openapi: unsupported top-level field {other:?}")),
        }
    }
    if title.is_empty() {
        title = root
            .doc()
            .into_iter()
            .next()
            .unwrap_or_else(|| "Generated by cue.".into());
    }
    if ver.is_empty() {
        ver = root
            .fields()
            .into_iter()
            .find(|f| f.name == "$version")
            .and_then(|f| match f.value.literal() {
                Some(Literal::String(s)) => Some(s),
                _ => None,
            })
            .unwrap_or_else(|| "no version".into());
    }
    let info = match given {
        // Go's `toCUE` of the marshalled `Config.Info`.
        Some(Literal::Struct(fs)) => fs.iter().map(|(k, v)| (k.clone(), lit(v))).collect(),
        Some(l) => {
            // Go names the type of the extracted syntax (`%T`).
            let ty = if matches!(l, Literal::List(_)) {
                "*ast.ListLit"
            } else {
                "*ast.BasicLit"
            };
            return Err(format!(
                "Info field supplied must marshal to a struct but got {ty}"
            ));
        }
        None => {
            let mut info = info.unwrap_or_default();
            set(&mut info, "title", J::Str(title));
            set(&mut info, "version", J::Str(ver));
            info
        }
    };
    Ok(vec![
        ("openapi".into(), J::Str(version.into())),
        ("info".into(), J::Obj(info)),
        ("paths".into(), J::Obj(Vec::new())),
        ("components".into(), kv("schemas", J::Obj(schemas))),
    ])
}

struct Ctx<'c, V> {
    /// The value schemas are generated for (Go's `buildContext.inst`).
    top: V,
    cfg: &'c GenConfig,
    /// Schemas referenced in other packages and builtins, built after the definitions
    /// (Go's `externalRefs`): name, value, whether it is a builtin.
    externals: BTreeMap<String, (V, bool)>,
    /// Expand the references of the next `value` (a builtin's own schema).
    expand_next: bool,
    exclusive_bool: bool,
    filter: Option<Regex>,
    schemas: Obj,
    path: Vec<Selector>,
    errs: Vec<GenError<V>>,
    /// The values being built, innermost last (Go's `cycleNodes`).
    cycle_nodes: Vec<V>,
}

/// What a builder sees of its `core` (Go's `builder.core`): the parent builder a disjunct
/// builder was made from, or in structural mode the core builder of the same position.
struct Core<V> {
    typ: String,
    format: String,
    node: Option<Rc<CoreInfo<V>>>,
}

impl<V> Clone for Core<V> {
    fn clone(&self) -> Self {
        Core {
            typ: self.typ.clone(),
            format: self.format.clone(),
            node: self.node.clone(),
        }
    }
}

/// The structure of a core builder that other builders consult (Go's `builder.values`,
/// `properties` and `items` of a builder made by `newCoreBuilder`).
struct CoreInfo<V> {
    values: Vec<V>,
    properties: Vec<(String, Rc<CoreInfo<V>>)>,
    items: Option<Rc<CoreInfo<V>>>,
    /// The type and format the core builder ended up with.
    typ: RefCell<String>,
    format: RefCell<String>,
}

impl<V> CoreInfo<V> {
    fn core(node: &Rc<Self>) -> Core<V> {
        Core {
            typ: node.typ.borrow().clone(),
            format: node.format.borrow().clone(),
            node: Some(node.clone()),
        }
    }

    fn property(&self, label: &str) -> Option<&Rc<Self>> {
        self.properties
            .iter()
            .find(|(k, _)| k == label)
            .map(|(_, n)| n)
    }
}

/// A core builder being collected (Go's `buildCore`).
struct CoreNode<V> {
    b: B<V>,
    kind: Kind,
    values: Vec<V>,
    properties: Vec<(String, CoreNode<V>)>,
    items: Option<Box<CoreNode<V>>>,
}

impl<V> CoreNode<V> {
    fn new() -> Self {
        CoreNode {
            b: B::default(),
            kind: Kind::BOTTOM,
            values: Vec::new(),
            properties: Vec::new(),
            items: None,
        }
    }
}

struct B<V> {
    typ: String,
    format: String,
    single: Option<Obj>,
    /// Index into `all_of` of the object `set` adds to.
    current: Option<usize>,
    all_of: Vec<Obj>,
    deprecated: bool,
    core: Option<Core<V>>,
    /// The structure of this builder if it is a core builder.
    own: Option<Rc<CoreInfo<V>>>,
    filled: Option<Obj>,
}

impl<V> Default for B<V> {
    fn default() -> Self {
        B {
            typ: String::new(),
            format: String::new(),
            single: None,
            current: None,
            all_of: Vec::new(),
            deprecated: false,
            core: None,
            own: None,
            filled: None,
        }
    }
}

impl<V: SchemaValue> Ctx<'_, V> {
    fn make_ref(&self, p: &CuePath) -> String {
        if let Some(f) = &self.cfg.name_func {
            return f(p);
        }
        p.0.iter()
            .map(|s| match s {
                Selector::Def(n) => n.trim_start_matches('#').to_owned(),
                Selector::Str(n) | Selector::Hidden(n) | Selector::HiddenDef(n) => n.clone(),
                Selector::Index(i) => i.to_string(),
            })
            .collect::<Vec<_>>()
            .join(".")
    }

    fn build(&mut self, name: Selector, v: &V) -> Obj {
        self.schema(None, name, v)
    }

    /// Go's `builder.schema`.
    fn schema(&mut self, core: Option<Core<V>>, name: Selector, v: &V) -> Obj {
        self.path.push(name);
        let s = if core.is_none() && self.structural() {
            // Go's `newCoreBuilder`, `buildCore` and `coreSchema`.
            let mut n = CoreNode::new();
            self.build_core(&mut n, v);
            let (mut b, _, _) = self.core_schema(n);
            self.fill_schema(&mut b, v)
        } else {
            let mut b = B {
                core,
                ..B::default()
            };
            self.fill_schema(&mut b, v)
        };
        self.path.pop();
        s
    }

    /// Go's `buildContext.structural`: set with `ExpandReferences`.
    fn structural(&self) -> bool {
        self.cfg.expand_references
    }

    /// Go's `builder.fillSchema`.
    fn fill_schema(&mut self, b: &mut B<V>, v: &V) -> Obj {
        if let Some(s) = &b.filled {
            return s.clone();
        }
        if b.core.is_none() {
            b.typ = value_type(v.incomplete_kind()).into();
        }
        b.format = extract_format(v);
        b.deprecated = v
            .attribute("protobuf")
            .is_some_and(|a| a.split(',').skip(1).any(|x| x.trim() == "deprecated"));
        let several = |c: &Core<V>| c.node.as_ref().is_some_and(|n| n.values.len() > 1);
        if b.core.as_ref().is_none_or(several) {
            let is_ref = self.value(b, v);
            if is_ref {
                b.typ.clear();
            }
            if !is_ref && !self.structural() {
                self.get_doc(b, v);
            }
        }
        let mut s = finish(b, self.structural());
        simplify(b, &mut s);
        sort_schema(&mut s);
        b.filled = Some(s.clone());
        s
    }

    /// Go's `builder.buildCore`: collects the values at one position of a structural
    /// schema, and the positions below it.
    fn build_core(&mut self, n: &mut CoreNode<V>, v: &V) {
        self.cycle_nodes.push(v.clone());
        self.build_core0(n, v);
        self.cycle_nodes.pop();
    }

    fn build_core0(&mut self, n: &mut CoreNode<V>, v: &V) {
        if !self.cfg.expand_references && v.reference().is_some_and(|(_, p)| !p.0.is_empty()) {
            return;
        }
        self.get_doc(&mut n.b, v);
        let format = extract_format(v);
        let mut v = v.clone();
        if format.is_empty() {
            v = v.eval();
            n.kind = v.incomplete_kind();
            if n.kind == Kind::STRUCT {
                if let Some(t) = v.any_field() {
                    if !self.check_cycle(&t) {
                        return;
                    }
                    let items = n.items.get_or_insert_with(|| Box::new(CoreNode::new()));
                    self.build_core(items, &t);
                }
                self.build_core_struct(n, &v);
            } else if n.kind == Kind::LIST
                && let (_, Some(t)) = v.list()
            {
                if !self.check_cycle(&t) {
                    return;
                }
                let items = n.items.get_or_insert_with(|| Box::new(CoreNode::new()));
                self.build_core(items, &t);
            }
        } else {
            n.b.format = format;
        }
        if n.values.iter().any(|x| x.equals(&v)) {
            return;
        }
        n.values.push(v);
    }

    /// Go's `builder.buildCoreStruct`.
    fn build_core_struct(&mut self, n: &mut CoreNode<V>, v: &V) {
        if let (Op::Or | Op::And, args) = v.expr() {
            for a in &args {
                self.build_core(n, a);
            }
        }
        for f in v.fields() {
            let i = match n.properties.iter().position(|(k, _)| *k == f.name) {
                Some(i) => i,
                None => {
                    n.properties.push((f.name.clone(), CoreNode::new()));
                    n.properties.len() - 1
                }
            };
            self.build_core(&mut n.properties[i].1, &f.value);
        }
    }

    /// Go's `builder.coreSchema`: the core builder with its sub-builders filled, the
    /// structure other builders consult, and its schema.
    fn core_schema(&mut self, n: CoreNode<V>) -> (B<V>, Rc<CoreInfo<V>>, Obj) {
        let CoreNode {
            mut b,
            kind,
            values,
            properties,
            items,
        } = n;
        let items = items.map(|i| self.core_schema_with_name(*i, Selector::Str("*".into())));
        let mut subs = Vec::new();
        let mut p = Vec::new();
        for (k, sub) in properties {
            let (info, schema) = self.core_schema_with_name(sub, Selector::Str(k.clone()));
            set(&mut p, &k, J::Obj(schema));
            subs.push((k, info));
        }
        if kind == Kind::LIST {
            if let Some((_, schema)) = &items {
                b.set_type("array", "");
                set_single(&mut b, "items", J::Obj(schema.clone()));
            }
        } else if kind == Kind::STRUCT {
            if !p.is_empty() || items.is_some() {
                b.set_type("object", "");
            }
            if !p.is_empty() {
                set_single(&mut b, "properties", J::Obj(p));
            }
            if let Some((_, schema)) = &items {
                set_single(&mut b, "additionalProperties", J::Obj(schema.clone()));
            }
        }
        let info = Rc::new(CoreInfo {
            values,
            properties: subs,
            items: items.map(|(i, _)| i),
            typ: RefCell::new(String::new()),
            format: RefCell::new(String::new()),
        });
        b.own = Some(info.clone());
        let schema = if let [v] = info.values.as_slice() {
            self.fill_schema(&mut b, v)
        } else {
            finish(&mut b, self.structural())
        };
        b.typ.clone_into(&mut info.typ.borrow_mut());
        b.format.clone_into(&mut info.format.borrow_mut());
        (b, info, schema)
    }

    /// Go's `builder.coreSchemaWithName`.
    fn core_schema_with_name(&mut self, n: CoreNode<V>, name: Selector) -> (Rc<CoreInfo<V>>, Obj) {
        self.path.push(name);
        let (_, info, schema) = self.core_schema(n);
        self.path.pop();
        (info, schema)
    }

    fn get_doc(&mut self, b: &mut B<V>, v: &V) {
        let docs = v.doc();
        let doc = match &self.cfg.description_func {
            Some(f) => {
                let d = f(&docs);
                if d.is_empty() { Vec::new() } else { vec![d] }
            }
            None => docs,
        };
        if !doc.is_empty() {
            let d = doc.join("\n\n").trim().to_owned();
            set_single(b, "description", J::Str(d));
        }
    }

    fn filtered(&self, key: &str) -> bool {
        self.filter
            .as_ref()
            .is_some_and(|re| re.is_match(&format!("Schema/{key}")))
    }

    /// Go's `builder.int`: the integer argument of a call (its default), or a failure.
    fn int(&mut self, a: &[V]) -> J {
        let Some(v) = a.get(1) else {
            return J::Null;
        };
        let v = v.default().unwrap_or_else(|| v.clone());
        match v.literal() {
            Some(l @ Literal::Int(_)) => lit(&l),
            _ => {
                self.errs.push(GenError {
                    msg: "could not retrieve int".to_owned(),
                    at: Some(v),
                });
                J::Null
            }
        }
    }

    fn set_filter(&self, b: &mut B<V>, key: &str, v: J) {
        if !self.filtered(key) {
            b.set(key, v);
        }
    }

    /// Go's `builder.value`: references become `$ref`s, the rest is dispatched on its kind.
    fn value(&mut self, b: &mut B<V>, v: &V) -> bool {
        self.cycle_nodes.push(v.clone());
        let r = self.value0(b, v);
        self.cycle_nodes.pop();
        r
    }

    /// Go's `checkCycle`: with expanded references, whether `v` refers to none of the
    /// values being built.
    fn check_cycle(&mut self, v: &V) -> bool {
        if !self.cfg.expand_references {
            return true;
        }
        for d in v.dependencies() {
            if self.cycle_nodes.iter().any(|n| n.same(&d)) {
                self.errs.push(GenError::from(format!(
                    "cycle in reference at {}: cyclic structures not allowed when reference expansion is requested",
                    v.path()
                )));
                return false;
            }
        }
        true
    }

    fn value0(&mut self, b: &mut B<V>, v: &V) -> bool {
        let mut values = Vec::new();
        let mut is_ref = false;
        let mut disallow_default = false;
        if std::mem::take(&mut self.expand_next)
            || self.cfg.expand_references
            || !b.format.is_empty()
        {
            values.push(deref(v));
        } else {
            let mut refs: Vec<String> = Vec::new();
            let mut has_no_ref = false;
            for c in split(Op::And, v) {
                if let Some((root, path)) = c.reference()
                    && let Some(f) = root.func_name().filter(|_| path.0.is_empty())
                {
                    // A builtin that is not a format: Go refers to it by its name in its
                    // package.
                    let r = f.rsplit('.').next().unwrap_or(&f).to_owned();
                    if !refs.contains(&r) {
                        refs.push(r.clone());
                        add_ref(b, &r, self.structural());
                        self.externals.entry(r).or_insert((c.clone(), true));
                    }
                    disallow_default = true;
                    continue;
                }
                if let Some((root, path)) = c.reference()
                    && !path.0.is_empty()
                {
                    let r = self.make_ref(&path);
                    if r.is_empty() {
                        if let Some(t) = root.lookup(&path) {
                            has_no_ref = true;
                            push_unified(&mut values, t);
                        }
                        continue;
                    }
                    if refs.contains(&r) {
                        continue;
                    }
                    refs.push(r.clone());
                    add_ref(b, &r, self.structural());
                    // Go's `addRef`: a reference rooted outside the value is external.
                    if (!root.package().is_empty() || !root.same_value(&self.top))
                        && let Some(t) = root.lookup(&path)
                    {
                        self.externals.entry(r).or_insert((t, false));
                    }
                    disallow_default = true;
                    continue;
                }
                has_no_ref = true;
                push_unified(&mut values, c);
            }
            is_ref = !has_no_ref && refs.len() == 1;
        }
        // Go's `values.Eval()` for what is neither a struct nor a lone reference.
        let values: Vec<V> = values
            .into_iter()
            .map(|x| {
                if is_ref || x.incomplete_kind().0 & Kind::STRUCT.0 == Kind::STRUCT.0 {
                    x
                } else {
                    x.eval()
                }
            })
            .collect();
        for c in values.iter().flat_map(|x| split(Op::And, x)) {
            if is_scalar_concrete(&c) {
                self.dispatch(b, &c);
                if b.core.is_none()
                    && let Some(l) = c.literal()
                {
                    b.set("enum", J::List(vec![lit(&l)]));
                }
                continue;
            }
            let a: Vec<V> = split(Op::Or, &c).iter().map(eval_arm).collect();
            match a.len() {
                0 => {}
                1 => self.dispatch(b, &a[0]),
                _ => self.disjunction(b, &a),
            }
        }
        if !disallow_default
            && let Some(d) = v.default()
            && let Some(l) = d.concrete()
            && !matches!(&l, Literal::List(xs) if xs.is_empty())
            && b.core.is_none()
            && !self.filtered("default")
        {
            b.set("default", lit(&l));
        }
        is_ref
    }

    /// Go's `builder.disjunction`.
    fn disjunction(&mut self, b: &mut B<V>, a: &[V]) {
        let mut disjuncts = Vec::new();
        let mut enums = Vec::new();
        let mut nullable = false;
        for v in a {
            match v.literal() {
                Some(Literal::Null) => nullable = true,
                Some(l) if is_scalar_concrete(v) => enums.push(lit(&l)),
                _ => disjuncts.push(v.clone()),
            }
        }
        if disjuncts.is_empty() || (disjuncts.len() == 1 && enums.is_empty()) {
            if let [d] = disjuncts.as_slice() {
                self.value(b, d);
            }
            if !enums.is_empty() && b.core.is_none() {
                b.set("enum", J::List(enums));
            }
            if nullable {
                set_single(b, "nullable", J::Bool(true));
            }
            return;
        }
        let mut any_of = Vec::new();
        if !enums.is_empty() {
            any_of.push(kv("enum", J::List(enums)));
        }
        if nullable {
            set_single(b, "nullable", J::Bool(true));
        }
        let mut schemas = Vec::new();
        for v in &disjuncts {
            let mut c = b.child();
            self.value(&mut c, v);
            let t = finish(&mut c, self.structural());
            if t.is_empty() && c.typ.is_empty() {
                return;
            }
            schemas.push(t);
        }
        for (i, v) in disjuncts.iter().enumerate() {
            let subsumed: Vec<J> = disjuncts
                .iter()
                .enumerate()
                .filter(|&(j, w)| i != j && v.subsumes_inexact(w))
                .map(|(j, _)| J::Obj(schemas[j].clone()))
                .collect();
            let t = schemas[i].clone();
            let t = if subsumed.is_empty() {
                J::Obj(t)
            } else {
                let exclude = kv("not", kv("anyOf", J::List(subsumed)));
                if t.is_empty() {
                    exclude
                } else {
                    kv("allOf", J::List(vec![J::Obj(t), exclude]))
                }
            };
            any_of.push(t);
        }
        b.set("oneOf", J::List(any_of));
    }

    fn dispatch(&mut self, b: &mut B<V>, v: &V) {
        let k = v.incomplete_kind();
        if k == Kind::NULL {
            set_single(b, "nullable", J::Bool(true));
        } else if k == Kind::BOOL {
            b.set_type("boolean", "");
        } else if k == Kind::FLOAT || k == Kind::NUMBER {
            b.set_type("number", "");
            self.number(b, v.expr());
        } else if k == Kind::INT {
            b.set_type("integer", "");
            self.number(b, v.expr());
        } else if k == Kind::BYTES {
            b.set_type("string", "byte");
            self.string(b, v.expr());
        } else if k == Kind::STRING {
            b.set_type("string", "");
            self.string(b, v.expr());
        } else if k == Kind::STRUCT {
            b.set_type("object", "");
            self.object(b, v);
        } else if k == Kind::LIST {
            b.set_type("array", "");
            self.array(b, v);
        }
    }

    fn object(&mut self, b: &mut B<V>, v: &V) {
        if let (Op::Call, a) = v.expr() {
            let n = a
                .first()
                .and_then(SchemaValue::func_name)
                .unwrap_or_default();
            match n.as_str() {
                "struct.MinFields" => {
                    let n = self.int(&a);
                    self.set_filter(b, "minProperties", n);
                }
                "struct.MaxFields" => {
                    let n = self.int(&a);
                    self.set_filter(b, "maxProperties", n);
                }
                _ => {}
            }
            return;
        }
        let fields = v.fields();
        let required: Vec<J> = fields
            .iter()
            .filter(|f| f.kind != FieldKind::Optional)
            .map(|f| J::Str(f.name.clone()))
            .collect();
        if !required.is_empty() {
            self.set_filter(b, "required", J::List(required));
        }
        // Go adds to the `properties` of an earlier conjunct in place.
        let mut properties = match b.single.as_mut().and_then(|s| {
            s.iter_mut()
                .find(|(k, _)| k == "properties")
                .map(|(_, v)| std::mem::replace(v, J::Null))
        }) {
            Some(J::Obj(o)) => o,
            _ => Vec::new(),
        };
        for f in &fields {
            let core = b
                .core
                .as_ref()
                .and_then(|c| c.node.as_ref()?.property(&f.name))
                .map(CoreInfo::core);
            let schema = self.schema(core, Selector::Str(f.name.clone()), &f.value);
            if b.core.is_none() || !schema.is_empty() {
                set(&mut properties, &f.name, J::Obj(schema));
            }
        }
        for (name, d) in v.definitions() {
            if name.ends_with("_value") {
                continue;
            }
            let sel = Selector::Def(name);
            let schema = self.schema(None, sel.clone(), &d);
            let mut p = self.path.clone();
            p.push(sel);
            let r = self.make_ref(&CuePath(p));
            if !r.is_empty() {
                set(&mut self.schemas, &r, J::Obj(schema));
            }
        }
        if !properties.is_empty() {
            set_single(b, "properties", J::Obj(properties));
        }
        let core_items = b
            .core
            .as_ref()
            .is_some_and(|c| c.node.as_ref().is_some_and(|n| n.items.is_some()));
        if !core_items
            && let Some(t) = v.any_field()
            && self.check_cycle(&t)
        {
            let schema = self.schema(None, Selector::Str("*".into()), &t);
            if !schema.is_empty() {
                set_single(b, "additionalProperties", J::Obj(schema));
            }
        }
    }

    fn array(&mut self, b: &mut B<V>, v: &V) {
        if let (Op::Call, a) = v.expr() {
            let n = a
                .first()
                .and_then(SchemaValue::func_name)
                .unwrap_or_default();
            match n.as_str() {
                "list.UniqueItems" | "list.UniqueItems()" => {
                    self.set_filter(b, "uniqueItems", J::Bool(true));
                }
                "list.MinItems" => {
                    let n = self.int(&a);
                    self.set_filter(b, "minItems", n);
                }
                "list.MaxItems" => {
                    let n = self.int(&a);
                    self.set_filter(b, "maxItems", n);
                }
                _ => {}
            }
            return;
        }
        let (elems, rest) = v.list();
        let items: Vec<J> = elems
            .iter()
            .enumerate()
            .map(|(i, e)| J::Obj(self.schema(None, Selector::Index(i), e)))
            .collect();
        let n = items.len();
        if !items.is_empty() {
            b.set("items", J::List(items));
        }
        // Go's `listCap` of an open list's length `>=n`.
        if rest.is_some() && n > 0 {
            self.set_filter(b, "minItems", J::Num(n.to_string()));
        }
        if let Some(t) = rest.filter(|t| self.check_cycle(t)) {
            let core = b
                .core
                .as_ref()
                .and_then(|c| c.node.as_ref()?.items.as_ref())
                .map(CoreInfo::core);
            let t = self.schema(core, Selector::Str("*".into()), &t);
            if n > 0 {
                self.set_filter(b, "additionalItems", J::Obj(t));
            } else if b.core.is_none() || !t.is_empty() {
                set_single(b, "items", J::Obj(t));
            }
        }
    }

    fn number(&mut self, b: &mut B<V>, (op, a): (Op, Vec<V>)) {
        let num = || {
            a.first()
                .and_then(SchemaValue::literal)
                .map_or(J::Null, |l| lit(&l))
        };
        match op {
            Op::Less | Op::Greater => {
                let (ex, k) = if op == Op::Less {
                    ("exclusiveMaximum", "maximum")
                } else {
                    ("exclusiveMinimum", "minimum")
                };
                if self.exclusive_bool {
                    self.set_filter(b, ex, J::Bool(true));
                    self.set_filter(b, k, num());
                } else {
                    self.set_filter(b, ex, num());
                }
            }
            Op::LessEqual => self.set_filter(b, "maximum", num()),
            Op::GreaterEqual => self.set_filter(b, "minimum", num()),
            Op::NotEqual => {
                let i = num();
                b.set_not(
                    "allOf",
                    J::List(vec![kv("minimum", i.clone()), kv("maximum", i)]),
                );
            }
            Op::Call => {
                let n = a
                    .first()
                    .and_then(SchemaValue::func_name)
                    .unwrap_or_default();
                if n == "math.MultipleOf" {
                    {
                        let n = self.int(&a);
                        self.set_filter(b, "multipleOf", n);
                    }
                }
            }
            _ => {}
        }
    }

    fn string(&mut self, b: &mut B<V>, (op, a): (Op, Vec<V>)) {
        match op {
            Op::RegexMatch | Op::NotRegexMatch => {
                let Some(Literal::String(s)) = a.first().and_then(SchemaValue::literal) else {
                    self.errs
                        .push("regexp value must be a string".to_owned().into());
                    return;
                };
                if op == Op::RegexMatch {
                    self.set_filter(b, "pattern", J::Str(s));
                } else {
                    b.set_not("pattern", J::Str(s));
                }
            }
            Op::Call => {
                let n = a
                    .first()
                    .and_then(SchemaValue::func_name)
                    .unwrap_or_default();
                match n.as_str() {
                    "strings.MinRunes" => {
                        let n = self.int(&a);
                        self.set_filter(b, "minLength", n);
                    }
                    "strings.MaxRunes" => {
                        let n = self.int(&a);
                        self.set_filter(b, "maxLength", n);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

impl<V> B<V> {
    /// Go's `newOASBuilder`.
    fn child(&self) -> B<V> {
        B {
            core: Some(self.core.clone().unwrap_or_else(|| Core {
                typ: self.typ.clone(),
                format: self.format.clone(),
                node: self.own.clone(),
            })),
            typ: self.typ.clone(),
            format: self.format.clone(),
            ..B::default()
        }
    }

    fn set_type(&mut self, t: &str, format: &str) {
        if self.typ.is_empty() {
            t.clone_into(&mut self.typ);
            if !format.is_empty() {
                format.clone_into(&mut self.format);
            }
        }
    }

    fn set(&mut self, key: &str, v: J) {
        let new = match self.current {
            None => true,
            Some(i) => exists(&self.all_of[i], key),
        };
        if new {
            self.all_of.push(Vec::new());
            self.current = Some(self.all_of.len() - 1);
        }
        if let Some(i) = self.current {
            set(&mut self.all_of[i], key, v);
        }
    }

    fn add(&mut self, t: Obj) {
        self.all_of.push(t);
    }

    fn set_not(&mut self, key: &str, v: J) {
        self.add(vec![("not".into(), kv(key, v))]);
    }
}

fn add_ref<V>(b: &mut B<V>, name: &str, structural: bool) {
    let r = format!("#/components/schemas/{name}");
    let mut c = b.child();
    c.all_of.push(vec![("$ref".into(), J::Str(r))]);
    b.add(finish(&mut c, structural));
}

fn set_single<V>(b: &mut B<V>, key: &str, v: J) {
    set(b.single.get_or_insert_with(Vec::new), key, v);
}

/// Go's `builder.finish`. As in Go, the single fields become the result, so a second call
/// adds to them again.
fn finish<V>(b: &mut B<V>, structural: bool) -> Obj {
    if let Some(s) = &b.filled {
        return s.clone();
    }
    let t = match b.all_of.len() {
        0 => Vec::new(),
        1 if !exists(&b.all_of[0], "$ref") || b.single.is_none() => b.all_of[0].clone(),
        _ => vec![(
            "allOf".into(),
            J::List(b.all_of.iter().cloned().map(J::Obj).collect()),
        )],
    };
    let (deprecated, typ, format) = (b.deprecated, b.typ.clone(), b.format.clone());
    let core = b.core.as_ref().map(|c| (c.typ.clone(), c.format.clone()));
    let mut own = t;
    let t = match &mut b.single {
        Some(s) => {
            s.extend(own);
            s
        }
        None => &mut own,
    };
    if deprecated {
        set(t, "deprecated", J::Bool(true));
    }
    if !typ.is_empty() {
        let differs = core.as_ref().is_none_or(|c| c.0 != typ && !structural);
        if differs && !exists(t, "type") {
            set(t, "type", J::Str(typ));
        }
    }
    if !format.is_empty() && core.as_ref().is_none_or(|c| c.1 != format) {
        set(t, "format", J::Str(format));
    }
    sort_schema(t);
    t.clone()
}

fn field_order(k: &str) -> i32 {
    match k {
        "description" => 31,
        "type" => 30,
        "format" => 29,
        "required" => 28,
        "properties" => 27,
        "minProperties" => 26,
        "maxProperties" => 25,
        "minimum" => 24,
        "exclusiveMinimum" => 23,
        "maximum" => 22,
        "exclusiveMaximum" => 21,
        "minItems" => 18,
        "maxItems" => 17,
        "minLength" => 16,
        "maxLength" => 15,
        "items" => 14,
        "enum" => 13,
        "default" => 12,
        _ => 0,
    }
}

fn sort_schema(s: &mut Obj) {
    s.sort_by(|a, b| {
        field_order(&b.0)
            .cmp(&field_order(&a.0))
            .then_with(|| a.0.cmp(&b.0))
    });
}

/// Go's `simplify`: bounds implied by a sized-number format are dropped.
fn simplify<V>(b: &B<V>, t: &mut Obj) {
    if b.format.is_empty() || !(b.typ == "number" || b.typ == "integer") {
        return;
    }
    let Some((lo, hi)) = format_range(&b.format) else {
        return;
    };
    t.retain(|(k, v)| match (k.as_str(), v) {
        ("minimum", J::Num(n)) => n != lo,
        ("maximum", J::Num(n)) => n != hi,
        _ => true,
    });
}

fn format_range(f: &str) -> Option<(&'static str, &'static str)> {
    Some(match f {
        "int32" => ("-2147483648", "2147483647"),
        "int64" => ("-9223372036854775808", "9223372036854775807"),
        "float" => (
            "-340282346638528859811704183484516925440.0",
            "340282346638528859811704183484516925440.0",
        ),
        "double" => (
            "-1.797693134862315708145274237317043567981e+308",
            "1.797693134862315708145274237317043567981e+308",
        ),
        _ => return None,
    })
}

/// Go's `values = values.UnifyAccept(v, accept)`: the conjuncts that are not references
/// make one value. `accept` is the value they all come from, so it allows every field of
/// their unification.
fn push_unified<V: SchemaValue>(values: &mut Vec<V>, c: V) {
    if let Some(u) = values.last().and_then(|l| l.unify(&c)) {
        *values.last_mut().expect("last") = u;
    } else {
        values.push(c);
    }
}

fn value_type(k: Kind) -> &'static str {
    let k = Kind(k.0 & !Kind::NULL.0);
    if k == Kind::BOOL {
        "boolean"
    } else if k == Kind::FLOAT || k == Kind::NUMBER {
        "number"
    } else if k == Kind::INT {
        "integer"
    } else if k == Kind::BYTES || k == Kind::STRING {
        "string"
    } else if k == Kind::STRUCT {
        "object"
    } else if k == Kind::LIST {
        "array"
    } else {
        ""
    }
}

/// Go's `extractFormat`.
fn extract_format<V: SchemaValue>(v: &V) -> String {
    let k = v.incomplete_kind();
    if !(k.has(Kind::NUMBER) || k.has(Kind::STRING) || k.has(Kind::BYTES)) {
        return String::new();
    }
    let name = v.type_name().unwrap_or_default();
    match name.as_str() {
        "int32" => "int32",
        "int64" => "int64",
        "float64" => "double",
        "float32" => "float",
        "bytes" => "binary",
        "time.Time()" | "time.Time" => "date-time",
        "time.Format (\"2006-01-02\")" => "date",
        "time.Format (\"2006-01-02T15:04:05.999999999Z07:00\")" => "date-time",
        _ => "",
    }
    .into()
}

/// Go's `Value.Eval` on a disjunct that is not a reference, as far as it matters here:
/// `close({...})` is the struct.
fn eval_arm<V: SchemaValue>(v: &V) -> V {
    if v.reference().is_none()
        && let (Op::Call, a) = v.expr()
        && let [f, x] = a.as_slice()
        && f.func_name().as_deref() == Some("close")
    {
        return x.clone();
    }
    v.clone()
}

/// Go's `cue.Dereference`.
fn deref<V: SchemaValue>(v: &V) -> V {
    // ponytail: an unresolvable reference stays as written; Go gets an error value there,
    // which the evaluation reports anyway.
    v.dereference().unwrap_or_else(|| v.clone())
}

/// Go's `appendSplit`: the operands of nested `op`.
fn split<V: SchemaValue>(op: Op, v: &V) -> Vec<V> {
    let (o, all) = v.expr();
    // Operands that subsume each other are the same.
    let mut args: Vec<V> = Vec::with_capacity(all.len());
    for a in all {
        if !args.iter().any(|b| a.subsumes_raw(b) && b.subsumes_raw(&a)) {
            args.push(a);
        }
    }
    if o == Op::None && args.len() == 1 {
        return args;
    }
    if o != op {
        return vec![v.clone()];
    }
    args.iter().flat_map(|a| split(op, a)).collect()
}

/// Go's `isConcrete`: a concrete scalar.
fn is_scalar_concrete<V: SchemaValue>(v: &V) -> bool {
    // A disjunction with a concrete default is not concrete (Go's `Value.IsConcrete`).
    v.literal().is_some() && !matches!(v.kind(), Kind::STRUCT | Kind::LIST) && v.expr().0 != Op::Or
}

/// Go's `json.Encoder` with `SetIndent("", "   ")` and no HTML escaping.
fn write_json(out: &mut String, v: &J, depth: usize) {
    let pad = |out: &mut String, d: usize| {
        out.push('\n');
        for _ in 0..d {
            out.push_str("   ");
        }
    };
    match v {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Num(n) => out.push_str(n),
        J::Str(s) => quote(out, s),
        J::List(xs) if xs.is_empty() => out.push_str("[]"),
        J::List(xs) => {
            out.push('[');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(out, depth + 1);
                write_json(out, x, depth + 1);
            }
            pad(out, depth);
            out.push(']');
        }
        J::Obj(m) if m.is_empty() => out.push_str("{}"),
        J::Obj(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(out, depth + 1);
                quote(out, k);
                out.push_str(": ");
                write_json(out, x, depth + 1);
            }
            pad(out, depth);
            out.push('}');
        }
    }
}

/// [`write_json`] without whitespace (Go's `json.Marshal`).
fn write_compact(out: &mut String, v: &J) {
    match v {
        J::List(xs) => {
            out.push('[');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact(out, x);
            }
            out.push(']');
        }
        J::Obj(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                quote(out, k);
                out.push(':');
                write_compact(out, x);
            }
            out.push('}');
        }
        scalar => write_json(out, scalar, 0),
    }
}

fn quote(out: &mut String, s: &str) {
    use std::fmt::Write as _;
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' | '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A regular expression for the field filter: alternatives of literals with `.*`.
// ponytail: only `|`, `.` and `*` are supported (what Go's testdata uses); pull in a regex
// engine when filters need more.
struct Regex(Vec<String>);

fn regex_lite(s: &str) -> Result<Regex, String> {
    if s.chars().any(|c| "()[]{}+?^$\\".contains(c)) {
        return Err(format!("invalid field filter: unsupported pattern {s:?}"));
    }
    Ok(Regex(s.split('|').map(str::to_owned).collect()))
}

impl Regex {
    /// Unanchored match, like Go's `MatchString`.
    fn is_match(&self, s: &str) -> bool {
        self.0.iter().any(|alt| {
            (0..=s.len()).any(|i| s.is_char_boundary(i) && glob(alt.as_bytes(), &s.as_bytes()[i..]))
        })
    }
}

/// Whether pattern `p` (literals, `.` and `x*`) matches a prefix of `s`.
fn glob(p: &[u8], s: &[u8]) -> bool {
    match p {
        [] => true,
        [c, b'*', rest @ ..] => {
            let mut i = 0;
            loop {
                if glob(rest, &s[i..]) {
                    return true;
                }
                if i < s.len() && (*c == b'.' || s[i] == *c) {
                    i += 1;
                } else {
                    return false;
                }
            }
        }
        [c, rest @ ..] => match s {
            [x, srest @ ..] if *c == b'.' || x == c => glob(rest, srest),
            _ => false,
        },
    }
}

/// Standard base64 with padding, as Go's `encoding/json` writes `[]byte`.
fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &x)| n | u32::from(x) << (16 - 8 * i));
        for i in 0..4 {
            if i <= c.len() {
                out.push(char::from(A[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}
