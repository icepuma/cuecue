//! `cue fix` (Go's `cmd/cue/cmd/fix.go` and the module walk of `modfiles.go`).

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use clap::Args;
use cuecue::{LoadConfig, Loader, OsFs};
use cuecue_syntax::{SourceMap, version};
use cuecue_tools::SourceFile;
use cuecue_tools::fix::{self, FileInfo, Options};

use crate::input::Env;
use crate::{Fail, Result};

#[derive(Args, Debug, Default)]
pub(crate) struct FixArgs {
    args: Vec<String>,
    /// rewrite even when there are errors
    #[arg(short = 'f', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    force: Option<bool>,
    /// list of experiments to port
    #[arg(long, value_delimiter = ',')]
    exp: Vec<String>,
    /// remove commas from multiline list elements (v0.17.0+)
    #[arg(long = "remove-list-commas", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    remove_list_commas: Option<bool>,
    /// simplify output
    #[arg(short = 's', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    simplify: Option<bool>,
    /// fallback language version for input outside a module (for example, v0.17.0)
    #[arg(long = "language-version")]
    language_version: Option<String>,
}

fn on(b: Option<bool>) -> bool {
    b.unwrap_or(false)
}

/// Go's `runFixAll`.
pub(crate) fn fix(a: &FixArgs) -> Result<()> {
    let mut opts = Options {
        simplify: on(a.simplify),
        remove_list_commas: on(a.remove_list_commas),
        ..Options::default()
    };
    opts.add_experiments(&a.exp);
    // Go's `languageVersionFlag`.
    let lang = match a.language_version.as_deref().filter(|v| !v.is_empty()) {
        Some(v) => {
            version::check_language_version(v).map_err(Fail::new)?;
            Some(v.to_owned())
        }
        None => None,
    };
    if a.args.is_empty() {
        fix_module(on(a.force), &opts)
    } else {
        fix_instances(&a.args, lang, on(a.force), &opts)
    }
}

/// 1-based line and column of `off` in `src`, as Go's `token.File` reports them.
fn line_col(src: &str, off: u32) -> (u32, u32) {
    let map = SourceMap::new(src);
    // A line starting at the very end is no line.
    if off > 0 && off as usize == src.len() && src.ends_with('\n') {
        let lc = map.line_col(off - 1);
        (lc.line, lc.col + 1)
    } else {
        let lc = map.line_col(off);
        (lc.line, lc.col)
    }
}

/// Go's `fixInstances`: loads the packages `args` name and rewrites their files.
fn fix_instances(args: &[String], lang: Option<String>, force: bool, opts: &Options) -> Result<()> {
    let env = Env::new()?;
    let mut cfg = LoadConfig::new(env.cwd.clone());
    cfg.tests = true;
    cfg.tools = true;
    cfg.package = Some("*".to_owned());
    cfg.language_version = lang;
    if args.iter().any(|a| a == "-") {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| Fail::new(format!("read stdin: {e}")))?;
        cfg.stdin = Some(s);
    }
    let fs = OsFs::new(&env.root);
    let deps = crate::deps::Deps::new(&env.root, &env.root.join(&env.cwd)).map_err(Fail::new)?;
    let loader = Loader::with_config(&fs, cfg).with_resolver(&deps);
    let insts = loader
        .load_each(args)
        .map_err(|e| Fail::new(e.to_string()))?;
    let module_root = loader.module_root().map(str::to_owned);

    // Every file once, as Go's `done` map keeps a file shared by instances.
    let mut paths: Vec<&str> = Vec::new();
    let mut olds: Vec<&str> = Vec::new();
    let mut files: Vec<SourceFile<'_>> = Vec::new();
    let mut by_path: HashMap<&str, usize> = HashMap::new();
    let mut members: Vec<Vec<(usize, FileInfo)>> = Vec::new();
    for (inst, _) in &insts {
        let mut m = Vec::new();
        for f in &inst.files {
            if let Some(&i) = by_path.get(f.path.as_str()) {
                m.push((
                    i,
                    FileInfo {
                        done: true,
                        outside_module: false,
                    },
                ));
                continue;
            }
            let v = f.language_version.as_deref().unwrap_or(version::LATEST);
            let Ok(sf) = SourceFile::parse(&f.src, Some(v)) else {
                continue;
            };
            let outside = match (&inst.module, &module_root) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(_), Some(r)) => !within(&f.path, r),
            };
            by_path.insert(&f.path, files.len());
            paths.push(&f.path);
            olds.push(&f.src);
            files.push(sf);
            m.push((
                files.len() - 1,
                FileInfo {
                    done: false,
                    outside_module: outside,
                },
            ));
        }
        members.push(m);
    }

    let mut errs: Vec<String> = Vec::new();
    for ((inst, _), m) in insts.iter().zip(&members) {
        let version = inst.language_version.clone().unwrap_or_default();
        let mut slots: Vec<Option<&mut SourceFile<'_>>> = files.iter_mut().map(Some).collect();
        let mut group: Vec<&mut SourceFile<'_>> =
            m.iter().filter_map(|(i, _)| slots[*i].take()).collect();
        let info: Vec<FileInfo> = m.iter().map(|(_, fi)| *fi).collect();
        match fix::instance(&mut group, &info, &version, opts) {
            Ok(es) => {
                for e in es {
                    let at = e.file.and_then(|k| m.get(k)).map(|(i, _)| *i);
                    errs.push(render(&env, at.map(|i| (paths[i], olds[i])), &e));
                }
            }
            Err(e) => {
                errs.push(e.msg);
                break;
            }
        }
    }
    // An instance which fails to load contributes no files, so without this the fixer
    // would leave it alone and say nothing about it.
    for (_, e) in &insts {
        if let Some(e) = e {
            errs.push(e.to_string());
        }
    }
    if !errs.is_empty() && !force {
        return Err(Fail::new(errs.join("\n")));
    }

    let mut out = String::new();
    for (i, f) in files.iter_mut().enumerate() {
        let path = paths[i];
        if path != "-" && !path.ends_with(".cue") {
            continue;
        }
        let b = f.format();
        if path == "-" {
            out.push_str(&b);
        } else if b != olds[i] {
            let p = env.root.join(path);
            if let Err(e) = std::fs::write(&p, &b) {
                errs.push(format!("write: {e}"));
            }
        }
    }
    crate::output::stdout(&out)?;
    if errs.is_empty() {
        Ok(())
    } else {
        Err(Fail::new(errs.join("\n")))
    }
}

/// Whether `path` lies within the directory `dir`, both relative to the filesystem root.
fn within(path: &str, dir: &str) -> bool {
    dir.is_empty()
        || path
            .strip_prefix(dir)
            .is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

/// An error of the rewrite as `cue` prints it, with the position in the file it concerns.
fn render(env: &Env, file: Option<(&str, &str)>, e: &cuecue_tools::Error) -> String {
    let (Some((path, src)), Some(off)) = (file, e.offset) else {
        return e.msg.clone();
    };
    let (line, col) = line_col(src, off);
    let shown = match path.strip_prefix(env.cwd.as_str()) {
        Some(r) if !env.cwd.is_empty() => format!(".{r}"),
        _ => format!("/{path}"),
    };
    format!("{}:\n    {shown}:{line}:{col}", e.msg)
}

// ---- the module walk (Go's `fixModule`, `rewriteModule` and `moduleFiles`) ----

/// Go's `findModuleRoot`.
pub(crate) fn find_module_root() -> Result<PathBuf> {
    let cwd = crate::input::getwd().map_err(|e| Fail::new(e.to_string()))?;
    // Go's `modpkgload.InsideCueMod`.
    let parts: Vec<_> = cwd
        .components()
        .map(std::path::Component::as_os_str)
        .collect();
    if let Some(i) = parts.iter().rposition(|p| *p == "cue.mod")
        && !parts
            .get(i + 1)
            .is_some_and(|n| ["pkg", "usr", "gen"].iter().any(|x| n == x))
    {
        return Err(Fail::new(
            "cannot run this command inside the cue.mod directory",
        ));
    }
    for d in cwd.ancestors() {
        match std::fs::metadata(d.join("cue.mod")) {
            Ok(_) => return Ok(d.to_path_buf()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Fail::new(e.to_string())),
        }
    }
    Err(Fail::new("module root not found"))
}

/// Go's `parseModuleFile`: the language version `root`'s module file declares.
pub(crate) fn module_version(root: &Path) -> Result<String> {
    let path = root.join("cue.mod").join("module.cue");
    let data = std::fs::read(&path).map_err(|e| Fail::new(e.to_string()))?;
    let mf = cuecue_registry::ModFile::parse(&data, &path.to_string_lossy())
        .map_err(crate::cmd_mod::suggest)?;
    mf.language
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Fail::new("no language version declared in module.cue; run 'cue mod fix'"))
}

/// A file system error without its path, as Go's `unwrapPathError` leaves it.
fn io_reason(op: &str, e: &std::io::Error) -> String {
    format!("{op}: {}", io_why(e))
}

/// An I/O error's reason as Go's `syscall.Errno` words it.
pub(crate) fn io_why(e: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotFound => "no such file or directory".to_owned(),
        K::PermissionDenied => "permission denied".to_owned(),
        _ => e.to_string(),
    }
}

/// One file of the module as the walk yields it (Go's `selectedFile`).
struct Selected {
    /// Slash-separated, relative to the module root.
    rel: String,
    skip: Option<String>,
    fail: Option<String>,
}

/// Go's `modimports.AllModuleFiles` with `IncludeCueModTrees` and `ReportLinkedDirs`, and a
/// `SkipDir` leaving out directories whose name starts with `.`.
fn module_files(root: &Path) -> Vec<Selected> {
    let skip_dir = |p: &str| p.rsplit('/').next().is_some_and(|b| b.starts_with('.'));
    let mut out = Vec::new();
    walk(root, "", true, false, &skip_dir, &mut out);
    let Ok(entries) = read_dir(&root.join("cue.mod")) else {
        return out;
    };
    for sub in ["gen", "pkg", "usr"] {
        let dir = format!("cue.mod/{sub}");
        let Some((_, is_dir, is_link)) = entries.iter().find(|e| e.0 == sub) else {
            continue;
        };
        if *is_link && root.join(&dir).is_dir() {
            out.push(Selected {
                rel: dir,
                skip: None,
                fail: Some(LINKED_DIR.to_owned()),
            });
            continue;
        }
        if !is_dir || skip_dir(&dir) {
            continue;
        }
        walk(root, &dir, true, true, &skip_dir, &mut out);
    }
    out
}

const LINKED_DIR: &str = "symbolic link to a directory is not followed";

/// The entries of a directory in name order: name, whether a directory, whether a link.
fn read_dir(dir: &Path) -> std::io::Result<Vec<(String, bool, bool)>> {
    let mut v: Vec<(String, bool, bool)> = std::fs::read_dir(dir)?
        .flatten()
        .map(|e| {
            let t = e.file_type().ok();
            (
                e.file_name().to_string_lossy().into_owned(),
                t.is_some_and(|t| t.is_dir()),
                t.is_some_and(|t| t.is_symlink()),
            )
        })
        .collect();
    v.sort();
    Ok(v)
}

fn is_hidden(name: &str) -> bool {
    name.is_empty() || name.starts_with('.') || name.starts_with('_')
}

/// Go's `yieldAllModFiles`.
fn walk(
    root: &Path,
    rel: &str,
    top: bool,
    in_cue_mod: bool,
    skip_dir: &dyn Fn(&str) -> bool,
    out: &mut Vec<Selected>,
) {
    let join = |n: &str| {
        if rel.is_empty() {
            n.to_owned()
        } else {
            format!("{rel}/{n}")
        }
    };
    let entries = match read_dir(&root.join(rel)) {
        Ok(e) => e,
        Err(e) => {
            out.push(Selected {
                rel: if rel.is_empty() {
                    ".".into()
                } else {
                    rel.to_owned()
                },
                skip: Some(io_reason("open", &e)),
                fail: None,
            });
            Vec::new()
        }
    };
    if !top && !in_cue_mod && entries.iter().any(|e| e.0 == "cue.mod") {
        return;
    }
    for (name, is_dir, is_link) in &entries {
        if *is_dir || (name == "cue.mod" && !in_cue_mod) {
            continue;
        }
        let p = join(name);
        if *is_link && root.join(&p).is_dir() {
            if !skip_dir(&p) {
                out.push(Selected {
                    rel: p,
                    skip: None,
                    fail: Some(LINKED_DIR.to_owned()),
                });
            }
            continue;
        }
        if is_hidden(name) || !name.ends_with(".cue") {
            continue;
        }
        let skip = match std::fs::read(root.join(&p)) {
            Ok(_) => None,
            Err(e) => Some(io_reason("open", &e)),
        };
        out.push(Selected {
            rel: p,
            skip,
            fail: None,
        });
    }
    for (name, is_dir, _) in &entries {
        if !is_dir || name == "cue.mod" {
            continue;
        }
        let p = join(name);
        if skip_dir(&p) {
            continue;
        }
        walk(root, &p, false, in_cue_mod, skip_dir, out);
    }
}

/// Go's `resolveLinks`.
fn resolve_links(root: &Path, files: Vec<Selected>) -> Result<Vec<Selected>> {
    let selected: std::collections::HashSet<String> = files.iter().map(|f| f.rel.clone()).collect();
    let mut kept = Vec::new();
    for mut f in files {
        if f.skip.is_some() || f.fail.is_some() {
            kept.push(f);
            continue;
        }
        let p = root.join(&f.rel);
        let info = std::fs::symlink_metadata(&p).map_err(|e| Fail::new(e.to_string()))?;
        if !info.file_type().is_symlink() {
            kept.push(f);
            continue;
        }
        let target = match std::fs::canonicalize(&p) {
            Ok(t) => t,
            Err(e) => {
                f.skip = Some(format!(
                    "symbolic link does not resolve: {}",
                    io_reason("lstat", &e)
                ));
                kept.push(f);
                continue;
            }
        };
        let Ok(rel) = target.strip_prefix(root) else {
            f.fail =
                Some("symbolic link to a file outside the module is not written through".into());
            kept.push(f);
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if selected.contains(&rel) {
            continue;
        }
        if in_nested_module(root, &rel) {
            f.fail = Some("symbolic link into a nested module is not written through".into());
        }
        kept.push(f);
    }
    Ok(kept)
}

/// Go's `inNestedModule`.
fn in_nested_module(root: &Path, rel: &str) -> bool {
    if rel == "cue.mod" || rel.starts_with("cue.mod/") {
        return false;
    }
    let mut dir = Path::new(rel).parent();
    while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
        if root.join(d).join("cue.mod").exists() {
            return true;
        }
        dir = d.parent();
    }
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Pending,
    Skipped,
    Failed,
    Unchanged,
    Converted,
}

/// Go's `rewrittenFile`.
pub(crate) struct Rewritten {
    pub rel: String,
    pub path: PathBuf,
    pub out: String,
    pub outcome: Outcome,
    /// The rewrite added `TODO(cue-fix)` comments.
    pub marked: bool,
    /// The converted file is on disk.
    pub written: bool,
    /// Rendered `pos: msg` heads and messages: the position (`rel` or `rel:line:col`) and
    /// the one-line message.
    pub errs: Vec<(String, String)>,
}

/// Go's `errorText`: a message on one line.
fn error_text(s: &str) -> String {
    s.trim_end_matches(['\r', '\n']).replace('\n', " ")
}

/// Go's `fixModule`.
fn fix_module(force: bool, opts: &Options) -> Result<()> {
    let root = find_module_root()?;
    let version = module_version(&root)?;
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let (mut results, run_err) = rewrite_module(&root, &version, &version, opts)?;
    let (_, failed) = report_rewrites(&results);
    if let Some(e) = run_err {
        return Err(Fail::new(e));
    }
    if failed > 0 && !force {
        return Err(Fail::new(""));
    }
    let write_failed = write_rewrites(&mut results);
    if write_failed > 0 || failed > 0 {
        return Err(Fail::new(""));
    }
    Ok(())
}

/// Go's `reportRewrites`: reports the skipped and failed files; returns their counts.
pub(crate) fn report_rewrites(results: &[Rewritten]) -> (usize, usize) {
    let (mut skipped, mut failed) = (0, 0);
    for r in results {
        match r.outcome {
            Outcome::Skipped => {
                skipped += 1;
                if let Some((pos, msg)) = r.errs.first() {
                    eprintln!("{pos}: skipped: {msg}");
                }
            }
            Outcome::Failed => {
                failed += 1;
                for (pos, msg) in &r.errs {
                    eprintln!("{pos}: {msg}");
                }
            }
            _ => {}
        }
    }
    (skipped, failed)
}

/// Go's `writeRewrites`: writes every converted file, reporting failures; returns their count.
pub(crate) fn write_rewrites(results: &mut [Rewritten]) -> usize {
    let mut failed = 0;
    for r in results {
        if r.outcome != Outcome::Converted {
            continue;
        }
        if let Err(e) = write_file_atomic(&r.path, &r.out) {
            failed += 1;
            eprintln!("{}: write: {}", r.rel, io_why(&e));
            continue;
        }
        r.written = true;
    }
    failed
}

/// Go's `writeFileAtomic`.
pub(crate) fn write_file_atomic(path: &Path, data: &str) -> std::io::Result<()> {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let perm = std::fs::metadata(&path).map(|m| m.permissions()).ok();
    match std::fs::OpenOptions::new().write(true).open(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let base = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let tmp = dir.join(format!(".{base}.{}.tmp", std::process::id()));
    let r = std::fs::write(&tmp, data)
        .and_then(|()| match perm {
            Some(p) => std::fs::set_permissions(&tmp, p),
            None => Ok(()),
        })
        .and_then(|()| std::fs::rename(&tmp, &path));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// The key grouping files into packages (Go's `rewriteModule` pass 1), from the package clause
/// as `modimports` reads it: Go parses `ImportsOnly`, which stops before any
/// version-dependent syntax, so only an error in the header (attributes, package clause,
/// imports) makes a file a package of its own.
fn package_key(rel: &str, src: &str) -> String {
    let res = cuecue_syntax::parse_file(src, cuecue_syntax::FileId(0));
    let ast = &res.ast;
    let header_end = ast[ast.file.attrs]
        .iter()
        .map(|a| a.span.end)
        .chain(ast.file.package.map(|p| p.span.end))
        .chain(ast[ast.file.imports].iter().map(|i| i.span.end))
        .max()
        .unwrap_or(0);
    if res.diagnostics.iter().any(|d| d.span.start < header_end) {
        return format!("\0\0{rel}");
    }
    match ast.file.package.map(|p| ast.name(p.name)) {
        None | Some("_") => {
            format!("\0{}", rel.rsplit_once('/').map_or(".", |(d, _)| d))
        }
        Some(n) => n.to_owned(),
    }
}

/// Go's `rewriteModule`: rewrites every file of the module, at `version`, for `target`, one
/// package at a time, writing nothing. The error, if any, concerns the run.
pub(crate) fn rewrite_module(
    root: &Path,
    version: &str,
    target: &str,
    opts: &Options,
) -> Result<(Vec<Rewritten>, Option<String>)> {
    let mfiles = resolve_links(root, module_files(root))?;
    let mut results = Vec::new();
    let mut srcs: Vec<String> = Vec::new();
    let mut by_pkg: HashMap<String, Vec<usize>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for m in mfiles {
        let i = results.len();
        let path = root.join(&m.rel);
        let mut r = Rewritten {
            rel: m.rel.clone(),
            path: path.clone(),
            out: String::new(),
            outcome: Outcome::Pending,
            marked: false,
            written: false,
            errs: Vec::new(),
        };
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        if let Some(s) = m.skip {
            r.outcome = Outcome::Skipped;
            r.errs.push((m.rel.clone(), error_text(&s)));
        } else if let Some(s) = m.fail {
            r.outcome = Outcome::Failed;
            r.errs.push((m.rel.clone(), error_text(&s)));
        } else {
            let key = package_key(&m.rel, &src);
            if !by_pkg.contains_key(&key) {
                order.push(key.clone());
            }
            by_pkg.entry(key).or_default().push(i);
        }
        results.push(r);
        srcs.push(src);
    }

    let mut rewritten = false;
    for key in order {
        let group = &by_pkg[&key];
        let mut members = Vec::new();
        let mut files = Vec::new();
        for &i in group {
            let src = srcs[i].as_str();
            match SourceFile::parse(src, Some(version)) {
                Ok(f) => {
                    members.push(i);
                    files.push(f);
                }
                // A file an earlier run already wrote in the target's form, before a failed
                // write left the version as it was, joins its package as it is.
                Err(_) if let Ok(f) = SourceFile::parse(src, Some(target)) => {
                    members.push(i);
                    files.push(f);
                }
                Err(d) => {
                    let r = &mut results[i];
                    r.outcome = Outcome::Skipped;
                    let d = &d[0];
                    let (line, col) = line_col(src, d.span.start);
                    r.errs
                        .push((format!("{}:{line}:{col}", r.rel), error_text(&d.message)));
                }
            }
        }
        if files.is_empty() {
            continue;
        }
        rewritten = true;
        let info = vec![FileInfo::default(); files.len()];
        let mut group: Vec<&mut SourceFile<'_>> = files.iter_mut().collect();
        match fix::instance(&mut group, &info, version, opts) {
            Err(e) => return Ok((results, Some(e.msg))),
            Ok(es) => {
                for e in es {
                    let (Some(k), Some(off)) = (e.file, e.offset) else {
                        return Ok((results, Some(e.msg)));
                    };
                    let i = members[k];
                    let (line, col) = line_col(&srcs[i], off);
                    let r = &mut results[i];
                    r.outcome = Outcome::Failed;
                    r.errs
                        .push((format!("{}:{line}:{col}", r.rel), error_text(&e.msg)));
                }
            }
        }
        for (k, f) in files.iter_mut().enumerate() {
            let i = members[k];
            if results[i].outcome == Outcome::Failed {
                continue;
            }
            let out = f.format();
            // The rewritten file must parse at the target version.
            if let Err(d) = SourceFile::parse(&out, Some(target)) {
                let (line, col) = line_col(&out, d[0].span.start);
                let r = &mut results[i];
                r.outcome = Outcome::Failed;
                r.errs
                    .push((format!("{}:{line}:{col}", r.rel), error_text(&d[0].message)));
                continue;
            }
            let r = &mut results[i];
            r.marked =
                out.matches("TODO(cue-fix)").count() > srcs[i].matches("TODO(cue-fix)").count();
            if out == srcs[i] {
                r.outcome = Outcome::Unchanged;
            } else {
                r.outcome = Outcome::Converted;
                r.out = out;
            }
        }
    }
    if !rewritten {
        // Still validate the options against the module's version.
        if let Err(e) = fix::instance(&mut [], &[], version, opts) {
            return Ok((results, Some(e.msg)));
        }
    }
    Ok((results, None))
}
