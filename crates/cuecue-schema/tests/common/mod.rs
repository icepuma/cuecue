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
