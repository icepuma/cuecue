//! `cue refactor imports` (Go's `cmd/cue/cmd/refactor.go` and `refactor_imports.go`).

use std::collections::HashMap;
use std::path::Path;

use clap::{Args, Subcommand};
use cuecue::{LoadConfig, Loader, OsFs};
use cuecue_format::{Node, NodeId};
use cuecue_registry::{ImportPath, ModFile, semver};
use cuecue_syntax::version;
use cuecue_tools::SourceFile;
use cuecue_tools::astutil;

use crate::input::Env;
use crate::{Fail, Result};

#[derive(Subcommand, Debug)]
pub(crate) enum RefactorCmd {
    /// rewrite import paths
    Imports(ImportsArgs),
}

#[derive(Args, Debug)]
pub(crate) struct ImportsArgs {
    args: Vec<String>,
    /// exact match for package path instead of prefix match
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    exact: Option<bool>,
    /// update imported identifier name too
    #[arg(long = "update-ident", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    update_ident: Option<bool>,
    /// match all versions when major version omitted
    #[arg(long = "all-major", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    all_major: Option<bool>,
    /// specify imported identifier (implies --exact)
    #[arg(long, default_value = "")]
    ident: String,
}

pub(crate) fn run(c: &RefactorCmd) -> Result<()> {
    match c {
        RefactorCmd::Imports(a) => imports(a),
    }
}

/// Go's `runRefactorImports`.
fn imports(a: &ImportsArgs) -> Result<()> {
    // Cobra's `RangeArgs(1, 2)`.
    if !(1..=2).contains(&a.args.len()) {
        return Err(Fail::new(format!(
            "accepts between 1 and 2 arg(s), received {}",
            a.args.len()
        )));
    }
    let mut exact = a.exact.unwrap_or(false);
    let update_ident = a.update_ident.unwrap_or(false);
    let all_major = a.all_major.unwrap_or(false);
    let new_ident = a.ident.as_str();
    if !new_ident.is_empty() {
        exact = true;
    }
    let new_ip = ImportPath::parse(&a.args[a.args.len() - 1]);
    let mut old_ip = if a.args.len() > 1 {
        ImportPath::parse(&a.args[0])
    } else {
        new_ip.clone()
    };
    // The `--exact` flag is implied by an explicit package qualifier.
    exact = exact || new_ip.explicit_qualifier || old_ip.explicit_qualifier;
    // When matching, whether the qualifier is explicit does not matter.
    old_ip.explicit_qualifier = false;

    let mod_root = crate::cmd_fix::find_module_root()?;
    // Go's `readModuleFile`; like Go, a module file that does not read is no error.
    let mod_path = mod_root.join("cue.mod").join("module.cue");
    let Some(mf) = std::fs::read(&mod_path)
        .ok()
        .and_then(|d| ModFile::parse_non_strict(&d, &mod_path.display().to_string()).ok())
    else {
        return Ok(());
    };

    // With one argument and no `--exact`, the old path is the new one at the current default
    // major version.
    if a.args.len() == 1 && !exact {
        old_ip.version.clear();
        let mv = mf
            .module_for_import(&old_ip.to_string())
            .ok_or_else(|| Fail::new(format!("cannot resolve module version for {old_ip}")))?;
        semver::major(mv.version()).clone_into(&mut old_ip.version);
    }

    let mut exact_module = String::new();
    if all_major {
        old_ip.version.clear();
    } else if let Some(mv) = mf.module_for_import(&old_ip.to_string()) {
        // The path matches a module: only its paths change.
        mv.path().clone_into(&mut exact_module);
        semver::major(mv.version()).clone_into(&mut old_ip.version);
    } else if !old_ip.version.is_empty() {
        return Err(Fail::new(format!(
            "path {} has a major version but does not resolve to a module in the dependencies",
            crate::tool::go_quote(&old_ip.to_string())
        )));
    }
    let match_pkg = |mut ip: ImportPath| -> bool {
        if !crate::cmd_mod::pkg_is_underneath(&ip.path, &old_ip.path) {
            return false;
        }
        ip.explicit_qualifier = false;
        if all_major {
            // All major versions, regardless.
            ip.version.clear();
        } else if ip.version.is_empty() && !old_ip.version.is_empty() {
            // The pattern has a major version, which the import's module must have.
            let Some(mv) = mf.module_for_import(&ip.to_string()) else {
                return false;
            };
            if !exact_module.is_empty() && mv.path() != exact_module {
                return false;
            }
            semver::major(mv.version()).clone_into(&mut ip.version);
        } else if !exact_module.is_empty()
            && mf
                .module_for_import(&ip.to_string())
                .is_none_or(|mv| mv.path() != exact_module)
        {
            return false;
        }
        if exact {
            return ip == old_ip;
        }
        // The path prefix matches and an explicit qualifier implies `exact`: only the major
        // version is left to check.
        old_ip.version.is_empty() || ip.version == old_ip.version
    };
    let process = |import_path: &str, ident: &str| -> (String, String) {
        let old = ImportPath::parse(import_path);
        if !match_pkg(old.clone()) {
            return (import_path.to_owned(), ident.to_owned());
        }
        let mut nip = new_ip.clone();
        if !exact
            && let Some(suffix) = old.path.strip_prefix(old_ip.path.as_str())
            && !suffix.is_empty()
        {
            nip.path.push_str(suffix);
            // The replacement's qualifier no longer applies to the changed path.
            nip.qualifier.clear();
            nip.explicit_qualifier = false;
        }
        if exact_module.is_empty() && nip.version.is_empty() {
            // Any of several modules: keep the imports' major versions.
            nip.version.clone_from(&old.version);
        }
        if !new_ident.is_empty() {
            return (nip.to_string(), new_ident.to_owned());
        }
        if old.explicit_qualifier {
            // The old import wants a specific package.
            nip.qualifier.clone_from(&old.qualifier);
        }
        if !update_ident || !ident.is_empty() {
            // Keep the identifier, or the explicit alias there is.
            let ident = if ident.is_empty() {
                &old.qualifier
            } else {
                ident
            };
            return (nip.to_string(), ident.to_owned());
        }
        if nip.path.len() == new_ip.path.len() || nip.explicit_qualifier {
            // The path or the explicit qualifier is unchanged, so the qualifier is too.
            let q = nip.qualifier.clone();
            return (nip.to_string(), q);
        }
        nip.qualifier.clear();
        // Round-trip the new import path for its qualifier.
        let nip = ImportPath::parse(&nip.to_string());
        (nip.to_string(), nip.qualifier)
    };

    let env = Env::new()?;
    let rel = |p: &Path| {
        p.strip_prefix(&env.root)
            .map_or_else(|_| p.display().to_string(), |r| r.display().to_string())
    };
    let root = rel(&mod_root);
    let mut cfg = LoadConfig::new(root.clone()).with_module_root(root);
    cfg.tests = true;
    cfg.tools = true;
    cfg.all_cue_files = true;
    cfg.package = Some("*".to_owned());
    // Import paths are refactored even when some external imports do not resolve.
    cfg.skip_imports = true;
    let fs = OsFs::new(&env.root);
    let insts = Loader::with_config(&fs, cfg)
        .load_each(&["./...".to_owned()])
        .map_err(|e| Fail::new(e.to_string()))?;
    for (inst, err) in &insts {
        if let Some(e) = err {
            return Err(Fail::new(e.to_string()));
        }
        for f in &inst.files {
            // Files inherited from parent directories are left alone.
            if parent(&f.path) != inst.dir.trim_end_matches('/') {
                continue;
            }
            let v = inst.language_version.as_deref().unwrap_or(version::LATEST);
            let mut sf = SourceFile::parse(&f.src, Some(v)).map_err(|d| {
                Fail::new(d.first().map_or_else(String::new, |d| d.message.clone()))
            })?;
            if !refactor_imports(&mut sf, &process) {
                continue;
            }
            astutil::sanitize_files(&mut [&mut sf]).map_err(|es| {
                Fail::new(es.into_iter().map(|e| e.msg).collect::<Vec<_>>().join("\n"))
            })?;
            let data = sf.format();
            std::fs::write(env.root.join(&f.path), data).map_err(|e| {
                Fail::new(format!("open {}: {}", f.path, crate::cmd_fix::io_why(&e)))
            })?;
        }
    }
    Ok(())
}

/// Go's `filepath.Dir` of a slash-separated path relative to the filesystem root.
fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(d, _)| d)
}

/// Go's `refactorImports`: calls `process` with the path and explicit identifier (`""` if
/// none) of every import of `f`, replacing them with what it returns, and renames the
/// references to imports whose identifier changed. Reports whether `f` changed.
fn refactor_imports(
    f: &mut SourceFile<'_>,
    process: &dyn Fn(&str, &str) -> (String, String),
) -> bool {
    let mut ident_changes: HashMap<NodeId, String> = HashMap::new();
    let mut changed = false;
    for spec in astutil::import_specs(&f.tree, f.root) {
        let Node::ImportSpec { name, path } = f.tree.node(spec).clone() else {
            continue;
        };
        let Some(info) = astutil::parse_import_spec(&f.tree, spec) else {
            continue;
        };
        let import_path = info.id;
        let mut ident = name
            .and_then(|n| astutil::ident_name(&f.tree, n))
            .unwrap_or_default()
            .to_owned();
        let (new_path, mut new_ident) = process(&import_path, &ident);
        if new_path == import_path && new_ident == ident {
            continue;
        }
        changed = true;
        let mut path = path;
        if new_path != import_path {
            path = astutil::new_string(&mut f.tree, &new_path);
        }
        if ident.is_empty() {
            ident = ImportPath::parse(&import_path).qualifier;
        }
        let nip = ImportPath::parse(&new_path);
        if new_ident.is_empty() {
            new_ident.clone_from(&nip.qualifier);
        }
        let name = if new_ident == nip.qualifier {
            // No alias is needed. The path takes the alias's place on its line.
            if let Some(n) = name {
                let rel = f.tree.pos(n).rel();
                f.tree.set_rel(path, rel);
            }
            None
        } else {
            Some(astutil::new_ident(&mut f.tree, &new_ident))
        };
        *f.tree.node_mut(spec) = Node::ImportSpec { name, path };
        if new_ident != ident {
            // References to the import need the new name.
            ident_changes.insert(spec, new_ident);
        }
    }
    if !ident_changes.is_empty() {
        let mut stack = vec![f.root];
        let mut kids = Vec::new();
        while let Some(n) = stack.pop() {
            match f.tree.node(n) {
                // The specs are done.
                Node::ImportSpec { .. } => continue,
                Node::Ident { .. } => {
                    if let Some(name) = f.refs.node(n).and_then(|s| ident_changes.get(&s)) {
                        let name = name.clone();
                        astutil::set_ident_name(&mut f.tree, n, &name);
                    }
                    continue;
                }
                _ => {}
            }
            kids.clear();
            f.tree.children(n, &mut kids);
            stack.extend(kids.iter().rev());
        }
    }
    changed
}
