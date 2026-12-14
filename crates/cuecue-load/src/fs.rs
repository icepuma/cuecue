//! The filesystem abstraction. Paths are `/`-separated and relative to the filesystem root;
//! `""` is the root itself.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

/// A directory entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    /// A directory, following a symbolic link.
    pub is_dir: bool,
    /// A symbolic link: `./...` patterns do not descend into it (Go's `fs.WalkDir`).
    pub symlink: bool,
}

/// Read-only file access for the loader.
pub trait FileSystem {
    /// Name of the file in diagnostics that use a full path.
    fn display_path(&self, path: &str) -> String {
        path.to_owned()
    }

    /// Check that a named input exists without decoding its contents.
    fn stat(&self, path: &str) -> io::Result<()> {
        self.read_bytes(path).map(drop)
    }

    fn read_file(&self, path: &str) -> io::Result<String>;

    /// The raw bytes of a file (for `@embed(type=binary)`). Defaults to [`FileSystem::read_file`].
    fn read_bytes(&self, path: &str) -> io::Result<Vec<u8>> {
        self.read_file(path).map(String::into_bytes)
    }

    /// The entries of a directory, sorted by name.
    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>>;

    fn is_dir(&self, path: &str) -> bool {
        self.read_dir(path).is_ok()
    }

    fn is_file(&self, path: &str) -> bool {
        self.read_bytes(path).is_ok()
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
    fn stat(&self, path: &str) -> io::Result<()> {
        self.files
            .contains_key(path)
            .then_some(())
            .ok_or_else(|| not_found(path))
    }

    fn read_file(&self, path: &str) -> io::Result<String> {
        self.files.get(path).cloned().ok_or_else(|| not_found(path))
    }

    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        list_dir(&self.files, path)
    }
}

/// The entries of `path` in a map of file paths to contents.
fn list_dir(files: &BTreeMap<String, String>, path: &str) -> io::Result<Vec<DirEntry>> {
    let prefix = if path.is_empty() {
        String::new()
    } else {
        format!("{path}/")
    };
    let mut out: Vec<DirEntry> = Vec::new();
    for k in files.keys() {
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
                symlink: false,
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
    fn display_path(&self, path: &str) -> String {
        self.path(path).display().to_string()
    }

    fn stat(&self, path: &str) -> io::Result<()> {
        std::fs::metadata(self.path(path)).map(drop)
    }

    fn read_file(&self, path: &str) -> io::Result<String> {
        std::fs::read_to_string(self.path(path))
    }

    fn read_bytes(&self, path: &str) -> io::Result<Vec<u8>> {
        std::fs::read(self.path(path))
    }

    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(self.path(path))? {
            let e = e?;
            let mut ty = e.file_type()?;
            let symlink = ty.is_symlink();
            if symlink {
                // Follow links like `os.Stat`; skip broken ones.
                let Ok(m) = std::fs::metadata(e.path()) else {
                    continue;
                };
                ty = m.file_type();
            }
            out.push(DirEntry {
                name: e.file_name().to_string_lossy().into_owned(),
                is_dir: ty.is_dir(),
                symlink,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
}

/// A filesystem with in-memory files laid over another one (`LoadConfig::overlay`).
pub(crate) type Overlay<'a> = LayeredFs<&'a dyn FileSystem>;

pub(crate) struct LayeredFs<F> {
    pub(crate) base: F,
    pub(crate) files: BTreeMap<String, String>,
}

impl<F: std::ops::Deref> FileSystem for LayeredFs<F>
where
    F::Target: FileSystem,
{
    fn display_path(&self, path: &str) -> String {
        self.base.display_path(path)
    }

    fn stat(&self, path: &str) -> io::Result<()> {
        if self.files.contains_key(path) {
            Ok(())
        } else {
            self.base.stat(path)
        }
    }

    fn read_file(&self, path: &str) -> io::Result<String> {
        match self.files.get(path) {
            Some(s) => Ok(s.clone()),
            None => self.base.read_file(path),
        }
    }

    fn read_bytes(&self, path: &str) -> io::Result<Vec<u8>> {
        match self.files.get(path) {
            Some(s) => Ok(s.clone().into_bytes()),
            None => self.base.read_bytes(path),
        }
    }

    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        let base = self.base.read_dir(path);
        if self.files.is_empty() {
            return base;
        }
        let over = list_dir(&self.files, path);
        match (base, over) {
            (Err(e), Err(_)) => Err(e),
            (Ok(v), Err(_)) | (Err(_), Ok(v)) => Ok(v),
            (Ok(mut a), Ok(b)) => {
                a.extend(b);
                a.sort_by(|x, y| x.name.cmp(&y.name).then(y.is_dir.cmp(&x.is_dir)));
                a.dedup_by(|x, y| x.name == y.name);
                Ok(a)
            }
        }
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
