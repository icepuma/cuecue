//! Loader behaviour beyond what `cue export` shows: configuration, caches, dependencies,
//! skipped directories, resolvers.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;

use cuecue_load::{
    EmbedDecoder, EmbedValue, Injected, LoadConfig, LoadError, Loader, MemFs, ModuleResolver,
    ParseCache, ResolvedPackage, SkipReason, TagVar,
};

const MODULE: &str = "module: \"mod.com\"\nlanguage: version: \"v0.15.0\"\n";

fn fs(files: &[(&str, &str)]) -> MemFs {
    files
        .iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

fn paths(i: &cuecue_load::Instance) -> Vec<&str> {
    i.files.iter().map(|f| f.path.as_str()).collect()
}

#[test]
fn watch_excluded_files_across_imports() {
    let mut m = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("a.cue", "package app\nimport \"mod.com/lib\"\nx: lib.n"),
        ("b.cue", "@if(dev)\npackage app\ny: 1"),
        ("lib/a.cue", "package lib\nn: 2"),
        ("lib/b.cue", "@if(dev)\npackage lib\nm: 3"),
    ]);
    let load = |m: &MemFs| {
        Loader::new(m, "")
            .load(&[])
            .unwrap()
            .remove(0)
            .dependencies()
    };
    let before = load(&m);
    assert_eq!(before.files, ["a.cue", "lib/a.cue"]);
    assert_eq!(before.ignored_files, ["b.cue", "lib/b.cue"]);
    m.insert("lib/b.cue", "package lib\nm: 3");
    let after = load(&m);
    assert_eq!(after.files, ["a.cue", "lib/a.cue", "lib/b.cue"]);
    assert_eq!(after.ignored_files, ["b.cue"]);
}

#[test]
fn dependencies_and_fingerprints() {
    let mut files = vec![
        ("cue.mod/module.cue", MODULE),
        (
            "root.cue",
            "package app\nimport \"mod.com/lib\"\nr: lib.l\n",
        ),
        (
            "x/x.cue",
            "@extern(embed)\npackage app\nimport \"strings\"\nd: _ @embed(glob=\"*.json\")\n",
        ),
        ("x/a.json", "{\"a\": 1}"),
        ("lib/lib.cue", "package lib\nl: 1\n"),
    ];
    let m = fs(&files);
    let insts = Loader::new(&m, "x").load(&[]).unwrap();
    let i = &insts[0];
    assert_eq!(i.language_version.as_deref(), Some("v0.15.0"));
    assert_eq!(i.imports.len(), 1);
    assert_eq!(i.import("mod.com/lib").unwrap().package, "lib");
    let d = i.dependencies();
    assert_eq!(d.files, ["lib/lib.cue", "root.cue", "x/x.cue"]);
    assert_eq!(d.embedded, ["x/a.json"]);
    assert_eq!(d.embed_patterns, ["x/*.json"]);
    let Ok(EmbedValue::Glob(g)) = &i.embeds[0].value else {
        panic!("{:?}", i.embeds)
    };
    assert_eq!(g[0].0, "a.json");

    // The fingerprint follows imported packages.
    let fp = i.fingerprint();
    assert_eq!(Loader::new(&m, "x").load(&[]).unwrap()[0].fingerprint(), fp);
    files[4] = ("lib/lib.cue", "package lib\nl: 2\n");
    let m2 = fs(&files);
    assert_ne!(
        Loader::new(&m2, "x").load(&[]).unwrap()[0].fingerprint(),
        fp
    );
}

#[test]
fn parse_cache_is_shared() {
    let m = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("a.cue", "package a\na: 1\n"),
    ]);
    let cache = Arc::new(ParseCache::new(8));
    let load = || {
        Loader::new(&m, "")
            .with_cache(Arc::clone(&cache))
            .load(&[])
            .unwrap()
    };
    let a = load();
    let b = load();
    assert!(Arc::ptr_eq(&a[0].files[0].parsed, &b[0].files[0].parsed));
    assert_eq!(cache.hits(), 1);
    // Bounded.
    let small = Arc::new(ParseCache::new(1));
    let m3 = fs(&[("x.cue", "x: 1"), ("y.cue", "y: 1")]);
    let cfg = LoadConfig::new("");
    Loader::with_config(&m3, cfg)
        .with_cache(Arc::clone(&small))
        .load(&["x.cue".into(), "y.cue".into()])
        .unwrap();
    assert_eq!(small.len(), 1);
}

#[test]
fn zero_capacity_does_not_retain_parsed_files() {
    let files = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("a.cue", "package a\nx: 1\n"),
    ]);
    let cache = Arc::new(ParseCache::new(0));
    let load = || {
        Loader::new(&files, "")
            .with_cache(Arc::clone(&cache))
            .load(&[])
            .unwrap()
    };
    let first = load();
    let second = load();
    assert!(cache.is_empty());
    assert_eq!(cache.hits(), 0);
    assert!(!Arc::ptr_eq(
        &first[0].files[0].parsed,
        &second[0].files[0].parsed
    ));
}

#[test]
fn overlay_tag_vars_and_packages() {
    let m = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("a.cue", "package a\nos: string @tag(os, var=os)\n"),
        ("b.cue", "package b\nb: 1\n"),
        ("c.cue", "c: 1\n"),
    ]);
    let cfg = LoadConfig::new("")
        .with_package("*")
        .with_overlay("d.cue", "package a\nd: 1\n")
        .with_tag_var("os", TagVar::String("linux".into()));
    let insts = Loader::with_config(&m, cfg).load(&[]).unwrap();
    let pkgs: Vec<_> = insts.iter().map(|i| i.package.as_str()).collect();
    assert_eq!(pkgs, ["_", "a", "b"]);
    assert_eq!(paths(&insts[1]), ["a.cue", "d.cue"]);
    let f = &insts[1].files[0];
    assert_eq!(f.src, "package a\nos: string @tag(os, var=os)\n");
    let j = &f.injections[0];
    assert_eq!((j.at, j.decl), (14, false));
    assert_eq!(j.value, Injected::Cue("\"linux\"".into()));
    assert_eq!(insts[1].key(), ":a");

    let missing = LoadConfig::new("")
        .with_package("a")
        .with_tag_var("x", TagVar::Int("1".into()));
    let err = Loader::with_config(&m, missing).load(&[]).unwrap_err();
    assert_eq!(err.to_string(), "tag variable 'os' not found");
}

#[test]
fn recursive_skips_and_excludes() {
    let m = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("a/a.cue", "package a\na: 1\n"),
        ("b/b.cue", "package b\nb: 1\n"),
        ("_u/u.cue", "package u\n"),
        (".h/deep/h.cue", "package h\n"),
        ("testdata/t.cue", "package t\n"),
        ("n/cue.mod/module.cue", MODULE),
        ("n/n.cue", "package n\n"),
        ("e/data.json", "{}"),
    ]);
    let cfg = LoadConfig::new("").with_exclude("b");
    let l = Loader::with_config(&m, cfg);
    let insts = l.load(&["./...".into()]).unwrap();
    let pkgs: Vec<_> = insts.iter().map(|i| i.package.as_str()).collect();
    assert_eq!(pkgs, ["a"]);
    let skipped: Vec<_> = l
        .skipped_dirs()
        .into_iter()
        .map(|s| (s.path, s.reason))
        .collect();
    assert_eq!(
        skipped,
        [
            (".h".to_owned(), SkipReason::Dot),
            ("_u".to_owned(), SkipReason::Underscore),
            ("b".to_owned(), SkipReason::Excluded),
            ("n".to_owned(), SkipReason::NestedModule),
            ("testdata".to_owned(), SkipReason::Testdata),
        ]
    );
}

#[test]
fn data_files_and_old_entry_points() {
    let m = fs(&[
        ("s.cue", "a: int\n"),
        ("d.json", "{\"a\": 1}"),
        ("d.txt", "a: 2\n"),
    ]);
    let l = Loader::new(&m, "");
    let insts = l
        .load(&[
            "s.cue".into(),
            "d.json".into(),
            "yaml:".into(),
            "d.txt".into(),
        ])
        .unwrap();
    assert_eq!(insts.len(), 1);
    let data: Vec<_> = insts[0]
        .data
        .iter()
        .map(|d| (d.path.as_str(), d.kind))
        .collect();
    assert_eq!(
        data,
        [
            ("d.json", cuecue_load::FileKind::Json),
            ("d.txt", cuecue_load::FileKind::Yaml)
        ]
    );
    let doc = insts[0].data[1].decode(cuecue_encoding::FileId(1)).unwrap();
    let (k, _) = doc.root().unwrap().entries().next().unwrap();
    assert_eq!(k.span().text(insts[0].data[1].text().unwrap()), "a");
    // `load_args` takes data files too.
    assert_eq!(l.load_args(&["d.json".into()]).unwrap()[0].data.len(), 1);
    assert_eq!(l.load_args(&["s.cue".into()]).unwrap()[0].files.len(), 1);
}

struct Fake(Arc<MemFs>);

impl ModuleResolver for Fake {
    fn resolve(&self, import_path: &str) -> Result<Option<ResolvedPackage>, String> {
        Ok(import_path.strip_prefix("dep.com/").map(|p| {
            ResolvedPackage::new("dep.com@v0.1.0", self.0.clone(), "", p)
                .with_display_root("/cache/dep.com@v0.1.0")
        }))
    }
}

#[test]
fn resolver_modules() {
    let dep = fs(&[
        (
            "cue.mod/module.cue",
            "module: \"dep.com@v0\"\nlanguage: version: \"v0.9.0\"\n",
        ),
        ("root.cue", "package x\nfromRoot: 1\n"),
        ("x/x.cue", "@if(t)\npackage x\nx: 1\n"),
        ("x/y.cue", "package x\nimport \"dep.com/z\"\ny: z.z\n"),
        ("z/z.cue", "package z\nz: 1\n"),
    ]);
    let r = Fake(Arc::new(dep));
    let m = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("a.cue", "package a\nimport \"dep.com/x\"\na: x.y\n"),
        ("b.cue", "@if(t)\npackage a\nb: 1\n"),
    ]);
    // Tags do not apply to other modules.
    let cfg = LoadConfig::new("").with_tags(["t"]);
    let insts = Loader::with_config(&m, cfg)
        .with_resolver(&r)
        .load(&[])
        .unwrap();
    let x = insts[0].import("dep.com/x").unwrap();
    assert_eq!(x.id, "dep.com/x@v0");
    assert_eq!(x.import("dep.com/z").unwrap().id, "dep.com/z@v0");
    assert_eq!(
        paths(x),
        [
            "/cache/dep.com@v0.1.0/root.cue",
            "/cache/dep.com@v0.1.0/x/y.cue"
        ]
    );
    assert_eq!(x.language_version.as_deref(), Some("v0.9.0"));
    assert_eq!(x.import("dep.com/z").unwrap().files.len(), 1);
}

#[test]
fn import_cycles() {
    let m = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("a/a.cue", "package a\nimport \"mod.com/b\"\na: b.b\n"),
        ("b/b.cue", "package b\nimport \"mod.com/a\"\nb: a.a\n"),
    ]);
    let err = Loader::new(&m, "").load(&["./a".into()]).unwrap_err();
    assert!(
        err.to_string().contains("package import cycle not allowed"),
        "{err}"
    );
}

#[test]
fn explicit_module_root() {
    let m = fs(&[
        ("sub/cue.mod/module.cue", MODULE),
        ("sub/x/x.cue", "package x\nx: 1\n"),
    ]);
    let l = Loader::with_config(&m, LoadConfig::new("sub/x").with_module_root("sub"));
    assert_eq!(l.module_root(), Some("sub"));
    assert_eq!(l.module().unwrap().path, "mod.com");
    let insts = l.load(&[]).unwrap();
    assert_eq!(insts[0].display_path, ".");
}

#[test]
fn stdin() {
    let m = fs(&[("x/a.cue", "a: 1\n")]);
    let cfg = LoadConfig::new("x").with_stdin("@if(foo)\n@if(bar)\npackage x\nb: 1\n");
    let err = Loader::with_config(&m, cfg)
        .load(&["-".into()])
        .unwrap_err();
    assert_eq!(err.to_string(), "multiple @if attributes:\n    -:2:1");
    let cfg = LoadConfig::new("x").with_stdin("b: 1\n");
    let insts = Loader::with_config(&m, cfg)
        .load(&["-".into(), "a.cue".into()])
        .unwrap();
    assert_eq!(paths(&insts[0]), ["-", "x/a.cue"]);
    assert!(Loader::new(&m, "x").load(&["-".into()]).is_err());
    let cfg = LoadConfig::new("x").with_overlay("x/-", "c: 1\n");
    let insts = Loader::with_config(&m, cfg).load(&["-".into()]).unwrap();
    assert_eq!(paths(&insts[0]), ["x/-"]);
    let m = fs(&[("-", "d: 1\n")]);
    assert_eq!(
        Loader::new(&m, "").load(&["-".into()]).unwrap()[0].files[0].src,
        "d: 1\n"
    );
}

#[test]
fn source_embeds_retain_spans_overlays_and_module_boundaries() {
    let src = r#"@extern(embed)
package x
@embed(file="data/raw.yaml")
docs: _ @embed(glob="data/*.json")
other: _ @embed(file="data/info.txt")
blocked: _ @embed(file="nested/no.json")
blockedGlob: _ @embed(glob="nested/*.json")
"#;
    let m = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("x/main.cue", src),
        ("x/data/raw.yaml", "key: ["),
        ("x/data/old.json", "{}"),
        ("x/data/info.txt", "unread"),
        ("x/nested/no.json", "{}"),
    ]);
    let cfg = LoadConfig::new("x")
        .with_overlay("x/data/old.json", "{")
        .with_overlay("x/data/new.json", "[")
        .with_overlay("x/nested/cue.mod/module.cue", MODULE);
    let instances = Loader::with_config(&m, cfg).load_sources(&[]).unwrap();
    let inst = &instances[0];
    assert_eq!(inst.files[0].injections, [] as [cuecue_load::Injection; 0]);
    let sites = &inst.embeds;
    assert_eq!(sites.len(), 5);
    assert_eq!(sites[0].target, None);
    let Ok(EmbedValue::File(raw)) = &sites[0].value else {
        panic!("{sites:?}")
    };
    assert_eq!(raw.text(), Some("key: ["));
    assert_eq!(raw.path, "x/data/raw.yaml");
    assert_eq!(sites[1].attr.text(src), r#"@embed(glob="data/*.json")"#);
    assert_eq!(sites[1].target.unwrap().text(src), "_");
    let Ok(EmbedValue::Glob(files)) = &sites[1].value else {
        panic!("{sites:?}")
    };
    let entries: Vec<_> = files
        .iter()
        .map(|(key, data)| (key.as_str(), data.path.as_str(), data.text()))
        .collect();
    assert_eq!(
        entries,
        [
            ("data/new.json", "x/data/new.json", Some("[")),
            ("data/old.json", "x/data/old.json", Some("{")),
        ]
    );
    let Ok(EmbedValue::File(info)) = &sites[2].value else {
        panic!("{sites:?}")
    };
    assert_eq!(info.path, "x/data/info.txt");
    assert_eq!(info.content, cuecue_load::Content::Unread);
    for site in &sites[3..] {
        assert!(
            site.value
                .as_ref()
                .unwrap_err()
                .0
                .contains("in different module")
        );
    }
}

#[test]
fn source_embeds_read_overlapping_inputs_once() {
    use cuecue_load::{DirEntry, FileSystem};
    use std::{cell::Cell, io};

    struct CountReads(MemFs, Cell<usize>);
    impl FileSystem for CountReads {
        fn read_file(&self, path: &str) -> io::Result<String> {
            if path == "data.json" {
                self.1.set(self.1.get() + 1);
            }
            self.0.read_file(path)
        }

        fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
            self.0.read_dir(path)
        }
    }

    let m = CountReads(
        fs(&[
            ("cue.mod/module.cue", MODULE),
            (
                "main.cue",
                "@extern(embed)\npackage x\na: _ @embed(file=data.json)\nb: _ @embed(glob=\"*.json\")\n",
            ),
            ("data.json", "{}"),
        ]),
        Cell::new(0),
    );
    let instances = Loader::new(&m, "").load_sources(&[]).unwrap();
    assert_eq!(instances[0].embeds.len(), 2);
    assert_eq!(m.1.get(), 1);
}

#[test]
fn embeds_are_injected() {
    let m = fs(&[
        ("cue.mod/module.cue", MODULE),
        (
            "x.cue",
            "@extern(embed)\npackage x\n@embed(file=t.yaml)\na: _ @embed(glob=\"*.json\")\nb: 1\n",
        ),
        ("a.json", "{\"k\": [1, \"s\\n\"]}"),
        ("t.yaml", "y: true\n"),
    ]);
    let i = &Loader::new(&m, "").load(&[]).unwrap()[0];
    let f = &i.files[0];
    assert!(f.src.starts_with("@extern(embed)\npackage x\n@embed"));
    let got: Vec<_> = f
        .injections
        .iter()
        .map(|j| match &j.value {
            Injected::Data { labels, file } => (j.at, j.decl, labels.clone(), file.path.clone()),
            v => panic!("{v:?}"),
        })
        .collect();
    assert_eq!(
        got,
        [
            (25, true, vec![], "t.yaml".to_owned()),
            (48, false, vec!["a.json".to_owned()], "a.json".to_owned()),
        ]
    );

    // A decoder for types the loader does not know.
    let m2 = fs(&[
        ("cue.mod/module.cue", MODULE),
        (
            "x.cue",
            "@extern(embed)\npackage x\na: _ @embed(file=s.json, type=jsonschema)\n",
        ),
        ("s.json", "{}"),
    ]);
    let dec = EmbedDecoder::new(|t, b, p| {
        if b == b"{}" {
            Ok(format!("{{t: {t:?}, p: {p:?}}}"))
        } else {
            Err(LoadError::new("bad"))
        }
    });
    let mut cfg = LoadConfig::new("");
    cfg.embed_decoder = Some(dec);
    let i = &Loader::with_config(&m2, cfg).load(&[]).unwrap()[0];
    let Injected::Data { file, .. } = &i.files[0].injections[0].value else {
        panic!()
    };
    assert_eq!(file.text(), Some("{t: \"jsonschema\", p: \"s.json\"}"));

    // Failures are reported together; `@embed` needs `@extern(embed)`.
    let m = fs(&[
        ("cue.mod/module.cue", MODULE),
        (
            "x.cue",
            "@extern(embed)\npackage x\na: _ @embed(glob=\"*.json\")\nb: _ @embed(file=no.json)\n",
        ),
        ("y/y.cue", "package y\na: _ @embed(file=t.txt)\n"),
    ]);
    assert_eq!(
        Loader::new(&m, "").load(&[]).unwrap_err().to_string(),
        "@embed: no matches for glob pattern \"*.json\":\n    ./x.cue:3:6\n\
         @embed: open no.json: no such file or directory:\n    ./x.cue:4:6"
    );
    assert_eq!(
        Loader::new(&m, "y").load(&[]).unwrap_err().to_string(),
        "@embed attribute requires a file-level @extern(embed) declaration:\n    ./y.cue:2:6"
    );
}

#[test]
fn local_package_must_be_inside_the_declared_module() {
    let m = fs(&[
        (
            "cue.mod/module.cue",
            "module: \"foo.com/a@\"\nlanguage: version: \"v0.18.0\"\n",
        ),
        ("a.cue", "package a\n"),
    ]);
    let err = Loader::new(&m, "").load(&[".".to_owned()]).unwrap_err();
    assert_eq!(
        err.to_string(),
        r#"internal error: local import path "." in module "foo.com/a@" has resulted in non-internal package "foo.com/a@""#
    );
}

#[test]
fn package_argument_errors() {
    let m = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("a.cue", "package a\n"),
        ("empty/sub/.keep", ""),
        ("n/cue.mod/module.cue", MODULE),
        ("n/n.cue", "package n\n"),
        ("cue.mod/x/x.cue", "package x\n"),
        ("x/x.cue", "package x\n"),
    ]);
    let err = |dir: &str, a: &str| {
        Loader::new(&m, dir)
            .load(&[a.to_owned()])
            .unwrap_err()
            .to_string()
    };
    assert_eq!(err("", "./empty"), "cue: \"./empty\" matched no packages");
    assert_eq!(
        err("", "./empty/:a"),
        "cue: \"./empty\" matched no packages"
    );
    assert_eq!(
        err("", "./n"),
        "cannot determine import path for \"./n\" (directory is in a nested module)"
    );
    assert_eq!(
        err("cue.mod/x", "."),
        "cannot load packages inside the cue.mod directory"
    );
    assert_eq!(
        err("", "noext"),
        "standard library import path \"noext\" cannot be imported as a CUE package"
    );
    assert_eq!(
        Loader::new(&m, "").load(&["mod.com/x/".into()]).unwrap()[0].package,
        "x"
    );
}

#[test]
fn form_qualifiers() {
    let m = fs(&[
        (
            "d.cue",
            "import \"strings\"\n#d: 1\na: b\nc: *1 | 2\ne: [...]\n",
        ),
        ("ok.cue", "a: {b: -1, c: \"x\"} @attr()\n"),
    ]);
    let l = Loader::new(&m, "");
    let err = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        l.load(&args).unwrap_err().to_string()
    };
    assert_eq!(
        err(&["data:", "d.cue"]),
        "imports not allowed in data mode:\n    ./d.cue:1:1\n\
         definitions not allowed in data mode:\n    ./d.cue:2:1\n\
         references not allowed in data mode:\n    ./d.cue:3:4\n\
         expressions not allowed in data mode:\n    ./d.cue:4:4\n\
         ellipsis not allowed in data mode:\n    ./d.cue:5:5"
    );
    assert!(err(&["graph:", "d.cue"]).contains("expressions not allowed in graph mode"));
    assert!(!err(&["graph:", "d.cue"]).contains("references"));
    assert!(l.load(&["data:".into(), "ok.cue".into()]).is_ok());
    assert!(l.load(&["schema:".into(), "d.cue".into()]).is_ok());
    assert_eq!(err(&["data+graph:", "ok.cue"]), "invalid tag combination");
    assert_eq!(err(&["final:", "ok.cue"]), "unknown filetype final");
}

#[test]
fn ini_and_xml_qualifiers() {
    use cuecue_load::FileKind;
    let m = fs(&[
        ("a.ini", "[s]\nk = v\n"),
        ("a.xml", "<r>x</r>"),
        ("a.conf", "k = v\n"),
    ]);
    let l = Loader::new(&m, "");
    let kind = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        l.load(&args)
            .map(|i| i[0].data[0].kind)
            .map_err(|e| e.to_string())
    };
    assert_eq!(kind(&["a.ini"]), Ok(FileKind::Ini(None)));
    assert_eq!(
        kind(&["flavor=git:", "a.ini"]),
        Ok(FileKind::Ini(Some("git")))
    );
    assert_eq!(
        kind(&["ini+flavor=python:", "a.conf"]),
        Ok(FileKind::Ini(Some("python")))
    );
    assert_eq!(kind(&["koala:", "a.xml"]), Ok(FileKind::XmlKoala));
    assert_eq!(kind(&["xml+koala:", "a.xml"]), Ok(FileKind::XmlKoala));
    // Go's decoder reports the missing variant when the file is read.
    assert_eq!(kind(&["a.xml"]), Ok(FileKind::Unsupported("xml")));
    assert_eq!(
        kind(&["ini+flavor=bogus:", "a.ini"]),
        Err("invalid value \"bogus\" for tag \"flavor\"; must be one of: git, python, systemd, windows".into())
    );
    assert_eq!(
        kind(&["ini+flavor=git+flavor=systemd:", "a.ini"]),
        Err("conflicting values for tag \"flavor\": \"git\" and \"systemd\"".into())
    );
    let i = &l.load(&["koala:".into(), "a.xml".into()]).unwrap()[0];
    assert!(i.data[0].decode(cuecue_encoding::FileId(0)).is_ok());
}

#[test]
fn proto_files_and_pb_qualifier() {
    let m = fs(&[
        (
            "a.proto",
            "syntax = \"proto3\";\npackage x.y;\nimport \"inc/b.proto\";\nmessage M { int64 n = 1; B b = 2; }\n",
        ),
        (
            "include/inc/b.proto",
            "syntax = \"proto3\";\npackage x.y;\nmessage B { string s = 1; }\n",
        ),
        ("d.json", "{\"n\": \"1\"}"),
        ("d.yaml", "n: \"1\"\n"),
    ]);
    let mut cfg = LoadConfig::new("");
    cfg.proto_paths = vec!["include".into()];
    cfg.proto_package = Some("api".into());
    let l = Loader::with_config(&m, cfg);
    let i = &l.load(&["a.proto".into()]).unwrap()[0];
    assert_eq!(i.package, "api");
    assert!(i.files[0].src.contains("#M: {"), "{}", i.files[0].src);
    let load = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        l.load(&args).map(|i| {
            let d = &i[0].data[0];
            (d.kind, d.protobuf)
        })
    };
    assert_eq!(
        load(&["pb:", "d.json"]).unwrap(),
        (cuecue_load::FileKind::Json, true)
    );
    assert_eq!(
        load(&["yaml+pb:", "d.yaml"]).unwrap(),
        (cuecue_load::FileKind::Yaml, true)
    );
    assert_eq!(
        load(&["d.json"]).unwrap(),
        (cuecue_load::FileKind::Json, false)
    );
    assert_eq!(
        load(&["pb+pb:", "d.json"]).unwrap(),
        (cuecue_load::FileKind::Json, true)
    );
    assert_eq!(
        load(&["pb+auto:", "d.json"]).unwrap_err().to_string(),
        "invalid tag combination"
    );
}

/// Structs as deep as Go's parser accepts load on a 2 MiB thread (the @tag/@embed walk).
#[test]
fn deep_structs_load() {
    let h = std::thread::spawn(|| {
        let n = 9_990;
        let src = format!("package x\nx: {}1{}\n", "{a: ".repeat(n), "}".repeat(n));
        let m = fs(&[("x/a.cue", &src)]);
        let insts = Loader::with_config(&m, LoadConfig::new("x"))
            .load(&[])
            .unwrap();
        assert_eq!(insts.len(), 1);
    });
    assert!(h.join().is_ok());
}

#[test]
fn import_from_invalid_file_does_not_hide_syntax_error() {
    let m = fs(&[(
        "in.cue",
        "package missing\n\nimport \"example.com/nobody/provides\"\n\nX=a: {b: X.c, c: 1}",
    )]);
    let loader = Loader::new(&m, "");
    let args = ["in.cue".to_owned()];
    let instances = loader.load(&args).unwrap();
    let file = &instances[0].files[0];
    let diagnostic = &file.parsed.diagnostics[0];
    assert_eq!(diagnostic.span.start as usize, file.src.find('=').unwrap());
    assert!(diagnostic.message.starts_with("old-style alias syntax"));
    let results = loader.load_each(&args).unwrap();
    let err = results[0].1.as_ref().unwrap();
    assert_eq!(err.message(), diagnostic.message);
    assert_eq!(err.positions()[0].to_string(), "./in.cue:5:2");
}

#[test]
fn import_errors_include_qualifier_and_module() {
    let m = fs(&[("in.cue", "package test1\n\nimport \"mod.com/1x\"\n\nx")]);
    let loader = Loader::new(&m, "");
    let args = ["in.cue".to_owned()];
    let err = loader.load(&args).unwrap_err();
    let qualifier = "cannot determine package name for \"mod.com/1x\"; set it explicitly with ':'";
    let module = "imports are unavailable because there is no cue.mod/module.cue file";
    assert_eq!(
        err.to_string(),
        format!(
            "import failed: {qualifier}:\n    ./in.cue:3:8\nimport failed: {module}:\n    ./in.cue:3:8"
        ),
    );
    let results = loader.load_each(&args).unwrap();
    let failure = results[0].0.import_error.as_ref().unwrap();
    let cuecue_load::ImportCause::Package(messages) = &failure.cause else {
        panic!("expected package errors");
    };
    assert_eq!(messages, &[module, qualifier]);
}

#[test]
fn import_errors_precede_embed_errors() {
    let m = fs(&[(
        "in.cue",
        r#"@extern(embed)
package demo
import "example.com/lib"
data: lib.Data @embed(file="missing.json")
"#,
    )]);
    let loader = Loader::new(&m, "");
    for args in [vec![], vec!["in.cue".to_owned()]] {
        let err = loader.load(&args).unwrap_err();
        assert_eq!(
            err.to_string(),
            "import failed: imports are unavailable because there is no cue.mod/module.cue file:\n    ./in.cue:3:8",
        );
    }
}

#[test]
fn numeric_tags_use_literal_syntax_and_diagnostics() {
    for kind in ["number", "int"] {
        let src = format!("package p\nx: _ @tag(v,type={kind})");
        let files = fs(&[("a.cue", &src)]);
        let load = |value: &str| {
            let cfg = LoadConfig::new("").with_tags([format!("v={value}")]);
            Loader::with_config(&files, cfg).load(&[])
        };
        for (value, reason) in [
            ("+ 2", r#"illegal number start "+ 2""#),
            ("01", r#"illegal integer number "01""#),
            ("2e+", r#"illegal exponent "2e+""#),
            ("0x", r#"illegal hexadecimal number "0x""#),
            ("1__2", "illegal '_' in number"),
            ("1.2Ki", "number cannot be represented as int"),
            ("", r#"invalid number """#),
        ] {
            let error = load(value).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!(r#"invalid number for injection tag "v": {reason}"#)
            );
        }
        for (value, expected) in [("_01", "1"), ("-_1", "-1"), ("1.5K", "1.5K")] {
            let instances = load(value).unwrap();
            assert_eq!(
                instances[0].files[0].injections[0].value,
                Injected::Cue(expected.into())
            );
        }
        if kind == "number" {
            let instances = load("._2").unwrap();
            assert_eq!(
                instances[0].files[0].injections[0].value,
                Injected::Cue("0.2".into())
            );
        }
    }
}

#[test]
fn local_wildcard_qualifier_infers_the_package() {
    let files = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("dep/a.cue", "package other\nx: 1"),
        ("dep/b.cue", "package dep\nx: 2"),
        ("single/a.cue", "package named\nx: 3"),
    ]);
    let loader = Loader::with_config(&files, LoadConfig::new("").with_package("other"));
    let selected = loader.load(&["./dep:*".into()]).unwrap();
    assert_eq!(paths(&selected[0]), ["dep/b.cue"]);
    assert_eq!(selected[0].package_id(), "mod.com/dep@v0");
    let single = loader.load(&["./single:*".into()]).unwrap();
    assert_eq!(single[0].package, "named");
    assert_eq!(single[0].package_id(), "mod.com/single@v0:named");
    let absent = loader.load(&["./absent/...:*".into()]).unwrap_err();
    assert_eq!(
        absent.to_string(),
        r#"cue: "./absent/..." matched no packages"#
    );
    let recursive = loader.load(&["./...:*".into()]).unwrap_err();
    assert_eq!(
        recursive.to_string(),
        r#"found packages "other" (a.cue) and "dep" (b.cue) in "./dep""#
    );
}

#[test]
fn build_tags_apply_to_transitive_local_imports_for_each_load() {
    let files = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("main.cue", "package p\nimport \"mod.com/mid\"\nx: mid.x"),
        ("mid/a.cue", "package mid\nimport \"mod.com/dep\"\nx: dep.x"),
        ("dep/a.cue", "@if(dev)\npackage dep\nx: 1"),
        ("dep/b.cue", "@if(!dev)\npackage dep\nx: 2"),
        ("other/b.cue", "package other\nb: 1"),
    ]);
    let loader = Loader::with_config(&files, LoadConfig::new("").with_tags(["dev"]));
    let first = loader.load(&[]).unwrap();
    let mid = first[0].import("mod.com/mid").unwrap();
    assert_eq!(paths(mid.import("mod.com/dep").unwrap()), ["dep/a.cue"]);

    // Another root must not inherit tag uses from this package.
    let err = loader.load(&["./other".into()]).unwrap_err();
    assert_eq!(err.to_string(), r#"tag "dev" not used in any file"#);

    // Resolving a cached import must restore the uses of its dependencies.
    let second = loader.load_each(&["main.cue".into()]).unwrap();
    assert_eq!(second[0].1, None);
    assert!(Arc::ptr_eq(second[0].0.import("mod.com/mid").unwrap(), mid));
}

#[test]
fn file_scopes_are_checked_before_accessing_named_inputs() {
    let files = fs(&[("a.json", "{}"), ("b", "x: 2"), ("C:/a.json", "{}")]);
    let loader = Loader::new(&files, "");
    for (args, expected) in [
        (&[":foo.cue"][..], r#"empty filetype prefix in ":foo.cue""#),
        (
            &["missing.cue", "json:a.json"],
            r#"cannot combine file type and file name; did you mean "json: a.json"?"#,
        ),
        (
            &["json:", "yaml:", "a.json"],
            r#"scoped qualifier "json:" without file"#,
        ),
        (
            &["json+yaml:", "yaml:", "a.json"],
            r#"scoped qualifier "json+yaml:" without file"#,
        ),
        (
            &["json:", "yaml:"],
            r#"scoped qualifier "yaml:" without file"#,
        ),
        (
            &["cue:", "main.cue", "json:", "yaml:", "a.json"],
            r#"scoped qualifier "json:" without file"#,
        ),
        (
            &["yaml:foo"],
            r#"standard library import path "yaml:foo" cannot be imported as a CUE package"#,
        ),
    ] {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let err = loader.load(&args).unwrap_err();
        assert_eq!(err.to_string(), expected, "{args:?}");
    }
    let args = ["json:", "C:/a.json", "yaml:", "b"].map(str::to_owned);
    let valid = loader.load(&args).unwrap();
    assert_eq!(valid[0].data.len(), 2);
}

#[test]
fn file_scope_tags_follow_the_selected_encoding_and_interpretation() {
    use cuecue_load::FileKind;
    let files = fs(&[("a.json", "{}"), ("b.xml", "<r/>"), ("input", "{}")]);
    let loader = Loader::new(&files, "");
    let load = |scope: &str, path: &str| {
        loader
            .load(&[format!("{scope}:"), path.to_owned()])
            .map(|mut instances| instances.remove(0).data.remove(0))
    };
    for (scope, kind) in [
        ("json+json+compact", FileKind::Json),
        ("data+data", FileKind::Json),
        ("yaml+yaml+indentSequences", FileKind::Yaml),
        ("xml+koala+koala", FileKind::XmlKoala),
        ("xml+koala+koala=0", FileKind::Unsupported("xml")),
        ("go", FileKind::Unsupported("code")),
        ("go+code+lang=go", FileKind::Unsupported("code")),
    ] {
        assert_eq!(load(scope, "a.json").unwrap().kind, kind, "{scope}");
    }
    let schema = load("jsonschema+jsonschema+strict+strict=0", "input").unwrap();
    assert_eq!(schema.tags.strict, Some(false));
    assert_eq!(
        load("openapi+allSchemas", "input")
            .unwrap()
            .tags
            .all_schemas,
        Some(true)
    );

    for (scope, expected) in [
        ("json+yaml", "invalid tag combination"),
        ("json+yaml+bad", "unknown filetype bad"),
        ("pb+jsonschema", "invalid tag combination"),
        ("jsonschema+data", "invalid tag combination"),
        ("json=1", r#"cannot specify value for tag "json""#),
        ("flavor", r#"tag "flavor" must have value (flavor=<value>)"#),
        ("flavor=git", "tag flavor is not allowed in this context"),
        ("auto+strict", "tag strict is not allowed in this context"),
        ("strict", r#"field "strict" not allowed"#),
        ("koala", r#"field "koala" not allowed"#),
        ("koala=bad", r#"invalid boolean value for tag "koala""#),
        ("jsonschema+allSchemas", r#"field "allSchemas" not allowed"#),
        (
            "openapi+openOnlyWhenExplicit",
            r#"field "openOnlyWhenExplicit" not allowed"#,
        ),
        (
            "go+lang=java",
            r#"conflict on lang; "java" provided but need "go""#,
        ),
    ] {
        let err = load(scope, "a.json").unwrap_err();
        assert_eq!(err.to_string(), expected, "{scope}");
    }
    let args = ["koala:", "b.xml", "a.json"].map(str::to_owned);
    assert_eq!(
        loader.load(&args).unwrap_err().to_string(),
        r#"field "koala" not allowed"#
    );
}

#[test]
fn binary_files_and_stdin_decode_to_bytes() {
    let m = fs(&[("x/a.wasm", "\u{feff}a"), ("x/data.json", "abc\n")]);
    let mut cfg = LoadConfig::new("x");
    cfg.stdin_bytes = Some(vec![0, 255, b'a']);
    let loader = Loader::with_config(&m, cfg);
    let insts = loader
        .load(&[
            "a.wasm".into(),
            "binary:".into(),
            "data.json".into(),
            "-".into(),
        ])
        .unwrap();
    let data = &insts[0].data;
    assert_eq!(data.len(), 3);
    for (input, want) in data
        .iter()
        .zip([b"\x00\xffa".as_slice(), b"\xef\xbb\xbfa", b"abc\n"])
    {
        let doc = input.decode(cuecue_encoding::FileId(0)).unwrap();
        assert_eq!(
            doc.root().unwrap().kind(),
            &cuecue_encoding::Kind::Bytes(want.into())
        );
    }
}

#[test]
fn data_form_checks_package_names_in_files_and_modules() {
    let source = "package p\nx: 1\n";
    let files = fs(&[("main.cue", source)]);
    let loader = Loader::new(&files, "");
    for scope in ["data:", "cue+data:", "pb:", "cue+pb+data:"] {
        let err = loader.load(&[scope.into(), "main.cue".into()]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "references not allowed in data mode:\n    ./main.cue:1:9",
            "{scope}"
        );
    }
    for scope in ["graph:", "dag:", "schema:"] {
        assert!(loader.load(&[scope.into(), "main.cue".into()]).is_ok());
    }
    let module = format!("package p\n{MODULE}");
    let files = fs(&[("cue.mod/module.cue", &module), ("main.cue", source)]);
    let err = Loader::new(&files, "").load(&[".".into()]).unwrap_err();
    assert_eq!(
        err.to_string(),
        "invalid module file syntax: references not allowed in data mode:\n    ./cue.mod/module.cue:1:9"
    );
}

#[test]
fn protobuf_interpretation_depends_on_the_input_decoder() {
    use cuecue_load::FileKind;
    let files = fs(&[
        ("a.json", r#"{"a":1}"#),
        ("b.txt", "hello"),
        ("schema.cue", "package p\nx: int\n"),
        ("data.cue", "x: 1\n"),
    ]);
    let loader = Loader::new(&files, "");
    for (scope, path, kind, protobuf) in [
        ("text+pb+data:", "a.json", FileKind::Text, false),
        ("pb+binary:", "a.json", FileKind::Binary, false),
        ("pb:", "b.txt", FileKind::Text, false),
        ("pb:", "a.json", FileKind::Json, true),
    ] {
        let inst = loader.load(&[scope.into(), path.into()]).unwrap();
        let data = &inst[0].data[0];
        assert_eq!(
            (data.kind, data.protobuf),
            (kind, protobuf),
            "{scope} {path}"
        );
    }
    for args in [
        &["pb:", "data.cue"][..],
        &["schema.cue", "cue+pb:", "data.cue"],
        &["cue+pb+graph:", "schema.cue"],
    ] {
        let args = args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            loader.load(&args).unwrap_err().to_string(),
            "no schema specified for protobuf interpretation.",
            "{args:?}"
        );
    }
}

#[test]
fn module_checks_only_package_and_imports_in_first_pass() {
    let files = fs(&[
        ("cue.mod/module.cue", MODULE),
        ("main.cue", "package p\nx:int"),
        ("body.cue", "x:int"),
        ("both.cue", "package p\nimport \"strings\"\nx:int"),
    ]);
    let loader = Loader::new(&files, "");
    for (name, want) in [
        (
            "main.cue",
            "cannot get syntax for \"main.cue\": references not allowed in data mode:\n    ./main.cue:1:9",
        ),
        (
            "body.cue",
            "references not allowed in data mode:\n    ./body.cue:1:3",
        ),
        (
            "both.cue",
            "references not allowed in data mode:\n    ./both.cue:1:9\nimports not allowed in data mode:\n    ./both.cue:2:1",
        ),
    ] {
        let err = loader.load(&["data:".into(), name.into()]).unwrap_err();
        assert_eq!(err.to_string(), want, "{name}");
    }
}

#[test]
fn cue_form_validation_does_not_apply_to_generated_proto_declarations() {
    let files = fs(&[(
        "a.proto",
        "syntax = \"proto3\";\npackage p;\nmessage M { int32 a = 1; }\n",
    )]);
    let loader = Loader::new(&files, "");
    for scope in ["proto+pb+data:", "proto+pb+dag:", "proto+pb+graph:"] {
        let inst = loader.load(&[scope.into(), "a.proto".into()]).unwrap();
        assert!(inst[0].files[0].src.contains("#M: {"), "{scope}");
    }
}
