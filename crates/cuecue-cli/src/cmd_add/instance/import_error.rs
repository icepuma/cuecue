//! Project the loader's failed import edges into Go's `build.Instance.Err`.
use super::super::syntax::{TokenFile, compare, parse_diagnostics, pos_string};
use super::{Env, error_message, error_object, getter, no_pos, slice, source_pos, text};
use cuecue_load::{ImportCause, ImportFailure};
use cuecue_stdlib::template::{Argument, Data, Method, Object, Parameter};

pub(super) fn render(
    env: &Env,
    failure: &ImportFailure,
    root: &str,
    root_pos: Option<&Data>,
) -> Vec<Data> {
    let mut positions = Vec::new();
    let mut edge = failure;
    let mut current = root_pos.cloned();
    let items = loop {
        let pos = current.take().unwrap_or_else(|| {
            let name = env.root.join(&edge.file.path).display().to_string();
            source_pos(&name, &edge.file, edge.offset)
        });
        positions.push(pos.clone());
        match &edge.cause {
            ImportCause::Import(next) => edge = next,
            ImportCause::Package(messages) => {
                let stack: Vec<_> = failure.package_stack(root).into_iter().map(text).collect();
                break messages
                    .iter()
                    .map(|msg| package_error(msg, &pos, stack.clone()))
                    .collect();
            }
            ImportCause::Cycle => {
                break vec![package_error(
                    "package import cycle not allowed",
                    &no_pos(),
                    Vec::new(),
                )];
            }
            ImportCause::Syntax(files) => {
                break files
                    .iter()
                    .flat_map(|file| {
                        let name = env.root.join(&file.path).display().to_string();
                        parse_diagnostics(file, &TokenFile::new(&name, file))
                    })
                    .collect();
            }
        }
    };
    // errors.Wrap distributes each import wrapper over all members of errors.list.
    items
        .into_iter()
        .map(|error| {
            positions
                .iter()
                .rev()
                .fold(error, |child, pos| wrap(pos, child))
        })
        .collect()
}

fn package_error(message: &str, pos: &Data, stack: Vec<Data>) -> Data {
    let Data::Object(p) = pos else { unreachable!() };
    let display = if pos == &no_pos() {
        message.to_owned()
    } else {
        format!("{}: {message}", pos_string(p))
    };
    let mut err = error_object("*load.PackageError", &display, pos.clone());
    let stack = slice("[]string", stack);
    set(&mut err, "Path", stack.clone());
    err.fields = vec![
        ("ImportStack", stack),
        ("Pos", pos.clone()),
        ("Message", error_message(message)),
        ("IsImportCycle", Data::Bool(false)),
    ];
    err.into()
}

fn set(obj: &mut Object, key: &str, value: Data) {
    let (_, method) = obj
        .methods
        .iter_mut()
        .find(|(k, _)| *k == key)
        .expect("error_object supplies the method");
    *method = Method::Getter(value);
}

fn wrap(pos: &Data, child: Data) -> Data {
    let Data::Object(obj) = &child else {
        unreachable!()
    };
    let detail = obj.display.as_deref().expect("error has a message");
    let message = format!("import failed: {detail}");
    let mut err = error_object("*errors.wrapped", &message, pos.clone());
    let path = getter(obj, "Path").expect("error has a path");
    set(&mut err, "Path", path.clone());
    set(&mut err, "InputPositions", positions(obj));
    err.methods.extend([
        ("Unwrap", Method::Getter(child.clone())),
        ("Cause", Method::Getter(child)),
    ]);
    err.into()
}

// cue/errors.Positions keeps the primary position first, then sorts and
// deduplicates all other positions. A cycle's leaf has no file.
fn positions(child: &Object) -> Data {
    let primary = getter(child, "Position").expect("error has a position");
    let mut inputs = match getter(child, "InputPositions") {
        Some(Data::Slice(_, Some(items))) => items.clone(),
        _ => Vec::new(),
    };
    inputs.retain(|p| p != primary);
    inputs.sort_by(|a, b| {
        let (Data::Object(a), Data::Object(b)) = (a, b) else {
            unreachable!()
        };
        compare(a, &[Argument::Object(b)])
    });
    inputs.dedup();
    if primary != &no_pos() {
        inputs.insert(0, primary.clone());
    }
    slice("[]token.Pos", inputs)
}

pub(super) fn wrapped_methods(err: &mut Object) {
    // Go forwards Is and As to the private *errors.posError underlying the
    // wrapper. Templates cannot obtain that pointer or a **errors.posError.
    err.methods.extend([
        (
            "Is",
            Method::Call(&[Parameter::Type("error")], |_, _| Ok(Data::Bool(false))),
        ),
        (
            "As",
            Method::Call(&[Parameter::Type("interface {}")], |_, args| {
                Err(match args {
                    [Argument::Nil] => "errors: target cannot be nil",
                    [Argument::Object(o)] if !o.nil && o.name.starts_with('*') => {
                        "errors: *target must be interface or implement error"
                    }
                    _ => "errors: target must be a non-nil pointer",
                }
                .into())
            }),
        ),
    ]);
}
