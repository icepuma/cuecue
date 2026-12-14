//! Go's `internal/encoding/gotypes`: Go type definitions from the definitions of CUE
//! packages (`cue exp gengotypes`).

mod goexpr;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use cuecue::{ArgOptions, Context, Diagnostic, Error, Instance, Kind, Op, SrcKind, Value};
use cuecue_format::{Node, NodeId};
use cuecue_load::parse_attr;
use cuecue_syntax::version;

use crate::SourceFile;
use crate::astinternal::start_pos;

fn error(msg: impl Into<String>) -> Error {
    Error {
        diagnostics: vec![Diagnostic {
            path: String::new(),
            msg: msg.into(),
            positions: Vec::new(),
            primary: false,
            help: None,
            incomplete: false,
        }],
    }
}

/// A quoted string's value (Go's `strconv.Unquote`).
fn unquote(s: &str) -> Option<String> {
    cuecue_syntax::literal::unquote(s).ok()?.into_string().ok()
}

/// Go's `ast.ImportPath`, as `gotypes` uses it.
struct ImportPath {
    path: String,
    version: String,
    qualifier: String,
    explicit: bool,
}

fn is_valid_ident(s: &str) -> bool {
    let s = s
        .strip_prefix('#')
        .or_else(|| s.strip_prefix("_#"))
        .unwrap_or(s);
    let mut cs = s.chars();
    cs.next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        && cs.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

fn implied_qualifier(path: &str) -> String {
    let q = path.rsplit('/').next().unwrap_or(path);
    if !is_valid_ident(q) || q.starts_with('#') || q == "_" {
        return String::new();
    }
    q.to_owned()
}

impl ImportPath {
    fn parse(p: &str) -> ImportPath {
        let mut ip = ImportPath {
            path: p.to_owned(),
            version: String::new(),
            qualifier: String::new(),
            explicit: false,
        };
        if let Some(i) = p.rfind(['/', ':'])
            && p.as_bytes()[i] == b':'
        {
            ip.path = if i == 0 {
                ".".to_owned()
            } else {
                p[..i].to_owned()
            };
            p[i + 1..].clone_into(&mut ip.qualifier);
            ip.explicit = true;
        }
        if let Some((path, v)) = ip.path.split_once('@')
            && !v.is_empty()
        {
            ip.version = v.to_owned();
            ip.path = path.to_owned();
        }
        if !ip.explicit {
            ip.qualifier = implied_qualifier(&ip.path);
        }
        ip
    }

    fn unqualified(mut self) -> ImportPath {
        self.qualifier.clear();
        self.explicit = false;
        self
    }

    fn string(&self) -> String {
        let need = self.explicit
            || (!self.qualifier.is_empty() && implied_qualifier(&self.path) != self.qualifier);
        let mut s = self.path.clone();
        if !self.version.is_empty() {
            s.push('@');
            s.push_str(&self.version);
        }
        if need {
            s.push(':');
            s.push_str(&self.qualifier);
        }
        s
    }
}

/// A `@go(...)` attribute (Go's `cue.Attribute`); absent, every lookup fails.
struct GoAttr(Option<cuecue_load::ParsedAttr>);

impl GoAttr {
    fn new(body: Option<String>) -> GoAttr {
        GoAttr(body.map(|b| parse_attr(&b)))
    }

    /// Go's `Attribute.String(pos)`, empty on error.
    fn string(&self, pos: usize) -> String {
        let Some(a) = &self.0 else {
            return String::new();
        };
        if a.err.is_some() {
            return String::new();
        }
        a.fields.get(pos).map_or_else(String::new, |f| {
            if f.key.is_some() {
                f.text.clone()
            } else {
                f.value.clone()
            }
        })
    }

    /// Go's `Attribute.Lookup(pos, key)`: the value and whether it was found.
    fn lookup(&self, pos: usize, key: &str) -> (String, bool) {
        match self.0.as_ref().map(|a| a.lookup(pos, key)) {
            Some(Ok(Some(v))) => (v.to_owned(), true),
            _ => (String::new(), false),
        }
    }
}

/// Go's `goValueAttr`: the first `@go` attribute of the field or its struct.
fn go_value_attr(ctx: &mut Context, v: Value) -> GoAttr {
    GoAttr::new(
        ctx.value_attributes(v)
            .into_iter()
            .find(|a| a.name == "go")
            .map(|a| a.body),
    )
}

#[derive(Clone, Copy, Default)]
struct Facts {
    is_type_override: bool,
    is_nillable: bool,
}

struct Def {
    in_progress: bool,
    facts: Facts,
    src: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Optional {
    Zero,
    Nillable,
}

/// A field's doc comment groups and their lines.
type FieldDocs = Vec<(NodeId, Vec<String>)>;

/// Doc comments read from the source files, by file and field offset.
#[derive(Default)]
struct Docs {
    srcs: HashMap<String, (String, Option<String>)>,
    /// Per file: per field offset, its doc comment groups (Go's `ExtractDoc` of a field).
    fields: HashMap<String, HashMap<u32, FieldDocs>>,
}

impl Docs {
    fn add(&mut self, inst: &Instance) {
        for f in &inst.files {
            self.srcs
                .entry(f.path.clone())
                .or_insert_with(|| (f.src.clone(), f.language_version.clone()));
        }
        for (_, imp) in &inst.imports {
            if !imp.files.iter().all(|f| self.srcs.contains_key(&f.path)) {
                self.add(imp);
            }
        }
    }

    fn field(&mut self, file: &str, offset: u32) -> &[(NodeId, Vec<String>)] {
        if !self.fields.contains_key(file) {
            let mut m = HashMap::new();
            if let Some((src, v)) = self.srcs.get(file)
                && let Ok(sf) =
                    SourceFile::parse(src, Some(v.as_deref().unwrap_or(version::LATEST)))
            {
                let t = &sf.tree;
                let docs = cuecue_format::doc_comments(t, sf.root);
                for (&f, groups) in &docs {
                    let Some(off) = start_pos(t, f).offset() else {
                        continue;
                    };
                    let mut gs = groups.clone();
                    // Trailing or dangling doc comments carried with the field.
                    for &cg in t.comments(f) {
                        if t.cg_doc(cg) && t.cg_position(cg) != 0 && !gs.contains(&cg) {
                            gs.push(cg);
                        }
                    }
                    let lines = gs
                        .into_iter()
                        .map(|cg| {
                            let ls = t.cg_list(cg).iter().map(|c| t.text(c.text).to_owned());
                            (cg, ls.collect())
                        })
                        .collect();
                    if matches!(t.node(f), Node::Field(_)) {
                        m.insert(off, lines);
                    }
                }
            }
            self.fields.insert(file.to_owned(), m);
        }
        self.fields[file].get(&offset).map_or(&[], Vec::as_slice)
    }

    /// Go's `Value.Doc`: the doc comment groups of the declarations of `v`.
    fn of(&mut self, ctx: &mut Context, v: Value) -> Vec<Vec<String>> {
        let mut seen: HashSet<(String, NodeId)> = HashSet::new();
        let mut out = Vec::new();
        for info in ctx.leaf_conjuncts(v) {
            let Some(src) = info.field else { continue };
            if src.kind != SrcKind::Field {
                continue;
            }
            for (cg, lines) in self.field(&src.file, src.offset).to_vec() {
                if seen.insert((src.file.clone(), cg)) {
                    out.push(lines);
                }
            }
        }
        out
    }
}

/// Go's `emitDocs`.
fn emit_docs(out: &mut String, groups: &[Vec<String>]) {
    for (i, g) in groups.iter().enumerate() {
        if i > 0 {
            out.push_str("//\n");
        }
        for l in g {
            out.push_str(l);
            out.push('\n');
        }
    }
}

/// Go's `selectorName` of a selector as a reference path holds it.
fn selector_name(sel: &str) -> String {
    if sel.starts_with('"') {
        return unquote(sel).unwrap_or_else(|| sel.to_owned());
    }
    sel.trim_end_matches(['?', '!']).to_owned()
}

fn is_definition(name: &str) -> bool {
    name.starts_with('#') || name.starts_with("_#")
}

/// Go's `goNameFromPath`.
fn go_name_from_path(path: &[String], defs_only: bool) -> String {
    let mut export = true;
    let mut sb = String::new();
    for (i, sel) in path.iter().enumerate() {
        if defs_only && !is_definition(sel) {
            return String::new();
        }
        if i > 0 {
            sb.push('_');
        }
        let name = selector_name(sel);
        let s = match name.strip_prefix('_') {
            Some(r) => {
                export = false;
                r
            }
            None => &name,
        };
        let s = s.strip_prefix('#').unwrap_or(s);
        for (j, r) in s.chars().enumerate() {
            if r.is_alphabetic() {
                sb.push(r);
            } else if r.is_numeric() {
                if j == 0 {
                    sb.push('F');
                }
                sb.push(r);
            } else {
                sb.push('_');
            }
        }
    }
    if export && let Some(first) = sb.chars().next() {
        let rest = &sb[first.len_utf8()..];
        return first.to_uppercase().chain(rest.chars()).collect();
    }
    sb
}

/// The Go package name of an instance (Go's `goPkgNameForInstance`).
fn go_pkg_name(
    ctx: &mut Context,
    import_path: &str,
    pkg_name: &str,
    root: Option<Value>,
    aliases: Option<&HashMap<String, String>>,
) -> String {
    if let Some(root) = root {
        let s = go_value_attr(ctx, root).string(0);
        if !s.is_empty() {
            return s;
        }
    }
    if let Some(a) = aliases.and_then(|a| a.get(import_path)) {
        return a.clone();
    }
    pkg_name.to_owned()
}

/// The package name of a loaded instance (Go's `build.Instance.PkgName`).
fn pkg_name(inst: &Instance) -> &str {
    if inst.package == "_" {
        ""
    } else {
        &inst.package
    }
}

/// Go's `gatherImportAliases`.
fn gather_import_aliases(inst: &Instance) -> Result<HashMap<String, String>, Error> {
    let mut aliases = HashMap::new();
    let mut tracked: HashMap<String, usize> = HashMap::new();
    let mut explicit = Vec::new();
    for f in &inst.files {
        let ast = &f.parsed.ast;
        let file = &ast.file;
        for spec in &ast[file.imports] {
            let lit = &f.src[spec.path.start as usize..spec.path.end as usize];
            let path = unquote(lit).ok_or_else(|| error(format!("invalid import path {lit}")))?;
            match spec.name {
                None => {
                    let q = ImportPath::parse(&path).qualifier;
                    if q.is_empty() {
                        return Err(error(format!(
                            "could not find an imported package qualifier: {path:?}"
                        )));
                    }
                    *tracked.entry(q).or_default() += 1;
                }
                Some(n) => {
                    let alias = ast.name(n.name).to_owned();
                    explicit.push((path, alias));
                }
            }
        }
    }
    for (path, alias) in explicit {
        let a = match tracked.get(&alias) {
            Some(n) => format!("{alias}{n}"),
            None => alias.clone(),
        };
        aliases.insert(path, a);
        *tracked.entry(alias).or_default() += 1;
    }
    Ok(aliases)
}

/// Go's `preambleAttrsError`.
fn preamble_attrs_error(ctx: &Context, insts: &[Instance]) -> Result<(), Error> {
    let mut diags = Vec::new();
    for inst in insts {
        for f in &inst.files {
            let ast = &f.parsed.ast;
            let file = &ast.file;
            // The preamble ends after the package clause and the last import.
            let mut end = file.package.map_or(0, |p| p.span.end);
            if let Some(last) = ast[file.imports].last() {
                end = end.max(last.span.end);
            }
            for a in &ast[file.attrs] {
                if a.span.start < end && a.name(&f.src) == "go" {
                    let (line, col) = line_col(&f.src, a.span.start);
                    diags.push(Diagnostic {
                        path: String::new(),
                        msg: "@go attribute must follow the package clause and imports".to_owned(),
                        positions: vec![format!("{}:{line}:{col}", ctx.display(&f.path))],
                        primary: true,
                        help: None,
                        incomplete: false,
                    });
                }
            }
        }
    }
    if diags.is_empty() {
        Ok(())
    } else {
        Err(Error { diagnostics: diags })
    }
}

fn line_col(src: &str, off: u32) -> (usize, usize) {
    let before = &src[..off as usize];
    let line = before.matches('\n').count() + 1;
    let col = before.len() - before.rfind('\n').map_or(0, |i| i + 1) + 1;
    (line, col)
}

/// The instances reachable through imports, by key.
fn collect_imports(inst: &Instance, out: &mut HashMap<String, Arc<Instance>>) {
    for (_, imp) in &inst.imports {
        if let std::collections::hash_map::Entry::Vacant(e) = out.entry(imp.key()) {
            e.insert(Arc::clone(imp));
            collect_imports(imp, out);
        }
    }
}

struct Generator<'d> {
    defs: Vec<Def>,
    by_path: HashMap<String, usize>,
    cur: usize,
    import_path: String,
    emit_defs: Vec<Vec<String>>,
    /// Go's `importCuePkgAsGoPkg`: imported CUE packages by import path, as Go packages.
    import_go: BTreeMap<String, String>,
    root: Value,
    import_aliases: HashMap<String, String>,
    /// The packages the instance imports, directly or not, by key.
    deps: HashMap<String, Arc<Instance>>,
    dep_roots: HashMap<String, Value>,
    docs: &'d mut Docs,
}

/// Go's `WriteFunc`: writes an instance's generated Go source.
pub type WriteFn<'a> = dyn FnMut(&Instance, &[u8]) -> Result<(), Error> + 'a;

/// Go's `Generate`: for each instance and the imported ones its types refer to, the Go
/// source passed to `write`.
///
/// # Errors
///
/// Invalid instances, misplaced `@go` attributes, unparsable `@go` types, and errors of
/// `write`.
pub fn generate(
    ctx: &mut Context,
    insts: Vec<Instance>,
    write: &mut WriteFn<'_>,
) -> Result<(), Error> {
    preamble_attrs_error(ctx, &insts)?;
    let mut docs = Docs::default();
    for i in &insts {
        docs.add(i);
    }
    let mut done: HashSet<String> = HashSet::new();
    let mut pkg_names_by_dir: HashMap<String, String> = HashMap::new();
    let mut types: (Vec<Def>, HashMap<String, usize>) = (Vec::new(), HashMap::new());
    let mut queue: std::collections::VecDeque<Instance> = insts.into();
    while let Some(inst) = queue.pop_front() {
        if !done.insert(inst.key()) {
            continue;
        }
        let built = ctx.build_instances(vec![inst.clone()], &ArgOptions::default())?;
        let Some(root) = built.values.first().map(|s| s.value) else {
            continue;
        };
        ctx.validate(root, false)?;
        let mut deps = HashMap::new();
        collect_imports(&inst, &mut deps);
        let mut g = Generator {
            defs: std::mem::take(&mut types.0),
            by_path: std::mem::take(&mut types.1),
            cur: 0,
            import_path: inst.import_path.clone(),
            emit_defs: Vec::new(),
            import_go: BTreeMap::new(),
            root,
            import_aliases: gather_import_aliases(&inst)?,
            deps,
            dep_roots: HashMap::new(),
            docs: &mut docs,
        };
        for f in ctx.fields(root) {
            if !f.is_definition() || f.is_hidden() || f.optional || f.required {
                continue;
            }
            g.gen_def(ctx, vec![f.selector.clone()], f.value)?;
        }
        for (_, imp) in &inst.imports {
            if !done.contains(&imp.key())
                && g.import_go
                    .get(&imp.import_path)
                    .is_some_and(|s| !s.is_empty())
            {
                queue.push_back((**imp).clone());
            }
        }

        let mut buf = String::from("// Code generated by \"cue exp gengotypes\"; DO NOT EDIT.\n\n");
        let go_pkg = go_pkg_name(ctx, &inst.import_path, pkg_name(&inst), Some(root), None);
        if go_pkg.is_empty() {
            return Err(error(
                "cannot generate Go types without a package name; add a CUE package clause or a @go package attribute",
            ));
        }
        match pkg_names_by_dir.get(&inst.dir) {
            Some(prev) if *prev != go_pkg => {
                return Err(error(format!(
                    "cannot generate two Go packages in one directory; {prev} and {go_pkg}"
                )));
            }
            _ => {
                pkg_names_by_dir.insert(inst.dir.clone(), go_pkg.clone());
            }
        }
        let _ = write!(buf, "package {go_pkg}\n\n");
        let mut imported: Vec<&String> = g.import_go.values().collect();
        imported.sort();
        imported.dedup();
        if !imported.is_empty() {
            buf.push_str("import (\n");
            for path in imported {
                match g.import_aliases.get(path) {
                    Some(alias) => {
                        let _ = writeln!(buf, "\t{alias} {path:?}");
                    }
                    None => {
                        let _ = writeln!(buf, "\t{path:?}");
                    }
                }
            }
            buf.push_str(")\n");
        }
        for path in std::mem::take(&mut g.emit_defs) {
            let qpath = g.qualified(&path);
            let val = ctx.lookup(root, &path.join("."));
            let mut go_name = go_name_from_path(&path, true);
            if go_name.is_empty() {
                return Err(error(format!("unexpected path in emitDefs: {qpath:?}")));
            }
            if let Some(val) = val {
                let s = go_value_attr(ctx, val).string(0);
                if s == "-" {
                    continue;
                }
                if !s.is_empty() {
                    go_name = s;
                }
                let groups = g.docs.of(ctx, val);
                emit_docs(&mut buf, &groups);
            }
            let _ = write!(buf, "type {go_name} ");
            let Some(&d) = g.by_path.get(&qpath) else {
                return Err(error(format!("expected type in generatedTypes: {qpath:?}")));
            };
            let def = &g.defs[d];
            if def.in_progress {
                return Err(error(format!(
                    "unexpected in-progress type in generatedTypes: {qpath:?}"
                )));
            }
            if def.src.is_empty() {
                return Err(error(format!(
                    "unexpected empty type in generatedTypes: {qpath:?}"
                )));
            }
            buf.push_str(&def.src);
            buf.push_str("\n\n");
        }
        types = (std::mem::take(&mut g.defs), std::mem::take(&mut g.by_path));
        let formatted = match crate::go::format::source(buf.as_bytes()) {
            Ok(f) => f,
            Err(e) => {
                // Go shows the generated code with line numbers to locate the syntax error.
                let mut dump = format!("-- {} --\n", go_import_path(&inst));
                for (i, line) in buf.split('\n').enumerate() {
                    let _ = writeln!(dump, "{:>4}: {line}", format!(" {}", i + 1));
                }
                dump.push_str("\n--\n");
                let _ = std::io::Write::write_all(&mut std::io::stderr(), dump.as_bytes());
                return Err(error(e.to_string()));
            }
        };
        write(&inst, &formatted)?;
    }
    Ok(())
}

impl Generator<'_> {
    /// Go's `qualifiedPath`.
    fn qualified(&self, path: &[String]) -> String {
        format!("{} {}", self.import_path, path.join("."))
    }

    fn printf(&mut self, s: &str) {
        self.defs[self.cur].src.push_str(s);
    }

    /// Go's `genDef`.
    fn gen_def(
        &mut self,
        ctx: &mut Context,
        path: Vec<String>,
        val: Value,
    ) -> Result<usize, Error> {
        let qpath = self.qualified(&path);
        if let Some(&d) = self.by_path.get(&qpath) {
            return Ok(d);
        }
        self.emit_defs.push(path);
        let parent = self.cur;
        self.defs.push(Def {
            in_progress: true,
            facts: Facts::default(),
            src: String::new(),
        });
        let d = self.defs.len() - 1;
        self.by_path.insert(qpath, d);
        self.cur = d;
        let facts = self.emit_type(ctx, val, Optional::Zero)?;
        self.defs[d].facts = facts;
        self.defs[d].in_progress = false;
        self.cur = parent;
        Ok(d)
    }

    /// Go's `emitType`.
    fn emit_type(&mut self, ctx: &mut Context, val: Value, stg: Optional) -> Result<Facts, Error> {
        let mut facts = Facts::default();
        let attr = go_value_attr(ctx, val);
        let mut attr_type = attr.lookup(1, "type").0;
        if attr_type.is_empty() {
            let s = attr.string(1);
            if !s.contains('=') {
                attr_type = s;
            }
        }
        if !attr_type.is_empty() {
            let (expr, by_name) = goexpr::parse_type_expr(&attr_type)
                .map_err(|e| error(format!("cannot parse @go type expression: {e}")))?;
            for p in by_name.values() {
                self.import_go.insert(p.clone(), p.clone());
            }
            let mut pkgs = Vec::new();
            expr.packages(&mut pkgs);
            for p in pkgs {
                if !by_name.contains_key(&p) {
                    self.import_go.insert(p.clone(), p);
                }
            }
            self.printf(&expr.print());
            facts.is_type_override = true;
            return Ok(facts);
        }
        if let Some(f) = self.emit_type_reference(ctx, val)? {
            return Ok(f);
        }
        let k = ctx.incomplete_kind(val);
        match k {
            Kind::STRUCT => {
                if let Some(elem) = ctx.any_field(val) {
                    facts.is_nillable = true;
                    self.printf("map[string]");
                    self.emit_type(ctx, elem, stg)?;
                    return Ok(facts);
                }
                if ctx.expr(val).0 == Op::Or {
                    facts.is_nillable = true;
                    self.printf("map[string]any");
                    return Ok(facts);
                }
                self.printf("struct {\n");
                for f in ctx.fields(val) {
                    if f.is_hidden() || f.is_definition() {
                        continue;
                    }
                    let cue_name = f.name.clone();
                    let groups = self.docs.of(ctx, f.value);
                    let mut d = String::new();
                    emit_docs(&mut d, &groups);
                    self.printf(&d);
                    let mut go_name = go_name_from_path(std::slice::from_ref(&f.selector), false);
                    let attr = GoAttr::new(ctx.attribute(f.value, "go"));
                    let s = attr.string(0);
                    if s == "-" {
                        continue;
                    }
                    if !s.is_empty() {
                        go_name = s;
                    }
                    let optional = f.optional;
                    let mut stg = stg;
                    match attr.lookup(1, "optional") {
                        (s, _) if s == "zero" => stg = Optional::Zero,
                        (s, _) if s == "nillable" => stg = Optional::Nillable,
                        (s, true) => {
                            return Err(error(format!("unknown optional strategy {s:?}")));
                        }
                        _ => {}
                    }
                    if cue_name.contains(['\\', '"', '`', ',', '\n']) {
                        self.printf(&format!(
                            "// CUE field {cue_name:?}: encoding/json does not support this field name\n\n"
                        ));
                        continue;
                    }
                    self.printf(&format!("{go_name} "));
                    let ptr = self.defs[self.cur].src.len();
                    self.printf("*");
                    let cur = self.cur;
                    let ff = self.emit_type(ctx, f.value, stg)?;
                    if !use_pointer(ff, optional, stg) {
                        self.defs[cur].src.replace_range(ptr..=ptr, " ");
                    }
                    let omit = if optional { ",omitzero" } else { "" };
                    self.printf(&format!(" `json:\"{cue_name}{omit}\"`\n\n"));
                }
                self.printf("}");
            }
            Kind::LIST => {
                facts.is_nillable = true;
                self.printf("[]");
                match ctx.any_element(val) {
                    None => self.printf("any /* CUE closed list */"),
                    Some(elem) => {
                        self.emit_type(ctx, elem, stg)?;
                    }
                }
            }
            Kind::NULL => {
                facts.is_nillable = true;
                self.printf("*struct{} /* CUE null */");
            }
            Kind::BOOL => self.printf("bool"),
            Kind::INT => self.printf("int64"),
            Kind::FLOAT => self.printf("float64"),
            Kind::STRING => self.printf("string"),
            Kind::BYTES => {
                facts.is_nillable = true;
                self.printf("[]byte");
            }
            Kind::NUMBER => {
                facts.is_nillable = true;
                self.printf("any /* CUE number; int64 or float64 */");
            }
            Kind::TOP => {
                facts.is_nillable = true;
                self.printf("any /* CUE top */");
            }
            _ => {
                facts.is_nillable = true;
                if ctx.expr(val).0 == Op::Or {
                    self.printf(&format!("any /* CUE disjunction: {} */", k.name()));
                } else {
                    self.printf(&format!("any /* TODO: IncompleteKind: {} */", k.name()));
                }
            }
        }
        Ok(facts)
    }

    /// Go's `emitTypeReference`.
    fn emit_type_reference(
        &mut self,
        ctx: &mut Context,
        val: Value,
    ) -> Result<Option<Facts>, Error> {
        let mut found = None;
        for cand in ref_candidates(ctx, val) {
            if let Some(r) = ctx.reference(cand) {
                found = Some(r);
                break;
            }
        }
        let Some(r) = found else { return Ok(None) };
        let own = r.package.starts_with("main:");
        let dep = self.deps.get(&r.package).cloned();
        let (import_path, pkg) = match (&dep, own) {
            (_, true) => (self.import_path.clone(), String::new()),
            (Some(d), false) => (d.import_path.clone(), pkg_name(d).to_owned()),
            (None, false) => {
                let name = r
                    .package
                    .rsplit('/')
                    .next()
                    .unwrap_or(&r.package)
                    .to_owned();
                (r.package.clone(), name)
            }
        };
        let unqualified = ImportPath::parse(&import_path).unqualified().string();
        let mut defs_only = true;
        match format!("{unqualified}.{}", r.path.join(".")).as_str() {
            "time.Duration" => {
                self.printf("string /* CUE time.Duration */");
                return Ok(Some(Facts::default()));
            }
            "time.Time" => defs_only = false,
            _ => {}
        }
        let name = go_name_from_path(&r.path, defs_only);
        if name.is_empty() {
            return Ok(None);
        }
        let mut facts = Facts::default();
        let mut in_progress = false;
        if own {
            let Some(target) = ctx.lookup(self.root, &r.path.join(".")) else {
                return Ok(None);
            };
            let d = self.gen_def(ctx, r.path.clone(), target)?;
            facts = self.defs[d].facts;
            in_progress = self.defs[d].in_progress;
        } else {
            self.import_go.insert(import_path.clone(), unqualified);
        }
        if in_progress && !facts.is_nillable {
            self.printf("*");
            facts.is_nillable = true;
        }
        if !own {
            let root = match &dep {
                Some(d) => Some(self.dep_root(ctx, d)?),
                None => None,
            };
            let p = go_pkg_name(ctx, &import_path, &pkg, root, Some(&self.import_aliases));
            self.printf(&format!("{p}."));
        }
        self.printf(&name);
        Ok(Some(facts))
    }

    /// The value of an imported instance (Go's `root.BuildInstance()` as a value).
    fn dep_root(&mut self, ctx: &mut Context, d: &Arc<Instance>) -> Result<Value, Error> {
        if let Some(&v) = self.dep_roots.get(&d.key()) {
            return Ok(v);
        }
        let built = ctx.build_instances(vec![(**d).clone()], &ArgOptions::default())?;
        let v = built
            .values
            .first()
            .map(|s| s.value)
            .ok_or_else(|| error("imported package has no value"))?;
        self.dep_roots.insert(d.key(), v);
        Ok(v)
    }
}

/// Go's `refCandidates`.
fn ref_candidates(ctx: &mut Context, val: Value) -> Vec<Value> {
    let (op, args) = ctx.expr(val);
    if op != Op::And {
        return vec![val];
    }
    args.into_iter().filter(|&a| ctx.subsumes(a, val)).collect()
}

/// Go's `usePointer`.
fn use_pointer(facts: Facts, optional: bool, stg: Optional) -> bool {
    !facts.is_type_override && optional && stg == Optional::Nillable && !facts.is_nillable
}

/// Go's `defaultGenGoTypesWrite` file name: `cue_types_gen.go`, with the package name when
/// it is not implied by the import path.
pub fn default_file_name(inst: &Instance) -> String {
    let path = go_import_path(inst);
    let ip = ImportPath::parse(&path);
    let ip1 = ImportPath::parse(&ImportPath::parse(&path).unqualified().string());
    if ip.qualifier == ip1.qualifier {
        "cue_types_gen.go".to_owned()
    } else {
        format!("cue_types_{}_gen.go", pkg_name(inst))
    }
}

/// Go's `build.Instance.ImportPath`: files named on the command line have none; a package
/// named as an argument has its canonical path in a module, and only its qualifier (`:pkg`,
/// Go's `addImportQualifier` of an empty path) outside one; an imported package has the path
/// it is imported by.
fn go_import_path(inst: &Instance) -> String {
    if inst.display_path == "command-line-arguments" {
        return String::new();
    }
    if inst.id.is_empty() {
        return inst.import_path.clone();
    }
    if inst.module.is_some() {
        return inst.id.clone();
    }
    match pkg_name(inst) {
        "" => String::new(),
        p => format!(":{p}"),
    }
}
