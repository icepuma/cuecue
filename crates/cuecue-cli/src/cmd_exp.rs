//! `cue exp`: experimental commands (Go's `cmd/cue/cmd/exp*.go`).

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use clap::{Args, Subcommand};
use cuecue_format::{Node, Tree};
use cuecue_load::{LoadConfig, Loader, OsFs};
use cuecue_syntax::version;
use cuecue_tools::SourceFile;
use cuecue_tools::astinternal::{DebugConfig, append_debug};
use cuecue_tools::astutil;

use crate::input::Env;
use crate::{Fail, Result, output};

#[derive(Subcommand, Debug)]
pub(crate) enum ExpCmd {
    /// inspect and manipulate CUE syntax trees
    Ast {
        #[command(subcommand)]
        cmd: AstCmd,
    },
    /// generate Go types from CUE definitions
    Gengotypes(GengotypesArgs),
}

#[derive(Args, Debug)]
pub(crate) struct GengotypesArgs {
    args: Vec<String>,
    /// filename or - for stdout with optional file prefix
    #[arg(short = 'o', long = "outfile")]
    outfile: Option<String>,
    /// fallback language version for input outside a module (for example, v0.17.0)
    #[arg(long = "language-version")]
    language_version: Option<String>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum AstCmd {
    /// print CUE syntax trees
    Print(PrintArgs),
    /// join a package into a single file
    Join(JoinArgs),
}

#[derive(Args, Debug)]
pub(crate) struct PrintArgs {
    args: Vec<String>,
    /// omit empty strings, empty structs, empty lists, nil pointers, invalid positions, and missing tokens
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    omitempty: Option<bool>,
    /// print node references for Node fields
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    refs: Option<bool>,
    /// treat arguments as literal files; do not try to load as package
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    files: Option<bool>,
    /// print position info for all nodes
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pos: Option<bool>,
    /// fallback language version for input outside a module (for example, v0.17.0)
    #[arg(long = "language-version")]
    language_version: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct JoinArgs {
    args: Vec<String>,
    /// fallback language version for input outside a module (for example, v0.17.0)
    #[arg(long = "language-version")]
    language_version: Option<String>,
}

pub(crate) fn run(cmd: &ExpCmd) -> Result<()> {
    match cmd {
        ExpCmd::Ast {
            cmd: AstCmd::Print(a),
        } => print(a),
        ExpCmd::Ast {
            cmd: AstCmd::Join(a),
        } => join(a),
        ExpCmd::Gengotypes(a) => gengotypes(a),
    }
}

/// Go's `runExpGenGoTypes`.
fn gengotypes(a: &GengotypesArgs) -> Result<()> {
    let lang = language_version(a.language_version.as_deref())?;
    let env = Env::new()?;
    let opts = crate::input::LoadOpts {
        language_version: lang.as_deref(),
        ..crate::input::LoadOpts::default()
    };
    let (insts, mut ctx) = crate::input::instances(&env, &a.args, &opts)?;
    let out = a.outfile.clone().unwrap_or_default();
    if !out.is_empty() && insts.len() != 1 {
        return Err(Fail::new(
            "--outfile only allows for one package to be specified",
        ));
    }
    let io_err = |e: std::io::Error| cuecue::Error {
        diagnostics: vec![cuecue::Diagnostic {
            path: String::new(),
            msg: crate::os_err(&e),
            positions: Vec::new(),
            primary: false,
            incomplete: false,
        }],
    };
    let root = env.root.clone();
    let mut write =
        |inst: &cuecue::Instance, data: &[u8]| -> std::result::Result<(), cuecue::Error> {
            if out == "-" {
                return output::stdout(&String::from_utf8_lossy(data))
                    .map_err(|f| io_err(std::io::Error::other(f.msg)));
            }
            if !out.is_empty() {
                return std::fs::write(&out, data).map_err(io_err);
            }
            let path = root
                .join(&inst.dir)
                .join(cuecue_tools::gotypes::default_file_name(inst));
            std::fs::write(path, data).map_err(io_err)
        };
    cuecue_tools::gotypes::generate(&mut ctx, insts, &mut write)?;
    Ok(())
}

fn on(b: Option<bool>) -> bool {
    b.unwrap_or(false)
}

/// Go's `languageVersionFlag`.
pub(crate) fn language_version(v: Option<&str>) -> Result<Option<String>> {
    match v.filter(|v| !v.is_empty()) {
        Some(v) => {
            version::check_language_version(v).map_err(Fail::new)?;
            Ok(Some(v.to_owned()))
        }
        None => Ok(None),
    }
}

fn read_stdin() -> Result<String> {
    let mut s = String::new();
    std::io::stdin()
        .read_to_string(&mut s)
        .map_err(|e| Fail::new(format!("read stdin: {e}")))?;
    Ok(s)
}

/// Go's `runExpASTPrint`.
fn print(a: &PrintArgs) -> Result<()> {
    let lang = language_version(a.language_version.as_deref())?;
    let cwd = crate::input::getwd().map_err(|e| Fail::new(e.to_string()))?;
    let show = |f: &SourceFile<'_>, filename: &str| {
        let cfg = DebugConfig {
            omit_empty: on(a.omitempty),
            include_node_refs: on(a.refs),
            all_positions: on(a.pos),
            filename,
        };
        append_debug(&f.tree, &f.refs, f.root, &cfg)
    };
    let mut out = String::new();
    if on(a.files) {
        let mut errs: Vec<String> = Vec::new();
        for name in &a.args {
            let src = if name == "-" {
                read_stdin()?
            } else {
                // Go's `os.ReadFile`, whose errors name the failing operation.
                let mut file = std::fs::File::open(name)
                    .map_err(|e| Fail::new(format!("open {name}: {}", crate::os_err(&e))))?;
                let mut s = String::new();
                file.read_to_string(&mut s)
                    .map_err(|e| Fail::new(format!("read {name}: {}", crate::os_err(&e))))?;
                s
            };
            // --language-version is a fallback for files outside any module; the files of a
            // module are read as without it.
            let mut version = lang.clone();
            let mut owner = None;
            if name != "-" {
                owner = owning_module_file(&cwd, Path::new(name));
                if owner.as_ref().is_some_and(|(_, d)| !d.is_empty()) {
                    version = None;
                }
            }
            let (f, diags, aborted) = SourceFile::parse_partial(
                &src,
                Some(version.as_deref().unwrap_or(version::LATEST)),
            );
            let shown = shown_path(&cwd, name);
            for diag in &diags {
                let (l, c) = line_col(&src, diag.span.start);
                errs.push(format!("{}:\n    {shown}:{l}:{c}", diag.message));
            }
            // Files read without the loader must follow its rule for @version too.
            if let Some((mod_file, declared)) = owner.filter(|(_, d)| !d.is_empty())
                && let Some(attr) = astutil::version_attr(&f.tree, f.root)
                && let Node::Attribute { pos, .. } = f.tree.node(attr)
                && let Some(off) = pos.offset()
            {
                let (l, c) = line_col(&src, off);
                errs.push(format!(
                    "the @version attribute cannot be used in a file of the module whose {mod_file} declares language version {declared}; the module file decides the version of its files:\n    {shown}:{l}:{c}"
                ));
            }
            // Even if there are errors, it can still be useful to show a (possibly) partial
            // AST.
            let shown_name = if aborted {
                String::new()
            } else {
                relative_filename(&cwd, name)
            };
            out.push_str(&show(&f, &shown_name));
        }
        output::stdout(&out)?;
        if !errs.is_empty() {
            return Err(Fail::new(errs.join("\n")));
        }
        return Ok(());
    }
    let (env, insts) = load(&a.args, lang)?;
    for (inst, err) in &insts {
        if let Some(e) = err {
            output::stdout(&out)?;
            return Err(Fail::new(e.to_string()));
        }
        for f in &inst.files {
            let v = f.language_version.as_deref().unwrap_or(version::LATEST);
            let (sf, _, _) = SourceFile::parse_partial(&f.src, Some(v));
            let name = file_name(&env, &f.path);
            out.push_str(&show(&sf, &relative_filename(&cwd, &name)));
        }
    }
    output::stdout(&out)
}

/// Go's `loadExpASTInstances`.
/// Instances as Go's `load.Instances` returns them, each with its error.
type Insts = Vec<(cuecue_load::Instance, Option<cuecue_load::LoadError>)>;

fn load(args: &[String], lang: Option<String>) -> Result<(Env, Insts)> {
    let env = Env::new()?;
    let mut cfg = LoadConfig::new(env.cwd.clone());
    // cue exp ast only cares about syntax trees; loading the imports just causes extra work
    // and may lead to errors we don't care about.
    cfg.skip_imports = true;
    cfg.language_version = lang;
    if args.iter().any(|a| a == "-") {
        cfg.stdin = Some(read_stdin()?);
    }
    let fs = OsFs::new(&env.root);
    let insts = Loader::with_config(&fs, cfg)
        .load_each(args)
        .map_err(|e| Fail::new(e.to_string()))?;
    Ok((env, insts))
}

/// Go's `runExpASTJoin`.
fn join(a: &JoinArgs) -> Result<()> {
    let lang = language_version(a.language_version.as_deref())?;
    let (_, insts) = load(&a.args, lang)?;
    let [(inst, err)] = insts.as_slice() else {
        return Err(Fail::new("joining multiple instances is not possible yet"));
    };
    if let Some(e) = err {
        return Err(Fail::new(e.to_string()));
    }
    // The files' sources one after another, so that the joint tree can point into them all.
    let mut src = String::new();
    let mut parsed = Vec::new();
    for f in &inst.files {
        let v = f.language_version.as_deref().unwrap_or(version::LATEST);
        #[allow(clippy::cast_possible_truncation)]
        parsed.push((src.len() as u32, f.src.as_str(), v));
        src.push_str(&f.src);
    }
    let mut joint = Tree::new(&src);
    let root = joint.push(Node::File { decls: Vec::new() });
    let mut refs = astutil::Refs::default();
    // TODO (as Go): sort and deduplicate imports.
    let mut specs = Vec::new();
    let mut decls = Vec::new();
    for &(base, s, v) in &parsed {
        let (sf, _, _) = SourceFile::parse_partial(s, Some(v));
        let mut map = HashMap::from([(sf.root, root)]);
        for spec in astutil::import_specs(&sf.tree, sf.root) {
            specs.push(joint.graft(&sf.tree, spec, base, &mut map));
        }
        let all = sf.decls();
        for &d in &all[preamble_len(&sf.tree, all)..] {
            decls.push(joint.graft(&sf.tree, d, base, &mut map));
        }
        // The identifiers keep what they referred to in their own file.
        refs.extend_mapped(&sf.refs, &map);
    }
    let imports = joint.push(Node::ImportDecl {
        import: cuecue_format::Pos::NONE,
        lparen: cuecue_format::Pos::NONE,
        specs,
        rparen: cuecue_format::Pos::NONE,
    });
    decls.insert(0, imports);
    *joint.node_mut(root) = Node::File { decls };
    let mut file = SourceFile {
        tree: joint,
        root,
        refs,
        experiments: version::FileExperiments::default(),
    };
    // Sanitize the resulting file so that, for example, multiple packages imported as the
    // same name avoid collisions.
    cuecue_tools::astutil::sanitize_files(&mut [&mut file]).map_err(|es| {
        Fail::new(
            es.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
    })?;
    output::stdout(&file.format())
}

/// Go's `File.Preamble`: the number of leading declarations up to the last package clause
/// or import declaration among the leading comments, attributes and those.
fn preamble_len(t: &Tree<'_>, decls: &[cuecue_format::NodeId]) -> usize {
    let mut p = 0;
    for (i, &d) in decls.iter().enumerate() {
        match t.node(d) {
            Node::Package { .. } | Node::ImportDecl { .. } => p = i + 1,
            Node::CommentGroup { .. } | Node::Attribute { .. } => {}
            _ => break,
        }
    }
    p
}

/// The loaded file `path` (relative to the file system root) as a file name, `-` for stdin.
fn file_name(env: &Env, path: &str) -> String {
    if path == "-" {
        return path.to_owned();
    }
    env.root.join(path).to_string_lossy().into_owned()
}

/// Go's `relativeFilename`: an absolute file name relative to the working directory; others
/// as they are.
fn relative_filename(cwd: &Path, name: &str) -> String {
    let p = Path::new(name);
    if !p.is_absolute() {
        return name.to_owned();
    }
    let a: Vec<Component<'_>> = cwd.components().collect();
    let b: Vec<Component<'_>> = p.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut rel = PathBuf::new();
    for _ in common..a.len() {
        rel.push("..");
    }
    for c in &b[common..] {
        rel.push(c);
    }
    let s = rel.to_string_lossy().replace('\\', "/");
    if s.is_empty() { ".".to_owned() } else { s }
}

/// A file name as error positions show it (Go's `errors.relPath`): an absolute one relative
/// to the working directory, starting with a dot.
fn shown_path(cwd: &Path, name: &str) -> String {
    if !Path::new(name).is_absolute() {
        return name.to_owned();
    }
    let rel = relative_filename(cwd, name);
    if rel.starts_with('.') {
        rel
    } else {
        format!("./{rel}")
    }
}

/// Go's `owningModuleFile`: the module file of the module `path` is in, relative to the
/// working directory when inside it, with the language version it declares (empty if none).
fn owning_module_file(cwd: &Path, path: &Path) -> Option<(String, String)> {
    let abs = cwd.join(path);
    let root = loader_module_root(abs.parent()?)?;
    let mod_file = root.join("cue.mod").join("module.cue");
    // A cue.mod without a module file does not make a module.
    let data = std::fs::read(&mod_file).ok()?;
    let declared = cuecue_registry::ModFile::parse_non_strict(&data, &mod_file.to_string_lossy())
        .ok()
        .and_then(|m| m.language)
        .unwrap_or_default();
    let name = mod_file.to_string_lossy().into_owned();
    let rel = relative_filename(cwd, &name);
    let shown = if rel.starts_with("..") { name } else { rel };
    Some((shown, declared))
}

/// Go's `loaderModuleRoot`: the nearest directory from `dir` up with a `cue.mod`.
fn loader_module_root(dir: &Path) -> Option<PathBuf> {
    let mut dir = dir.to_path_buf();
    loop {
        if dir.join("cue.mod").exists() {
            return Some(dir);
        }
        let parent = dir.parent()?.to_path_buf();
        if parent.file_name().is_some_and(|n| n == "cue.mod") {
            return None;
        }
        dir = parent;
    }
}

/// 1-based line and column of `off` in `src`, as Go's `token.File` reports them.
fn line_col(src: &str, off: u32) -> (u32, u32) {
    let map = cuecue_syntax::SourceMap::new(src);
    // A line starting at the very end is no line.
    if off > 0 && off as usize == src.len() && src.ends_with('\n') {
        let lc = map.line_col(off - 1);
        (lc.line, lc.col + 1)
    } else {
        let lc = map.line_col(off);
        (lc.line, lc.col)
    }
}
