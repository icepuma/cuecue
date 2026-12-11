//! Command-line inputs: CUE packages and files, data files (`.json`, `.yaml`, `.toml`,
//! `.jsonl`, qualified `json: f`, stdin `-`) and `-e` expressions, loaded into one
//! [`cuecue::Context`].
//!
//! The embedding API only loads CUE, so data files and non-path expressions become generated
//! CUE files in an overlay over the real filesystem; positions in errors are mapped back to the
//! data file (or `--expression`).
// ponytail: data files and expressions go through generated CUE files; replace with
// `cuecue` API support for data inputs and expression compilation when it lands.

use std::collections::HashMap;
use std::io::{self, Read as _};

use cuecue::{FileSystem, OsFs};
use cuecue_encoding::{Data, FileId, json, toml, yaml};
use cuecue_load::DirEntry;

use crate::cuetext::Gen;
use crate::{Fail, Result};

/// The data formats `cue` reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DataFmt {
    Json,
    Jsonl,
    Yaml,
    Toml,
}

/// One non-CUE input, decoded later.
#[derive(Debug)]
pub(crate) struct DataFile {
    /// As `cue` names it in positions: `./a.json` or `-`.
    pub display: String,
    /// As `cue` names it in decode errors that carry no position (an absolute path or `-`).
    pub long_name: String,
    pub fmt: DataFmt,
    pub src: String,
}

/// The classified positional arguments.
#[derive(Debug, Default)]
pub(crate) struct Inputs {
    /// Packages, directories and `.cue` files, relative to the filesystem root.
    pub cue: Vec<String>,
    pub data: Vec<DataFile>,
    /// CUE read from stdin.
    pub stdin_cue: Option<String>,
}

fn data_fmt(q: &str) -> Option<DataFmt> {
    Some(match q {
        "json" => DataFmt::Json,
        "jsonl" | "ldjson" | "ndjson" => DataFmt::Jsonl,
        "yaml" | "yml" => DataFmt::Yaml,
        "toml" => DataFmt::Toml,
        _ => return None,
    })
}

/// The filesystem view: rooted at the module root (or the working directory), with the
/// working directory relative to it.
#[derive(Debug)]
pub(crate) struct Env {
    pub root: std::path::PathBuf,
    /// The working directory relative to `root` (`""` when they are the same).
    pub cwd: String,
}

impl Env {
    pub(crate) fn new() -> Result<Env> {
        let cwd = std::env::current_dir().map_err(|e| Fail::new(e.to_string()))?;
        let mut root = cwd.clone();
        let mut d = Some(cwd.as_path());
        while let Some(p) = d {
            if p.join("cue.mod").exists() {
                root = p.to_path_buf();
                break;
            }
            d = p.parent();
        }
        let rel = cwd.strip_prefix(&root).map_or_else(
            |_| String::new(),
            |p| p.to_string_lossy().replace('\\', "/"),
        );
        Ok(Env { root, cwd: rel })
    }

    /// A path relative to the filesystem root.
    pub(crate) fn path(&self, arg: &str) -> String {
        if self.cwd.is_empty() {
            return arg.to_owned();
        }
        let a = arg.strip_prefix("./").unwrap_or(arg);
        if a == "." {
            format!("./{}", self.cwd)
        } else {
            format!("./{}/{a}", self.cwd)
        }
    }

    /// Rewrites a position's file (relative to the root) as `cue` shows it (relative to the
    /// working directory).
    fn display(&self, p: &str) -> String {
        if self.cwd.is_empty() {
            return p.to_owned();
        }
        let rest = p.strip_prefix("./").unwrap_or(p);
        if let Some(r) = rest.strip_prefix(&format!("{}/", self.cwd)) {
            return format!("./{r}");
        }
        let ups = self.cwd.split('/').count();
        format!("{}{rest}", "../".repeat(ups))
    }
}

/// Splits positional arguments into CUE and data inputs and reads the data.
pub(crate) fn classify(env: &Env, args: &[String]) -> Result<Inputs> {
    let mut inp = Inputs::default();
    let mut qual: Option<String> = None;
    for a in args {
        let (q, name) = match a.split_once(':') {
            Some((q, n))
                if !q.is_empty()
                    && !q.contains(['/', '.'])
                    && q.chars().all(|c| c.is_ascii_alphanumeric()) =>
            {
                (Some(q.to_owned()), n)
            }
            _ => (None, a.as_str()),
        };
        if name.is_empty() {
            qual = q;
            continue;
        }
        let q = q.or_else(|| qual.take());
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e)
            .filter(|_| !name.ends_with('/'));
        let fmt = match q.as_deref() {
            Some("cue") => None,
            Some(q) => Some(data_fmt(q).ok_or_else(|| Fail::new(format!("unknown filetype {q}")))?),
            None => ext.and_then(data_fmt),
        };
        let Some(fmt) = fmt else {
            if name == "-" {
                inp.stdin_cue = Some(read_stdin()?);
            } else if q.is_some() || ext == Some("cue") {
                inp.cue.push(env.path(name));
            } else {
                // Packages, directories, `./...` and `dir:pkg` keep their qualifier.
                inp.cue.push(env.path(a));
            }
            continue;
        };
        let (src, display, long_name) = if name == "-" {
            (read_stdin()?, "-".to_owned(), "-".to_owned())
        } else {
            let abs = std::env::current_dir().map_or_else(|_| name.into(), |d| d.join(name));
            let src = std::fs::read_to_string(name).map_err(|e| {
                Fail::new(if e.kind() == io::ErrorKind::NotFound {
                    format!("stat {}: no such file or directory", abs.display())
                } else {
                    format!("open {}: {e}", abs.display())
                })
            })?;
            let display =
                if name.starts_with("./") || name.starts_with("../") || name.starts_with('/') {
                    name.to_owned()
                } else {
                    format!("./{name}")
                };
            (src, display, abs.display().to_string())
        };
        inp.data.push(DataFile {
            display,
            long_name,
            fmt,
            src,
        });
    }
    Ok(inp)
}

fn read_stdin() -> Result<String> {
    let mut s = String::new();
    io::stdin()
        .read_to_string(&mut s)
        .map_err(|e| Fail::new(format!("read stdin: {e}")))?;
    Ok(s)
}

impl DataFile {
    /// Decodes the file, with errors as `cue` prints them.
    pub(crate) fn decode(&self) -> Result<Data<'_>> {
        let r = match self.fmt {
            DataFmt::Json => json::decode(&self.src, FileId(0)),
            DataFmt::Jsonl => json::decode_stream(&self.src, FileId(0)),
            DataFmt::Yaml => yaml::decode_stream(&self.src, FileId(0)),
            DataFmt::Toml => toml::decode(&self.src, FileId(0)),
        };
        r.map_err(|e| {
            let mut m = e.cue_message(&self.long_name);
            if e.location == cuecue_encoding::Location::Span
                && let Some(sp) = e.span
            {
                let lc = cuecue_encoding::line_col(&self.src, sp);
                m = format!("{m}:\n    {}:{}:{}", self.display, lc.line, lc.col);
            }
            Fail::new(m)
        })
    }
}

/// A generated file and how to map its positions back.
#[derive(Debug)]
struct Generated {
    /// The overlay path (relative to the filesystem root).
    path: String,
    /// What `cue` calls the source in positions.
    display: String,
    gen_lines: Vec<u32>,
    src_lines: Vec<u32>,
    /// `(generated offset, source offset)`, sorted by generated offset.
    map: Vec<(u32, u32)>,
}

fn line_starts(s: &str) -> Vec<u32> {
    std::iter::once(0)
        .chain(
            s.match_indices('\n')
                .map(|(i, _)| u32::try_from(i + 1).unwrap_or(u32::MAX)),
        )
        .collect()
}

impl Generated {
    fn new(
        path: String,
        display: String,
        gen_src: &str,
        src: &str,
        map: Vec<(u32, u32)>,
    ) -> Generated {
        Generated {
            path,
            display,
            gen_lines: line_starts(gen_src),
            src_lines: line_starts(src),
            map,
        }
    }

    fn remap(&self, line: u32, col: u32) -> (u32, u32) {
        let Some(&start) = self.gen_lines.get(line.saturating_sub(1) as usize) else {
            return (line, col);
        };
        let off = start + col.saturating_sub(1);
        let i = self.map.partition_point(|&(g, _)| g <= off);
        let Some(&(g, s)) = i.checked_sub(1).and_then(|i| self.map.get(i)) else {
            return (line, col);
        };
        let s = s + (off - g);
        let l = self.src_lines.partition_point(|&x| x <= s);
        let ls = self
            .src_lines
            .get(l.saturating_sub(1))
            .copied()
            .unwrap_or(0);
        (u32::try_from(l).unwrap_or(1), s - ls + 1)
    }
}

/// A filesystem with generated files over the real one.
struct Overlay<'a> {
    base: &'a OsFs,
    files: HashMap<String, String>,
}

impl FileSystem for Overlay<'_> {
    fn read_file(&self, path: &str) -> io::Result<String> {
        let p = path.strip_prefix("./").unwrap_or(path);
        match self.files.get(p) {
            Some(s) => Ok(s.clone()),
            None => self.base.read_file(path),
        }
    }

    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        self.base.read_dir(path)
    }
}

/// The field an expression is compiled into.
fn expr_field(i: usize) -> String {
    format!("cuecue__e{i}")
}

/// Whether `e` is a plain selector path (`a.b.#c`), which needs no compilation.
fn is_path(e: &str) -> bool {
    !e.is_empty()
        && e.split('.').all(|p| {
            let p = p.trim_start_matches(['#', '_']);
            let mut cs = p.chars();
            cs.next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '$')
                && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                && !matches!(p, "true" | "false" | "null")
        })
}

/// Options that shape how inputs are combined.
#[derive(Debug, Default)]
pub(crate) struct LoadOpts<'a> {
    pub exprs: &'a [String],
    /// `-d`: the schema each data document is unified with.
    pub schema: Option<&'a str>,
    /// `--list`: data documents become one list.
    pub list: bool,
    /// Only this document (data file index, document index), for `vet`.
    pub doc: Option<(usize, usize)>,
}

/// The field data documents go into with `-d` (regular: hidden labels are package-scoped and
/// the API looks labels up unscoped).
const SCHEMA_FIELD: &str = "cuecue__d";

/// A loaded set of instances with the selected values.
#[derive(Debug)]
pub(crate) struct Loaded {
    pub ctx: cuecue::Context,
    /// Per value: its label in messages (`-e` text, or empty) and the value.
    pub values: Vec<(String, cuecue::Value)>,
    generated: Vec<Generated>,
    env_cwd: Env,
}

impl Loaded {
    /// An evaluation error as `cue` prints it: positions of generated files mapped back.
    pub(crate) fn error(&self, mut e: cuecue::Error) -> Fail {
        for d in &mut e.diagnostics {
            if d.path.starts_with("cuecue__") {
                d.path = d
                    .path
                    .split_once('.')
                    .map_or_else(String::new, |(_, r)| r.to_owned());
            }
            for p in &mut d.positions {
                *p = self.position(p);
            }
            d.positions.dedup();
        }
        Fail::new(e.to_string())
    }

    fn position(&self, p: &str) -> String {
        let mut it = p.rsplitn(3, ':');
        let (Some(col), Some(line), Some(file)) = (it.next(), it.next(), it.next()) else {
            return p.to_owned();
        };
        let (Ok(line), Ok(col)) = (line.parse::<u32>(), col.parse::<u32>()) else {
            return p.to_owned();
        };
        let bare = file.strip_prefix("./").unwrap_or(file);
        if let Some(g) = self.generated.iter().find(|g| g.path == bare) {
            let (l, c) = g.remap(line, col);
            return format!("{}:{l}:{c}", g.display);
        }
        format!("{}:{line}:{col}", self.env_cwd.display(file))
    }
}

/// Loads the inputs. Data documents are unified with the CUE instance (or, with `schema`,
/// with that expression).
pub(crate) fn load(env: Env, inp: &Inputs, opts: &LoadOpts<'_>) -> Result<Loaded> {
    let base = OsFs::new(&env.root);
    let ctx = cuecue::Context::new();
    let mut ov = Overlay {
        base: &base,
        files: HashMap::new(),
    };
    let mut generated = Vec::new();
    let mut extra = Vec::new();

    if let Some(src) = &inp.stdin_cue {
        let path = "_cuecue_stdin.cue".to_owned();
        let map = vec![(0, 0)];
        generated.push(Generated::new(path.clone(), "-".into(), src, src, map));
        ov.files.insert(path.clone(), src.clone());
        extra.push(path);
    }
    if opts.list && inp.data.len() > 1 {
        return Err(Fail::unsupported("--list with several data files"));
    }
    for (i, d) in inp.data.iter().enumerate() {
        let data = d.decode()?;
        let mut g = Gen::mapped();
        let docs: Vec<_> = data
            .documents()
            .enumerate()
            .filter(|(k, _)| opts.doc.is_none_or(|(f, dk)| f == i && dk == *k))
            .map(|(_, d)| d)
            .collect();
        if opts.doc.is_some_and(|(f, _)| f != i) {
            continue;
        }
        if opts.list {
            g.out.push('[');
        }
        for (k, doc) in docs.iter().enumerate() {
            if opts.list {
                if k > 0 {
                    g.out.push_str(", ");
                }
            } else if k > 0 {
                g.out.push('\n');
            }
            if let Some(s) = opts.schema {
                g.out.push_str(SCHEMA_FIELD);
                g.out.push_str(": ");
                g.out.push_str(s);
                g.out.push_str(" & ");
            }
            g.value(*doc, 0);
        }
        if opts.list {
            g.out.push(']');
        }
        g.out.push('\n');
        let path = format!("_cuecue_data{i}.cue");
        let map = g.map.take().unwrap_or_default();
        generated.push(Generated::new(
            path.clone(),
            d.display.clone(),
            &g.out,
            &d.src,
            map,
        ));
        ov.files.insert(path.clone(), g.out);
        extra.push(path);
    }

    let mut lookups: Vec<(String, Option<usize>)> = Vec::new();
    let mut expr_src = String::new();
    let mut expr_map = Vec::new();
    for e in opts.exprs {
        if is_path(e) {
            lookups.push((e.clone(), None));
        } else {
            let i = lookups.len();
            let field = expr_field(i);
            expr_src.push_str(&field);
            expr_src.push_str(": ");
            expr_map.push((u32::try_from(expr_src.len()).unwrap_or(0), 0));
            expr_src.push_str(e);
            expr_src.push('\n');
            lookups.push((field, Some(i)));
        }
    }
    if !expr_src.is_empty() {
        let path = "_cuecue_expr.cue".to_owned();
        generated.push(Generated::new(
            path.clone(),
            "--expression".into(),
            &expr_src,
            "",
            expr_map,
        ));
        ov.files.insert(path.clone(), expr_src);
        extra.push(path);
    }

    let mut args = inp.cue.clone();
    if !extra.is_empty() {
        let default_pkg = inp.data.is_empty() && inp.stdin_cue.is_none();
        args = expand(&ov, &env.cwd, &args, default_pkg)?;
        args.extend(extra);
    }
    if args.is_empty() {
        args.push(env.path("."));
    }
    let mut l = Loaded {
        ctx,
        values: Vec::new(),
        generated,
        env_cwd: env,
    };
    let insts = match l.ctx.load(&ov, &l.env_cwd.cwd, &args) {
        Ok(v) => v,
        Err(e) => return Err(l.error(e)),
    };
    let mut values = Vec::new();
    if lookups.is_empty() && opts.schema.is_some() && !inp.data.is_empty() {
        lookups.push((SCHEMA_FIELD.to_owned(), Some(usize::MAX)));
    }
    for v in insts {
        if lookups.is_empty() {
            values.push((String::new(), v));
            continue;
        }
        for (name, orig) in &lookups {
            let label = name.clone();
            match l.ctx.lookup(v, name) {
                Some(x) => values.push((if orig.is_some() { String::new() } else { label }, x)),
                None => {
                    return Err(Fail::new(format!(
                        "reference \"{}\" not found:\n    --expression:1:1",
                        name.split('.').next().unwrap_or(name)
                    )));
                }
            }
        }
    }
    l.values = values;
    Ok(l)
}

/// Replaces directory and package arguments with their files, so generated files can join
/// the instance.
fn expand(
    fs: &dyn FileSystem,
    cwd: &str,
    args: &[String],
    default_pkg: bool,
) -> Result<Vec<String>> {
    let (files, others): (Vec<&String>, Vec<&String>) =
        args.iter().partition(|a| a.ends_with(".cue"));
    let mut out: Vec<String> = files.into_iter().cloned().collect();
    let loader = cuecue_load::Loader::new(fs, cwd);
    let others: Vec<String> = if others.is_empty() && out.is_empty() && default_pkg {
        vec![if cwd.is_empty() {
            ".".into()
        } else {
            format!("./{cwd}")
        }]
    } else {
        others.into_iter().cloned().collect()
    };
    if others.len() > 1 {
        return Err(Fail::unsupported(
            "data files or expressions with several packages",
        ));
    }
    if !others.is_empty() {
        let insts = loader
            .load_args(&others)
            .map_err(|e| Fail::new(e.to_string()))?;
        for i in insts {
            out.extend(i.files.into_iter().map(|f| f.path));
        }
    }
    Ok(out)
}
