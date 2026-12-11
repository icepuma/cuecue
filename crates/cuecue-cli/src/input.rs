//! Command-line inputs: CUE packages and files, data files (`.json`, `.yaml`, `.toml`,
//! `.jsonl`, qualified `json: f`, stdin `-`) and `-e` expressions, loaded into one
//! [`cuecue::Context`].

use std::fmt::Write as _;
use std::io::{self, Read as _};

use cuecue::{DataOptions, LoadConfig, Loader, OsFs};
use cuecue_encoding::{Data, FileId, json, yaml};
use cuecue_load::{FileKind, Interpretation, TagVar};

use crate::{Fail, Result};

/// One data file argument, read by the loader (its qualifier handling: `json:`,
/// `jsonschema+strict:`, `ini+flavor=git:`, ...).
#[derive(Debug)]
pub(crate) struct DataFile {
    /// As `cue` names it in positions: `./a.json` or `-`.
    pub display: String,
    /// As `cue` names it in decode errors that carry no position (an absolute path or `-`).
    pub long_name: String,
    /// The file; an `openapi+cue:` schema is converted to JSON.
    pub file: cuecue_load::DataFile,
}

/// The positional arguments as the loader reads them.
#[derive(Debug, Default)]
pub(crate) struct Inputs {
    pub data: Vec<DataFile>,
    /// CUE files or packages are among them.
    pub cue: bool,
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
}

/// Reads the positional arguments with the loader: the data files, and whether there is CUE.
pub(crate) fn classify(env: &Env, args: &[String]) -> Result<Inputs> {
    let mut inp = Inputs::default();
    if args.is_empty() {
        return Ok(inp);
    }
    stat(args)?;
    let mut cfg = LoadConfig::new(env.cwd.clone());
    if args.iter().any(|a| a == "-") {
        cfg.stdin = Some(read_stdin()?);
    }
    let fs = OsFs::new(&env.root);
    let insts = Loader::with_config(&fs, cfg)
        .load(args)
        .map_err(|e| Fail::new(e.to_string()))?;
    let mut ctx = cuecue::Context::with_registry(cuecue_schema::registry());
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    for inst in insts {
        inp.cue |= !inst.files.is_empty();
        for mut file in inst.data {
            let display = ctx.display(&file.path);
            let long_name = if display == "-" {
                display.clone()
            } else {
                let p = file.path.trim_start_matches("./");
                env.root.join(p).display().to_string()
            };
            // `openapi+cue:`: a schema written as CUE, converted through its JSON value.
            if file.kind == FileKind::Cue && file.interpretation.is_some() {
                let v = ctx.compile_source(&display, file.text().unwrap_or_default())?;
                file.content = cuecue_load::Content::Text(ctx.export_json(v)?);
                file.kind = FileKind::Json;
            }
            inp.data.push(DataFile {
                display,
                long_name,
                file,
            });
        }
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
    pub(crate) fn src(&self) -> &str {
        self.file.text().unwrap_or_default()
    }

    pub(crate) fn kind(&self) -> FileKind {
        self.file.kind
    }

    /// The explicit interpretation (`jsonschema:`, `openapi:`), if any.
    pub(crate) fn interp(&self) -> Option<Interpretation> {
        self.file
            .interpretation
            .filter(|i| *i != Interpretation::Auto)
    }

    /// The qualifier that reads the file the same way (`yaml:`, `ini+flavor=git:`).
    pub(crate) fn qualifier(&self) -> String {
        match self.kind() {
            FileKind::XmlKoala => "koala:".to_owned(),
            FileKind::Ini(Some(f)) => format!("ini+flavor={f}:"),
            k => format!("{}:", k.encoding()),
        }
    }

    /// Decodes the file, with errors as `cue` prints them.
    pub(crate) fn decode(&self) -> Result<Data<'_>> {
        self.file.decode(FileId(0)).map_err(|e| {
            let mut m = e.cue_message(&self.long_name);
            if e.location == cuecue_encoding::Location::Span
                && let Some(sp) = e.span
            {
                let lc = cuecue_encoding::line_col(self.src(), sp);
                m = format!("{m}:\n    {}:{}:{}", self.display, lc.line, lc.col);
            }
            Fail::new(m)
        })
    }
}

/// Options that shape how inputs are combined.
#[derive(Debug, Default)]
pub(crate) struct LoadOpts<'a> {
    pub build: cuecue::ArgOptions,
    /// `-t`
    pub tags: &'a [String],
    /// `-T`
    pub tag_vars: bool,
    /// `--language-version`: the version of input outside a module.
    pub language_version: Option<&'a str>,
    /// `-I` and `-p`, for `.proto` files read as CUE.
    pub proto: (&'a [String], Option<&'a str>),
    /// Include `_tool.cue` files (`cue cmd`).
    pub tools: bool,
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
    /// Per value: the `-l` labels it is placed under ([`cuecue::Selected::placement`]).
    pub places: Vec<Vec<String>>,
    /// Per value: its instance's ID (Go's `build.Instance.ID()`) when there are several
    /// instances, else empty; `cue eval` heads its errors with it.
    pub ids: Vec<String>,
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

/// Go's `cuedebug.Flags.ParserTrace` from `CUE_DEBUG`: comma-separated `name[=bool]` flags.
fn parser_trace(debug: &str) -> bool {
    debug
        .split(',')
        .fold(false, |on, f| match f.split_once('=') {
            Some((k, v)) if k.eq_ignore_ascii_case("parsertrace") => {
                matches!(v, "1" | "t" | "T" | "true" | "TRUE" | "True")
            }
            None if f.eq_ignore_ascii_case("parsertrace") => true,
            _ => on,
        })
}

/// Loads the positional arguments: CUE instances with their data files, `-d` schemas and
/// `-e` expressions applied.
pub(crate) fn load(env: &Env, args: &[String], opts: &LoadOpts<'_>) -> Result<Loaded> {
    let (insts, mut ctx) = instances(env, args, opts)?;
    let built = ctx.build_instances(insts, &opts.build)?;
    let mut l = Loaded {
        ctx,
        values: Vec::new(),
        heads: Vec::new(),
        roots: Vec::new(),
        places: Vec::new(),
        ids: Vec::new(),
    };
    let several = built.instances.len() > 1;
    for s in built.values {
        l.places.push(s.placement);
        l.roots.push(s.root);
        l.ids.push(if several {
            built.instances[s.instance].id.clone()
        } else {
            String::new()
        });
        // `-e` values have no package head.
        l.heads.push(if opts.build.exprs.is_empty() {
            head(&built.instances[s.instance])
        } else {
            String::new()
        });
        l.values.push((s.label, s.value));
    }
    Ok(l)
}

/// Loads the instances named by the positional arguments, and a context to build them in.
pub(crate) fn instances(
    env: &Env,
    args: &[String],
    opts: &LoadOpts<'_>,
) -> Result<(Vec<cuecue::Instance>, cuecue::Context)> {
    stat(args)?;
    let mut cfg = LoadConfig::new(env.cwd.clone());
    cfg.embed_decoder = Some(cuecue::EmbedDecoder::new(embed_schema));
    cfg.tags = opts.tags.to_vec();
    cfg.tools = opts.tools;
    cfg.proto_paths = opts.proto.0.to_vec();
    cfg.proto_package = opts.proto.1.map(str::to_owned);
    if let Some(v) = opts.language_version.filter(|v| !v.is_empty()) {
        cuecue_syntax::version::check_language_version(v).map_err(Fail::new)?;
        cfg.language_version = Some(v.to_owned());
    }
    cfg.parser_trace = parser_trace(&std::env::var("CUE_DEBUG").unwrap_or_default());
    if opts.tag_vars {
        tag_vars(&mut cfg, env);
    }
    if args.iter().any(|a| a == "-") {
        cfg.stdin = Some(read_stdin()?);
    }
    let fs = OsFs::new(&env.root);
    let deps = crate::deps::Deps::new(&env.root.join(&env.cwd)).map_err(Fail::new)?;
    let loader = Loader::with_config(&fs, cfg).with_resolver(&deps);
    let insts = loader.load(args).map_err(|e| Fail::new(e.to_string()))?;
    Ok((insts, context(env)))
}

/// A context to build instances in.
pub(crate) fn context(env: &Env) -> cuecue::Context {
    let mut ctx = cuecue::Context::with_registry(cuecue_schema::registry());
    ctx.set_interpreter(cuecue_schema::interpreter());
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    ctx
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
    let mut ctx = cuecue::Context::with_registry(cuecue_schema::registry());
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    let mut out = Vec::new();
    for i in &insts {
        out.extend(ctx.data_labels(i, opts)?);
    }
    Ok(out)
}
