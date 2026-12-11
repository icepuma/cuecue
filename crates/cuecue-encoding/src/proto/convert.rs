//! The conversion of a parsed `.proto` file to CUE text: Go's `protoConverter` (`parse.go`,
//! `types.go`), writing the layout `cue`'s printer gives the AST it builds (blank lines from
//! its relative positions, `format.Simplify` collapsing single-field enum value maps).

use std::collections::HashMap;
use std::fmt::Write as _;

use super::parser::{self, Comment, Elem, Field, Message, Opt};
use super::{Conv, Extractor, Mapping, join};

/// The CUE types of proto scalars (`types.go`).
fn scalar(t: &str) -> Option<&'static str> {
    Some(match t {
        "sint32" | "sfixed32" | "int32" => "int32",
        "sint64" | "sfixed64" | "int64" => "int64",
        "fixed32" | "uint32" => "uint32",
        "fixed64" | "uint64" => "uint64",
        "double" => "float64",
        "float" => "float32",
        "bool" => "bool",
        "string" => "string",
        "bytes" => "bytes",
        _ => return None,
    })
}

/// Go's `comment`: CUE comment lines.
fn lines(c: Option<&Comment>) -> Vec<String> {
    c.map_or_else(Vec::new, |c| {
        c.lines
            .iter()
            .map(|l| format!("//{}", l.trim_end_matches(' ')))
            .collect()
    })
}

/// Go's `labelName`: `a_b_c` becomes `aBC`.
fn label_name(s: &str) -> String {
    let mut out = String::new();
    for (i, part) in s.split('_').enumerate() {
        let mut cs = part.chars();
        match cs.next() {
            Some(c) if i > 0 => {
                out.extend(c.to_uppercase());
                out.push_str(cs.as_str());
            }
            _ => out.push_str(part),
        }
    }
    out
}

/// A label for `s`, quoted unless it is a plain identifier.
fn label(s: &str) -> String {
    let mut cs = s.chars();
    let ident = cs
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '$')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if ident {
        s.to_owned()
    } else {
        format!("{s:?}")
    }
}

/// Go's `quoteOption`.
fn quote_option(s: &str) -> String {
    if s.chars().all(char::is_alphanumeric) {
        return s.to_owned();
    }
    if !s.contains(['"', '\\']) {
        return format!("\"{s}\"");
    }
    let mut esc = "#".to_owned();
    while s.contains(&format!("\\{esc}")) {
        esc.push('#');
    }
    format!("{esc}\"{s}\"{esc}")
}

/// Writes declarations with `cue`'s line breaks; alignment is left to the formatter.
#[derive(Default)]
struct W {
    out: String,
    depth: usize,
    /// Per open struct: no declaration written yet.
    first: Vec<bool>,
}

impl W {
    fn indent(&mut self, depth: usize) {
        for _ in 0..depth {
            self.out.push('\t');
        }
    }

    /// Starts a declaration: a blank line before a new section or a doc comment, except as
    /// the first of a struct (Go's `dropLeadingStructSection`).
    fn decl(&mut self, section: bool, doc: &[String]) {
        let first = self.first.last_mut().map(std::mem::take);
        match first {
            Some(true) => {
                if self.out.ends_with('{') {
                    self.out.push('\n');
                }
            }
            _ if self.out.is_empty() => {}
            _ => {
                self.out.push('\n');
                if section || !doc.is_empty() {
                    self.out.push('\n');
                }
            }
        }
        for l in doc {
            self.indent(self.depth);
            self.out.push_str(l);
            self.out.push('\n');
        }
        self.indent(self.depth);
    }

    fn line_comment(&mut self, c: Option<&Comment>) {
        for l in lines(c) {
            self.out.push(' ');
            self.out.push_str(&l);
        }
    }

    fn open(&mut self) {
        self.out.push('{');
        self.depth += 1;
        self.first.push(true);
    }

    fn close(&mut self) {
        self.depth -= 1;
        if self.first.pop() == Some(false) {
            self.out.push('\n');
            self.indent(self.depth);
        }
        self.out.push('}');
    }
}

struct G<'x, 'r> {
    x: &'x mut Extractor<'r>,
    conv: Conv,
    scope: Vec<HashMap<String, Mapping>>,
    path: Vec<String>,
    imports: Vec<String>,
    w: W,
}

type R<T> = Result<T, String>;

/// Converts `src`, the contents of `filename`, adding it to `x`; the index of its [`Conv`].
pub(super) fn convert(x: &mut Extractor<'_>, filename: &str, src: &str) -> R<usize> {
    let elems = parser::parse(src).map_err(|e| format!("protobuf: {filename}:{e}"))?;
    let mut g = G {
        x,
        conv: Conv {
            filename: filename.to_owned(),
            ..Conv::default()
        },
        scope: Vec::new(),
        path: Vec::new(),
        imports: Vec::new(),
        w: W::default(),
    };
    g.add_names(&elems)?;
    let mut file_comments = Vec::new();
    for e in &elems {
        match e {
            Elem::Package(name, _) => g.conv.proto_pkg.clone_from(name),
            Elem::Option(o) if o.name == "go_package" => g.go_package(&o.value.source)?,
            _ => {}
        }
    }
    let pkg_name = g.x.cfg.pkg_name.clone();
    let name = g.conv.short_name(&pkg_name);
    for e in &elems {
        if let Elem::Import(file) = e {
            g.import(file)?;
        }
    }
    for e in &elems {
        match e {
            Elem::Comment(c) => file_comments.push(lines(Some(c))),
            Elem::Package(_, doc) if doc.is_some() => file_comments.push(lines(doc.as_ref())),
            Elem::Enum(m) => g.enumeration(m)?,
            Elem::Message(m) => g.message(m)?,
            _ => {}
        }
    }
    let mut out = file_comments
        .iter()
        .map(|c| c.join("\n"))
        .collect::<Vec<_>>()
        .join("\n\n");
    if !out.is_empty() {
        out.push('\n');
    }
    if !name.is_empty() {
        let _ = writeln!(out, "package {name}");
    }
    match g.imports.as_slice() {
        [] => {}
        [one] => {
            let _ = writeln!(out, "\nimport {one:?}");
        }
        all => {
            out.push_str("\nimport (\n");
            for i in all {
                let _ = writeln!(out, "\t{i:?}");
            }
            out.push_str(")\n");
        }
    }
    if !g.w.out.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&g.w.out);
        out.push('\n');
    }
    g.conv.source = out;
    let x = g.x;
    x.convs.push(g.conv);
    Ok(x.convs.len() - 1)
}

impl G<'_, '_> {
    fn go_package(&mut self, s: &str) -> R<()> {
        let split: Vec<&str> = s.split(';').collect();
        if split[0].contains('.') {
            split[0].clone_into(&mut self.conv.cue_pkg_path);
            self.conv.short_pkg_name = match split.len() {
                1 => super::base(s).to_owned(),
                2 => split[1].to_owned(),
                _ => return Err(format!("unexpected ';' in {s:?}")),
            };
        } else if split.len() == 1 {
            split[0].clone_into(&mut self.conv.short_pkg_name);
        } else {
            return Err(format!("malformed go_package clause {s}"));
        }
        Ok(())
    }

    /// Go's `addNames`: a scope for the names declared in `elems`.
    fn add_names(&mut self, elems: &[Elem]) -> R<()> {
        let mut top = HashMap::new();
        for e in elems {
            let name = match e {
                Elem::Message(m) | Elem::Enum(m) | Elem::Oneof(m) => &m.name,
                Elem::Field(f) | Elem::Map(f) => &f.name,
                _ => continue,
            };
            let mut sym = self.path.clone();
            sym.push(name.clone());
            self.conv.symbols.insert(sym.join("."));
            let m = Mapping {
                text: format!("#{name}"),
                import: None,
            };
            if top.insert(name.clone(), m).is_some() {
                return Err(format!("entity {name:?} already defined"));
            }
        }
        self.scope.push(top);
        Ok(())
    }

    fn set_builtin(&mut self, from: &str, text: &str, import: Option<&str>) {
        let m = Mapping {
            text: text.to_owned(),
            import: import.map(str::to_owned),
        };
        self.scope[0].insert(from.to_owned(), m);
    }

    /// Go's `mapBuiltinPackage`.
    fn builtin(&mut self, file: &str) -> bool {
        let pb = "google.protobuf.";
        match file {
            "cue/cue.proto" | "cueproto/cue.proto" => {}
            "google/protobuf/struct.proto" => {
                for (from, to) in [
                    ("Struct", "{...}"),
                    ("Value", "_"),
                    ("NullValue", "null"),
                    ("ListValue", "[...]"),
                    ("StringValue", "string"),
                    ("BoolValue", "bool"),
                    ("NumberValue", "number"),
                ] {
                    self.set_builtin(&format!("{pb}{from}"), to, None);
                }
            }
            "google/protobuf/empty.proto" => {
                self.set_builtin(&format!("{pb}Empty"), "struct.MaxFields(0)", Some("struct"));
            }
            "google/protobuf/duration.proto" => {
                self.set_builtin(&format!("{pb}Duration"), "time.Duration", Some("time"));
            }
            "google/protobuf/timestamp.proto" => {
                self.set_builtin(&format!("{pb}Timestamp"), "time.Time", Some("time"));
            }
            "google/protobuf/any.proto" => {
                self.set_builtin(&format!("{pb}Any"), "{\n\t\"@type\": string\n}", None);
            }
            "google/protobuf/wrappers.proto" => {
                for (from, to) in [
                    ("DoubleValue", "float"),
                    ("FloatValue", "float"),
                    ("Int64Value", "int64"),
                    ("UInt64Value", "uint64"),
                    ("Int32Value", "int32"),
                    ("UInt32Value", "uint32"),
                    ("BoolValue", "bool"),
                    ("StringValue", "string"),
                    ("BytesValue", "bytes"),
                ] {
                    self.set_builtin(&format!("{pb}{from}"), &format!("null | {to}"), None);
                }
            }
            _ => return false,
        }
        true
    }

    /// Go's `doImport`: the symbols of an imported file, under every suffix of its package
    /// that the current package does not share.
    fn import(&mut self, file: &str) -> R<()> {
        if self.builtin(file) {
            return Ok(());
        }
        let paths = self.x.cfg.paths.clone();
        let Some(found) = paths
            .iter()
            .map(|p| join(p, file))
            .find(|f| (self.x.read)(f).is_some())
        else {
            return Err(format!("could not find import {file:?}"));
        };
        let i = self.x.parse(&found)?;
        let pkg_name = self.x.cfg.pkg_name.clone();
        let imp = &mut self.x.convs[i];
        let imp_path = imp.qualified_import_path();
        let imp_short = imp.short_name(&pkg_name);
        let symbols: Vec<String> = imp.symbols.iter().cloned().collect();
        let mut pkg_ns: Vec<String> = split_pkg(&imp.proto_pkg);
        let mut cur_ns: Vec<String> = split_pkg(&self.conv.proto_pkg);
        let same = imp_path == self.conv.qualified_import_path();
        loop {
            for k in &symbols {
                let r = if pkg_ns.is_empty() {
                    k.clone()
                } else {
                    format!("{}.{k}", pkg_ns.join("."))
                };
                let first = k.split('.').next().unwrap_or("");
                self.scope[0].entry(r).or_insert_with(|| {
                    if same {
                        Mapping {
                            text: format!("#{first}"),
                            import: None,
                        }
                    } else {
                        Mapping {
                            text: format!("{imp_short}.#{first}"),
                            import: Some(imp_path.clone()),
                        }
                    }
                });
            }
            if pkg_ns.is_empty() || cur_ns.is_empty() || pkg_ns[0] != cur_ns[0] {
                return Ok(());
            }
            pkg_ns.remove(0);
            cur_ns.remove(0);
        }
    }

    /// Go's `resolve`: the CUE type for proto type `name`.
    fn resolve(&mut self, name: &str) -> R<String> {
        if let Some(t) = scalar(name) {
            return Ok(t.to_owned());
        }
        let (name, scopes) = match name.strip_prefix('.') {
            Some(n) => (n, 1),
            None => (name, self.scope.len()),
        };
        let mut i = 0;
        while i < name.len() {
            i = name[i..].find('.').map_or(name.len(), |k| i + k);
            let mut cur = &name[..i];
            let prefix = format!("{}.", self.conv.proto_pkg);
            if let Some(local) = cur.strip_prefix(&prefix) {
                cur = local;
            }
            let found = self.scope[..scopes].iter().rev().find_map(|s| s.get(cur));
            if let Some(m) = found {
                let mut text = m.text.clone();
                if let Some(imp) = m.import.clone()
                    && !self.imports.contains(&imp)
                {
                    self.imports.push(imp);
                }
                for seg in name[i..].split('.').skip(1) {
                    let _ = write!(text, ".#{seg}");
                }
                return Ok(text);
            }
            i += 1;
        }
        Err(format!("name {name:?} not found"))
    }

    fn message(&mut self, m: &Message) -> R<()> {
        self.path.push(m.name.clone());
        self.add_names(&m.elems)?;
        self.w.decl(true, &lines(m.doc.as_ref()));
        let _ = write!(self.w.out, "#{}: ", m.name);
        self.w.open();
        for e in &m.elems {
            self.message_field(e)?;
        }
        self.w.close();
        self.scope.pop();
        self.path.pop();
        Ok(())
    }

    fn message_field(&mut self, e: &Elem) -> R<()> {
        match e {
            Elem::Comment(c) => {
                let ls = lines(Some(c));
                self.w.decl(false, &ls);
                let n = self.w.out.trim_end_matches('\t').len();
                self.w.out.truncate(n.saturating_sub(1));
            }
            Elem::Field(f) | Elem::Map(f) => self.field(f, false)?,
            Elem::Enum(m) => self.enumeration(m)?,
            Elem::Message(m) => self.message(m)?,
            Elem::Oneof(m) => self.oneof(m)?,
            Elem::Option(o) => {
                self.w.decl(false, &lines(o.doc.as_ref()));
                let opt = format!("@protobuf(option {}={})", o.name, o.value.source);
                self.w.out.push_str(&opt);
                self.w.line_comment(o.inline.as_ref());
            }
            _ => {}
        }
        Ok(())
    }

    /// Go's `parseField` (and the map case of `messageField`).
    fn field(&mut self, f: &Field, oneof: bool) -> R<()> {
        self.path.push(f.name.clone());
        let name = label_name(&f.name);
        let typ = self.resolve(&f.typ)?;
        let (mut tags, value) = if let Some(key) = &f.key {
            let mut t = format!("{},map[{key}]{}", f.seq, f.typ);
            if f.name != name {
                let _ = write!(t, ",{}", f.name);
            }
            (t, format!("{{[string]: {typ}}}"))
        } else {
            let mut t = format!("{},{}", f.seq, f.typ);
            if f.name != name {
                let _ = write!(t, ",name={}", f.name);
            }
            let v = if f.repeated {
                format!("[...{typ}]")
            } else {
                typ
            };
            (t, v)
        };
        let (required, constraints) = options(&f.options, &mut tags);
        let mark = if oneof || required { "" } else { "?" };
        self.w.decl(false, &lines(f.doc.as_ref()));
        let _ = write!(self.w.out, "{name}{mark}: {value} @protobuf({tags})");
        self.w.line_comment(f.inline.as_ref());
        for (c, required) in constraints {
            self.w.decl(false, &[]);
            let mark = if required { "" } else { "?" };
            let _ = write!(self.w.out, "{name}{mark}: {c}");
        }
        self.path.pop();
        Ok(())
    }

    /// Go's `oneOf`: `{} | {a: ...} | {b: ...}`.
    fn oneof(&mut self, m: &Message) -> R<()> {
        self.w.decl(false, &lines(m.doc.as_ref()));
        self.w.out.push_str("{}");
        for e in &m.elems {
            if matches!(e, Elem::Comment(_) | Elem::Other) {
                continue;
            }
            self.w.out.push_str(" | ");
            self.w.open();
            match e {
                Elem::Field(f) => self.field(f, true)?,
                e => self.message_field(e)?,
            }
            self.w.close();
        }
        Ok(())
    }

    /// Go's `enum`: the enum as a disjunction, its values (`int` mode) and the value map.
    fn enumeration(&mut self, m: &Message) -> R<()> {
        let values: Vec<&parser::EnumValue> = m
            .elems
            .iter()
            .filter_map(|e| match e {
                Elem::Value(v) => Some(v),
                _ => None,
            })
            .collect();
        if values.is_empty() {
            return Err("empty enum".to_owned());
        }
        let mode = self.x.cfg.enum_mode.clone();
        if !matches!(mode.as_str(), "" | "int" | "json") {
            return Err(format!("unknown enum mode {mode:?}"));
        }
        self.path.push(m.name.clone());
        self.add_names(&m.elems)?;
        let in_struct = !self.w.first.is_empty();
        self.w.decl(in_struct, &lines(m.doc.as_ref()));
        let _ = write!(self.w.out, "#{}:", m.name);
        let d = self.w.depth;
        let mut last_single = false;
        for (k, v) in values.iter().enumerate() {
            if mode == "int" {
                self.w.out.push_str(if k == 0 { "\n" } else { " |\n" });
                self.w.indent(d + if k == 0 { 1 } else { 2 });
                let _ = write!(self.w.out, "#{}", v.name);
                continue;
            }
            let single = v.doc.is_none() && v.inline.is_none();
            if k > 0 {
                self.w.out.push_str(" |");
            }
            if k > 0 && single && last_single {
                self.w.out.push('\n');
                self.w.indent(d + 1);
            } else {
                self.w.out.push(' ');
            }
            if single {
                let _ = write!(self.w.out, "{{{:?}, #enumValue: {}}}", v.name, v.value);
            } else {
                self.w.out.push_str("{\n");
                for l in lines(v.doc.as_ref()) {
                    self.w.indent(d + 1);
                    let _ = writeln!(self.w.out, "{l}");
                }
                self.w.indent(d + 1);
                let _ = write!(self.w.out, "{:?}", v.name);
                self.w.line_comment(v.inline.as_ref());
                self.w.out.push('\n');
                self.w.indent(d + 1);
                let _ = writeln!(self.w.out, "#enumValue: {}", v.value);
                self.w.indent(d);
                self.w.out.push('}');
            }
            last_single = single;
        }
        if mode == "int" {
            for (k, v) in values.iter().enumerate() {
                self.w.decl(k == 0, &lines(v.doc.as_ref()));
                let _ = write!(self.w.out, "#{}: {}", v.name, v.value);
                self.w.line_comment(v.inline.as_ref());
            }
        }
        self.w.decl(true, &[]);
        let _ = write!(self.w.out, "#{}_value: ", m.name);
        if let [v] = values.as_slice() {
            let _ = write!(self.w.out, "{}: {}", label(&v.name), v.value);
        } else {
            self.w.open();
            for v in &values {
                self.w.decl(false, &[]);
                let _ = write!(self.w.out, "{}: {}", label(&v.name), v.value);
            }
            self.w.close();
        }
        // Go never pops the scope of an enum's names.
        self.path.pop();
        Ok(())
    }
}

fn split_pkg(p: &str) -> Vec<String> {
    if p.is_empty() {
        Vec::new()
    } else {
        p.split('.').map(str::to_owned).collect()
    }
}

/// Go's `optionParser.parse`: the tags of the options, whether the field is required, and
/// `(cue.val)` constraints with whether each is required.
fn options(opts: &[Opt], tags: &mut String) -> (bool, Vec<(String, bool)>) {
    let mut required = false;
    let mut constraints = Vec::new();
    for o in opts {
        match o.name.as_str() {
            "(cue.opt).required" => required = true,
            "(cue.val)" => constraints.push((o.value.source.clone(), required)),
            "(google.api.field_behavior)" => required |= o.value.source == "REQUIRED",
            _ => {
                let source = o.value.repr();
                tags.push(',');
                tags.push_str(&if source == "true" {
                    quote_option(&o.name)
                } else {
                    quote_option(&format!("{}={source}", o.name))
                });
            }
        }
    }
    (required, constraints)
}

#[cfg(test)]
mod tests {
    #[test]
    fn names() {
        assert_eq!(super::label_name("string_map_value"), "stringMapValue");
        assert_eq!(
            super::quote_option("json_name=\"cc\""),
            "#\"json_name=\"cc\"\"#"
        );
        assert_eq!(super::quote_option("deprecated"), "deprecated");
    }
}
