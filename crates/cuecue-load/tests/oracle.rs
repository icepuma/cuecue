//! Differential tests against `cue` v0.18.0: each `tests/oracle/*.txtar` holds a module tree,
//! `args:`/`cwd:` header lines and the `-- expect --` section written by `tests/oracle.py`
//! (top-level keys of each exported instance, or `error:` and `cue`'s stderr). Every file
//! defines distinct fields, so the keys show which files were loaded.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::fmt::Write as _;

use cuecue_load::{Instance, LoadConfig, Loader, MemFs};
use cuecue_syntax::literal::unquote;
use cuecue_syntax::{Decl, ExprKind, Label};

fn keys(inst: &Instance) -> String {
    let mut ks = BTreeSet::new();
    for f in &inst.files {
        let ast = &f.parsed.ast;
        for d in &ast[ast.file.decls] {
            let Decl::Field(fl) = d else { continue };
            let k = match fl.label {
                Label::Ident(id) => ast.name(id.name).to_owned(),
                Label::String(e) if matches!(ast[e].kind, ExprKind::String) => {
                    unquote(ast[e].span.text(&f.src))
                        .unwrap()
                        .into_string()
                        .unwrap()
                }
                _ => continue,
            };
            if !k.starts_with(['_', '#']) {
                ks.insert(k);
            }
        }
    }
    for d in &inst.data {
        let doc = d.decode(cuecue_encoding::FileId(1)).unwrap();
        let src = d.text().unwrap();
        for (k, _) in doc.root().unwrap().entries() {
            ks.insert(k.span().text(src).trim_matches('"').to_owned());
        }
    }
    ks.into_iter().collect::<Vec<_>>().join(" ")
}

fn run(text: &str) -> (String, String) {
    let mut header = Vec::new();
    let mut sections: Vec<(String, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches('\n');
        if let Some(n) = bare.strip_prefix("-- ").and_then(|r| r.strip_suffix(" --")) {
            sections.push((n.to_owned(), String::new()));
        } else if let Some((_, b)) = sections.last_mut() {
            b.push_str(line);
        } else {
            header.push(bare.to_owned());
        }
    }
    let expect = sections
        .iter()
        .find(|s| s.0 == "expect")
        .map_or_default(|s| s.1.clone());
    let fs: MemFs = sections.into_iter().filter(|s| s.0 != "expect").collect();
    let mut args = Vec::new();
    let mut tags = Vec::new();
    let mut cwd = String::new();
    let mut stdin: Option<String> = None;
    let mut it = header.iter();
    while let Some(h) = it.next() {
        if let Some(a) = h.strip_prefix("args: ") {
            if a == "-t" {
                tags.push(
                    it.next()
                        .unwrap()
                        .strip_prefix("args: ")
                        .unwrap()
                        .to_owned(),
                );
            } else {
                args.push(a.to_owned());
            }
        } else if let Some(c) = h.strip_prefix("cwd: ") {
            c.clone_into(&mut cwd);
        } else if let Some(l) = h.strip_prefix("stdin: ") {
            let s = stdin.get_or_insert_with(String::new);
            s.push_str(l);
            s.push('\n');
        }
    }
    let mut cfg = LoadConfig::new(cwd).with_tags(tags);
    if let Some(s) = stdin {
        cfg = cfg.with_stdin(s);
    }
    let got = match Loader::with_config(&fs, cfg).load(&args) {
        Err(e) => format!("error:\n{e}\n"),
        Ok(insts) => {
            let embed_err = insts
                .iter()
                .flat_map(|i| &i.embeds)
                .find_map(|e| e.value.as_ref().err());
            match embed_err {
                Some(e) => format!("error:\n@embed: {e}\n"),
                None => insts.iter().map(|i| keys(i) + "\n").collect(),
            }
        }
    };
    (expect, got)
}

#[test]
fn oracle() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle");
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    names.sort();
    let mut fails = String::new();
    for p in &names {
        let (want, got) = run(&std::fs::read_to_string(p).unwrap());
        if want != got {
            let _ = writeln!(fails, "{}:\n--- want\n{want}--- got\n{got}", p.display());
        }
    }
    assert!(fails.is_empty(), "{fails}");
    assert!(names.len() > 50);
}
