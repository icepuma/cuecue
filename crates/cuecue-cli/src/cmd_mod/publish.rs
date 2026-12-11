//! `cue mod publish` (Go's `runModUpload`): zips the current module, from the directory or from
//! the files its VCS tracks, and pushes it to its registry, or describes or writes the image
//! without pushing.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use cuecue_registry::{
    LANGUAGE_VERSION, Metadata, ModFile, ModuleCache, PublishTarget, Resolver, Version, ZipFile,
    semver,
};

use super::vcs::Git;
use super::{err, module_file, module_root, suggest};
use crate::{Fail, Result};

pub(super) struct Flags<'a> {
    pub dry_run: bool,
    pub json: bool,
    pub out: Option<&'a str>,
}

pub(super) fn publish(version: &str, f: &Flags<'_>) -> Result<()> {
    Resolver::from_cue_registry(&std::env::var("CUE_REGISTRY").unwrap_or_default()).map_err(err)?;
    let out_dir = f.out.filter(|o| !o.is_empty());
    let dry_run = f.dry_run || f.json || out_dir.is_some();
    let root = module_root()?;
    let cache = ModuleCache::from_env().map_err(err)?;
    // The published module.cue must be tidy.
    cuecue_registry::check_tidy(&cache, &root, false).map_err(suggest)?;
    let mod_path = module_file(&root);
    let data = std::fs::read(&mod_path).map_err(err)?;
    let mut mf = ModFile::parse(&data, &mod_path.display().to_string()).map_err(err)?;
    if !semver::is_valid(version) {
        return Err(Fail::new(format!(
            "invalid publish version {version:?}; must be valid semantic version (see http://semver.org)"
        )));
    }
    if semver::canonical(version) != version {
        return Err(Fail::new(format!(
            "publish version {version:?} is not in canonical form"
        )));
    }
    let major = mf.major_version();
    if semver::major(version) != major {
        let how = if mf
            .module
            .split_once('@')
            .is_some_and(|(_, v)| !v.is_empty())
        {
            "the major version"
        } else {
            "implied major version"
        };
        let declared = if how == "the major version" {
            "declared in"
        } else {
            "in"
        };
        return Err(Fail::new(format!(
            "publish version {version:?} does not match {how} {major:?} {declared} {:?}; must be {major}.N.N",
            mod_path.display().to_string()
        )));
    }
    let mv = Version::new(&mf.qualified_module(), version)
        .map_err(|e| Fail::new(format!("cannot form module version: {e}")))?;
    if mf.source.is_none() {
        // `source` became required in v0.9.0-alpha.2; earlier modules publish themselves.
        let lang = mf.language.as_deref().unwrap_or(LANGUAGE_VERSION);
        if semver::compare(lang, "v0.9.0-alpha.2").is_lt() {
            mf.source = Some("self".to_owned());
        } else {
            return Err(Fail::new(
                "publishing a module requires a source field in cue.mod/module.cue; choose a source with 'cue mod edit --source'",
            ));
        }
    }
    let (zip, meta) = match mf.source.as_deref() {
        Some("self") => (
            cuecue_registry::create_zip_from_dir(&root).map_err(err)?,
            None,
        ),
        Some(kind) => vcs_zip(kind, &root)?,
        None => unreachable!("source set above"),
    };
    let registry = cache
        .registry()
        .ok_or_else(|| Fail::new("no registry configured"))?;
    let target = match (out_dir, dry_run) {
        (Some(d), _) => PublishTarget::ImageLayout(Path::new(d)),
        (None, true) => PublishTarget::DryRun,
        (None, false) => PublishTarget::Registry,
    };
    let p = registry
        .put_module(&mv, &zip, meta.as_ref(), target)
        .map_err(err)?;
    if root.join("cue.mod").join("local-module.cue").exists() {
        eprintln!(
            "note: cue.mod/local-module.cue is not published; it only affects local development"
        );
    }
    let text = if f.json {
        // `json.MarshalIndent(publishInfo, "", "\t")`.
        let mut s = format!(
            "{{\n\t\"version\": {},\n\t\"ref\": {}",
            json(&mv.to_string()),
            json(&p.reference())
        );
        if p.insecure {
            s.push_str(",\n\t\"insecure\": true");
        }
        s.push_str(",\n\t\"files\": ");
        if p.files.is_empty() {
            s.push_str("null");
        } else {
            let files: Vec<String> = p.files.iter().map(|f| format!("\t\t{}", json(f))).collect();
            let _ = write!(s, "[\n{}\n\t]", files.join(",\n"));
        }
        s.push_str("\n}\n");
        s
    } else if let Some(d) = out_dir {
        format!("wrote image for {mv} to {d}\n")
    } else if dry_run {
        format!("dry-run published {mv} to {}\n", p.short_reference())
    } else {
        format!("published {mv} to {}\n", p.short_reference())
    };
    crate::output::stdout(&text)
}

/// The zip of the files a VCS tracks in the module, with the root `LICENSE` of the repository
/// when the module has none, and the commit as metadata.
fn vcs_zip(kind: &str, root: &Path) -> Result<(Vec<u8>, Option<Metadata>)> {
    if kind != "git" {
        return Err(Fail::new(format!("unrecognized VCS type {kind:?}")));
    }
    let git = Git::new(root)?;
    let status = git.status(&[root])?;
    if status.uncommitted {
        return Err(Fail::new("VCS state is not clean"));
    }
    let files = Git::list_files(root)?;
    if !files.iter().any(|f| f == "cue.mod/module.cue") {
        // module.cue exists and nothing is uncommitted, so git must be ignoring it.
        return Err(Fail::new(format!(
            "cue.mod/module.cue is not tracked by {kind}; the module directory may be ignored"
        )));
    }
    let mut archive: Vec<ZipFile> = files
        .iter()
        .map(|f| ZipFile {
            path: f.clone(),
            abs: root.join(f),
        })
        .collect();
    if !files.iter().any(|f| f == "LICENSE")
        && root != git.root()
        && let Some(l) = root_license(&git)?
    {
        archive.push(ZipFile {
            path: "LICENSE".to_owned(),
            abs: l,
        });
    }
    let zip = cuecue_registry::create_zip(&archive).map_err(err)?;
    Ok((
        zip,
        Some(Metadata {
            vcs_type: kind.to_owned(),
            vcs_commit: status.revision,
            vcs_commit_time: status.commit_time,
        }),
    ))
}

/// `rootLICENSEFile`: the repository root's `LICENSE`, if any, which must be committed.
fn root_license(git: &Git) -> Result<Option<PathBuf>> {
    let l = git.root().join("LICENSE");
    let rel = || {
        std::env::current_dir().map_or_else(
            |_| l.display().to_string(),
            |cwd| super::vcs::relative(&cwd, &l),
        )
    };
    let md = match std::fs::symlink_metadata(&l) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(err(e)),
    };
    if !md.is_file() {
        return Err(Fail::new(format!("{} is not a regular file", rel())));
    }
    if git.status(&[&l])?.uncommitted {
        return Err(Fail::new(format!("VCS state is not clean for {}", rel())));
    }
    Ok(Some(l))
}

/// A JSON string as Go's `encoding/json` writes it.
fn json(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '<' | '>' | '&' => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}
