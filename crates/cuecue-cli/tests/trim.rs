//! Upstream tools/trim/testdata from cue-lang/cue v0.18.0 (Apache-2.0).
//! Test the library directly, including files with deliberate build errors.
#![allow(clippy::unwrap_used, clippy::panic)]
use cuecue_load::{Loader, MemFs};
use cuecue_tools::{
    SourceFile,
    trim::{self, TrimFile},
};
use std::path::Path;

fn print(file: &mut SourceFile<'_>) -> String {
    cuecue_format::print(
        &mut file.tree,
        file.root,
        &cuecue_format::FormatOptions::default(),
    )
}

fn check(path: &Path) {
    let (_, sections) = cuecue_conformance::parse_txtar(&std::fs::read_to_string(path).unwrap());
    // cuetxtar uses the shared expectation when v3 has no separate output.
    let (_, want) = ["out/trim-v3", "out/trim"]
        .iter()
        .find_map(|k| sections.iter().find(|(n, _)| n == k))
        .unwrap();
    let mut fs = MemFs::new();
    let mut names = Vec::new();
    for (name, src) in &sections {
        if Path::new(name).extension().is_some_and(|ext| ext == "cue") {
            fs.insert(name, src);
            if !name.contains('/') {
                names.push(name.clone());
            }
        }
    }
    let [name] = names.as_slice() else {
        panic!("expected one root file in {}", path.display())
    };
    for pass in 1..=2 {
        let instances = Loader::new(&fs, ".").load(&names).unwrap();
        let [inst] = instances.as_slice() else {
            panic!("expected one instance")
        };
        let [f] = inst.files.as_slice() else {
            panic!("expected one source file")
        };
        let mut ctx = cuecue::Context::new();
        let mut file = SourceFile::parse(&f.src, f.language_version.as_deref()).unwrap();
        // Compare the same tree before and after trim. Re-parsing alone can
        // change whitespace, e.g. after deleting an import block.
        let before = (pass == 2).then(|| print(&mut file));
        let mut errors = String::new();
        match ctx.build(inst) {
            Ok(v) => {
                assert!(ctx.value_err(v).is_none(), "{} pass {pass}", path.display());
                let mut input = [TrimFile {
                    path: &f.path,
                    file: &mut file,
                    trim: true,
                }];
                trim::files_with_imports(
                    &mut ctx,
                    v,
                    &mut input,
                    inst.imports.iter().map(|(_, i)| i.as_ref()),
                )
                .unwrap();
            }
            Err(mut e) => {
                assert_eq!(pass, 1, "{} no longer builds", path.display());
                e.sanitize(Path::new("."));
                errors = format!("{e}\n");
            }
        }
        let after = print(&mut file);
        if let Some(before) = before {
            assert_eq!(after, before, "{} changed on second trim", path.display());
        } else {
            assert_eq!(
                &format!("{errors}== {name}\n{after}"),
                want,
                "{}",
                path.display()
            );
            if !errors.is_empty() {
                return;
            }
            fs.insert(name, after);
        }
    }
}

#[test]
fn trim_corpus() {
    let mut count = 0;
    for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/trim")).unwrap()
    {
        check(&entry.unwrap().path());
        count += 1;
    }
    assert_eq!(count, 92);
}
