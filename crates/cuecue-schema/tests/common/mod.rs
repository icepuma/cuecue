//! txtar helpers shared by the differential tests.

#![allow(dead_code)]

/// A parsed archive: (file name, comment, sections).
pub(crate) type Archive = (String, String, Vec<(String, String)>);

pub(crate) fn parse_txtar(text: &str) -> (String, Vec<(String, String)>) {
    let mut comment = String::new();
    let mut sections: Vec<(String, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        let l = line.trim_end_matches('\n');
        if let Some(name) = l.strip_prefix("-- ").and_then(|r| r.strip_suffix(" --")) {
            sections.push((name.trim().to_owned(), String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
        } else {
            comment.push_str(line);
        }
    }
    (comment, sections)
}

pub(crate) fn tag<'a>(comment: &'a str, name: &str) -> Option<&'a str> {
    comment.lines().find_map(|l| {
        let rest = l.strip_prefix('#')?.strip_prefix(name)?;
        if rest.is_empty() {
            Some("")
        } else {
            rest.strip_prefix(':').map(str::trim)
        }
    })
}

/// The archives in `tests/data/<dir>`, sorted by name: (file name, comment, sections).
pub(crate) fn archives(dir: &str) -> Vec<Archive> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(dir);
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "txtar"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|p| {
            let (comment, sections) = parse_txtar(&std::fs::read_to_string(&p).unwrap());
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (name, comment, sections)
        })
        .collect()
}

pub(crate) fn section<'a>(sections: &'a [(String, String)], name: &str) -> Option<&'a str> {
    sections
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// The files of a txtar archive outside `out/`, `datatest/` and `diff/`.
pub(crate) fn fs(sections: &[(String, String)]) -> cuecue::MemFs {
    sections
        .iter()
        .filter(|(n, _)| {
            !n.starts_with("out/") && !n.starts_with("datatest/") && !n.starts_with("diff/")
        })
        .map(|(n, c)| (n.clone(), c.clone()))
        .collect()
}

/// Loads the top-level CUE files of an archive as `cue` would from its root (as file
/// arguments: Go's tests load them without a package clause).
pub(crate) fn load(
    ctx: &mut cuecue::Context,
    fs: &cuecue::MemFs,
    sections: &[(String, String)],
) -> Result<cuecue::Value, String> {
    let args: Vec<String> = sections
        .iter()
        .filter(|(n, _)| {
            std::path::Path::new(n)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("cue"))
                && !n.contains('/')
        })
        .map(|(n, _)| format!("./{n}"))
        .collect();
    let mut vs = ctx.load(fs, "", &args).map_err(|e| e.to_string())?;
    vs.pop().ok_or_else(|| "no instance".to_owned())
}

/// Loads an imported package by the path references give for it (`pkg/sub:sub`), once.
pub(crate) fn resolver<'a>(
    ctx: &'a std::cell::RefCell<cuecue::Context>,
    fs: &'a cuecue::MemFs,
) -> impl Fn(&str) -> Option<cuecue::Value> + 'a {
    let cache = std::cell::RefCell::new(std::collections::HashMap::new());
    move |pkg: &str| {
        if let Some(v) = cache.borrow().get(pkg) {
            return *v;
        }
        let v = if pkg.starts_with(':') || pkg.starts_with("main:") {
            // The main package.
            None
        } else {
            // A module-relative key (`pkg/sub:sub`) or an import path outside the module.
            let vendored = ["cue.mod/gen/", "cue.mod/pkg/", "cue.mod/usr/"]
                .iter()
                .find_map(|d| pkg.strip_prefix(d));
            let arg = if let Some(p) = vendored {
                p.to_owned()
            } else if pkg.contains('.') {
                pkg.to_owned()
            } else {
                format!("./{pkg}")
            };
            ctx.borrow_mut()
                .load(fs, "", &[arg])
                .ok()
                .and_then(|mut vs| vs.pop())
        };
        cache.borrow_mut().insert(pkg.to_owned(), v);
        v
    }
}
