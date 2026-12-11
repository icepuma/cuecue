//! Reading the CUE files of packages and modules for dependency analysis (Go's
//! `modimports`).

use crate::error::{Error, Result};
use crate::module::ImportPath;
use cuecue_syntax::{FileId, parse_file};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

pub(super) struct CueFile {
    name: String,
    package: String,
    pub(super) imports: Vec<String>,
    ignore: bool,
    /// The body of an `@if(...)` file attribute.
    build_if: Option<String>,
}

pub(super) fn is_hidden(name: &str) -> bool {
    name.is_empty() || name.starts_with('.') || name.starts_with('_')
}

pub(super) fn read_cue_file(path: &Path) -> std::io::Result<CueFile> {
    let src = fs::read_to_string(path)?;
    let res = parse_file(&src, FileId(0));
    let ast = &res.ast;
    let imports = ast[ast.file.imports]
        .iter()
        .filter_map(|i| {
            cuecue_syntax::literal::unquote(i.path.text(&src))
                .ok()?
                .into_string()
                .ok()
        })
        .map(|p| ImportPath::parse(&p).canonical().to_string())
        .collect();
    let mut ignore = false;
    let mut build_if = None;
    for a in &ast[ast.file.attrs] {
        match a.name(&src) {
            "ignore" => ignore = true,
            "if" if build_if.is_none() => build_if = Some(a.body(&src).to_owned()),
            _ => {}
        }
    }
    Ok(CueFile {
        name: path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned()),
        package: ast
            .file
            .package
            .map_or_default(|p| ast.name(p.name).to_owned()),
        imports,
        ignore,
        build_if,
    })
}

/// `shouldIncludePkgFile`: `@ignore()` files never count; dependency modules also drop
/// `_tool.cue`/`_test.cue` files and `@if` files whose condition is false with no tags set.
pub(super) fn should_include(f: &CueFile, external: bool) -> bool {
    if f.ignore {
        return false;
    }
    if !external {
        return true;
    }
    if f.name.ends_with("_tool.cue") || f.name.ends_with("_test.cue") {
        return false;
    }
    f.build_if
        .as_deref()
        .is_none_or(|e| eval_build_expr(e) == Some(true))
}

/// Evaluates an `@if` expression with every tag unset: identifiers are false; `!`, `&&`, `||`
/// and parentheses combine them. Anything else is `None` (exclude).
pub(super) fn eval_build_expr(s: &str) -> Option<bool> {
    fn or(t: &mut &str) -> Option<bool> {
        let mut v = and(t)?;
        while let Some(r) = t.trim_start().strip_prefix("||") {
            *t = r;
            v |= and(t)?;
        }
        Some(v)
    }
    fn and(t: &mut &str) -> Option<bool> {
        let mut v = unary(t)?;
        while let Some(r) = t.trim_start().strip_prefix("&&") {
            *t = r;
            v &= unary(t)?;
        }
        Some(v)
    }
    fn unary(t: &mut &str) -> Option<bool> {
        let s = t.trim_start();
        if let Some(r) = s.strip_prefix('!') {
            *t = r;
            return Some(!unary(t)?);
        }
        if let Some(r) = s.strip_prefix('(') {
            *t = r;
            let v = or(t)?;
            *t = t.trim_start().strip_prefix(')')?;
            return Some(v);
        }
        let n = s
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$' || c == '#'))
            .unwrap_or(s.len());
        if n == 0 {
            return None;
        }
        *t = &s[n..];
        Some(false)
    }
    let mut t = s;
    let v = or(&mut t)?;
    t.trim().is_empty().then_some(v)
}

/// `modimports.PackageFiles`: files of package `qualifier` in `dir` and, while matching files
/// are found, its parent directories up to the module root.
pub(super) fn package_files(dir: &Path, qualifier: &str) -> Vec<CueFile> {
    let mut out = Vec::new();
    let in_cue_mod = dir.components().any(|c| c.as_os_str() == "cue.mod");
    let mut select: BTreeSet<String> = BTreeSet::from([qualifier.to_owned()]);
    let mut dir = dir.to_owned();
    loop {
        let Ok(entries) = fs::read_dir(&dir) else {
            return out;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(fs::DirEntry::file_name);
        let mut in_mod_root = false;
        let mut matched = BTreeSet::new();
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == "cue.mod" {
                in_mod_root = true;
            }
            if e.file_type().is_ok_and(|t| t.is_dir())
                || is_hidden(&name)
                || !name.ends_with(".cue")
            {
                continue;
            }
            if let Ok(f) = read_cue_file(&e.path())
                && select.contains(&f.package)
            {
                matched.insert(f.package.clone());
                out.push(f);
            }
        }
        if in_mod_root || in_cue_mod || matched.is_empty() {
            return out;
        }
        select = matched;
        match dir.parent() {
            Some(p) if p != dir => dir = p.to_owned(),
            _ => return out,
        }
    }
}

/// `modimports.AllModuleFiles` + `AllImports`: imports of every non-ignored `.cue` file in the
/// module, skipping hidden directories, `cue.mod` and nested modules.
pub(super) fn all_module_imports(
    root: &Path,
    dir: &Path,
    top: bool,
    out: &mut BTreeSet<String>,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| Error::io(dir, e))?
        .flatten()
        .collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    if !top && entries.iter().any(|e| e.file_name() == "cue.mod") {
        return Ok(());
    }
    let mut dirs = Vec::new();
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        if is_dir {
            if name != "cue.mod" && !is_hidden(&name) {
                dirs.push(e.path());
            }
            continue;
        }
        if name == "cue.mod" || is_hidden(&name) || !name.ends_with(".cue") {
            continue;
        }
        let path = e.path();
        let f = read_cue_file(&path).map_err(|err| {
            let shown = path.strip_prefix(root).unwrap_or(&path);
            Error::Resolve(format!("open {}: {}", shown.display(), go_io_error(&err)))
        })?;
        if !f.ignore {
            out.extend(f.imports);
        }
    }
    for d in dirs {
        all_module_imports(root, &d, false, out)?;
    }
    Ok(())
}

/// An I/O error as Go's `syscall.Errno` reads: the OS message in lower case, without Rust's
/// ` (os error N)` suffix.
pub(super) fn go_io_error(e: &std::io::Error) -> String {
    let s = e.to_string();
    let s = s.split(" (os error ").next().unwrap_or(&s);
    let mut c = s.chars();
    c.next()
        .map_or_default(|f| f.to_lowercase().chain(c).collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
mod tests {
    use super::*;

    #[test]
    fn build_exprs() {
        assert_eq!(eval_build_expr("foo"), Some(false));
        assert_eq!(eval_build_expr("!foo"), Some(true));
        assert_eq!(eval_build_expr("!(a || b) && !c"), Some(true));
        assert_eq!(eval_build_expr("a ||"), None);
        assert_eq!(eval_build_expr("a == 1"), None);
    }
}
