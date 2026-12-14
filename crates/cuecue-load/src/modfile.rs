//! The parts of `cue.mod/module.cue` the loader needs: the module path and language version.
//! Full module-file handling (dependencies, validation for publishing) is `cuecue-registry`'s.

use cuecue_syntax::literal::unquote;
use cuecue_syntax::{Ast, Decl, ExprKind, Label, parse_file};

use crate::error::LoadError;

/// The language version of the pinned `cue`.
pub const LATEST_LANGUAGE_VERSION: &str = cuecue_syntax::version::LATEST;

/// A module: its root directory and what `cue.mod/module.cue` declares.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Module {
    /// The module root in the filesystem it was loaded from.
    pub root: String,
    /// Root of a dependency in the host filesystem, if the resolver supplied one.
    pub display_root: Option<String>,
    /// The module selected by the resolver (`path@version`), absent for the main module.
    pub resolved_module: Option<String>,
    /// The module path as written, possibly with a major version (`foo.com/bar@v1`).
    /// Empty for a `cue.mod` without `module.cue` (a legacy module).
    pub path: String,
    /// `language.version`.
    pub language_version: Option<String>,
    /// An explicitly empty dependency map differs from an omitted one.
    pub declares_deps: bool,
}

impl Module {
    /// The module path without its major version suffix.
    pub fn path_unversioned(&self) -> &str {
        self.path.split('@').next().unwrap_or(&self.path)
    }

    /// Check a module file or its local overlay for a top-level `deps` field.
    pub fn has_deps_field(ast: &Ast, src: &str) -> bool {
        ast[ast.file.decls].iter().any(|d| {
            matches!(d, Decl::Field(f) if field_name(ast, src, f.label).as_deref() == Some("deps"))
        })
    }
}

fn field_name(ast: &Ast, src: &str, label: Label) -> Option<String> {
    match label {
        Label::Ident(id) => Some(ast.name(id.name).to_owned()),
        Label::String(e) => unquote(ast[e].span.text(src)).ok()?.into_string().ok(),
        _ => None,
    }
}

/// String-valued fields of `module.cue`, by dotted path (`module`, `language.version`).
fn string_fields(
    ast: &Ast,
    src: &str,
    decls: &[Decl],
    prefix: &str,
    out: &mut Vec<(String, String)>,
) {
    for d in decls {
        let Decl::Field(f) = d else { continue };
        let Some(name) = field_name(ast, src, f.label) else {
            continue;
        };
        let key = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}.{name}")
        };
        match ast[f.value].kind {
            ExprKind::String => {
                if let Some(s) = unquote(ast[f.value].span.text(src))
                    .ok()
                    .and_then(|u| u.into_string().ok())
                {
                    out.push((key, s));
                }
            }
            ExprKind::Struct { decls, .. } => string_fields(ast, src, &ast[decls], &key, out),
            _ => {}
        }
    }
}

/// Reads a module file. `display` names it in errors.
pub(crate) fn parse_module(root: &str, src: &str, display: &str) -> Result<Module, LoadError> {
    let parsed = parse_file(src, cuecue_syntax::FileId(0));
    if let Some(d) = parsed.diagnostics.first() {
        return Err(LoadError::new(format!(
            "invalid module file {display}: {}",
            d.message
        )));
    }
    let ast = &parsed.ast;
    let mut fields = Vec::new();
    string_fields(ast, src, &ast[ast.file.decls], "", &mut fields);
    let get = |k: &str| fields.iter().find(|(f, _)| f == k).map(|(_, v)| v.clone());
    let Some(version) = get("language.version").filter(|v| !v.is_empty()) else {
        return Err(LoadError::new(
            "no language version declared in module.cue; run 'cue mod fix'",
        ));
    };
    cuecue_syntax::version::module_schema(&version).map_err(LoadError::new)?;
    if cuecue_syntax::semver::canonical(&version) != version {
        return Err(LoadError::new(format!(
            "invalid module file {display}: language version {version} is not canonical"
        )));
    }
    let path = get("module").unwrap_or_default();
    if path.is_empty() {
        return Err(LoadError::new(format!(
            "invalid module file {display}: empty module path"
        )));
    }
    Ok(Module {
        root: root.to_owned(),
        display_root: None,
        resolved_module: None,
        declares_deps: Module::has_deps_field(ast, src),
        path,
        language_version: Some(version),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_file() {
        let m = parse_module(
            "",
            "module: \"mod.com@v0\", language: {version: \"v0.12.0\"}",
            "m",
        )
        .unwrap();
        assert_eq!(m.path_unversioned(), "mod.com");
        assert_eq!(m.language_version.as_deref(), Some("v0.12.0"));
        let err = |s: &str| parse_module("", s, "m").unwrap_err().0;
        assert_eq!(
            err("module: \"a.b\""),
            "no language version declared in module.cue; run 'cue mod fix'"
        );
        assert!(err("module: \"a.b\"\nlanguage: version: \"v0.99.0\"").contains("too new"));
        assert!(err("language: version: \"v0.9.0\"").ends_with("empty module path"));
        for (v, expected) in [
            ("0.17.0", "is not valid semantic version"),
            ("v0.18.0-pre.01", "is not valid semantic version"),
            ("v0.8.0-alpha", "cannot find schema suitable"),
            ("v0.19", "too new"),
            (
                "v0.17",
                "invalid module file m: language version v0.17 is not canonical",
            ),
            ("v0.18.0+build", "is not canonical"),
            ("", "no language version declared"),
        ] {
            let msg = err(&format!(r#"module: "a.b", language: version: "{v}""#));
            assert!(msg.contains(expected), "{msg}");
        }
    }
}
