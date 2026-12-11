//! `cue.mod/module.cue`: parsing (Go's `mod/modfile`), validation and formatting.
//!
//! Module files are data-only CUE, so they are read with a small literal reader over the
//! `cuecue-syntax` AST instead of the evaluator. The schema checks mirror
//! `mod/modfile/schema.cue` for each language version.

use crate::error::{Error, Result};
use crate::module::{self, Version, split_path_version};
use crate::semver;
use cuecue_syntax::{Ast, Constraint, Decl, ExprId, ExprKind, FileId, Label, UnaryOp, parse_file};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The CUE language version this crate implements (`cueversion.LanguageVersion`).
pub const LANGUAGE_VERSION: &str = "v0.18.0";

/// Schema versions defined in Go's `schema.cue`; the latest one not after the file's language
/// version applies.
const SCHEMA_VERSIONS: [&str; 3] = ["v0.8.0-alpha.0", "v0.9.0-alpha.0", "v0.17.0"];

/// A data-only CUE value as written in a module file.
#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Null,
    Bool(bool),
    /// A number, kept as its source text.
    Number(String),
    String(String),
    List(Vec<Lit>),
    /// Fields in order of first appearance; repeated fields are unified.
    Struct(Vec<(String, Lit)>),
}

impl Lit {
    fn get(&self, key: &str) -> Option<&Lit> {
        match self {
            Lit::Struct(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Lit::Null => "null",
            Lit::Bool(_) => "bool",
            Lit::Number(_) => "number",
            Lit::String(_) => "string",
            Lit::List(_) => "list",
            Lit::Struct(_) => "struct",
        }
    }

    /// Unifies two data values: structs merge field-wise, everything else must be equal.
    fn unify(&mut self, other: Lit, path: &str) -> Result<(), String> {
        match (self, other) {
            (Lit::Struct(a), Lit::Struct(b)) => {
                for (k, v) in b {
                    match a.iter_mut().find(|(k2, _)| *k2 == k) {
                        Some((_, old)) => old.unify(v, &format!("{path}.{k}"))?,
                        None => a.push((k, v)),
                    }
                }
                Ok(())
            }
            (a, b) if *a == b => Ok(()),
            (a, b) => Err(format!(
                "{}: conflicting values {} and {}",
                &path[1..],
                render_inline(a),
                render_inline(&b)
            )),
        }
    }
}

/// A dependency entry in `deps`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Dep {
    /// The minimum required version; empty when `v` is `null` or omitted.
    pub version: String,
    /// Whether this major version is the default for imports without a major version.
    pub default: bool,
    /// `replaceWith` (language version v0.17.0 and later).
    pub replace_with: String,
}

/// A parsed module file.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ModFile {
    /// The module path as written, with or without a major version.
    pub module: String,
    /// `language.version`.
    pub language: Option<String>,
    /// `source.kind` (`"self"` or `"git"`).
    pub source: Option<String>,
    /// Dependencies keyed by module path (normally with major version).
    pub deps: BTreeMap<String, Dep>,
    /// `custom`: tool-specific data, a struct of structs.
    pub custom: Option<Lit>,
}

impl ModFile {
    /// Parses a module file strictly, as for published modules: dependency keys need a major
    /// version (Go's `modfile.Parse`).
    pub fn parse(data: &[u8], filename: &str) -> Result<Self> {
        parse(data, filename, true)
    }

    /// Parses a module file leniently, as for the main module (`modfile.ParseNonStrict`).
    pub fn parse_non_strict(data: &[u8], filename: &str) -> Result<Self> {
        parse(data, filename, false)
    }

    /// The module path with major version (`@v0` added if absent), or `""`.
    pub fn qualified_module(&self) -> String {
        if self.module.contains('@') || self.module.is_empty() {
            self.module.clone()
        } else {
            format!("{}@v0", self.module)
        }
    }

    /// The major version of the module, e.g. `v0`.
    pub fn major_version(&self) -> String {
        split_path_version(&self.qualified_module()).1.to_owned()
    }

    /// The dependency versions, sorted by path then version.
    pub fn dep_versions(&self) -> Vec<Version> {
        let mut v: Vec<Version> = self
            .deps
            .iter()
            .filter_map(|(m, d)| Version::new(m, &d.version).ok())
            .collect();
        v.sort_by(Version::compare);
        v
    }

    /// Default major versions by base path: the main module's own, plus dependencies marked
    /// `default: true`.
    pub fn default_major_versions(&self) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        let q = self.qualified_module();
        if let (base, major, true) = split_path_version(&q) {
            m.insert(base.to_owned(), major.to_owned());
        }
        for (path, dep) in &self.deps {
            if dep.default
                && let Ok(v) = Version::new(path, &dep.version)
            {
                m.insert(
                    v.base_path().to_owned(),
                    semver::major(v.version()).to_owned(),
                );
            }
        }
        m
    }

    /// The dependency (or main module) that an import path would come from, considering default
    /// major versions (`ModuleForImportPath`). Does not check that the package exists.
    pub fn module_for_import(&self, import_path: &str) -> Option<Version> {
        let ip = module::ImportPath::parse(import_path);
        let defaults = self.default_major_versions();
        let main = self.qualified_module();
        let mut prefix = ip.path.as_str();
        loop {
            let major = if ip.version.is_empty() {
                defaults.get(prefix).map_or("", String::as_str)
            } else {
                &ip.version
            };
            if !major.is_empty() {
                let mpath = format!("{prefix}@{major}");
                if mpath == main {
                    return Version::new(&mpath, "").ok();
                }
                if let Some(d) = self.deps.iter().find_map(|(k, d)| {
                    Version::new(k, &d.version)
                        .ok()
                        .filter(|v| v.path() == mpath)
                }) {
                    return Some(d);
                }
            }
            prefix = &prefix[..prefix.rfind('/')?];
        }
    }

    /// Formats the file the way `cue mod tidy` writes it (`modfile.Format`).
    pub fn format(&self) -> String {
        let mut top = Vec::new();
        top.push(("module".to_owned(), Lit::String(self.module.clone())));
        if let Some(v) = &self.language {
            top.push((
                "language".to_owned(),
                Lit::Struct(vec![("version".into(), Lit::String(v.clone()))]),
            ));
        }
        if let Some(k) = &self.source {
            top.push((
                "source".to_owned(),
                Lit::Struct(vec![("kind".into(), Lit::String(k.clone()))]),
            ));
        }
        if !self.deps.is_empty() {
            let deps = self
                .deps
                .iter()
                .map(|(path, d)| {
                    let mut f = vec![("v".to_owned(), Lit::String(d.version.clone()))];
                    if d.default {
                        f.push(("default".into(), Lit::Bool(true)));
                    }
                    if !d.replace_with.is_empty() {
                        f.push(("replaceWith".into(), Lit::String(d.replace_with.clone())));
                    }
                    (path.clone(), Lit::Struct(f))
                })
                .collect();
            top.push(("deps".to_owned(), Lit::Struct(deps)));
        }
        if let Some(c) = &self.custom {
            top.push(("custom".to_owned(), sorted(c)));
        }
        let mut lines = Vec::new();
        for (k, v) in &top {
            emit_field(&mut lines, 0, quote_label(k), 1, v);
        }
        render_lines(&lines)
    }

    /// Validates derived invariants (`File.init`).
    fn init(&self, strict: bool) -> Result<(), String> {
        let (main_path, main_major) = match split_path_version(&self.module) {
            (path, major, true) => {
                if semver::major(major) != major {
                    return Err(format!(
                        "module path {} should contain the major version only",
                        self.module
                    ));
                }
                (path, major)
            }
            ("", _, _) => return Err("empty module path".into()),
            (path, _, _) => {
                module::check_path_without_version(path)
                    .map_err(|e| format!("module path {path:?} is not valid: {e}"))?;
                (path, "v0")
            }
        };
        if let Some(v) = &self.language {
            if !semver::is_valid(v) {
                return Err(format!("language version {v:?} is not well formed"));
            }
            if semver::canonical(v) != *v {
                return Err(format!("language version {v} is not canonical"));
            }
        }
        // The main module is always the default for its own major version.
        let mut defaults = std::collections::BTreeSet::from([main_path.to_owned()]);
        for (m, dep) in &self.deps {
            let v = Version::new(m, &dep.version).map_err(|e| {
                format!(
                    "cannot make version from module {m:?}, version {:?}: {e}",
                    dep.version
                )
            })?;
            if strict && v.path() != m {
                return Err(format!("no major version in {m:?}"));
            }
            if dep.default && !defaults.insert(v.base_path().to_owned()) {
                return Err(format!(
                    "multiple default major versions found for {}",
                    v.base_path()
                ));
            }
        }
        Version::new(&format!("{main_path}@{main_major}"), "")
            .map(drop)
            .map_err(|e| e.to_string())
    }
}

fn parse(data: &[u8], filename: &str, strict: bool) -> Result<ModFile> {
    let err = |reason: String| Error::ModFile {
        file: filename.to_owned(),
        reason,
    };
    let src = std::str::from_utf8(data)
        .map_err(|_| err("invalid module file syntax: invalid UTF-8".into()))?;
    let value = read_data_file(src).map_err(|e| err(format!("invalid module file syntax: {e}")))?;
    let lang = match value.get("language").and_then(|l| l.get("version")) {
        Some(Lit::String(v)) => v.clone(),
        Some(other) => {
            return Err(err(format!(
                "invalid module file value: language.version: conflicting values string and {}",
                other.kind()
            )));
        }
        None => return Err(err("no language version declared in module.cue".into())),
    };
    if !semver::is_valid(&lang) {
        return Err(err(format!(
            "language version {lang:?} in module.cue is not valid semantic version"
        )));
    }
    if semver::compare(&lang, LANGUAGE_VERSION).is_gt() {
        return Err(err(format!(
            "language version {lang:?} declared in module.cue is too new for current language version {LANGUAGE_VERSION:?}"
        )));
    }
    let Some(schema) = SCHEMA_VERSIONS
        .iter()
        .rev()
        .find(|s| semver::compare(s, &lang).is_le())
    else {
        return Err(err(format!(
            "cannot find schema suitable for reading module file with language version {lang:?}"
        )));
    };
    let mf = decode(&value, schema).map_err(|e| err(format!("invalid module file value: {e}")))?;
    mf.init(strict)
        .map_err(|e| err(format!("invalid module file {filename}: {e}")))?;
    Ok(mf)
}

/// Checks `value` against the schema for `schema` and decodes it.
fn decode(value: &Lit, schema: &str) -> Result<ModFile, String> {
    let has_source = semver::compare(schema, "v0.9.0-alpha.0").is_ge();
    let has_replace = semver::compare(schema, "v0.17.0").is_ge();
    let Lit::Struct(fields) = value else {
        return Err("module file is not a struct".into());
    };
    let mut mf = ModFile::default();
    for (k, v) in fields {
        match (k.as_str(), v) {
            ("module", Lit::String(s)) => mf.module.clone_from(s),
            ("description", Lit::String(_)) => {}
            ("language", Lit::Struct(l)) => {
                for (lk, lv) in l {
                    match (lk.as_str(), lv) {
                        ("version", Lit::String(s)) if !s.is_empty() => {
                            mf.language = Some(s.clone());
                        }
                        ("version", _) => {
                            return Err(format!(
                                "language.version: invalid value {}",
                                render_inline(lv)
                            ));
                        }
                        _ => return Err(format!("language.{lk}: field not allowed")),
                    }
                }
            }
            ("source", _) if !has_source => {
                return Err(
                    "source: not allowed at this language version; need at least v0.9.0-alpha.0"
                        .into(),
                );
            }
            ("source", Lit::Struct(s)) => {
                for (sk, sv) in s {
                    match (sk.as_str(), sv) {
                        ("kind", Lit::String(kind)) if kind == "self" || kind == "git" => {
                            mf.source = Some(kind.clone());
                        }
                        ("kind", _) => {
                            return Err(format!(
                                "source.kind: invalid value {}",
                                render_inline(sv)
                            ));
                        }
                        _ => return Err(format!("source.{sk}: field not allowed")),
                    }
                }
                if mf.source.is_none() {
                    return Err("source.kind: field is required but not present".into());
                }
            }
            ("deps", Lit::Struct(deps)) => {
                for (path, d) in deps {
                    mf.deps
                        .insert(path.clone(), decode_dep(path, d, has_replace)?);
                }
            }
            ("custom", Lit::Struct(c)) => {
                if let Some((ck, _)) = c.iter().find(|(_, cv)| !matches!(cv, Lit::Struct(_))) {
                    return Err(format!(
                        "custom.{ck}: conflicting values struct and non-struct"
                    ));
                }
                mf.custom = Some(v.clone());
            }
            ("module" | "description" | "language" | "source" | "deps" | "custom", _) => {
                return Err(format!("{k}: conflicting values of kind {}", v.kind()));
            }
            _ => return Err(format!("{k}: field not allowed")),
        }
    }
    Ok(mf)
}

fn decode_dep(path: &str, d: &Lit, has_replace: bool) -> Result<Dep, String> {
    let Lit::Struct(fields) = d else {
        return Err(format!(
            "deps.{path:?}: conflicting values of kind {}",
            d.kind()
        ));
    };
    let mut dep = Dep::default();
    let mut have_v = false;
    for (k, v) in fields {
        match (k.as_str(), v) {
            ("v", Lit::String(s)) if !s.is_empty() => {
                dep.version.clone_from(s);
                have_v = true;
            }
            ("v", Lit::Null) => have_v = true,
            ("default", Lit::Bool(b)) => dep.default = *b,
            ("replaceWith", Lit::String(s)) if has_replace => dep.replace_with.clone_from(s),
            ("replaceWith", _) if !has_replace => {
                return Err(format!(
                    "deps.{path:?}.replaceWith: not allowed at this language version; need at least v0.17.0"
                ));
            }
            ("v" | "default" | "replaceWith", _) => {
                return Err(format!(
                    "deps.{path:?}.{k}: invalid value {}",
                    render_inline(v)
                ));
            }
            _ => return Err(format!("deps.{path:?}.{k}: field not allowed")),
        }
    }
    if !have_v && !has_replace {
        return Err(format!(
            "deps.{path:?}.v: field is required but not present"
        ));
    }
    Ok(dep)
}

/// Reads a data-only CUE file into a struct value.
pub(crate) fn read_data_file(src: &str) -> Result<Lit, String> {
    let res = parse_file(src, FileId(0));
    if let Some(d) = res.diagnostics.first() {
        let lc = cuecue_syntax::SourceMap::new(src).line_col(d.span.start);
        return Err(format!("{}:{}: {}", lc.line, lc.col, d.message));
    }
    let ast = &res.ast;
    if !ast.file.imports.is_empty() {
        return Err("imports not allowed in data files".into());
    }
    read_decls(ast, src, &ast[ast.file.decls])
}

fn read_decls(ast: &Ast, src: &str, decls: &[Decl]) -> Result<Lit, String> {
    let mut out = Lit::Struct(Vec::new());
    for decl in decls {
        match decl {
            Decl::Field(f) => {
                if f.constraint != Constraint::Regular
                    || f.alias.is_some()
                    || f.postfix_alias.is_some()
                {
                    return Err("only regular fields are allowed in data files".into());
                }
                let label = match f.label {
                    Label::Ident(id) => {
                        let n = ast.name(id.name);
                        if n.starts_with('#') || n.starts_with('_') {
                            return Err(format!(
                                "definitions and hidden fields not allowed in data files: {n}"
                            ));
                        }
                        n.to_owned()
                    }
                    Label::String(e) => match read_expr(ast, src, e)? {
                        Lit::String(s) => s,
                        _ => return Err("invalid label".into()),
                    },
                    _ => return Err("only literal labels are allowed in data files".into()),
                };
                let value = read_expr(ast, src, f.value)?;
                out.unify(Lit::Struct(vec![(label, value)]), "")?;
            }
            Decl::Attribute(_) => {}
            _ => return Err("only fields are allowed in data files".into()),
        }
    }
    Ok(out)
}

fn read_expr(ast: &Ast, src: &str, id: ExprId) -> Result<Lit, String> {
    let e = &ast[id];
    let text = e.span.text(src);
    Ok(match e.kind {
        ExprKind::Null => Lit::Null,
        ExprKind::Bool(b) => Lit::Bool(b),
        ExprKind::Int | ExprKind::Float => Lit::Number(text.to_owned()),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            x,
        } if matches!(ast[x].kind, ExprKind::Int | ExprKind::Float) => {
            Lit::Number(format!("-{}", ast[x].span.text(src)))
        }
        ExprKind::String => match cuecue_syntax::literal::unquote(text) {
            Ok(u) => Lit::String(
                u.into_string()
                    .map_err(|_| "bytes not supported in module files".to_owned())?,
            ),
            Err(e) => return Err(e.to_string()),
        },
        ExprKind::Paren(x) => read_expr(ast, src, x)?,
        ExprKind::Struct {
            decls,
            closed: false,
        } => read_decls(ast, src, &ast[decls])?,
        ExprKind::List {
            elems,
            closed: false,
        } => Lit::List(
            ast[elems]
                .iter()
                .map(|&x| read_expr(ast, src, x))
                .collect::<Result<_, _>>()?,
        ),
        _ => {
            return Err(format!(
                "{text}: only literal values are allowed in data files"
            ));
        }
    })
}

impl ModFile {
    /// Converts a legacy module file into one [`ModFile::parse_non_strict`] accepts (Go's
    /// `modfile.FixLegacy`): it adds `language.version`, moves every field but `module` into
    /// `custom.legacy`, and defaults an empty module path to `test.example`. A file that already
    /// parses is returned as parsed.
    pub fn fix_legacy(data: &[u8], filename: &str) -> Result<Self> {
        if let Ok(f) = parse(data, filename, false) {
            return Ok(f);
        }
        let err = |reason: String| Error::ModFile {
            file: filename.to_owned(),
            reason,
        };
        let src = std::str::from_utf8(data)
            .map_err(|_| err("invalid module file syntax: invalid UTF-8".into()))?;
        let value =
            read_data_file(src).map_err(|e| err(format!("invalid module file syntax: {e}")))?;
        let Lit::Struct(fields) = value else {
            return Err(err("module file is not a struct".into()));
        };
        let mut module = "test.example".to_owned();
        let mut legacy = Vec::new();
        for (k, v) in fields {
            if k != "module" {
                legacy.push((k, v));
                continue;
            }
            match v {
                Lit::String(s) if !s.is_empty() => module = s,
                Lit::String(_) => {}
                other => {
                    return Err(err(format!(
                        "module field has unexpected type {}",
                        go_type_name(&other)
                    )));
                }
            }
        }
        let f = ModFile {
            module,
            // A legacy file is unlikely to use new language features (cuelang.org/issue/3222).
            language: Some("v0.9.0".to_owned()),
            custom: (!legacy.is_empty())
                .then(|| Lit::Struct(vec![("legacy".to_owned(), Lit::Struct(legacy))])),
            ..ModFile::default()
        };
        // Round-trip so the result is exactly what a later parse of the written file gives.
        let fixed = f.format();
        parse(fixed.as_bytes(), &format!("fixed-{filename}"), false).map_err(|e| {
            Error::Resolve(format!("cannot parse resulting module file {fixed:?}: {e}"))
        })
    }
}

/// The Go type `cue.Value.Decode` gives a value decoded into `any`, for error messages.
fn go_type_name(v: &Lit) -> &'static str {
    match v {
        Lit::Null => "<nil>",
        Lit::Bool(_) => "bool",
        Lit::Number(n) if n.contains(['.', 'e', 'E']) => "float64",
        Lit::Number(_) => "int64",
        Lit::String(_) => "string",
        Lit::List(_) => "[]interface {}",
        Lit::Struct(_) => "map[string]interface {}",
    }
}

// ---- formatting ----

enum Line {
    /// `key value`, aligned with neighbours of the same indent and label depth.
    Field {
        indent: usize,
        key: String,
        depth: usize,
        value: String,
    },
    Raw(String),
}

fn emit_field(out: &mut Vec<Line>, indent: usize, key: String, depth: usize, v: &Lit) {
    match v {
        Lit::Struct(f) if f.len() == 1 => {
            let (k, v) = &f[0];
            emit_field(
                out,
                indent,
                format!("{key} {}", quote_label(k)),
                depth + 1,
                v,
            );
        }
        Lit::Struct(f) if !f.is_empty() => {
            out.push(Line::Raw(format!("{}{key} {{", "\t".repeat(indent))));
            for (k, v) in f {
                emit_field(out, indent + 1, quote_label(k), 1, v);
            }
            out.push(Line::Raw(format!("{}}}", "\t".repeat(indent))));
        }
        Lit::Struct(_) | Lit::List(_) => out.push(Line::Raw(format!(
            "{}{key} {}",
            "\t".repeat(indent),
            render_inline(v)
        ))),
        _ => out.push(Line::Field {
            indent,
            key,
            depth,
            value: render_inline(v),
        }),
    }
}

fn render_lines(lines: &[Line]) -> String {
    let mut s = String::new();
    let mut i = 0;
    while i < lines.len() {
        match &lines[i] {
            Line::Raw(r) => {
                s.push_str(r);
                s.push('\n');
                i += 1;
            }
            Line::Field { indent, depth, .. } => {
                let group = lines[i..]
                    .iter()
                    .take_while(|l| matches!(l, Line::Field { indent: n, depth: d, .. } if n == indent && d == depth))
                    .count();
                let width = lines[i..i + group]
                    .iter()
                    .map(|l| {
                        if let Line::Field { key, .. } = l {
                            key.chars().count()
                        } else {
                            0
                        }
                    })
                    .max()
                    .unwrap_or(0);
                for l in &lines[i..i + group] {
                    if let Line::Field {
                        indent, key, value, ..
                    } = l
                    {
                        let pad = width + 1 - key.chars().count();
                        let _ =
                            writeln!(s, "{}{key}{}{value}", "\t".repeat(*indent), " ".repeat(pad));
                    }
                }
                i += group;
            }
        }
    }
    s
}

fn render_inline(v: &Lit) -> String {
    match v {
        Lit::Null => "null".into(),
        Lit::Bool(b) => b.to_string(),
        Lit::Number(n) => n.clone(),
        Lit::String(s) => quote(s),
        Lit::List(l) => format!(
            "[{}]",
            l.iter().map(render_inline).collect::<Vec<_>>().join(", ")
        ),
        Lit::Struct(f) => format!(
            "{{{}}}",
            f.iter()
                .map(|(k, v)| format!("{} {}", quote_label(k), render_inline(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Struct fields sorted by key, recursively, as Go's map encoding does.
fn sorted(v: &Lit) -> Lit {
    match v {
        Lit::Struct(f) => {
            let mut f: Vec<_> = f.iter().map(|(k, v)| (k.clone(), sorted(v))).collect();
            f.sort_by(|a, b| a.0.cmp(&b.0));
            Lit::Struct(f)
        }
        Lit::List(l) => Lit::List(l.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

fn quote_label(k: &str) -> String {
    if module::is_ident(k) && !k.starts_with('#') && !k.starts_with('_') {
        format!("{k}:")
    } else {
        format!("{}:", quote(k))
    }
}

fn quote(s: &str) -> String {
    let mut q = String::with_capacity(s.len() + 2);
    q.push('"');
    for c in s.chars() {
        match c {
            '"' => q.push_str("\\\""),
            '\\' => q.push_str("\\\\"),
            '\n' => q.push_str("\\n"),
            '\t' => q.push_str("\\t"),
            '\r' => q.push_str("\\r"),
            c if c.is_control() => {
                let _ = write!(q, "\\u{:04x}", c as u32);
            }
            c => q.push(c),
        }
    }
    q.push('"');
    q
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    fn p(src: &str) -> Result<ModFile> {
        ModFile::parse_non_strict(src.as_bytes(), "cue.mod/module.cue")
    }

    #[test]
    fn parses_and_validates() {
        let mf = p(r#"
// comment
module: "example.com/foo"
language: version: "v0.9.0"
source: kind: "self"
deps: "foo.com/bar@v0": {v: "v0.1.0", default: true}
deps: "foo.com/baz@v1": v: "v1.2.0"
custom: "x.com": {a: [1, "b"], n: -2}
"#)
        .unwrap();
        assert_eq!(mf.qualified_module(), "example.com/foo@v0");
        assert_eq!(mf.language.as_deref(), Some("v0.9.0"));
        assert_eq!(mf.deps.len(), 2);
        assert_eq!(
            mf.dep_versions()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["foo.com/bar@v0.1.0", "foo.com/baz@v1.2.0"]
        );
        let d = mf.default_major_versions();
        assert_eq!(d.get("foo.com/bar").map(String::as_str), Some("v0"));
        assert_eq!(d.get("example.com/foo").map(String::as_str), Some("v0"));
        assert_eq!(
            mf.module_for_import("foo.com/bar/x").unwrap().to_string(),
            "foo.com/bar@v0.1.0"
        );
        assert_eq!(
            mf.module_for_import("foo.com/baz@v1:q")
                .unwrap()
                .to_string(),
            "foo.com/baz@v1.2.0"
        );
        assert!(mf.module_for_import("foo.com/baz").is_none());
    }

    #[test]
    fn rejects() {
        for (src, want) in [
            ("module: \"a.com\"\n", "no language version"),
            (
                "module: \"a.com\"\nlanguage: version: \"v0.99.0\"\n",
                "too new",
            ),
            (
                "module: \"a.com\"\nlanguage: version: \"v0.1.0\"\n",
                "cannot find schema",
            ),
            (
                "module: \"a.com\"\nlanguage: version: \"v0.8.0\"\nsource: kind: \"self\"\n",
                "need at least v0.9.0",
            ),
            (
                "module: \"a.com\"\nlanguage: version: \"v0.9.0\"\nfoo: 1\n",
                "field not allowed",
            ),
            (
                "module: \"a.com\"\nlanguage: version: \"v0.9.0\"\nmodule: \"b.com\"\n",
                "conflicting values",
            ),
            (
                "module: \"a.com\"\nlanguage: version: \"v0.9\"\n",
                "not canonical",
            ),
            (
                "module: \"A.com\"\nlanguage: version: \"v0.9.0\"\n",
                "not valid",
            ),
            (
                "module: \"a.com\"\nlanguage: version: \"v0.9.0\"\nx: y\n",
                "only literal values",
            ),
        ] {
            let e = p(src).unwrap_err().to_string();
            assert!(e.contains(want), "{src}: {e}");
        }
        let strict = ModFile::parse(
            b"module: \"a.com@v0\"\nlanguage: version: \"v0.9.0\"\ndeps: \"b.com\": v: \"v0.1.0\"\n",
            "m",
        );
        assert!(strict.unwrap_err().to_string().contains("no major version"));
    }

    /// Expected outputs come from Go's `modfile.Format` (v0.18.0).
    #[test]
    fn formats_like_go() {
        let mf = p(r#"module: "example.com/foo@v0"
language: version: "v0.9.0"
deps: "foo.com/bar@v0": {v: "v0.1.0", default: true}
deps: "foo.com/barbaz/qux@v1": {v: "v1.10.0-rc.1"}
"#)
        .unwrap();
        assert_eq!(
            mf.format(),
            "module: \"example.com/foo@v0\"\nlanguage: version: \"v0.9.0\"\ndeps: {\n\t\"foo.com/bar@v0\": {\n\t\tv:       \"v0.1.0\"\n\t\tdefault: true\n\t}\n\t\"foo.com/barbaz/qux@v1\": v: \"v1.10.0-rc.1\"\n}\n"
        );
        let mf = p("module: \"example.com/foo@v0\"\nlanguage: version: \"v0.18.0\"\nsource: kind: \"git\"\ndeps: \"foo.com/bar@v0\": {v: \"v0.1.0\"}\n").unwrap();
        assert_eq!(
            mf.format(),
            "module: \"example.com/foo@v0\"\nlanguage: version: \"v0.18.0\"\nsource: kind:      \"git\"\ndeps: \"foo.com/bar@v0\": v: \"v0.1.0\"\n"
        );
        let mf = p("module: \"example.com/foo\"\nlanguage: version: \"v0.9.0\"\nsource: kind: \"self\"\ncustom: \"example.com\": {a: 1, b: [1, \"x\", {c: true}], d: null, e: 1.5}\ncustom: legacy: q: \"z\"\n").unwrap();
        assert_eq!(
            mf.format(),
            "module: \"example.com/foo\"\nlanguage: version: \"v0.9.0\"\nsource: kind:      \"self\"\ncustom: {\n\t\"example.com\": {\n\t\ta: 1\n\t\tb: [1, \"x\", {c: true}]\n\t\td: null\n\t\te: 1.5\n\t}\n\tlegacy: q: \"z\"\n}\n"
        );
    }
}
