//! `cue fmt`: format files in place, or `--check`/`--diff` them.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use clap::Args;
use cuecue_format::{FormatOptions, format_source};

use crate::{Fail, Result, output};

#[derive(Args, Debug)]
pub(crate) struct FmtArgs {
    args: Vec<String>,
    /// exits with non-zero status if any files are not formatted
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    check: Option<bool>,
    /// display diffs instead of rewriting files
    #[arg(short = 'd', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    diff: Option<bool>,
    /// treat arguments as paths to files or directories to recursively format
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    files: Option<bool>,
    /// simplify output
    #[arg(short = 's', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    simplify: Option<bool>,
    #[arg(long = "language-version")]
    language_version: Option<String>,
}

pub(crate) fn fmt(a: &FmtArgs) -> Result<()> {
    let on = |b: Option<bool>| b.unwrap_or(false);
    let lang = crate::cmd_exp::language_version(a.language_version.as_deref())?;
    let files_mode = on(a.files);
    if files_mode && lang.is_some() {
        return Err(Fail::new("cannot combine --files with --language-version"));
    }
    let env = crate::input::Env::new()?;
    let fs = cuecue::OsFs::new(&env.root);
    // A package is parsed at its module's language version, else the flag's (Go's
    // `cmp.Or(inst.LanguageVersion(), langVersion)`); `--files` at the flag's, which is none.
    let mut versions: std::collections::BTreeMap<String, Option<String>> =
        std::collections::BTreeMap::new();
    let mut version_of = |p: Option<&Path>| {
        if files_mode {
            return None;
        }
        let dir = p.and_then(Path::parent).unwrap_or(Path::new("."));
        let abs = crate::input::absolute(dir).unwrap_or_else(|_| dir.to_owned());
        let dir = abs
            .strip_prefix(&env.root)
            .map_or_else(|_| env.cwd.clone(), |d| d.to_string_lossy().into_owned());
        versions
            .entry(dir)
            .or_insert_with_key(|dir| {
                cuecue::Loader::new(&fs, dir)
                    .module()
                    .and_then(|m| m.language_version.clone())
                    .or_else(|| lang.clone())
            })
            .clone()
    };
    let mut paths = Vec::new();
    let mut stdin = false;
    let args = if a.args.is_empty() {
        vec![".".to_owned()]
    } else {
        a.args.clone()
    };
    if files_mode && args.iter().any(|a| a.contains("...")) {
        return Err(Fail::new("cannot use \"...\" in --files mode"));
    }
    // `--files` formats each file as it finds it: an argument that fails stops the walk,
    // after the files before it (Go's `filepath.WalkDir` per argument).
    let mut failed = None;
    let mut forced_cue = false;
    for arg in &args {
        // `cue:` makes the files after it CUE whatever their extension.
        if arg == "cue:" {
            forced_cue = true;
            continue;
        }
        if arg == "-" {
            stdin = true;
            paths.push(None);
            continue;
        }
        let ext = Path::new(arg)
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.rsplit_once('.'))
            .map(|(_, e)| e);
        if !forced_cue && !arg.ends_with("...") && !Path::new(arg).is_dir() {
            match ext {
                None | Some("cue") => {}
                // Data files are left alone.
                Some("json" | "jsonl" | "ldjson" | "ndjson" | "yaml" | "yml" | "toml") => continue,
                Some(e) => return Err(Fail::new(format!("unknown file extension .{e}"))),
            }
        }
        match collect(arg, files_mode, &mut paths) {
            Err(e) if files_mode => {
                failed = Some(e);
                break;
            }
            r => r?,
        }
    }
    let _ = stdin;
    // Files named together form an instance: `cue` orders them by depth, then name.
    if !files_mode && args.iter().all(|x| x != "-" && Path::new(x).is_file()) {
        paths.sort_by_key(|p| {
            p.as_ref().map(|p| {
                let p = p.strip_prefix(".").unwrap_or(p);
                (p.components().count(), p.file_name().map(ToOwned::to_owned))
            })
        });
    }
    let cwd_loader = cuecue::Loader::new(&fs, &env.cwd);
    let mut out = String::new();
    let mut unformatted = false;
    for p in paths {
        let (name, src) = match &p {
            None => {
                let mut s = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)
                    .map_err(|e| Fail::new(e.to_string()))?;
                ("-".to_owned(), s)
            }
            Some(p) => {
                let s = std::fs::read_to_string(p).map_err(|e| {
                    // Go's loader reports the absolute path.
                    let abs = crate::input::absolute(p).unwrap_or_else(|_| p.clone());
                    Fail::new(format!(
                        "add failed: open {}: {}",
                        abs.display(),
                        crate::os_err(&e)
                    ))
                })?;
                (display(p), s)
            }
        };
        let opts = FormatOptions {
            simplify: on(a.simplify),
            language_version: version_of(p.as_deref()),
            ..FormatOptions::default()
        };
        let Ok(formatted) = format_source(&src, &opts) else {
            return Err(syntax_error(&name, &src, opts.language_version.as_deref()));
        };
        // Files read without the loader follow its rule for `@version` too (Go's
        // `checkVersionAttr`).
        if let Some(p) = &p {
            let abs = crate::input::absolute(p).unwrap_or_else(|_| p.clone());
            let path = abs
                .strip_prefix(&env.root)
                .map_or_else(|_| abs.to_string_lossy(), |r| r.to_string_lossy())
                .into_owned();
            let mut popts = cuecue_syntax::ParseOptions::default();
            if let Some(v) = &opts.language_version {
                popts = popts.with_version(v);
            }
            let r = cuecue_syntax::parse_file_with(&src, cuecue_syntax::FileId(0), &popts);
            if let Some((at, msg)) = cwd_loader.version_attr_error(&path, &src, &r.ast) {
                let lc = cuecue_syntax::SourceMap::new(&src).line_col(at);
                let shown = if files_mode {
                    name.clone()
                } else {
                    format!("./{name}")
                };
                return Err(Fail::new(format!(
                    "{msg}:\n    {shown}:{}:{}",
                    lc.line, lc.col
                )));
            }
        }
        let changed = formatted != src;
        if on(a.diff) {
            if changed {
                unformatted = true;
                out.push_str(&diff(&name, &src, &formatted));
                out.push('\n');
            }
        } else if on(a.check) {
            if changed {
                unformatted = true;
                out.push_str(&name);
                out.push('\n');
            }
        } else if let Some(p) = &p {
            if changed {
                std::fs::write(p, &formatted).map_err(|e| {
                    let abs = crate::input::absolute(p).unwrap_or_else(|_| p.clone());
                    Fail::new(format!("open {}: {}", abs.display(), crate::os_err(&e)))
                })?;
            }
        } else {
            out.push_str(&formatted);
        }
    }
    output::stdout(&out)?;
    if let Some(e) = failed {
        return Err(e);
    }
    if on(a.check) && unformatted {
        return Err(Fail::new(""));
    }
    Ok(())
}

/// A path as `cue fmt` prints it: relative to the working directory, without `./`.
fn display(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.strip_prefix("./").unwrap_or(&s).to_owned()
}

fn syntax_error(name: &str, src: &str, version: Option<&str>) -> Fail {
    let mut popts = cuecue_syntax::ParseOptions::default();
    if let Some(v) = version {
        popts = popts.with_version(v);
    }
    let r = cuecue_syntax::parse_file_with(src, cuecue_syntax::FileId(0), &popts);
    let map = cuecue_syntax::SourceMap::new(src);
    let shown = if name == "-" {
        "-".to_owned()
    } else {
        format!("./{name}")
    };
    let msgs: Vec<String> = r
        .diagnostics
        .iter()
        .map(|d| {
            // Like Go's token.File, a line starting at the very end is no line.
            let at = d.span.start as usize;
            let (line, col) = if at > 0 && at == src.len() && src.ends_with('\n') {
                let lc = map.line_col(d.span.start - 1);
                (lc.line, lc.col + 1)
            } else {
                let lc = map.line_col(d.span.start);
                (lc.line, lc.col)
            };
            format!("{}:\n    {shown}:{line}:{col}", d.message)
        })
        .collect();
    Fail::new(msgs.join("\n"))
}

/// The `.cue` files named by one argument.
fn collect(arg: &str, files_mode: bool, out: &mut Vec<Option<PathBuf>>) -> Result<()> {
    let (base, recursive) = match arg.strip_suffix("...") {
        Some(b) => (b.trim_end_matches('/'), true),
        None => (arg, files_mode),
    };
    let base = if base.is_empty() { "." } else { base };
    let p = PathBuf::from(base);
    if p.is_file() {
        out.push(Some(p));
        return Ok(());
    }
    if !p.is_dir() {
        return Err(Fail::new(if files_mode {
            format!("stat {base}: no such file or directory")
        } else {
            format!("cannot find package \"{base}\"")
        }));
    }
    walk(&p, recursive, files_mode, true, out).map_err(|e| Fail::new(e.to_string()))
}

/// Package mode lists a directory's files before its subdirectories; `--files` mode walks in
/// lexical order like `filepath.WalkDir`.
fn walk(
    dir: &Path,
    recursive: bool,
    lexical: bool,
    top: bool,
    out: &mut Vec<Option<PathBuf>>,
) -> std::io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    let mut subdirs = Vec::new();
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = if dir == Path::new(".") {
            PathBuf::from(&name)
        } else {
            dir.join(&name)
        };
        if e.file_type()?.is_dir() {
            if recursive && !name.starts_with(['.', '_']) && name != "cue.mod" {
                if lexical {
                    walk(&path, recursive, lexical, false, out)?;
                } else {
                    subdirs.push(path);
                }
            }
        } else if name.ends_with(".cue") && (!name.starts_with(['.', '_']) || !top || recursive) {
            out.push(Some(path));
        }
    }
    for d in subdirs {
        walk(&d, recursive, lexical, false, out)?;
    }
    Ok(())
}

/// A unified diff like Go's `internal/diff`, with three lines of context.
// ponytail: O(n*m) LCS over lines; fine for source files, swap for Myers if huge files matter.
#[allow(clippy::many_single_char_names)]
pub(crate) fn diff(name: &str, old: &str, new: &str) -> String {
    let a: Vec<&str> = old.split_inclusive('\n').collect();
    let b: Vec<&str> = new.split_inclusive('\n').collect();
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    // Edit script: (op, old index, new index).
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            ops.push((' ', i, j));
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[i][j + 1] > lcs[i + 1][j]) {
            ops.push(('+', i, j));
            j += 1;
        } else {
            ops.push(('-', i, j));
            i += 1;
        }
    }
    let mut out = format!("diff {name}.orig {name}\n--- {name}.orig\n+++ {name}\n");
    let ctx = 3;
    let mut k = 0;
    while k < ops.len() {
        if ops[k].0 == ' ' {
            k += 1;
            continue;
        }
        let start = k.saturating_sub(ctx);
        let mut end = k;
        // Extend while changes are within 2*ctx of each other.
        let mut last = k;
        while end < ops.len() {
            if ops[end].0 != ' ' {
                last = end;
            } else if end - last > 2 * ctx {
                break;
            }
            end += 1;
        }
        let end = (last + ctx + 1).min(ops.len());
        let hunk = &ops[start..end];
        let (os, ns) = (hunk[0].1, hunk[0].2);
        let oc = hunk.iter().filter(|o| o.0 != '+').count();
        let nc = hunk.iter().filter(|o| o.0 != '-').count();
        let _ = writeln!(out, "@@ -{},{oc} +{},{nc} @@", os + 1, ns + 1);
        for &(op, i, j) in hunk {
            let line = if op == '+' { b[j] } else { a[i] };
            out.push(op);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
        k = end;
    }
    out
}
