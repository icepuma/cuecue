//! Errors of workflow tasks and the value accessors tasks read their inputs with (Go's
//! `cue.Value.String`, `Bytes`, ... and `internal/task.Context`), with Go's messages,
//! paths and positions.

use cuecue_eval::{Bottom, Kind, Literal, Pos};

use crate::context::{Context, Value};
use crate::error::{Diagnostic, Error};

/// A source position of a value (Go's `token.Pos`), kept unrendered so errors can be
/// combined and sorted as Go does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position(pub(crate) Pos);

/// One error (Go's `errors.Error`): a path, a message, its own position and the input
/// positions.
#[derive(Clone, Debug)]
struct Part {
    path: Option<String>,
    msg: String,
    pos: Option<Pos>,
    inputs: Vec<Pos>,
    help: Option<String>,
    incomplete: bool,
    /// An error already rendered (from [`TaskError::from_error`]).
    rendered: Option<Diagnostic>,
}

/// The errors of a task (Go's `errors.Error`, a list). Render them with
/// [`Context::task_error`].
#[derive(Clone, Debug, Default)]
pub struct TaskError {
    parts: Vec<Part>,
    /// A CUE error (Go's `errors.Error`) rather than a plain Go error (`fmt.Errorf`, an OS
    /// error): a failed task reports it as is, not as `task failed: ...`.
    cue: bool,
}

impl TaskError {
    /// A plain Go error (`fmt.Errorf`, an OS error), not a CUE error.
    pub fn new(msg: impl Into<String>) -> TaskError {
        TaskError {
            cue: false,
            ..TaskError::at(None, msg)
        }
    }

    /// A CUE error at `pos`, if any (Go's `errors.Newf(pos, ...)`).
    pub fn at(pos: Option<Position>, msg: impl Into<String>) -> TaskError {
        TaskError {
            parts: vec![Part {
                path: None,
                msg: msg.into(),
                pos: pos.map(|p| p.0),
                inputs: Vec::new(),
                incomplete: false,
                help: None,
                rendered: None,
            }],
            cue: true,
        }
    }

    /// A CUE error at the first of `ps` with all of them as input positions (Go's
    /// `Position` and `InputPositions` of a cycle error).
    pub(crate) fn at_all(ps: &[Position], msg: String) -> TaskError {
        let mut e = TaskError::at(ps.first().copied(), msg);
        e.parts[0].inputs = ps.iter().map(|p| p.0).collect();
        e
    }

    /// Errors rendered by [`Context`] (such as [`Context::validate`]'s), as CUE errors.
    pub fn from_error(e: Error) -> TaskError {
        TaskError {
            parts: e
                .diagnostics
                .into_iter()
                .map(|d| Part {
                    path: Some(d.path.clone()),
                    msg: d.msg.clone(),
                    pos: None,
                    inputs: Vec::new(),
                    incomplete: d.incomplete,
                    help: None,
                    rendered: Some(d),
                })
                .collect(),
            cue: true,
        }
    }

    /// Whether this is a CUE error (Go's `errors.Error`).
    pub fn is_cue(&self) -> bool {
        self.cue
    }

    /// Go's `errors.Wrapf(err, pos, msg)`: `msg: err`, at `pos` if it is valid, with the
    /// positions of `err` as input positions.
    #[must_use]
    pub fn wrapf(self, pos: Option<Position>, msg: &str) -> TaskError {
        let parent = Part {
            path: None,
            msg: msg.to_owned(),
            pos: pos.map(|p| p.0),
            inputs: Vec::new(),
            incomplete: false,
            help: None,
            rendered: None,
        };
        self.wrapped_by(&parent)
    }

    /// Go's `errors.Wrap(parent, self)` for each error of the list.
    fn wrapped_by(self, parent: &Part) -> TaskError {
        TaskError {
            cue: true,
            parts: self
                .parts
                .into_iter()
                .map(|c| {
                    let mut inputs = parent.inputs.clone();
                    inputs.extend(c.pos);
                    inputs.extend(c.inputs);
                    Part {
                        path: parent.path.clone().or(c.path),
                        msg: match (parent.msg.as_str(), c.msg.as_str()) {
                            ("", m) | (m, "") => m.to_owned(),
                            (p, m) => format!("{p}: {m}"),
                        },
                        pos: parent.pos.or(c.pos),
                        inputs,
                        incomplete: c.incomplete,
                        help: c.help,
                        rendered: c.rendered,
                    }
                })
                .collect(),
        }
    }

    /// Go's `errors.Append`.
    pub fn append(&mut self, other: TaskError) {
        self.cue = other.cue || (self.cue && !self.parts.is_empty());
        self.parts.extend(other.parts);
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// Whether any error has a path (Go's `len(err.Path()) > 0` on the first error).
    pub(crate) fn has_path(&self) -> bool {
        self.parts
            .first()
            .is_some_and(|p| p.path.as_ref().is_some_and(|s| !s.is_empty()))
    }

    /// Go's `errors.Wrap(&taskError{path}, err)`: the error of a failed task at `path`
    /// unless it has a path of its own.
    pub(crate) fn with_path(self, path: String) -> TaskError {
        if self.has_path() {
            return self;
        }
        let parent = Part {
            path: Some(path),
            msg: String::new(),
            pos: None,
            inputs: Vec::new(),
            incomplete: false,
            help: None,
            rendered: None,
        };
        self.wrapped_by(&parent)
    }
}

impl Context {
    /// Renders task errors as `cue` prints them.
    pub fn task_error(&self, e: &TaskError) -> Error {
        Error {
            diagnostics: e
                .parts
                .iter()
                .map(|p| {
                    if let Some(d) = &p.rendered {
                        return d.clone();
                    }
                    let mut ps: Vec<Pos> = p.pos.into_iter().collect();
                    ps.extend(p.inputs.iter().filter(|&&x| Some(x) != p.pos));
                    Diagnostic {
                        path: p.path.clone().unwrap_or_default(),
                        msg: p.msg.clone(),
                        positions: self.positions_from(&ps, p.pos.is_some()),
                        primary: p.pos.is_some(),
                        help: p.help.clone(),
                        incomplete: p.incomplete,
                    }
                })
                .collect(),
        }
    }

    // Go's valueError.Path falls back to the requested value when the
    // underlying error has no path (for example an explicit _|_). An
    // unassigned path still belongs to the field that produced the error.
    fn push_bottom_part(&self, v: Value, origin: Value, b: &Bottom, out: &mut TaskError) {
        let path = match b.path.as_deref() {
            Some([]) => self.error_path(v),
            Some(p) => self.rt.path_string(p),
            None => self.error_path(origin),
        };
        let (pos, inputs) = match (b.primary, b.pos.split_first()) {
            (true, Some((p, rest))) => (Some(*p), rest.to_vec()),
            _ => (None, b.pos.clone()),
        };
        out.parts.push(Part {
            path: Some(path),
            msg: b.msg.clone(),
            pos,
            inputs,
            incomplete: b.is_incomplete(),
            help: b.suggestion().map(|name| format!("Did you mean {name}?")),
            rendered: None,
        });
        for c in &b.children {
            self.push_bottom_part(v, origin, c, out);
        }
    }

    /// The path of `v` as errors print it (`a.b.0`).
    pub(crate) fn error_path(&self, v: Value) -> String {
        self.rt.path_string(&self.path_labels(v))
    }

    /// Go's `Value.Pos`: the source node's position, or the last leaf
    /// expression with a position if no single source supplied the value.
    pub fn pos(&mut self, v: Value) -> Option<Position> {
        use cuecue_eval::ValueSource;
        let id = v.vertex(self.id);
        let src = match self.rt.value_source(id) {
            Some(ValueSource::Syntax(src)) => src,
            Some(ValueSource::Expression(file, expr)) => {
                let Some((_, _, ast)) = self.syntax_file(file) else {
                    return self.rt.position(id).map(Position);
                };
                return Some(Position(Pos {
                    file,
                    offset: ast[expr].span.start,
                }));
            }
            Some(ValueSource::BuiltinRange(_)) => return None,
            None => self
                .rt
                .leaf_conjuncts(id)
                .into_iter()
                .rev()
                .find_map(|c| c.expr)?,
        };
        Some(Position(Pos {
            file: src.file,
            offset: src.offset,
        }))
    }

    /// The position of the value `v` evaluated to (Go's `adt.Pos` of the evaluated value):
    /// a value without a type or scalar of its own is its bound or validator (`!=""`).
    fn value_pos(&mut self, v: Value) -> Option<Pos> {
        let id = v.vertex(self.id);
        self.rt
            .value_positions(id)
            .first()
            .copied()
            .or_else(|| self.rt.constraint_positions(id).first().copied())
    }

    /// Go's `Value.Err`: the error `v` evaluated to, if any.
    pub fn value_err(&mut self, v: Value) -> Option<TaskError> {
        self.value_err_at(v, v)
    }

    fn value_err_at(&mut self, v: Value, receiver: Value) -> Option<TaskError> {
        let (x, b) = self.rt.child_error(v.vertex(self.id))?;
        let mut out = TaskError {
            cue: true,
            ..TaskError::default()
        };
        self.push_bottom_part(receiver, self.id.value(x), &b, &mut out);
        Some(out)
    }

    /// Go's `Value.checkKind` after `Default`: an error unless `v` is a concrete value of
    /// a kind in `want`.
    pub(crate) fn check_kind(&mut self, v: Value, want: Kind) -> Result<Value, TaskError> {
        let selected = self.resolved_default(v);
        self.check_selected_kind(selected, want, selected)?;
        Ok(selected)
    }

    // Go's Default follows sharing even when no default is selected.
    // Keep the iterator parent when resolving a field below an alias.
    pub(crate) fn resolved_default(&mut self, v: Value) -> Value {
        let v = v.with_vertex(self.rt.resolved(v.vertex(self.id)));
        self.default(v).unwrap_or(v)
    }

    // Fields checks the selected value but wraps errors on its original
    // receiver. List and scalar accessors wrap them on the selected value.
    pub(crate) fn check_selected_kind(
        &mut self,
        v: Value,
        want: Kind,
        receiver: Value,
    ) -> Result<(), TaskError> {
        if let Some(err) = self.value_err_at(v, receiver) {
            return Err(err);
        }
        let id = v.vertex(self.id);
        let concrete = self.rt.kind(id);
        let k = if concrete == Kind::BOTTOM {
            self.incomplete_kind(v)
        } else {
            concrete
        };
        // Go's checkKind uses the evaluated value's own position. List
        // and struct vertices have no position, even when their literals do.
        let pos = if concrete == Kind::LIST || concrete == Kind::STRUCT {
            None
        } else if concrete == Kind::BOTTOM {
            self.value_pos(v)
        } else {
            // A scalar argument can come from an inline expression without
            // a field position. Use its own source in that case.
            self.value_pos(v)
                .filter(|p| !p.is_none())
                .or_else(|| self.rt.position(id))
                .or_else(|| self.rt.node_positions(id).first().copied())
        };
        let fail = |this: &Self, msg: String, incomplete: bool| TaskError {
            cue: true,
            parts: vec![Part {
                path: Some(this.error_path(receiver)),
                msg,
                pos,
                inputs: Vec::new(),
                incomplete,
                help: None,
                rendered: None,
            }],
        };
        if !k.overlaps(want) {
            let s = self.rt.format(id);
            return Err(fail(
                self,
                format!(
                    "cannot use value {s} (type {}) as {}",
                    k.name(),
                    want.name()
                ),
                false,
            ));
        }
        if concrete == Kind::BOTTOM {
            return Err(fail(self, format!("non-concrete value {}", k.name()), true));
        }
        Ok(())
    }

    /// Go's `Value.String`.
    pub fn value_string(&mut self, v: Value) -> Result<String, TaskError> {
        let v = self.check_kind(v, Kind::STRING)?;
        match self.literal(v) {
            Some(Literal::String(s)) => Ok(s),
            _ => Err(TaskError::new("not a string")),
        }
    }

    /// Go's `Value.Bytes`: bytes, or a string as bytes.
    pub fn value_bytes(&mut self, v: Value) -> Result<Vec<u8>, TaskError> {
        let v = self.check_kind(v, Kind::BYTES | Kind::STRING)?;
        match self.literal(v) {
            Some(Literal::Bytes(b)) => Ok(b),
            Some(Literal::String(s)) => Ok(s.into_bytes()),
            _ => Err(TaskError::new("not bytes")),
        }
    }

    /// Read bytes or UTF-8 text from the start of the selected value.
    /// Each reader owns its data and has an independent position.
    pub fn value_reader(&mut self, v: Value) -> Result<std::io::Cursor<Vec<u8>>, TaskError> {
        self.value_bytes(v).map(std::io::Cursor::new)
    }

    /// Go's `Value.Bool`.
    pub fn value_bool(&mut self, v: Value) -> Result<bool, TaskError> {
        let v = self.check_kind(v, Kind::BOOL)?;
        match self.literal(v) {
            Some(Literal::Bool(b)) => Ok(b),
            _ => Err(TaskError::new("not a bool")),
        }
    }

    /// Go's `Value.Int64`.
    pub fn value_int64(&mut self, v: Value) -> Result<i64, TaskError> {
        self.int64(v).map_err(TaskError::from_error)
    }

    /// Check that the selected default is null, as in Go's `Value.Null`.
    pub fn value_null(&mut self, v: Value) -> Result<(), TaskError> {
        self.check_kind(v, Kind::NULL).map(|_| ())
    }

    /// Whether `v` is `null` (Go's `Value.IsNull`).
    pub fn is_null(&mut self, v: Value) -> bool {
        matches!(self.literal(v), Some(Literal::Null))
    }

    /// The fields of struct `v` (Go's `Value.Fields()`): regular ones, and hidden ones
    /// with `hidden`; name and value.
    pub fn struct_fields(&mut self, v: Value, hidden: bool) -> Vec<(String, Value)> {
        self.rt
            .fields(v.vertex(self.id))
            .into_iter()
            .filter(|f| !f.optional && !f.required && !f.is_definition())
            .filter(|f| f.label.as_index().is_none() && (hidden || !f.is_hidden()))
            .map(|f| (f.name, self.child(v, f.value)))
            .collect()
    }

    /// The elements of list `v`, or why it is not a list (Go's `Value.List()`).
    pub fn value_list(&mut self, v: Value) -> Result<Vec<Value>, TaskError> {
        let v = self.check_kind(v, Kind::LIST)?;
        Ok(self.list_elements(v))
    }

    /// The regular fields of struct `v`, or why it is not a struct (Go's
    /// `Value.Fields()`).
    pub fn value_fields(&mut self, v: Value) -> Result<Vec<(String, Value)>, TaskError> {
        Ok(self
            .fields_with(v, &[])?
            .into_iter()
            .filter_map(|entry| match entry {
                crate::FieldEntry::Field(f) => Some((f.name, f.value)),
                crate::FieldEntry::Pattern(_) => None,
            })
            .collect())
    }

    /// The elements of list `v` (Go's `Value.List()`); empty if `v` is not a list.
    pub fn list_elements(&mut self, v: Value) -> Vec<Value> {
        if self.list_info(v).is_none() {
            return Vec::new();
        }
        self.rt
            .fields(v.vertex(self.id))
            .into_iter()
            .filter(|f| f.label.as_index().is_some())
            .map(|f| self.child(v, f.value))
            .collect()
    }

    /// The value of member `name` of builtin package `pkg` (`tool/exec`, `Run`).
    pub fn builtin(&mut self, pkg: &str, name: &str) -> Option<Value> {
        let id = self.rt.builtin_package(pkg)?;
        let root = self.id.value(self.rt.root(id));
        self.lookup_field(root, name)
    }

    /// The files the conjuncts of `v` are declared in, as positions show them
    /// (`./x_tool.cue`, `tool/exec`).
    pub fn conjunct_files(&mut self, v: Value) -> Vec<String> {
        let ps = self.rt.conjunct_positions(v.vertex(self.id));
        self.position_files(&ps)
    }

    /// The file the value of `v` is written in (Go's `Value.Pos().Filename()`).
    pub fn value_file(&mut self, v: Value) -> Option<String> {
        let Position(p) = self.pos(v)?;
        self.position_files(&[p]).pop()
    }

    fn position_files(&self, ps: &[Pos]) -> Vec<String> {
        ps.iter()
            .flat_map(|p| self.positions(&[*p]))
            .map(|s| {
                let mut it = s.rsplitn(3, ':');
                it.next();
                it.next();
                it.next().unwrap_or_default().to_owned()
            })
            .collect()
    }

    /// Go's `Value.Path().String()` of `v` (`a.b[0]`).
    pub fn path_string(&self, v: Value) -> String {
        self.rt.format_path(&self.path_labels(v))
    }
}

/// Go's `internal/task.Context`: reads the fields of a task value, collecting errors.
#[derive(Debug)]
pub struct TaskContext<'a> {
    pub ctx: &'a mut Context,
    /// The task value (Go's `Obj`).
    pub obj: Value,
    err: TaskError,
}

impl<'a> TaskContext<'a> {
    pub fn new(ctx: &'a mut Context, obj: Value) -> Self {
        TaskContext {
            ctx,
            obj,
            err: TaskError::default(),
        }
    }

    /// Field `name` of the task, if it exists (Go's `Obj.LookupPath`).
    pub fn field(&mut self, name: &str) -> Option<Value> {
        self.ctx.lookup_field(self.obj, name)
    }

    /// Go's `Context.Lookup`: field `name`, an error if it is missing or failed.
    pub fn lookup(&mut self, name: &str) -> Option<Value> {
        let Some(f) = self.field(name) else {
            let e = self.task_err(None, format!("could not find field {name:?}"), None);
            self.err.append(e);
            return None;
        };
        if let Some(e) = self.ctx.value_err(f) {
            self.err.append(e);
        }
        Some(f)
    }

    /// Go's `Context.String`.
    pub fn string(&mut self, name: &str) -> String {
        let f = self.field(name);
        match f.map(|f| self.ctx.value_string(f)) {
            Some(Ok(s)) => s,
            r => {
                self.fail(f, "invalid string argument", r.and_then(Result::err));
                String::new()
            }
        }
    }

    /// Go's `Context.Bytes`.
    pub fn bytes(&mut self, name: &str) -> Vec<u8> {
        let f = self.field(name);
        match f.map(|f| self.ctx.value_bytes(f)) {
            Some(Ok(b)) => b,
            r => {
                self.fail(f, "invalid bytes argument", r.and_then(Result::err));
                Vec::new()
            }
        }
    }

    /// Go's `Context.Int64`.
    pub fn int64(&mut self, name: &str) -> i64 {
        let f = self.field(name);
        match f.map(|f| self.ctx.value_int64(f)) {
            Some(Ok(i)) => i,
            r => {
                self.fail(f, "invalid integer argument", r.and_then(Result::err));
                0
            }
        }
    }

    fn fail(&mut self, f: Option<Value>, msg: &str, wrap: Option<TaskError>) {
        let e = self.task_err(f, msg.to_owned(), wrap);
        self.err.append(e);
    }

    /// Go's `taskError` wrapping `wrap`: at the task's position, with the path and the
    /// conjunct positions of field `f`.
    fn task_err(&mut self, f: Option<Value>, msg: String, wrap: Option<TaskError>) -> TaskError {
        let pos = self.ctx.pos(self.obj).map(|p| p.0);
        let (path, inputs) = match f {
            Some(f) => (
                self.ctx.error_path(f),
                self.ctx.rt.conjunct_positions(f.vertex(self.ctx.id)),
            ),
            None => (String::new(), Vec::new()),
        };
        let parent = Part {
            path: Some(path),
            msg,
            pos,
            inputs,
            incomplete: false,
            help: None,
            rendered: None,
        };
        match wrap {
            Some(w) => w.wrapped_by(&parent),
            None => TaskError {
                parts: vec![parent],
                cue: true,
            },
        }
    }

    /// The errors collected so far.
    pub fn err(&mut self) -> Option<TaskError> {
        (!self.err.is_empty()).then(|| std::mem::take(&mut self.err))
    }
}
