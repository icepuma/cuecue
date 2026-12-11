//! Evaluating single-file CUE programs with every builtin package registered.

use std::collections::HashMap;

use cuecue_eval::Bottom;
use cuecue_eval::builtin::Registry;
use cuecue_eval::{PkgId, Runtime, SourceFile};
use cuecue_syntax::{FileId, parse_file};

/// Exports `src` as compact JSON, or the errors joined by newlines.
pub(crate) fn export(src: &str) -> Result<String, String> {
    let p = parse_file(src, FileId(0));
    if !p.diagnostics.is_empty() {
        return Err(format!("parse: {:?}", p.diagnostics));
    }
    let mut reg = Registry::with_core();
    cuecue_pkg::register_all(&mut reg);
    let mut rt = Runtime::new(reg);
    let mut imports: HashMap<String, PkgId> = HashMap::new();
    for spec in &p.ast[p.ast.file.imports] {
        let raw = spec.path.text(src);
        let path = raw.trim_matches('"').to_owned();
        if let Some(id) = rt.builtin_package(&path) {
            imports.insert(path, id);
        }
    }
    let id = rt.declare_package("main");
    let files = [SourceFile {
        file: 0,
        ast: &p.ast,
        src,
    }];
    let errs = rt.compile_package(id, "main", &files, &|p| imports.get(p).copied());
    if let Some(e) = errs.first() {
        return Err(format!("{}: {}", e.path, e.msg));
    }
    let root = rt.root(id);
    rt.export_json(root).map_err(|es| {
        let mut out = Vec::new();
        for e in &es {
            let path = rt.path_string(e.err.path.as_deref().unwrap_or(&e.path));
            lines(&mut out, &path, &e.err);
        }
        out.join("\n")
    })
}

/// An error and the errors folded into it, one `path: message` line each.
fn lines(out: &mut Vec<String>, path: &str, b: &Bottom) {
    out.push(format!("{path}: {}", b.msg));
    for c in &b.children {
        lines(out, path, c);
    }
}
