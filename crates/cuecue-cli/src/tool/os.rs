//! `tool/os` (Go's `pkg/tool/os`).

use cuecue::flow::{Data, Job, Position, Runner, TaskError};
use cuecue::{Context, Kind, Value};

/// `os.Getenv`: the environment variables named by the fields.
pub(super) struct Getenv;

impl Runner for Getenv {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut update = Vec::new();
        for (name, v) in ctx.struct_fields(task, false) {
            if name.starts_with('$') {
                continue;
            }
            if let Some(e) = ctx.value_err(v) {
                return Err(e);
            }
            validate_entry(ctx, &name, v)?;
            let Ok(s) = std::env::var(&name) else {
                update.push((name, Data::Null));
                continue;
            };
            let x = from_string(ctx, &name, &s, v)?;
            update.push((name, x));
        }
        Ok(Box::new(move || Ok(Some(Data::Struct(update)))))
    }
}

/// `os.Environ`: all environment variables.
pub(super) struct Environ;

impl Runner for Environ {
    fn start(&mut self, ctx: &mut Context, task: Value) -> Result<Job, TaskError> {
        let mut update: Vec<(String, Data)> = Vec::new();
        for (name, s) in std::env::vars() {
            let x = match ctx.lookup_field(task, &name) {
                Some(v) => from_string(ctx, &name, &s, v)?,
                None => Data::String(s),
            };
            update.push((name, x));
        }
        for (name, v) in ctx.struct_fields(task, false) {
            if name.starts_with('$') {
                continue;
            }
            if let Some(e) = ctx.value_err(v) {
                return Err(e);
            }
            validate_entry(ctx, &name, v)?;
            if !update.iter().any(|(n, _)| *n == name) {
                update.push((name, Data::Null));
            }
        }
        Ok(Box::new(move || Ok(Some(Data::Struct(update)))))
    }
}

fn validate_entry(ctx: &mut Context, name: &str, v: Value) -> Result<(), TaskError> {
    let k = ctx.incomplete_kind(v);
    let allowed = Kind::NUMBER | Kind::NULL | Kind::BOOL | Kind::STRING;
    if k.bits() & !allowed.bits() != 0 {
        let pos = ctx.pos(v);
        return Err(TaskError::at(
            pos,
            format!("invalid type {} for environment variable {name}", k.name()),
        ));
    }
    Ok(())
}

/// Go's `cli.ParseValue`: the value of environment variable `name` for the kinds `v`
/// allows.
fn from_string(ctx: &mut Context, name: &str, s: &str, v: Value) -> Result<Data, TaskError> {
    let k = ctx.incomplete_kind(v);
    let pos = ctx.pos(v);
    parse_value(pos, name, s, k)
}

fn parse_value(pos: Option<Position>, name: &str, s: &str, k: Kind) -> Result<Data, TaskError> {
    let mut alts: Vec<Data> = Vec::new();
    let mut single: Option<Data> = None;
    let mut errs = TaskError::default();
    if k.overlaps(Kind::NUMBER) {
        match number(s) {
            Err(e) => errs.append(TaskError::new(e).wrapf(
                pos,
                &format!("invalid number for injection tag {}", super::go_quote(name)),
            )),
            Ok(false) if !k.overlaps(Kind::FLOAT) => errs.append(TaskError::at(
                pos,
                format!(
                    "invalid int {} for injection tag {}",
                    super::go_quote(s),
                    super::go_quote(name)
                ),
            )),
            Ok(_) => alts.push(Data::Number(s.to_owned())),
        }
    }
    if k.overlaps(Kind::BOOL) {
        let t = s.trim();
        let b = match t {
            "1" | "t" | "T" | "true" | "TRUE" | "True" => Some(true),
            "0" | "f" | "F" | "false" | "FALSE" | "False" => Some(false),
            _ => None,
        };
        match b {
            None => errs.append(TaskError::at(
                pos,
                format!(
                    "invalid boolean {} for injection tag {}",
                    super::go_quote(t),
                    super::go_quote(name)
                ),
            )),
            Some(b) if !alts.is_empty() || k.overlaps(Kind::STRING) => alts.push(Data::Bool(b)),
            Some(b) => single = Some(Data::Bool(b)),
        }
    }
    if k.overlaps(Kind::STRING) {
        if alts.is_empty() {
            single = Some(Data::String(s.to_owned()));
        } else {
            alts.push(Data::String(s.to_owned()));
        }
    }
    match (alts.len(), single) {
        (0, Some(x)) => Ok(x),
        (1, _) => Ok(alts.remove(0)),
        (n, _) if n > 1 => Ok(Data::Or(alts)),
        _ if errs.is_empty() => Err(TaskError::at(
            pos,
            format!("invalid type for injection tag {}", super::go_quote(name)),
        )),
        _ => Err(errs),
    }
}

/// Whether `s` is a CUE number literal, and whether an integer (Go's `literal.ParseNum`;
/// as `cuecue-load` checks injected tags).
fn number(s: &str) -> Result<bool, String> {
    let text = format!("_x: {s}\n");
    let p = cuecue_syntax::parse_file(&text, cuecue_syntax::FileId(0));
    let ast = &p.ast;
    let ok_kind = |e: cuecue_syntax::ExprId| match ast[e].kind {
        cuecue_syntax::ExprKind::Int => Some(true),
        cuecue_syntax::ExprKind::Float => Some(false),
        _ => None,
    };
    if p.diagnostics.is_empty()
        && let [cuecue_syntax::Decl::Field(f)] = &ast[ast.file.decls]
    {
        let e = match ast[f.value].kind {
            cuecue_syntax::ExprKind::Unary {
                op: cuecue_syntax::UnaryOp::Neg | cuecue_syntax::UnaryOp::Pos,
                x,
            } => x,
            _ => f.value,
        };
        if ast[f.value].span.text(&text) == s
            && let Some(int) = ok_kind(e)
        {
            return Ok(int);
        }
    }
    Err(
        if s.starts_with(|c: char| c.is_ascii_digit() || c == '.' || c == '-' || c == '+') {
            format!("invalid number {s:?}")
        } else {
            format!("illegal number start {s:?}")
        },
    )
}
