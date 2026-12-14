//! Validate module data with the schema from CUE v0.18.0, mod/modfile/schema.cue.
//! Keep the upstream file intact so diagnostics name the same lines as Go CUE.
use super::DependencyVersions;
use crate::error::{ErrorKind, ErrorPos, LoadError};
use cuecue_eval::{
    Bottom, ErrCode, Exported, Kind, Pos, Runtime, SourceFile, VertexId, builtin::Registry,
};
use cuecue_syntax::{Ast, FileId, SourceMap, module_path, parse_file};

const SCHEMA: &str = include_str!("schema.cue");
const NAME: &str = "cuelang.org/go/mod/modfile/schema.cue";

pub(super) struct ModuleSource {
    pub path: String,
    pub map: SourceMap,
}

impl ModuleSource {
    pub(super) fn pos(&self, offset: u32) -> ErrorPos {
        let lc = self.map.line_col(offset);
        ErrorPos {
            path: self.path.clone(),
            line: lc.line,
            col: lc.col,
        }
    }
}

fn compile(
    rt: &mut Runtime,
    name: &str,
    file: u32,
    src: &str,
    ast: &Ast,
) -> Result<VertexId, LoadError> {
    let id = rt.declare_package(name);
    let source = SourceFile { file, ast, src };
    if let Some(err) = rt.compile_package(id, name, &[source], &|_| None).first() {
        return Err(LoadError::new(format!(
            "invalid module file syntax: {}",
            err.msg
        )));
    }
    Ok(rt.root(id))
}

fn diagnostics(
    rt: &Runtime,
    files: &[&ModuleSource],
    b: &Bottom,
    path: &str,
    prefix: &str,
    out: &mut Vec<LoadError>,
) {
    let mut msg = String::new();
    if !path.is_empty() {
        msg.push_str(path);
        msg.push_str(": ");
    }
    msg.push_str(prefix);
    msg.push_str(&b.msg);
    if b.code == ErrCode::User {
        out.push(LoadError::new(format!("invalid module file: {msg}")));
        return;
    }
    let mut positions: Vec<_> = b.pos.iter().filter(|p| !p.is_none()).copied().collect();
    let start = usize::from(b.primary && !positions.is_empty());
    positions[start..].sort_by_key(|p| (p.file, p.offset));
    positions.dedup();
    let positions = positions
        .into_iter()
        .filter_map(|Pos { file, offset }| files.get(file as usize).map(|src| src.pos(offset)))
        .collect();
    out.push(LoadError::with_positions(msg, positions, ErrorKind::Other));
    for child in &b.children {
        let name = child.path.as_deref().map(|p| rt.path_string(p));
        diagnostics(
            rt,
            files,
            child,
            name.as_deref().unwrap_or(path),
            prefix,
            out,
        );
    }
}

fn validate(
    rt: &mut Runtime,
    v: VertexId,
    files: &[&ModuleSource],
    concrete: bool,
) -> Result<(), LoadError> {
    let mut out = Vec::new();
    let mut errors = rt.validate(v, concrete);
    errors.sort_by_cached_key(|e| rt.path_string(e.err.path.as_deref().unwrap_or(&e.path)));
    for e in errors {
        let path = rt.path_string(e.err.path.as_deref().unwrap_or(&e.path));
        let prefix = if !concrete {
            ""
        } else if e.made {
            "invalid module file value: "
        } else {
            "invalid module file syntax: "
        };
        diagnostics(rt, files, &e.err, &path, prefix, &mut out);
    }
    if let Some(err) = LoadError::join(out) {
        return Err(err);
    }
    Ok(())
}

fn string(
    rt: &mut Runtime,
    v: VertexId,
    file: &ModuleSource,
    context: &str,
) -> Result<String, LoadError> {
    if let Ok(Exported::String(s)) = rt.engine().export(v).as_ref() {
        return Ok(s.clone());
    }
    Err(conversion(rt, v, file, context, "string"))
}

fn conversion(
    rt: &mut Runtime,
    v: VertexId,
    file: &ModuleSource,
    context: &str,
    expected: &str,
) -> LoadError {
    let path = rt.path_of(v);
    let kind = rt.incomplete_kind(v);
    let value = rt.format(v);
    let at = if matches!(kind, Kind::STRUCT | Kind::LIST) {
        None
    } else {
        rt.position(v).map(|p| file.pos(p.offset))
    };
    LoadError::at(
        format!(
            "{path}: {context}: cannot use value {value} (type {}) as {expected}",
            kind.name()
        ),
        at,
    )
}

fn language(rt: &mut Runtime, data: VertexId, file: &ModuleSource) -> Result<String, LoadError> {
    let context = "cannot determine language version";
    if let Some(lang) = rt.lookup_path(data, &["language"]) {
        if rt.incomplete_kind(lang) != Kind::STRUCT {
            return Err(conversion(rt, lang, file, context, "struct"));
        }
        if let Some(v) = rt.lookup_path(lang, &["version"]) {
            let version = string(rt, v, file, context)?;
            if !version.is_empty() {
                return Ok(version);
            }
        }
    }
    Err(LoadError::new(
        "no language version declared in module.cue; run 'cue mod fix'",
    ))
}

const DECODE: &str = "internal error: cannot decode into modFile struct";

fn read_dependencies(
    rt: &mut Runtime,
    data: VertexId,
    file: &ModuleSource,
    base: &str,
    display: &str,
) -> Result<DependencyVersions, LoadError> {
    let mut versions = DependencyVersions::new();
    let Some(deps) = rt.lookup_path(data, &["deps"]) else {
        return Ok(versions);
    };
    let mut defaults = std::collections::BTreeSet::from([base.to_owned()]);
    let mut fields = rt.fields(deps);
    fields.sort_by(|a, b| a.name.cmp(&b.name));
    for field in fields {
        if field.optional || field.is_hidden() {
            continue;
        }
        let dep = field.value;
        let version = if let Some(v) = rt.lookup_path(dep, &["v"]) {
            string(rt, v, file, DECODE)?
        } else {
            String::new()
        };
        let default = rt
            .lookup_path(dep, &["default"])
            .is_some_and(|v| matches!(rt.engine().export(v), Ok(Exported::Bool(true))));
        cuecue_syntax::module_path::check_dependency(
            &field.name,
            &version,
            default,
            false,
            &mut defaults,
        )
        .map_err(|reason| LoadError::new(format!("invalid module file {display}: {reason}")))?;
        versions.insert(field.name, version);
    }
    Ok(versions)
}

// Go decodes required fields after validation. If a value is absent, its
// declaration is still available for the non-concrete value diagnostic.
fn check_required(
    rt: &mut Runtime,
    root: VertexId,
    sources: [(&Ast, &str, &ModuleSource); 2],
) -> Result<(), LoadError> {
    if let Some(e) = rt.validate(root, true).into_iter().next() {
        let path = e.err.path.as_deref().unwrap_or(&e.path);
        let mut v = root;
        for &label in path {
            let Some(field) = rt.fields(v).into_iter().find(|f| f.label == label) else {
                return Err(LoadError::new(e.err.msg.clone()));
            };
            v = field.value;
        }
        let mut parts = Vec::new();
        let mut position = None;
        let leaves = rt.leaf_conjuncts(v);
        for c in &leaves {
            let Some(expr) = c.expr else { continue };
            let Some(&(ast, src, file)) = sources.get(expr.file as usize) else {
                continue;
            };
            let Some(id) = rt.conjunct_syntax(&c.conjunct) else {
                continue;
            };
            let node = &ast[id];
            let text = node.span.text(src);
            let multiple = leaves.len() > 1;
            let at = c.field.filter(|_| !multiple).unwrap_or(expr);
            position = Some(file.pos(at.offset));
            parts.push(
                if multiple && matches!(node.kind, cuecue_syntax::ExprKind::Binary { .. }) {
                    format!("({text})")
                } else {
                    text.to_owned()
                },
            );
        }
        let value = if parts.is_empty() {
            rt.format(v)
        } else {
            parts.join(" & ")
        };
        return Err(LoadError::at(
            format!(
                "{}: {DECODE}: cannot convert non-concrete value {value}",
                rt.path_string(path)
            ),
            position,
        ));
    }
    Ok(())
}

pub(super) fn read(
    src: &str,
    ast: &Ast,
    file: &ModuleSource,
    display: &str,
) -> Result<(String, String, DependencyVersions), LoadError> {
    let mut rt = Runtime::new(Registry::with_core());
    let data = compile(&mut rt, &file.path, 0, src, ast)?;
    validate(&mut rt, data, &[file], true)?;
    let version = language(&mut rt, data, file)?;
    let selected = cuecue_syntax::version::module_schema(&version).map_err(LoadError::new)?;
    let parsed = parse_file(SCHEMA, FileId(1));
    let schemas = compile(&mut rt, NAME, 1, SCHEMA, &parsed.ast)?;
    let schema = rt
        .lookup_path(schemas, &["versions", selected, "#File"])
        .ok_or_else(|| LoadError::new(format!("missing module schema {selected}")))?;
    let checked = rt.unify([&data, &schema]);
    let schema_file = ModuleSource {
        path: NAME.into(),
        map: SourceMap::new(SCHEMA),
    };
    validate(&mut rt, checked, &[file, &schema_file], false)?;
    check_required(
        &mut rt,
        checked,
        [(ast, src, file), (&parsed.ast, SCHEMA, &schema_file)],
    )?;
    let path = match rt.lookup_path(data, &["module"]) {
        Some(m) => string(&mut rt, m, file, DECODE)?,
        None => String::new(),
    };
    let invalid = |reason| LoadError::new(format!("invalid module file {display}: {reason}"));
    let (main_path, major) = module_path::split_main_path(&path).map_err(invalid)?;
    if cuecue_syntax::semver::canonical(&version) != version {
        return Err(invalid(format!(
            "language version {version} is not canonical"
        )));
    }
    let dependencies = read_dependencies(&mut rt, data, file, main_path, display)?;
    module_path::check_main_version(main_path, major).map_err(invalid)?;
    Ok((path, version, dependencies))
}
