//! The builtin interface: how builtin packages, functions and validators are registered and
//! called. See `BUILTINS.md` for a guide to adding a package.
//!
//! A builtin is a pure Rust function over evaluated values:
//!
//! ```
//! use cuecue_eval::builtin::{Call, CallError, Package, Val};
//! use cuecue_eval::Kind;
//!
//! fn min_runes(c: &mut Call<'_>) -> Result<Val, CallError> {
//!     let s = c.string(0)?;
//!     let min = c.int(1)?;
//!     Ok(Val::bool(s.chars().count() as i64 >= min))
//! }
//!
//! let pkg = Package::new("strings")
//!     .validator("MinRunes", &[Kind::STRING, Kind::INT], min_runes);
//! assert_eq!(pkg.path(), "strings");
//! ```
//!
//! Arguments are checked against the declared parameter kinds and must be concrete unless the
//! function is registered with [`Package::raw_func`]. A function registered as a *validator*
//! (result kind `bool`) may be called with one argument fewer than it declares:
//! `strings.MinRunes(3)` is then a constraint, and unifying it with a value `v` calls
//! `MinRunes(v, 3)`; `false` becomes the error `invalid value "ab" (does not satisfy
//! strings.MinRunes(3))`. A validator with a single parameter can be used without a call at all
//! (`time.Duration`).

mod core;
mod lit;

pub use lit::Lit;

use std::fmt;
use std::sync::Arc;

use crate::engine::Engine;
use crate::error::{Bottom, ErrCode};
use crate::ir::{ArcType, ExprId, Pos};
use crate::kind::Kind;
use crate::label::Label;
use crate::num::Num;
use crate::store::{ConjExpr, Conjunct, VertexId};
use crate::value::Value;

/// Identifies a registered builtin function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FuncId(pub u32);

/// The implementation of a builtin (the stdlib's fast path: a plain function pointer).
pub type BuiltinFn = fn(&mut Call<'_>) -> Result<Val, CallError>;

/// A builtin with state, for host-registered packages.
pub type DynFn = Arc<dyn Fn(&mut Call<'_>) -> Result<Val, CallError> + Send + Sync>;

/// A builtin implementation: static or stateful.
#[derive(Clone)]
pub enum Imp {
    Static(BuiltinFn),
    Dyn(DynFn),
}

impl PartialEq for Imp {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Static(a), Self::Static(b)) => std::ptr::fn_addr_eq(*a, *b),
            (Self::Dyn(a), Self::Dyn(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for Imp {}

impl fmt::Debug for Imp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Imp::Static(_) => "Imp::Static",
            Imp::Dyn(_) => "Imp::Dyn",
        })
    }
}

impl Imp {
    pub(crate) fn call(&self, c: &mut Call<'_>) -> Result<Val, CallError> {
        match self {
            Imp::Static(f) => f(c),
            Imp::Dyn(f) => f(c),
        }
    }
}

/// How a builtin takes its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Concrete arguments of the declared kinds ([`Package::func`]).
    Concrete,
    /// Unchecked, possibly non-concrete arguments ([`Package::raw_func`]).
    Raw,
    /// Arguments as Go's `OpContext.value` gives them to a core builtin (`len`): defaults
    /// resolved and kinds checked, but scalars possibly non-concrete.
    Value,
    /// A `bool` function usable as a validator ([`Package::validator`]).
    Validator,
    /// A validator whose arguments are passed unchecked, possibly non-concrete
    /// ([`Package::raw_validator`]).
    RawValidator,
}

/// A builtin function.
#[derive(Clone, PartialEq, Eq)]
pub struct Func {
    /// Qualified name for messages, e.g. `strings.MinRunes` (or `len`).
    pub name: String,
    pub params: Vec<Kind>,
    pub result: Kind,
    /// Usable as a validator with one argument fewer.
    pub validator: bool,
    /// Arguments are passed as evaluated but possibly non-concrete values.
    pub raw: bool,
    /// Arguments may be non-concrete scalars ([`Mode::Value`]).
    pub value_args: bool,
    /// Defaults for trailing parameters (`path.Base(p)` means `path.Base(p, "unix")`).
    pub defaults: Vec<Const>,
    /// The strings the last parameter accepts, if restricted (`path`'s `os`).
    pub choices: Vec<&'static str>,
    /// The language version that added it, if later than the first (Go's `Builtin.Added`).
    pub added: Option<&'static str>,
    pub imp: Imp,
}

impl fmt::Debug for Func {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Func")
            .field("name", &self.name)
            .field("params", &self.params)
            .field("result", &self.result)
            .field("validator", &self.validator)
            .field("raw", &self.raw)
            .finish_non_exhaustive()
    }
}

/// A constant member of a builtin package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Const {
    Int(i64),
    /// An integer or decimal in CUE literal syntax (arbitrary precision).
    Number(&'static str, bool),
    Str(&'static str),
    Bool(bool),
}

#[derive(Clone, Debug)]
enum Member {
    Func(Func),
    Const(Const),
}

/// A builtin package: functions, validators, constants, and optionally CUE source that is
/// unified into the package (for definitions such as `list.Ascending`).
#[derive(Clone, Debug)]
pub struct Package {
    path: String,
    members: Vec<(String, Member)>,
    cue: Option<String>,
    /// `cue` is the text Go declares the package with, so positions in it are Go's.
    cue_positions: bool,
}

impl Package {
    pub fn new(path: impl Into<String>) -> Package {
        Package {
            path: path.into(),
            members: Vec::new(),
            cue: None,
            cue_positions: false,
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// The name used in messages: the full import path, like Go (`encoding/base64.Decode`).
    fn qualified(&self, name: &str) -> String {
        if self.path.is_empty() {
            name.to_owned()
        } else {
            format!("{}.{name}", self.path)
        }
    }

    /// Adds a function with any implementation and argument mode. The other `func` methods
    /// are shorthands for this one.
    #[must_use]
    pub fn func_with(
        mut self,
        name: &str,
        params: &[Kind],
        result: Kind,
        mode: Mode,
        imp: Imp,
    ) -> Self {
        let validator = matches!(mode, Mode::Validator | Mode::RawValidator);
        let f = Func {
            name: self.qualified(name),
            params: params.to_vec(),
            result: if validator { Kind::BOOL } else { result },
            validator,
            raw: matches!(mode, Mode::Raw | Mode::RawValidator),
            value_args: mode == Mode::Value,
            defaults: Vec::new(),
            choices: Vec::new(),
            added: None,
            imp,
        };
        self.members.push((name.to_owned(), Member::Func(f)));
        self
    }

    /// A function with concrete arguments of the given kinds.
    #[must_use]
    pub fn func(self, name: &str, params: &[Kind], result: Kind, imp: BuiltinFn) -> Self {
        self.func_with(name, params, result, Mode::Concrete, Imp::Static(imp))
    }

    /// A function whose arguments are passed unchecked (possibly non-concrete).
    #[must_use]
    pub fn raw_func(self, name: &str, params: &[Kind], result: Kind, imp: BuiltinFn) -> Self {
        self.func_with(name, params, result, Mode::Raw, Imp::Static(imp))
    }

    /// A validator whose arguments are passed unchecked (`list.MatchN`, `json.Validate`).
    #[must_use]
    pub fn raw_validator(self, name: &str, params: &[Kind], imp: BuiltinFn) -> Self {
        self.func_with(
            name,
            params,
            Kind::BOOL,
            Mode::RawValidator,
            Imp::Static(imp),
        )
    }

    /// Sets defaults for the trailing parameters of the function added last: with
    /// `params = [STRING, STRING]` and `defaults = [Const::Str("unix")]`, one argument suffices.
    #[must_use]
    pub fn defaults(mut self, defaults: &[Const]) -> Self {
        if let Some((_, Member::Func(f))) = self.members.last_mut() {
            f.defaults = defaults.to_vec();
        }
        self
    }

    /// Restricts the last parameter of the function added last to these strings, as a
    /// disjunction (`path`'s `os`: `cannot use "foo" as *"unix" | "windows" | … in argument 2`).
    /// With a default for that parameter, the first choice is marked as the default.
    #[must_use]
    pub fn choices(mut self, choices: &[&'static str]) -> Self {
        if let Some((_, Member::Func(f))) = self.members.last_mut() {
            f.choices = choices.to_vec();
        }
        self
    }

    /// Marks the function added last as added in language version `v`: files at an earlier
    /// version cannot refer to it.
    #[must_use]
    pub fn added(mut self, v: &'static str) -> Self {
        if let Some((_, Member::Func(f))) = self.members.last_mut() {
            f.added = Some(v);
        }
        self
    }

    /// A validator: a `bool` function whose first parameter is the validated value.
    #[must_use]
    pub fn validator(self, name: &str, params: &[Kind], imp: BuiltinFn) -> Self {
        self.func_with(name, params, Kind::BOOL, Mode::Validator, Imp::Static(imp))
    }

    /// A stateful function (host packages), e.g. a closure over host data.
    #[must_use]
    pub fn dyn_func(self, name: &str, params: &[Kind], result: Kind, mode: Mode, f: DynFn) -> Self {
        self.func_with(name, params, result, mode, Imp::Dyn(f))
    }

    #[must_use]
    pub fn constant(mut self, name: &str, c: Const) -> Self {
        self.members.push((name.to_owned(), Member::Const(c)));
        self
    }

    /// CUE source unified into the package value. It may refer to the package's builtins by
    /// name.
    #[must_use]
    pub fn cue(mut self, src: &str) -> Self {
        self.cue = Some(src.to_owned());
        self
    }

    /// Like [`Package::cue`], for source that is exactly the text Go declares the package
    /// with: positions in it are reported as `<import path>:line:col`, as `cue` does.
    #[must_use]
    pub fn cue_source(mut self, src: &str) -> Self {
        self.cue = Some(src.to_owned());
        self.cue_positions = true;
        self
    }
}

/// A registered package: path, members (name, value) and optional CUE source.
type PackageEntry = (String, Vec<(String, Value)>, Option<String>, bool);

/// All registered builtins.
#[derive(Debug, Default, Clone)]
pub struct Registry {
    funcs: Vec<Func>,
    packages: Vec<PackageEntry>,
    // Available by index to transferred graphs only. Importing a value must not
    // change the packages that later compilations resolve by name.
    imported: Vec<PackageEntry>,
}

impl Registry {
    /// A registry with the predeclared builtins (`len`, `close`, `and`, `or`, `div`, `mod`,
    /// `quo`, `rem`, `error`).
    pub fn with_core() -> Registry {
        let mut r = Registry::default();
        r.register(core::package());
        r
    }

    /// Registers a package (host packages included). A later package with the same path
    /// replaces the earlier one.
    pub fn register(&mut self, pkg: Package) {
        let mut members = Vec::new();
        for (name, m) in pkg.members {
            let v = match m {
                Member::Func(f) => Value::Func(self.push_func(f), None),
                Member::Const(c) => const_value(&c),
            };
            members.push((name, v));
        }
        self.packages.retain(|(p, ..)| *p != pkg.path);
        self.packages
            .push((pkg.path, members, pkg.cue, pkg.cue_positions));
    }

    pub(crate) fn push_func(&mut self, f: Func) -> FuncId {
        let id = FuncId(u32::try_from(self.funcs.len()).unwrap_or(u32::MAX));
        self.funcs.push(f);
        id
    }

    pub(crate) fn find_func(&self, f: &Func) -> Option<FuncId> {
        let i = self.funcs.iter().position(|other| other == f)?;
        Some(FuncId(u32::try_from(i).ok()?))
    }

    pub fn func(&self, id: FuncId) -> Option<&Func> {
        self.funcs.get(id.0 as usize)
    }

    /// Looks up a member function of a package (`""` for predeclared builtins).
    pub fn lookup(&self, path: &str, name: &str) -> Option<FuncId> {
        let (_, members, ..) = self.packages.iter().find(|(p, ..)| p == path)?;
        members.iter().find_map(|(n, v)| match v {
            Value::Func(id, _) if n == name => Some(*id),
            _ => None,
        })
    }

    pub(crate) fn package_index(&self, path: &str) -> Option<usize> {
        self.packages.iter().position(|(p, ..)| p == path)
    }

    fn package(&self, idx: usize) -> Option<&PackageEntry> {
        self.packages.iter().chain(&self.imported).nth(idx)
    }

    pub(crate) fn import_package(
        &mut self,
        src: &Self,
        idx: usize,
        members: Vec<(String, Value)>,
    ) -> usize {
        let (path, _, cue, positions) = src.package(idx).expect("registered package");
        let index = self.packages.len() + self.imported.len();
        self.imported
            .push((path.clone(), members, cue.clone(), *positions));
        index
    }

    pub(crate) fn package_members(&self, idx: usize) -> &[(String, Value)] {
        self.package(idx).map_or(&[], |p| &p.1)
    }

    pub(crate) fn package_cue(&self, idx: usize) -> Option<&str> {
        self.package(idx).and_then(|p| p.2.as_deref())
    }

    /// The import path and CUE source of package `idx` if positions in its source are
    /// reported (see [`Package::cue_source`]).
    pub(crate) fn package_source(&self, idx: usize) -> Option<(&str, &str)> {
        let p = self.package(idx).filter(|p| p.3)?;
        Some((&p.0, p.2.as_deref()?))
    }

    /// Go's `BuiltinPackagePath` accepts only unambiguous base names.
    pub(crate) fn builtin_path(&self, name: &str) -> Option<&str> {
        let mut paths = self
            .packages
            .iter()
            .map(|(path, ..)| path.as_str())
            .filter(|path| path.rsplit('/').next() == Some(name));
        let path = paths.next()?;
        paths.next().is_none().then_some(path)
    }

    pub fn has_package(&self, path: &str) -> bool {
        self.package_index(path).is_some()
    }
}

pub(crate) fn const_value(c: &Const) -> Value {
    match c {
        Const::Int(i) => Value::int(*i),
        Const::Number(s, float) => {
            let _ = float;
            match crate::num::parse_literal(s) {
                Ok(n) => Value::Num(n),
                Err(_) => Value::bottom(Bottom::eval(format!("invalid constant {s}"))),
            }
        }
        Const::Str(s) => Value::str(s),
        Const::Bool(b) => Value::Bool(*b),
    }
}

/// An error returned by a builtin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallError {
    pub msg: String,
    /// The error may go away when arguments become more concrete.
    pub incomplete: bool,
    /// The error code of a failed argument, preserved through the call wrapper.
    pub code: ErrCode,
    /// Report the message as is, without the `error in call to F:` prefix.
    pub raw: bool,
    /// Further errors reported with this one (each failed disjunct, every error found by
    /// [`Call::check_final`]); prefixed like it.
    pub children: Vec<CallError>,
    /// Where the error arose, for an error taken from a value ([`Call::check_final`]).
    pub pos: Vec<crate::ir::Pos>,
    /// For an error listed on its own (Go's `AddBottom` of a `Validate` error): its path
    /// within the value checked, which follows the path of the field holding the call.
    pub path: Option<Vec<Label>>,
    /// Made by [`Call::final_errors`]'s check itself rather than an error the value already
    /// had (Go's `Validate` makes it with `ctx.Newf`, at the call).
    pub at_call: bool,
    /// The first position is the source of an existing error.
    pub primary: bool,
}

impl CallError {
    pub fn new(msg: impl Into<String>) -> CallError {
        CallError {
            msg: msg.into(),
            incomplete: false,
            code: ErrCode::Eval,
            raw: false,
            children: Vec::new(),
            pos: Vec::new(),
            path: None,
            at_call: false,
            primary: false,
        }
    }

    pub fn incomplete(msg: impl Into<String>) -> CallError {
        CallError {
            incomplete: true,
            ..Self::new(msg)
        }
    }

    /// An error reported verbatim.
    pub fn raw(msg: impl Into<String>) -> CallError {
        CallError {
            raw: true,
            ..Self::new(msg)
        }
    }

    /// The error, reported at `p` too.
    #[must_use]
    pub fn at(mut self, p: Pos) -> CallError {
        self.at_all(&[p]);
        self
    }

    /// Adds positions to report the error at.
    pub fn at_all(&mut self, ps: &[Pos]) {
        for &p in ps {
            if !p.is_none() && !self.pos.contains(&p) {
                self.pos.push(p);
            }
        }
    }

    /// An error value as a builtin error, with its positions and the errors folded into it.
    /// Like any error of a builtin, it is reported in a call as `error in call to F: ...`
    /// (Go wraps every error a builtin returns).
    pub fn from_bottom(b: &Bottom) -> CallError {
        Self::from_bottom_in(b, None)
    }

    /// Validation reports paths relative to the checked value. Ordinary calls
    /// wrap their errors at the call site and do not expose argument paths.
    fn from_bottom_in(b: &Bottom, root: Option<&[Label]>) -> CallError {
        CallError {
            msg: b.msg.clone(),
            incomplete: b.is_incomplete(),
            code: b.code,
            raw: false,
            pos: b.pos.clone(),
            path: root.and_then(|r| b.path.as_deref()?.strip_prefix(r).map(<[_]>::to_vec)),
            at_call: false,
            primary: b.primary,
            children: b
                .children
                .iter()
                .map(|c| Self::from_bottom_in(c, root))
                .collect(),
        }
    }
}

/// A value passed to or returned from a builtin. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Val(pub(crate) Value);

impl Val {
    pub fn null() -> Val {
        Val(Value::Null)
    }
    pub fn bool(b: bool) -> Val {
        Val(Value::Bool(b))
    }
    pub fn int(i: i64) -> Val {
        Val(Value::int(i))
    }
    /// A number (its kind says `int` or `float`).
    pub fn num(n: Num) -> Val {
        Val(Value::Num(n))
    }
    pub fn string(s: impl AsRef<str>) -> Val {
        Val(Value::str(s.as_ref()))
    }
    pub fn bytes(b: &[u8]) -> Val {
        Val(Value::Bytes(Arc::from(b)))
    }
    /// The value of a vertex (an argument or a value reached from one), as is: an error
    /// stays the same error.
    pub fn vertex(v: VertexId) -> Val {
        Val(Value::Vertex(v))
    }
    /// `_`
    pub fn top() -> Val {
        Val(Value::Top)
    }
    /// A kind constraint such as `int`.
    pub fn kind(k: Kind) -> Val {
        Val(Value::Basic(k))
    }
}

/// A builtin invocation: typed access to the arguments and constructors for results.
pub struct Call<'a> {
    pub(crate) eng: &'a mut Engine,
    /// Call site for values created under file-local experiments.
    pub(crate) pos: Pos,
    pub(crate) args: Vec<Value>,
    /// Source positions of the arguments given (defaults have none).
    pub(crate) arg_pos: Vec<Pos>,
    pub(crate) name: String,
    /// Go's `OpContext` errors shared by the checks on one value.
    pub(crate) validation: Option<(crate::store::CloseCtx, &'a mut Vec<Arc<Bottom>>)>,
    /// The argument expressions of a CUE call or a validator with schema arguments.
    pub(crate) exprs: Vec<ExprId>,
    /// The environment of [`Call::exprs`].
    pub(crate) env: crate::store::EnvId,
}

impl fmt::Debug for Call<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Call").field("name", &self.name).finish()
    }
}

impl Call<'_> {
    /// Check cancellation and the host's list limit before allocating elements.
    pub fn check_list_size(&mut self, len: usize) -> Result<(), CallError> {
        self.eng
            .check_host_limits()
            .and_then(|()| self.eng.check_list_size(len))
            .map_err(|err| CallError::from_bottom(&err))
    }

    /// Check cancellation and the host's byte limit before allocating a string.
    pub fn check_string_size(&mut self, bytes: usize) -> Result<(), CallError> {
        self.eng
            .check_host_limits()
            .and_then(|()| self.eng.check_string_size(bytes))
            .map_err(|err| CallError::from_bottom(&err))
    }

    /// Number of arguments.
    pub fn len(&self) -> usize {
        self.args.len()
    }

    pub fn is_empty(&self) -> bool {
        self.args.is_empty()
    }

    /// The qualified name of the builtin being called.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the builtin runs as a validator (`"ab" & strings.MinRunes(3)`) rather than
    /// being called directly; validators may explain a failure instead of returning `false`.
    pub fn in_validator(&self) -> bool {
        self.validation.is_some()
    }

    /// Go's `OpContext.NewInt64` returns any pending errors and clears the context.
    fn new_int(&mut self, n: i64) -> Val {
        if let Some((_, errors)) = &mut self.validation
            && let Some(err) = errors.drain(..).reduce(crate::error::combine)
        {
            return Val(Value::Bottom(err));
        }
        Val::int(n)
    }

    /// `OpContext.AddBottom` records an error separately from the validator result.
    fn add_bottom(&mut self, error: CallError) {
        if let Some((_, errors)) = &mut self.validation {
            let b = Engine::call_error(&self.name, error, self.pos, true, self.eng.validator_src);
            errors.push(b.arc());
        }
    }

    /// Runs `f` with the evaluator as a [`Runtime`](crate::Runtime) and the arguments as
    /// vertices of it, so that a host builtin can inspect them with the embedding API (Go's
    /// builtins get `cue.Value`s). The runtime is the call's own engine, lent for the
    /// duration of `f`.
    pub fn with_runtime<R>(&mut self, f: impl FnOnce(&mut crate::Runtime, &[VertexId]) -> R) -> R {
        let args: Vec<VertexId> = self
            .args
            .clone()
            .into_iter()
            .map(|a| self.eng.value_vertex(a))
            .collect();
        self.lend_runtime(|rt| f(rt, &args))
    }

    /// Inspect one value, such as a document from a stream, in the call's runtime.
    pub fn with_value_runtime<R>(
        &mut self,
        v: &Val,
        f: impl FnOnce(&mut crate::Runtime, VertexId) -> R,
    ) -> R {
        let id = self.eng.value_vertex(v.0.clone());
        self.lend_runtime(|rt| f(rt, id))
    }

    fn lend_runtime<R>(&mut self, f: impl FnOnce(&mut crate::Runtime) -> R) -> R {
        let lent = Engine::new(Arc::clone(&self.eng.registry));
        let mut rt = crate::Runtime::from_engine(std::mem::replace(self.eng, lent));
        let r = f(&mut rt);
        *self.eng = rt.into_engine();
        r
    }

    /// CUE syntax for a value, for messages.
    pub fn format(&mut self, v: &Val) -> String {
        self.eng.fmt_value(&v.0)
    }

    /// A failed validator returns false when called as a function. Otherwise
    /// report the value and its source positions. As in Go's `NewPosf`, the
    /// fields of the value can still change while validation finishes.
    pub fn validation_failure(&mut self, value: &Val, detail: String) -> Val {
        use crate::error::{Message, MessageArg};

        if !self.in_validator() {
            return Val::bool(false);
        }
        let mut error =
            Bottom::eval(format!("{} {detail}", self.format(value))).at_all(&self.positions(value));
        if let Value::Vertex(w) = value.0 {
            let w = self.eng.store.deref(w);
            error.deferred().message = Some(Message {
                start: 0,
                format: b"%v %s".to_vec(),
                args: vec![
                    MessageArg::Vertex(self.eng.message_value(w)),
                    MessageArg::Scalar(detail.into_bytes()),
                ],
            });
        }
        Val(Value::bottom(error))
    }

    /// Whether a list or struct is open (`[...]`, `{...}`, not closed by a definition):
    /// more elements or fields could still be added.
    pub fn is_open(&mut self, v: &Val) -> bool {
        let Value::Vertex(w) = self.eng.concrete(&v.0) else {
            return false;
        };
        self.eng.expand(w);
        let w = self.eng.store.deref(w);
        let x = self.eng.store.v(w);
        if x.is_list {
            x.list_open
        } else {
            x.is_struct && !x.allowed().iter().any(|a| self.eng.groups.active(a.group))
        }
    }

    /// Where argument `i` came from (Go's `Pos` of the argument value), for errors about it.
    pub fn arg_pos(&self, i: usize) -> Pos {
        self.arg_pos.get(i).copied().unwrap_or(Pos::NONE)
    }

    /// The positions Go reports for a value named in an error (a list element, a field):
    /// those of a list or struct's conjuncts and of its scalar.
    pub fn positions(&mut self, v: &Val) -> Vec<Pos> {
        match v.0 {
            Value::Vertex(w) => {
                let w = self.eng.store.deref(w);
                self.eng.node_positions(w)
            }
            _ => Vec::new(),
        }
    }

    /// Whether a struct may still gain fields as Go's `pkg.Struct` sees it: it is open
    /// (`IsOpen`, which counts pattern constraints), or the number of its optional and
    /// required fields (`NumConstraintFields`).
    pub fn struct_growth(&mut self, v: &Val) -> (bool, usize) {
        let open = self.is_open(v);
        let Value::Vertex(w) = self.eng.concrete(&v.0) else {
            return (open, 0);
        };
        let w = self.eng.store.deref(w);
        let x = self.eng.store.v(w);
        let patterns = !x.patterns().is_empty();
        let n = (x.arcs.iter())
            .filter(|&&a| {
                let ax = self.eng.store.v(a);
                ax.label.is_regular() && ax.arc_type != crate::ir::ArcType::Member
            })
            .count();
        (open || patterns, n)
    }

    /// Argument `i` as is.
    pub fn arg(&self, i: usize) -> Val {
        Val(self.args.get(i).cloned().unwrap_or(Value::Top))
    }

    /// Go's `CallCtxt.Schema` completes the input before unification.
    /// The schema may still contain non-concrete constraints.
    pub fn schema(&mut self, i: usize) -> Val {
        // BuiltinCallContext.Arg evaluates the source in the active cycle
        // context, then uses the argument narrowed by the caller's signature.
        let source = i
            .checked_sub(usize::from(self.in_validator()))
            .and_then(|index| self.exprs.get(index))
            .map(|&expr| self.eng.eval_operand(expr, self.env));
        let v = match self.args.get(i).cloned().or(source).unwrap_or(Value::Top) {
            Value::Vertex(v) => v,
            value => {
                // value.Make wraps a scalar in a root conjunct. Encode finalizes
                // that root in a separate context whose statistics are discarded.
                let pos = self.arg_pos(i);
                let env = self.eng.root_env();
                let v = self.eng.temp_vertex(ConjExpr::Value(value, pos), env);
                self.eng.stat_detached(v);
                v
            }
        };
        self.eng.finalize_schema(v);
        Val(Value::Vertex(v))
    }

    /// The kind of a value (`Kind::TOP` if not yet known).
    pub fn kind_of(&mut self, v: &Val) -> Kind {
        let c = self.eng.concrete(&v.0);
        self.eng.kind_of(&c)
    }

    /// Whether a value is concrete (recursively for structs and lists).
    /// Whether `v` can no longer become more specific (Go's `adt.IsFinal`): a concrete
    /// scalar, an error other than an incomplete one, or a closed struct or list whose regular
    /// fields are all present and final.
    pub fn is_final(&mut self, v: &Val) -> bool {
        self.eng.is_final(&v.0)
    }

    pub fn is_concrete(&mut self, v: &Val) -> bool {
        self.eng.is_concrete_deep(&v.0)
    }

    pub fn as_string(&mut self, v: &Val) -> Result<String, CallError> {
        match self.eng.concrete(&v.0) {
            Value::Str(s) => Ok(s.to_string()),
            other => Err(self.mismatch(&other, Kind::STRING)),
        }
    }

    pub fn as_bytes(&mut self, v: &Val) -> Result<Vec<u8>, CallError> {
        match self.eng.concrete(&v.0) {
            Value::Bytes(b) => Ok(b.to_vec()),
            Value::Str(s) => Ok(s.as_bytes().to_vec()),
            other => Err(self.mismatch(&other, Kind::BYTES)),
        }
    }

    pub fn as_bool(&mut self, v: &Val) -> Result<bool, CallError> {
        match self.eng.concrete(&v.0) {
            Value::Bool(b) => Ok(b),
            other => Err(self.mismatch(&other, Kind::BOOL)),
        }
    }

    /// Any number.
    pub fn as_num(&mut self, v: &Val) -> Result<Num, CallError> {
        match self.eng.concrete(&v.0) {
            Value::Num(n) => Ok(n),
            other => Err(self.mismatch(&other, Kind::NUMBER)),
        }
    }

    /// An integer of any size.
    pub fn as_big_int(&mut self, v: &Val) -> Result<cuecue_num::Int, CallError> {
        match self.eng.concrete(&v.0) {
            Value::Num(n) if n.is_int() => n
                .to_int()
                .ok_or_else(|| CallError::new(format!("cannot use {n} as int"))),
            other => Err(self.mismatch(&other, Kind::INT)),
        }
    }

    /// An integer that fits `i64`; larger ones are an error (use [`Call::as_big_int`]).
    pub fn as_int(&mut self, v: &Val) -> Result<i64, CallError> {
        match self.eng.concrete(&v.0) {
            Value::Num(n) if n.is_int() => crate::num::to_i64(&n)
                .ok_or_else(|| CallError::new(format!("int {n} overflows int"))),
            other => Err(self.mismatch(&other, Kind::INT)),
        }
    }

    /// The elements of a list.
    pub fn as_list(&mut self, v: &Val) -> Result<Vec<Val>, CallError> {
        let c = self.eng.concrete(&v.0);
        // Go's cue.Value.List finalizes the selected value before iteration.
        if let Value::Vertex(w) = c
            && self.eng.store.v(w).is_list
        {
            self.eng.finalize(w);
            if let Some((_, mut b)) = self.eng.fault(w) {
                self.eng.render_error(&mut b);
                return Err(CallError::from_bottom(&b));
            }
        }
        self.list_values(&c)
    }

    /// Core operations read the list shape without evaluating its elements.
    fn list_shape(&mut self, i: usize) -> Result<Vec<Val>, CallError> {
        let value = self.eng.concrete(&self.arg(i).0);
        self.list_values(&value)
    }

    fn list_values(&mut self, c: &Value) -> Result<Vec<Val>, CallError> {
        match self.eng.list_elems(c) {
            Some(elems) => Ok(elems.into_iter().map(|e| Val(Value::Vertex(e))).collect()),
            None => Err(self.mismatch(c, Kind::LIST)),
        }
    }

    /// Look up an actual member without evaluating its value. Optional and
    /// required declarations are constraints until a member supplies them.
    pub fn member(&mut self, v: &Val, name: &str) -> Result<Val, CallError> {
        let w = self.eng.value_vertex(v.0.clone());
        self.eng.expand(w);
        let label = Label::string(&mut self.eng.int, name);
        self.eng
            .store
            .arc(self.eng.store.deref(w), label)
            .filter(|&a| self.eng.store.v(a).arc_type == ArcType::Member)
            .map(|a| Val(Value::Vertex(a)))
            .ok_or_else(|| CallError::new(format!("field not found: {name}")))
    }

    /// Instantiate the struct from its original conjuncts with inputs in place
    /// before a comprehension can read them (Go's valueSorter.lessNew).
    pub fn bind_fields(&mut self, v: &Val, inputs: &[(&str, &Val)]) -> Val {
        let w = self.eng.value_vertex(v.0.clone());
        let w = self.eng.store.deref(w);
        let store = &mut self.eng.store;
        let x = store.v(w);
        let n = store.new_vertex(x.label, x.parent);
        store.vm(n).conjuncts = store.v(w).conjuncts.clone();
        store.vm(n).arc_type = ArcType::Member;
        for &(name, input) in inputs {
            let label = Label::string(&mut self.eng.int, name);
            let a = self.eng.store.push_arc(n, label);
            let source = self.eng.value_vertex(input.0.clone());
            let conjuncts = self.eng.store.v(source).conjuncts.clone();
            let x = self.eng.store.vm(a);
            x.arc_type = ArcType::Member;
            x.conjuncts = conjuncts;
        }
        Val(Value::Vertex(n))
    }

    /// The regular fields of a struct, in order.
    pub fn as_fields(&mut self, v: &Val) -> Result<Vec<(String, Val)>, CallError> {
        let c = self.eng.concrete(&v.0);
        match self.eng.struct_fields(&c) {
            Some(fields) => Ok(fields
                .into_iter()
                .map(|(l, a)| (l.name(&self.eng.int), Val(a)))
                .collect()),
            None => Err(self.mismatch(&c, Kind::STRUCT)),
        }
    }

    /// The number of regular, non-constraint fields of struct argument `i` (Go's
    /// `pkg.Struct.Len`).
    pub fn struct_len(&mut self, i: usize) -> Result<usize, CallError> {
        let v = self.arg(i);
        let c = self.eng.concrete(&v.0);
        self.eng
            .struct_len(&c)
            .ok_or_else(|| self.mismatch(&c, Kind::STRUCT))
    }

    /// Argument `i` as a string.
    pub fn string(&mut self, i: usize) -> Result<String, CallError> {
        let v = self.arg(i);
        self.as_string(&v)
    }

    pub fn bytes(&mut self, i: usize) -> Result<Vec<u8>, CallError> {
        let v = self.arg(i);
        self.as_bytes(&v)
    }

    pub fn bool(&mut self, i: usize) -> Result<bool, CallError> {
        let v = self.arg(i);
        self.as_bool(&v)
    }

    pub fn big_int(&mut self, i: usize) -> Result<cuecue_num::Int, CallError> {
        let v = self.arg(i);
        self.as_big_int(&v)
    }

    pub fn int(&mut self, i: usize) -> Result<i64, CallError> {
        let v = self.arg(i);
        if let Value::Num(n) = self.eng.concrete(&v.0)
            && n.is_int()
            && crate::num::to_i64(&n).is_none()
        {
            // Go: arguments counted from 0, the target type is `int`.
            return Err(CallError::new(format!(
                "int {n} overflows int in argument {i}"
            )));
        }
        self.as_int(&v)
    }

    pub fn num(&mut self, i: usize) -> Result<Num, CallError> {
        let v = self.arg(i);
        self.as_num(&v)
    }

    pub fn list(&mut self, i: usize) -> Result<Vec<Val>, CallError> {
        let v = self.arg(i);
        self.as_list(&v)
    }

    pub fn fields(&mut self, i: usize) -> Result<Vec<(String, Val)>, CallError> {
        let v = self.arg(i);
        self.as_fields(&v)
    }

    /// A list of strings.
    pub fn strings(&mut self, i: usize) -> Result<Vec<String>, CallError> {
        let l = self.list(i)?;
        l.iter().map(|v| self.as_string(v)).collect()
    }

    /// Go's cue.Value.Default selects the marked alternatives and closes
    /// lists with an explicit ellipsis. Other values keep their source.
    pub fn default_value(&mut self, value: Val) -> Val {
        let Value::Vertex(w) = value.0 else {
            return value;
        };
        let w = self.eng.store.deref(w);
        let x = self.eng.store.v(w);
        if x.is_disjunction {
            let mut values: Vec<_> = x
                .disjuncts()
                .iter()
                .filter(|d| d.mode == crate::kind::DefaultMode::Is)
                .map(|d| Val(d.value.clone()))
                .collect();
            for v in &mut values {
                *v = self.default_value(v.clone());
            }
            return match values.len() {
                0 => value,
                1 => values.remove(0),
                _ => self.disjunction(values),
            };
        }
        if x.list_open || x.has_choices() {
            // Use the evaluated alternative. Its original conjuncts would
            // schedule the whole disjunction again.
            let mut selected = x.clone();
            if selected.has_choices() {
                selected.conjuncts.clear();
            }
            if selected.list_open {
                selected.list_open = false;
                selected.extra().list_len =
                    Some(u32::try_from(selected.arcs.len()).unwrap_or(u32::MAX));
            }
            return Val::vertex(self.eng.store.push_vertex(selected));
        }
        value
    }

    /// Builds a list value.
    pub fn make_list(&mut self, elems: Vec<Val>) -> Val {
        let open = self.eng.prog.open_lists.contains(&self.pos.file);
        Val(self
            .eng
            .make_list(elems.into_iter().map(|v| v.0).collect(), open))
    }

    /// Builds a struct value with regular fields.
    pub fn make_struct(&mut self, fields: Vec<(String, Val)>) -> Val {
        Val(self
            .eng
            .make_struct(fields.into_iter().map(|(k, v)| (k, v.0)).collect()))
    }

    /// `v` as plain data: concrete, without validators or definitions (Go `ToDataAll`).
    /// Errors as for [`Call::check_final`].
    pub fn data(&mut self, v: &Val) -> Result<Val, CallError> {
        self.check_final(v)?;
        Ok(self.data_all(v))
    }

    /// Go's `toDataAllRec`: the regular fields and elements of a (valid) value, each leaf
    /// kept as the vertex it is so its positions stay.
    fn data_all(&mut self, v: &Val) -> Val {
        // Go's toDataAllBaseValue takes defaults at every level of the data.
        if let Value::Vertex(w) = v.0 {
            let x = self.eng.store.v(self.eng.store.deref(w));
            if x.is_disjunction {
                let mut terms = x.disjuncts().to_vec();
                let marked = terms.iter().any(|d| d.mode == crate::kind::DefaultMode::Is);
                if marked {
                    terms.retain(|d| d.mode == crate::kind::DefaultMode::Is);
                    if let [d] = terms.as_slice() {
                        return self.data_all(&Val(d.value.clone()));
                    }
                }
                let values = terms
                    .into_iter()
                    .map(|d| (self.data_all(&Val(d.value)), marked))
                    .collect();
                return self.disjunction_with_defaults(values);
            }
        }
        let k = self.kind_of(v);
        if k == Kind::STRUCT
            && let Ok(fields) = self.as_fields(v)
        {
            // A required field that is not present is not defined (Go's `IsDefined`).
            let fields = fields
                .into_iter()
                .filter(|(_, f)| !matches!(f.0, Value::Bottom(_)))
                .map(|(l, f)| (l, self.data_all(&f)))
                .collect();
            let d = self.make_struct(fields);
            // Go copies the vertex (`w := *v`), including its struct literals and
            // all leaf conjuncts used by appendNodePositions.
            if let (Value::Vertex(w), Value::Vertex(n)) = (&v.0, &d.0) {
                let w = self.eng.store.deref(*w);
                self.eng.store.vm(*n).pos = self.eng.node_positions(w);
                let structs = (self.eng.store.v(w).extra.as_ref())
                    .map_or_else(Vec::new, |e| e.structs.clone());
                if !structs.is_empty() {
                    self.eng.store.vm(*n).extra().structs = structs;
                }
            }
            return d;
        }
        if k == Kind::LIST
            && let Ok(elems) = self.as_list(v)
        {
            let elems = elems.iter().map(|e| self.data_all(e).0).collect();
            let open = if let Value::Vertex(w) = &v.0 {
                let x = self.eng.store.v(self.eng.store.deref(*w));
                x.extra.as_ref().is_none_or(|e| e.list_len.is_none())
            } else {
                false
            };
            return Val(self.eng.make_list(elems, open));
        }
        // A leaf is copied as data (`w := *v; w.isData = true`): its value alone, with the
        // positions of where it is written, unified in as a value rather than as a vertex.
        if let Value::Vertex(w) = &v.0 {
            let w = self.eng.store.deref(*w);
            let x = self.eng.store.v(w);
            if x.arcs.is_empty()
                && x.err.is_none()
                && !x.is_disjunction
                && (x.scalar.is_some()
                    || matches!(x.kind_expr, crate::store::KindExpr::Basic(_))
                        && x.constraints().is_empty())
            {
                let (scalar, kind, kind_pos, pos) = (
                    x.scalar.clone(),
                    x.kind,
                    x.kind_pos,
                    self.eng.node_positions(w),
                );
                let n = self.eng.store.new_vertex(Label::index(0), None);
                let nx = self.eng.store.vm(n);
                nx.arc_type = ArcType::Member;
                nx.scalar = scalar;
                nx.kind_pos = kind_pos;
                nx.kind = kind;
                nx.pos = pos;
                nx.status = crate::store::Status::Final;
                return Val(Value::Vertex(n));
            }
        }
        v.clone()
    }

    /// Whether `v` is a complete, valid value (Go `Validate` with `Final`): no errors,
    /// every regular field concrete and every required field (`a!`) present. The error is
    /// incomplete if `v` could still become valid.
    pub fn check_final(&mut self, v: &Val) -> Result<(), CallError> {
        Self::validation_result(self.final_errors(v))
    }

    fn validation_result(errs: Vec<CallError>) -> Result<(), CallError> {
        // Go's `Validate` reports every error; it is incomplete only if all are.
        let incomplete = errs.iter().all(|e| e.incomplete);
        let mut all = errs.into_iter().map(|e| CallError {
            incomplete,
            path: None,
            ..e
        });
        match all.next() {
            None => Ok(()),
            Some(mut first) => {
                first.children.extend(all);
                Err(first)
            }
        }
    }

    /// Every error of `v` final and concrete (Go's `Value.Validate(cue.Concrete(true))`),
    /// each with its path within `v`.
    pub fn final_errors(&mut self, v: &Val) -> Vec<CallError> {
        let cfg = crate::validate::Config {
            concrete: true,
            final_: true,
            ..Default::default()
        };
        // Value.Validate calls ValidateAll with v.ctx(). Only vertices
        // finalized here run their validators in this fresh context.
        let outer = std::mem::replace(&mut self.eng.value_validation, true);
        let errors = self.validate_with(v, cfg);
        self.eng.value_validation = outer;
        errors
    }

    /// Report errors within a schema, including failed expressions in definitions.
    /// Constraints and required fields do not have to be concrete.
    pub fn check_schema(&mut self, v: &Val) -> Result<(), CallError> {
        let cfg = crate::validate::Config {
            report_incomplete: true,
            first_only: true,
            ..Default::default()
        };
        match self.validate_with(v, cfg).into_iter().next() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Go's `Validate(c, v, finalCfg)` with `finalCfg = {ReportIncomplete, Final}`: the
    /// errors of `v`, incomplete ones included, and its required fields not present, without
    /// requiring concreteness; it stops after the first error. Each error has its path
    /// within `v`.
    pub fn validate_final(&mut self, v: &Val) -> Vec<CallError> {
        let cfg = crate::validate::Config {
            final_: true,
            report_incomplete: true,
            first_only: true,
            ..Default::default()
        };
        self.validate_with(v, cfg)
    }

    fn validate_with(&mut self, v: &Val, cfg: crate::validate::Config) -> Vec<CallError> {
        let w = self.eng.value_vertex(v.0.clone());
        let errs = self.eng.validate_all(w, cfg);
        let root = self.eng.path_of(w);
        errs.iter()
            .map(|e| CallError {
                path: Some(e.path.get(root.len()..).unwrap_or_default().to_vec()),
                at_call: e.made,
                ..CallError::from_bottom_in(&e.err, Some(&root))
            })
            .collect()
    }

    /// Like [`Call::check_final`] without requiring concreteness (Go `Validate(Final)` without
    /// `Concrete`): errors and missing required fields (`a!`) fail, non-concrete values pass.
    pub fn check_final_partial(&mut self, v: &Val) -> Result<(), CallError> {
        let cfg = crate::validate::Config {
            final_: true,
            ..Default::default()
        };
        Self::validation_result(self.validate_with(v, cfg))
    }

    /// Check all conflicts without requiring missing fields or concrete values.
    pub fn check_partial(&mut self, v: &Val) -> Result<(), CallError> {
        Self::validation_result(self.validate_with(v, crate::validate::Config::default()))
    }

    /// A bound `op v` (`op` one of `<`, `<=`, `>`, `>=`, `!=`, `=~`, `!~`); `_` for others.
    pub fn bound(&mut self, op: &str, v: &Val) -> Val {
        use crate::ir::BoundOp as B;
        let op = match op {
            "<" => B::Lt,
            "<=" => B::Le,
            ">" => B::Gt,
            ">=" => B::Ge,
            "!=" => B::Ne,
            "=~" => B::Match,
            "!~" => B::NotMatch,
            _ => return Val::top(),
        };
        Val(Value::Bound(op, Arc::new(v.0.clone())))
    }

    /// Unify each value in an independent scope, as in Go's adt.Unify.
    pub fn unify(&mut self, vals: Vec<Val>) -> Val {
        let result = self.conjunction(vals, true);
        if let Value::Vertex(v) = result.0 {
            self.eng.finalize(v);
        }
        result
    }

    /// The and builtin returns a conjunction for the caller to schedule.
    /// Its terms participate in the caller's scope and cycle detection.
    fn conjunction(&mut self, vals: Vec<Val>, split: bool) -> Val {
        // Go's adt.Unify places the result at the caller's site. A schema
        // referring to an ancestor must keep that cycle on its conjuncts.
        let site = if self.validation.is_some() {
            self.args.first().and_then(|x| match x {
                Value::Vertex(v) => Some(*v),
                _ => None,
            })
        } else {
            self.eng.parked.last().map(|ctx| ctx.v)
        };
        let (label, parent) = site.map_or((crate::label::Label::index(0), None), |v| {
            let x = self.eng.store.v(v);
            (x.label, x.parent)
        });
        let v = self.eng.store.new_vertex(label, parent);
        let env = self.eng.root_env();
        self.eng.store.vm(v).arc_type = crate::ir::ArcType::Member;
        // Go's addConjuncts clears FromDef but retains the definition chain.
        let mut close = self.validation.as_ref().map_or_default(|(ctx, _)| *ctx);
        close.from_def = false;
        for x in vals {
            let mut close = close;
            if let Value::Vertex(w) = x.0 {
                if split {
                    close = self.eng.split_scope(v, close);
                }
                if self.eng.is_ancestor(self.eng.store.deref(w), v) {
                    close.cycle = crate::store::CycleType::Cyclic;
                }
            }
            self.eng.store.vm(v).conjuncts.push(Conjunct {
                expr: ConjExpr::value(x.0),
                env,
                close,
            });
        }
        if self.eng.store.v(v).conjuncts.is_empty() {
            return Val::top();
        }
        Val(Value::Vertex(v))
    }

    /// A validator value of a registered builtin with its extra arguments, e.g.
    /// `validator("time", "Format", vec![layout])` is `time.Format(layout)`. Unify it into a
    /// result (`c.unify(vec![v, validator])`) so failures are reported at the field.
    pub fn validator(&mut self, path: &str, name: &str, args: Vec<Val>) -> Result<Val, CallError> {
        let f = self
            .eng
            .registry
            .lookup(path, name)
            .filter(|&f| self.eng.registry.func(f).is_some_and(|x| x.validator))
            .ok_or_else(|| CallError::new(format!("no validator {path}.{name}")))?;
        Ok(Val(Value::Validator(Arc::new(
            crate::value::Validator::bare(f, args.into_iter().map(|v| v.0).collect()),
        ))))
    }

    /// A disjunction whose terms may be marked as defaults (`*null | _` is
    /// `[(null, true), (top, false)]`).
    pub fn disjunction_with_defaults(&mut self, vals: Vec<(Val, bool)>) -> Val {
        Val(self
            .eng
            .make_marked_disjunction(vals.into_iter().map(|(v, m)| (v.0, m)).collect()))
    }

    /// The disjunction of values (`or`); no defaults.
    pub fn disjunction(&mut self, vals: Vec<Val>) -> Val {
        Val(self
            .eng
            .make_disjunction(vals.into_iter().map(|v| v.0).collect()))
    }

    /// A value with closedness applied to its top level (`close`).
    pub fn close(&mut self, v: &Val) -> Val {
        let result = match self.literal_arg(0) {
            Some(e) => self.eng.close_expr(e, self.env, false),
            None => self.eng.close_value(&v.0, false),
        };
        if let (Value::Vertex(w), Value::Vertex(source)) = (&result, &v.0) {
            self.eng.store.vm(*w).extra().wrapped = Some(*source);
        }
        Val(result)
    }

    /// The scalar literal that supplied the argument, if it has a source
    /// spelling. Unlike a field in a struct, a scalar argument is passed
    /// directly, so references and unary plus retain the operand's source.
    pub fn arg_literal_text(&mut self, i: usize) -> Option<&str> {
        use crate::ir::{Ir, UnOp};

        let value = self.args.get(i)?;
        if !matches!(value, Value::Num(_) | Value::Str(_)) {
            return None;
        }
        let mut pending = vec![(*self.exprs.get(i)?, self.env)];
        let mut seen = crate::hash::FxSet::default();
        while let Some((e, env)) = pending.pop() {
            match (self.eng.prog.ir(e), value) {
                (Ir::Num(a), Value::Num(b)) if a.compare(b).is_eq() => {
                    return self.eng.prog.lit_text(e);
                }
                (Ir::Str(a), Value::Str(b)) if a == b => return self.eng.prog.lit_text(e),
                (Ir::Unary { op: UnOp::Pos, x }, _) => pending.push((*x, env)),
                (Ir::Unify(a, b), _) => {
                    pending.push((*b, env));
                    pending.push((*a, env));
                }
                (Ir::Disjunction { elems, .. }, _) => {
                    pending.extend(
                        elems
                            .iter()
                            .rev()
                            .filter(|(_, marked)| *marked)
                            .map(|(e, _)| (*e, env)),
                    );
                }
                (
                    Ir::FieldRef { .. }
                    | Ir::Selector { .. }
                    | Ir::LetRef { .. }
                    | Ir::Index { .. }
                    | Ir::ValueRef { .. },
                    _,
                ) => {
                    let Ok(Some(v)) = self.eng.resolve(e, env) else {
                        continue;
                    };
                    let v = self.eng.store.deref(v);
                    if !seen.insert(v) {
                        continue;
                    }
                    let node = self.eng.store.v(v);
                    pending.extend(node.conjuncts.iter().rev().filter_map(|c| match c.expr {
                        ConjExpr::Expr(x) => Some((x, c.env)),
                        ConjExpr::Value(..) => None,
                    }));
                }
                _ => {}
            }
        }
        None
    }

    /// Argument `i` if it is written as a struct or list literal. Closing builtins close the
    /// literal itself, like Go's unevaluated `call.Value`: a comprehension in it reads the
    /// fields unified with the call.
    pub(crate) fn literal_arg(&self, i: usize) -> Option<ExprId> {
        let &e = self.exprs.get(i)?;
        matches!(
            self.eng.prog.ir(e),
            crate::ir::Ir::Struct(_) | crate::ir::Ir::List { .. }
        )
        .then_some(e)
    }

    fn mismatch(&mut self, got: &Value, want: Kind) -> CallError {
        if let Value::Bottom(b) = got {
            return CallError::from_bottom(b);
        }
        let k = self.eng.kind_of(got);
        if !self.eng.is_concrete_deep(got) && k.overlaps(want) {
            let s = self.eng.fmt_value(got);
            return CallError::incomplete(format!("non-concrete value {s}"));
        }
        let s = self.eng.fmt_value(got);
        CallError::new(format!(
            "cannot use {s} (type {}) as {}",
            k.name(),
            want.name()
        ))
    }
}

impl Engine {
    /// Turns a builtin error into a bottom value. Like Go's `finishCall`, an error of a call
    /// at `src` is wrapped as `error in call to F: ...`, reported at the call first and then
    /// at the error's own positions; a validator's error is not (the validator explains it),
    /// nor is a raw one.
    pub(crate) fn call_error(
        name: &str,
        e: CallError,
        src: Pos,
        validating: bool,
        validator_src: Pos,
    ) -> Bottom {
        let code = match (e.incomplete, e.code) {
            (true, ErrCode::Cycle) => ErrCode::Cycle,
            (true, _) => ErrCode::Incomplete,
            (false, ErrCode::Cycle | ErrCode::Incomplete) => ErrCode::Eval,
            (false, code) => code,
        };
        let wrap = !e.raw && !validating;
        let msg = if wrap {
            format!("error in call to {name}: {}", e.msg)
        } else {
            e.msg
        };
        let mut b = Bottom::new(code, msg);
        if wrap && !src.is_none() {
            b = b.at(src).primary();
        }
        b = b.at_all(&e.pos);
        b.primary |= e.primary;
        if !wrap && e.path.is_some() {
            b.deferred().relative = e.path;
        }
        if e.at_call && !validator_src.is_none() {
            b = b.first_at(validator_src).primary();
        }
        b.children = e
            .children
            .into_iter()
            .map(|child| {
                let child = CallError {
                    raw: e.raw,
                    ..child
                };
                Engine::call_error(name, child, src, validating, validator_src).arc()
            })
            .collect();
        b
    }

    /// The elements of a (concrete) list value.
    pub(crate) fn list_elems(&mut self, v: &Value) -> Option<Vec<VertexId>> {
        let Value::Vertex(w) = v else { return None };
        self.expand(*w);
        let w = self.store.deref(*w);
        if !self.store.v(w).is_list {
            return None;
        }
        let arcs = self.store.v(w).arcs.clone();
        Some(
            arcs.into_iter()
                .filter(|&a| self.store.v(a).label.as_index().is_some())
                .collect(),
        )
    }
}
