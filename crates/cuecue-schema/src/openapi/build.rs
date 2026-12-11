//! CUE definitions to an `OpenAPI` 3 document (Go's `openapi.Generate`/`Gen`, the builder of
//! `encoding/openapi/build.go`), over [`SchemaValue`].

use std::collections::{BTreeMap, BTreeSet};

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
    let version = if cfg.version.is_empty() {
        "3.0.0"
    } else {
        cfg.version.as_str()
    };
    let exclusive_bool = match version {
        "3.0.0" => true,
        "3.1.0" => false,
        v => return Err(format!("unsupported version {v}")),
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
                return Err(format!("field filter may not exclude {f:?}"));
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
        depth: 0,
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
    if let Some(e) = c.errs.first() {
        return Err(e.clone());
    }
    let schemas = std::mem::take(&mut c.schemas);
    let top = compose(root, version, schemas)?;
    let mut out = String::new();
    write_json(&mut out, &J::Obj(top), 0);
    out.push('\n');
    Ok(out)
}

/// Go's `Config.compose`.
fn compose<V: SchemaValue>(root: &V, version: &str, schemas: Obj) -> Result<Obj, String> {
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
    let mut info = info.unwrap_or_default();
    set(&mut info, "title", J::Str(title));
    set(&mut info, "version", J::Str(ver));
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
    errs: Vec<String>,
    depth: usize,
}

/// The parts of a parent builder a disjunct builder compares with (Go's `core`).
#[derive(Clone, Default)]
struct Core {
    typ: String,
    format: String,
}

#[derive(Default)]
struct B {
    typ: String,
    format: String,
    single: Option<Obj>,
    /// Index into `all_of` of the object `set` adds to.
    current: Option<usize>,
    all_of: Vec<Obj>,
    deprecated: bool,
    core: Option<Core>,
}

const MAX_DEPTH: usize = 100;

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
    fn schema(&mut self, core: Option<Core>, name: Selector, v: &V) -> Obj {
        if self.depth > MAX_DEPTH {
            self.errs.push("value nested too deeply".into());
            return Vec::new();
        }
        self.depth += 1;
        self.path.push(name);
        let mut b = B {
            core,
            ..B::default()
        };
        let s = self.fill_schema(&mut b, v);
        self.path.pop();
        self.depth -= 1;
        s
    }

    fn fill_schema(&mut self, b: &mut B, v: &V) -> Obj {
        if b.core.is_none() {
            b.typ = value_type(v.incomplete_kind()).into();
        }
        b.format = extract_format(v);
        b.deprecated = v
            .attribute("protobuf")
            .is_some_and(|a| a.split(',').skip(1).any(|x| x.trim() == "deprecated"));
        let is_ref = self.value(b, v);
        if is_ref {
            b.typ.clear();
        }
        if !is_ref {
            self.get_doc(b, v);
        }
        let mut s = finish(b);
        simplify(b, &mut s);
        sort_schema(&mut s);
        s
    }

    fn get_doc(&mut self, b: &mut B, v: &V) {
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

    fn set_filter(&self, b: &mut B, key: &str, v: J) {
        if !self.filtered(key) {
            b.set(key, v);
        }
    }

    /// Go's `builder.value`: references become `$ref`s, the rest is dispatched on its kind.
    fn value(&mut self, b: &mut B, v: &V) -> bool {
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
                        add_ref(b, &r);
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
                            values.push(t);
                        }
                        continue;
                    }
                    if refs.contains(&r) {
                        continue;
                    }
                    refs.push(r.clone());
                    add_ref(b, &r);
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
                values.push(c);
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
    fn disjunction(&mut self, b: &mut B, a: &[V]) {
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
            let t = finish(&mut c);
            if t.is_empty() && c.typ.is_empty() {
                return;
            }
            schemas.push(t);
        }
        for (i, v) in disjuncts.iter().enumerate() {
            let subsumed: Vec<J> = disjuncts
                .iter()
                .enumerate()
                .filter(|&(j, w)| i != j && v.subsumes(w))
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

    fn dispatch(&mut self, b: &mut B, v: &V) {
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

    fn object(&mut self, b: &mut B, v: &V) {
        if let (Op::Call, a) = v.expr() {
            let n = a
                .first()
                .and_then(SchemaValue::func_name)
                .unwrap_or_default();
            match n.as_str() {
                "struct.MinFields" => self.set_filter(b, "minProperties", int_arg(&a)),
                "struct.MaxFields" => self.set_filter(b, "maxProperties", int_arg(&a)),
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
            let schema = self.schema(None, Selector::Str(f.name.clone()), &f.value);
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
        if let Some(t) = v.any_field() {
            let schema = self.schema(None, Selector::Str("*".into()), &t);
            if !schema.is_empty() {
                set_single(b, "additionalProperties", J::Obj(schema));
            }
        }
    }

    fn array(&mut self, b: &mut B, v: &V) {
        if let (Op::Call, a) = v.expr() {
            let n = a
                .first()
                .and_then(SchemaValue::func_name)
                .unwrap_or_default();
            match n.as_str() {
                "list.UniqueItems" | "list.UniqueItems()" => {
                    self.set_filter(b, "uniqueItems", J::Bool(true));
                }
                "list.MinItems" => self.set_filter(b, "minItems", int_arg(&a)),
                "list.MaxItems" => self.set_filter(b, "maxItems", int_arg(&a)),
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
        if let Some(t) = rest {
            let t = self.schema(None, Selector::Str("*".into()), &t);
            if n > 0 {
                self.set_filter(b, "additionalItems", J::Obj(t));
            } else if b.core.is_none() || !t.is_empty() {
                set_single(b, "items", J::Obj(t));
            }
        }
    }

    fn number(&mut self, b: &mut B, (op, a): (Op, Vec<V>)) {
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
                    self.set_filter(b, "multipleOf", int_arg(&a));
                }
            }
            _ => {}
        }
    }

    fn string(&mut self, b: &mut B, (op, a): (Op, Vec<V>)) {
        match op {
            Op::RegexMatch | Op::NotRegexMatch => {
                let Some(Literal::String(s)) = a.first().and_then(SchemaValue::literal) else {
                    self.errs.push("regexp value must be a string".into());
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
                    "strings.MinRunes" => self.set_filter(b, "minLength", int_arg(&a)),
                    "strings.MaxRunes" => self.set_filter(b, "maxLength", int_arg(&a)),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn int_arg<V: SchemaValue>(a: &[V]) -> J {
    match a.get(1).and_then(SchemaValue::literal) {
        Some(l) => lit(&l),
        None => J::Null,
    }
}

impl B {
    fn child(&self) -> B {
        B {
            core: Some(self.core.clone().unwrap_or(Core {
                typ: self.typ.clone(),
                format: self.format.clone(),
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

fn add_ref(b: &mut B, name: &str) {
    let r = format!("#/components/schemas/{name}");
    let mut c = b.child();
    c.all_of.push(vec![("$ref".into(), J::Str(r))]);
    b.add(finish(&mut c));
}

fn set_single(b: &mut B, key: &str, v: J) {
    set(b.single.get_or_insert_with(Vec::new), key, v);
}

/// Go's `builder.finish`.
fn finish(b: &mut B) -> Obj {
    let mut t = match b.all_of.len() {
        0 => Vec::new(),
        1 if !exists(&b.all_of[0], "$ref") || b.single.is_none() => b.all_of[0].clone(),
        _ => vec![(
            "allOf".into(),
            J::List(b.all_of.iter().cloned().map(J::Obj).collect()),
        )],
    };
    if let Some(s) = &b.single {
        let mut s = s.clone();
        s.extend(t);
        t = s;
    }
    if b.deprecated {
        set(&mut t, "deprecated", J::Bool(true));
    }
    if !b.typ.is_empty() {
        let differs = b.core.as_ref().is_none_or(|c| c.typ != b.typ);
        if differs && !exists(&t, "type") {
            set(&mut t, "type", J::Str(b.typ.clone()));
        }
    }
    if !b.format.is_empty() && b.core.as_ref().is_none_or(|c| c.format != b.format) {
        set(&mut t, "format", J::Str(b.format.clone()));
    }
    sort_schema(&mut t);
    t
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
fn simplify(b: &B, t: &mut Obj) {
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
    match v.reference() {
        Some((root, path)) if !path.0.is_empty() => root.lookup(&path).unwrap_or_else(|| v.clone()),
        _ => v.clone(),
    }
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
