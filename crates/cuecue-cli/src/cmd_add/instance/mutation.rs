//! Changes made by build.Instance methods during template execution.
use super::super::syntax;
use super::{
    Argument, Data, Method, Object, Parameter, References, error_object, errors, getter, nil_error,
    no_pos, slice, string, text,
};
use std::sync::{Arc, Mutex};

struct State {
    files: Vec<Data>,
    pkg: String,
    named: bool,
    done: bool,
    incomplete: bool,
    err: Data,
    resolution: Data,
    paths: Data,
    positions: Data,
    refs: References,
}

impl State {
    fn append(&mut self, file: Data, user: bool) -> Data {
        let Data::Object(node) = &file else {
            unreachable!()
        };
        let Some(Data::String(pkg)) = getter(node, "PackageName") else {
            unreachable!()
        };
        if !pkg.is_empty() && pkg != "_" && !user {
            if !self.named {
                self.named = true;
                self.pkg.clone_from(pkg);
            } else if *pkg != self.pkg {
                let message = format!(
                    "package name {pkg:?} conflicts with previous package name {:?}",
                    self.pkg
                );
                let pos = getter(node, "Pos").cloned().unwrap_or_else(no_pos);
                return self.report(error_object("*errors.posError", &message, pos).into());
            }
        }
        self.files.push(file);
        nil_error()
    }

    fn report(&mut self, error: Data) -> Data {
        let mut items = Vec::new();
        for e in [&self.err, &error] {
            if let Data::Object(o) = e
                && !o.nil
            {
                if let Some(list) = &o.elements {
                    items.extend_from_slice(list);
                } else {
                    items.push(e.clone());
                }
            }
        }
        self.err = errors(items);
        error
    }

    fn complete(&mut self) -> Data {
        if !self.done {
            self.done = true;
            let mut imports = std::collections::BTreeMap::new();
            self.resolution = self
                .refs
                .lock()
                .expect("reference table")
                .resolve(&self.files, &mut imports);
            (self.paths, self.positions) = super::import_data(Some(imports));
            self.incomplete |= matches!(&self.err, Data::Object(e) if !e.nil);
        }
        self.err.clone()
    }
}

fn source_error(message: &str, cause: Object) -> Data {
    let cause: Data = cause.into();
    let mut err = error_object(
        "*errors.wrapped",
        &format!("error adding file: {message}"),
        no_pos(),
    );
    err.methods.extend([
        ("Unwrap", Method::Getter(cause.clone())),
        ("Cause", Method::Getter(cause)),
    ]);
    err.into()
}

fn invalid_source(ty: &str) -> Data {
    let message = format!("invalid source type {ty}");
    source_error(
        &message,
        super::message_object("*errors.errorString", &message),
    )
}

fn parse(name: &str, source: &Argument<'_>, lang: &str, refs: &References) -> Result<Data, Data> {
    let content = match source {
        Argument::String(s) => std::borrow::Cow::Borrowed(s.as_str()),
        Argument::Bytes(bytes) => String::from_utf8_lossy(bytes),
        Argument::Nil => {
            let bytes = std::fs::read(name).map_err(|e| {
                let why = crate::cmd_fix::io_why(&e);
                let op = if e.kind() == std::io::ErrorKind::IsADirectory {
                    "read"
                } else {
                    "open"
                };
                let message = format!("{op} {name}: {why}");
                let mut cause = super::message_object("*fs.PathError", &message);
                let errno: Data = super::message_object("syscall.Errno", &why).into();
                cause.fields = vec![
                    ("Op", text(op)),
                    ("Path", text(name)),
                    ("Err", errno.clone()),
                ];
                cause.methods.push(("Unwrap", Method::Getter(errno)));
                source_error(&message, cause)
            })?;
            std::borrow::Cow::Owned(String::from_utf8_lossy(&bytes).into_owned())
        }
        Argument::Other(ty) => return Err(invalid_source(ty)),
        Argument::Object(o) => return Err(invalid_source(o.name)),
        _ => unreachable!(),
    };
    syntax::added(
        name,
        &content,
        lang,
        &mut refs.lock().expect("reference table"),
    )
}

pub(super) fn bind(o: &mut Object, refs: &References, lang: &str, named: bool, done: bool) {
    let user = matches!(o.field("User"), Some(Data::Bool(true)));
    // The field list keeps Go declaration order for fmt. Move the
    // mutable values to the receiver shared by its methods.
    let mut take = |key| {
        let (_, value) = o
            .fields
            .iter_mut()
            .find(|(k, _)| *k == key)
            .expect("build instance field");
        std::mem::replace(value, Data::Null)
    };
    let Data::String(pkg) = take("PkgName") else {
        unreachable!()
    };
    let Data::Slice(_, files) = take("Files") else {
        unreachable!()
    };
    let state = Arc::new(Mutex::new(State {
        refs: refs.clone(),
        resolution: take("ResolutionErr"),
        paths: take("ImportPaths"),
        positions: take("ImportPos"),
        files: files.unwrap_or_default(),
        pkg,
        named,
        done,
        incomplete: matches!(take("Incomplete"), Data::Bool(true)),
        err: take("Err"),
    }));
    for name in [
        "Files",
        "PkgName",
        "Err",
        "Incomplete",
        "ResolutionErr",
        "ImportPaths",
        "ImportPos",
        "Complete",
        "ID",
    ] {
        let state = state.clone();
        o.bind(name, &[], move |o, _| {
            let mut s = state.lock().expect("build instance");
            Ok(match name {
                "Files" => slice("[]*ast.File", s.files.clone()),
                "PkgName" => text(&s.pkg),
                "Err" => s.err.clone(),
                "ResolutionErr" => s.resolution.clone(),
                "ImportPaths" => s.paths.clone(),
                "ImportPos" => s.positions.clone(),
                "Incomplete" => Data::Bool(s.incomplete),
                "Complete" => s.complete(),
                "ID" => {
                    let canonical = string(o, "CanonicalID");
                    let import = string(o, "ImportPath");
                    if !canonical.is_empty() {
                        text(canonical)
                    } else if !import.is_empty() {
                        text(import)
                    } else if s.pkg.is_empty() {
                        text("_")
                    } else {
                        Data::String(format!("{}:{}", string(o, "Module"), s.pkg))
                    }
                }
                _ => unreachable!(),
            })
        });
    }
    let syntax = state.clone();
    o.bind(
        "AddSyntax",
        &[Parameter::Type("*ast.File")],
        move |_, args| {
            let [Argument::Object(file)] = args else {
                return Err(
                    "runtime error: invalid memory address or nil pointer dereference".into(),
                );
            };
            Ok(syntax
                .lock()
                .expect("build instance")
                .append(Data::Object((*file).clone()), user))
        },
    );
    let lang = lang.to_owned();
    let refs = refs.clone();
    o.bind(
        "AddFile",
        &[Parameter::Type("string"), Parameter::Type("interface {}")],
        move |_, args| {
            let [Argument::String(name), source] = args else {
                unreachable!()
            };
            let parsed = parse(name, source, &lang, &refs);
            let mut s = state.lock().expect("build instance");
            Ok(match parsed {
                Ok(file) => s.append(file, user),
                Err(err) => s.report(err),
            })
        },
    );
}
