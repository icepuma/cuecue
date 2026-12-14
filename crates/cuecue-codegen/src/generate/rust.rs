//! Rust source from evaluated CUE values, following `cue exp gengotypes` where Go and Rust agree:
//! one type per definition, doc comments carried over, `@rust(Name)`, `@rust(-)` and
//! `@rust(,type=path)` like gengotypes' `@go(...)`, and `serde_json::Value` where Go uses
//! `any`. Rust has sum types, so disjunctions become enums where Go gives up.

use std::collections::HashSet;
use std::fmt::Write as _;

use super::value::{SchemaValue, Shape, StructShape};

const DERIVE: &str = "#[derive(Debug, Clone, PartialEq, ::serde::Serialize, ::serde::Deserialize)]";
const VALUE: &str = "::serde_json::Value";

/// A Rust type for a CUE value, with the value's default as a Rust expression.
struct Ty {
    rust: String,
    default: Option<String>,
}

impl Ty {
    fn plain(rust: impl Into<String>) -> Ty {
        Ty {
            rust: rust.into(),
            default: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Gen {
    items: Vec<String>,
    names: HashSet<String>,
    /// The definition being generated, to box direct self-references.
    top: String,
}

impl Gen {
    /// Generates the top-level definition `name` (without `#`).
    pub(crate) fn definition<V: SchemaValue>(
        &mut self,
        name: &str,
        v: &V,
        doc: Option<&str>,
        attr: Option<&str>,
    ) {
        let attr = RustAttr::parse(attr);
        if attr.skip {
            return;
        }
        let name = attr.name.unwrap_or_else(|| pascal(name));
        self.names.insert(name.clone());
        self.top.clone_from(&name);
        if let Some(t) = attr.ty {
            self.items
                .push(format!("{}pub type {name} = {t};\n", doc_comment(doc, "")));
            return;
        }
        self.item(&name, v, doc);
    }

    pub(crate) fn finish(self, header: &str) -> String {
        let mut s = String::from(header);
        for i in self.items {
            s.push('\n');
            s.push_str(&i);
        }
        s
    }

    /// Reserves a name for a nested type.
    fn fresh(&mut self, base: &str) -> String {
        let mut n = base.to_owned();
        let mut i = 2;
        while !self.names.insert(n.clone()) {
            n = format!("{base}{i}");
            i += 1;
        }
        n
    }

    /// A named item (struct, enum or alias) for `v`.
    fn item<V: SchemaValue>(&mut self, name: &str, v: &V, doc: Option<&str>) {
        let doc = doc_comment(doc, "");
        let code = match v.shape() {
            Shape::Struct(st) => self.strukt(name, &st),
            Shape::Disjunction { disjuncts, default } => {
                if let Some(code) = self.enumeration(name, &disjuncts, default) {
                    code
                } else {
                    let t = self.disjunction(&disjuncts, default, name, true);
                    format!("pub type {name} = {};\n", t.rust)
                }
            }
            sh => {
                let t = self.shape_ty(sh, name, true);
                format!("pub type {name} = {};\n", t.rust)
            }
        };
        self.items.push(doc + &code);
    }

    fn strukt<V: SchemaValue>(&mut self, name: &str, st: &StructShape<V>) -> String {
        let mut body = String::new();
        let mut defaults = String::new();
        let mut used = HashSet::new();
        for f in &st.fields {
            let attr = RustAttr::parse(f.rust_attr.as_deref());
            if attr.skip {
                continue;
            }
            let fname = unique(&mut used, &attr.name.unwrap_or_else(|| snake(&f.label)));
            let mut serde = Vec::new();
            if fname.trim_start_matches("r#") != f.label {
                serde.push(format!("rename = {}", rust_str(&f.label)));
            }
            let mut t = match attr.ty {
                Some(t) => Ty::plain(t),
                None => self.ty(&f.value, &format!("{name}{}", pascal(&f.label)), true),
            };
            if f.optional {
                if !t.rust.starts_with("Option<") {
                    t.rust = format!("Option<{}>", t.rust);
                }
                serde.push("default".into());
                serde.push("skip_serializing_if = \"Option::is_none\"".into());
            } else if let Some(d) = &t.default {
                let fun = format!("default_{}_{}", snake(name), fname.trim_start_matches("r#"));
                let _ = write!(defaults, "\nfn {fun}() -> {} {{\n    {d}\n}}\n", t.rust);
                serde.push(format!("default = {}", rust_str(&fun)));
            }
            body += &doc_comment(f.doc.as_deref(), "    ");
            if !serde.is_empty() {
                let _ = writeln!(body, "    #[serde({})]", serde.join(", "));
            }
            let _ = writeln!(body, "    pub {fname}: {},", t.rust);
        }
        if let Some(p) = &st.pattern {
            let t = self.ty(p, &format!("{name}Value"), false);
            let fname = unique(&mut used, "rest");
            let _ = writeln!(
                body,
                "    #[serde(flatten)]\n    pub {fname}: ::std::collections::BTreeMap<String, {}>,",
                t.rust
            );
        }
        // serde rejects `deny_unknown_fields` together with `flatten`.
        let deny = if !st.open && st.pattern.is_none() {
            "#[serde(deny_unknown_fields)]\n"
        } else {
            ""
        };
        format!("{DERIVE}\n{deny}pub struct {name} {{\n{body}}}\n{defaults}")
    }

    /// An enum for a disjunction, if it has a Rust enum shape.
    fn enumeration<V: SchemaValue>(
        &mut self,
        name: &str,
        disjuncts: &[V],
        default: Option<usize>,
    ) -> Option<String> {
        let shapes: Vec<Shape<V>> = disjuncts.iter().map(SchemaValue::shape).collect();
        let mut used = HashSet::new();
        let mut body = String::new();
        // `"a" | "b"`: a unit enum.
        if shapes.iter().all(|s| matches!(s, Shape::StringLit(_))) && shapes.len() > 1 {
            for (i, s) in shapes.iter().enumerate() {
                let Shape::StringLit(lit) = s else { continue };
                let v = unique(&mut used, &pascal(lit));
                if default == Some(i) {
                    body += "    #[default]\n";
                }
                body += &rename(lit, &v);
                let _ = writeln!(body, "    {v},");
            }
            let derive = if default.is_some() {
                "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, ::serde::Serialize, ::serde::Deserialize)]"
            } else {
                "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ::serde::Serialize, ::serde::Deserialize)]"
            };
            return Some(format!("{derive}\npub enum {name} {{\n{body}}}\n"));
        }
        // `"A" | {B: T}`: serde's externally tagged representation.
        let external = shapes.iter().all(|s| match s {
            Shape::StringLit(_) => true,
            Shape::Struct(st) => st.fields.len() == 1 && !st.fields[0].optional,
            _ => false,
        });
        if external {
            for s in &shapes {
                match s {
                    Shape::StringLit(lit) => {
                        let v = unique(&mut used, &pascal(lit));
                        body += &rename(lit, &v);
                        let _ = writeln!(body, "    {v},");
                    }
                    Shape::Struct(st) => {
                        let f = &st.fields[0];
                        let v = unique(&mut used, &pascal(&f.label));
                        let t = self.ty(&f.value, &format!("{name}{v}"), false);
                        body += &rename(&f.label, &v);
                        let _ = writeln!(body, "    {v}({}),", t.rust);
                    }
                    _ => {}
                }
            }
            return Some(format!("{DERIVE}\npub enum {name} {{\n{body}}}\n"));
        }
        if let Some(code) = self.tagged(name, &shapes) {
            return Some(code);
        }
        // Anything else whose disjuncts all have types: an untagged enum, with the string
        // literals gathered into one unit-enum variant.
        if shapes
            .iter()
            .any(|s| matches!(s, Shape::NumLit { .. } | Shape::BoolLit(_) | Shape::Top(_)))
        {
            return None;
        }
        let lits: Vec<V> = disjuncts
            .iter()
            .zip(&shapes)
            .filter(|(_, s)| matches!(s, Shape::StringLit(_)))
            .map(|(d, _)| d.clone())
            .collect();
        let mut lits_done = false;
        for (i, (d, s)) in disjuncts.iter().zip(&shapes).enumerate() {
            match s {
                Shape::StringLit(_) if lits_done => {}
                Shape::StringLit(_) => {
                    lits_done = true;
                    let v = unique(&mut used, "Str");
                    let t = if lits.len() == 1 {
                        Ty::plain("String")
                    } else {
                        self.nested_enum(&lits, None, &format!("{name}{v}"))
                    };
                    let _ = writeln!(body, "    {v}({}),", t.rust);
                }
                Shape::Null => {
                    let v = unique(&mut used, "Null");
                    let _ = writeln!(body, "    {v},");
                }
                _ => {
                    let base = match s {
                        Shape::Ref(r) => pascal(r),
                        _ => format!("V{i}"),
                    };
                    let v = unique(&mut used, &base);
                    let t = self.ty(d, &format!("{name}{v}"), false);
                    let _ = writeln!(body, "    {v}({}),", t.rust);
                }
            }
        }
        Some(format!(
            "{DERIVE}\n#[serde(untagged)]\npub enum {name} {{\n{body}}}\n"
        ))
    }

    /// `{t: "A", ...} | {t: "B", ...}`: serde's internally tagged representation, or
    /// adjacently tagged when every disjunct is just the tag plus one same-named content field.
    fn tagged<V: SchemaValue>(&mut self, name: &str, shapes: &[Shape<V>]) -> Option<String> {
        let structs: Vec<&StructShape<V>> = shapes
            .iter()
            .map(|s| match s {
                Shape::Struct(st) if st.pattern.is_none() => Some(st),
                _ => None,
            })
            .collect::<Option<_>>()?;
        let tag_of = |st: &StructShape<V>, label: &str| {
            st.fields.iter().find_map(|f| match f.value.shape() {
                Shape::StringLit(s) if f.label == label && !f.optional => Some(s),
                _ => None,
            })
        };
        let tag = structs
            .first()?
            .fields
            .iter()
            .map(|f| f.label.clone())
            .find(|l| {
                let lits: Option<Vec<String>> = structs.iter().map(|st| tag_of(st, l)).collect();
                lits.is_some_and(|v| v.iter().collect::<HashSet<_>>().len() == v.len())
            })?;
        let others: HashSet<&str> = structs
            .iter()
            .flat_map(|st| st.fields.iter().map(|f| f.label.as_str()))
            .filter(|l| *l != tag)
            .collect();
        let adjacent = others.len() == 1
            && structs
                .iter()
                .all(|st| st.fields.iter().all(|f| !f.optional));
        let mut used = HashSet::new();
        let mut body = String::new();
        for st in &structs {
            let lit = tag_of(st, &tag).unwrap_or_default();
            let v = unique(&mut used, &pascal(&lit));
            body += &rename(&lit, &v);
            let rest: Vec<_> = st
                .fields
                .iter()
                .filter(|f| f.label != tag)
                .cloned()
                .collect();
            if rest.is_empty() {
                let _ = writeln!(body, "    {v},");
            } else if adjacent {
                let t = self.ty(&rest[0].value, &format!("{name}{v}"), false);
                let _ = writeln!(body, "    {v}({}),", t.rust);
            } else {
                let n = self.fresh(&format!("{name}{v}"));
                let code = self.strukt(
                    &n,
                    &StructShape {
                        fields: rest,
                        pattern: None,
                        open: st.open,
                    },
                );
                self.items.push(code);
                let _ = writeln!(body, "    {v}({n}),");
            }
        }
        let repr = if adjacent {
            let content = others.into_iter().next().unwrap_or_default();
            format!("tag = {}, content = {}", rust_str(&tag), rust_str(content))
        } else {
            format!("tag = {}", rust_str(&tag))
        };
        Some(format!(
            "{DERIVE}\n#[serde({repr})]\npub enum {name} {{\n{body}}}\n"
        ))
    }

    fn ty<V: SchemaValue>(&mut self, v: &V, hint: &str, direct: bool) -> Ty {
        self.shape_ty(v.shape(), hint, direct)
    }

    fn shape_ty<V: SchemaValue>(&mut self, sh: Shape<V>, hint: &str, direct: bool) -> Ty {
        match sh {
            Shape::Ref(r) => {
                let n = pascal(&r);
                if direct && n == self.top {
                    Ty::plain(format!("Box<{n}>"))
                } else {
                    Ty::plain(n)
                }
            }
            Shape::Struct(st) => {
                let n = self.fresh(hint);
                let code = self.strukt(&n, &st);
                self.items.push(code);
                Ty::plain(n)
            }
            Shape::Map(e) => {
                let t = self.ty(&e, &format!("{hint}Value"), false);
                Ty::plain(format!("::std::collections::BTreeMap<String, {}>", t.rust))
            }
            Shape::List(e) => {
                let t = self.ty(&e, &format!("{hint}Item"), false);
                Ty::plain(format!("Vec<{}>", t.rust))
            }
            Shape::Tuple(es) => {
                let ts: Vec<String> = es
                    .iter()
                    .enumerate()
                    .map(|(i, e)| self.ty(e, &format!("{hint}{i}"), false).rust)
                    .collect();
                let comma = if ts.len() == 1 { "," } else { "" };
                Ty::plain(format!("({}{comma})", ts.join(", ")))
            }
            Shape::Disjunction { disjuncts, default } => {
                self.disjunction(&disjuncts, default, hint, direct)
            }
            Shape::Null => Ty::plain("()"),
            Shape::Bool => Ty::plain("bool"),
            Shape::BoolLit(b) => Ty {
                rust: "bool".into(),
                default: Some(b.to_string()),
            },
            Shape::String | Shape::Bytes => Ty::plain("String"),
            Shape::StringLit(s) => Ty {
                rust: "String".into(),
                default: Some(format!("String::from({})", rust_str(&s))),
            },
            Shape::Int { min, max } => Ty::plain(int_type(min, max)),
            Shape::Float { bits32: true } => Ty::plain("f32"),
            Shape::Float { bits32: false } | Shape::Number => Ty::plain("f64"),
            Shape::NumLit { text, float } => Ty {
                rust: if float { "f64" } else { "i64" }.into(),
                default: Some(text),
            },
            Shape::Top(None) => Ty::plain(VALUE),
            Shape::Top(Some(src)) => {
                let src = src.replace("*/", "* /").replace('\n', " ");
                Ty::plain(format!("{VALUE} /* CUE: {src} */"))
            }
        }
    }

    fn disjunction<V: SchemaValue>(
        &mut self,
        disjuncts: &[V],
        default: Option<usize>,
        hint: &str,
        direct: bool,
    ) -> Ty {
        let shapes: Vec<Shape<V>> = disjuncts.iter().map(SchemaValue::shape).collect();
        let nullable = shapes.iter().any(|s| matches!(s, Shape::Null));
        let default_shape = default.map(|i| &shapes[i]);
        // Literals of a kind that another disjunct already covers (`*1 | int`) add nothing.
        let keep: Vec<usize> = (0..shapes.len())
            .filter(|&i| {
                let s = &shapes[i];
                !matches!(s, Shape::Null) && !shapes.iter().any(|o| subsumes(o, s))
            })
            .collect();
        let mut t = match keep.as_slice() {
            [] => Ty::plain("()"),
            [i] => {
                let d = &disjuncts[*i];
                self.ty(d, hint, direct)
            }
            _ => {
                let rest: Vec<V> = keep.iter().map(|&i| disjuncts[i].clone()).collect();
                let rest_default = default.and_then(|d| keep.iter().position(|&k| k == d));
                self.nested_enum(&rest, rest_default, hint)
            }
        };
        if keep.len() <= 1 {
            t.default = match default_shape {
                Some(Shape::NumLit { text, .. })
                    if t.rust.starts_with('f') && !text.contains(['.', 'e', 'E']) =>
                {
                    Some(format!("{text}.0"))
                }
                Some(Shape::NumLit { text, .. }) => Some(text.clone()),
                Some(Shape::StringLit(s)) => Some(format!("String::from({})", rust_str(s))),
                Some(Shape::BoolLit(b)) => Some(b.to_string()),
                _ => None,
            };
        }
        if nullable && !keep.is_empty() {
            t.rust = format!("Option<{}>", t.rust);
            t.default = match default_shape {
                Some(Shape::Null) => Some("None".into()),
                _ => t.default.map(|d| format!("Some({d})")),
            };
        }
        t
    }

    fn nested_enum<V: SchemaValue>(&mut self, ds: &[V], default: Option<usize>, hint: &str) -> Ty {
        let n = self.fresh(hint);
        let Some(code) = self.enumeration(&n, ds, default) else {
            self.names.remove(&n);
            return Ty::plain(VALUE);
        };
        self.items.push(code);
        let default = match default.map(|i| ds[i].shape()) {
            Some(Shape::StringLit(s))
                if ds.iter().all(|d| matches!(d.shape(), Shape::StringLit(_))) =>
            {
                Some(format!("{n}::{}", pascal(&s)))
            }
            _ => None,
        };
        Ty { rust: n, default }
    }
}

fn subsumes<V>(general: &Shape<V>, lit: &Shape<V>) -> bool {
    match (general, lit) {
        (Shape::Int { .. } | Shape::Number, Shape::NumLit { float: false, .. })
        | (Shape::Float { .. } | Shape::Number, Shape::NumLit { .. })
        | (Shape::String, Shape::StringLit(_))
        | (Shape::Bool, Shape::BoolLit(_)) => true,
        (Shape::List(_), Shape::Tuple(t)) => t.is_empty(),
        _ => false,
    }
}

fn int_type(min: Option<i128>, max: Option<i128>) -> String {
    let fits = |lo: i128, hi: i128| min.is_some_and(|m| m >= lo) && max.is_some_and(|m| m <= hi);
    let t = if min.is_some_and(|m| m >= 0) {
        match () {
            () if fits(0, u8::MAX.into()) => "u8",
            () if fits(0, u16::MAX.into()) => "u16",
            () if fits(0, u32::MAX.into()) => "u32",
            () if max.is_none_or(|m| m <= i128::from(u64::MAX)) => "u64",
            () => "u128",
        }
    } else {
        match () {
            () if fits(i8::MIN.into(), i8::MAX.into()) => "i8",
            () if fits(i16::MIN.into(), i16::MAX.into()) => "i16",
            () if fits(i32::MIN.into(), i32::MAX.into()) => "i32",
            () if min.is_none_or(|m| m >= i64::MIN.into())
                && max.is_none_or(|m| m <= i64::MAX.into()) =>
            {
                "i64"
            }
            () => "i128",
        }
    };
    t.to_owned()
}

/// `@rust(Name,type=path)` / `@rust(-)`.
#[derive(Default)]
struct RustAttr {
    skip: bool,
    name: Option<String>,
    ty: Option<String>,
}

impl RustAttr {
    fn parse(body: Option<&str>) -> RustAttr {
        let mut a = RustAttr::default();
        let Some(body) = body else { return a };
        for (i, part) in body.split(',').map(str::trim).enumerate() {
            if let Some(t) = part.strip_prefix("type=") {
                a.ty = Some(t.trim_matches('"').to_owned());
            } else if i == 0 && part == "-" {
                a.skip = true;
            } else if i == 0 && !part.is_empty() {
                a.name = Some(part.to_owned());
            }
        }
        a
    }
}

fn doc_comment(doc: Option<&str>, indent: &str) -> String {
    let mut s = String::new();
    for l in doc.unwrap_or_default().lines() {
        let sep = if l.is_empty() { "" } else { " " };
        let _ = writeln!(s, "{indent}///{sep}{l}");
    }
    s
}

fn unique(used: &mut HashSet<String>, base: &str) -> String {
    let mut n = base.to_owned();
    let mut i = 2;
    while !used.insert(n.clone()) {
        n = format!("{base}{i}");
        i += 1;
    }
    n
}

/// `#[serde(rename)]` for a variant whose name differs from its CUE label.
fn rename(label: &str, variant: &str) -> String {
    if label == variant {
        String::new()
    } else {
        format!("    #[serde(rename = {})]\n", rust_str(label))
    }
}

/// `"..."` as a Rust string literal.
fn rust_str(s: &str) -> String {
    format!("{s:?}")
}

/// A Rust type or variant name: `#my-type` → `MyType`.
pub(crate) fn pascal(s: &str) -> String {
    let mut out = String::new();
    let mut up = true;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if up {
                out.extend(c.to_uppercase());
            } else {
                out.push(c);
            }
            up = false;
        } else {
            up = true;
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, 'V');
    }
    out
}

/// A Rust field name: `userName` → `user_name`, keywords as raw identifiers.
fn snake(s: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if c.is_uppercase() && prev_lower {
                out.push('_');
            }
            out.extend(c.to_lowercase());
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
        } else {
            if !out.ends_with('_') {
                out.push('_');
            }
            prev_lower = false;
        }
    }
    let out = out.trim_matches('_').to_owned();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        return format!("f{out}");
    }
    match out.as_str() {
        "self" | "super" | "crate" => format!("{out}_"),
        "as" | "async" | "await" | "break" | "const" | "continue" | "dyn" | "else" | "enum"
        | "extern" | "false" | "fn" | "for" | "gen" | "if" | "impl" | "in" | "let" | "loop"
        | "match" | "mod" | "move" | "mut" | "pub" | "ref" | "return" | "static" | "struct"
        | "trait" | "true" | "type" | "unsafe" | "use" | "where" | "while" | "abstract"
        | "become" | "box" | "do" | "final" | "macro" | "override" | "priv" | "typeof"
        | "unsized" | "virtual" | "yield" | "try" => format!("r#{out}"),
        _ => out,
    }
}
