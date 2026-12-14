//! Go package extraction for `cue get go`. The Go tool selects source files and
//! resolves modules. The parser and the CUE translation run in Rust.
mod check;
mod omit;
mod render;
mod tags;
mod target;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::go::{
    ast::{self, Cg, Decl, Expr, FieldList, Spec},
    parser, strconv, token, unicode,
};
use cuecue_stdlib::text::regexp::Regexp;
use cuecue_syntax::literal::quote;
use serde::Deserialize;

#[derive(Debug)]
pub struct Config<'a> {
    pub root: &'a Path,
    pub version: &'a str,
    pub local: bool,
    pub package: Option<&'a str>,
    pub outfile: Option<&'a str>,
    pub codec: &'a str,
    pub omit: &'a [String],
    pub exclude: &'a str,
    pub verbose: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Package {
    dir: PathBuf,
    import_path: String,
    name: String,
    dep_only: bool,
    standard: bool,
    imports: Vec<String>,
    import_map: BTreeMap<String, String>,
    go_files: Vec<String>,
    cgo_files: Vec<String>,
    module: Option<Module>,
    error: Option<ListError>,
    #[serde(skip)]
    files: Vec<File>,
}

#[derive(Deserialize)]
struct Module {
    #[serde(rename = "Main", default)]
    main: bool,
    #[serde(rename = "GoVersion", default)]
    go_version: String,
}

#[derive(Deserialize)]
struct ListError {
    #[serde(rename = "Err")]
    err: String,
}

struct File {
    name: String,
    src: String,
    positions: token::File,
    ast: ast::File,
    imports: BTreeMap<String, String>,
    import_specs: Vec<(token::Pos, String, String)>,
}

impl File {
    // go/types uses the module language version unless a build constraint
    // implies a version. File versions have a lower bound of Go 1.21.
    fn go_minor(&self, pkg: &Package) -> Option<u32> {
        use crate::go::constraint;
        let build = self
            .ast
            .comments
            .iter()
            .flat_map(|group| &group.list)
            .take_while(|c| c.pos() < self.ast.package)
            .find(|c| constraint::is_go_build(&c.text));
        if let Some(line) = build
            && let Ok(expr) = constraint::parse(&line.text)
            && let Some(minor) = constraint::go_minor(&expr)
        {
            return Some(minor.max(21));
        }
        let version = &pkg.module.as_ref()?.go_version;
        version.strip_prefix("1.")?.split('.').next()?.parse().ok()
    }

    fn text(&self, x: &Expr) -> &str {
        &self.src[self.positions.offset(x.pos())..self.positions.offset(x.end())]
    }

    fn doc(&self, cg: Cg) -> String {
        let mut out = String::new();
        if let Some(i) = cg {
            for c in &self.ast.comments[i].list {
                if let Some(line) = c.text.strip_prefix("//") {
                    if !crate::go::doc_comment::is_directive(line) {
                        let _ = writeln!(out, "{}", c.text);
                    }
                } else {
                    let text = &c.text[2..c.text.len() - 2];
                    let text = text.strip_prefix('\n').unwrap_or(text);
                    let first = text.split('\n').next().unwrap_or_default();
                    let mut common = first.len() - first.trim_start_matches([' ', '\t']).len();
                    for line in text.split('\n') {
                        if let Some(i) = line.bytes().zip(first.bytes()).position(|(a, b)| a != b) {
                            common = common.min(i);
                        }
                    }
                    // makeDoc preserves an empty final line between adjacent
                    // comment blocks unless it is shorter than the indent.
                    let mut lines = text.split('\n').peekable();
                    while let Some(line) = lines.next() {
                        if lines.peek().is_none() && line.len() < common {
                            break;
                        }
                        if line.len() <= common {
                            out.push_str("//\n");
                        } else {
                            let _ = writeln!(out, "// {}", &line[common..]);
                        }
                    }
                }
            }
        }
        out.trim_start_matches("//\n")
            .trim_end_matches("//\n")
            .to_owned()
    }
}

fn unquote(s: &str) -> Option<String> {
    String::from_utf8(strconv::unquote(s.as_bytes())?).ok()
}

type Packages = BTreeMap<String, Package>;

// Match get_go.go's purgeFuncBodies. Keep source positions and type bodies.
// An inferred array length also needs the literal's elements and explicit keys.
fn declaration_source(src: &[u8]) -> Vec<u8> {
    use token::Token;
    let mut scan = crate::go::scanner::Scanner::new(token::File::new("", src.len()), src, 0);
    let mut out = src.to_vec();
    let mut braces = Vec::new();
    let mut prev = Token::Eof;
    let mut inferred = false;
    loop {
        let (pos, tok, _) = scan.scan();
        match tok {
            Token::Eof => return out,
            Token::Semicolon => inferred = false,
            Token::Rbrack if prev == Token::Ellipsis => inferred = true,
            Token::Lbrace => {
                let preserve = matches!(prev, Token::Struct | Token::Interface)
                    || std::mem::take(&mut inferred);
                braces.push((!preserve).then(|| scan.file.offset(pos) + 1));
            }
            Token::Rbrace => {
                if let Some(Some(start)) = braces.pop()
                    && braces.is_empty()
                {
                    for byte in &mut out[start..scan.file.offset(pos)] {
                        if *byte != b'\n' {
                            *byte = b' ';
                        }
                    }
                }
            }
            _ => {}
        }
        prev = tok;
    }
}

fn load(args: &[String], diagnostics: &mut Vec<String>) -> Result<Packages, String> {
    let output = Command::new("go")
        .args([
            "list",
            "-e",
            "-deps",
            "-json=Dir,ImportPath,Name,DepOnly,Standard,Imports,ImportMap,GoFiles,CgoFiles,Module,Error",
            "--",
        ])
        .args(args)
        .output()
        .map_err(|e| format!("go list: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .trim_end()
            .to_owned());
    }
    let mut packages = Packages::new();
    for item in serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Package>() {
        let pkg = item.map_err(|e| e.to_string())?;
        if let Some(err) = pkg.error {
            return Err(err.err);
        }
        packages.insert(pkg.import_path.clone(), pkg);
    }
    let names: BTreeMap<_, _> = packages
        .values()
        .map(|p| (p.import_path.clone(), p.name.clone()))
        .collect();
    let mut direct: BTreeSet<_> = packages
        .values()
        .filter(|p| !p.standard || !p.dep_only)
        .flat_map(|p| p.imports.iter().cloned())
        .collect();
    direct.extend(
        packages
            .values()
            .filter(|p| !p.standard || !p.dep_only)
            .map(|p| p.import_path.clone()),
    );
    let mut parsed = BTreeSet::new();
    while let Some(path) = direct.pop_first() {
        if !parsed.insert(path.clone()) {
            continue;
        }
        let Some(pkg) = packages.get_mut(&path) else {
            continue;
        };
        // go/packages loads unsafe from the compiler universe. unsafe.go
        // documents its builtins and is not part of the compiled syntax.
        if pkg.import_path == "unsafe" {
            continue;
        }
        for name in pkg.go_files.iter().chain(&pkg.cgo_files) {
            let path = pkg.dir.join(name);
            let src = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let (ast, positions, errors) = parser::parse_file(
                &path.to_string_lossy(),
                &declaration_source(src.as_bytes()),
                parser::PARSE_COMMENTS | parser::ALL_ERRORS | parser::SKIP_OBJECT_RESOLUTION,
            );
            // go/packages reports every parse error, then type-checks the
            // recovered declarations when the parser returns a syntax tree.
            if let Some(errors) = errors {
                diagnostics.extend(errors.0.iter().map(ToString::to_string));
                if ast.is_none() {
                    continue;
                }
            }
            let ast = ast.ok_or_else(|| format!("{}: missing package", path.display()))?;
            let mut imports = BTreeMap::new();
            let mut import_specs = Vec::new();
            for decl in &ast.decls {
                if let Decl::Gen { specs, .. } = decl {
                    for spec in specs {
                        if let Spec::Import { name, path, .. } = spec {
                            let path = unquote(&path.value).ok_or("invalid Go import")?;
                            let path = pkg.import_map.get(&path).cloned().unwrap_or(path);
                            if let Some(alias) =
                                name.as_ref().map(|n| &n.name).or_else(|| names.get(&path))
                            {
                                import_specs.push((spec.pos(), alias.clone(), path.clone()));
                                imports.insert(alias.clone(), path);
                            }
                        }
                    }
                }
            }
            // Follow types across package boundaries. For example, hash.Hash
            // embeds io.Writer even when the caller does not import io.
            let mut visit = |expr: &Expr| {
                ast::inspect_exprs(expr, &mut |node| {
                    if let Expr::Selector { x, .. } = node
                        && let Expr::Ident(n) = x.as_ref()
                        && let Some(dep) = imports.get(&n.name)
                    {
                        direct.insert(dep.clone());
                    }
                    true
                });
            };
            for d in &ast.decls {
                match d {
                    Decl::Gen { specs, .. } => {
                        for spec in specs {
                            match spec {
                                Spec::Type {
                                    typ, type_params, ..
                                } => {
                                    if let Some(list) = type_params {
                                        ast::field_list_exprs(list, &mut visit);
                                    }
                                    visit(typ);
                                }
                                // The type of a variable can come from an imported
                                // function's result, even through another package.
                                Spec::Value { typ, values, .. } => {
                                    if let Some(t) = typ {
                                        visit(t);
                                    }
                                    values.iter().for_each(&mut visit);
                                }
                                Spec::Import { .. } => {}
                            }
                        }
                    }
                    Decl::Func { typ, .. } => ast::func_type_exprs(typ, &mut visit),
                    Decl::Bad { .. } => {}
                }
            }
            pkg.files.push(File {
                name: name.clone(),
                src,
                positions,
                ast,
                imports,
                import_specs,
            });
        }
    }
    Ok(packages)
}

impl Package {
    fn decl(&self, ident: &str) -> Option<(&File, &Expr, bool)> {
        let (file, Spec::Type { typ, assign, .. }) = self.type_spec(ident)? else {
            return None;
        };
        Some((file, typ, *assign != token::NO_POS))
    }

    fn type_spec(&self, ident: &str) -> Option<(&File, &Spec)> {
        for file in &self.files {
            for d in &file.ast.decls {
                if let Decl::Gen { specs, .. } = d
                    && let Some(spec) = specs
                        .iter()
                        .find(|spec| matches!(spec, Spec::Type { name, .. } if name.name == ident))
                {
                    return Some((file, spec));
                }
            }
        }
        None
    }
}

fn exported(name: &str) -> bool {
    name.chars().next().is_some_and(unicode::is_upper)
}

fn def(name: &str) -> String {
    format!("{}#{name}", if exported(name) { "" } else { "_" })
}

struct Extractor<'a> {
    cfg: &'a Config<'a>,
    packages: Packages,
    target: target::Target,
    omissions: omit::Omissions,
    exclusions: Vec<Regexp>,
    codecs: Vec<&'a str>,
}

/// Generate schema files for the requested packages and their referenced types.
///
/// # Errors
/// Returns flag, package loading, translation or file errors.
pub fn extract(cfg: &Config<'_>, args: &[String]) -> Result<(), String> {
    let mut codecs = Vec::new();
    for name in cfg.codec.split(',') {
        let key = tags::key(name);
        for &prev in &codecs {
            if tags::key(prev) == key {
                return Err(format!("codecs {prev} and {name} both read \"{key}\" tags"));
            }
        }
        codecs.push(name);
    }
    let exclusions = cfg
        .exclude
        .split(',')
        .filter(|x| !x.is_empty())
        .map(|x| {
            Regexp::compile(x)
                .map_err(|err| format!("invalid --exclude regexp {}: {err}", quote(x)))
        })
        .collect::<Result<_, _>>()?;
    let selectors = omit::parse(cfg.omit)?;
    let mut diagnostics = Vec::new();
    let packages = load(args, &mut diagnostics)?;
    let mut pending: BTreeSet<_> = packages
        .values()
        .filter(|p| !p.dep_only)
        .map(|p| p.import_path.clone())
        .collect();
    let mut extractor = Extractor {
        omissions: omit::Omissions::default(),
        cfg,
        packages,
        target: target::Target::load()?,
        exclusions,
        codecs,
    };
    if let Err(errors) = extractor.check_declarations() {
        diagnostics.push(errors);
    }
    if !diagnostics.is_empty() {
        return Err(diagnostics.join("\n"));
    }
    if cfg.outfile.is_some() && pending.len() != 1 {
        return Err("--outfile only allows for one package to be specified".into());
    }
    extractor.omissions = omit::resolve(&extractor, selectors)?;
    let mut done = BTreeSet::new();
    while let Some(path) = pending.pop_first() {
        if !done.insert(path.clone()) {
            continue;
        }
        let pkg = &extractor.packages[&path];
        let deps = extractor.package(pkg)?;
        if cfg.outfile.is_none() {
            pending.extend(deps);
        }
    }
    Ok(())
}

impl Extractor<'_> {
    fn package(&self, pkg: &Package) -> Result<BTreeSet<String>, String> {
        let cfg = self.cfg;
        let local = cfg.local && pkg.module.as_ref().is_some_and(|m| m.main);
        let dir = if local {
            pkg.dir.clone()
        } else {
            cfg.root.join("cue.mod/gen").join(&pkg.import_path)
        };
        let mut args = pkg.import_path.clone();
        if cfg.codec != "json,yaml" {
            let _ = write!(args, " --codec={}", cfg.codec);
        }
        let selectors = self.omissions.for_package(pkg, &self.packages);
        if !selectors.is_empty() {
            let _ = write!(args, " --omit={}", selectors.join(","));
        }
        if !cfg.exclude.is_empty() {
            let _ = write!(args, " --exclude={}", cfg.exclude);
        }
        let header = format!(
            "// Code generated by cue get go. DO NOT EDIT.\n\n//cue:generate cue get go {args}\n\n"
        );
        let mut writer = render::Writer::new(self, pkg)?;
        let mut used = BTreeSet::new();
        if cfg.outfile.is_none() {
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        }
        for (i, file) in pkg.files.iter().enumerate() {
            writer.add_file(file)?;
            if cfg.outfile.is_some() && i + 1 < pkg.files.len() {
                continue;
            }
            if cfg.outfile.is_none() && writer.empty() {
                continue;
            }
            let out = writer.finish(&header, &mut used)?;
            let dst = cfg.outfile.map_or_else(
                || dir.join(file.name.replacen(".go", "_go_gen.cue", 1)),
                PathBuf::from,
            );
            if dst == Path::new("-") {
                print!("{out}");
            } else {
                fs::write(&dst, out).map_err(|e| format!("{}: {e}", dst.display()))?;
            }
        }
        if !local && !pkg.files.is_empty() {
            for entry in fs::read_dir(&pkg.dir).map_err(|e| e.to_string())? {
                let path = entry.map_err(|e| e.to_string())?.path();
                if path.extension().is_none_or(|s| s != "cue") || !path.is_file() {
                    continue;
                }
                let src = fs::read_to_string(&path).map_err(|e| e.to_string())?;
                let parsed = cuecue_syntax::parse_file_with(
                    &src,
                    cuecue_syntax::FileId(0),
                    &cuecue_syntax::ParseOptions::default().with_package_clause_only(),
                );
                if let Some(err) = parsed.diagnostics.first() {
                    return Err(err.message.clone());
                }
                if let Some(id) = &parsed.ast.file.package
                    && parsed.ast.name(id.name) == pkg.name
                {
                    let name = path
                        .file_stem()
                        .ok_or("missing filename")?
                        .to_string_lossy();
                    fs::write(
                        dir.join(format!("{name}_gen.cue")),
                        format!("{header}{src}"),
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(used)
    }
}
