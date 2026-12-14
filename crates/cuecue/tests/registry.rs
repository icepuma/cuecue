#![cfg(feature = "registry")]

use cuecue::{Context, Loader, MemFs, ModFile, ModuleCache, RegistryResolver};
use std::fs;

#[test]
fn load_dependency_from_shared_cache_offline() -> Result<(), Box<dyn std::error::Error>> {
    let module = r#"module: "example.com/app@v0"
language: version: "v0.18.0"
deps: "example.com/lib@v0": v: "v0.1.0"
"#;
    let mut files = MemFs::new();
    files.insert("cue.mod/module.cue", module);
    files.insert(
        "app.cue",
        "package app\nimport \"example.com/lib\"\nanswer: lib.value + 1",
    );
    let root = std::env::temp_dir().join(format!("cuecue-registry-{}", std::process::id()));
    let cache = ModuleCache::offline(&root);
    let imports = cache.imports(&ModFile::parse(module.as_bytes(), "cue.mod/module.cue")?)?;
    let resolver = RegistryResolver::new(cache, imports);
    let loader = Loader::new(&files, "").with_resolver(&resolver);

    fs::create_dir(&root)?;
    let dependency = root.join("mod/extract/example.com/lib@v0.1.0");
    fs::create_dir_all(dependency.join("cue.mod"))?;
    fs::write(
        dependency.join("cue.mod/module.cue"),
        "module: \"example.com/lib@v0\"\nlanguage: version: \"v0.18.0\"",
    )?;
    fs::write(dependency.join("lib.cue"), "package lib\nvalue: 41")?;
    let instances = loader.load(&[".".into()]);
    fs::remove_dir_all(root)?;
    let mut context = Context::new();
    let value = context.build(&instances?[0])?;
    assert_eq!(context.export_json(value)?, r#"{"answer":42}"#);
    Ok(())
}
