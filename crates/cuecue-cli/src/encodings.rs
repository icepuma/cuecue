//! The file types of `cuecue-encoding` beyond JSON, YAML and TOML: `xml+koala` input, `ini`
//! (with its `flavor=` tag) input and output, `binary`, and `cue import proto`.

use std::fmt::Write as _;

use cuecue_encoding::ini;

use crate::input::DataFmt;
use crate::output::Format;
use crate::{Fail, Result};

/// The `flavor=` tag among `tags`, checked as `cue` checks it.
fn flavor<'t>(tags: impl Iterator<Item = &'t str>) -> Result<Option<&'static str>> {
    let mut found: Option<&'static str> = None;
    for t in tags {
        let Some(v) = t.strip_prefix("flavor=") else {
            continue;
        };
        let Some(&f) = ini::FLAVORS.iter().find(|&&f| f == v) else {
            return Err(Fail::new(format!(
                "invalid value \"{v}\" for tag \"flavor\"; must be one of: {}",
                ini::FLAVORS.join(", ")
            )));
        };
        if let Some(prev) = found
            && prev != f
        {
            return Err(Fail::new(format!(
                "conflicting values for tag \"flavor\": \"{prev}\" and \"{f}\""
            )));
        }
        found = Some(f);
    }
    Ok(found)
}

/// The input format a qualifier (`xml+koala`, `ini+flavor=git`, `flavor=git`) or extension
/// selects, if it is one of these.
pub(crate) fn input_format(qual: Option<&str>, ext: Option<&str>) -> Result<Option<DataFmt>> {
    let tags: Vec<&str> = qual.map_or_else(Vec::new, |q| q.split('+').collect());
    let has = |t: &str| tags.contains(&t);
    if has("koala") {
        return Ok(Some(DataFmt::Koala));
    }
    if has("xml") || (qual.is_none() && ext == Some("xml")) {
        return Err(Fail::new("xml requires a variant, such as: xml+koala"));
    }
    let fl = flavor(tags.iter().copied())?;
    if has("ini") || (ext == Some("ini") && (qual.is_none() || fl.is_some())) {
        return Ok(Some(DataFmt::Ini(fl.unwrap_or_default())));
    }
    Ok(None)
}

/// The output format of `--out` or an `-o` qualifier, if it is one of these.
pub(crate) fn output_format(s: &str) -> Result<Option<Format>> {
    let mut tags = s.split('+');
    match tags.next() {
        Some("xml" | "koala") => Err(Fail::new("unsupported encoding \"xml\"")),
        Some("ini") => Ok(Some(Format::Ini(flavor(tags)?.unwrap_or_default()))),
        _ => Ok(None),
    }
}

/// `--out ini`: the value written in the flavor, or the error `cue` reports, with the
/// position `pos` gives for the offending path.
pub(crate) fn encode_ini(
    root: cuecue_encoding::NodeRef<'_, '_>,
    flavor: &str,
    pos: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<String> {
    let cfg = ini::Config::flavor(flavor).unwrap_or_default();
    ini::encode(root, &cfg).map_err(|e| {
        let mut m = format!("{}:", e.message);
        if let Some(p) = pos(&e.path) {
            m.push_str("\n    ");
            m.push_str(&p);
        }
        Fail::new(m)
    })
}

/// `cue import binary [--ext e]... <files or dirs>`: each file becomes a bytes literal in
/// `<name>.cue` next to it (`-o -`: on stdout).
pub(crate) fn import_binary(a: &crate::EvalArgs, args: &[String]) -> Result<()> {
    let exts: Vec<&str> = a.ext.iter().map(|e| e.trim_start_matches('.')).collect();
    let mut files = Vec::new();
    for arg in args {
        let p = std::path::Path::new(arg);
        if !p.is_dir() {
            files.push(arg.clone());
            continue;
        }
        let mut found: Vec<String> = std::fs::read_dir(p)
            .map_err(|e| Fail::new(e.to_string()))?
            .flatten()
            .filter(|e| e.path().is_file())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let ext = name.rsplit_once('.').map(|(_, x)| x)?;
                exts.contains(&ext)
                    .then(|| e.path().to_string_lossy().into_owned())
            })
            .collect();
        found.sort();
        files.extend(found);
    }
    let mut stdout = String::new();
    for f in files {
        let data = std::fs::read(&f).map_err(|e| Fail::new(format!("open {f}: {e}")))?;
        let text = format!("{}\n", bytes_literal(&data));
        match a.outfile.as_deref() {
            Some("-") => stdout.push_str(&text),
            Some(o) => std::fs::write(o, text).map_err(|e| Fail::new(e.to_string()))?,
            None => {
                let stem = f.rsplit_once('.').map_or(f.as_str(), |(s, _)| s);
                let out = format!("{stem}.cue");
                if !crate::EvalArgs::on(a.force) && std::path::Path::new(&out).exists() {
                    eprintln!("Skipping file \"{out}\": already exists.\nUse -f to override.");
                    continue;
                }
                std::fs::write(&out, text)
                    .map_err(|e| Fail::new(format!("error writing \"{out}\": {e}")))?;
            }
        }
    }
    crate::output::stdout(&stdout)
}

/// The `.proto` files `args` name: files, directories, and `dir/...` trees (skipping
/// `cue.mod` and hidden directories).
fn proto_files(args: &[String]) -> Vec<String> {
    fn walk(dir: &std::path::Path, rec: bool, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut found = Vec::new();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            if p.is_dir() {
                if rec && !name.starts_with(['.', '_']) && name != "cue.mod" {
                    walk(&p, rec, &mut found);
                }
            } else if name.ends_with(".proto") {
                found.push(p.to_string_lossy().into_owned());
            }
        }
        found.sort();
        out.extend(found);
    }
    let mut out = Vec::new();
    for a in args {
        if let Some(dir) = a.strip_suffix("...") {
            let dir = dir.trim_end_matches('/');
            walk(
                std::path::Path::new(if dir.is_empty() { "." } else { dir }),
                true,
                &mut out,
            );
        } else if std::path::Path::new(a).is_dir() {
            walk(std::path::Path::new(a), false, &mut out);
        } else {
            out.push(a.clone());
        }
    }
    out.iter()
        .map(|p| p.strip_prefix("./").unwrap_or(p).to_owned())
        .collect()
}

/// The module root and path above the current directory, if any.
fn module() -> Option<(std::path::PathBuf, String)> {
    let cwd = std::env::current_dir().ok()?;
    let root = cwd
        .ancestors()
        .find(|d| d.join("cue.mod/module.cue").is_file())?
        .to_path_buf();
    let src = std::fs::read_to_string(root.join("cue.mod/module.cue")).ok()?;
    let path = src
        .lines()
        .find_map(|l| l.trim().strip_prefix("module:"))
        .map_or_else(String::new, |m| m.trim().trim_matches('"').to_owned());
    Some((root, path))
}

/// `cue import proto [-I path]... <files>`: CUE files generated from `.proto` files, next to
/// them inside the module, else under `cue.mod/gen`.
pub(crate) fn import_proto(a: &crate::EvalArgs, args: &[String]) -> Result<()> {
    use cuecue_encoding::proto;
    let cwd = std::env::current_dir().map_err(|e| Fail::new(e.to_string()))?;
    let (root, module) = module().unwrap_or_else(|| (cwd.clone(), String::new()));
    let root_s = root.to_string_lossy().into_owned();
    let mut paths = a.proto_path.clone();
    if !module.is_empty() {
        paths.insert(0, root_s.clone());
    }
    let cfg = proto::Config {
        root: root_s.clone(),
        module,
        paths,
        pkg_name: a.package.clone().unwrap_or_default(),
        enum_mode: a.proto_enum.clone().unwrap_or_else(|| "int".to_owned()),
    };
    let mut read = |p: &str| std::fs::read_to_string(p).ok();
    let mut x = proto::Extractor::new(cfg, &mut read);
    for f in proto_files(args) {
        let abs = if f.starts_with('/') {
            f
        } else {
            cwd.join(&f).to_string_lossy().into_owned()
        };
        x.add_file(&abs).map_err(Fail::new)?;
    }
    let files = x.files().map_err(Fail::new)?;
    let gen_dir = root.join("cue.mod");
    let mut stdout = String::new();
    for f in files {
        let text = crate::cuetext::format(&f.source);
        let target = a.outfile.clone().unwrap_or_else(|| f.filename.clone());
        if target == "-" {
            stdout.push_str(&text);
            continue;
        }
        let path = std::path::Path::new(&target);
        let in_gen = path.starts_with(&gen_dir);
        let force = crate::EvalArgs::on(a.force) && !(crate::EvalArgs::on(a.recursive) && in_gen);
        if path.exists() && !force {
            let rel = path.strip_prefix(&root).unwrap_or(path).to_string_lossy();
            let hint = if rel.starts_with("cue.mod") {
                "-Rf"
            } else {
                "-f"
            };
            eprintln!("Skipping file \"{rel}\": already exists.\nUse {hint} to override.");
            continue;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(path, text)
            .map_err(|e| Fail::new(format!("error writing {target:?}: {e}")))?;
    }
    crate::output::stdout(&stdout)
}

/// Go's `literal.Bytes.WithTabIndent(1).Quote`: a multi-line bytes literal.
fn bytes_literal(data: &[u8]) -> String {
    let indent = "\t";
    // Hashes keep a `'''` in the data from closing the literal.
    let mut hashes = 0;
    let mut i = 0;
    while let Some(found) = data[i..].windows(3).position(|w| w == b"'''") {
        i += found + 3;
        while i < data.len() && data[i] == b'\'' {
            i += 1;
        }
        let last = i - 1;
        while i < data.len() && data[i] == b'#' {
            i += 1;
        }
        hashes = hashes.max(i - last);
    }
    let hash = "#".repeat(hashes);
    let mut out = format!("{hash}'''\n");
    if data.is_empty() {
        return format!("{out}{indent}'''{hash}");
    }
    if data[0] != b'\n' {
        out.push_str(indent);
    }
    let esc = |out: &mut String| {
        out.push('\\');
        out.push_str(&hash);
    };
    let mut rest = data;
    while !rest.is_empty() {
        let decoded = if rest[0] < 0x80 {
            Some((char::from(rest[0]), 1))
        } else {
            (2..=rest.len().min(4)).find_map(|n| {
                let c = std::str::from_utf8(&rest[..n]).ok()?.chars().next()?;
                Some((c, n))
            })
        };
        let Some((c, width)) = decoded else {
            esc(&mut out);
            let _ = write!(out, "x{:02x}", rest[0]);
            rest = &rest[1..];
            continue;
        };
        rest = &rest[width..];
        match c {
            '\n' => {
                out.push('\n');
                if rest.first().is_some_and(|&n| n != b'\n') {
                    out.push_str(indent);
                }
            }
            '\\' => {
                esc(&mut out);
                out.push('\\');
            }
            c if !c.is_control() && (c == ' ' || !c.is_whitespace()) => out.push(c),
            c => {
                esc(&mut out);
                match c {
                    '\u{7}' => out.push('a'),
                    '\u{8}' => out.push('b'),
                    '\u{c}' => out.push('f'),
                    '\r' => out.push('r'),
                    '\t' => out.push('t'),
                    '\u{b}' => out.push('v'),
                    c if (c as u32) < 0x20 || c == '\u{7f}' => {
                        let _ = write!(out, "x{:02x}", c as u32);
                    }
                    c if (c as u32) < 0x10000 => {
                        let _ = write!(out, "u{:04x}", c as u32);
                    }
                    c => {
                        let _ = write!(out, "U{:08x}", c as u32);
                    }
                }
            }
        }
    }
    out.push('\n');
    out.push_str(indent);
    out.push_str("'''");
    out.push_str(&hash);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn bytes_literal() {
        assert_eq!(super::bytes_literal(b"1234\n"), "'''\n\t1234\n\n\t'''");
        assert_eq!(super::bytes_literal(b"a\tb\\"), "'''\n\ta\\tb\\\\\n\t'''");
    }
}
