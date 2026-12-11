//! The git side of Go's `internal/vcs`: finding the repository, its status and its files.

use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::{Fail, Result};

pub(super) struct Git {
    root: PathBuf,
}

/// `vcs.Status`.
pub(super) struct Status {
    pub revision: String,
    /// Unix seconds, or 0.
    pub commit_time: i64,
    pub uncommitted: bool,
}

impl Git {
    /// `newGitVCS`: the repository holding `dir`, found by its `.git`.
    pub(super) fn new(dir: &Path) -> Result<Self> {
        dir.ancestors()
            .find(|d| d.join(".git").exists())
            .map(|r| Git {
                root: r.to_path_buf(),
            })
            .ok_or_else(|| {
                Fail::new(format!(
                    "git VCS not found in any parent of {:?}",
                    dir.display().to_string()
                ))
            })
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// `ListFiles`: the tracked files below `dir`, relative to it, sorted.
    pub(super) fn list_files(dir: &Path) -> Result<Vec<String>> {
        let out = run(dir, &["ls-files", "-z", "--"])?;
        let out = out.strip_suffix('\0').unwrap_or(&out);
        if out.is_empty() {
            return Ok(Vec::new());
        }
        let mut files: Vec<String> = out.split('\0').map(str::to_owned).collect();
        files.sort();
        Ok(files)
    }

    /// `Status` of `paths`: whether anything is uncommitted, and the last commit.
    pub(super) fn status(&self, paths: &[&Path]) -> Result<Status> {
        let mut args = vec!["status".to_owned(), "--porcelain".into(), "--".into()];
        args.extend(paths.iter().map(|p| p.display().to_string()));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let uncommitted = !run(&self.root, &args)?.is_empty();
        // `git log` fails in a repository without commits; that is fine with uncommitted files.
        let (mut revision, mut commit_time) = (String::new(), 0);
        match run(
            &self.root,
            &[
                "-c",
                "log.showsignature=false",
                "log",
                "-1",
                "--format=%H:%ct",
            ],
        ) {
            Ok(out) => {
                let (rev, t) = out.trim().split_once(':').unwrap_or((out.trim(), ""));
                if rev.is_empty() {
                    return Err(Fail::new(format!("unrecognized VCS tool output {out:?}")));
                }
                let secs: i64 = t.parse().map_err(|e| {
                    Fail::new(format!(
                        "unrecognized VCS tool output: strconv.ParseInt: parsing {t:?}: {e}"
                    ))
                })?;
                rev.clone_into(&mut revision);
                // ponytail: published as UTC, where Go marshals `time.Unix` in the local zone (same
                // instant). Add zone lookup if a consumer compares the text.
                commit_time = secs;
            }
            Err(e) if !uncommitted => return Err(e),
            Err(_) => {}
        }
        Ok(Status {
            revision,
            commit_time,
            uncommitted,
        })
    }
}

/// `runCmd`: the output of `git args...` run in `dir`.
fn run(dir: &Path, args: &[&str]) -> Result<String> {
    let quoted = || {
        let q: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
        format!("[{}]", q.join(" "))
    };
    let o = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| Fail::new(format!("running \"git\" {}: {e}", quoted())))?;
    if !o.status.success() {
        return Err(Fail::new(format!(
            "running \"git\" {}: {}: {}",
            quoted(),
            o.status
                .code()
                .map_or_else(|| "signal".to_owned(), |c| format!("exit status {c}")),
            String::from_utf8_lossy(&o.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// `filepath.Rel(base, target)` for absolute paths.
pub(super) fn relative(base: &Path, target: &Path) -> String {
    let b: Vec<Component<'_>> = base.components().collect();
    let t: Vec<Component<'_>> = target.components().collect();
    let common = b.iter().zip(&t).take_while(|(x, y)| x == y).count();
    let mut out = PathBuf::new();
    for _ in common..b.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c);
    }
    let s = out.display().to_string();
    if s.is_empty() { ".".to_owned() } else { s }
}
