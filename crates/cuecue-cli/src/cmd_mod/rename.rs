//! `cue mod rename` (Go's `runModRename`): renames the module and rewrites the imports of its
//! packages that refer to it.

use std::path::Path;

use cuecue_registry::{ImportPath, ModFile, check_path, check_path_without_version, semver};

use super::{err, modfile_err, module_file, module_root};
use crate::{Fail, Result};

struct Renamer {
    /// The module's language version, which files are parsed at.
    language: Option<String>,
    old_path: String,
    old_major: String,
    new_path: String,
    new_major: String,
}

pub(super) fn rename(new: &str) -> Result<()> {
    let root = module_root()?;
    let path = module_file(&root);
    let data = std::fs::read(&path).map_err(err)?;
    let mut mf =
        ModFile::parse_non_strict(&data, &path.display().to_string()).map_err(modfile_err)?;
    if mf.module == new {
        return Ok(());
    }
    let (old_path, old_major) = split_module_path(&mf.module)?;
    new.clone_into(&mut mf.module);
    let (new_path, new_major) = split_module_path(new)?;
    std::fs::write(&path, mf.format()).map_err(err)?;
    let r = Renamer {
        language: mf.language.clone(),
        old_path,
        old_major,
        new_path,
        new_major,
    };
    // `load.Instances("./...")` with every file of every package, skipping imports: the
    // module's own directories, each file processed in the directory it lives in.
    walk(&root, true, &mut |f| r.rename_file(f))
}

/// The `.cue` files of the packages `./...` denotes below `dir`: directories starting with `.`
/// or `_`, `testdata`, `cue.mod` and nested modules are skipped, as are files starting with
/// `.` or `_`.
fn walk(dir: &Path, top: bool, f: &mut dyn FnMut(&Path) -> Result<()>) -> Result<()> {
    if !top && dir.join("cue.mod").exists() {
        return Ok(());
    }
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(err)?
        .filter_map(std::result::Result::ok)
        .collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(['.', '_']) {
            continue;
        }
        let p = e.path();
        if p.is_dir() {
            if name != "testdata" && name != "cue.mod" {
                walk(&p, false, f)?;
            }
        } else if name.ends_with(".cue") {
            f(&p)?;
        }
    }
    Ok(())
}

impl Renamer {
    fn rename_file(&self, file: &Path) -> Result<()> {
        let src = std::fs::read_to_string(file).map_err(err)?;
        let mut popts = cuecue_syntax::ParseOptions::default().with_node_comments();
        popts.version.clone_from(&self.language);
        let res = cuecue_syntax::parse_file_with(&src, cuecue_syntax::FileId(0), &popts);
        if let Some(d) = res.diagnostics.first() {
            let lc = cuecue_syntax::SourceMap::new(&src).line_col(d.span.start);
            return Err(Fail::new(format!(
                "{}:{}:{}: {}",
                file.display(),
                lc.line,
                lc.col,
                d.message
            )));
        }
        let ast = &res.ast;
        let mut out = String::with_capacity(src.len());
        let mut at = 0;
        let mut changed = false;
        for spec in &ast[ast.file.imports] {
            let lit = spec.path.text(&src);
            let Some(new) = self.rewrite_import(lit)? else {
                continue;
            };
            changed = true;
            out.push_str(&src[at..spec.path.start as usize]);
            out.push_str(&new);
            at = spec.path.end as usize;
        }
        if !changed {
            return Ok(());
        }
        out.push_str(&src[at..]);
        // Go formats the edited syntax tree; only the import path literals changed.
        let res = cuecue_syntax::parse_file_with(&out, cuecue_syntax::FileId(0), &popts);
        let formatted =
            cuecue_format::format(&res.ast, &out, &cuecue_format::FormatOptions::default())
                .map_err(|e| Fail::new(e.to_string()))?;
        std::fs::write(file, formatted).map_err(err)
    }

    /// The new quoted import path for `lit`, or `None` when it stays as it is.
    fn rewrite_import(&self, lit: &str) -> Result<Option<String>> {
        let import = cuecue_syntax::literal::unquote(lit)
            .ok()
            .and_then(|u| u.into_string().ok())
            .ok_or_else(|| Fail::new("malformed import path in AST"))?;
        let mut ip = ImportPath::parse(&import);
        if !pkg_is_underneath(&ip.path, &self.old_path) {
            return Ok(None);
        }
        if ip.qualifier.is_empty() {
            return Err(Fail::new(format!(
                "import path {import:?} has no implied package qualifier"
            )));
        }
        if !ip.version.is_empty() && ip.version != self.old_major {
            // The same module at another major version.
            return Ok(None);
        }
        ip.path = format!("{}{}", self.new_path, &ip.path[self.old_path.len()..]);
        if !ip.version.is_empty() {
            ip.version.clone_from(&self.new_major);
        }
        // The qualifier stays, so the implied identifier does too.
        ip.explicit_qualifier = false;
        Ok(Some(crate::cuetext::quote(&ip.to_string())))
    }
}

/// Whether package `pkg1` is `pkg2` or below it.
fn pkg_is_underneath(pkg1: &str, pkg2: &str) -> bool {
    pkg1.strip_prefix(pkg2)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A module path split into path and major version (`v0` when absent).
fn split_module_path(path: &str) -> Result<(String, String)> {
    let (base, v) = path.split_once('@').unwrap_or((path, ""));
    if !v.is_empty() {
        if semver::major(v) != v {
            return Err(Fail::new(format!(
                "module path {path:?} should contain the major version only"
            )));
        }
        check_path(base).map_err(|e| Fail::new(format!("invalid module path {path:?}: {e}")))?;
        return Ok((base.to_owned(), v.to_owned()));
    }
    check_path_without_version(base)
        .map_err(|e| Fail::new(format!("invalid module path {path:?}: {e}")))?;
    Ok((base.to_owned(), "v0".to_owned()))
}
