//! Module zip checks and extraction (Go's `mod/modzip`).

use crate::error::{Error, Result};
use crate::module::check_file_path;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

/// Maximum size of a module zip, and of its uncompressed contents.
pub const MAX_ZIP_FILE: u64 = 500 << 20;
/// Maximum size of `cue.mod/module.cue`.
pub const MAX_CUE_MOD: u64 = 16 << 20;
/// Maximum size of `LICENSE`.
pub const MAX_LICENSE: u64 = 16 << 20;

/// `CheckZip`: validates entry names and sizes. Returns the index of `cue.mod/module.cue`.
pub(crate) fn check_zip<R: Read + Seek>(module: &str, z: &mut zip::ZipArchive<R>) -> Result<usize> {
    let mut invalid = Vec::new();
    let mut collisions: HashMap<String, (String, bool)> = HashMap::new();
    let mut size = 0u64;
    let mut size_err = None;
    let mut mod_file = None;
    for i in 0..z.len() {
        let zf = z.by_index_raw(i).map_err(|e| zip_err(module, e))?;
        let full = zf.name().map_err(|e| zip_err(module, e))?.into_owned();
        let sz = zf.size();
        drop(zf);
        let mut add = |reason: String| invalid.push(format!("{full}: {reason}"));
        let (name, is_dir) = match full.strip_suffix('/') {
            Some(n) => (n, true),
            None => (full.as_str(), false),
        };
        if clean(name) != name {
            add("file path is not clean".into());
            continue;
        }
        if let Err(Error::InvalidPath { reason, .. }) = check_file_path(name) {
            add(format!("malformed file path {name:?}: {reason}"));
            continue;
        }
        if name == "cue.mod/local-module.cue" {
            add("cue.mod/local-module.cue holds development-time configuration and is never part of a published module".into());
            continue;
        }
        if let Err(e) = check_collision(&mut collisions, name, is_dir) {
            add(e);
            continue;
        }
        let (prefix, rest) = split_cue_mod(name);
        if !rest.is_empty() {
            if !prefix.is_empty() {
                add("cue.mod not in module root directory".into());
                continue;
            }
            if !rest.contains('/') {
                add("cue.mod is not a directory".into());
                continue;
            }
            if !rest.starts_with("cue.mod/") {
                add("cue.mod directories must have lowercase names".into());
                continue;
            }
            if rest.eq_ignore_ascii_case("cue.mod/module.cue") {
                if rest != "cue.mod/module.cue" {
                    add("cue.mod/module.cue files must have lowercase names".into());
                    continue;
                }
                mod_file = Some(i);
            }
        }
        if is_dir {
            continue;
        }
        if MAX_ZIP_FILE - size >= sz {
            size += sz;
        } else if size_err.is_none() {
            size_err = Some(format!(
                "total uncompressed size of module contents too large (max size is {MAX_ZIP_FILE} bytes)"
            ));
        }
        if name == "cue.mod/module.cue" && sz > MAX_CUE_MOD {
            add(format!(
                "cue.mod/module.cue file too large (max size is {MAX_CUE_MOD} bytes)"
            ));
        } else if name == "LICENSE" && sz > MAX_LICENSE {
            add(format!(
                "LICENSE file too large (max size is {MAX_LICENSE} bytes)"
            ));
        }
    }
    let reason = size_err
        .or_else(|| (!invalid.is_empty()).then(|| invalid.join("\n")))
        .or_else(|| {
            mod_file
                .is_none()
                .then(|| "no cue.mod/module.cue file found".to_owned())
        });
    match (reason, mod_file) {
        (None, Some(i)) => Ok(i),
        (r, _) => Err(Error::Zip {
            module: module.to_owned(),
            reason: r.unwrap_or_default(),
        }),
    }
}

/// `Unzip`: checks the zip and extracts it into `dir`, which must not exist or be empty.
/// Files are created read-only, as Go does.
pub(crate) fn unzip(dir: &Path, module: &str, zip_file: &Path) -> Result<()> {
    if std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some()) {
        return Err(Error::Zip {
            module: module.to_owned(),
            reason: format!("target directory {} exists and is not empty", dir.display()),
        });
    }
    let f = File::open(zip_file).map_err(|e| Error::io(zip_file, e))?;
    let len = f.metadata().map_err(|e| Error::io(zip_file, e))?.len();
    if len > MAX_ZIP_FILE {
        return Err(Error::Zip {
            module: module.to_owned(),
            reason: format!(
                "module zip file is too large ({len} bytes; limit is {MAX_ZIP_FILE} bytes)"
            ),
        });
    }
    let mut z = zip::ZipArchive::new(f).map_err(|e| zip_err(module, e))?;
    check_zip(module, &mut z)?;
    std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
    for i in 0..z.len() {
        let mut zf = z.by_index(i).map_err(|e| zip_err(module, e))?;
        let name = zf.name().map_err(|e| zip_err(module, e))?.into_owned();
        if name.is_empty() || name.ends_with('/') {
            continue;
        }
        let dst = dir.join(&name);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o444);
        let mut w = opts.open(&dst).map_err(|e| Error::io(&dst, e))?;
        let declared = zf.size();
        let n = std::io::copy(&mut (&mut zf).take(declared + 1), &mut w)
            .map_err(|e| Error::io(&dst, e))?;
        if n > declared {
            return Err(Error::Zip {
                module: module.to_owned(),
                reason: format!(
                    "uncompressed size of file {name} is larger than declared size ({declared} bytes)"
                ),
            });
        }
    }
    Ok(())
}

fn zip_err(module: &str, e: impl std::fmt::Display) -> Error {
    Error::Zip {
        module: module.to_owned(),
        reason: e.to_string(),
    }
}

/// `path.Clean` for relative slash paths, enough to detect unclean names.
fn clean(p: &str) -> String {
    let rooted = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." if out.last().is_some_and(|l| *l != "..") => {
                out.pop();
            }
            ".." if rooted => {}
            s => out.push(s),
        }
    }
    let s = out.join("/");
    match (rooted, s.is_empty()) {
        (true, _) => format!("/{s}"),
        (false, true) => ".".into(),
        (false, false) => s,
    }
}

fn check_collision(
    cc: &mut HashMap<String, (String, bool)>,
    p: &str,
    is_dir: bool,
) -> Result<(), String> {
    let fold = p.to_lowercase();
    if let Some((other, other_dir)) = cc.get(&fold) {
        if p != other {
            return Err(format!(
                "case-insensitive file name collision: {other:?} and {p:?}"
            ));
        }
        if is_dir != *other_dir {
            return Err(format!("entry {p:?} is both a file and a directory"));
        }
        if !is_dir {
            return Err(format!("multiple entries for file {p:?}"));
        }
    } else {
        cc.insert(fold, (p.to_owned(), is_dir));
    }
    match p.rfind('/') {
        Some(i) => check_collision(cc, &p[..i], true),
        None => Ok(()),
    }
}

/// Splits `p` at the last `cue.mod` element (case-insensitively): (prefix, rest).
fn split_cue_mod(p: &str) -> (&str, &str) {
    let mut end = p.len();
    loop {
        let s = &p[..end];
        let (dir, f) = s.rfind('/').map_or(("", s), |i| (&s[..=i], &s[i + 1..]));
        if f.eq_ignore_ascii_case("cue.mod") {
            return (&p[..dir.len()], &p[dir.len()..]);
        }
        let dir = dir.trim_end_matches('/');
        if dir.is_empty() {
            return (p, "");
        }
        end = dir.len();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]
pub(crate) mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    pub(crate) fn make_zip(files: &[(&str, &str)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, body) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn check(files: &[(&str, &str)]) -> Result<usize> {
        check_zip(
            "m",
            &mut zip::ZipArchive::new(Cursor::new(make_zip(files))).unwrap(),
        )
    }

    #[test]
    fn checks() {
        check(&[("cue.mod/module.cue", "x"), ("a/b.cue", "y")]).unwrap();
        for (files, want) in [
            (&[("a.cue", "")][..], "no cue.mod/module.cue"),
            (&[("cue.mod/module.cue", ""), ("a/../x", "")], "not clean"),
            (
                &[("cue.mod/module.cue", ""), ("A.cue", ""), ("a.cue", "")],
                "collision",
            ),
            (
                &[("cue.mod/module.cue", ""), ("x/cue.mod/module.cue", "")],
                "not in module root",
            ),
            (&[("Cue.mod/module.cue", "")], "lowercase"),
            (
                &[("cue.mod/module.cue", ""), ("cue.mod/local-module.cue", "")],
                "development-time",
            ),
        ] {
            let e = check(files).unwrap_err().to_string();
            assert!(e.contains(want), "{files:?}: {e}");
        }
        assert_eq!(split_cue_mod("a/cue.mod/b"), ("a/", "cue.mod/b"));
        assert_eq!(split_cue_mod("x/y"), ("x/y", ""));
        assert_eq!(clean("a/./b"), "a/b");
    }
}
