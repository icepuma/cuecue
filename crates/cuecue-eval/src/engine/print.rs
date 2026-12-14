//! Printing values as CUE syntax, for messages.

use std::fmt::Write as _;

use crate::builtin::FuncId;
use crate::engine::Engine;
use crate::error::{Bottom, ErrCode, Message, MessageArg, MessageNode};
use crate::ir::{ArcType, Clause, Comprehension, Decl, ExprId, Ir, LetId, ListElem, UnOp};
use crate::kind::{DefaultMode, Kind};
use crate::label::quote;
use crate::store::{ConjExpr, Status, VertexId};
use crate::value::Value;
use cuecue_stdlib::template::ReferenceField;
use cuecue_syntax::literal::quote_bytes;

fn write_import(s: &mut String, path: &str) {
    if crate::label::is_identifier(path) {
        s.push_str(path);
    } else {
        s.push_str(&quote(path));
    }
}

fn source_field(pos: &crate::ir::Pos) -> ReferenceField<'_> {
    use ReferenceField::{Nil, Pointer};
    if pos.is_none() { Nil } else { Pointer(pos) }
}
// adt.Op numbers from internal/core/adt/op.go.
fn operator_field(token: &str) -> Option<ReferenceField<'static>> {
    let code = match token {
        "&&" => 7,
        "||" => 8,
        "==" => 9,
        "!" => 10,
        "!=" => 11,
        "<" => 12,
        "<=" => 13,
        ">" => 14,
        ">=" => 15,
        "=~" => 16,
        "!~" => 17,
        "+" => 18,
        "-" => 19,
        "*" => 20,
        "/" => 21,
        _ => return None,
    };
    Some(ReferenceField::Int(code))
}

impl Engine {
    // Go's compact printer writes the package as a label and the member as an identifier.
    fn write_builtin(&self, s: &mut String, id: FuncId) {
        let Some(f) = self.registry.func(id) else {
            return;
        };
        if let Some((path, member)) = f.name.rsplit_once('.') {
            write_import(s, path);
            s.push('.');
            s.push_str(member);
        } else {
            s.push_str(&f.name);
        }
    }

    pub(super) fn write_validator_args(
        &mut self,
        s: &mut String,
        args: &[Value],
        depth: u32,
        name_vertices: bool,
    ) {
        s.push('(');
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            // Go's printer.arg writes a named vertex as its path. An
            // anonymous argument has the base value left by finalization.
            if let Value::Vertex(w) = a {
                if name_vertices && !self.anonymous_target(*w) {
                    self.write_debug_path(s, *w);
                    continue;
                }
                if let Some(err) = self.finalized_fault(*w) {
                    self.write_bottom(s, &err, None);
                    continue;
                }
            }
            self.write_value(s, a, depth + 1);
        }
        s.push(')');
    }

    /// Go's `ImportReference` keeps the import spec's path. Only an inferred import
    /// has no spec and takes its path from the registered package.
    pub(crate) fn import_path(&self, e: ExprId, p: crate::ir::PkgId) -> &str {
        match self.prog.import_specs.get(&e) {
            Some((path, _)) => self.int.str(*path),
            None => self.pkgs.get(p.0 as usize).map_or("", |p| p.path.as_str()),
        }
    }

    pub(super) fn write_import_ref(&self, s: &mut String, e: ExprId, p: crate::ir::PkgId) {
        write_import(s, self.import_path(e, p));
    }

    /// Formats a value as CUE syntax (compact, for error messages).
    pub(crate) fn fmt_value(&mut self, v: &Value) -> String {
        let mut s = String::new();
        self.write_value(&mut s, v, 0);
        s
    }

    fn write_value(&mut self, s: &mut String, v: &Value, depth: u32) {
        match v {
            Value::Top => s.push('_'),
            Value::Null => s.push_str("null"),
            Value::Bool(b) => s.push_str(if *b { "true" } else { "false" }),
            Value::Num(n) => s.push_str(&num_string(n)),
            Value::Str(x) => s.push_str(&quote(x)),
            Value::Bytes(b) => s.push_str(&quote_bytes(b, None)),
            Value::Basic(k) => s.push_str(&k.name()),
            Value::Bound(op, x, ..) => {
                s.push_str(op.token());
                self.write_value(s, x, depth + 1);
            }
            Value::Validator(vd) => {
                self.write_builtin(s, vd.func);
                self.write_validator_args(s, &vd.args, depth, true);
            }
            Value::Func(f, _) => self.write_builtin(s, *f),
            Value::Fn(f) => self.write_func_value(s, f, true),
            Value::Bottom(b) => self.write_bottom(s, b, None),
            Value::Vertex(w) => self.write_vertex(s, *w, depth),
        }
    }

    /// Go's `printer.funcValue`: the function and the types it was unified with, as a
    /// conjunction. `compact` elides bodies (Go's message form).
    pub(crate) fn write_func_value(
        &mut self,
        s: &mut String,
        f: &crate::value::FuncValue,
        compact: bool,
    ) {
        self.write_fn(s, f.head.lit, compact);
        for t in &f.types {
            s.push_str(" & ");
            self.write_fn(s, t.lit, compact);
        }
    }

    /// Go's `printer.fn`.
    pub(crate) fn write_fn(&mut self, s: &mut String, e: ExprId, compact: bool) {
        let Ir::Func(lit) = self.prog.ir(e).clone() else {
            s.push_str("func");
            return;
        };
        let node = |this: &mut Engine, s: &mut String, x: ExprId| {
            if compact {
                this.write_expr(s, x, 1);
            } else {
                this.write_debug_expr(s, x);
            }
        };
        s.push_str("func(");
        for (i, p) in lit.params.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            if let Some(l) = p.label {
                s.push_str(&l.selector(&self.int));
                match p.arc {
                    ArcType::Required => s.push('!'),
                    ArcType::Optional => s.push('?'),
                    _ => {}
                }
                s.push_str(": ");
            }
            match p.value {
                Some(v) => node(self, s, v),
                None => s.push('_'),
            }
            if let Some(d) = p.default {
                s.push_str(" = ");
                node(self, s, d);
            }
        }
        if lit.open {
            if !lit.params.is_empty() {
                s.push_str(", ");
            }
            s.push_str("...");
        }
        s.push(')');
        if let Some(r) = lit.ret {
            s.push_str(" -> ");
            node(self, s, r);
        }
        if let Some(b) = lit.body {
            if compact {
                s.push_str(": ...");
            } else {
                s.push_str(": ");
                node(self, s, b);
            }
        }
    }

    /// `NewPosf` saves the current fields before their parent can acquire this
    /// error. Only copy the field IDs and let bindings. Their values stay live.
    pub(crate) fn message_value(&mut self, w: VertexId) -> VertexId {
        let x = self.store.v(w);
        if x.status == Status::Final || !(x.is_struct || x.is_list || x.has_deferred_tasks()) {
            return w;
        }
        let mut copy = crate::store::Vertex::new(x.label, x.parent);
        copy.status = Status::Final;
        copy.is_list = x.is_list;
        copy.is_struct = x.is_struct
            || x.arcs.iter().any(|&a| {
                let field = self.store.v(a);
                field.label.is_regular() && field.arc_type == ArcType::NotPresent
            });
        copy.kind = if copy.is_struct { Kind::STRUCT } else { x.kind };
        copy.is_disjunct = x.is_disjunct;
        copy.arcs.clone_from(&x.arcs);
        if !x.let_arcs().is_empty() {
            copy.extra().let_arcs = x.let_arcs().to_vec();
        }
        self.store.push_vertex(copy)
    }

    // Record the read state now. By the time the diagnostic is
    // rendered, a later declaration may already have completed.
    pub(super) fn message_base(&self, source: VertexId) -> MessageArg {
        let source = self.wrapped_source(source);
        MessageArg::BaseValue {
            source,
            partial: self.store.v(source).status != Status::Final,
        }
    }

    fn wrapped_source(&self, source: VertexId) -> VertexId {
        let mut target = self.store.deref(source);
        while let Some(inner) = self.store.v(target).extra.as_ref().and_then(|e| e.wrapped) {
            target = self.store.deref(inner);
        }
        target
    }

    /// Go's Wrap shares its argument. Only named, nonempty shared
    /// values are printed with a tilde.
    pub(super) fn fmt_wrapped(&mut self, w: VertexId, source: VertexId) -> String {
        let target = self.wrapped_source(source);
        let mut s = String::new();
        if self.store.v(w).is_disjunction {
            self.write_alternatives(
                &mut s,
                w,
                0,
                Some((target, target != self.store.deref(source))),
            );
        } else if !self.print_shared_path(&mut s, target, target) {
            self.write_wrapped_path(&mut s, target);
        }
        s
    }

    pub(super) fn print_shared_path(
        &self,
        s: &mut String,
        target: VertexId,
        value: VertexId,
    ) -> bool {
        if self.anonymous_target(target)
            || !self
                .store
                .v(self.store.deref(value))
                .arcs
                .iter()
                .any(|&a| self.store.v(a).arc_type != ArcType::NotPresent)
        {
            return false;
        }
        s.push_str("~(");
        self.write_debug_path(s, target);
        s.push(')');
        true
    }

    fn anonymous_target(&self, target: VertexId) -> bool {
        let v = self.store.v(target);
        v.parent.is_none() || v.extra.as_ref().is_some_and(|e| e.temp_of.is_some())
    }

    fn write_wrapped_path(&self, s: &mut String, target: VertexId) {
        if self.anonymous_target(target) {
            // Inline vertices carry the anonymous label in Go.
            s.push_str("value at path '_'");
        } else {
            self.write_path_reference(s, target);
        }
    }

    // A closing call can wrap both evaluated alternatives and live list
    // elements returned by or. Both keep the aggregate disjunction kind.
    pub(super) fn wrapped_disjunction(&self, mut w: VertexId) -> Option<VertexId> {
        while let Some(source) = self.store.v(w).extra.as_ref().and_then(|x| x.wrapped) {
            let node = self.store.v(source);
            // A wrapped source expression retains its own sharing and path.
            // Computed alternatives instead get their kinds and positions
            // from the original list elements returned by or.
            if node.is_disjunction
                && (!node.conjuncts.is_empty()
                    || node.extra.as_ref().is_none_or(|x| x.wrapped.is_none()))
            {
                return Some(source);
            }
            w = source;
        }
        None
    }

    // Go's compactNode reads the element vertices when the diagnostic is
    // printed. A pending element prints its original conjuncts.
    pub(crate) fn fmt_terms(&mut self, w: VertexId) -> String {
        let wrapped = self.wrapped_disjunction(w);
        let w = wrapped.unwrap_or(w);
        let node = self.store.v(w);
        let disjunction = node.is_disjunction;
        if wrapped.is_some() && !node.conjuncts.is_empty() {
            return self.fmt_wrapped(w, w);
        }
        let len = if disjunction {
            node.disjuncts().len()
        } else {
            node.conjuncts.len()
        };
        let mut s = String::new();
        for i in 0..len {
            if i != 0 {
                s.push_str(if disjunction { " | " } else { " & " });
            }
            let node = self.store.v(w);
            let term = if disjunction {
                ConjExpr::value(node.disjuncts()[i].value.clone())
            } else {
                node.conjuncts[i].expr.clone()
            };
            match term {
                ConjExpr::Value(Value::Vertex(a), _) => {
                    let element = self.store.v(a);
                    if wrapped.is_some()
                        && element.status != Status::Unprocessed
                        && (element.is_struct || element.is_list)
                    {
                        s.push_str(&self.fmt_wrapped(a, a));
                    } else {
                        self.write_arc(&mut s, a, 1, wrapped.is_some());
                    }
                }
                ConjExpr::Value(v, _) => self.write_value(&mut s, &v, 1),
                ConjExpr::Expr(e) => self.write_expr(&mut s, e, 1),
            }
        }
        s
    }

    // Go's getValidators: the lower bound, upper bound and other checks,
    // followed by a basic type only if the checks do not imply it.
    fn ordered_validators<'a>(&self, x: &'a crate::store::Vertex) -> (Vec<&'a Value>, bool) {
        use crate::ir::BoundOp;
        let mut cs: Vec<_> = x.constraints().iter().map(|(c, _)| c).collect();
        cs.sort_by_key(|c| match c {
            Value::Bound(BoundOp::Gt | BoundOp::Ge, ..) => 0,
            Value::Bound(BoundOp::Lt | BoundOp::Le, ..) => 1,
            _ => 2,
        });
        let implied = cs
            .iter()
            .fold(Kind::TOP, |k, c| k & self.constraint_kind(c));
        let extra = cs.is_empty() || x.kind != implied;
        (cs, extra)
    }

    fn scalar_fields(&self, w: VertexId) -> Option<Vec<ReferenceField<'_>>> {
        use ReferenceField::{Int, List, Nil, Pointer};
        let v = self.store.v(w);
        if let Some(check) = self.sole_check(w) {
            let Value::Bound(op, x, _) = check else {
                return None;
            };
            let (_, pos) = v.constraints().first()?;
            return Some(vec![
                source_field(pos),
                operator_field(op.token())?,
                Pointer(x.as_ref()),
            ]);
        }
        if !v.constraints().is_empty() {
            let (checks, extra) = self.ordered_validators(v);
            let mut fields: Vec<_> = checks.into_iter().map(|c| Pointer(c)).collect();
            if extra {
                fields.push(Pointer(&v.kind));
            }
            return Some(vec![Nil, List(fields)]);
        }
        if matches!(v.scalar, Some(Value::Null)) {
            return Some(vec![source_field(&v.scalar_pos)]);
        }
        Some(vec![
            source_field(&v.kind_pos),
            Int(i64::from(v.kind.bits())),
        ])
    }

    fn expression_fields(&self, mut id: ExprId, name: &str) -> Option<Vec<ReferenceField<'_>>> {
        use ReferenceField::{Bool, Int, List, Nil, Pointer};
        while name != "*adt.CallExpr"
            && let Ir::Call { func, args, .. } = self.prog.ir(id)
            && let [inner] = args.as_slice()
            && let Ir::Builtin(f) = self.prog.ir(*func)
            && Some(*f) == self.registry.lookup("", "close")
        {
            id = *inner;
        }
        let node = &self.prog.exprs[id.0 as usize];
        if let Some(range) = self.prog.ranges.get(&id) {
            let (name, lo, hi, integer) = crate::compile::builtin_range_decl(range)?;
            let mut bounds = Vec::new();
            if *integer {
                bounds.push(Pointer(integer));
            }
            bounds.push(Pointer(lo));
            if let Some(upper) = hi {
                bounds.push(Pointer(upper));
            }
            return Some(vec![Pointer(name), List(bounds)]);
        }
        let src = source_field(&node.pos);
        let operand = |x: &ExprId| Pointer(self.prog.ir(*x));
        Some(match &node.ir {
            Ir::Basic(k) => vec![src, Int(i64::from(k.bits()))],
            Ir::Null | Ir::Top => vec![src],
            Ir::Call { .. } if name == "*adt.Top" => vec![Nil],
            Ir::Call {
                func,
                args,
                labels,
                partial,
            } if name == "*adt.CallExpr" && labels.iter().all(Option::is_none) => {
                vec![
                    src,
                    operand(func),
                    List(args.iter().map(operand).collect()),
                    List(Vec::new()),
                    Bool(*partial),
                ]
            }
            Ir::Index { x, index } => vec![
                src,
                operand(x),
                operand(index),
                Bool(self.prog.optional_refs.contains_key(&id)),
            ],
            Ir::Slice { x, lo, hi } => vec![
                src,
                operand(x),
                lo.as_ref().map_or(Nil, operand),
                hi.as_ref().map_or(Nil, operand),
                Nil,
            ],
            Ir::Bound { op, x } => vec![src, operator_field(op.token())?, operand(x)],
            Ir::Unary { op, x } => {
                let token = match op {
                    UnOp::Neg => "-",
                    UnOp::Pos => "+",
                    UnOp::Not => "!",
                };
                vec![src, operator_field(token)?, operand(x)]
            }
            Ir::Binary { op, x, y } => {
                vec![src, operator_field(op.token())?, operand(x), operand(y)]
            }
            Ir::Unify(x, y) if name == "*adt.BinaryExpr" => {
                vec![src, Int(1), operand(x), operand(y)]
            }
            _ => return None,
        })
    }

    // Only invalid pointer verbs ask for these fields. Keep source identities
    // in the current arena, even when a diagnostic has crossed runtimes.
    fn message_node_fields(&self, arg: &MessageArg) -> Option<Vec<ReferenceField<'_>>> {
        use ReferenceField::{Bool, Int, List, Nil, Pointer};
        Some(match arg {
            MessageArg::Node(_, MessageNode::Expression(expr, name)) => {
                return self.expression_fields(*expr, name);
            }
            MessageArg::BaseValue { source: w, .. } => return self.scalar_fields(*w),
            MessageArg::Terms(w) => {
                let v = self.store.v(self.wrapped_disjunction(*w).unwrap_or(*w));
                if v.is_disjunction {
                    let ds = v.disjuncts();
                    let defaults = ds.iter().filter(|d| d.mode == DefaultMode::Is).count();
                    let marked = ds.iter().any(|d| d.mode != DefaultMode::Maybe);
                    let values = ds.iter().map(|d| Pointer(&d.value)).collect();
                    vec![
                        Nil,
                        List(values),
                        Nil,
                        Int(defaults.try_into().ok()?),
                        Bool(marked),
                        Nil,
                    ]
                } else {
                    let values = v.conjuncts.iter().map(|c| Pointer(&c.expr)).collect();
                    vec![Nil, List(values)]
                }
            }
            _ => return None,
        })
    }

    pub(super) fn format_message(&mut self, msg: &Message) -> String {
        use cuecue_stdlib::template::{StringArg, sprintf_args_with_fields};
        use std::borrow::Cow;

        // Formatting a live term can grow the arena. Only borrow the node
        // identities after all the compact representations are complete.
        let text: Vec<Cow<'_, [u8]>> = msg
            .args
            .iter()
            .map(|arg| match arg {
                MessageArg::Scalar(s) => Cow::Borrowed(s.as_slice()),
                MessageArg::Node(s, _) => Cow::Borrowed(s.as_bytes()),
                MessageArg::Terms(w) => Cow::Owned(self.fmt_terms(*w).into_bytes()),
                MessageArg::Vertex(w) | MessageArg::BaseValue { source: w, .. } => {
                    Cow::Owned(self.fmt_value(&Value::Vertex(*w)).into_bytes())
                }
            })
            .collect();
        let engine: &Engine = self;
        let args: Vec<_> = msg
            .args
            .iter()
            .zip(&text)
            .map(|(arg, text)| {
                let (kind, node): (_, &(dyn std::fmt::Debug + Sync)) = match arg {
                    MessageArg::Scalar(_) => {
                        return StringArg {
                            name: "string",
                            text,
                            fields: Vec::new(),
                        };
                    }
                    MessageArg::Node(_, MessageNode::Expression(x, name)) => {
                        if let Some(range) = engine.prog.ranges.get(x) {
                            (
                                *name,
                                crate::compile::builtin_range_decl(range).expect("builtin range"),
                            )
                        } else {
                            (*name, engine.prog.ir(*x))
                        }
                    }
                    MessageArg::Node(_, MessageNode::Builtin(f)) => (
                        "*adt.Builtin",
                        engine.registry.func(*f).expect("registered builtin"),
                    ),
                    // Go's NewPosf takes a shallow copy for each vertex
                    // argument. Use the saved argument as the identity of
                    // that copy, even when two copies read the same fields.
                    MessageArg::Vertex(_) | MessageArg::Node(_, MessageNode::Vertex(_)) => {
                        ("*adt.Vertex", arg)
                    }
                    MessageArg::BaseValue { source, partial } => {
                        let node = engine.store.v(*source);
                        // getValidators creates a basic type or conjunction
                        // for each partial read. A sole check is returned directly.
                        let result: &(dyn std::fmt::Debug + Sync) =
                            if *partial { arg } else { node };
                        match engine.sole_check(*source) {
                            Some(Value::Bound(..)) => ("*adt.BoundValue", node),
                            Some(Value::Validator(_)) => ("*adt.BuiltinValidator", node),
                            _ if !node.constraints().is_empty() => ("*adt.Conjunction", result),
                            _ if matches!(node.scalar, Some(Value::Null)) => ("*adt.Null", node),
                            _ => ("*adt.BasicType", result),
                        }
                    }
                    MessageArg::Terms(w) => {
                        let node = engine.store.v(*w);
                        let kind =
                            if node.is_disjunction || engine.wrapped_disjunction(*w).is_some() {
                                "*adt.Disjunction"
                            } else {
                                "*adt.Conjunction"
                            };
                        (kind, node)
                    }
                };
                StringArg {
                    name: "adt.Formatter",
                    text,
                    fields: vec![("X", kind, node), ("R", "*runtime.Runtime", engine)],
                }
            })
            .collect();
        let output = sprintf_args_with_fields(&msg.format, &args, &|index, field| {
            if field == 0 {
                engine.message_node_fields(&msg.args[index])
            } else {
                // Engine does not retain Go's runtime configuration or injection map.
                None
            }
        });
        String::from_utf8_lossy(&output).into_owned()
    }

    pub(crate) fn render_error(&mut self, err: &mut std::sync::Arc<Bottom>) {
        if err.deferred.as_ref().is_none_or(|d| d.message.is_none()) && err.children.is_empty() {
            return;
        }
        let b = std::sync::Arc::make_mut(err);
        // Keep the wrapper and format again once pending fields have values.
        if let Some(msg) = b.deferred.as_mut().and_then(|d| d.message.take()) {
            b.msg.replace_range(msg.start.., &self.format_message(&msg));
        }
        for child in &mut b.children {
            crate::engine::grow_stack(|| self.render_error(child));
        }
    }

    /// An error value as Go prints it in messages: `_|_(path: msg (and N more errors))`. The
    /// path is that of the value in error, if known; explicit errors and cycles have none.
    fn write_bottom(&self, s: &mut String, b: &Bottom, at: Option<VertexId>) {
        if b.deferred
            .iter()
            .filter_map(|d| d.message.as_ref())
            .flat_map(|m| &m.args)
            .any(|arg| matches!(arg, MessageArg::Vertex(w) | MessageArg::BaseValue { source: w, .. } | MessageArg::Terms(w) if self.printing.contains(&self.store.deref(*w))))
        {
            s.push_str("_|_");
            return;
        }
        s.push_str("_|_(");
        if !matches!(b.code, ErrCode::User | ErrCode::LegacyUser | ErrCode::Cycle) {
            let path = b.path.clone().or_else(|| at.map(|w| self.path_of(w)));
            if let Some(p) = path.filter(|p| !p.is_empty()) {
                s.push_str(&self.path_string(&p));
                s.push_str(": ");
            }
        }
        b.write_summary(s);
        s.push(')');
    }

    /// The vertex a list or struct shares its structure with: one declared by exactly one
    /// reference to another value (`x: #a`).
    fn shared_target(&mut self, w: VertexId) -> Option<VertexId> {
        let cs = &self.store.v(w).conjuncts;
        let [c] = cs.as_slice() else { return None };
        let (ConjExpr::Expr(e), env) = (&c.expr, c.env) else {
            return None;
        };
        let e = *e;
        if !matches!(self.prog.ir(e), Ir::FieldRef { .. } | Ir::Selector { .. }) {
            return None;
        }
        let t = self.resolve(e, env).ok()??;
        let t = self.store.deref(t);
        (t != w).then_some(t)
    }

    /// Go's `MakeLetLabel` stores a one-based hexadecimal ID after the name.
    fn write_let(&self, s: &mut String, id: LetId, multi: bool) {
        s.push_str("let ");
        s.push_str(self.prog.let_name(id));
        let _ = write!(s, "#{:X}", self.prog.let_number(id));
        if multi {
            s.push('m');
        }
        s.push('=');
    }

    /// A field or element, so that an error in it prints with its path.
    fn write_arc(&mut self, s: &mut String, a: VertexId, depth: u32, failed: bool) {
        // The error being built includes its own enclosing value. Go's
        // compactNode prints only bottom when an error would repeat itself.
        if self
            .parked
            .last()
            .is_some_and(|c| self.underlying(a) == self.underlying(c.v))
        {
            s.push_str("_|_");
            return;
        }
        // Go's compact printer: a field not evaluated yet (no `BaseValue`, as the arcs of an
        // inline value only completed shallowly) is printed as its conjuncts.
        if self.store.v(a).status == Status::Unprocessed {
            // completeAllArcs leaves the cycle placeholder after a failed field.
            if failed {
                s.push_str("_|_(cycle error)");
                return;
            }
            let cs = self.store.v(a).conjuncts.clone();
            for (i, c) in cs.iter().enumerate() {
                if i > 0 {
                    s.push_str(" & ");
                }
                match &c.expr {
                    ConjExpr::Expr(x) => self.write_expr(s, *x, depth),
                    ConjExpr::Value(v, _) => self.write_value(s, v, depth),
                }
            }
            return;
        }
        self.expand(a);
        if let Some((origin, b)) = self.fault(a)
            && origin != a
        {
            self.write_bottom(s, &b, Some(origin));
            return;
        }
        // Go's printShared only uses a reference for a shared vertex with
        // children. Scalars keep their value, including in let bindings.
        let t = self.store.deref(a);
        if self.store.v(a).shared && !self.store.v(t).arcs.is_empty() {
            s.push_str("~(");
            self.write_debug_path(s, t);
            s.push(')');
            return;
        }
        // For a surviving disjunct or a shared empty composite, Go's
        // printShared pushes the target, then compactNode pushes it again.
        if t != a
            && (self.store.v(t).is_struct || self.store.v(t).is_list)
            && self.store.v(t).err.is_none()
        {
            self.write_path_reference(s, t);
            return;
        }
        match self.value_of(a) {
            Value::Bottom(b) => self.write_bottom(s, &b, Some(a)),
            v => self.write_value(s, &v, depth),
        }
    }

    fn write_debug_path(&self, s: &mut String, w: VertexId) {
        for (i, label) in self.path_of(w).into_iter().enumerate() {
            if i != 0 {
                s.push('.');
            }
            s.push_str(&self.debug_label(label));
        }
    }

    pub(super) fn write_path_reference(&self, s: &mut String, w: VertexId) {
        s.push_str("value at path '");
        self.write_debug_path(s, w);
        s.push('\'');
    }

    fn write_vertex(&mut self, s: &mut String, w: crate::store::VertexId, depth: u32) {
        crate::engine::grow_stack(|| self.write_vertex_inner(s, w, depth));
    }

    fn write_vertex_inner(&mut self, s: &mut String, w: crate::store::VertexId, depth: u32) {
        self.expand(w);
        let w = self.store.deref(w);
        // Go's `pushVertex`: a value inside itself is printed as its path.
        if self.printing.contains(&w) {
            self.write_path_reference(s, w);
            return;
        }
        self.printing.push(w);
        self.write_vertex_body(s, w, depth);
        self.printing.pop();
    }

    fn write_alternatives(
        &mut self,
        s: &mut String,
        w: VertexId,
        depth: u32,
        wrapped: Option<(VertexId, bool)>,
    ) {
        for (i, d) in self.store.v(w).disjunction_values().iter().enumerate() {
            if i > 0 {
                s.push_str(" | ");
            }
            if d.mode == DefaultMode::Is {
                s.push('*');
            }
            if let Some((target, shared)) = wrapped
                && let Value::Vertex(a) = d.value
                && (self.store.v(a).is_struct || self.store.v(a).is_list)
            {
                // A second Wrap shares the alternatives of the first.
                if shared && self.print_shared_path(s, target, a) {
                    continue;
                }
                self.write_wrapped_path(s, target);
            } else if let Value::Vertex(a) = d.value
                && self.store.v(a).shared
            {
                self.write_arc(s, a, depth + 1, false);
            } else {
                self.write_value(s, &d.value, depth + 1);
            }
        }
    }

    fn write_vertex_body(&mut self, s: &mut String, w: crate::store::VertexId, depth: u32) {
        let x = self.store.v(w).clone();
        if let Some(b) = &x.err {
            self.write_bottom(s, b, Some(w));
            return;
        }
        if (x.is_list || x.is_struct)
            && let Some(t) = self.shared_target(w)
        {
            // Structure shared with another value (`x: #a`): Go prints a reference to it.
            s.push_str("~(");
            self.write_debug_path(s, t);
            s.push(')');
            return;
        }
        if x.is_disjunction {
            self.write_alternatives(s, w, depth, None);
            return;
        }
        if x.is_list {
            s.push('[');
            let mut first = true;
            let mut failed = false;
            for a in x.arcs {
                if self.store.v(a).label.as_index().is_none() {
                    continue;
                }
                if !first {
                    s.push(',');
                }
                first = false;
                self.write_arc(s, a, depth + 1, failed);
                failed |= x.is_disjunct && self.fatal_child(a).is_some();
            }
            // Go prints an open list by its elements only.
            s.push(']');
            return;
        }
        // Before a field mismatch is recorded, a non-concrete embedding
        // still displays the fields that made it a struct.
        if x.is_struct
            || (x.scalar.is_none()
                && x.arcs.iter().any(|&a| {
                    let field = self.store.v(a);
                    field.label.is_regular() && field.arc_type <= ArcType::Required
                }))
        {
            s.push('{');
            let mut first = true;
            let mut failed = false;
            let mut lets = x.let_arcs().iter().peekable();
            for i in 0..=x.arcs.len() {
                while let Some(l) = lets.next_if(|l| l.at <= i) {
                    let (id, env) = (l.id, l.env);
                    if !first {
                        s.push(',');
                    }
                    first = false;
                    self.write_let(s, id, env.is_none());
                    if let Some(&a) = env.and_then(|e| self.let_memo.get(&(e, id))) {
                        self.write_arc(s, a, depth + 1, failed);
                    } else {
                        self.write_expr(s, self.prog.let_expr(id), depth + 1);
                    }
                }
                let Some(&a) = x.arcs.get(i) else { break };
                let ax = self.store.v(a).clone();
                // A message saves the field IDs while their original
                // parent still owns the comprehension tasks. A completed
                // guard can leave a reserved field absent.
                let reservation = if ax.arc_type == ArcType::NotPresent {
                    let Some(parent) = ax.parent.filter(|&p| p != w) else {
                        continue;
                    };
                    let Some(comps) = self.store.v(parent).comps() else {
                        continue;
                    };
                    Some(!comps.active.is_empty())
                } else {
                    None
                };
                if !first {
                    s.push(',');
                }
                first = false;
                s.push_str(&self.debug_label(ax.label));
                if let Some(pending) = reservation {
                    s.push_str(if pending { "*:" } else { "-:_" });
                    continue;
                }
                match ax.arc_type {
                    ArcType::Optional => s.push('?'),
                    ArcType::Required => s.push('!'),
                    _ => {}
                }
                s.push(':');
                self.write_arc(s, a, depth + 1, failed);
                failed |= x.is_disjunct && self.fatal_child(a).is_some();
            }
            s.push('}');
            return;
        }
        if let Some(sc) = &x.scalar {
            self.write_value(s, sc, depth);
            return;
        }
        let (cs, extra) = self.ordered_validators(&x);
        // Go's compact printer names a conjunction that is a predeclared range (`int8`).
        if (!extra || x.kind == Kind::INT)
            && let Some(name) = crate::compile::builtin_range_name(&cs, extra)
        {
            s.push_str(name);
            return;
        }
        for (i, c) in cs.iter().enumerate() {
            if i > 0 {
                s.push_str(" & ");
            }
            self.write_value(s, c, depth + 1);
        }
        if extra {
            if !cs.is_empty() {
                s.push_str(" & ");
            }
            s.push_str(&x.kind.name());
        }
    }
}

impl Engine {
    /// An expression in compact source form, as Go prints a conjunct in messages
    /// (`conflicting values {a:1} and number`): struct and list literals with their
    /// declarations, references by name, binary expressions parenthesized.
    pub(crate) fn fmt_expr(&mut self, e: ExprId) -> String {
        let mut s = String::new();
        self.write_expr(&mut s, e, 0);
        s
    }

    fn write_expr(&mut self, s: &mut String, e: ExprId, depth: u32) {
        if let Some(name) = self.prog.ranges.get(&e) {
            s.push_str(name);
            return;
        }
        let d = depth + 1;
        match &self.prog.ir(e).clone() {
            Ir::Top => s.push('_'),
            // Go's compact printer adds the error of the `adt.Bottom` the literal compiles to.
            Ir::NoShare => s.push_str("_|_(no sharing)"),
            Ir::Bottom(msg) => {
                s.push_str("_|_(");
                s.push_str(
                    msg.as_deref()
                        .unwrap_or("explicit error (_|_ literal) in source"),
                );
                s.push(')');
            }
            Ir::Null => s.push_str("null"),
            Ir::Bool(b) => s.push_str(if *b { "true" } else { "false" }),
            Ir::Num(n) => s.push_str(&num_string(n)),
            Ir::Str(x) => s.push_str(&quote(x)),
            Ir::Bytes(b) => s.push_str(&quote_bytes(b, None)),
            Ir::Basic(k) => s.push_str(&k.name()),
            Ir::Interpolation {
                parts,
                exprs,
                bytes,
            } => {
                let q = if *bytes { '\'' } else { '"' };
                s.push(q);
                for (i, p) in parts.iter().enumerate() {
                    s.push_str(p);
                    if let Some(&x) = exprs.get(i) {
                        s.push_str("\\(");
                        self.write_expr(s, x, d);
                        s.push(')');
                    }
                }
                s.push(q);
            }
            Ir::Struct(id) => {
                s.push('{');
                let decls = &self.prog.strukt(*id).decls.clone();
                let lets = self.prog.struct_lets(*id).to_vec();
                let mut lets = lets.iter().peekable();
                let start = s.len();
                for i in 0..=decls.len() {
                    while let Some(&(_, id)) = lets.next_if(|l| l.0 as usize <= i) {
                        if s.len() > start {
                            s.push(',');
                        }
                        self.write_let(s, id, false);
                        self.write_expr(s, self.prog.let_expr(id), d);
                    }
                    let Some(decl) = decls.get(i) else { break };
                    if s.len() > start {
                        s.push(',');
                    }
                    self.write_decl(s, decl, d);
                }
                s.push('}');
            }
            Ir::List { elems, rest, .. } => {
                s.push('[');
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    match el {
                        ListElem::Vertex(w) => self.write_path_reference(s, *w),
                        ListElem::Expr(x) => self.write_expr(s, *x, d),
                        ListElem::Comprehension(c) => self.write_comprehension(s, c, d),
                    }
                }
                if let Some(r) = rest {
                    if !elems.is_empty() {
                        s.push(',');
                    }
                    s.push_str("...");
                    if let Some(t) = r {
                        self.write_expr(s, *t, d);
                    }
                }
                s.push(']');
            }
            Ir::FieldRef { label, .. } => s.push_str(&self.debug_label(*label)),
            Ir::LabelRef { .. } | Ir::ValueRef { .. } => {
                s.push_str(self.prog.ref_names.get(&e).map_or("_", |n| &**n));
            }
            Ir::LetRef { id, .. } => s.push_str(self.prog.let_name(*id)),
            Ir::Vertex(v) => self.write_vertex(s, *v, d),
            Ir::SelfRef => s.push_str("self"),
            Ir::Outer { x, .. } => self.write_expr(s, *x, d),
            Ir::Import(p) => self.write_import_ref(s, e, *p),
            Ir::Builtin(f) => self.write_builtin(s, *f),
            Ir::Selector { x, label } => {
                self.write_expr(s, *x, d);
                s.push('.');
                s.push_str(&self.debug_label(*label));
            }
            Ir::Index { x, index } => {
                self.write_expr(s, *x, d);
                s.push('[');
                self.write_expr(s, *index, d);
                s.push(']');
            }
            Ir::Slice { x, lo, hi } => {
                self.write_expr(s, *x, d);
                s.push('[');
                if let Some(lo) = lo {
                    self.write_expr(s, *lo, d);
                }
                s.push(':');
                if let Some(hi) = hi {
                    self.write_expr(s, *hi, d);
                }
                s.push(']');
            }
            Ir::Call {
                func, args, labels, ..
            } => {
                self.write_expr(s, *func, d);
                s.push('(');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    if let Some(Some(l)) = labels.get(i) {
                        s.push_str(&l.selector(&self.int));
                        s.push_str(": ");
                    }
                    self.write_expr(s, *a, d);
                }
                s.push(')');
            }
            Ir::Func(_) => self.write_fn(s, e, true),
            Ir::Unary { op, x } => {
                s.push_str(match op {
                    UnOp::Neg => "-",
                    UnOp::Pos => "+",
                    UnOp::Not => "!",
                });
                self.write_expr(s, *x, d);
            }
            Ir::Bound { op, x } => {
                s.push_str(op.token());
                self.write_expr(s, *x, d);
            }
            Ir::Binary { op, x, y } => self.write_binary(s, op.token(), *x, *y, d),
            Ir::Unify(x, y) => self.write_binary(s, "&", *x, *y, d),
            Ir::Disjunction { elems, .. } => {
                s.push('(');
                for (i, (x, default)) in elems.iter().enumerate() {
                    if i > 0 {
                        s.push('|');
                    }
                    if *default {
                        s.push('*');
                    }
                    self.write_expr(s, *x, d);
                }
                s.push(')');
            }
            Ir::Open(x) => {
                self.write_expr(s, *x, d);
                s.push_str("...");
            }
        }
        if self.prog.optional_refs.contains_key(&e) {
            s.push('?');
        }
    }

    fn write_binary(&mut self, s: &mut String, op: &str, x: ExprId, y: ExprId, depth: u32) {
        s.push('(');
        self.write_expr(s, x, depth);
        s.push(' ');
        s.push_str(op);
        s.push(' ');
        self.write_expr(s, y, depth);
        s.push(')');
    }

    fn write_decl(&mut self, s: &mut String, decl: &Decl, depth: u32) {
        let suffix = |a: &ArcType| match a {
            ArcType::Optional => "?",
            ArcType::Required => "!",
            _ => "",
        };
        match decl {
            Decl::Field { label, arc, value } => {
                s.push_str(&self.debug_label(*label));
                s.push_str(suffix(arc));
                s.push(':');
                self.write_expr(s, *value, depth);
            }
            Decl::Dynamic {
                key, arc, value, ..
            } => {
                self.write_expr(s, *key, depth);
                s.push_str(suffix(arc));
                s.push(':');
                self.write_expr(s, *value, depth);
            }
            Decl::Pattern { filter, value } => {
                s.push('[');
                self.write_expr(s, *filter, depth);
                s.push_str("]:");
                self.write_expr(s, *value, depth);
            }
            Decl::Ellipsis => s.push_str("..."),
            Decl::Embed(x) => self.write_expr(s, *x, depth),
            Decl::Comprehension(c) => self.write_comprehension(s, c, depth),
        }
    }

    fn write_comprehension(&mut self, s: &mut String, c: &Comprehension, depth: u32) {
        for clause in &c.clauses {
            match clause {
                Clause::For {
                    key, value, src, ..
                } => {
                    s.push_str("for ");
                    if let Some(k) = key {
                        s.push_str(&k.selector(&self.int));
                    } else {
                        s.push('_');
                    }
                    s.push_str(", ");
                    s.push_str(&value.selector(&self.int));
                    s.push_str(" in ");
                    self.write_expr(s, *src, depth);
                    s.push(' ');
                }
                Clause::If(x, _) => {
                    s.push_str("if ");
                    self.write_expr(s, *x, depth);
                    s.push(' ');
                }
                Clause::Try { binding, .. } => {
                    s.push_str("try ");
                    if let Some((label, expr)) = binding {
                        s.push_str(&label.selector(&self.int));
                        s.push_str(" = ");
                        self.write_expr(s, *expr, depth);
                        s.push(' ');
                    }
                }
                Clause::Let { label, expr } => {
                    s.push_str("let ");
                    s.push_str(&label.selector(&self.int));
                    s.push_str(" = ");
                    self.write_expr(s, *expr, depth);
                    s.push(' ');
                }
            }
        }
        self.write_expr(s, c.body, depth);
        if let Some(fb) = c.fallback {
            s.push_str(
                if matches!(c.clauses.as_slice(), [Clause::If(..) | Clause::Try { .. }]) {
                    " else "
                } else {
                    " fallback "
                },
            );
            self.write_expr(s, fb, depth);
        }
    }
}

/// A number as Go's compact printer writes it in messages (`numString`): apd's form
/// (`1E+3`), with `.0` added to a float that has neither exponent nor point.
fn num_string(n: &crate::num::Num) -> String {
    let mut s = n.to_json();
    if !n.is_int() && !s.contains(['e', 'E', '.']) {
        s.push_str(".0");
    }
    s
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use crate::builtin::Registry;
    use crate::label::Label;
    use crate::store::ConjExpr;
    use crate::{Runtime, SourceFile};
    use cuecue_syntax::{FileId, parse_file};

    /// The compact source form of the expression declaring each top-level field.
    fn exprs(src: &str) -> Vec<String> {
        let p = parse_file(src, FileId(0));
        let mut rt = Runtime::new(Registry::with_core());
        let id = rt.declare_package("main");
        let files = [SourceFile {
            file: 0,
            ast: &p.ast,
            src,
        }];
        assert_eq!(rt.compile_package(id, "main", &files, &|_| None).len(), 0);
        let root = rt.root(id);
        let eng = &mut rt.eng;
        eng.expand(root);
        let names = ["a", "b", "c", "d"];
        let mut out = Vec::new();
        for n in names {
            let l = Label::ident(&mut eng.int, n, "");
            let Some(a) = eng.store.arc(root, l) else {
                break;
            };
            let ConjExpr::Expr(e) = eng.store.v(a).conjuncts[0].expr else {
                panic!("not an expression")
            };
            out.push(eng.fmt_expr(e));
        }
        out
    }

    #[test]
    fn shared_paths_identify_the_package_of_hidden_fields() {
        let mut rt = Runtime::new(Registry::with_core());
        let eng = &mut rt.eng;
        let root = eng.store.new_vertex(Label::index(0), None);
        let label = Label::ident(&mut eng.int, "_mode", "example.org/config");
        let v = eng.store.new_vertex(label, Some(root));
        let mut out = String::new();
        eng.write_path_reference(&mut out, v);
        assert_eq!(out, "value at path '_mode(example.org/config)'");
    }

    #[test]
    fn builtin_package_is_a_label() {
        use crate::builtin::{Package, Val};
        use crate::kind::Kind;
        use crate::value::{Validator, Value};

        let mut registry = Registry::with_core();
        let path = "example.org/check";
        registry.register(
            Package::new(path).validator("Valid", &[Kind::STRING], |_| Ok(Val::bool(true))),
        );
        let id = registry.lookup(path, "Valid").unwrap();
        let mut rt = Runtime::new(registry);
        let validator = Value::Validator(Validator::bare(id, vec![]).into());
        assert_eq!(
            rt.eng.fmt_value(&validator),
            r#""example.org/check".Valid()"#
        );
        assert_eq!(
            rt.eng.fmt_value(&Value::Func(id, None)),
            r#""example.org/check".Valid"#
        );
    }

    #[test]
    fn compact_source_form() {
        assert_eq!(exprs("let _source = 1\na: {v: _source}"), ["{v:_source}"]);
        assert_eq!(exprs("a: {x: 1, let L = x, y: L}"), ["{x:1,let L#1=x,y:L}"]);
        let got = exprs(
            "a: {x: 1, y?: string, [=~\"^z\"]: int, ...}\nb: [1, \"s\", ...int]\n\
             c: *1 | >2 & <5\nd: a.x + len(b)\n",
        );
        assert_eq!(
            got,
            [
                "{x:1,y?:string,[=~\"^z\"]:int,...}",
                "[1,\"s\",...int]",
                "(*1|(>2 & <5))",
                "(a.x + len(b))",
            ]
        );
    }
}
