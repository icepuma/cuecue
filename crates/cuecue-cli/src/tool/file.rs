//! `tool/file` (Go's `pkg/tool/file`).

use std::io::Write as _;

use cuecue::flow::{Data, Job, Runner, TaskContext, TaskError};
use cuecue::{Context, Kind, Value};

use super::path_err;

/// `file.Read`: the contents of `filename`, as bytes or as a string.
pub(super) struct Read;

impl Runner for Read {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let filename = tc.string("filename");
        let contents = tc.lookup("contents");
        if let Some(e) = tc.err() {
            return Err(e);
        }
        let string = contents.is_some_and(|c| ctx.incomplete_kind(c) == Kind::STRING);
        Ok(Box::new(move || {
            let b = std::fs::read(&filename).map_err(|e| path_err("open", &filename, &e))?;
            let c = if string {
                Data::String(String::from_utf8_lossy(&b).into_owned())
            } else {
                Data::Bytes(b)
            };
            Ok(Some(Data::Struct(vec![("contents".into(), c)])))
        }))
    }
}

/// `file.Append` and `file.Create`: write `contents` to `filename`.
pub(super) struct Write {
    pub append: bool,
}

impl Runner for Write {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let filename = tc.string("filename");
        let mode = tc.int64("permissions");
        let b = tc.bytes("contents");
        if let Some(e) = tc.err() {
            return Err(e);
        }
        let append = self.append;
        Ok(Box::new(move || {
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true);
            if append {
                o.append(true);
            } else {
                o.truncate(true);
            }
            set_mode(&mut o, mode);
            let mut f = o
                .open(&filename)
                .map_err(|e| path_err("open", &filename, &e))?;
            f.write_all(&b)
                .map_err(|e| path_err("write", &filename, &e))?;
            Ok(None)
        }))
    }
}

#[cfg(unix)]
fn set_mode(o: &mut std::fs::OpenOptions, mode: i64) {
    use std::os::unix::fs::OpenOptionsExt as _;
    o.mode(u32::try_from(mode & 0o7777).unwrap_or(0o666));
}

#[cfg(not(unix))]
fn set_mode(_: &mut std::fs::OpenOptions, _: i64) {}

/// `file.Symlink`.
pub(super) struct Symlink;

impl Runner for Symlink {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let filename = tc.string("filename");
        let target = tc.string("target");
        if let Some(e) = tc.err() {
            return Err(e);
        }
        Ok(Box::new(move || {
            symlink(&target, &filename).map_err(|e| {
                TaskError::new(format!(
                    "symlink {target} {filename}: {}",
                    crate::os_err(&e)
                ))
            })?;
            Ok(None)
        }))
    }
}

#[cfg(unix)]
fn symlink(target: &str, link: &str) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(target: &str, link: &str) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

/// `file.Glob`: the files matching `glob` (Go's `filepath.Glob`).
pub(super) struct Glob;

impl Runner for Glob {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let glob = tc.string("glob");
        if let Some(e) = tc.err() {
            return Err(e);
        }
        if !valid_pattern(&glob) {
            return Err(TaskError::new("syntax error in pattern"));
        }
        Ok(Box::new(move || {
            let files = glob_files(&glob).into_iter().map(Data::String).collect();
            Ok(Some(Data::Struct(vec![(
                "files".into(),
                Data::List(files),
            )])))
        }))
    }
}

/// Go's `filepath.Glob` over `/`-separated patterns: matches per path element, in
/// sorted order per directory; errors reading directories are ignored.
pub(crate) fn glob_files(pattern: &str) -> Vec<String> {
    if !has_meta(pattern) {
        return if std::fs::symlink_metadata(pattern).is_ok() {
            vec![pattern.to_owned()]
        } else {
            Vec::new()
        };
    }
    let (dir, file) = match pattern.rfind('/') {
        Some(i) => (&pattern[..i], &pattern[i + 1..]),
        None => ("", pattern),
    };
    let dir = match dir {
        "" if pattern.starts_with('/') => "/",
        d => d,
    };
    let dirs = if dir.is_empty() {
        vec![String::new()]
    } else if has_meta(dir) {
        glob_files(dir)
    } else {
        vec![dir.to_owned()]
    };
    let mut out = Vec::new();
    for d in dirs {
        let rd = if d.is_empty() { "." } else { d.as_str() };
        let Ok(entries) = std::fs::read_dir(rd) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect();
        names.sort();
        for n in names {
            if matches(file, &n) {
                out.push(if d.is_empty() {
                    n
                } else if d.ends_with('/') {
                    format!("{d}{n}")
                } else {
                    format!("{d}/{n}")
                });
            }
        }
    }
    out
}

fn has_meta(s: &str) -> bool {
    s.contains(['*', '?', '[', '\\'])
}

/// Whether `pattern` is valid for Go's `path.Match`.
pub(crate) fn valid_pattern(pattern: &str) -> bool {
    match_at(pattern.as_bytes(), b"").is_ok()
}

fn matches(pattern: &str, name: &str) -> bool {
    match_at(pattern.as_bytes(), name.as_bytes()).unwrap_or(false)
}

/// Go's `path.Match`: `Err` for a malformed pattern. The whole pattern is checked even
/// when the name does not match.
fn match_at(p: &[u8], s: &[u8]) -> Result<bool, ()> {
    let (mut pi, mut si) = (0, 0);
    let (mut star_p, mut star_s) = (None, 0);
    loop {
        if pi < p.len() {
            match p[pi] {
                b'*' => {
                    star_p = Some(pi);
                    star_s = si;
                    pi += 1;
                    continue;
                }
                b'?' if si < s.len() && s[si] != b'/' => {
                    pi += 1;
                    si += 1;
                    continue;
                }
                b'[' => {
                    let (end, hit) = class(p, pi, s.get(si).copied())?;
                    if hit && si < s.len() && s[si] != b'/' {
                        pi = end;
                        si += 1;
                        continue;
                    }
                }
                b'\\' => {
                    let c = *p.get(pi + 1).ok_or(())?;
                    if si < s.len() && s[si] == c {
                        pi += 2;
                        si += 1;
                        continue;
                    }
                }
                c if c != b'?' && si < s.len() && s[si] == c => {
                    pi += 1;
                    si += 1;
                    continue;
                }
                _ => {}
            }
        } else if si == s.len() {
            return Ok(true);
        }
        // Backtrack to the last star, which may not cross a `/`.
        match star_p {
            Some(sp) if star_s < s.len() && s[star_s] != b'/' => {
                star_s += 1;
                si = star_s;
                pi = sp + 1;
            }
            _ => {
                // Validate the rest of the pattern.
                let mut i = pi;
                while i < p.len() {
                    match p[i] {
                        b'[' => i = class(p, i, None)?.0,
                        b'\\' => {
                            p.get(i + 1).ok_or(())?;
                            i += 2;
                        }
                        _ => i += 1,
                    }
                }
                return Ok(false);
            }
        }
    }
}

/// A character class `[...]` at `pat[start]`: the index after it and whether `ch` is in
/// it.
fn class(pat: &[u8], start: usize, ch: Option<u8>) -> Result<(usize, bool), ()> {
    let mut at = start + 1;
    let negated = pat.get(at) == Some(&b'^');
    if negated {
        at += 1;
    }
    let mut hit = false;
    let mut first = true;
    loop {
        if *pat.get(at).ok_or(())? == b']' && !first {
            at += 1;
            break;
        }
        first = false;
        let lo = esc(pat, &mut at)?;
        let mut hi = lo;
        if pat.get(at) == Some(&b'-') {
            at += 1;
            hi = esc(pat, &mut at)?;
        }
        if ch.is_some_and(|x| lo <= x && x <= hi) {
            hit = true;
        }
    }
    Ok((at, hit != negated))
}

fn esc(p: &[u8], j: &mut usize) -> Result<u8, ()> {
    let mut b = *p.get(*j).ok_or(())?;
    if b == b'-' || b == b']' {
        return Err(());
    }
    if b == b'\\' {
        *j += 1;
        b = *p.get(*j).ok_or(())?;
    }
    *j += 1;
    Ok(b)
}

/// `file.Mkdir`.
pub(super) struct Mkdir;

impl Runner for Mkdir {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let path = tc.string("path");
        let mode = tc.int64("permissions");
        let parents = tc.lookup("createParents");
        if let Some(e) = tc.err() {
            return Err(e);
        }
        let parents = parents.is_some_and(|p| ctx.value_bool(p).unwrap_or(false));
        let pos = ctx.pos(task);
        Ok(Box::new(move || {
            let mut b = std::fs::DirBuilder::new();
            b.recursive(parents);
            dir_mode(&mut b, mode);
            if !parents && std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
                return Ok(None);
            }
            b.create(&path).map_err(|e| {
                path_err("mkdir", &path, &e).wrapf(pos, "failed to create directory")
            })?;
            Ok(None)
        }))
    }
}

#[cfg(unix)]
fn dir_mode(b: &mut std::fs::DirBuilder, mode: i64) {
    use std::os::unix::fs::DirBuilderExt as _;
    b.mode(u32::try_from(mode & 0o7777).unwrap_or(0o777));
}

#[cfg(not(unix))]
fn dir_mode(_: &mut std::fs::DirBuilder, _: i64) {}

/// `file.MkdirTemp`: a new temporary directory (Go's `os.MkdirTemp`).
pub(super) struct MkdirTemp;

impl Runner for MkdirTemp {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let dir = tc.string("dir");
        let pattern = tc.string("pattern");
        if let Some(e) = tc.err() {
            return Err(e);
        }
        let pos = ctx.pos(task);
        Ok(Box::new(move || {
            let dir = if dir.is_empty() {
                std::env::temp_dir().to_string_lossy().into_owned()
            } else {
                dir
            };
            if pattern.contains('/') {
                return Err(TaskError::new(format!(
                    "mkdirtemp {pattern}: pattern contains path separator"
                ))
                .wrapf(pos, "failed to create temporary directory"));
            }
            let (prefix, suffix) = match pattern.rfind('*') {
                Some(i) => (&pattern[..i], &pattern[i + 1..]),
                None => (pattern.as_str(), ""),
            };
            let mut n: u32 = 0;
            loop {
                let name = format!("{prefix}{}{suffix}", random(n));
                let path = format!("{}/{name}", dir.trim_end_matches('/'));
                match std::fs::create_dir(&path) {
                    Ok(()) => {
                        return Ok(Some(Data::Struct(vec![(
                            "path".into(),
                            Data::String(path),
                        )])));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 10_000 => {
                        n += 1;
                    }
                    Err(e) => {
                        let p = format!("{}/{prefix}*{suffix}", dir.trim_end_matches('/'));
                        return Err(path_err("mkdirtemp", &p, &e)
                            .wrapf(pos, "failed to create temporary directory"));
                    }
                }
            }
        }))
    }
}

/// A random decimal name part, as Go's `os.MkdirTemp` uses.
fn random(n: u32) -> u32 {
    use std::hash::{BuildHasher as _, Hasher as _};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u32(n);
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    u32::try_from(h.finish() % 4_294_967_296).unwrap_or(0)
}

/// `file.RemoveAll`: removes `path` and what it contains; `success` says whether it
/// existed.
pub(super) struct RemoveAll;

impl Runner for RemoveAll {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut tc = TaskContext::new(ctx, task);
        let path = tc.string("path");
        if let Some(e) = tc.err() {
            return Err(e);
        }
        let pos = ctx.pos(task);
        Ok(Box::new(move || {
            let success = |b| Ok(Some(Data::Struct(vec![("success".into(), Data::Bool(b))])));
            let fail = |e: &std::io::Error, op: &str| {
                path_err(op, &path, e).wrapf(pos, "failed to remove path")
            };
            let m = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                // A path below a file does not exist either, but fails with ENOTDIR.
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.kind() == std::io::ErrorKind::NotADirectory =>
                {
                    return success(false);
                }
                Err(e) => return Err(fail(&e, "lstat")),
            };
            let r = if m.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            r.map_err(|e| fail(&e, "unlinkat"))?;
            success(true)
        }))
    }
}
