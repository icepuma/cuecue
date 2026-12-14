//! The template executor (Go 1.27 `text/template/exec.go`).

use std::fmt::Display;

use super::fmt;
use super::funcs::{self, ParamType};
use super::node::{Arg, Branch, Command, Node, Pipe, Var};
use super::parse::TreeSet;
use super::value::{Argument, Data, Go, Method, Object, Parameter, Val};

const MAX_EXEC_DEPTH: usize = 100_000;

/// Non-local exits: an error, `{{break}}` or `{{continue}}`.
#[derive(Debug)]
pub(crate) enum Flow {
    Err(String),
    Break,
    Continue,
}

type R<T> = Result<T, Flow>;

/// The node an error is reported at.
#[derive(Debug, Clone, Copy)]
pub(crate) enum At<'a> {
    None,
    Node(usize, &'a Node),
    Arg(&'a Arg),
    Pipe(&'a Pipe),
    Cmd(&'a Command),
    Var(&'a Var),
}

impl At<'_> {
    fn pos(&self) -> usize {
        match self {
            At::None => 0,
            At::Node(p, _) => *p,
            At::Arg(a) => a.pos(),
            At::Pipe(p) => p.pos,
            At::Cmd(c) => c.pos,
            At::Var(v) => v.pos,
        }
    }

    fn context(&self) -> String {
        match self {
            At::None => String::new(),
            At::Node(_, n) => n.to_string(),
            At::Arg(a) => a.to_string(),
            At::Pipe(p) => p.to_string(),
            At::Cmd(c) => c.to_string(),
            At::Var(v) => v.to_string(),
        }
    }
}

pub(crate) struct State<'a> {
    references: &'a (dyn Fn(usize) -> Option<Data> + Sync),
    results: &'a boxcar::Vec<Data>,
    set: &'a TreeSet,
    text: &'a str,
    name: &'a str,
    origin: &'a str,
    node: At<'a>,
    vars: Vec<(&'a str, Val<'a>)>,
    depth: usize,
    pub(crate) out: Vec<u8>,
}

impl std::fmt::Debug for State<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// `%v` of a `reflect.Value`.
pub(crate) fn fmt_val(verb: char, v: &Val<'_>) -> String {
    match v {
        Val::Invalid => "<invalid reflect.Value>".into(),
        Val::Missing => "{}".into(),
        Val::Nil => "<nil>".into(),
        Val::V(g, _) => fmt::sprint_verb(verb, Some(g)),
    }
}

/// `indirect`: follow interfaces and pointers. Returns the value and whether it was nil.
fn indirect(v: Val<'_>) -> (Ind<'_>, bool) {
    match v {
        Val::Nil => (Ind::NilIface, true),
        Val::Invalid => (Ind::Invalid, false),
        Val::Missing => (Ind::Missing, false),
        Val::V(Go::Big(b), _) => (Ind::BigStruct(b), false),
        Val::V(g, _) => (Ind::Go(g), false),
    }
}

/// The result of `indirect`.
pub(crate) enum Ind<'a> {
    Invalid,
    Missing,
    NilIface,
    BigStruct(&'a dashu_int::IBig),
    Go(Go<'a>),
}

impl Ind<'_> {
    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            Ind::Invalid => "<nil>",
            Ind::Missing => "template.missingValType",
            Ind::NilIface => "interface {}",
            Ind::BigStruct(_) => "big.Int",
            Ind::Go(g) => g.type_name(),
        }
    }
}

pub(crate) fn indirect_val(v: Val<'_>) -> (Ind<'_>, bool) {
    if let Val::V(Go::Object(o), _) = &v
        && let Some(items) = &o.elements
    {
        return (
            Ind::Go(Go::List(super::value::List::new(items, o.name, o.nil))),
            false,
        );
    }
    indirect(v)
}

/// `isTrue`.
pub(crate) fn is_true(v: &Val<'_>) -> bool {
    match v {
        Val::Invalid | Val::Nil => false,
        Val::Missing => true,
        Val::V(g, _) => match g {
            Go::Bool(b) => *b,
            Go::Int(i) | Go::Int64(i) => *i != 0,
            Go::Uint8(u) => *u != 0,
            Go::Float(f) => *f != 0.0,
            Go::Complex(re, im) => *re != 0.0 || *im != 0.0,
            Go::Object(o) => !o.nil && o.integer_value() != Some(0),
            Go::Big(_) => true,
            g => g.len().is_some_and(|n| n > 0),
        },
    }
}

impl<'a> State<'a> {
    pub(crate) fn new(
        name: &'a str,
        set: &'a TreeSet,
        text: &'a str,
        data: &'a Data,
        references: &'a (dyn Fn(usize) -> Option<Data> + Sync),
        results: &'a boxcar::Vec<Data>,
    ) -> Self {
        State {
            references,
            results,
            set,
            text,
            name,
            origin: name,
            node: At::None,
            vars: vec![("$", Val::elem(data).indirect_interface())],
            depth: 0,
            out: Vec::new(),
        }
    }

    pub(crate) fn errorf(&self, msg: impl Display) -> Flow {
        let name = super::strconv::quote(self.name);
        if let At::None = self.node {
            return Flow::Err(format!("template: {}: {msg}", self.name));
        }
        let pos = self.node.pos().min(self.text.len());
        let text = &self.text[..pos];
        let byte_num = match text.rfind('\n') {
            None => pos,
            Some(i) => pos - (i + 1),
        };
        let line = 1 + text.bytes().filter(|&b| b == b'\n').count();
        Flow::Err(format!(
            "template: {}:{line}:{byte_num}: executing {name} at <{}>: {msg}",
            self.origin,
            self.node.context()
        ))
    }

    fn set_var(&mut self, name: &str, value: Val<'a>) -> R<()> {
        for v in self.vars.iter_mut().rev() {
            if v.0 == name {
                v.1 = value;
                return Ok(());
            }
        }
        Err(self.errorf(format!("undefined variable: {name}")))
    }

    fn set_top_var(&mut self, n: usize, value: Val<'a>) {
        let i = self.vars.len() - n;
        self.vars[i].1 = value;
    }

    fn var_value(&self, name: &str) -> R<Val<'a>> {
        for v in self.vars.iter().rev() {
            if v.0 == name {
                return Ok(v.1.clone());
            }
        }
        Err(self.errorf(format!("undefined variable: {name}")))
    }

    pub(crate) fn walk(&mut self, dot: &Val<'a>, node: &'a Node) -> R<()> {
        self.node = At::Node(node_pos(node), node);
        match node {
            Node::Action { pipe, .. } => {
                let val = self.eval_pipeline(dot, Some(pipe))?;
                if pipe.decl.is_empty() {
                    self.print_value(node, &val);
                }
                Ok(())
            }
            Node::Break => Err(Flow::Break),
            Node::Continue => Err(Flow::Continue),
            Node::If(b) => self.walk_if_or_with(false, dot, b),
            Node::With(b) => self.walk_if_or_with(true, dot, b),
            Node::Range(b) => self.walk_range(dot, node, b),
            Node::Template { name, pipe, .. } => self.walk_template(dot, node, name, pipe.as_ref()),
            Node::Text { text } => {
                self.out.extend_from_slice(text.as_bytes());
                Ok(())
            }
        }
    }

    pub(crate) fn walk_list(&mut self, dot: &Val<'a>, list: &'a [Node]) -> R<()> {
        list.iter().try_for_each(|n| self.walk(dot, n))
    }

    fn walk_if_or_with(&mut self, with: bool, dot: &Val<'a>, b: &'a Branch) -> R<()> {
        let mark = self.vars.len();
        let val = self.eval_pipeline(dot, Some(&b.pipe))?;
        let truth = is_true(&val.clone().indirect_interface());
        let r = super::stack::grow(|| {
            if truth {
                if with {
                    self.walk_list(&val, &b.list)
                } else {
                    self.walk_list(dot, &b.list)
                }
            } else if let Some(e) = &b.else_list {
                self.walk_list(dot, e)
            } else {
                Ok(())
            }
        });
        self.vars.truncate(mark);
        r
    }

    #[allow(clippy::too_many_lines)]
    fn walk_range(&mut self, dot: &Val<'a>, node: &'a Node, r: &'a Branch) -> R<()> {
        self.node = At::Node(r.pos, node);
        let outer = self.vars.len();
        let res = super::stack::grow(|| self.walk_range_inner(dot, r));
        self.vars.truncate(outer);
        match res {
            Err(Flow::Break) => Ok(()),
            r => r,
        }
    }

    fn walk_range_inner(&mut self, dot: &Val<'a>, r: &'a Branch) -> R<()> {
        let (val, _) = indirect_val(self.eval_pipeline(dot, Some(&r.pipe))?);
        let mark = self.vars.len();
        let ndecl = r.pipe.decl.len();
        match val {
            _ if let Some(count) = n_of(&val) => {
                if ndecl > 1 {
                    let v = ind_to_val(val);
                    return Err(self.errorf(format!(
                        "can't use {} to iterate over more than one variable",
                        fmt_val('v', &v)
                    )));
                }
                if count > 0 {
                    for i in 0..count {
                        let elem = match val {
                            Ind::Go(Go::Uint8(_)) => Go::Uint8(u8::try_from(i).unwrap_or(0)),
                            Ind::Go(Go::Int(_)) => Go::Int(i),
                            Ind::Go(Go::Object(o)) if let Some(n) = &o.integer => {
                                let index = self.results.push((n.make)(i));
                                Go::of(&self.results[index]).expect("integer constructor")
                            }
                            _ => Go::Int64(i),
                        };
                        if self.one_iteration(r, mark, Val::Invalid, &Val::go(elem))? {
                            break;
                        }
                    }
                    return Ok(());
                }
            }
            Ind::Go(Go::List(l)) if !l.is_empty() => {
                for (i, d) in l.iter().enumerate() {
                    let idx = Val::go(Go::Int(i64::try_from(i).unwrap_or(0)));
                    if self.one_iteration(r, mark, idx, &Val::elem(d))? {
                        break;
                    }
                }
                return Ok(());
            }
            Ind::Go(Go::Bytes(ref b)) if !b.is_empty() => {
                let b = b.clone();
                for (i, c) in b.iter().enumerate() {
                    let idx = Val::go(Go::Int(i64::try_from(i).unwrap_or(0)));
                    if self.one_iteration(r, mark, idx, &Val::go(Go::Uint8(*c)))? {
                        break;
                    }
                }
                return Ok(());
            }
            Ind::Go(Go::Map(m, ..)) if !m.is_empty() => {
                for (k, d) in m {
                    let key = Val::str(k.as_bytes());
                    if self.one_iteration(r, mark, key, &Val::elem(d))? {
                        break;
                    }
                }
                return Ok(());
            }
            Ind::Go(Go::List(_) | Go::Bytes(_) | Go::Map(..)) | Ind::Invalid => {}
            Ind::BigStruct(b) => {
                return Err(self.errorf(format!("range can't iterate over {}", fmt::big_struct(b))));
            }
            other => {
                let v = ind_to_val(other);
                return Err(self.errorf(format!("range can't iterate over {}", fmt_val('v', &v))));
            }
        }
        if let Some(e) = &r.else_list {
            return self.walk_list(dot, e);
        }
        Ok(())
    }

    /// Runs one iteration; returns `true` on `{{break}}`.
    fn one_iteration(
        &mut self,
        r: &'a Branch,
        mark: usize,
        index: Val<'a>,
        elem: &Val<'a>,
    ) -> R<bool> {
        let decl = &r.pipe.decl;
        if !decl.is_empty() {
            if r.pipe.is_assign {
                if decl.len() > 1 {
                    self.set_var(&decl[0].ident[0], index.clone())?;
                } else {
                    self.set_var(&decl[0].ident[0], elem.clone())?;
                }
            } else {
                self.set_top_var(1, elem.clone());
            }
        }
        if decl.len() > 1 {
            if r.pipe.is_assign {
                self.set_var(&decl[1].ident[0], elem.clone())?;
            } else {
                self.set_top_var(2, index);
            }
        }
        let res = self.walk_list(elem, &r.list);
        self.vars.truncate(mark);
        match res {
            Ok(()) | Err(Flow::Continue) => Ok(false),
            Err(Flow::Break) => Ok(true),
            Err(e) => Err(e),
        }
    }

    fn walk_template(
        &mut self,
        dot: &Val<'a>,
        node: &'a Node,
        name: &'a str,
        pipe: Option<&'a Pipe>,
    ) -> R<()> {
        self.node = At::Node(node_pos(node), node);
        let Some((tname, root)) = self.set.get_key_value(name) else {
            return Err(self.errorf(format!(
                "template {} not defined",
                super::strconv::quote(name)
            )));
        };
        if self.depth == MAX_EXEC_DEPTH {
            return Err(self.errorf(format!(
                "exceeded maximum template depth ({MAX_EXEC_DEPTH})"
            )));
        }
        let dot = self.eval_pipeline(dot, pipe)?;
        let saved_vars = std::mem::replace(&mut self.vars, vec![("$", dot.clone())]);
        let saved_name = std::mem::replace(&mut self.name, tname);
        self.depth += 1;
        let r = super::stack::grow(|| self.walk_list(&dot, root));
        self.depth -= 1;
        self.name = saved_name;
        self.vars = saved_vars;
        r
    }

    pub(crate) fn eval_pipeline(&mut self, dot: &Val<'a>, pipe: Option<&'a Pipe>) -> R<Val<'a>> {
        let Some(pipe) = pipe else {
            return Ok(Val::Invalid);
        };
        self.node = At::Pipe(pipe);
        let mut value = Val::Missing;
        for cmd in &pipe.cmds {
            value = self.eval_command(dot, cmd, value)?;
            value = match value {
                Val::Nil => Val::Invalid,
                Val::V(g, Some("interface {}")) => Val::go(g),
                v => v,
            };
        }
        for v in &pipe.decl {
            if pipe.is_assign {
                self.set_var(&v.ident[0], value.clone())?;
            } else {
                self.vars.push((&v.ident[0], value.clone()));
            }
        }
        Ok(value)
    }

    fn not_a_function(&self, args: &[Arg], final_: &Val<'a>) -> R<()> {
        if args.len() > 1 || !matches!(final_, Val::Missing) {
            return Err(self.errorf(format!("can't give argument to non-function {}", args[0])));
        }
        Ok(())
    }

    fn eval_command(&mut self, dot: &Val<'a>, cmd: &'a Command, final_: Val<'a>) -> R<Val<'a>> {
        let first = &cmd.args[0];
        match first {
            Arg::Field { ident, .. } => {
                return self.eval_field_node(dot, first, ident, Some(&cmd.args), final_);
            }
            Arg::Chain { .. } => return self.eval_chain_node(dot, first, Some(&cmd.args), final_),
            Arg::Identifier { name, .. } => {
                return self.eval_function(dot, first, name, At::Cmd(cmd), Some(&cmd.args), final_);
            }
            Arg::Pipe(p) => {
                self.not_a_function(&cmd.args, &final_)?;
                return super::stack::grow(|| self.eval_pipeline(dot, Some(p)));
            }
            Arg::Variable(v) => return self.eval_variable_node(dot, v, Some(&cmd.args), final_),
            _ => {}
        }
        self.node = At::Arg(first);
        self.not_a_function(&cmd.args, &final_)?;
        match first {
            Arg::Bool { val, .. } => Ok(Val::go(Go::Bool(*val))),
            Arg::Dot { .. } => Ok(dot.clone()),
            Arg::Nil { .. } => Err(self.errorf("nil is not a command")),
            Arg::Number(_) => self.ideal_constant(first),
            Arg::String { text, .. } => Ok(Val::str(&text[..])),
            _ => Err(self.errorf(format!(
                "can't evaluate command {}",
                super::strconv::quote(&first.to_string())
            ))),
        }
    }

    fn ideal_constant(&mut self, n: &'a Arg) -> R<Val<'a>> {
        self.node = At::Arg(n);
        let Arg::Number(c) = n else {
            return Ok(Val::Invalid);
        };
        let t = &c.text;
        let is_hex_int = t.len() > 2
            && t.starts_with('0')
            && matches!(t.as_bytes()[1], b'x' | b'X')
            && !t.contains(['p', 'P']);
        let is_rune_int = t.starts_with('\'');
        if c.is_complex {
            Ok(Val::go(Go::Complex(c.complex.0, c.complex.1)))
        } else if c.is_float && !is_hex_int && !is_rune_int && t.contains(['.', 'e', 'E', 'p', 'P'])
        {
            Ok(Val::go(Go::Float(c.float64)))
        } else if c.is_int {
            Ok(Val::go(Go::Int(c.int64)))
        } else if c.is_uint {
            Err(self.errorf(format!("{t} overflows int")))
        } else {
            Ok(Val::Invalid)
        }
    }

    #[allow(clippy::needless_pass_by_value)] // `final` is a `reflect.Value` in Go
    fn eval_field_node(
        &mut self,
        dot: &Val<'a>,
        field: &'a Arg,
        ident: &'a [String],
        args: Option<&'a [Arg]>,
        final_: Val<'a>,
    ) -> R<Val<'a>> {
        self.node = At::Arg(field);
        self.eval_field_chain(dot.clone(), dot, ident, args, &final_)
    }

    #[allow(clippy::needless_pass_by_value)] // `final` is a `reflect.Value` in Go
    fn eval_chain_node(
        &mut self,
        dot: &Val<'a>,
        chain: &'a Arg,
        args: Option<&'a [Arg]>,
        final_: Val<'a>,
    ) -> R<Val<'a>> {
        self.node = At::Arg(chain);
        let Arg::Chain { node, field, .. } = chain else {
            return Ok(Val::Invalid);
        };
        if let Arg::Nil { .. } = **node {
            return Err(self.errorf(format!("indirection through explicit nil in {chain}")));
        }
        let pipe = self.eval_arg(dot, None, node)?;
        self.eval_field_chain(pipe, dot, field, args, &final_)
    }

    #[allow(clippy::needless_pass_by_value)] // `final` is a `reflect.Value` in Go
    fn eval_variable_node(
        &mut self,
        dot: &Val<'a>,
        v: &'a Var,
        args: Option<&'a [Arg]>,
        final_: Val<'a>,
    ) -> R<Val<'a>> {
        self.node = At::Var(v);
        let value = self.var_value(&v.ident[0])?;
        if v.ident.len() == 1 {
            if let Some(args) = args {
                self.not_a_function(args, &final_)?;
            } else if !matches!(final_, Val::Missing) {
                return Err(self.errorf(format!("can't give argument to non-function {v}")));
            }
            return Ok(value);
        }
        self.eval_field_chain(value, dot, &v.ident[1..], args, &final_)
    }

    fn eval_field_chain(
        &mut self,
        mut receiver: Val<'a>,
        dot: &Val<'a>,
        ident: &'a [String],
        args: Option<&'a [Arg]>,
        final_: &Val<'a>,
    ) -> R<Val<'a>> {
        let n = ident.len();
        for id in &ident[..n - 1] {
            receiver = self.eval_field(id, dot, None, &Val::Missing, receiver)?;
        }
        self.eval_field(&ident[n - 1], dot, args, final_, receiver)
    }

    fn eval_function(
        &mut self,
        dot: &Val<'a>,
        node: &'a Arg,
        name: &'a str,
        cmd: At<'a>,
        args: Option<&'a [Arg]>,
        final_: Val<'a>,
    ) -> R<Val<'a>> {
        self.node = At::Arg(node);
        self.eval_call(dot, name, cmd, args, final_)
    }

    fn eval_field(
        &mut self,
        field_name: &str,
        dot: &Val<'a>,
        args: Option<&'a [Arg]>,
        final_: &Val<'a>,
        receiver: Val<'a>,
    ) -> R<Val<'a>> {
        if !receiver.is_valid() {
            return Ok(Val::Invalid);
        }
        let typ = receiver.type_name().unwrap_or("<nil>");
        let (ind, is_nil) = indirect(receiver);
        if matches!(ind, Ind::NilIface) && is_nil {
            return Err(self.errorf(format!("nil pointer evaluating {typ}.{field_name}")));
        }
        let has_args = args.is_some_and(|a| a.len() > 1) || !matches!(final_, Val::Missing);
        match ind {
            Ind::Go(Go::Object(o)) => {
                let declared = |v| match v {
                    Val::V(g, _) => Val::V(
                        g,
                        o.interfaces
                            .iter()
                            .find_map(|&(key, ty)| (key == field_name).then_some(ty)),
                    ),
                    other => other,
                };
                if let Some((_, method)) = o.methods.iter().find(|(k, _)| *k == field_name) {
                    if has_args && o.field(field_name).is_some() {
                        return Err(self.errorf(format!(
                            "{field_name} has arguments but cannot be invoked as function"
                        )));
                    }
                    return self
                        .invoke(
                            dot,
                            field_name,
                            o,
                            method,
                            args.and_then(|a| a.get(1..)).unwrap_or_default(),
                            final_,
                        )
                        .map(declared);
                }
                if o.nil {
                    return Err(self.errorf(format!("nil pointer evaluating {typ}.{field_name}")));
                }
                if let Some(d) = o.field(field_name) {
                    if field_name.starts_with(char::is_lowercase) {
                        return Err(self.errorf(format!(
                            "{field_name} is an unexported field of struct type {}",
                            typ.trim_start_matches('*')
                        )));
                    }
                    if has_args {
                        return Err(self.errorf(format!(
                            "{field_name} has arguments but cannot be invoked as function"
                        )));
                    }
                    return Ok(declared(Val::elem(d).indirect_interface()));
                }
            }
            Ind::Go(Go::Map(m, ..)) => {
                if has_args {
                    return Err(
                        self.errorf(format!("{field_name} is not a method but has arguments"))
                    );
                }
                return Ok(m.get(field_name).map_or(Val::Invalid, Val::elem));
            }
            Ind::BigStruct(_) if field_name == "neg" || field_name == "abs" => {
                return Err(self.errorf(format!(
                    "{field_name} is an unexported field of struct type {typ}"
                )));
            }
            _ => {}
        }
        Err(self.errorf(format!("can't evaluate field {field_name} in type {typ}")))
    }

    fn invoke(
        &mut self,
        dot: &Val<'a>,
        name: &str,
        receiver: &'a std::sync::Arc<Object>,
        method: &'a Method,
        args: &'a [Arg],
        pipeline: &Val<'a>,
    ) -> R<Val<'a>> {
        let count = args.len() + usize::from(!matches!(pipeline, Val::Missing));
        let want = match method {
            Method::Getter(_) | Method::Reference(_) => 0,
            Method::Call(params, _) | Method::Bound(params, _) => params.len(),
            Method::Invalid(n, _) => *n,
        };
        if count != want {
            return Err(self.errorf(format!(
                "wrong number of args for {name}: want {want} got {count}"
            )));
        }
        match method {
            Method::Invalid(_, reason) => Err(self.errorf(if reason.is_empty() {
                format!("function {name} has 0 return values; should be 1 or 2")
            } else {
                format!("invalid function signature for {name}: {reason}")
            })),
            Method::Call(params, _) | Method::Bound(params, _) => {
                let at = self.node;
                let mut values = Vec::with_capacity(want);
                for (i, &ty) in params.iter().enumerate() {
                    let param =
                        matches!(ty, Parameter::Type("string")).then_some(ParamType::String);
                    let node = args.get(i);
                    let value = match node {
                        Some(a) => self.eval_arg(dot, param, a)?,
                        None => self.validate_type(pipeline.clone(), param)?,
                    };
                    values.push(self.method_argument(value.indirect_interface(), node, ty)?);
                }
                self.node = at;
                let data = match method {
                    Method::Call(_, f) => f(receiver, &values),
                    Method::Bound(_, f) => f(receiver, &values),
                    _ => unreachable!(),
                }
                .map_err(|e| self.errorf(format!("error calling {name}: {e}")))?;
                let index = self.results.push(data);
                Ok(Val::elem(&self.results[index]).indirect_interface())
            }
            Method::Reference(index) => {
                let data = (self.references)(*index)
                    .ok_or_else(|| self.errorf("invalid object reference"))?;
                let index = self.results.push(data);
                Ok(Val::elem(&self.results[index]).indirect_interface())
            }
            Method::Getter(d) => Ok(Val::elem(d).indirect_interface()),
        }
    }

    fn method_argument(
        &self,
        value: Val<'a>,
        node: Option<&Arg>,
        param: Parameter,
    ) -> R<Argument<'a>> {
        let (ty, integer, nullable) = match param {
            Parameter::Type(name) => (
                name,
                false,
                name.starts_with('*')
                    || name.starts_with("[]")
                    || matches!(name, "error" | "interface {}"),
            ),
            Parameter::NamedInt(name) => (name, true, false),
            Parameter::Func(name) => (name, false, true),
        };
        match value {
            Val::V(g, _) if ty == "interface {}" => Ok(match g {
                Go::Str(s, "string") => Argument::String(String::from_utf8_lossy(&s).into_owned()),
                Go::Bytes(b) => Argument::Bytes(b.to_vec()),
                Go::List(l) if l.nil && g.type_name() == "[]uint8" => Argument::Bytes(vec![]),
                Go::Object(o) => Argument::Object(o),
                _ => Argument::Other(g.type_name()),
            }),
            Val::V(Go::List(l), _) if Go::List(l).type_name() == ty => {
                Ok(Argument::Slice(l.iter().cloned().collect()))
            }
            Val::V(Go::Object(o), _)
                if o.name == ty
                    || ty == "error" && o.methods.iter().any(|(name, _)| *name == "Error") =>
            {
                Ok(Argument::Object(o))
            }
            Val::V(Go::Int(i), _)
                if ty == "int" || integer && matches!(node, Some(Arg::Number(_))) =>
            {
                Ok(Argument::Int(i))
            }
            Val::V(Go::Bool(b), _) if ty == "bool" => Ok(Argument::Bool(b)),
            Val::V(Go::Str(s, _), _) if ty == "string" => {
                Ok(Argument::String(String::from_utf8_lossy(&s).into_owned()))
            }
            Val::Invalid if nullable => Ok(Argument::Nil),
            Val::Invalid => Err(self.errorf(format!("cannot assign nil to {ty}"))),
            _ => {
                if let Some(n @ (Arg::String { .. } | Arg::Number(_) | Arg::Bool { .. })) = node {
                    return Err(self.errorf(format!("can't handle {n} for arg of type {ty}")));
                }
                Err(self.errorf(format!(
                    "wrong type for value; expected {ty}; got {}",
                    value.type_name().unwrap_or("<nil>")
                )))
            }
        }
    }

    #[allow(clippy::too_many_lines, clippy::similar_names)]
    fn eval_call(
        &mut self,
        dot: &Val<'a>,
        name: &'a str,
        node: At<'a>,
        args: Option<&'a [Arg]>,
        final_: Val<'a>,
    ) -> R<Val<'a>> {
        let args: &'a [Arg] = args.map_or(&[], |a| &a[1..]);
        let sig = funcs::signature(name);
        let has_final = !matches!(final_, Val::Missing);
        let num_in = args.len() + usize::from(has_final);
        let mut num_fixed = args.len();
        if sig.variadic {
            num_fixed = sig.params.len() - 1;
            if num_in < num_fixed {
                return Err(self.errorf(format!(
                    "wrong number of args for {name}: want at least {} got {}",
                    sig.params.len() - 1,
                    args.len()
                )));
            }
        } else if num_in != sig.params.len() {
            return Err(self.errorf(format!(
                "wrong number of args for {name}: want {} got {num_in}",
                sig.params.len()
            )));
        }

        if name == "and" || name == "or" {
            let mut v = Val::Invalid;
            for arg in args {
                v = self.eval_arg(dot, Some(ParamType::Value), arg)?;
                if is_true(&v.clone().indirect_interface()) == (name == "or") {
                    return Ok(v);
                }
            }
            if has_final {
                v = self.validate_type(final_, Some(ParamType::Value))?;
            }
            return Ok(v);
        }

        let mut argv: Vec<Val<'a>> = Vec::with_capacity(num_in);
        let mut i = 0;
        while i < num_fixed && i < args.len() {
            argv.push(self.eval_arg(dot, Some(sig.params[i]), &args[i])?);
            i += 1;
        }
        if sig.variadic {
            let elem = sig.params[sig.params.len() - 1];
            while i < args.len() {
                argv.push(self.eval_arg(dot, Some(elem), &args[i])?);
                i += 1;
            }
        }
        if has_final {
            let mut t = sig.params[sig.params.len() - 1];
            if sig.variadic && num_in - 1 < num_fixed {
                t = sig.params[num_in - 1];
            }
            argv.push(self.validate_type(final_.clone(), Some(t))?);
        }

        let result = if name == "call" {
            let callee = match args.first() {
                Some(a) => a.to_string(),
                None => value_string(&final_),
            };
            funcs::call(&callee, &argv)
        } else {
            funcs::call_builtin(name, argv)
        };
        match result {
            Ok(v) => Ok(v),
            Err(e) => {
                self.node = node;
                Err(self.errorf(format!("error calling {name}: {e}")))
            }
        }
    }

    fn validate_type(&self, value: Val<'a>, typ: Option<ParamType>) -> R<Val<'a>> {
        if !value.is_valid() {
            return match typ {
                None | Some(ParamType::Value) => Ok(Val::Invalid),
                Some(ParamType::Any) => Ok(Val::Nil),
                Some(ParamType::String) => Err(self.errorf("invalid value; expected string")),
            };
        }
        match typ {
            Some(ParamType::String) => match value {
                Val::V(Go::Str(s, ty), _) => Ok(Val::go(Go::Str(s, ty))),
                Val::V(g, _) => Err(self.errorf(format!(
                    "wrong type for value; expected string; got {}",
                    g.type_name()
                ))),
                v => Err(self.errorf(format!(
                    "wrong type for value; expected string; got {}",
                    v.type_name().unwrap_or("<nil>")
                ))),
            },
            _ => Ok(value),
        }
    }

    fn eval_arg(&mut self, dot: &Val<'a>, typ: Option<ParamType>, n: &'a Arg) -> R<Val<'a>> {
        self.node = At::Arg(n);
        match n {
            Arg::Dot { .. } => return self.validate_type(dot.clone(), typ),
            Arg::Nil { .. } => {
                return match typ {
                    None | Some(ParamType::Value) => Ok(Val::Invalid),
                    Some(ParamType::Any) => Ok(Val::Nil),
                    Some(ParamType::String) => Err(self.errorf("cannot assign nil to string")),
                };
            }
            Arg::Field { ident, .. } => {
                let v = self.eval_field_node(
                    dot,
                    n,
                    ident,
                    Some(std::slice::from_ref(n)),
                    Val::Missing,
                )?;
                return self.validate_type(v, typ);
            }
            Arg::Variable(v) => {
                let v = self.eval_variable_node(dot, v, None, Val::Missing)?;
                return self.validate_type(v, typ);
            }
            Arg::Pipe(p) => {
                let v = super::stack::grow(|| self.eval_pipeline(dot, Some(p)))?;
                return self.validate_type(v, typ);
            }
            Arg::Identifier { name, .. } => {
                let v = self.eval_function(dot, n, name, At::Arg(n), None, Val::Missing)?;
                return self.validate_type(v, typ);
            }
            Arg::Chain { .. } => {
                let v = self.eval_chain_node(dot, n, None, Val::Missing)?;
                return self.validate_type(v, typ);
            }
            _ => {}
        }
        match typ {
            Some(ParamType::String) => match n {
                Arg::String { text, .. } => Ok(Val::str(&text[..])),
                _ => Err(self.errorf(format!("expected string; found {n}"))),
            },
            _ => self.eval_empty_interface(dot, n),
        }
    }

    fn eval_empty_interface(&mut self, dot: &Val<'a>, n: &'a Arg) -> R<Val<'a>> {
        self.node = At::Arg(n);
        match n {
            Arg::Bool { val, .. } => Ok(Val::go(Go::Bool(*val))),
            Arg::Dot { .. } => Ok(dot.clone()),
            Arg::Number(_) => self.ideal_constant(n),
            Arg::String { text, .. } => Ok(Val::str(&text[..])),
            Arg::Nil { .. } => Err(self.errorf("evalEmptyInterface: nil (can't happen)")),
            _ => Err(self.errorf(format!(
                "can't handle assignment of {n} to empty interface argument"
            ))),
        }
    }

    fn print_value(&mut self, n: &'a Node, v: &Val<'a>) {
        self.node = At::Node(node_pos(n), n);
        match v {
            Val::Invalid => self.out.extend_from_slice(b"<no value>"),
            Val::Missing => self.out.extend_from_slice(b"{}"),
            Val::Nil => self.out.extend_from_slice(b"<nil>"),
            Val::V(Go::Str(s, _), _) => self.out.extend_from_slice(s),
            Val::V(g, _) => {
                let b = fmt::sprint(std::slice::from_ref(&Some(g.clone())));
                self.out.extend_from_slice(&b);
            }
        }
    }
}

/// `reflect.Value.String()`.
fn value_string(v: &Val<'_>) -> String {
    match v {
        Val::V(Go::Str(s, _), None) => String::from_utf8_lossy(s).into_owned(),
        Val::Invalid => "<invalid Value>".into(),
        v => format!("<{} Value>", v.type_name().unwrap_or("<nil>")),
    }
}

fn n_of(v: &Ind<'_>) -> Option<i64> {
    match v {
        Ind::Go(Go::Int(n) | Go::Int64(n)) => Some(*n),
        Ind::Go(Go::Object(o)) => o.integer_value(),
        Ind::Go(Go::Uint8(n)) => Some(i64::from(*n)),
        _ => None,
    }
}

fn ind_to_val(i: Ind<'_>) -> Val<'_> {
    match i {
        Ind::Invalid => Val::Invalid,
        Ind::Missing => Val::Missing,
        Ind::NilIface => Val::Nil,
        Ind::BigStruct(b) => Val::go(Go::Big(b)),
        Ind::Go(g) => Val::go(g),
    }
}

fn node_pos(n: &Node) -> usize {
    match n {
        Node::Action { pos, .. } | Node::Template { pos, .. } => *pos,
        Node::If(b) | Node::Range(b) | Node::With(b) => b.pos,
        _ => 0,
    }
}
