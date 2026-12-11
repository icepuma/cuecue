//! The filesystem abstraction. Paths are `/`-separated and relative to the filesystem root;
//! `""` is the root itself.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

/// A directory entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
}

/// Read-only file access for the loader.
pub trait FileSystem {
    fn read_file(&self, path: &str) -> io::Result<String>;
    /// The entries of a directory, sorted by name.
    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>>;

    fn is_dir(&self, path: &str) -> bool {
        self.read_dir(path).is_ok()
    }

    fn is_file(&self, path: &str) -> bool {
        self.read_file(path).is_ok()
    }
}

/// An in-memory filesystem.
#[derive(Clone, Debug, Default)]
pub struct MemFs {
    files: BTreeMap<String, String>,
}

impl MemFs {
    pub fn new() -> MemFs {
        MemFs::default()
    }

    pub fn insert(&mut self, path: impl Into<String>, content: impl Into<String>) {
        self.files.insert(path.into(), content.into());
    }
}

impl FromIterator<(String, String)> for MemFs {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(iter: I) -> Self {
        MemFs {
            files: iter.into_iter().collect(),
        }
    }
}

fn not_found(path: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{path}: no such file or directory"),
    )
}

impl FileSystem for MemFs {
    fn read_file(&self, path: &str) -> io::Result<String> {
        self.files.get(path).cloned().ok_or_else(|| not_found(path))
    }

    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{path}/")
        };
        let mut out: Vec<DirEntry> = Vec::new();
        for k in self.files.keys() {
            let Some(rest) = k.strip_prefix(&prefix) else {
                continue;
            };
            let (name, is_dir) = match rest.split_once('/') {
                Some((d, _)) => (d, true),
                None => (rest, false),
            };
            if out.last().is_none_or(|e| e.name != name) {
                out.push(DirEntry {
                    name: name.to_owned(),
                    is_dir,
                });
            }
        }
        if out.is_empty() && !path.is_empty() {
            return Err(not_found(path));
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.dedup_by(|a, b| a.name == b.name);
        Ok(out)
    }
}

/// The real filesystem below a root directory.
#[derive(Clone, Debug)]
pub struct OsFs {
    root: PathBuf,
}

impl OsFs {
    pub fn new(root: impl Into<PathBuf>) -> OsFs {
        OsFs { root: root.into() }
    }

    fn path(&self, p: &str) -> PathBuf {
        if p.is_empty() {
            self.root.clone()
        } else {
            self.root.join(p)
        }
    }
}

impl FileSystem for OsFs {
    fn read_file(&self, path: &str) -> io::Result<String> {
        std::fs::read_to_string(self.path(path))
    }

    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(self.path(path))? {
            let e = e?;
            out.push(DirEntry {
                name: e.file_name().to_string_lossy().into_owned(),
                is_dir: e.file_type()?.is_dir(),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_dirs() {
        let fs: MemFs = [("a.cue", "x"), ("d/b.cue", "y"), ("d/e/c.cue", "z")]
            .into_iter()
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect();
        let names = |p| {
            fs.read_dir(p).map(|v| {
                v.into_iter()
                    .map(|e| (e.name, e.is_dir))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            names("").ok(),
            Some(vec![("a.cue".into(), false), ("d".into(), true)])
        );
        assert_eq!(
            names("d").ok(),
            Some(vec![("b.cue".into(), false), ("e".into(), true)])
        );
        assert!(fs.read_dir("x").is_err());
        assert!(fs.is_file("d/b.cue"));
    }
}
