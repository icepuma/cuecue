//! Command-line inputs: CUE packages and files, data files (`.json`, `.yaml`, `.toml`,
//! `.jsonl`, qualified `json: f`, stdin `-`) and `-e` expressions, loaded into one
//! [`cuecue::Context`].

use std::io::{self, Read as _};

use cuecue::{DataOptions, LoadConfig, Loader, OsFs};
use cuecue_encoding::{Data, FileId};
use cuecue_load::{FileKind, TagVar};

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

/// Plain CUE files supply the schema for import. CRD extraction accepts only data.
#[derive(Clone, Copy)]
pub(crate) enum CueFiles {
    Schema,
    Reject,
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
        let cwd = getwd().map_err(|e| Fail::new(e.to_string()))?;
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

/// Go's `os.Getwd`: `$PWD` when it names the working directory (keeping the symbolic links
/// it was reached through, as `/var` for `/private/var`), else the resolved directory.
pub(crate) fn getwd() -> std::io::Result<std::path::PathBuf> {
    let cwd = std::env::current_dir()?;
    if let Some(pwd) = std::env::var_os("PWD").map(std::path::PathBuf::from)
        && pwd.is_absolute()
        && std::fs::canonicalize(&pwd).ok() == std::fs::canonicalize(&cwd).ok()
    {
        return Ok(pwd);
    }
    Ok(cwd)
}

/// Go's `filepath.Abs`: relative paths are joined to [`getwd`], so they keep the symbolic
/// links `$PWD` was reached through, as the loader's paths do.
pub(crate) fn absolute(p: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    if p.is_absolute() {
        return std::path::absolute(p);
    }
    std::path::absolute(getwd()?.join(p))
}

impl From<cuecue_load::LoadError> for Fail {
    fn from(error: cuecue_load::LoadError) -> Self {
        // Go prints a complete line for each load diagnostic. A decoder's
        // own trailing newline is part of the message, including at EOF.
        Self::new(format!("{error}\n"))
    }
}

/// Import selects packages before filtering their non-CUE files by mode.
/// An empty argument list names the current directory just as it does for eval.
pub(crate) fn import_inputs(
    env: &Env,
    args: &[String],
) -> Result<(Vec<cuecue::Instance>, Vec<String>)> {
    let (dirs, files): (Vec<_>, Vec<_>) = args
        .iter()
        .cloned()
        .partition(|arg| arg.ends_with("...") || std::path::Path::new(arg).is_dir());
    if dirs.is_empty() && !args.is_empty() {
        return Ok((Vec::new(), files));
    }
    let mut cfg = LoadConfig::new(env.cwd.clone());
    cfg.data_files = true;
    let fs = OsFs::new(&env.root);
    let dirs = Loader::with_config(&fs, cfg)
        .load_each(&dirs)?
        .into_iter()
        .map(|(inst, error)| error.map_or(Ok(inst), Err))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok((dirs, files))
}

/// Load the data files and handle CUE sources separately.
pub(crate) fn classify(env: &Env, args: &[String], cue: CueFiles) -> Result<Vec<DataFile>> {
    let mut inp = Vec::new();
    if args.is_empty() {
        return Ok(inp);
    }
    let mut cfg = LoadConfig::new(env.cwd.clone());
    if args.iter().any(|a| a == "-") {
        cfg.stdin_bytes = Some(read_stdin_bytes()?);
    }
    let fs = OsFs::new(&env.root);
    let insts = Loader::with_config(&fs, cfg).load(args)?;
    let mut ctx = cuecue::Context::with_registry(cuecue_schema::registry());
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    for mut inst in insts {
        let data = std::mem::take(&mut inst.data);
        if !inst.files.is_empty() {
            if matches!(cue, CueFiles::Reject) {
                return Err(Fail::new("input must be individual files not packages"));
            }
            // Go builds the CUE schema separately, without unifying the orphaned data.
            ctx.build(&inst)?;
        }
        for mut file in data {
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
            inp.push(DataFile {
                display,
                long_name,
                file,
            });
        }
    }
    Ok(inp)
}

pub(crate) fn read_stdin() -> Result<String> {
    String::from_utf8(read_stdin_bytes()?).map_err(|e| Fail::new(format!("read stdin: {e}")))
}

fn read_stdin_bytes() -> Result<Vec<u8>> {
    let mut s = Vec::new();
    io::stdin()
        .read_to_end(&mut s)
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
            if let Some(lc) = e.position(self.src()) {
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
    pub file_mode: Option<&'static str>,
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
    /// File contents by loader path, used instead of the files (Go's `Config.Overlay`).
    pub overlay: std::collections::BTreeMap<String, String>,
    /// Standard input as already read, instead of reading it (Go's `Config.Stdin`).
    pub stdin: Option<String>,
}

/// A loaded set of instances with the selected values.
#[derive(Debug)]
pub(crate) struct Loaded {
    pub ctx: cuecue::Context,
    /// Per value: its label in messages (a `-e` path, or empty) and the value.
    pub values: Vec<(String, cuecue::Value)>,
    /// The loaded instances.
    pub instances: Vec<cuecue::Instance>,
    /// Per value: its instance, whose files' comments and package clause `cue def` prints
    /// ([`cuecue::Context::add_file_head`]); `None` for `-e` values.
    pub heads: Vec<Option<usize>>,
    /// Per value: the instance value it was evaluated in, where its references resolve.
    pub roots: Vec<cuecue::Value>,
    /// Per value: the `-l` labels it is placed under ([`cuecue::Selected::placement`]).
    pub places: Vec<Vec<String>>,
    /// Per value: which of its `-l` labels are identifiers ([`cuecue::Selected::placement_ident`]).
    pub place_idents: Vec<Vec<bool>>,
    /// Per value: its instance's ID (Go's `build.Instance.ID()`) when there are several
    /// instances, else empty; `cue eval` heads its errors with it.
    pub ids: Vec<String>,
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
    // Go's `os.Hostname` and `user.Current` ask the system, not the environment; without
    // `unsafe` the system's own tools do that here.
    let host = command_line("hostname", &[]).or_else(|| std::env::var("HOSTNAME").ok());
    let user = command_line("id", &["-un"])
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok());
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
    if let Some(u) = user {
        vars.push(("username", TagVar::String(u)));
    }
    for (k, v) in vars {
        cfg.tag_vars
            .get_or_insert_with(Default::default)
            .insert(k.into(), v);
    }
}

/// The first line `cmd args` prints, if it succeeds.
fn command_line(cmd: &str, args: &[&str]) -> Option<String> {
    let o = std::process::Command::new(cmd).args(args).output().ok()?;
    let s = String::from_utf8_lossy(&o.stdout);
    let line = s.lines().next()?.trim();
    (o.status.success() && !line.is_empty()).then(|| line.to_owned())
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

/// Loads the positional arguments: CUE instances with their data files, `-d` schemas and
/// `-e` expressions applied.
pub(crate) fn load(env: &Env, args: &[String], opts: &LoadOpts<'_>) -> Result<Loaded> {
    let (insts, mut ctx) = instances(env, args, opts)?;
    let built = ctx.build_instances(insts, &opts.build)?;
    let mut l = Loaded {
        ctx,
        values: Vec::new(),
        instances: Vec::new(),
        heads: Vec::new(),
        roots: Vec::new(),
        places: Vec::new(),
        place_idents: Vec::new(),
        ids: Vec::new(),
    };
    let several = built.instances.len() > 1;
    for s in built.values {
        l.places.push(s.placement);
        l.place_idents.push(s.placement_ident);
        l.roots.push(s.root);
        l.ids.push(if several {
            built.instances[s.instance].id.clone()
        } else {
            String::new()
        });
        // `-e` values and values unified with another instance have no package head.
        l.heads
            .push((opts.build.exprs.is_empty() && !s.unified).then_some(s.instance));
        l.values.push((s.label, s.value));
    }
    l.instances = built.instances;
    Ok(l)
}

/// Loads the instances named by the positional arguments, and a context to build them in.
pub(crate) fn instances(
    env: &Env,
    args: &[String],
    opts: &LoadOpts<'_>,
) -> Result<(Vec<cuecue::Instance>, cuecue::Context)> {
    let mut cfg = LoadConfig::new(env.cwd.clone());
    cfg.embed_decoder = Some(cuecue_schema::embed_decoder());
    cfg.file_mode = opts.file_mode;
    cfg.tags = opts.tags.to_vec();
    cfg.tools = opts.tools;
    cfg.proto_paths = opts.proto.0.to_vec();
    cfg.proto_package = opts.proto.1.map(str::to_owned);
    if let Some(v) = opts.language_version.filter(|v| !v.is_empty()) {
        cuecue_syntax::version::check_language_version(v).map_err(Fail::new)?;
        cfg.language_version = Some(v.to_owned());
    }
    cfg.parser_trace = cuecue::DebugFlags::from_env().parser_trace;
    if opts.tag_vars {
        tag_vars(&mut cfg, env);
    }
    cfg.overlay.clone_from(&opts.overlay);
    if let Some(s) = &opts.stdin {
        cfg.stdin = Some(s.clone());
    } else if args.iter().any(|a| a == "-") {
        cfg.stdin_bytes = Some(read_stdin_bytes()?);
    }
    let fs = OsFs::new(&env.root);
    let deps = crate::deps::Deps::new(&env.root, &env.root.join(&env.cwd)).map_err(Fail::new)?;
    let loader = Loader::with_config(&fs, cfg).with_resolver(&deps);
    let insts = loader.load(args)?;
    Ok((insts, context(env)))
}

/// A context to build instances in.
pub(crate) fn context(env: &Env) -> cuecue::Context {
    let mut ctx = cuecue::Context::with_registry(cuecue_schema::registry());
    ctx.set_interpreter(cuecue_schema::interpreter());
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    ctx
}

/// The `-l` labels of each document before schema conversion.
pub(crate) fn data_labels(
    env: &Env,
    d: &DataFile,
    opts: &DataOptions,
) -> Result<Vec<Option<Vec<String>>>> {
    let fs = OsFs::new(&env.root);
    let mut cfg = LoadConfig::new(env.cwd.clone());
    if d.display == "-" {
        match &d.file.content {
            cuecue_load::Content::Bytes(bytes) => cfg.stdin_bytes = Some(bytes.clone()),
            _ => cfg.stdin = Some(d.src().to_owned()),
        }
    }
    let loader = Loader::with_config(&fs, cfg);
    let insts = loader.load(&[d.qualifier(), d.display.clone()])?;
    let mut ctx = cuecue::Context::with_registry(cuecue_schema::registry());
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    let mut out = Vec::new();
    for i in &insts {
        out.extend(ctx.data_labels(i, opts)?);
    }
    Ok(out)
}
