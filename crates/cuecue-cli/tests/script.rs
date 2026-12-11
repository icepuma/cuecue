//! A small testscript runner for `cue`'s CLI tests (`tests/script/*.txtar`, copied unchanged
//! from `cmd/cue/cmd/testdata/script` of cue v0.18.0, Apache-2.0), run against `cuecue`.
//!
//! It implements the testscript commands those scripts use for the commands cuecue covers
//! (`exec`, `cmp`, `cmpenv`, `stdout`, `stderr`, `cd`, `env`, `cp`, `stdin`, `exists`, `rm`,
//! `mkdir`, `mv`, `grep`, `skip`, `stop`). A script using anything else (registries, `go`,
//! `curl`, ...) is *unsupported*. Passing scripts are ratcheted in `tests/script-baseline.txt`;
//! `CUECUE_BLESS=1` rewrites it.

#![allow(clippy::too_many_lines, clippy::match_same_arms)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use cuecue_conformance::parse_txtar;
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
    stdout: String,
    stderr: String,
    stdin: Option<String>,
}

/// `cue` commands cuecue does not implement.
const OUT_OF_SCOPE: &[&str] = &[
    "cmd",
    "trim",
    "fix",
    "login",
    "lsp",
    "exp",
    "completion",
    "add",
];

const SUPPORTED: &[&str] = &[
    "exec", "cmp", "cmpenv", "stdout", "stderr", "cd", "env", "cp", "stdin", "exists", "rm",
    "mkdir", "mv", "grep", "skip", "stop",
];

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

    fn path(&self, p: &str) -> PathBuf {
        self.cwd.join(p)
    }

    fn read(&self, name: &str) -> Result<String, String> {
        match name {
            "stdout" => Ok(self.stdout.clone()),
            "stderr" => Ok(self.stderr.clone()),
            _ => fs::read_to_string(self.path(name)).map_err(|e| format!("read {name}: {e}")),
        }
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
                let prog = arg(0)?;
                if prog != "cue" {
                    return Err(format!("unsupported program {prog}"));
                }
                let mut cmd = Command::new(bin);
                cmd.args(&args[1..])
                    .current_dir(&self.cwd)
                    .env_clear()
                    .envs(self.env.iter().map(|(a, b)| (a, b)))
                    .stdin(if self.stdin.is_some() {
                        Stdio::piped()
                    } else {
                        Stdio::null()
                    })
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut child = cmd.spawn().map_err(|e| e.to_string())?;
                if let Some(s) = self.stdin.take() {
                    use std::io::Write as _;
                    let mut i = child.stdin.take().ok_or("no stdin")?;
                    let _ = i.write_all(s.as_bytes());
                }
                let o = child.wait_with_output().map_err(|e| e.to_string())?;
                self.stdout = String::from_utf8_lossy(&o.stdout).into_owned();
                self.stderr = String::from_utf8_lossy(&o.stderr).into_owned();
                let ok = o.status.success();
                if !maybe && ok == neg {
                    return Err(format!(
                        "exec {}: unexpected {}\nstdout:\n{}stderr:\n{}",
                        args.join(" "),
                        if ok { "success" } else { "failure" },
                        self.stdout,
                        self.stderr
                    ));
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
                let re = Regex::new(&format!("(?m){pat}"))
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
                let got = self.read(&a)?;
                let mut want = self.read(&b)?;
                if w[0] == "cmpenv" {
                    want = self.expand(&want);
                }
                if (got == want) == neg {
                    return Err(format!("{a} and {b} differ\n--- {a}\n{got}--- {b}\n{want}"));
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
                    let data = self.read(s)?;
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
                    let p = self.path(a);
                    let _ = if p.is_dir() {
                        fs::remove_dir_all(&p)
                    } else {
                        fs::remove_file(&p)
                    };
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
            other => return Err(format!("unknown command {other}")),
        }
        Ok(false)
    }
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
        _ if c.starts_with("exec:") => false,
        _ => return None,
    };
    Some(v != neg)
}

fn run_script(bin: &Path, name: &str, text: &str, tmp: &Path) -> Outcome {
    let (comment, sections) = parse_txtar(text);
    if sections.iter().any(|(n, _)| n.starts_with("_registry")) || comment.contains("CUE_REGISTRY1")
    {
        return Outcome::Unsupported("needs a module registry".into());
    }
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
            if prog != "cue" {
                return Outcome::Unsupported(format!("program {prog}"));
            }
            let sub = ws.next().unwrap_or_default();
            if OUT_OF_SCOPE.contains(&sub) {
                return Outcome::Unsupported(format!("cue {sub}"));
            }
            if sub == "get" && ws.next() == Some("go") {
                return Outcome::Unsupported("cue get go".to_owned());
            }
        }
    }
    let work = tmp.join(name);
    let _ = fs::remove_dir_all(&work);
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
    let _ = fs::create_dir_all(&work);
    let w = work.display().to_string();
    let mut s = Script {
        work: work.clone(),
        cwd: work.clone(),
        env: vec![
            ("WORK".into(), w.clone()),
            ("HOME".into(), format!("{w}/.home")),
            ("CUE_CACHE_DIR".into(), format!("{w}/.cache")),
            ("CUE_CONFIG_DIR".into(), format!("{w}/.config")),
            ("CUE_REGISTRY".into(), "none".into()),
            ("PWD".into(), w.clone()),
            ("CUE_LANGUAGE_VERSION".into(), "v0.18.0".into()),
            ("TMPDIR".into(), format!("{w}/.tmp")),
        ],
        stdout: String::new(),
        stderr: String::new(),
        stdin: None,
    };
    let _ = &s.work;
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
                let _ = fs::remove_dir_all(&work);
                return Outcome::Fail(format!("line {}: {line}\n{e}", n + 1));
            }
        }
    }
    let _ = fs::remove_dir_all(&work);
    Outcome::Pass
}

#[test]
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
    let _ = fs::remove_dir_all(&tmp);
    let mut passing = BTreeSet::new();
    let (mut fail, mut unsup) = (0, 0);
    let verbose = std::env::var_os("CUECUE_VERBOSE").is_some();
    for (n, o) in &results {
        match o {
            Outcome::Pass => {
                passing.insert(n.clone());
            }
            Outcome::Fail(e) => {
                fail += 1;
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
