//! A small testscript runner for `cue`'s CLI tests (`tests/script/*.txtar`, copied unchanged
//! from `cmd/cue/cmd/testdata/script` of cue v0.18.0, Apache-2.0), run against `cuecue`.
//!
//! It implements the testscript built-ins those scripts use and the commands Go's `TestScript`
//! adds (`env-fill`, `env-read`, `find-files`, `mod-time`, `strconv-unquote`, `memregistry`,
//! `curl`, ...), and sets up the environment of Go's `cuetestscript.Setup`, including a local
//! registry for each `_registry*` directory (see `registry`). A script using anything else
//! (`go`, `cue` commands cuecue does not implement, ...) is *unsupported*. Passing scripts are ratcheted in
//! `tests/script-baseline.txt`; `CUECUE_BLESS=1` rewrites it.

#![allow(clippy::too_many_lines, clippy::match_same_arms)]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use cuecue_conformance::parse_txtar;

mod curl;
mod programs;
mod registry;
mod timeout;
use regex::Regex;

enum Outcome {
    Pass,
    Fail(String),
    Unsupported(String),
}

struct Script {
    work: PathBuf,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdin: Option<String>,
    /// Commands started with a trailing `&` or `&name&`, collected by `wait`.
    background: Vec<Background>,
    /// Registries started by `memregistry`, stopped when the script ends.
    servers: Vec<registry::Server>,
}

/// A background `exec`: its name (empty if none), command line, expectation and process.
struct Background {
    name: String,
    line: String,
    neg: bool,
    maybe: bool,
    exitzero: bool,
    run: timeout::Running,
    /// `cue_stdinpipe`'s stdin, held open while the command runs.
    _stdin: Option<std::io::PipeWriter>,
}

/// `cue` commands cuecue does not implement.
const OUT_OF_SCOPE: &[&str] = &["lsp", "completion"];

const SUPPORTED: &[&str] = &[
    "exec",
    "cmp",
    "cmpenv",
    "stdout",
    "stderr",
    "cd",
    "env",
    "cp",
    "stdin",
    "exists",
    "rm",
    "mkdir",
    "mv",
    "grep",
    "skip",
    "stop",
    "wait",
    "waitmatch",
    "curl",
    "chmod",
    "symlink",
    "env-fill",
    "env-read",
    "find-files",
    "mod-time",
    "strconv-unquote",
    "memregistry",
    "get-manifest",
    "oauthregistry",
];

/// The program `exec` runs: the `cue` binary (also as Go's `cue_exitzero`, which ignores the
/// exit status, and `cue_stdinpipe`, whose stdin is a pipe nothing writes to), this test
/// binary for `cuectx_export` (see [`main`]), or a host program found on `$PATH`. `None` for
/// the Go toolchain.
fn program(name: &str, bin: &Path) -> Option<PathBuf> {
    match name {
        "cue" | "cue_exitzero" | "cue_stdinpipe" => Some(bin.to_path_buf()),
        programs::CUECTX_EXPORT => std::env::current_exe().ok(),
        "go" | "gofmt" => None,
        "testcmd" => Some(test_bin().join("testcmd")),
        _ => lookpath(name),
    }
}

/// The commands Go's test binary provides (`testcmd`).
fn test_bin() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/bin")
}

/// `exec.LookPath` on the host `$PATH`.
fn lookpath(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return Some(PathBuf::from(name));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// `find-files`: the regular files below `dir`, relative to `work`, one per line.
fn find_files(dir: &Path, work: &Path, out: &mut String) -> Result<(), String> {
    let md = fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if md.is_file() {
        let rel = dir.strip_prefix(work).unwrap_or(dir);
        out.push_str(&rel.to_string_lossy());
        out.push('\n');
        return Ok(());
    }
    if !md.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    entries.sort();
    for e in entries {
        find_files(&e, work, out)?;
    }
    Ok(())
}

/// Go's `strconv.Unquote` for `"..."`, `` `...` `` and `'.'` literals.
fn unquote(lit: &str) -> Result<Vec<u8>, String> {
    let bad = || format!("strconv.Unquote: invalid syntax: {lit}");
    let bytes = lit.as_bytes();
    if bytes.len() < 2 || bytes[0] != bytes[bytes.len() - 1] {
        return Err(bad());
    }
    let (quote, body) = (bytes[0], &lit[1..lit.len() - 1]);
    match quote {
        b'`' if !body.contains('`') => return Ok(body.replace('\r', "").into_bytes()),
        b'"' | b'\'' => {}
        _ => return Err(bad()),
    }
    let mut out = Vec::new();
    let mut cs = body.chars();
    let hex = |cs: &mut std::str::Chars<'_>, n: usize| -> Result<u32, String> {
        let h: String = cs.by_ref().take(n).collect();
        if h.len() != n {
            return Err(bad());
        }
        u32::from_str_radix(&h, 16).map_err(|_| bad())
    };
    while let Some(c) = cs.next() {
        if c == char::from(quote) || c == '\n' {
            return Err(bad());
        }
        if c != '\\' {
            let mut buf = [0; 4];
            out.extend(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        let esc = cs.next().ok_or_else(bad)?;
        let simple = match esc {
            'a' => Some(7),
            'b' => Some(8),
            'f' => Some(12),
            'n' => Some(b'\n'),
            'r' => Some(b'\r'),
            't' => Some(b'\t'),
            'v' => Some(11),
            '\\' => Some(b'\\'),
            '\'' if quote == b'\'' => Some(b'\''),
            '"' if quote == b'"' => Some(b'"'),
            _ => None,
        };
        if let Some(x) = simple {
            out.push(x);
            continue;
        }
        let code = match esc {
            'x' => {
                out.push(u8::try_from(hex(&mut cs, 2)?).map_err(|_| bad())?);
                continue;
            }
            '0'..='7' => {
                let rest: String = cs.by_ref().take(2).collect();
                let v = u32::from_str_radix(&format!("{esc}{rest}"), 8).map_err(|_| bad())?;
                out.push(u8::try_from(v).map_err(|_| bad())?);
                continue;
            }
            'u' => hex(&mut cs, 4)?,
            'U' => hex(&mut cs, 8)?,
            _ => return Err(bad()),
        };
        let c = char::from_u32(code).ok_or_else(bad)?;
        let mut buf = [0; 4];
        out.extend(c.encode_utf8(&mut buf).as_bytes());
    }
    Ok(out)
}

/// Splits a script line into words: `'...'` quotes, `$VAR`/`${VAR}` expansion, `#` comments.
fn words(line: &str, env: &dyn Fn(&str) -> String) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut any = false;
    let mut cs = line.chars().peekable();
    while let Some(c) = cs.next() {
        match c {
            '\'' => {
                any = true;
                for c in cs.by_ref() {
                    if c == '\'' {
                        // `''` inside quotes is a literal quote.
                        break;
                    }
                    cur.push(c);
                }
                if cs.peek() == Some(&'\'') {
                    cur.push('\'');
                }
            }
            '#' if !any && cur.is_empty() => break,
            '$' => {
                any = true;
                let name: String = if cs.peek() == Some(&'{') {
                    cs.next();
                    cs.by_ref().take_while(|&c| c != '}').collect()
                } else {
                    let mut n = String::new();
                    while let Some(&c) = cs.peek() {
                        if c.is_ascii_alphanumeric() || c == '_' {
                            n.push(c);
                            cs.next();
                        } else {
                            break;
                        }
                    }
                    n
                };
                if name.is_empty() {
                    cur.push('$');
                } else {
                    cur.push_str(&env(&name));
                }
            }
            c if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

impl Script {
    fn getenv(&self, k: &str) -> String {
        match k {
            "/" => "/".into(),
            ":" => ":".into(),
            _ => self
                .env
                .iter()
                .rev()
                .find(|(n, _)| n == k)
                .map_or_else(String::new, |(_, v)| v.clone()),
        }
    }

    /// `p` against the script's directory, cleaned as Go's `filepath.Join` does (so that `cd ..`
    /// leaves a `$PWD` without `..`).
    fn path(&self, p: &str) -> PathBuf {
        use std::path::Component;
        let mut out = PathBuf::new();
        for c in self.cwd.join(p).components() {
            match c {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !out.pop() {
                        out.push(c);
                    }
                }
                c => out.push(c),
            }
        }
        out
    }

    fn read_bytes(&self, name: &str) -> Result<Vec<u8>, String> {
        match name {
            "stdout" => Ok(self.stdout.clone()),
            "stderr" => Ok(self.stderr.clone()),
            _ => fs::read(self.path(name)).map_err(|e| format!("read {name}: {e}")),
        }
    }

    /// Stops the background commands still running at the end of the script; their status
    /// is ignored, as in Go.
    fn wait_background(&mut self) {
        for b in self.background.drain(..) {
            b.run.kill();
        }
    }

    /// The running background command `name`.
    fn find_background(&self, name: &str) -> Result<usize, String> {
        self.background
            .iter()
            .position(|b| !name.is_empty() && b.name == name)
            .ok_or_else(|| format!("unknown background process {name:?}"))
    }

    fn read(&self, name: &str) -> Result<String, String> {
        self.read_bytes(name)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// Checks an exec's exit status against `!`/`?` and records its output.
    fn finish(
        &mut self,
        line: &str,
        (neg, maybe, exitzero): (bool, bool, bool),
        o: std::process::Output,
    ) -> Result<(), String> {
        self.stdout = o.stdout;
        self.stderr = o.stderr;
        let ok = exitzero || o.status.success();
        if !maybe && ok == neg {
            return Err(format!(
                "exec {line}: unexpected {}\nstdout:\n{}stderr:\n{}",
                if ok { "success" } else { "failure" },
                String::from_utf8_lossy(&self.stdout),
                String::from_utf8_lossy(&self.stderr)
            ));
        }
        Ok(())
    }

    fn expand(&self, s: &str) -> String {
        let re = Regex::new(r"\$\{([^}]+)\}|\$([A-Za-z_][A-Za-z0-9_]*)").expect("regex");
        re.replace_all(s, |c: &regex::Captures<'_>| {
            self.getenv(c.get(1).or_else(|| c.get(2)).map_or("", |m| m.as_str()))
        })
        .into_owned()
    }

    /// Runs one command; `Ok(true)` stops the script early.
    fn run(&mut self, neg: bool, maybe: bool, w: &[String], bin: &Path) -> Result<bool, String> {
        let args = &w[1..];
        let arg = |i: usize| {
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("{}: missing argument", w[0]))
        };
        match w[0].as_str() {
            "skip" | "stop" => return Ok(true),
            "exec" => {
                let name = arg(0)?;
                // `&` or `&name&` (testscript's `backgroundSpecifier`).
                let bg_name = |l: &str| {
                    let n = l.strip_prefix('&')?;
                    if n.is_empty() {
                        return Some(String::new());
                    }
                    let n = n.strip_suffix('&')?;
                    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
                        .then(|| n.to_owned())
                };
                let (args, bg) = match args.split_last() {
                    Some((l, rest)) if !rest.is_empty() && bg_name(l).is_some() => {
                        (rest, bg_name(l))
                    }
                    _ => (args, None),
                };
                let prog = program(&name, bin)
                    .ok_or_else(|| format!("exec: {name:?}: executable file not found in $PATH"))?;
                let mut cmd = Command::new(prog);
                cmd.args(&args[1..])
                    .current_dir(&self.cwd)
                    .env_clear()
                    .envs(self.env.iter().map(|(a, b)| (a, b)))
                    .stdin(Stdio::null());
                if name == programs::CUECTX_EXPORT {
                    cmd.env(programs::PROGRAM_ENV, programs::CUECTX_EXPORT);
                }
                let mut stdin = self.stdin.take();
                // Go's `mainStdinPipe`: stdin is a pipe whose write end stays open, as a
                // terminal's would, so a task passing stdin on must not wait for its end.
                let mut held = None;
                if name == "cue_stdinpipe" {
                    let (r, w) = std::io::pipe().map_err(|e| e.to_string())?;
                    cmd.stdin(r);
                    held = Some(w);
                    stdin = None;
                }
                let line = args.join(" ");
                let exitzero = name == "cue_exitzero";
                if let Some(name) = bg {
                    if self.find_background(&name).is_ok() {
                        return Err(format!("duplicate background process name {name:?}"));
                    }
                    let run = timeout::spawn(&mut cmd, stdin.as_deref())?;
                    self.background.push(Background {
                        name,
                        line,
                        neg,
                        maybe,
                        exitzero,
                        run,
                        _stdin: held,
                    });
                    self.stdout.clear();
                    self.stderr.clear();
                } else {
                    let o = timeout::output(&mut cmd, stdin.as_deref())?;
                    drop(held);
                    self.finish(&line, (neg, maybe, exitzero), o)?;
                }
            }
            "wait" => {
                if args.len() > 1 {
                    return Err("usage: wait [name]".into());
                }
                let bgs = match args.first() {
                    Some(name) => {
                        let i = self.find_background(name)?;
                        vec![self.background.remove(i)]
                    }
                    None => std::mem::take(&mut self.background),
                };
                // Each background command's output is appended in start order, as in Go.
                let (mut out, mut err) = (Vec::new(), Vec::new());
                for b in bgs {
                    let o = b.run.wait()?;
                    self.finish(&b.line, (b.neg, b.maybe, b.exitzero), o)?;
                    out.append(&mut self.stdout);
                    err.append(&mut self.stderr);
                }
                self.stdout = out;
                self.stderr = err;
            }
            "curl" => {
                self.stdout = curl::curl(neg, args)?;
                self.stderr.clear();
            }
            "waitmatch" => {
                let (stderr, args) = match args.split_first() {
                    Some((f, rest)) if f == "-stderr" => (true, rest),
                    _ => (false, args),
                };
                let [name, pat, vars @ ..] = args else {
                    return Err("usage: waitmatch [-stderr] command pattern [var...]".into());
                };
                let b = &self.background[self.find_background(name)?];
                let re = Regex::new(pat).map_err(|e| format!("bad regexp {pat}: {e}"))?;
                let n = re.captures_len() - 1;
                if vars.len() > n {
                    return Err(format!(
                        "cannot set {} variables from {n} subexpressions",
                        vars.len()
                    ));
                }
                let (out, stream) = if stderr {
                    (&b.run.stderr, "stderr")
                } else {
                    (&b.run.stdout, "stdout")
                };
                let want = format!("a line matching `{pat}` to {stream}");
                let m = out
                    .wait_line(&re)
                    .map_err(|_| {
                        format!("test timed out while waiting for {name:?} to print {want}")
                    })?
                    .ok_or_else(|| format!("{name:?} exited without printing {want}"))?;
                for (k, v) in vars.iter().zip(m) {
                    self.env.push((k.clone(), v));
                }
            }
            "stdout" | "stderr" | "grep" => {
                let mut i = 0;
                let mut count = None;
                if args.first().is_some_and(|a| a.starts_with("-count=")) {
                    count = args[0]["-count=".len()..].parse::<usize>().ok();
                    i = 1;
                }
                let pat = arg(i)?;
                let text = if w[0] == "grep" {
                    self.read(&arg(i + 1)?)?
                } else {
                    self.read(&w[0])?
                };
                let re = Regex::new(&format!("(?m){}", go_literal_braces(&pat)))
                    .map_err(|e| format!("bad regexp {pat}: {e}"))?;
                let n = re.find_iter(&text).count();
                let ok = count.map_or(n > 0, |c| n == c);
                if ok == neg {
                    return Err(format!(
                        "{} {}pattern {pat:?}; text:\n{text}",
                        w[0],
                        if neg { "unexpected " } else { "no match for " }
                    ));
                }
            }
            "cmp" | "cmpenv" => {
                let (a, b) = (arg(0)?, arg(1)?);
                let got = self.read_bytes(&a)?;
                let mut want = self.read_bytes(&b)?;
                if w[0] == "cmpenv" {
                    want = self.expand(&String::from_utf8_lossy(&want)).into_bytes();
                }
                if (got == want) == neg {
                    return Err(format!(
                        "{a} and {b} differ\n--- {a}\n{}--- {b}\n{}",
                        String::from_utf8_lossy(&got),
                        String::from_utf8_lossy(&want)
                    ));
                }
            }
            "cd" => {
                let d = self.path(&arg(0)?);
                if !d.is_dir() {
                    return Err(format!("cd: no directory {}", d.display()));
                }
                self.cwd = d;
                let pwd = self.cwd.display().to_string();
                self.env.push(("PWD".into(), pwd));
            }
            "env" => {
                for a in args {
                    if let Some((k, v)) = a.split_once('=') {
                        self.env.push((k.into(), v.into()));
                    }
                }
            }
            "stdin" => self.stdin = Some(self.read(&arg(0)?)?),
            "cp" => {
                let dst = self.path(args.last().ok_or("cp: no args")?);
                for s in &args[..args.len() - 1] {
                    let data = self.read_bytes(s)?;
                    let to = if dst.is_dir() {
                        dst.join(Path::new(s).file_name().unwrap_or_default())
                    } else {
                        dst.clone()
                    };
                    fs::write(&to, data).map_err(|e| e.to_string())?;
                }
            }
            "exists" => {
                for a in args.iter().filter(|a| !a.starts_with('-')) {
                    if self.path(a).exists() == neg {
                        return Err(format!("exists {a}: {}", !neg));
                    }
                }
            }
            "rm" => {
                for a in args {
                    // Like go-internal's `removeAll`, read-only trees (the module cache) go too.
                    let p = self.path(a);
                    if p.is_dir() && !p.is_symlink() {
                        remove_all(&p);
                    } else {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
            "mkdir" => {
                for a in args {
                    fs::create_dir_all(self.path(a)).map_err(|e| e.to_string())?;
                }
            }
            "mv" => {
                fs::rename(self.path(&arg(0)?), self.path(&arg(1)?)).map_err(|e| e.to_string())?;
            }
            "chmod" => {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = u32::from_str_radix(&arg(0)?, 8).map_err(|e| format!("chmod: {e}"))?;
                for a in &args[1..] {
                    fs::set_permissions(self.path(a), fs::Permissions::from_mode(mode))
                        .map_err(|e| e.to_string())?;
                }
            }
            "symlink" => {
                // `symlink file -> target`: the target is used as written.
                if args.len() != 3 || args[1] != "->" {
                    return Err("usage: symlink file -> target".into());
                }
                std::os::unix::fs::symlink(&args[2], self.path(&args[0]))
                    .map_err(|e| e.to_string())?;
            }
            "env-fill" => {
                for a in args {
                    let data = self.read(a)?;
                    fs::write(self.path(a), self.expand(&data)).map_err(|e| e.to_string())?;
                }
            }
            "env-read" => {
                let data = self.read(&arg(1)?)?;
                let v = data.strip_suffix('\n').unwrap_or(&data).to_owned();
                self.env.push((arg(0)?, v));
            }
            "find-files" => {
                let mut out = String::new();
                for a in args {
                    find_files(&self.path(a), &self.work, &mut out)?;
                }
                self.stdout = out.into_bytes();
            }
            "mod-time" => {
                let m = fs::metadata(self.path(&arg(0)?))
                    .and_then(|m| m.modified())
                    .map_err(|e| e.to_string())?;
                let ns = m
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos();
                self.stdout = ns.to_string().into_bytes();
            }
            "memregistry" => {
                let (name, flags) = args.split_last().ok_or("usage: memregistry [-auth=username:password] [-error=CODE[:message]] <envvar-name>")?;
                let s = match registry::memregistry(flags) {
                    Ok(s) => s,
                    Err(None) => return Err("usage: memregistry [-auth=username:password] [-error=CODE[:message]] <envvar-name>".into()),
                    Err(Some(e)) if neg => {
                        self.stderr = e.into_bytes();
                        return Ok(false);
                    }
                    Err(Some(e)) => return Err(e),
                };
                self.env.push((name.clone(), s.host.clone()));
                self.servers.push(s);
            }
            "oauthregistry" => {
                let [mode] = args else {
                    return Err("usage: oauthregistry <mode>".into());
                };
                if neg {
                    return Err("usage: oauthregistry <mode>".into());
                }
                let s = registry::Server::oauth(mode)
                    .map_err(|e| e.unwrap_or_else(|| format!("unknown mode: {mode:?}")))?;
                self.env
                    .push(("CUE_REGISTRY".into(), format!("{}+insecure", s.host)));
                self.servers.push(s);
            }
            "get-manifest" => {
                if args.len() != 2 {
                    return Err("usage: get-manifest OCI-ref@tag dest-file".into());
                }
                let data = get_manifest(&args[0])?;
                fs::write(self.path(&args[1]), data).map_err(|e| e.to_string())?;
            }
            "strconv-unquote" => {
                let mut out = Vec::new();
                for a in args {
                    out.extend(unquote(a)?);
                    out.push(b'\n');
                }
                self.stdout = out;
            }
            other => return Err(format!("unknown command {other}")),
        }
        Ok(false)
    }
}

/// `get-manifest`: the manifest `host/repository:tag` refers to, fetched over plain HTTP from a
/// test registry.
/// Go's RE2 reads a `{` that does not start a repetition (`{n}`, `{n,}`, `{n,m}`) as a literal;
/// Rust's `regex` rejects it, so escape those.
fn go_literal_braces(pat: &str) -> String {
    let rep = Regex::new(r"^\{\d+(,\d*)?\}").expect("regex");
    let mut out = String::with_capacity(pat.len());
    let mut chars = pat.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                if let Some((_, n)) = chars.next() {
                    out.push(n);
                }
            }
            '{' if !rep.is_match(&pat[i..]) => out.push_str("\\{"),
            _ => out.push(c),
        }
    }
    out
}

fn get_manifest(reference: &str) -> Result<Vec<u8>, String> {
    use std::io::{Read as _, Write as _};
    let bad = || format!("invalid OCI reference {reference:?}");
    let (host, rest) = reference.split_once('/').ok_or_else(bad)?;
    let (repo, tag) = rest
        .rsplit_once(':')
        .ok_or_else(|| format!("no tag in OCI reference {reference:?}"))?;
    let mut conn = std::net::TcpStream::connect(host).map_err(|e| e.to_string())?;
    write!(
        conn,
        "GET /v2/{repo}/manifests/{tag} HTTP/1.1\r\nHost: {host}\r\nAccept: application/vnd.oci.image.manifest.v1+json\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    conn.shutdown(std::net::Shutdown::Write)
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    conn.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed HTTP rawonse")?;
    let head = String::from_utf8_lossy(&raw[..header_end]);
    if !head.starts_with("HTTP/1.1 200") {
        return Err(format!(
            "get-manifest: {}",
            head.lines().next().unwrap_or("")
        ));
    }
    Ok(raw[header_end + 4..].to_vec())
}

/// Removes a work tree, first making everything in it writable: the module cache is read-only
/// and scripts `chmod` files.
fn remove_all(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    fn writable(p: &Path) {
        let Ok(md) = fs::symlink_metadata(p) else {
            return;
        };
        if md.file_type().is_symlink() {
            return;
        }
        let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
        if md.is_dir() {
            for e in fs::read_dir(p).into_iter().flatten().flatten() {
                writable(&e.path());
            }
        }
    }
    writable(dir);
    let _ = fs::remove_dir_all(dir);
}

/// Evaluates a `[cond]` prefix; `None` if the condition is unknown.
fn cond(c: &str) -> Option<bool> {
    let (neg, c) = c.strip_prefix('!').map_or((false, c), |r| (true, r));
    let v = match c {
        "short" => false,
        "long" => true,
        "windows" => cfg!(windows),
        "unix" => cfg!(unix),
        "darwin" => cfg!(target_os = "macos"),
        "linux" => cfg!(target_os = "linux"),
        "race" => false,
        "symlink" => cfg!(unix),
        _ if c.starts_with("exec:") => lookpath(&c["exec:".len()..]).is_some(),
        // `[go1.N]`: the Go release is at least 1.N. cuecue follows the oracle, built with
        // Go 1.27 (its module zips use Go 1.27's compress/flate).
        _ if c.starts_with("go1.") => c["go1.".len()..].parse::<u32>().ok()? <= 27,
        _ => return None,
    };
    Some(v != neg)
}

fn run_script(bin: &Path, name: &str, text: &str, tmp: &Path) -> Outcome {
    let (comment, sections) = parse_txtar(text);
    // Pre-scan: unsupported commands or conditions make the script unsupported.
    for line in comment.lines() {
        let mut l = line.trim();
        while let Some(r) = l.strip_prefix('[') {
            let Some((c, rest)) = r.split_once(']') else {
                break;
            };
            if cond(c).is_none() {
                return Outcome::Unsupported(format!("condition [{c}]"));
            }
            l = rest.trim_start();
        }
        let l = l.trim_start_matches(['!', '?']).trim_start();
        let cmd = l.split_whitespace().next().unwrap_or_default();
        if !cmd.is_empty() && !cmd.starts_with('#') && !SUPPORTED.contains(&cmd) {
            return Outcome::Unsupported(format!("command {cmd}"));
        }
        let mut ws = l.split_whitespace().skip(1);
        if cmd == "exec" {
            let prog = ws.next().unwrap_or_default();
            if program(prog, bin).is_none() {
                return Outcome::Unsupported(format!("program {prog}"));
            }
            if !matches!(prog, "cue" | "cue_exitzero" | "cue_stdinpipe") {
                continue;
            }
            let sub = ws.next().unwrap_or_default();
            if OUT_OF_SCOPE.contains(&sub) {
                return Outcome::Unsupported(format!("cue {sub}"));
            }
            if sub == "exp" && !matches!(ws.clone().next(), Some("ast" | "gengotypes" | "writefs"))
            {
                return Outcome::Unsupported(format!("cue exp {}", ws.next().unwrap_or_default()));
            }
            if sub == "get" && ws.next() == Some("go") {
                return Outcome::Unsupported("cue get go".to_owned());
            }
        }
    }
    // Go's testscript names the work directory `script-<name>`.
    let work = tmp.join(format!("script-{name}"));
    remove_all(&work);
    for (path, body) in &sections {
        let p = work.join(path);
        if path.ends_with('/') {
            let _ = fs::create_dir_all(&p);
            continue;
        }
        if let Some(d) = p.parent() {
            let _ = fs::create_dir_all(d);
        }
        // Like Go's txtar, every non-empty file ends in a newline.
        let body = if body.is_empty() || body.ends_with('\n') {
            body.clone()
        } else {
            format!("{body}\n")
        };
        if let Err(e) = fs::write(&p, body) {
            return Outcome::Fail(format!("write {path}: {e}"));
        }
    }
    let _ = fs::create_dir_all(work.join(".tmp"));
    // Go's `setupModuleRoot`: a module above every work directory, so loading never walks up
    // into the host's directories.
    let _ = fs::create_dir(tmp.join("cue.mod"));
    let w = work.display().to_string();
    let mut env: Vec<(String, String)> = vec![
        ("WORK".into(), w.clone()),
        // Go's TestScript puts the commands of its test binary on `$PATH`.
        (
            "PATH".into(),
            std::env::join_paths([tmp.join("bin"), test_bin()].into_iter().chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
            ))
            .map_or(String::new(), |p| p.to_string_lossy().into_owned()),
        ),
        ("HOME".into(), format!("{w}/.home")),
        ("TMPDIR".into(), format!("{w}/.tmp")),
        ("CUE_CONFIG_DIR".into(), format!("{w}/.config")),
        ("PWD".into(), w.clone()),
        // `cuetestscript.Setup`.
        ("CUE_CACHE_DIR".into(), format!("{w}/.tmp/cache")),
        ("CUE_LANGUAGE_VERSION".into(), "v0.18.0".into()),
        ("CUE_LANGUAGE_VERSION_BUGFIX".into(), "v0.18.99".into()),
        ("CUE_REGISTRY".into(), "none".into()),
        // `gotooltest.Setup`: the Go toolchain's target (`cmpenv` expands `$GOOS`).
        ("GOOS".into(), go_os().into()),
        ("GOARCH".into(), go_arch().into()),
    ];
    // Held until the script ends.
    let _servers = match registry::setup(&work) {
        Ok((renv, servers)) => {
            env.extend(renv);
            servers
        }
        Err(e) => {
            remove_all(&work);
            return Outcome::Fail(format!("setup: {e}"));
        }
    };
    // `goproxytest.Setup`.
    let _goproxy = match registry::goproxy(&work) {
        Ok(Some((penv, server))) => {
            env.extend(penv);
            Some(server)
        }
        Ok(None) => None,
        Err(e) => {
            remove_all(&work);
            return Outcome::Fail(format!("setup: {e}"));
        }
    };
    let mut s = Script {
        work: work.clone(),
        cwd: work.clone(),
        env,
        stdout: Vec::new(),
        stderr: Vec::new(),
        stdin: None,
        background: Vec::new(),
        servers: Vec::new(),
    };
    for (n, line) in comment.lines().enumerate() {
        let mut l = line.trim();
        let mut skip = false;
        while let Some(r) = l.strip_prefix('[') {
            let Some((c, rest)) = r.split_once(']') else {
                break;
            };
            skip |= !cond(c).unwrap_or(false);
            l = rest.trim_start();
        }
        if skip {
            continue;
        }
        let (neg, l) = l
            .strip_prefix('!')
            .map_or((false, l), |r| (true, r.trim_start()));
        let (maybe, l) = l
            .strip_prefix('?')
            .map_or((false, l), |r| (true, r.trim_start()));
        let w = words(l, &|k| s.getenv(k));
        if w.is_empty() {
            continue;
        }
        match s.run(neg, maybe, &w, bin) {
            Ok(true) => break,
            Ok(false) => {}
            Err(e) => {
                s.wait_background();
                remove_all(&work);
                return Outcome::Fail(format!("line {}: {line}\n{e}", n + 1));
            }
        }
    }
    s.wait_background();
    remove_all(&work);
    Outcome::Pass
}

fn main() {
    if std::env::var_os(programs::PROGRAM_ENV).is_some_and(|p| p == programs::CUECTX_EXPORT) {
        programs::cuectx_export();
    }
    if !libtest_selects("scripts") {
        return;
    }
    if let Err(e) = scripts() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

/// The part of libtest's command line that cargo and cargo-nextest use, for this binary's one
/// test `name`: `--list` lists it (none is ignored), and a filter (exact with `--exact`) or
/// `--ignored` selects it or not. Whether to run it.
fn libtest_selects(name: &str) -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    let mut filters = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            // Options whose value is the next argument.
            "--format" | "--skip" | "--test-threads" | "--color" | "--logfile" | "-Z" => {
                it.next();
            }
            a if a.starts_with('-') => {}
            a => filters.push(a),
        }
    }
    let selected = !flag("--ignored")
        && (filters.is_empty()
            || filters.iter().any(|f| {
                if flag("--exact") {
                    *f == name
                } else {
                    name.contains(f)
                }
            }));
    if flag("--list") {
        if selected {
            println!("{name}: test");
        }
        return false;
    }
    selected
}

fn scripts() -> Result<(), String> {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_cuecue"));
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut names: Vec<String> = fs::read_dir(dir.join("script"))
        .map_err(|e| e.to_string())?
        .filter_map(|e| {
            e.ok()?
                .file_name()
                .to_str()?
                .strip_suffix(".txtar")
                .map(str::to_owned)
        })
        .collect();
    names.sort();
    let filter = std::env::var("CUECUE_SCRIPT").ok();
    let tmp = std::env::temp_dir().join(format!("cuecue-script-{}", std::process::id()));
    // Go's testscript runs `cue` from the scripts' `$PATH` as the binary under test, so
    // `cue cmd` tasks that run `cue` (such as `exec.Run & {cmd: ["cue", ...]}`) use it too.
    let _ = fs::create_dir_all(tmp.join("bin"));
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(&bin, tmp.join("bin").join("cue"));
    let results: Vec<(String, Outcome)> = std::thread::scope(|sc| {
        let chunks: Vec<Vec<String>> = (0..4)
            .map(|i| names.iter().skip(i).step_by(4).cloned().collect())
            .collect();
        let hs: Vec<_> = chunks
            .into_iter()
            .map(|chunk| {
                let (bin, dir, tmp, filter) = (&bin, &dir, &tmp, &filter);
                sc.spawn(move || {
                    chunk
                        .into_iter()
                        .filter(|n| filter.as_ref().is_none_or(|f| n.contains(f.as_str())))
                        .map(|n| {
                            let text =
                                fs::read_to_string(dir.join("script").join(format!("{n}.txtar")))
                                    .unwrap_or_default();
                            let o = run_script(bin, &n, &text, tmp);
                            (n, o)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        hs.into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    remove_all(&tmp);
    let mut passing = BTreeSet::new();
    let (mut fail, mut unsup) = (0, 0);
    let verbose = std::env::var_os("CUECUE_VERBOSE").is_some();
    // `CUECUE_SCRIPT_FAILURES=path`: every failure as `=== name` and its detail (for
    // `scripts/parity-report.sh`).
    let mut failures = String::new();
    for (n, o) in &results {
        match o {
            Outcome::Pass => {
                passing.insert(n.clone());
            }
            Outcome::Fail(e) => {
                fail += 1;
                let _ = writeln!(failures, "=== {n}\n{e}");
                if verbose {
                    println!("FAIL {n}: {e}\n");
                }
            }
            Outcome::Unsupported(why) => {
                unsup += 1;
                if verbose {
                    println!("UNSUPPORTED {n}: {why}");
                }
            }
        }
    }
    println!(
        "scripts: {} pass, {fail} fail, {unsup} unsupported",
        passing.len()
    );
    if let Some(path) = std::env::var_os("CUECUE_SCRIPT_FAILURES") {
        fs::write(path, &failures).map_err(|e| e.to_string())?;
    }
    if filter.is_some() {
        return Ok(());
    }
    let baseline_path = dir.join("script-baseline.txt");
    if std::env::var_os("CUECUE_BLESS").is_some_and(|v| v == "1") {
        let mut t = String::from("# Passing CLI scripts. Rewrite with CUECUE_BLESS=1.\n");
        for n in &passing {
            t.push_str(n);
            t.push('\n');
        }
        return fs::write(&baseline_path, t).map_err(|e| e.to_string());
    }
    let baseline: BTreeSet<String> = fs::read_to_string(&baseline_path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let regressed: Vec<_> = baseline.difference(&passing).collect();
    for n in &regressed {
        println!("REGRESSED {n}");
    }
    for n in passing.difference(&baseline) {
        println!("newly passing: {n}");
    }
    if regressed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} scripts regressed", regressed.len()))
    }
}

/// Go's `runtime.GOOS` for this host.
fn go_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        o => o,
    }
}

/// Go's `runtime.GOARCH` for this host.
fn go_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        "x86" => "386",
        a => a,
    }
}
