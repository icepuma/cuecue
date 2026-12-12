//! `cue fmt`: format files in place, or `--check`/`--diff` them.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use clap::Args;
use cuecue_format::{FormatOptions, format};
use cuecue_load::{File, LoadConfig, Loader};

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
    let mut out = String::new();
    let mut unformatted = false;
    let mut emit = |name: &str, path: Option<&Path>, file: &File| -> Result<()> {
        let src = file.src.as_str();
        let formatted = format_file(name, file, on(a.simplify))?;
        let changed = formatted != src;
        if on(a.diff) {
            if changed {
                unformatted = true;
                out.push_str(&diff(name, src, &formatted));
                out.push('\n');
            }
        } else if on(a.check) {
            if changed {
                unformatted = true;
                out.push_str(name);
                out.push('\n');
            }
        } else if let Some(p) = path {
            if changed {
                std::fs::write(p, &formatted).map_err(|e| {
                    let abs = crate::input::absolute(p).unwrap_or_else(|_| p.to_owned());
                    Fail::new(format!("open {}: {}", abs.display(), crate::os_err(&e)))
                })?;
            }
        } else {
            out.push_str(&formatted);
        }
        Ok(())
    };
    if files_mode {
        if a.args.iter().any(|arg| arg.contains("...")) {
            return Err(Fail::new("cannot use \"...\" in --files mode"));
        }
        let loader = Loader::new(&fs, &env.cwd);
        let mut paths = Vec::new();
        let dot = [String::from(".")];
        let args = if a.args.is_empty() { &dot[..] } else { &a.args };
        for arg in args {
            let walked = if arg == "-" {
                paths.push(None);
                Ok(())
            } else {
                collect(arg, &mut paths)
            };
            for path in paths.drain(..) {
                let (name, src) = match path.as_deref() {
                    Some(p) => (
                        display(p),
                        std::fs::read_to_string(p).map_err(|e| walk_error("open", p, &e))?,
                    ),
                    None => ("-".to_owned(), crate::input::read_stdin()?),
                };
                let file = File::parse(name.clone(), src, None);
                if let Some(p) = path.as_deref() {
                    let abs = crate::input::absolute(p).map_err(|e| Fail::new(e.to_string()))?;
                    let key = abs
                        .strip_prefix(&env.root)
                        .unwrap_or(&abs)
                        .to_string_lossy();
                    if let Some((at, msg)) =
                        loader.version_attr_error(&key, &file.src, &file.parsed.ast)
                    {
                        let lc = cuecue_syntax::SourceMap::new(&file.src).line_col(at);
                        return Err(Fail::new(format!(
                            "{msg}:\n    {name}:{}:{}",
                            lc.line, lc.col
                        )));
                    }
                }
                emit(&name, path.as_deref(), &file)?;
            }
            if let Err(e) = walked {
                output::stdout(&out)?;
                return Err(e);
            }
        }
    } else {
        let mut cfg = format_config(&env.cwd, lang);
        if a.args.iter().any(|arg| arg == "-") {
            cfg.stdin = Some(crate::input::read_stdin()?);
        }
        let files = Loader::with_config(&fs, cfg)
            .files_for_format(&a.args)
            .map_err(|e| Fail::new(e.to_string()))?;
        for (name, file) in files {
            let name = name.strip_prefix("./").unwrap_or(&name);
            let path = (file.path != "-").then(|| env.root.join(&file.path));
            emit(name, path.as_deref(), &file)?;
        }
    }
    output::stdout(&out)?;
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

fn format_config(cwd: &str, language_version: Option<String>) -> LoadConfig {
    let mut cfg = LoadConfig::new(cwd).with_package("*");
    cfg.all_cue_files = true;
    cfg.skip_imports = true;
    cfg.tests = true;
    cfg.tools = true;
    cfg.language_version = language_version;
    cfg
}

fn format_file(name: &str, file: &File, simplify: bool) -> Result<String> {
    let opts = FormatOptions {
        simplify,
        language_version: file.language_version.clone(),
        ..FormatOptions::default()
    };
    let r = &file.parsed;
    let src = file.src.as_str();
    if r.diagnostics.is_empty() {
        return format(&r.ast, src, &opts).map_err(|e| Fail::new(e.to_string()));
    }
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
            let cuecue_syntax::LineCol { line, col } = map.line_col(d.span.start);
            format!("{}:\n    {shown}:{line}:{col}", d.message)
        })
        .collect();
    Err(Fail::new(msgs.join("\n")))
}

/// Go cleans each `--files` argument before lstat. Even an explicitly
/// named symlink is a leaf of the walk.
fn collect(arg: &str, out: &mut Vec<Option<PathBuf>>) -> Result<()> {
    use cuecue_stdlib::text::path::{Os, clean};

    let os = Os::from_name(std::env::consts::OS).unwrap_or_default();
    let root = PathBuf::from(clean(arg, os));
    let meta = root
        .symlink_metadata()
        .map_err(|e| walk_error("lstat", &root, &e))?;
    walk(root, meta.is_dir(), out)
}

fn walk_error(op: &str, path: &Path, err: &std::io::Error) -> Fail {
    Fail::new(format!("{op} {}: {}", path.display(), crate::os_err(err)))
}

/// Visit files in lexical order. The directory exclusions apply only
/// below the root, so an explicit `cue.mod` or hidden directory works.
fn walk(path: PathBuf, is_dir: bool, out: &mut Vec<Option<PathBuf>>) -> Result<()> {
    if !is_dir {
        if path.as_os_str().as_encoded_bytes().ends_with(b".cue") {
            out.push(Some(path));
        }
        return Ok(());
    }
    // Drop the directory handle and its entries before descending.
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(|e| walk_error("open", &path, &e))? {
        let entry = entry.map_err(|e| walk_error("readdirent", &path, &e))?;
        let name = entry.file_name();
        let kind = entry
            .file_type()
            .map_err(|e| walk_error("lstat", &entry.path(), &e))?;
        if kind.is_dir() {
            let hidden = matches!(name.as_encoded_bytes().first(), Some(b'.' | b'_'));
            if hidden || name == "cue.mod" {
                continue;
            }
        }
        entries.push((name, kind.is_dir()));
    }
    entries.sort_unstable();
    for (name, directory) in entries {
        let child = if path == Path::new(".") {
            PathBuf::from(name)
        } else {
            path.join(name)
        };
        walk(child, directory, out)?;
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

#[cfg(all(test, unix))]
#[test]
fn files_walk_cleans_roots_and_does_not_follow_directory_links() -> std::io::Result<()> {
    use std::fs;
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!("cuecue-fmt-{}", std::process::id()));
    fs::create_dir(&root)?;
    fs::create_dir(root.join("a"))?;
    fs::write(root.join("a/.cue"), "")?;
    fs::write(root.join("plain.txt"), "")?;
    symlink("a", root.join("link"))?;
    symlink("missing", root.join("z.cue"))?;
    let mut paths = Vec::new();
    for arg in ["plain.txt", "link", "missing/../."] {
        collect(&root.join(arg).to_string_lossy(), &mut paths)
            .map_err(|e| std::io::Error::other(e.msg))?;
    }
    let err = collect(&root.join("missing").to_string_lossy(), &mut paths);
    fs::remove_dir_all(&root)?;
    assert_eq!(paths, [Some(root.join("a/.cue")), Some(root.join("z.cue"))]);
    assert!(matches!(err, Err(e) if e.msg.starts_with("lstat ")));
    Ok(())
}

#[cfg(test)]
#[path = "../../cuecue-syntax/tests/data/cases.rs"]
mod corpus;

#[test]
fn format_only_original_cue_sources() -> Result<()> {
    let mut fs = cuecue_load::MemFs::new();
    fs.insert("bad.proto", "invalid");
    fs.insert("data.json", "{}");
    fs.insert("a.cue", "x:1");
    let loader = Loader::with_config(&fs, format_config("", None));
    let files = loader
        .files_for_format(&["bad.proto".into(), "data.json".into(), "a.cue".into()])
        .map_err(|e| Fail::new(e.to_string()))?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].1.path, "a.cue");
    assert!(loader.files_for_format(&["missing.proto".into()]).is_err());
    Ok(())
}

#[test]
fn upstream_format_inputs() {
    let fs = cuecue_load::MemFs::new();
    let mut mismatches = Vec::new();
    let cases = corpus::cases();
    for &(want, name, src) in &cases {
        let mut cfg = format_config("", None);
        cfg.stdin = Some(src.to_owned());
        let files = Loader::with_config(&fs, cfg).files_for_format(&["-".to_owned()]);
        let got = match &files {
            Err(_) => "loaderr",
            Ok(files) if files.len() != 1 => "wrong file count",
            Ok(files) if format_file("-", &files[0].1, false).is_ok() => "ok",
            Ok(_) => "err",
        };
        if got != want {
            mismatches.push(format!(
                "{name}: expected {want}, got {got}: {:?}",
                files.err()
            ));
        }
    }
    eprintln!(
        "upstream fmt: {}/{} agree",
        cases.len() - mismatches.len(),
        cases.len()
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
