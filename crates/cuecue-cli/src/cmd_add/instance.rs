//! The build.Instance receiver of Go's add --list template.
use super::{Build, Env};
use cuecue_load::{File, FileKind, Instance};
use cuecue_stdlib::template::{Data, Method, Object, Output};
use cuecue_stdlib::text::path::{self, Os};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The Go loader appends these entries to a nil slice.
pub(super) fn slice(name: &'static str, values: Vec<Data>) -> Data {
    Data::Slice(name, (!values.is_empty()).then_some(values))
}

fn text(s: &str) -> Data {
    Data::String(s.to_owned())
}
fn string<'a>(o: &'a Object, key: &str) -> &'a str {
    match o.field(key) {
        Some(Data::String(s)) => s,
        _ => "",
    }
}

fn abs<'a>(o: &'a Object, p: &str) -> Output<'a> {
    Output::Text(if path::is_abs(p, Os::Unix) {
        p.to_owned()
    } else {
        path::join(&[string(o, "Root"), p], Os::Unix)
    })
}

fn relative(o: &Object, file: &Object) -> String {
    let name = string(file, "Filename");
    path::rel(string(o, "Root"), name, Os::Unix).unwrap_or_else(|_| name.to_owned())
}

fn lookup<'a>(o: &'a Object, name: &str) -> Output<'a> {
    static MISSING: Object = {
        let mut missing = Object::new("*build.Instance");
        missing.nil = true;
        missing
    };
    if let Some(Data::Slice(_, Some(deps))) = o.field("Imports") {
        for dep in deps {
            if let Data::Object(i) = dep
                && string(i, "ImportPath") == name
            {
                return Output::Ref(dep);
            }
        }
    }
    Output::Nil(&MISSING)
}

fn location(s: &str) -> Data {
    let mut loc = Object::new("token.FSLoc");
    loc.display = Some(s.to_owned());
    loc.fields.push(("Path", text(s.trim_start_matches('/'))));
    loc.methods.push(("String", Method::Getter(text(s))));
    loc.into()
}

pub(super) fn error_object(name: &'static str, message: &str) -> Object {
    let mut err = Object::new(name);
    err.display = Some(message.into());
    err.methods.push(("Error", Method::Getter(text(message))));
    err
}

pub(super) fn nil_error() -> Data {
    let mut err = Object::new("errors.Error");
    err.nil = true;
    err.into()
}

fn error(name: &'static str, message: Option<&str>) -> Data {
    message.map_or_else(nil_error, |msg| error_object(name, msg).into())
}

fn build_file(name: &str, encoding: &str, src: Option<&str>, reason: Data) -> Data {
    let mut file = Object::new("*build.File");
    // Encoding defaults from internal/filetypes/types.cue.
    let flags = match encoding {
        "cue" | "json" => Some(("compact", false)),
        "yaml" => Some(("indentSequences", true)),
        "xml" => Some(("koala", false)),
        _ => None,
    };
    let form = if matches!(encoding, "text" | "binary") {
        "data"
    } else {
        ""
    };
    file.fields = vec![
        ("Filename", text(name)),
        ("FilenameLoc", location(name)),
        (
            "Encoding",
            Data::NamedString("build.Encoding", encoding.into()),
        ),
        (
            "Interpretation",
            Data::NamedString("build.Interpretation", String::new()),
        ),
        ("Form", Data::NamedString("build.Form", form.into())),
        ("Tags", Data::TypedMap("map[string]string", None)),
        (
            "BoolTags",
            Data::TypedMap(
                "map[string]bool",
                flags.map(|(key, value)| BTreeMap::from([(key.into(), Data::Bool(value))])),
            ),
        ),
        ("ExcludeReason", reason),
        (
            "Source",
            src.map_or(Data::Null, |s| Data::Bytes(s.as_bytes().to_vec())),
        ),
    ];
    file.into()
}

fn module_version(module: &str) -> Data {
    let mut version = Object::new("module.Version");
    let base = module.split('@').next().unwrap_or_default();
    version.display = Some(module.into());
    version.methods = vec![
        ("Path", Method::Getter(text(module))),
        ("String", Method::Getter(text(module))),
        ("BasePath", Method::Getter(text(base))),
        ("Version", Method::Getter(text(""))),
        ("IsValid", Method::Getter(Data::Bool(!module.is_empty()))),
        ("IsLocal", Method::Getter(Data::Bool(module == "local"))),
    ];
    version.into()
}

fn module_file(m: Option<&cuecue_load::Module>) -> Data {
    let mut file = Object::new("*modfiledata.File");
    file.nil = m.is_none();
    if let Some(m) = m {
        let mut lang = Object::new("*modfiledata.Language");
        lang.nil = m.language_version.is_none();
        lang.fields.push((
            "Version",
            text(m.language_version.as_deref().unwrap_or_default()),
        ));
        file.fields = vec![("Module", text(&m.path)), ("Language", lang.into())];
    }
    file.into()
}

#[derive(Default)]
struct Files {
    build: Vec<Data>,
    ignored: Vec<Data>,
    unknown: Vec<Data>,
    orphaned: Vec<Data>,
    invalid: Vec<Data>,
    imports: BTreeMap<String, Vec<Data>>,
}

impl Files {
    fn add(&mut self, env: &Env, f: &File) {
        let name = env.root.join(&f.path).display().to_string();
        self.build
            .push(build_file(&name, "cue", Some(&f.src), nil_error()));
        let ast = &f.parsed.ast;
        let map = cuecue_syntax::SourceMap::new(&f.src);
        for (spec, key) in ast[ast.file.imports].iter().zip(&f.imports) {
            let pos = map.line_col(spec.path.start);
            self.imports
                .entry(key.clone())
                .or_default()
                .push(super::syntax::position(
                    &name,
                    Some(spec.path.start),
                    Some((pos.line, pos.col)),
                ));
        }
    }

    fn excluded(&mut self, env: &Env, i: &Instance) {
        for (path, reason, source) in &i.ignored_files {
            let name = env.root.join(path);
            let kind = if source.is_some() {
                "load.excludeError"
            } else {
                "*errors.posError"
            };
            self.ignored.push(build_file(
                &name.to_string_lossy(),
                "cue",
                source.as_ref().map(|f| f.src.as_str()),
                error(kind, Some(reason)),
            ));
        }
        for f in &i.invalid_files {
            let name = env.root.join(&f.path);
            self.invalid.push(build_file(
                &name.to_string_lossy(),
                "cue",
                Some(&f.src),
                error(
                    "*errors.posError",
                    f.parsed.diagnostics.first().map(|d| d.message.as_str()),
                ),
            ));
        }
        for base in &i.other_files {
            if let Some(kind) = FileKind::of_path(base) {
                let name = env.root.join(&i.dir).join(base);
                self.orphaned.push(build_file(
                    &name.to_string_lossy(),
                    kind.encoding(),
                    None,
                    nil_error(),
                ));
            } else {
                self.unknown.push(build_file(
                    base,
                    "",
                    None,
                    error("*errors.posError", Some("unknown filetype")),
                ));
            }
        }
    }
}

fn dependencies(imports: &[Data], seen: &mut BTreeSet<String>, out: &mut Vec<Data>) {
    for dep in imports {
        if let Data::Object(o) = dep
            && seen.insert(string(o, "ImportPath").to_owned())
        {
            out.push(dep.clone());
            if let Some(Data::Slice(_, Some(children))) = o.field("Imports") {
                dependencies(children, seen, out);
            }
        }
    }
}

pub(super) fn view(env: &Env, build: &Build, references: &mut Vec<Data>) -> Data {
    let mut cache = HashMap::new();
    instance(
        env,
        build.inst.as_ref(),
        Some(build),
        &build.unresolved,
        &mut cache,
        references,
    )
}

fn instance(
    env: &Env,
    inst: Option<&Instance>,
    build: Option<&Build>,
    arg: &str,
    cache: &mut HashMap<String, Data>,
    references: &mut Vec<Data>,
) -> Data {
    let mut o = Object::new("*build.Instance");
    let user = inst.is_some_and(|i| i.import_path.is_empty());
    let pkg = build.map_or_else(
        || inst.map_or("", |i| i.package.as_str()),
        |b| b.pkg_name.as_str(),
    );
    let pkg = if pkg == "_" { "" } else { pkg };
    let m = inst
        .and_then(|i| i.module.as_deref())
        .or_else(|| build.and_then(|b| b.module.as_deref()));
    let module = m.map_or_else(String::new, |m| {
        if m.path.is_empty() || m.path.contains('@') {
            m.path.clone()
        } else {
            format!("{}@v0", m.path)
        }
    });
    let lang = m
        .and_then(|m| m.language_version.as_deref())
        .unwrap_or_default();
    let target = build.and_then(|b| b.target.as_deref()).unwrap_or(lang);
    let dir = inst.map_or_else(String::new, |i| env.root.join(&i.dir).display().to_string());
    let root = m.map_or_else(
        || {
            if inst.is_none() && arg.is_empty() {
                env.root.join(&env.cwd).display().to_string()
            } else {
                dir.clone()
            }
        },
        |m| env.root.join(&m.root).display().to_string(),
    );
    let import = if user {
        String::new()
    } else if build.is_none() {
        arg.to_owned()
    } else if let Some(i) = inst {
        if module.is_empty() {
            format!(":{pkg}")
        } else {
            i.id.clone()
        }
    } else {
        arg.into()
    };
    let id = if !import.is_empty() {
        import.clone()
    } else if pkg.is_empty() {
        "_".into()
    } else {
        format!("{module}:{pkg}")
    };
    let display = inst.map_or(arg, |i| i.display_path.as_str());
    let (syntax, resolution) = inst.map_or_else(
        || (Vec::new(), nil_error()),
        |i| super::syntax::package(env, i, references),
    );
    let mut files = Files::default();
    let mut imports = Vec::new();
    if let Some(i) = inst {
        for f in &i.files {
            files.add(env, f);
        }
        files.excluded(env, i);
        for (key, dep) in &i.imports {
            if !cache.contains_key(key) {
                let child = instance(env, Some(dep), None, key, cache, references);
                cache.insert(key.clone(), child);
            }
            imports.push(cache[key].clone());
        }
    }
    let mut deps = Vec::new();
    let mut paths = BTreeSet::new();
    dependencies(&imports, &mut paths, &mut deps);
    let err = build.and_then(|b| b.err.as_ref());
    o.fields = vec![
        ("BuildFiles", slice("[]*build.File", files.build)),
        ("IgnoredFiles", slice("[]*build.File", files.ignored)),
        ("OrphanedFiles", slice("[]*build.File", files.orphaned)),
        ("InvalidFiles", slice("[]*build.File", files.invalid)),
        ("UnknownFiles", slice("[]*build.File", files.unknown)),
        ("User", Data::Bool(user)),
        ("Files", slice("[]*ast.File", syntax)),
        ("PkgName", text(pkg)),
        ("ImportPath", text(&import)),
        ("CanonicalID", text(if build.is_none() { arg } else { "" })),
        ("Imports", slice("[]*build.Instance", imports)),
        (
            "Err",
            error(
                if inst.is_some() {
                    "*errors.posError"
                } else {
                    "*load.PackageError"
                },
                err.map(cuecue_load::LoadError::message),
            ),
        ),
        ("ResolutionErr", resolution),
        ("DisplayPath", text(display)),
        ("Module", text(&module)),
        ("ModuleVersion", module_version(&module)),
        ("ModuleFile", module_file(m)),
        ("Root", text(&root)),
        ("RootLoc", location(&root)),
        ("Dir", text(&dir)),
        ("DirLoc", location(&dir)),
        ("Incomplete", Data::Bool(inst.is_some_and(|i| i.incomplete))),
        (
            "ImportPaths",
            Data::Slice(
                "[]string",
                inst.map(|_| files.imports.keys().map(|k| text(k)).collect()),
            ),
        ),
        (
            "ImportPos",
            Data::TypedMap(
                "map[string][]token.Pos",
                inst.map(|_| {
                    files
                        .imports
                        .into_iter()
                        .map(|(key, points)| (key, slice("[]token.Pos", points)))
                        .collect()
                }),
            ),
        ),
        (
            "Deps",
            slice("[]string", paths.into_iter().map(Data::String).collect()),
        ),
        ("DepsErrors", Data::Slice("[]error", None)),
    ];
    o.methods = vec![
        ("ID", Method::Getter(text(&id))),
        ("LanguageVersion", Method::Getter(text(lang))),
        ("TargetLanguageVersion", Method::Getter(text(target))),
        (
            "Dependencies",
            Method::Getter(slice("[]*build.Instance", deps)),
        ),
        ("LookupImport", Method::String(lookup)),
        ("RelPath", Method::Object("*build.File", relative)),
        ("Abs", Method::String(abs)),
    ];
    o.into()
}
