//! Module paths, language versions and dependency versions from `cue.mod/module.cue`.
//! `cuecue-registry` handles dependency resolution and validation for publishing.

use cuecue_syntax::literal::unquote;
use cuecue_syntax::module_path;
use cuecue_syntax::{Ast, Decl, Label, parse_file};

mod schema;
use crate::error::LoadError;
use crate::form::{self, Form};

/// The language version of the pinned `cue`.
pub const LATEST_LANGUAGE_VERSION: &str = cuecue_syntax::version::LATEST;

type DependencyVersions = std::collections::BTreeMap<String, String>;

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
    dependencies: DependencyVersions,
}

impl Module {
    /// The module path without its major version suffix.
    pub fn path_unversioned(&self) -> &str {
        module_path::split_path_version(&self.path).0
    }

    /// The minimum version declared under this exact key in `deps`.
    /// Include the major suffix if the key has one. A dependency without a
    /// version returns an empty string. An absent key returns `None`.
    pub fn dependency(&self, path: &str) -> Option<&str> {
        self.dependencies.get(path).map(String::as_str)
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

/// Reads a module file. `display` names it in errors.
pub(crate) fn parse_module(
    root: &str,
    src: &str,
    display: &str,
    dir: &str,
) -> Result<Module, LoadError> {
    let parsed = parse_file(src, cuecue_syntax::FileId(0));
    let ast = &parsed.ast;
    let errors = if parsed.diagnostics.is_empty() {
        form::validate(ast, src, Form::Data)
    } else {
        parsed
            .diagnostics
            .into_iter()
            .map(|d| (d.message, d.span.start))
            .collect()
    };
    let mut path = crate::path::rel_path(dir, &crate::path::join(root, "cue.mod/module.cue"));
    if !path.starts_with('.') {
        path.insert_str(0, "./");
    }
    let file = schema::ModuleSource {
        path,
        map: cuecue_syntax::SourceMap::new(src),
    };
    let errors = errors
        .into_iter()
        .map(|(msg, offset)| {
            LoadError::at(
                format!("invalid module file syntax: {msg}"),
                Some(file.pos(offset)),
            )
        })
        .collect();
    if let Some(err) = LoadError::join(errors) {
        return Err(err);
    }
    let (path, version, dependencies) = schema::read(src, ast, &file, display)?;
    Ok(Module {
        root: root.to_owned(),
        display_root: None,
        resolved_module: None,
        declares_deps: Module::has_deps_field(ast, src),
        dependencies,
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
            "",
        )
        .unwrap();
        assert_eq!(m.path_unversioned(), "mod.com");
        assert_eq!(m.language_version.as_deref(), Some("v0.12.0"));
        let err = |s: &str| parse_module("", s, "m", "").unwrap_err().0;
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

    #[test]
    fn declared_dependency_versions() {
        let src = r#"
            module: "example.org/app"
            language: version: "v0.18.0"
            deps: "example.org/lib@v1": v: "v1.2.3"
            deps: {
                "example.org/lib@v2": {v: "v2.0.0-beta.1", default: true}
                "example.org/tool": v: "v0.4.0"
                "example.org/local@v0": {replaceWith: "./local"}
            }
        "#;
        let m = parse_module("", src, "m", "").unwrap();
        assert_eq!(m.dependency("example.org/lib@v1"), Some("v1.2.3"));
        assert_eq!(m.dependency("example.org/lib@v2"), Some("v2.0.0-beta.1"));
        assert_eq!(m.dependency("example.org/lib"), None);
        assert_eq!(m.dependency("example.org/tool"), Some("v0.4.0"));
        assert_eq!(m.dependency("example.org/local@v0"), Some(""));
        assert_eq!(m.dependency("example.org/absent"), None);
    }

    #[test]
    fn main_module_paths() {
        let read = |path: &str| {
            let src = format!(r#"module: "{path}", language: version: "v0.18.0""#);
            parse_module("", &src, "cue.mod/module.cue", "")
        };
        for path in ["example.org", "example.org/a__b@v0", "example.org/lib@v12"] {
            let module = read(path).unwrap();
            assert_eq!(module.path, path);
        }
        for (path, reason) in [
            ("", "empty module path"),
            (
                "foo",
                r#"module path "foo" is not valid: missing dot in first path element"#,
            ),
            (
                "foo@v1",
                r#"malformed module path "foo@v1": missing dot in first path element"#,
            ),
            (
                "example.org/A",
                r#"module path "example.org/A" is not valid: invalid char 'A'"#,
            ),
            (
                "example.org/A@v2",
                r#"malformed module path "example.org/A@v2": invalid char 'A'"#,
            ),
            ("local@v0", "module 'local' cannot have version"),
        ] {
            assert_eq!(
                read(path).unwrap_err().0,
                format!("invalid module file cue.mod/module.cue: {reason}")
            );
        }
        for suffix in ["1", "v01", "v1.2", "v1.2.3", "v1/x", "v1@v2", "latest"] {
            let path = format!("example.org/lib@{suffix}");
            assert_eq!(
                read(&path).unwrap_err().0,
                format!(
                    "invalid module file cue.mod/module.cue: module path {path} should contain the major version only"
                )
            );
        }
    }

    #[test]
    fn module_data_diagnostics_keep_relative_positions() {
        let src = "language: version: \"v0.18.0\"\nmodule: string\nfoo: X + 1";
        for (dir, prefix) in [("m", "./"), ("m/p", "../")] {
            let err = parse_module("m", src, "/m/cue.mod/module.cue", dir).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!(
                    "invalid module file syntax: references not allowed in data mode:\n    {prefix}cue.mod/module.cue:2:9\ninvalid module file syntax: expressions not allowed in data mode:\n    {prefix}cue.mod/module.cue:3:6"
                )
            );
        }
    }

    #[test]
    fn schema_errors_use_the_file_and_schema_positions() {
        let read = |s: &str| {
            let src = format!("language: version: \"v0.18.0\"\nmodule: \"a.b\"\n{s}");
            parse_module("", &src, "/cue.mod/module.cue", "")
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            read("foo: 3\nbar: 4"),
            "bar: field not allowed:\n    ./cue.mod/module.cue:4:1\nfoo: field not allowed:\n    ./cue.mod/module.cue:3:1"
        );
        assert_eq!(
            read("description: 3"),
            "description: conflicting values 3 and string (mismatched types int and string):\n    ./cue.mod/module.cue:3:14\n    cuelang.org/go/mod/modfile/schema.cue:86:17"
        );
        assert_eq!(
            read("source: {}"),
            "source.kind: internal error: cannot decode into modFile struct: cannot convert non-concrete value \"self\" | \"git\":\n    cuelang.org/go/mod/modfile/schema.cue:166:3"
        );
        assert_eq!(
            read("source:kind?: \"git\""),
            "source.kind: internal error: cannot decode into modFile struct: cannot convert non-concrete value \"git\" & (\"self\" | \"git\"):\n    cuelang.org/go/mod/modfile/schema.cue:166:10"
        );
        assert_eq!(
            read("deps:\"example.org\":v:null"),
            "deps.\"example.org\".v: internal error: cannot decode into modFile struct: cannot use value null (type null) as string:\n    ./cue.mod/module.cue:3:22"
        );
        assert_eq!(
            read("deps:\"example.org@v1\":v:\"v2.0.0\""),
            "invalid module file /cue.mod/module.cue: cannot make version from module \"example.org@v1\", version \"v2.0.0\": mismatched major version suffix in \"example.org@v1\" (version v2.0.0)"
        );
    }
}
