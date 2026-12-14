//! Exercise host integrations using only the public cuecue API.
use cuecue::{Context, DirEntry, FileSystem, LoadConfig, Loader, MemFs, TagVar};
use std::io;

struct HostFiles(MemFs);

impl FileSystem for HostFiles {
    fn read_file(&self, path: &str) -> io::Result<String> {
        self.0.read_file(path)
    }

    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        self.0.read_dir(path)
    }
}

#[test]
fn host_files_and_tag_variables() -> Result<(), Box<dyn std::error::Error>> {
    let mut files = HostFiles(MemFs::new());
    files.0.insert(
        "cue.mod/module.cue",
        "module: \"example.org/app\"\nlanguage: version: \"v0.18.0\"",
    );
    files.0.insert(
        "app.cue",
        "@if(enabled)\npackage app\nos: string @tag(os,var=os)\nport: int @tag(port,type=int,var=port)",
    );
    let cfg = LoadConfig::new("")
        .with_tags(["enabled"])
        .with_tag_var("os", TagVar::String("linux".into()))
        .with_tag_var("port", TagVar::Int("8080".into()));
    let loader = Loader::with_config(&files, cfg);
    let mut ctx = Context::new();
    let value = ctx.load_with(&loader, &[".".into()])?[0];
    assert_eq!(ctx.export_json(value)?, r#"{"os":"linux","port":8080}"#);
    let instance = ctx.build_instance(value).expect("loaded instance");
    let file: &cuecue::File = &instance.files[0];
    assert_eq!(file.injections.len(), 2);
    Ok(())
}

#[test]
fn decode_and_inspect_schema_document() -> Result<(), Box<dyn std::error::Error>> {
    use cuecue::encoding::{Data, FileId, Kind};
    use cuecue::{DataFile, FileKind, Interpretation, Schema, detect};

    let mut files = MemFs::new();
    let src = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"integer"}"#;
    files.insert("schema.json", src);
    let instances = Loader::new(&files, "").load(&["schema.json".into()])?;
    let file: &DataFile = &instances[0].data[0];
    assert_eq!(file.kind, FileKind::Json);
    let data: Data<'_> = file.decode(FileId(0))?;
    let root = data.root().expect("schema document");
    assert!(matches!(root.kind(), Kind::Map(_)));
    let interpretation = detect(root).expect("JSON Schema");
    let schema = Schema::new(interpretation, &data, root.id(), src, &file.path);
    assert_eq!(schema.interpretation, Interpretation::JsonSchema);
    Ok(())
}

#[test]
fn print_linked_tree() -> Result<(), Box<dyn std::error::Error>> {
    use cuecue::format::{FormatOptions, print};

    let mut ctx = Context::new();
    let root = ctx.compile_str("input.cue", "x: 42")?;
    let output = ctx.print_linked(root, &cuecue::PrintOptions::default());
    let (mut tree, id, _) = output.tree()?;
    assert_eq!(
        print(&mut tree, id, &FormatOptions::default()).trim(),
        "x: 42"
    );
    Ok(())
}

#[cfg(feature = "registry")]
#[test]
fn configure_module_registry_without_changing_the_process_environment()
-> Result<(), cuecue::RegistryError> {
    use cuecue::registry::{Env, Registry, Version};

    let env = Env::from_vars([("CUE_REGISTRY", "example.org")]);
    let registry = Registry::with_env(env)?;
    let v = Version::new("example.org/library", "v1.2.3")?;
    let location = registry
        .resolver()
        .resolve(v.base_path(), v.version())
        .expect("registry location");
    assert_eq!(location.host, "example.org");
    assert_eq!(location.tag, "v1.2.3");
    Ok(())
}
