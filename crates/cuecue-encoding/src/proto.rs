//! Protocol Buffers definitions as CUE: a port of CUE's `encoding/protobuf` (`cue import
//! proto`, and `.proto` files read as CUE).
//!
//! [`Extractor`] converts `.proto` files, and the files they import, to CUE source text, one
//! file per `.proto` file, laid out as `cue` prints them before alignment: run the text through
//! the CUE formatter to get `cue`'s output. `parser.rs` reads the subset of the proto language
//! the conversion uses; `convert.rs` writes the CUE.
//!
//! Gaps: services, extensions and groups are skipped (as in Go); the textproto and JSON
//! interpretations (`pb:`) are not here.

mod convert;
mod parser;

use std::collections::{BTreeSet, HashMap};

/// Go's `protobuf.Config`.
#[derive(Clone, Debug, Default)]
pub struct Config {
    /// The module root; empty: the current directory.
    pub root: String,
    /// The module path, if any.
    pub module: String,
    /// The import search paths (`-I`).
    pub paths: Vec<String>,
    /// The package name of every generated file (`-p`).
    pub pkg_name: String,
    /// `int` (default for `cue import`), or `json` (`--proto_enum=json`).
    pub enum_mode: String,
}

/// A generated CUE file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenFile {
    /// Where `cue import proto` writes it: `<name>_proto_gen.cue` next to the `.proto` file
    /// inside the module, else under `cue.mod/gen/<import path>`.
    pub filename: String,
    /// The qualified import path of its package.
    pub import_path: String,
    /// Unformatted CUE source.
    pub source: String,
}

/// What a name refers to: CUE expression text and the import it needs.
#[derive(Clone, Debug)]
struct Mapping {
    text: String,
    import: Option<String>,
}

/// A converted `.proto` file (Go's `protoConverter` once done).
#[derive(Debug, Default)]
struct Conv {
    filename: String,
    proto_pkg: String,
    short_pkg_name: String,
    cue_pkg_path: String,
    symbols: BTreeSet<String>,
    source: String,
}

impl Conv {
    fn import_path(&mut self) -> String {
        if self.cue_pkg_path.is_empty() && !self.proto_pkg.is_empty() {
            self.cue_pkg_path = format!("googleapis.com/{}", self.proto_pkg.replace('.', "/"));
        }
        self.cue_pkg_path.clone()
    }

    fn qualified_import_path(&mut self) -> String {
        let s = self.import_path();
        let short = &self.short_pkg_name;
        if !short.is_empty() && short != base(&s) {
            return format!("{s}:{short}");
        }
        s
    }

    fn short_name(&mut self, pkg_name: &str) -> String {
        if !pkg_name.is_empty() {
            return pkg_name.to_owned();
        }
        if self.short_pkg_name.is_empty() && !self.proto_pkg.is_empty() {
            self.short_pkg_name = self.proto_pkg.rsplit('.').next().unwrap_or("").to_owned();
        }
        self.short_pkg_name.clone()
    }
}

/// Go's `protobuf.Extractor`: converts `.proto` files and their imports, reading files with
/// `read` (a path relative to the current directory or absolute; `None`: no such file).
pub struct Extractor<'r> {
    cfg: Config,
    read: &'r mut dyn FnMut(&str) -> Option<String>,
    convs: Vec<Conv>,
    cache: HashMap<String, Result<usize, String>>,
    order: Vec<String>,
}

impl std::fmt::Debug for Extractor<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Extractor")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

impl<'r> Extractor<'r> {
    pub fn new(cfg: Config, read: &'r mut dyn FnMut(&str) -> Option<String>) -> Self {
        Extractor {
            cfg,
            read,
            convs: Vec::new(),
            cache: HashMap::new(),
            order: Vec::new(),
        }
    }

    /// Converts `filename` (and what it imports), a path relative to the current directory,
    /// which `files` takes to be the root; the error is `cue`'s message.
    pub fn add_file(&mut self, filename: &str) -> Result<(), String> {
        self.parse(filename).map(|_| ())
    }

    fn parse(&mut self, filename: &str) -> Result<usize, String> {
        if let Some(r) = self.cache.get(filename) {
            return r.clone();
        }
        let r = match (self.read)(filename) {
            Some(src) => convert::convert(self, filename, &src),
            None => Err(format!("open {filename}: no such file or directory")),
        };
        self.cache.insert(filename.to_owned(), r.clone());
        self.order.push(filename.to_owned());
        r
    }

    /// The source of the single file `filename` (Go's `protobuf.Extract`, for reading a
    /// `.proto` file as CUE).
    pub fn extract(mut self, filename: &str) -> Result<String, String> {
        let i = self.parse(filename)?;
        Ok(std::mem::take(&mut self.convs[i].source))
    }

    /// The generated files, sorted by import path and file name (Go's `Extractor.Files`).
    pub fn files(mut self) -> Result<Vec<GenFile>, String> {
        let root = if self.cfg.root.is_empty() {
            ".".to_owned()
        } else {
            self.cfg.root.clone()
        };
        let module = self.cfg.module.split('@').next().unwrap_or("").to_owned();
        let mut out = Vec::new();
        for name in std::mem::take(&mut self.order) {
            let i = self.cache[&name].clone()?;
            let c = &mut self.convs[i];
            let import_path = c.qualified_import_path();
            if import_path.is_empty() {
                return Err(format!(
                    "no package clause for proto package {:?} in file {}",
                    c.filename, c.filename
                ));
            }
            let path = c.import_path();
            let file = if c.filename.starts_with('/') {
                c.filename.clone()
            } else {
                join(&root, &c.filename)
            };
            let in_place = file.starts_with(&clean(&root)) && path.starts_with(&module);
            let dir = if in_place {
                dir_of(&c.filename)
            } else {
                join(&join(&root, "cue.mod/gen"), &path)
            };
            let stem = base(&c.filename).trim_end_matches(".proto");
            out.push(GenFile {
                filename: join(&dir, &format!("{stem}_proto_gen.cue")),
                import_path,
                source: std::mem::take(&mut c.source),
            });
        }
        out.sort_by(|a, b| (&a.import_path, &a.filename).cmp(&(&b.import_path, &b.filename)));
        Ok(out)
    }
}

fn base(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn dir_of(p: &str) -> String {
    match p.rfind('/') {
        Some(0) => "/".to_owned(),
        Some(i) => clean(&p[..i]),
        None => ".".to_owned(),
    }
}

/// Go's `filepath.Join`.
fn join(a: &str, b: &str) -> String {
    if a.is_empty() {
        return clean(b);
    }
    clean(&format!("{a}/{b}"))
}

/// Go's `filepath.Clean`.
fn clean(p: &str) -> String {
    let abs = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for s in p.split('/') {
        match s {
            "" | "." => {}
            ".." if out.last().is_some_and(|l| *l != "..") => {
                out.pop();
            }
            ".." if abs => {}
            s => out.push(s),
        }
    }
    let s = out.join("/");
    match (abs, s.is_empty()) {
        (true, _) => format!("/{s}"),
        (false, true) => ".".to_owned(),
        (false, false) => s,
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, Extractor, clean};

    #[test]
    fn paths() {
        assert_eq!(clean("a/../../b/./c/"), "../b/c");
        assert_eq!(clean("/x/../.."), "/");
    }

    #[test]
    fn converts() {
        let src = "syntax = \"proto3\";\npackage a.b;\n// M doc\nmessage M {\n  \
                   int32 f_x = 1;\n  repeated M ms = 2;\n}\n";
        let mut read = |p: &str| (p == "x.proto").then(|| src.to_owned());
        let e = Extractor::new(Config::default(), &mut read);
        let out = e.extract("x.proto").unwrap();
        assert_eq!(
            out,
            "package b\n\n// M doc\n#M: {\n\tfX?: int32 @protobuf(1,int32,name=f_x)\n\t\
             ms?: [...#M] @protobuf(2,M)\n}\n"
        );
    }
}
