//! Command-line inputs: CUE packages and files, data files (`.json`, `.yaml`, `.toml`,
//! `.jsonl`, qualified `json: f`, stdin `-`) and `-e` expressions, loaded into one
//! [`cuecue::Context`].

use std::fmt::Write as _;
use std::io::{self, Read as _};

use cuecue::{DataOptions, LoadConfig, Loader, OsFs};
use cuecue_encoding::{Data, FileId, json, toml, yaml};
use cuecue_load::TagVar;

use crate::{Fail, Result};

/// The data formats `cue` reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DataFmt {
    Json,
    Jsonl,
    Yaml,
    Toml,
    /// `xml+koala:`
    Koala,
    /// `ini`, with its `flavor=` (`""` for the generic flavor).
    Ini(&'static str),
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
    /// `jsonschema:` or `openapi:`: the data is a schema to convert.
    pub interp: Option<Interp>,
    /// Options of the interpretation (`jsonschema+strict:`): name and value.
    pub interp_opts: Vec<(String, bool)>,
}

/// How a data file is interpreted (`cue`'s `jsonschema:` and `openapi:` qualifiers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Interp {
    JsonSchema,
    OpenApi,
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
        "ini" => DataFmt::Ini(""),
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
        // The whole filesystem, so that `../data.json` outside the module loads too; the
        // loader finds the module root itself.
        let root = cwd.ancestors().last().unwrap_or(&cwd).to_path_buf();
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
                    && q.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '=')) =>
            {
                (Some(q.to_owned()), n)
            }
            _ => (None, a.as_str()),
        };
        if name.is_empty() {
            qual = q;
            continue;
        }
        // A standalone qualifier applies to all files after it.
        let q = q.or_else(|| qual.clone());
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e)
            .filter(|_| !name.ends_with('/'));
        // `interp+tag+…`: an encoding (`openapi+yaml:` reads YAML whatever the extension)
        // or options such as `strict` and `strictKeywords=0`.
        let full_q = q.clone();
        let mut parts = q.as_deref().map(|q| q.split('+')).into_iter().flatten();
        let q = parts.next().map(str::to_owned);
        let mut enc = None;
        let mut interp_opts = Vec::new();
        for t in parts {
            match t {
                "yaml" | "json" | "cue" => enc = Some(t),
                _ => {
                    let (k, v) = t.split_once('=').unwrap_or((t, "true"));
                    interp_opts.push((k.to_owned(), !matches!(v, "0" | "false")));
                }
            }
        }
        let interp = match q.as_deref() {
            Some("jsonschema") => Some(Interp::JsonSchema),
            Some("openapi") => Some(Interp::OpenApi),
            _ => None,
        };
        let fmt = match q.as_deref() {
            _ if let Some(f) = crate::encodings::input_format(full_q.as_deref(), ext)? => Some(f),
            Some("cue") => None,
            Some(_) if interp.is_some() => Some(match enc.or(ext) {
                Some("yaml" | "yml") => DataFmt::Yaml,
                _ => DataFmt::Json,
            }),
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
        // `openapi+cue:`: a schema written as CUE, converted through its JSON value.
        let src = if interp.is_some() && enc == Some("cue") {
            let mut ctx = cuecue::Context::new();
            let v = ctx.compile_source(&display, &src)?;
            ctx.export_json(v)?
        } else {
            src
        };
        inp.data.push(DataFile {
            display,
            long_name,
            fmt,
            src,
            interp,
            interp_opts,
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
            DataFmt::Koala => cuecue_encoding::xml::decode_koala(&self.src, FileId(0)),
            DataFmt::Ini(f) => cuecue_encoding::ini::decode(
                &self.src,
                FileId(0),
                &cuecue_encoding::ini::Config::flavor(f).unwrap_or_default(),
            ),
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

/// Options that shape how inputs are combined.
#[derive(Debug, Default)]
pub(crate) struct LoadOpts<'a> {
    pub exprs: &'a [String],
    /// `-d`: the schemas each data document is unified with.
    pub schema: &'a [String],
    pub data: DataOptions,
    /// `-t`
    pub tags: &'a [String],
    /// `-T`
    pub tag_vars: bool,
    /// Each data document is its own value (`vet`).
    pub split: bool,
    /// `-p` without `--force`: data merged into a package of another name is an error.
    pub package: Option<&'a str>,
}

/// A loaded set of instances with the selected values.
#[derive(Debug)]
pub(crate) struct Loaded {
    pub ctx: cuecue::Context,
    /// Per value: its label in messages (a `-e` path, or empty) and the value.
    pub values: Vec<(String, cuecue::Value)>,
    /// Per value: the file comments and `package` clause of its instance (`cue def`), or
    /// empty for `-e` values and files without a package.
    pub heads: Vec<String>,
    /// Per value: the instance value it was evaluated in, where its references resolve.
    pub roots: Vec<cuecue::Value>,
}

/// The comments before the package clauses of `inst`'s files and the clause itself, as
/// `cue def` prints them: other comment groups first, then the clause's doc comments
/// joined with `//`.
fn head(inst: &cuecue::Instance) -> String {
    // With data files merged in, `cue def` prints no clause.
    if inst.package.is_empty() || inst.package == "_" || !inst.data.is_empty() {
        return String::new();
    }
    let (mut groups, mut docs) = (Vec::new(), Vec::new());
    for f in &inst.files {
        if f.package.is_none() {
            continue;
        }
        let mut gs: Vec<String> = vec![String::new()];
        for line in f.src.lines() {
            let t = line.trim();
            if t.starts_with("package ") || t == "package" {
                break;
            }
            if t.is_empty() {
                gs.push(String::new());
            } else if t.starts_with("//") {
                if let Some(g) = gs.last_mut() {
                    g.push_str(t);
                    g.push('\n');
                }
            } else {
                // A file attribute or other text: no package doc.
                gs.push(String::new());
            }
        }
        gs.retain(|g| !g.is_empty());
        if let Some(d) = gs.pop() {
            docs.push(d);
        }
        groups.extend(gs);
    }
    let mut out = String::new();
    for g in groups {
        out.push_str(&g);
        out.push('\n');
    }
    out.push_str(&docs.join("//\n"));
    let _ = write!(out, "package {}\n\n", inst.package);
    out
}

/// Fails like `cue` for file arguments that do not exist.
fn stat(args: &[String]) -> Result<()> {
    for a in args {
        let name = a.rsplit_once(": ").map_or(a.as_str(), |(_, n)| n).trim();
        let file = name.rsplit('/').next().unwrap_or(name);
        let known = a.contains(": ") || cuecue_load::FileKind::of_path(file).is_some();
        if name == "-" || name.ends_with(':') || !known {
            continue;
        }
        let p = std::path::Path::new(name);
        if !p.exists() {
            let abs = std::env::current_dir().map_or_else(|_| p.into(), |d| d.join(p));
            return Err(Fail::new(format!(
                "stat {}: no such file or directory",
                abs.display()
            )));
        }
    }
    Ok(())
}

/// Host values for `@tag(x, var=name)` (`-T`).
fn tag_vars(cfg: &mut LoadConfig, env: &Env) {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        o => o,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        "x86" => "386",
        a => a,
    };
    let host = std::env::var("HOSTNAME").ok().or_else(|| {
        std::process::Command::new("hostname")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    });
    let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME"));
    let rand = {
        use std::hash::{BuildHasher as _, Hasher as _};
        let h = |i: u64| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i);
            h.finish()
        };
        format!("0x{:016x}{:016x}", h(1), h(2))
    };
    let mut vars = vec![
        ("now", TagVar::String(now())),
        ("os", TagVar::String(os.into())),
        ("arch", TagVar::String(arch.into())),
        (
            "cwd",
            TagVar::String(env.root.join(&env.cwd).display().to_string()),
        ),
        ("rand", TagVar::Int(rand)),
    ];
    if let Some(h) = host {
        vars.push(("hostname", TagVar::String(h)));
    }
    if let Ok(u) = user {
        vars.push(("username", TagVar::String(u)));
    }
    for (k, v) in vars {
        cfg.tag_vars
            .get_or_insert_with(Default::default)
            .insert(k.into(), v);
    }
}

/// The current UTC time in RFC 3339 with nanoseconds (Go's `time.RFC3339Nano`).
fn now() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs();
    let days = i64::try_from(secs / 86400).unwrap_or(0);
    let rem = secs % 86400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let mut frac = format!("{:09}", d.subsec_nanos());
    while frac.ends_with('0') {
        frac.pop();
    }
    let frac = if frac.is_empty() {
        String::new()
    } else {
        format!(".{frac}")
    };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{frac}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Decodes `@embed(type=jsonschema|openapi)` files (`path`, relative to the embedding file)
/// to CUE source; errors point into the schema file.
fn embed_schema(
    typ: &str,
    bytes: &[u8],
    path: &str,
) -> std::result::Result<String, cuecue_load::LoadError> {
    use cuecue_load::{ErrorPos, LoadError};
    use cuecue_schema::{jsonschema, openapi};
    let src = String::from_utf8_lossy(bytes);
    let yaml = path.ends_with(".yaml") || path.ends_with(".yml");
    let data = if yaml {
        yaml::decode(&src, FileId(0))
    } else {
        json::decode(&src, FileId(0))
    }
    .map_err(|e| LoadError::new(e.to_string()))?;
    let format = if yaml {
        jsonschema::Format::Yaml
    } else {
        jsonschema::Format::Json
    };
    let res = match typ {
        "jsonschema" => {
            jsonschema::extract(&data, path, &src, format, &jsonschema::Config::default())
        }
        "openapi" => openapi::extract(&data, path, &src, format, &openapi::Config::default()),
        _ => return Err(LoadError::new(format!("unknown file type {typ:?}"))),
    };
    res.map_err(|e| {
        let d = e.diagnostics.first();
        let pos = d.and_then(|d| {
            let mut it = d.position.rsplitn(3, ':');
            let col = it.next()?.parse().ok()?;
            let line = it.next()?.parse().ok()?;
            Some(ErrorPos {
                path: it.next()?.to_owned(),
                line,
                col,
            })
        });
        LoadError(
            d.map_or_else(|| e.to_string(), |d| d.message.clone()),
            pos.into_iter().collect(),
        )
    })
}

/// Loads the positional arguments: CUE instances with their data files, `-d` schemas and
/// `-e` expressions applied.
pub(crate) fn load(env: &Env, args: &[String], opts: &LoadOpts<'_>) -> Result<Loaded> {
    stat(args)?;
    let mut cfg = LoadConfig::new(env.cwd.clone());
    cfg.embed_decoder = Some(cuecue::EmbedDecoder::new(embed_schema));
    cfg.tags = opts.tags.to_vec();
    if opts.tag_vars {
        tag_vars(&mut cfg, env);
    }
    if args.iter().any(|a| a == "-") {
        cfg.stdin = Some(read_stdin()?);
    }
    let fs = OsFs::new(&env.root);
    let loader = Loader::with_config(&fs, cfg);
    let mut insts = loader.load(args).map_err(|e| Fail::new(e.to_string()))?;
    // Data files named next to packages join every package (Go's orphaned files).
    if insts.len() > 1
        && let Some(i) = insts
            .iter()
            .position(|i| i.files.is_empty() && !i.data.is_empty())
    {
        let orphan = insts.remove(i);
        for inst in &mut insts {
            inst.data.extend(orphan.data.iter().cloned());
        }
    }
    let mut ctx = cuecue::Context::new();
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    let mut l = Loaded {
        ctx,
        values: Vec::new(),
        heads: Vec::new(),
        roots: Vec::new(),
    };
    // Go's `parseArgs`: with files named, `-d` selects schemas for data files, so it needs
    // some. The schemas are still checked first.
    if !opts.schema.is_empty()
        && insts.iter().any(|i| i.import_path.is_empty())
        && insts.iter().all(|i| i.data.is_empty())
    {
        if let Some(inst) = insts.first() {
            let root = l.ctx.build(inst)?;
            for d in opts.schema {
                l.ctx.compile_expr_as(root, d, "--schema")?;
            }
        }
        return Err(Fail::new("-d/--schema flag requires non-CUE input files"));
    }
    for inst in &insts {
        if let Some(p) = opts.package
            && !inst.data.is_empty()
            && !inst.files.is_empty()
            && inst.package != "_"
            && inst.package != p
        {
            return Err(Fail::new(format!(
                "\"package\" flag clashes with existing package name ({p} vs {})",
                inst.package
            )));
        }
        // Data alone that holds no documents (an empty JSON Lines file) is no value.
        if inst.files.is_empty()
            && !inst.data.is_empty()
            && l.ctx.data(inst, &opts.data)?.is_empty()
        {
            continue;
        }
        let vs = if inst.data.is_empty() || (opts.schema.is_empty() && !opts.split) {
            vec![l.ctx.build_with(inst, &opts.data)?]
        } else {
            let mut cue_only = inst.clone();
            cue_only.data.clear();
            let root = l.ctx.build(&cue_only)?;
            let schema = if opts.schema.is_empty() {
                root
            } else {
                let mut ss = Vec::new();
                if inst.files.is_empty() {
                    return Err(Fail::new("-d/--schema flag specified without a schema"));
                }
                for d in opts.schema {
                    ss.push(l.ctx.compile_expr_as(root, d, "--schema")?);
                }
                l.ctx.unify(&ss)
            };
            let mut inst = inst.clone();
            if opts.split {
                // `cue` takes the documents of separate files in path order.
                inst.data.sort_by(|a, b| a.path.cmp(&b.path));
            }
            let docs = l.ctx.data(&inst, &opts.data)?;
            if opts.split {
                docs.into_iter()
                    .map(|d| l.ctx.unify(&[schema, d]))
                    .collect()
            } else {
                let mut all = vec![schema];
                all.extend(docs);
                vec![l.ctx.unify(&all)]
            }
        };
        for v in vs {
            if opts.exprs.is_empty() {
                l.values.push((String::new(), v));
                l.heads.push(head(inst));
                l.roots.push(v);
            }
            for e in opts.exprs {
                if is_path(e)
                    && let Some(x) = l.ctx.lookup(v, e)
                {
                    l.values.push((e.clone(), x));
                    l.heads.push(String::new());
                    l.roots.push(v);
                    continue;
                }
                let x = l.ctx.compile_expr(v, e)?;
                l.values.push((String::new(), x));
                l.heads.push(String::new());
                l.roots.push(v);
            }
        }
    }
    Ok(l)
}

/// Whether `e` is a plain selector path (`a.b.#c`), looked up rather than compiled so errors
/// keep its path.
pub(crate) fn is_path(e: &str) -> bool {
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

/// The `-l` labels of every document of the data files named by `args` (for `import`).
pub(crate) fn data_labels(
    env: &Env,
    args: &[String],
    opts: &DataOptions,
) -> Result<Vec<Option<Vec<String>>>> {
    let fs = OsFs::new(&env.root);
    let loader = Loader::with_config(&fs, LoadConfig::new(env.cwd.clone()));
    let insts = loader.load(args).map_err(|e| Fail::new(e.to_string()))?;
    let mut ctx = cuecue::Context::new();
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    let mut out = Vec::new();
    for i in &insts {
        out.extend(ctx.data_labels(i, opts)?);
    }
    Ok(out)
}
