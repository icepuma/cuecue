//! The build.Instance receiver of Go's add --list template.
use super::{
    Build, Env,
    syntax::{TokenFile, no_pos},
};
use cuecue_load::{File, FileKind, Instance};
use cuecue_registry::{Lit, ModFile, Version};
use cuecue_stdlib::template::{Argument, Data, Method, Object, Parameter};
use cuecue_stdlib::text::path::{self, Os};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

/// The Go loader appends these entries to a nil slice.
pub(super) fn slice(name: &'static str, values: Vec<Data>) -> Data {
    Data::Slice(name, (!values.is_empty()).then_some(values))
}

fn text(s: &str) -> Data {
    Data::String(s.to_owned())
}
pub(super) fn string<'a>(o: &'a Object, key: &str) -> &'a str {
    match o.field(key) {
        Some(Data::String(s)) => s,
        _ => "",
    }
}

fn string_arg<'a>(args: &'a [Argument<'_>]) -> Result<&'a str, String> {
    match args {
        [Argument::String(value)] => Ok(value),
        _ => Err("expected string".into()),
    }
}

fn abs(o: &Object, args: &[Argument<'_>]) -> Result<Data, String> {
    let p = string_arg(args)?;
    Ok(Data::String(if path::is_abs(p, Os::Unix) {
        p.to_owned()
    } else {
        path::join(&[string(o, "Root"), p], Os::Unix)
    }))
}

fn relative(o: &Object, args: &[Argument<'_>]) -> Result<Data, String> {
    let [Argument::Object(file)] = args else {
        return Err("runtime error: invalid memory address or nil pointer dereference".into());
    };
    let name = string(file, "Filename");
    Ok(Data::String(
        path::rel(string(o, "Root"), name, Os::Unix).unwrap_or_else(|_| name.to_owned()),
    ))
}

fn lookup(o: &Object, args: &[Argument<'_>]) -> Result<Data, String> {
    let name = string_arg(args)?;
    if let Some(Data::Slice(_, Some(deps))) = o.field("Imports") {
        for dep in deps {
            if let Data::Object(i) = dep
                && string(i, "ImportPath") == name
            {
                return Ok(dep.clone());
            }
        }
    }
    let mut missing = Object::new("*build.Instance");
    missing.nil = true;
    Ok(missing.into())
}

pub(super) fn location(s: &str) -> Data {
    let mut loc = Object::new("token.FSLoc");
    loc.display = Some(s.to_owned());
    loc.fields.push(("Path", text(s.trim_start_matches('/'))));
    loc.methods.push(("String", Method::Getter(text(s))));
    loc.methods
        .push(("IsZero", Method::Getter(Data::Bool(s.is_empty()))));
    loc.into()
}

fn message_object(name: &'static str, message: &str) -> Object {
    let mut err = Object::new(name);
    err.display = Some(message.into());
    err.methods.push(("Error", Method::Getter(text(message))));
    err
}

mod import_error;

fn error_message(message: &str) -> Data {
    let mut detail = message_object("errors.Message", message);
    detail.methods.push((
        "Msg",
        Method::Invalid(0, "second return value should be error; is []interface {}"),
    ));
    detail.into()
}

pub(super) fn error_object(name: &'static str, message: &str, pos: Data) -> Object {
    let mut err = message_object(name, message);
    if name == "*errors.errorString" {
        return err;
    }
    let msg = || Method::Invalid(0, "second return value should be error; is []interface {}");
    err.methods.extend([
        ("Position", Method::Getter(pos)),
        ("Path", Method::Getter(Data::Slice("[]string", None))),
        (
            "InputPositions",
            Method::Getter(Data::Slice("[]token.Pos", None)),
        ),
        ("Msg", msg()),
    ]);
    if name == "*errors.posError" {
        err.fields.push(("Message", error_message(message)));
    } else if name == "*errors.wrapped" {
        err.interfaces = &[("Cause", "error"), ("Unwrap", "error")];
        import_error::wrapped_methods(&mut err);
    } else if name == "load.excludeError" {
        // Go compares with its private errExclude sentinel, inaccessible to templates.
        err.methods.push((
            "Is",
            Method::Call(&[Parameter::Type("error")], |_, _| Ok(Data::Bool(false))),
        ));
    }
    err
}

fn source_pos(name: &str, file: &File, offset: u32) -> Data {
    let rel = cuecue_syntax::RelPos::of(&file.src, offset);
    TokenFile::new(name, file).position(cuecue_format::Pos::scanned(offset, rel.into(), false))
}

pub(super) fn nil_error() -> Data {
    let mut err = Object::new("errors.Error");
    err.nil = true;
    err.into()
}

fn error(name: &'static str, message: Option<&str>) -> Data {
    message.map_or_else(nil_error, |msg| error_object(name, msg, no_pos()).into())
}

fn build_file(name: &str, encoding: &str, src: Option<&str>, reason: Data) -> Data {
    let mut file = Object::new("*build.File");
    file.interfaces = &[("ExcludeReason", "errors.Error")];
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

fn module_version(path: &str, version: &str) -> Data {
    let mut mv = Object::new("module.Version");
    let base = cuecue_registry::split_path_version(path).0;
    let display = if version.is_empty() {
        path.to_owned()
    } else {
        format!("{base}@{version}")
    };
    mv.fields = vec![("path", text(path)), ("version", text(version))];
    mv.methods = vec![
        ("Path", Method::Getter(text(path))),
        ("String", Method::Getter(text(&display))),
        ("Version", Method::Getter(text(version))),
        (
            "BasePath",
            Method::Call(&[], |o, _| {
                let path = string(o, "path");
                if path.is_empty() {
                    return Err("broken invariant: failed to split version in \"\"".into());
                }
                Ok(text(cuecue_registry::split_path_version(path).0))
            }),
        ),
        ("IsValid", Method::Getter(Data::Bool(!path.is_empty()))),
        (
            "IsCanonical",
            Method::Getter(Data::Bool(
                !path.is_empty() && !matches!(version, "" | "none"),
            )),
        ),
        ("IsLocal", Method::Getter(Data::Bool(path == "local"))),
        (
            "Equal",
            Method::Call(&[Parameter::Type("module.Version")], |o, args| {
                let [Argument::Object(other)] = args else {
                    unreachable!()
                };
                Ok(Data::Bool(o.fields == other.fields))
            }),
        ),
        (
            "Compare",
            Method::Call(&[Parameter::Type("module.Version")], |o, args| {
                let [Argument::Object(other)] = args else {
                    unreachable!()
                };
                let order = string(o, "path").cmp(string(other, "path")).then_with(|| {
                    cuecue_registry::semver::compare(string(o, "version"), string(other, "version"))
                });
                Ok(Data::GoInt(order as i64))
            }),
        ),
    ];
    mv.display = Some(display);
    mv.into()
}

fn custom_data(value: &Lit) -> Data {
    match value {
        Lit::Null => Data::Null,
        Lit::Bool(b) => Data::Bool(*b),
        Lit::String(s) => text(s),
        Lit::Number(s) => {
            let number =
                cuecue_stdlib::text::strconv::parse_number(s).unwrap_or_else(|_| s.clone());
            let unsigned = s.trim_start_matches('-');
            if unsigned.starts_with("0x") || !s.contains(['.', 'e', 'E']) {
                if let Ok(i) = number.parse() {
                    return Data::Int(i);
                }
                if let Ok(i) = number.parse() {
                    return Data::BigInt(i);
                }
            }
            number.parse().map_or(Data::Null, Data::Float)
        }
        Lit::List(xs) => Data::List(xs.iter().map(custom_data).collect()),
        Lit::Struct(fields) => Data::Map(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), custom_data(v)))
                .collect(),
        ),
    }
}

fn read_module_file(root: &str, m: &cuecue_load::Module) -> (ModFile, bool) {
    let root = std::path::Path::new(root);
    let load = || {
        let bytes = std::fs::read(root.join("cue.mod/module.cue")).ok()?;
        let file = ModFile::parse_non_strict(&bytes, "cue.mod/module.cue").ok()?;
        // A dependency is loaded as published, without local overrides.
        if m.resolved_module.is_none()
            && let Ok(local) = std::fs::read_to_string(root.join("cue.mod/local-module.cue"))
        {
            let file =
                ModFile::parse_local(local.as_bytes(), "cue.mod/local-module.cue", &file).ok()?;
            let present = !file.deps.is_empty() || {
                let parsed = cuecue_syntax::parse_file(&local, cuecue_syntax::FileId(0));
                cuecue_load::Module::has_deps_field(&parsed.ast, &local)
            };
            return Some((file, present));
        }
        Some((file, m.declares_deps))
    };
    load().unwrap_or_else(|| {
        (
            ModFile {
                module: m.path.clone(),
                language: m.language_version.clone(),
                ..ModFile::default()
            },
            m.declares_deps,
        )
    })
}

fn module_file(m: Option<&(ModFile, bool)>) -> Data {
    let mut file = Object::new("*modfiledata.File");
    let Some((m, has_deps)) = m else {
        file.nil = true;
        return file.into();
    };
    let mut lang = Object::new("*modfiledata.Language");
    lang.nil = m.language.is_none();
    lang.fields
        .push(("Version", text(m.language.as_deref().unwrap_or_default())));
    let mut source = Object::new("*modfiledata.Source");
    source.nil = m.source.is_none();
    source
        .fields
        .push(("Kind", text(m.source.as_deref().unwrap_or_default())));
    source
        .methods
        .push(("Validate", Method::Getter(nil_error())));
    let deps = m.deps.iter().map(|(key, dep)| {
        let mut d = Object::new("*modfiledata.Dep");
        d.fields = vec![
            ("Version", text(&dep.version)),
            ("Default", Data::Bool(dep.default)),
            ("ReplaceWith", text(&dep.replace_with)),
        ];
        (key.clone(), d.into())
    });
    let custom = m.custom.as_ref().and_then(|v| match custom_data(v) {
        Data::Map(fields) => Some(fields),
        _ => None,
    });
    file.fields = vec![
        ("Module", text(&m.module)),
        ("Language", lang.into()),
        ("Source", source.into()),
        (
            "Deps",
            Data::TypedMap(
                "map[string]*modfiledata.Dep",
                has_deps.then(|| deps.collect()),
            ),
        ),
        (
            "Custom",
            Data::TypedMap("map[string]map[string]interface {}", custom),
        ),
    ];
    let versions = m
        .dep_versions()
        .iter()
        .map(|v| module_version(v.path(), v.version()))
        .collect();
    let defaults = m
        .default_major_versions()
        .into_iter()
        .map(|(k, v)| (k, Data::String(v)))
        .collect();
    let base = cuecue_registry::split_path_version(&m.module).0;
    let strict = m
        .deps
        .keys()
        .find(|k| !k.contains('@'))
        .map(|k| format!("no major version in {k:?}"));
    file.methods = vec![
        (
            "QualifiedModule",
            Method::Getter(Data::String(m.qualified_module())),
        ),
        ("ModuleRootPath", Method::Getter(text(base))),
        ("ModulePath", Method::Getter(text(base))),
        (
            "MajorVersion",
            Method::Getter(Data::String(m.major_version())),
        ),
        (
            "DepVersions",
            Method::Getter(slice("[]module.Version", versions)),
        ),
        (
            "DefaultMajorVersions",
            Method::Getter(Data::TypedMap("map[string]string", Some(defaults))),
        ),
        (
            "Init",
            Method::Getter(error("*errors.errorString", strict.as_deref())),
        ),
        ("InitNonStrict", Method::Getter(nil_error())),
        (
            "ModuleForImportPath",
            Method::Invalid(1, "second return value should be error; is bool"),
        ),
    ];
    file.into()
}

#[derive(Default)]
struct Cache {
    packages: HashMap<String, Data>,
    modules: HashMap<String, Data>,
}

#[derive(Default)]
struct Files {
    build: Vec<Data>,
    ignored: Vec<Data>,
    unknown: Vec<Data>,
    orphaned: Vec<Data>,
    invalid: Vec<Data>,
    parse_errors: Vec<Data>,
    imports: BTreeMap<String, Vec<Data>>,
}

impl Files {
    fn add(&mut self, env: &Env, f: &File) {
        let name = env.root.join(&f.path).display().to_string();
        self.build
            .push(build_file(&name, "cue", Some(&f.src), nil_error()));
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
                error_object(
                    kind,
                    reason,
                    source
                        .as_ref()
                        .and_then(|f| {
                            let ast = &f.parsed.ast;
                            ast[ast.file.attrs]
                                .iter()
                                .find(|a| a.name(&f.src) == "if")
                                .map(|a| source_pos(&name.to_string_lossy(), f, a.span.start))
                        })
                        .unwrap_or_else(no_pos),
                )
                .into(),
            ));
        }
        for f in &i.invalid_files {
            let name = env.root.join(&f.path).display().to_string();
            let file = TokenFile::new(&name, f);
            self.parse_errors
                .extend(super::syntax::parse_diagnostics(f, &file));
            // Go's fileProcessor.badFile saves the errors accumulated so far.
            // Each snapshot shares the individual errors with the instance.
            self.invalid.push(build_file(
                &name,
                "cue",
                Some(&f.src),
                errors(self.parse_errors.clone()),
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

// The context is shared by the root instance, all imports and NewInstance results.
const CONTEXT: usize = 0;
type References = Arc<Mutex<super::syntax::Table>>;

pub(super) struct View {
    pub data: Data,
    references: References,
}

impl View {
    pub(super) fn reference(&self, index: usize) -> Option<Data> {
        self.references
            .lock()
            .expect("reference table")
            .values
            .get(index)
            .cloned()
    }
}

#[derive(Clone, Copy)]
enum Origin<'a> {
    New(&'a str),
    Root(&'a Env, &'a Build),
    Import(&'a Env, &'a Instance, &'a str),
}

pub(super) fn view(env: &Env, build: &Build) -> View {
    let references = References::default();
    // The table owns the context, so NewInstance must hold a weak link.
    let table = Arc::downgrade(&references);
    let mut context = Object::new("*build.Context");
    context.bind(
        "NewInstance",
        &[Parameter::Type("string"), Parameter::Func("build.LoadFunc")],
        move |_, args| {
            let [Argument::String(dir), Argument::Nil] = args else {
                return Err("invalid build context arguments".into());
            };
            let refs = table.upgrade().expect("context belongs to a live view");
            Ok(instance(Origin::New(dir), &mut Cache::default(), &refs))
        },
    );
    references
        .lock()
        .expect("reference table")
        .values
        .push(context.into());
    let data = instance(Origin::Root(env, build), &mut Cache::default(), &references);
    View { data, references }
}

fn instance(origin: Origin<'_>, cache: &mut Cache, references: &References) -> Data {
    let (env, inst, build, arg) = match origin {
        Origin::New(_) => (None, None, None, ""),
        Origin::Root(env, b) => (Some(env), b.inst.as_ref(), Some(b), b.unresolved.as_str()),
        Origin::Import(env, i, path) => (Some(env), Some(i), None, path),
    };
    let mut o = Object::new("*build.Instance");
    o.interfaces = &[
        ("Err", "errors.Error"),
        ("ResolutionErr", "errors.Error"),
        ("Complete", "error"),
        ("AddFile", "error"),
        ("AddSyntax", "errors.Error"),
    ];
    let user = inst.is_some_and(|i| i.import_path.is_empty());
    let pkg = build.map_or_else(
        || inst.map_or("", |i| i.package.as_str()),
        |b| b.pkg_name.as_str(),
    );
    let pkg = if pkg == "_" { "" } else { pkg };
    let m = inst
        .and_then(|i| i.module.as_deref())
        .or_else(|| build.and_then(|b| b.module.as_deref()));
    let resolved = m
        .and_then(|m| m.resolved_module.as_deref())
        .and_then(|s| Version::parse(s).ok());
    let module = m.map_or_else(String::new, |m| {
        if let Some(v) = &resolved {
            return v.path().to_owned();
        }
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
    let (dir, root, file) = match origin {
        Origin::New(dir) => (dir.to_owned(), String::new(), module_file(None)),
        Origin::Root(env, _) | Origin::Import(env, ..) => {
            let dir =
                inst.map_or_else(String::new, |i| env.root.join(&i.dir).display().to_string());
            let root = m.map_or_else(
                || {
                    if inst.is_none() && arg.is_empty() {
                        env.root.join(&env.cwd).display().to_string()
                    } else {
                        dir.clone()
                    }
                },
                |m| {
                    env.root
                        .join(m.display_root.as_ref().unwrap_or(&m.root))
                        .display()
                        .to_string()
                },
            );
            let file = m.map_or_else(
                || module_file(None),
                |m| {
                    cache
                        .modules
                        .entry(root.clone())
                        .or_insert_with(|| module_file(Some(&read_module_file(&root, m))))
                        .clone()
                },
            );
            (dir, root, file)
        }
    };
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
    let display = inst.map_or(arg, |i| i.display_path.as_str());
    let mut files = Files::default();
    let complete = inst.filter(|i| user || i.invalid_files.is_empty());
    let (syntax, resolution) = env.zip(complete).map_or_else(
        || (Vec::new(), nil_error()),
        |(env, i)| {
            super::syntax::package(
                env,
                i,
                &mut references.lock().expect("reference table"),
                &mut files.imports,
            )
        },
    );

    let mut imports = Vec::new();
    if let Some((env, i)) = env.zip(inst) {
        for f in &i.files {
            files.add(env, f);
        }
        files.excluded(env, i);
        for (key, dep) in &i.imports {
            if !cache.packages.contains_key(key) {
                let child = instance(Origin::Import(env, dep, key), cache, references);
                cache.packages.insert(key.clone(), child);
            }
            imports.push(cache.packages[key].clone());
        }
    }
    let mut deps = Vec::new();
    let mut paths = BTreeSet::new();
    dependencies(&imports, &mut paths, &mut deps);
    let failure = inst.and_then(|i| i.import_error.as_deref());
    let err = match (build.and_then(|b| b.err.as_ref()), env, failure) {
        (None, _, _) => nil_error(),
        (Some(_), Some(env), Some(edge)) => {
            let pos = files.imports.get(&edge.path).and_then(|v| v.first());
            files
                .parse_errors
                .extend(import_error::render(env, edge, &import, pos));
            errors(files.parse_errors)
        }
        (Some(_), _, _) if !files.parse_errors.is_empty() => errors(files.parse_errors),
        (Some(e), _, _) => error(
            if inst.is_some() {
                "*errors.posError"
            } else {
                "*load.PackageError"
            },
            Some(&e.message_with_context()),
        ),
    };
    let (import_paths, mut import_pos) = import_data(complete.map(|_| files.imports));
    if failure.is_some() {
        import_pos = Data::TypedMap("map[string][]token.Pos", None);
        paths.clear();
    }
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
        ("Err", err),
        ("ResolutionErr", resolution),
        ("DisplayPath", text(display)),
        ("Module", text(&module)),
        (
            "ModuleVersion",
            module_version(&module, resolved.as_ref().map_or("", Version::version)),
        ),
        ("ModuleFile", file),
        ("Root", text(&root)),
        ("RootLoc", location(&root)),
        ("Dir", text(&dir)),
        ("DirLoc", location(if env.is_some() { &dir } else { "" })),
        ("Incomplete", Data::Bool(inst.is_some_and(|i| i.incomplete))),
        ("ImportPaths", import_paths),
        ("ImportPos", import_pos),
        (
            "Deps",
            slice("[]string", paths.into_iter().map(Data::String).collect()),
        ),
        ("DepsErrors", Data::Slice("[]error", None)),
    ];
    o.methods = vec![
        ("Context", Method::Reference(CONTEXT)),
        ("ReportError", Method::Invalid(1, "")),
        ("LanguageVersion", Method::Getter(text(lang))),
        ("TargetLanguageVersion", Method::Getter(text(target))),
        (
            "Dependencies",
            Method::Getter(slice("[]*build.Instance", deps)),
        ),
        (
            "LookupImport",
            Method::Call(&[Parameter::Type("string")], lookup),
        ),
        (
            "RelPath",
            Method::Call(&[Parameter::Type("*build.File")], relative),
        ),
        ("Abs", Method::Call(&[Parameter::Type("string")], abs)),
    ];
    let named = inst.is_some_and(|i| {
        i.files.iter().any(|f| {
            f.package
                .as_deref()
                .is_some_and(|p| !p.is_empty() && p != "_")
        })
    });
    mutation::bind(&mut o, references, lang, named, complete.is_some());
    o.into()
}

mod mutation;

fn import_data(imports: Option<BTreeMap<String, Vec<Data>>>) -> (Data, Data) {
    let paths = imports
        .as_ref()
        .map(|m| m.keys().map(|k| text(k)).collect());
    let positions = imports.map(|m| {
        m.into_iter()
            .map(|(key, points)| (key, slice("[]token.Pos", points)))
            .collect()
    });
    (
        Data::Slice("[]string", paths),
        Data::TypedMap("map[string][]token.Pos", positions),
    )
}

pub(super) fn getter<'a>(obj: &'a Object, name: &str) -> Option<&'a Data> {
    obj.methods.iter().find_map(|(key, m)| match m {
        Method::Getter(v) if *key == name => Some(v),
        _ => None,
    })
}

pub(super) fn errors(mut items: Vec<Data>) -> Data {
    if items.len() <= 1 {
        return items.pop().unwrap_or_else(nil_error);
    }
    let Data::Object(first) = &items[0] else {
        unreachable!()
    };
    let msg = format!(
        "{} (and {} more errors)",
        first.display.as_deref().unwrap_or_default(),
        items.len() - 1
    );
    let pos = getter(first, "Position").cloned().unwrap_or_else(no_pos);
    let mut err = error_object("errors.list", &msg, pos);
    for (name, method) in &mut err.methods {
        if matches!(*name, "Path" | "InputPositions")
            && let Some(v) = getter(first, name)
        {
            *method = Method::Getter(v.clone());
        }
    }
    err.elements = Some(items);
    err.methods.push((
        "Unwrap",
        Method::Call(&[], |o, _| Ok(Data::Slice("[]error", o.elements.clone()))),
    ));
    err.bind("Err", &[], |o, _| Ok(Data::Object(o.clone())));
    err.into()
}
