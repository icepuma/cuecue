//! `@extern(embed)` and `@embed(file=..., glob=..., type=...)`, after Go's `cue/inject/embed`.
//! The loader reads embedded files through the [`FileSystem`], so evaluation stays pure.

use std::collections::HashMap;

use cuecue_syntax::{Ast, Attribute, Field, Span};

use crate::attr::{parse_body, preamble_attrs};
use crate::config::EmbedDecoder;
use crate::error::LoadError;
use crate::filetype::{FileKind, extension};
use crate::fs::FileSystem;
use crate::instance::{Content, DataFile, EmbedPattern, EmbedValue, SchemaTags};
use crate::walk::{self, Ctx, Visitor};

/// A validated `@embed` attribute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spec {
    pub(crate) pattern: EmbedPattern,
    pub(crate) typ: Option<String>,
    pub(crate) allow_empty: bool,
}

/// An `@embed` attribute: its span, its validated arguments or the error, and the value of
/// its field (`None` for a declaration attribute, which embeds into the enclosing struct).
pub(crate) type Site = (Span, Result<Spec, String>, Option<Span>);

/// Go's `path.Clean`.
pub(crate) fn clean_path(p: &str) -> String {
    let rooted = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for s in p.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|l| *l != "..") {
                    out.pop();
                } else if !rooted {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let j = out.join("/");
    match (rooted, j.is_empty()) {
        (true, _) => format!("/{j}"),
        (false, true) => ".".into(),
        (false, false) => j,
    }
}

fn clean(s: &str) -> Result<String, String> {
    let file = clean_path(s);
    if file != s {
        return Err(format!("path not normalized, use {file:?} instead"));
    }
    if file.starts_with('/') {
        return Err("only relative files are allowed".into());
    }
    if file == ".." || file.starts_with("../") {
        return Err("cannot refer to parent directory".into());
    }
    Ok(file)
}

/// Go's `validateAttr`.
fn validate(body: &str) -> Result<Spec, String> {
    let fields = parse_body(body);
    let get = |k: &str| {
        fields
            .iter()
            .find(|f| f.key.as_deref() == Some(k))
            .map_or("", |f| f.value.as_str())
    };
    let (file, glob) = (get("file"), get("glob"));
    let typ = Some(get("type").to_owned()).filter(|t| !t.is_empty());
    let allow_empty = fields.iter().any(|f| {
        (f.key.is_none() && f.value == "allowEmptyGlob")
            || (f.key.as_deref() == Some("allowEmptyGlob") && f.value == "true")
    });
    match (file.is_empty(), glob.is_empty()) {
        (true, true) => Err("attribute must have file or glob field".into()),
        (false, false) => Err("attribute cannot have both file and glob field".into()),
        _ if allow_empty && glob.is_empty() => {
            Err("allowEmptyGlob must be specified with a glob field".into())
        }
        (false, true) => Ok(Spec {
            pattern: EmbedPattern::File(clean(file)?),
            typ,
            allow_empty,
        }),
        (true, false) => {
            let glob = clean(glob)?;
            if let Err(e) = path_match(&glob, "") {
                return Err(format!("invalid glob pattern {glob:?}: {e}"));
            }
            if typ.is_none() {
                let ext = extension(&glob);
                if ext.is_empty() || ext.contains(['*', '?', '[', '\\']) {
                    return Err("extension not fully specified; type argument required".into());
                }
            }
            Ok(Spec {
                pattern: EmbedPattern::Glob(glob),
                typ,
                allow_empty,
            })
        }
    }
}

struct Finder<'a> {
    ast: &'a Ast,
    src: &'a str,
    sites: Vec<Site>,
}

impl Finder<'_> {
    fn attr(&mut self, a: Attribute, value: Option<Span>) {
        if a.name(self.src) == "embed" {
            self.sites.push((a.span, validate(a.body(self.src)), value));
        }
    }
}

impl Visitor for Finder<'_> {
    fn field(&mut self, f: &Field, _: Ctx) {
        for &a in &self.ast[f.attrs] {
            self.attr(a, Some(self.ast[f.value].span));
        }
    }

    fn decl_attr(&mut self, a: Attribute, _: Ctx) {
        self.attr(a, None);
    }
}

/// The `@embed` attributes of a file with `@extern(embed)` (none without). `Err` for a
/// malformed `@extern`, with the attribute offset.
pub(crate) fn find(ast: &Ast, src: &str) -> Result<Vec<Site>, (String, u32)> {
    let mut kinds = Vec::new();
    for a in preamble_attrs(ast, true) {
        if a.name(src) != "extern" {
            continue;
        }
        let fields = parse_body(a.body(src));
        let k = fields.first().map_or("", |f| f.value.as_str()).to_owned();
        if k.is_empty() {
            return Err(("injection name must be non-empty".into(), a.span.start));
        }
        if kinds.contains(&k) {
            return Err((
                format!("duplicate @extern attribute for kind {k:?}"),
                a.span.start,
            ));
        }
        kinds.push(k);
    }
    let enabled = kinds.iter().any(|k| k == "embed");
    let mut f = Finder {
        ast,
        src,
        sites: Vec::new(),
    };
    // Attributes after the package clause embed into the file.
    if let Some(pkg) = ast.file.package {
        for &a in &ast[ast.file.attrs] {
            if a.span.start > pkg.span.start {
                f.attr(a, None);
            }
        }
    }
    walk::decls(ast, &ast[ast.file.decls], Ctx::default(), &mut f);
    f.sites.sort_by_key(|s| s.0.start);
    f.sites.dedup_by_key(|s| s.0.start);
    if !enabled && let Some(s) = f.sites.first() {
        return Err((
            "@embed attribute requires a file-level @extern(embed) declaration".into(),
            s.0.start,
        ));
    }
    Ok(f.sites)
}

fn join(dir: &str, name: &str) -> String {
    if dir == "." {
        name.to_owned()
    } else {
        crate::path::join(dir, name)
    }
}

/// `dir` and each ancestor of a relative path, deepest first, excluding `.`.
fn rel_dirs(p: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(p.rsplit_once('/').map(|(d, _)| d), |d| {
        d.rsplit_once('/').map(|(d, _)| d)
    })
}

/// Resolves a spec relative to `dir` (the embedding file's directory in `fs`).
pub(crate) fn resolve(
    fs: &dyn FileSystem,
    dir: &str,
    spec: &Spec,
    decoder: Option<&EmbedDecoder>,
) -> Result<EmbedValue, LoadError> {
    resolve_with(fs, dir, spec, |file| {
        read(fs, dir, file, spec.typ.as_deref(), decoder)
    })
}

/// A file can match multiple attributes or be inherited by several packages.
/// Cache the original text, independent of the encoding on the attribute.
#[derive(Default)]
pub(crate) struct SourceCache(HashMap<String, Result<String, LoadError>>);

impl SourceCache {
    pub(crate) fn resolve(
        &mut self,
        fs: &dyn FileSystem,
        root: &str,
        dir: &str,
        spec: &Spec,
    ) -> Result<EmbedValue, LoadError> {
        resolve_with(fs, dir, spec, |file| {
            let kind = file_kind(file, spec.typ.as_deref()).map_err(LoadError::new)?;
            let local = join(dir, file);
            let path = join(root, &local);
            let content = if matches!(kind, FileKind::Json | FileKind::Yaml) {
                let text = self.0.entry(path.clone()).or_insert_with(|| {
                    fs.read_file(&local)
                        .map_err(|e| LoadError::new(format!("open {file}: {e}")))
                });
                Content::Text(text.clone()?)
            } else {
                if matches!(spec.pattern, EmbedPattern::File(_)) && fs.is_dir(&local) {
                    return Err(LoadError::new("cannot embed directories"));
                }
                fs.stat(&local)
                    .map_err(|e| LoadError::new(format!("open {file}: {e}")))?;
                Content::Unread
            };
            Ok(DataFile {
                path,
                kind,
                content,
                protobuf: false,
                interpretation: None,
                tags: SchemaTags::default(),
            })
        })
    }
}

fn resolve_with(
    fs: &dyn FileSystem,
    dir: &str,
    spec: &Spec,
    mut read_file: impl FnMut(&str) -> Result<DataFile, LoadError>,
) -> Result<EmbedValue, LoadError> {
    let in_other_module = |rel: &str| {
        rel_dirs(rel).any(|d| {
            let m = join(&join(dir, d), "cue.mod");
            fs.is_dir(&m) || fs.is_file(&m)
        })
    };
    match &spec.pattern {
        EmbedPattern::File(file) => {
            if in_other_module(file) {
                return Err(LoadError::new(format!(
                    "cannot embed file {file:?}: in different module"
                )));
            }
            read_file(file).map(EmbedValue::File)
        }
        EmbedPattern::Glob(glob) => {
            let matches = glob_fs(fs, dir, glob).map_err(LoadError::new)?;
            if matches.is_empty() && !spec.allow_empty {
                return Err(LoadError::new(format!(
                    "no matches for glob pattern {glob:?}"
                )));
            }
            let mut out = Vec::new();
            for m in matches {
                if fs.is_dir(&join(dir, &m)) {
                    continue;
                }
                if in_other_module(&m) {
                    return Err(LoadError::new(format!(
                        "cannot embed file {m:?}: in different module"
                    )));
                }
                let d = read_file(&m)?;
                out.push((m, d));
            }
            Ok(EmbedValue::Glob(out))
        }
    }
}

/// Go's `decodeFile`: reads and checks one embedded file.
fn read(
    fs: &dyn FileSystem,
    dir: &str,
    file: &str,
    typ: Option<&str>,
    decoder: Option<&EmbedDecoder>,
) -> Result<DataFile, LoadError> {
    let path = join(dir, file);
    if let (Some(t), Some(dec)) = (typ, decoder)
        && FileKind::from_qualifier(t).is_none()
    {
        if fs.is_dir(&path) {
            return Err(LoadError::new("cannot embed directories"));
        }
        let bytes = fs
            .read_bytes(&path)
            .map_err(|_| LoadError::new(format!("open {file}: no such file or directory")))?;
        return Ok(DataFile {
            path,
            kind: FileKind::Cue,
            content: Content::Text((dec.0)(t, &bytes, file)?),
            protobuf: false,
            interpretation: None,
            tags: SchemaTags::default(),
        });
    }
    read_known(fs, &path, file, typ).map_err(LoadError::new)
}

fn file_kind(file: &str, typ: Option<&str>) -> Result<FileKind, String> {
    if let Some(t) = typ {
        FileKind::from_qualifier(t).ok_or_else(|| format!("unknown file type {t:?}"))
    } else {
        let ext = extension(file);
        FileKind::from_extension(&ext).ok_or_else(|| {
            if ext.is_empty() {
                format!("no encoding specified for file {file:?}")
            } else {
                format!("unknown file extension {ext}")
            }
        })
    }
}

fn read_known(
    fs: &dyn FileSystem,
    path: &str,
    file: &str,
    typ: Option<&str>,
) -> Result<DataFile, String> {
    let kind = file_kind(file, typ)?;
    if fs.is_dir(path) {
        return Err("cannot embed directories".into());
    }
    let bytes = fs
        .read_bytes(path)
        .map_err(|_| format!("open {file}: no such file or directory"))?;
    let content = match kind {
        FileKind::Binary => Content::Bytes(bytes),
        _ => Content::Text(
            String::from_utf8(bytes).map_err(|e| format!("failed to decode file: {e}"))?,
        ),
    };
    let d = DataFile {
        path: path.to_owned(),
        kind,
        content,
        protobuf: false,
        interpretation: None,
        tags: SchemaTags::default(),
    };
    match kind {
        FileKind::Cue => return Err("encoding \"cue\" not (yet) supported".into()),
        FileKind::Unsupported("proto") | FileKind::Textproto => {
            return Err(format!(
                "encoding {:?} not (yet) supported: requires support for schema-guided decoding",
                kind.encoding()
            ));
        }
        FileKind::Unsupported("xml") => {
            return Err("xml requires a variant, such as: xml+koala".into());
        }
        FileKind::Unsupported(e) => return Err(format!("encoding {e:?} not supported")),
        FileKind::Json
        | FileKind::Jsonl
        | FileKind::Yaml
        | FileKind::Toml
        | FileKind::Ini(_)
        | FileKind::XmlKoala => {
            let data = d
                .decode(cuecue_encoding::FileId(0))
                .map_err(|e| e.cue_message(file))?;
            if data.documents().len() > 1 {
                return Err("streaming not implemented: found more than one value in file".into());
            }
            // Go checks the encoding after decoding the first value.
            if kind == FileKind::Jsonl {
                return Err(
                    "encoding \"jsonl\" not (yet) supported: requires support for streaming".into(),
                );
            }
        }
        FileKind::Text | FileKind::Binary => {}
    }
    Ok(d)
}

/// Go's `fs.Glob` relative to `dir`, then the hidden-file filter of `filterFsGlobResults`.
fn glob_fs(fs: &dyn FileSystem, dir: &str, pattern: &str) -> Result<Vec<String>, String> {
    let bad = |e: &str| format!("failed to match glob: {e}");
    let mut cur: Vec<String> = vec![String::new()];
    let elems: Vec<&str> = pattern.split('/').collect();
    for (i, el) in elems.iter().enumerate() {
        let last = i + 1 == elems.len();
        let mut next = Vec::new();
        for base in &cur {
            let meta = el.contains(['*', '?', '[', '\\']);
            if !meta {
                let p = join(base, el);
                let full = join(dir, &p);
                if (last && fs.stat(&full).is_ok()) || fs.is_dir(&full) {
                    next.push(p);
                }
                continue;
            }
            let Ok(entries) = fs.read_dir(&join(dir, base)) else {
                continue;
            };
            for e in entries {
                if path_match(el, &e.name).map_err(bad)? && (last || e.is_dir) {
                    next.push(join(base, &e.name));
                }
            }
        }
        cur = next;
    }
    let pat: Vec<&str> = pattern.split('/').collect();
    cur.retain(|m| {
        m.split('/')
            .enumerate()
            .all(|(i, el)| !el.starts_with('.') || pat.get(i).is_some_and(|p| p.starts_with('.')))
    });
    Ok(cur)
}

/// Go's `ErrBadPattern`.
const BAD_PATTERN: &str = "syntax error in pattern";

/// CUE's `pkg/path.Match` (Unix), which embedding uses: `Err` with Go's message for a
/// malformed pattern or one with `**`.
pub(crate) fn path_match(pattern: &str, name: &str) -> Result<bool, &'static str> {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    // Go reports the first error in the pattern whether or not the name matches.
    check(&p)?;
    match_at(&p, &n).map_err(|()| BAD_PATTERN)
}

fn check(p: &[char]) -> Result<(), &'static str> {
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            '\\' => {
                if i + 1 >= p.len() {
                    return Err(BAD_PATTERN);
                }
                i += 2;
            }
            '[' => {
                let (_, next) = class(p, i, None).map_err(|()| BAD_PATTERN)?;
                i = next;
            }
            // `scanChunk`: `**` is reserved for future use.
            '*' if p.get(i + 1) == Some(&'*') => {
                return Err("'**' is not supported in patterns as of yet");
            }
            _ => i += 1,
        }
    }
    Ok(())
}

/// Parses the class at `p[i] == '['`; with `c`, whether it matches. Returns the index after.
fn class(p: &[char], mut i: usize, c: Option<char>) -> Result<(bool, usize), ()> {
    i += 1;
    let negate = p.get(i) == Some(&'^');
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        match p.get(i) {
            None => return Err(()),
            Some(']') if !first => return Ok((matched != negate, i + 1)),
            _ => {}
        }
        first = false;
        let lo = esc(p, &mut i)?;
        let mut hi = lo;
        if p.get(i) == Some(&'-') {
            i += 1;
            hi = esc(p, &mut i)?;
        }
        if let Some(c) = c
            && lo <= c
            && c <= hi
        {
            matched = true;
        }
    }
}

fn esc(p: &[char], i: &mut usize) -> Result<char, ()> {
    let c = *p.get(*i).ok_or(())?;
    if c == '-' || c == ']' {
        return Err(());
    }
    if c == '\\' {
        *i += 1;
    }
    let c = *p.get(*i).ok_or(())?;
    *i += 1;
    Ok(c)
}

#[allow(clippy::many_single_char_names)]
fn match_at(p: &[char], n: &[char]) -> Result<bool, ()> {
    let Some(&c) = p.first() else {
        return Ok(n.is_empty());
    };
    match c {
        '*' => {
            for k in 0..=n.len() {
                if n[..k].contains(&'/') {
                    break;
                }
                if match_at(&p[1..], &n[k..])? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        '?' => Ok(n.first().is_some_and(|&x| x != '/') && match_at(&p[1..], &n[1..])?),
        '[' => {
            let Some(&x) = n.first() else {
                class(p, 0, None)?;
                return Ok(false);
            };
            let (m, next) = class(p, 0, Some(x))?;
            Ok(m && x != '/' && match_at(&p[next..], &n[1..])?)
        }
        '\\' => {
            let e = *p.get(1).ok_or(())?;
            Ok(n.first() == Some(&e) && match_at(&p[2..], &n[1..])?)
        }
        c => Ok(n.first() == Some(&c) && match_at(&p[1..], &n[1..])?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::MemFs;

    #[test]
    fn matching() {
        assert_eq!(path_match("*.json", "a.json"), Ok(true));
        assert_eq!(path_match("*.json", "a/b.json"), Ok(false));
        assert_eq!(path_match("[a-c]?.y*ml", "b1.yaml"), Ok(true));
        assert_eq!(path_match("[^a]x", "ax"), Ok(false));
        assert_eq!(path_match("[a", "a"), Err(BAD_PATTERN));
        assert_eq!(path_match("a\\", "a"), Err(BAD_PATTERN));
        assert_eq!(
            path_match("**/*.json", "a/b.json"),
            Err("'**' is not supported in patterns as of yet")
        );
        assert_eq!(path_match("[**]", "*"), Ok(true));
        assert_eq!(clean_path("a/./b/../c//"), "a/c");
        assert_eq!(clean_path("../x"), "../x");
    }

    #[test]
    fn specs() {
        assert_eq!(
            validate("file=\"a.json\", glob=\"*.json\"").unwrap_err(),
            "attribute cannot have both file and glob field"
        );
        assert_eq!(
            validate("glob=\"x/*\"").unwrap_err(),
            "extension not fully specified; type argument required"
        );
        assert_eq!(
            validate("file=\"./a.json\"").unwrap_err(),
            "path not normalized, use \"a.json\" instead"
        );
        assert_eq!(
            validate("file=\"../a.json\"").unwrap_err(),
            "cannot refer to parent directory"
        );
        assert!(
            validate("glob=\"*.json\", allowEmptyGlob")
                .unwrap()
                .allow_empty
        );
    }

    #[test]
    fn resolves() {
        let fs: MemFs = [
            ("d/a.json", "{\"a\": 1}"),
            ("d/b.json", "[1]"),
            ("d/.h.json", "{}"),
            ("d/s/c.json", "2"),
            ("d/m/cue.mod/module.cue", ""),
            ("d/m/x.json", "3"),
            ("d/y.yaml", "a: 1\n---\nb: 2\n"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .collect();
        let spec = |p| validate(p).unwrap();
        let EmbedValue::Glob(g) = resolve(&fs, "d", &spec("glob=\"*.json\""), None).unwrap() else {
            panic!()
        };
        let keys: Vec<_> = g.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["a.json", "b.json"]);
        assert_eq!(
            resolve(&fs, "d", &spec("glob=\"*/*.json\""), None)
                .unwrap_err()
                .0,
            "cannot embed file \"m/x.json\": in different module"
        );
        assert_eq!(
            resolve(&fs, "d", &spec("file=\"y.yaml\""), None)
                .unwrap_err()
                .0,
            "streaming not implemented: found more than one value in file"
        );
        assert_eq!(
            resolve(&fs, "d", &spec("file=\"z.json\""), None)
                .unwrap_err()
                .0,
            "open z.json: no such file or directory"
        );
        assert_eq!(
            resolve(&fs, "d", &spec("glob=\"q*.json\""), None)
                .unwrap_err()
                .0,
            "no matches for glob pattern \"q*.json\""
        );
    }
}
