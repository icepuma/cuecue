//! The external validator receives the current contents of Git-tracked
//! files, including unsaved edits.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Cursor, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

pub(super) struct Snapshot {
    pub repo: String,
    pub commit: String,
    pub zip: Vec<u8>,
    pub open: BTreeSet<String>,
}

fn git(root: &Path, args: &[&str]) -> io::Result<String> {
    let output = Command::new("git")
        .current_dir(root)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "--git-dir=.git",
            "--work-tree=.",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!("git {} failed", args[0])));
    }
    String::from_utf8(output.stdout).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn repo_name(origin: &str) -> String {
    // The remote identifies a repository. Never forward URL credentials.
    let mut name = origin.trim().to_owned();
    if let Some((scheme, rest)) = name.split_once("://") {
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let authority = rest.split('/').next().unwrap_or_default();
        if let Some((_, host)) = authority.rsplit_once('@') {
            name = format!("{scheme}://{host}{}", &rest[authority.len()..]);
        } else {
            name = format!("{scheme}://{rest}");
        }
    }
    if let Some(project) = name
        .strip_prefix("git@github.com:")
        .or_else(|| name.strip_prefix("https://github.com/"))
    {
        return format!("github:{}", project.strip_suffix(".git").unwrap_or(project));
    }
    name
}

fn start(
    writer: &mut ZipWriter<Cursor<Vec<u8>>>,
    name: &str,
    modified: SystemTime,
) -> io::Result<()> {
    let seconds = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(5))
        .with_extended_timestamp(Some(u32::try_from(seconds).unwrap_or(u32::MAX)), None, None)?;
    writer.start_file(name, options)?;
    Ok(())
}

pub(super) fn build(root: &Path, overlays: &BTreeMap<PathBuf, String>) -> io::Result<Snapshot> {
    let repo = repo_name(&git(root, &["config", "--local", "remote.origin.url"])?);
    let commit = git(root, &["rev-parse", "--verify", "HEAD"])?
        .trim()
        .to_owned();
    if commit.is_empty()
        || !commit.len().is_multiple_of(2)
        || !commit.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Git commit ID",
        ));
    }
    let names = git(root, &["ls-files", "--full-name", "-z", ":/"])?;
    let tracked: BTreeSet<_> = names.split_terminator('\0').map(Path::new).collect();
    let canonical = root.canonicalize()?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let mut open = BTreeSet::new();
    for &relative in &tracked {
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Git file path",
            ));
        }
        let name = relative.to_str().ok_or(io::ErrorKind::InvalidData)?;
        let file = root.join(relative);
        if let Some(text) = overlays.get(relative) {
            start(&mut writer, name, SystemTime::now())?;
            writer.write_all(text.as_bytes())?;
            open.insert(name.to_owned());
        } else {
            // A tracked link must not expose untracked data or another checkout.
            let resolved = file.canonicalize()?;
            if !resolved
                .strip_prefix(&canonical)
                .is_ok_and(|p| tracked.contains(p))
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "link target is not a tracked file",
                ));
            }
            if !resolved.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected a regular tracked file",
                ));
            }
            let mut reader = File::open(resolved)?;
            start(&mut writer, name, reader.metadata()?.modified()?)?;
            io::copy(&mut reader, &mut writer)?;
        }
    }
    Ok(Snapshot {
        repo,
        commit,
        open,
        zip: writer.finish()?.into_inner(),
    })
}

#[cfg(test)]
mod tests {
    use super::repo_name;

    #[test]
    fn public_repo_identity() {
        for origin in [
            "git@github.com:example/demo.git",
            "https://github.com/example/demo",
            "https://user:token@github.com/example/demo.git?code=private#branch",
        ] {
            assert_eq!(repo_name(origin), "github:example/demo");
        }
        assert_eq!(
            repo_name("https://user@repo.test/path.git"),
            "https://repo.test/path.git"
        );
    }
}
