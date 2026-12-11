//! `@extern(embed)` and `@embed(file=..., glob=..., type=...)`, after Go's `cue/inject/embed`.
//! The loader reads embedded files through the [`FileSystem`], so evaluation stays pure.

use cuecue_syntax::{Ast, Attribute, Field, Span};

use crate::attr::{parse_body, preamble_attrs};
use crate::filetype::{FileKind, extension};
use crate::fs::FileSystem;
use crate::instance::{Content, DataFile, EmbedPattern, EmbedValue};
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
            if path_match(&glob, "").is_err() {
                return Err(format!(
                    "invalid glob pattern {glob:?}: syntax error in pattern"
                ));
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
pub(crate) fn resolve(fs: &dyn FileSystem, dir: &str, spec: &Spec) -> Result<EmbedValue, String> {
    let in_other_module = |rel: &str| {
        rel_dirs(rel).any(|d| {
            let m = join(&join(dir, d), "cue.mod");
            fs.is_dir(&m) || fs.is_file(&m)
        })
    };
    match &spec.pattern {
        EmbedPattern::File(file) => {
            if in_other_module(file) {
                return Err(format!("cannot embed file {file:?}: in different module"));
            }
            read(fs, dir, file, spec.typ.as_deref()).map(EmbedValue::File)
        }
        EmbedPattern::Glob(glob) => {
            let matches = glob_fs(fs, dir, glob)?;
            if matches.is_empty() && !spec.allow_empty {
                return Err(format!("no matches for glob pattern {glob:?}"));
            }
            let mut out = Vec::new();
            for m in matches {
                if fs.is_dir(&join(dir, &m)) {
                    continue;
                }
                if in_other_module(&m) {
                    return Err(format!("cannot embed file {m:?}: in different module"));
                }
                let d = read(fs, dir, &m, spec.typ.as_deref())?;
                out.push((m, d));
            }
            Ok(EmbedValue::Glob(out))
        }
    }
}

/// Go's `decodeFile`: reads and checks one embedded file.
fn read(fs: &dyn FileSystem, dir: &str, file: &str, typ: Option<&str>) -> Result<DataFile, String> {
    let kind = if let Some(t) = typ {
        FileKind::from_qualifier(t).ok_or_else(|| format!("unknown file type {t:?}"))?
    } else {
        let ext = extension(file);
        FileKind::from_extension(&ext).ok_or_else(|| {
            if ext.is_empty() {
                format!("no encoding specified for file {file:?}")
            } else {
                format!("unknown file extension {ext}")
            }
        })?
    };
    let path = join(dir, file);
    if fs.is_dir(&path) {
        return Err("cannot embed directories".into());
    }
    let bytes = fs
        .read_bytes(&path)
        .map_err(|_| format!("open {file}: no such file or directory"))?;
    let content = match kind {
        FileKind::Binary => Content::Bytes(bytes),
        _ => Content::Text(
            String::from_utf8(bytes).map_err(|e| format!("failed to decode file: {e}"))?,
        ),
    };
    let d = DataFile {
        path,
        kind,
        content,
    };
    match kind {
        FileKind::Cue => return Err("encoding \"cue\" not (yet) supported".into()),
        FileKind::Jsonl => {
            return Err(
                "encoding \"jsonl\" not (yet) supported: requires support for streaming".into(),
            );
        }
        FileKind::Unsupported(e @ ("proto" | "textproto")) => {
            return Err(format!(
                "encoding {e:?} not (yet) supported: requires support for schema-guided decoding"
            ));
        }
        FileKind::Unsupported(e) => return Err(format!("encoding {e:?} not supported")),
        FileKind::Json | FileKind::Yaml | FileKind::Toml => {
            let data = d
                .decode(cuecue_encoding::FileId(0))
                .map_err(|e| e.cue_message(file))?;
            if data.documents().len() > 1 {
                return Err("streaming not implemented: found more than one value in file".into());
            }
        }
        FileKind::Text | FileKind::Binary => {}
    }
    Ok(d)
}

/// The embedded value as CUE source on one line (so that the rewritten file keeps its line
/// numbers): a glob gives a struct keyed by the matched paths.
pub(crate) fn to_cue(v: &EmbedValue) -> Result<String, String> {
    let mut out = String::new();
    match v {
        EmbedValue::File(d) => file_cue(&mut out, d)?,
        EmbedValue::Glob(ms) => {
            out.push('{');
            for (i, (m, d)) in ms.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&crate::tags::quote(m));
                out.push_str(": ");
                file_cue(&mut out, d)?;
            }
            out.push('}');
        }
    }
    Ok(out)
}

fn file_cue(out: &mut String, d: &DataFile) -> Result<(), String> {
    match &d.content {
        Content::Bytes(b) => bytes_cue(out, b),
        Content::Text(t) if d.kind == FileKind::Text => out.push_str(&crate::tags::quote(t)),
        Content::Text(_) => {
            let data = d
                .decode(cuecue_encoding::FileId(0))
                .map_err(|e| e.cue_message(&d.path))?;
            match data.documents().next() {
                Some(n) => node_cue(out, n, 0)?,
                // An empty YAML file.
                None => out.push_str("*null | _"),
            }
        }
    }
    Ok(())
}

fn bytes_cue(out: &mut String, b: &[u8]) {
    out.push('\'');
    for &c in b {
        match c {
            b'\'' | b'\\' => {
                out.push('\\');
                out.push(char::from(c));
            }
            0x20..=0x7e => out.push(char::from(c)),
            _ => {
                let _ = std::fmt::Write::write_fmt(out, format_args!("\\x{c:02x}"));
            }
        }
    }
    out.push('\'');
}

fn node_cue(
    out: &mut String,
    n: cuecue_encoding::NodeRef<'_, '_>,
    depth: u32,
) -> Result<(), String> {
    use cuecue_encoding::Kind;
    if depth > 1000 {
        return Err("embedded value nested too deeply".into());
    }
    match n.kind() {
        Kind::Null => out.push_str("null"),
        Kind::Empty => out.push_str("*null | _"),
        Kind::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Kind::Int(s) => out.push_str(s),
        Kind::Float(s) => {
            // A float written like an integer (YAML `!!float 1`) keeps its type.
            if !s.contains(['.', 'e', 'E']) && !s.starts_with(['+', '-', 'N', 'I']) {
                out.push_str("number & ");
            }
            out.push_str(s);
        }
        Kind::String(s) | Kind::DateTime(s, _) => out.push_str(&crate::tags::quote(s)),
        Kind::Bytes(b) => bytes_cue(out, b),
        Kind::List(_) => {
            out.push('[');
            for (i, it) in n.items().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                node_cue(out, it, depth + 1)?;
            }
            out.push(']');
        }
        Kind::Map(_) => {
            out.push('{');
            for (i, (k, v)) in n.entries().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&crate::tags::quote(k.as_str().unwrap_or_default()));
                out.push_str(": ");
                node_cue(out, v, depth + 1)?;
            }
            out.push('}');
        }
        _ => out.push('_'),
    }
    Ok(())
}

/// Go's `fs.Glob` relative to `dir`, then the hidden-file filter of `filterFsGlobResults`.
fn glob_fs(fs: &dyn FileSystem, dir: &str, pattern: &str) -> Result<Vec<String>, String> {
    let bad = || "failed to match glob: syntax error in pattern".to_owned();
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
                if (last && (fs.is_file(&full) || fs.is_dir(&full))) || (!last && fs.is_dir(&full))
                {
                    next.push(p);
                }
                continue;
            }
            let Ok(entries) = fs.read_dir(&join(dir, base)) else {
                continue;
            };
            for e in entries {
                if path_match(el, &e.name).map_err(|()| bad())? && (last || e.is_dir) {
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

/// Go's `path.Match`; `Err` for a malformed pattern.
pub(crate) fn path_match(pattern: &str, name: &str) -> Result<bool, ()> {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let ok = match_at(&p, &n)?;
    // Go validates the rest of the pattern even after a mismatch.
    check(&p)?;
    Ok(ok)
}

fn check(p: &[char]) -> Result<(), ()> {
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            '\\' => {
                if i + 1 >= p.len() {
                    return Err(());
                }
                i += 2;
            }
            '[' => {
                let (_, next) = class(p, i, None)?;
                i = next;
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
        assert_eq!(path_match("[a", "a"), Err(()));
        assert_eq!(path_match("a\\", "a"), Err(()));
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
        let EmbedValue::Glob(g) = resolve(&fs, "d", &spec("glob=\"*.json\"")).unwrap() else {
            panic!()
        };
        let keys: Vec<_> = g.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["a.json", "b.json"]);
        assert_eq!(
            resolve(&fs, "d", &spec("glob=\"*/*.json\"")).unwrap_err(),
            "cannot embed file \"m/x.json\": in different module"
        );
        assert_eq!(
            resolve(&fs, "d", &spec("file=\"y.yaml\"")).unwrap_err(),
            "streaming not implemented: found more than one value in file"
        );
        assert_eq!(
            resolve(&fs, "d", &spec("file=\"z.json\"")).unwrap_err(),
            "open z.json: no such file or directory"
        );
        assert_eq!(
            resolve(&fs, "d", &spec("glob=\"q*.json\"")).unwrap_err(),
            "no matches for glob pattern \"q*.json\""
        );
    }
}
