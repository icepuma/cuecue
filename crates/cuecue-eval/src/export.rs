//! Export (`cue export`): regular fields only, every value concrete, as an [`Exported`] tree
//! or JSON.

use std::fmt::Write as _;
use std::sync::Arc;

use crate::engine::Engine;
use crate::error::{Bottom, ErrCode};
use crate::ir::ArcType;
use crate::kind::DefaultMode;
use crate::label::Label;
use crate::store::VertexId;
use crate::value::Value;

/// An error found while exporting, with the path where it occurred.
#[derive(Clone, Debug)]
pub struct ExportError {
    pub path: Vec<Label>,
    pub err: Arc<Bottom>,
    /// Made by the check itself (Go's `Validate` with `ctx.Newf`: a missing required field,
    /// an incomplete value) rather than an error the value already had.
    pub made: bool,
}

/// An exported value: plain data, field order as `cue export` writes it.
#[derive(Clone, Debug)]
pub enum Exported {
    Null,
    Bool(bool),
    Num(crate::num::Num),
    String(String),
    Bytes(Vec<u8>),
    List(Vec<Exported>),
    Struct(Vec<(String, Exported)>),
}

/// Deep values (a 100,000-level field chain exports to YAML in Go) drop iteratively: the
/// derived drop would recurse once per level.
impl Drop for Exported {
    fn drop(&mut self) {
        let mut stack = Vec::new();
        take_children(self, &mut stack);
        while let Some(mut x) = stack.pop() {
            take_children(&mut x, &mut stack);
        }
    }
}

fn take_children(x: &mut Exported, stack: &mut Vec<Exported>) {
    match x {
        Exported::List(xs) => stack.append(xs),
        Exported::Struct(fs) => stack.extend(fs.drain(..).map(|(_, v)| v)),
        _ => {}
    }
}

impl Exported {
    /// Compact JSON (bytes as base64 strings).
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        crate::engine::grow_stack(|| self.write_json_inner(out));
    }

    fn write_json_inner(&self, out: &mut String) {
        match self {
            Exported::Null => out.push_str("null"),
            Exported::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Exported::Num(n) => {
                let _ = n.write_json(out);
            }
            Exported::String(s) => write_string(out, s),
            Exported::Bytes(b) => write_string(out, &base64(b)),
            Exported::List(xs) => {
                out.push('[');
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    x.write_json(out);
                }
                out.push(']');
            }
            Exported::Struct(fs) => {
                out.push('{');
                for (i, (k, x)) in fs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(out, k);
                    out.push(':');
                    x.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportMode {
    Strict,
    Lenient,
    Yaml,
}

struct Exporter<'a> {
    eng: &'a mut Engine,
    yaml: bool,
    /// `MarshalJSON` runs in a fresh context, only after validation succeeds.
    json: Option<crate::Stats>,
    errs: Vec<ExportError>,
    /// Hidden fields and definitions already checked, including shared failures.
    checked: crate::hash::FxSet<VertexId>,
    /// The references of the shared vertices on the path (Go's `validator.sharedPositions`).
    shared: Vec<crate::ir::Pos>,
    /// Shared vertices reached through a field sharing them (Go's `validator.visited`): their
    /// errors are reported through the first such field only.
    visited: crate::hash::FxSet<VertexId>,
    /// Inside a shared vertex reached before: errors are not reported again.
    muted: u32,
    /// The first value without a data form (a function): Go's marshaling stops there,
    /// after validation found no error.
    unconvertible: Option<ExportError>,
    /// Struct vertices in visit order. Go orders fields only after validation.
    structs: std::collections::VecDeque<VertexId>,
    /// The path of the vertex being exported: one stack, pushed and popped per level, so a
    /// deep value does not copy its path at every level.
    path: Vec<Label>,
}

impl Engine {
    fn yaml_function_error(&self, value: &Value) -> String {
        let unsupported =
            |node: &str, kind: &str| format!("yaml: unsupported node {node} (*ast.{kind})");
        match value {
            Value::Func(id, _) => {
                let name = &self.registry.func(*id).expect("registered builtin").name;
                if let Some((path, _)) = name.rsplit_once('.') {
                    unsupported(
                        &format!("import {}", crate::label::quote(path)),
                        "ImportDecl",
                    )
                } else {
                    unsupported(name, "Ident")
                }
            }
            Value::Fn(f) => {
                // Go reparses each function in a synthetic file with the
                // experiment enabled. A generated conjunction has no position.
                let literal = |id| {
                    let src = format!("@experiment(functions)\n\n{}", self.prog.func_src(id));
                    let ast = cuecue_syntax::parse_file(&src, cuecue_syntax::FileId(0)).ast;
                    let [cuecue_syntax::Decl::Embed(expr)] = ast[ast.file.decls] else {
                        return None;
                    };
                    let pos = cuecue_syntax::SourceMap::new(&src).line_col(ast[expr].span.start);
                    Some((cuecue_format::debug_expr(&ast, &src, expr), pos))
                };
                let Some((text, pos)) = literal(f.head.lit) else {
                    return unsupported(self.prog.func_src(f.head.lit), "Func");
                };
                if f.types.is_empty() {
                    format!(
                        "{}:\n    {}:{}",
                        unsupported(&text, "Func"),
                        pos.line,
                        pos.col
                    )
                } else {
                    let mut expr = format!("({text})");
                    for ty in &f.types {
                        let t = literal(ty.lit).map_or_else(
                            || self.prog.func_src(ty.lit).to_owned(),
                            |(text, _)| text,
                        );
                        let _ = write!(expr, "&({t})");
                    }
                    unsupported(&expr, "BinaryExpr")
                }
            }
            _ => unreachable!("only functions lack a YAML data form"),
        }
    }

    // A cached or imported value can already be final before the host sets
    // limits. Check it when it is visited, without forcing any other fields.
    pub(crate) fn check_finalized_size(&mut self, w: VertexId) -> Result<(), Arc<Bottom>> {
        self.check_host_limits()?;
        let node = self.store.v(w);
        // A list can also have definitions and hidden fields. Apply each
        // limit to its own labels, just as when adding declarations.
        if node.is_list && node.arcs.len() > self.size_limits.max_list_len {
            let count = node
                .arcs
                .iter()
                .filter(|&&id| {
                    let arc = self.store.v(id);
                    arc.label.as_index().is_some() && arc.arc_type == ArcType::Member
                })
                .count();
            self.check_list_size(count)?;
        }
        let node = self.store.v(w);
        if node.arcs.len() > self.size_limits.max_struct_fields {
            let count = node
                .arcs
                .iter()
                .filter(|&&id| {
                    let arc = self.store.v(id);
                    arc.label.as_index().is_none() && arc.arc_type != ArcType::NotPresent
                })
                .count();
            self.check_struct_size(count)?;
        }
        match &self.store.v(w).scalar {
            Some(Value::Str(s)) => self.check_string_size(s.len()),
            Some(Value::Bytes(b)) => self.check_string_size(b.len()),
            _ => Ok(()),
        }
    }

    /// A host stop applies to the whole job. A CUE disjunction or `try`
    /// cannot recover from cancellation or a depleted budget.
    pub(crate) fn stopped_export(&self, v: VertexId) -> Option<Vec<ExportError>> {
        let reason = self.stop_reason()?;
        Some(vec![ExportError {
            path: self.path_of(v),
            err: Bottom::eval(reason).arc(),
            made: true,
        }])
    }

    /// Exports `v` as compact JSON, or returns every error found.
    pub fn export_json(&mut self, v: VertexId) -> Result<String, Vec<ExportError>> {
        self.export_json_data(v).map(|x| x.to_json())
    }

    /// Build the data tree for a JSON encoder with its own formatting options.
    pub fn export_json_data(&mut self, v: VertexId) -> Result<Exported, Vec<ExportError>> {
        if self.store.zero == Some(v) {
            if let Some(errors) = self.stopped_export(v) {
                return Err(errors);
            }
            return Ok(Exported::Null);
        }
        self.export_inner(v, Some(crate::Stats::default()), ExportMode::Strict)
    }

    /// Exports `v` as data, or returns every error found.
    pub fn export(&mut self, v: VertexId) -> Result<Exported, Vec<ExportError>> {
        self.export_inner(v, None, ExportMode::Strict)
    }

    /// Keep incomplete data as null while still reporting conflicts and host limits.
    pub fn export_lenient(&mut self, v: VertexId) -> Result<Exported, Vec<ExportError>> {
        self.export_inner(v, None, ExportMode::Lenient)
    }

    /// YAML encodes the final syntax tree, including function literals.
    pub fn export_yaml_data(&mut self, v: VertexId) -> Result<Exported, Vec<ExportError>> {
        self.export_inner(v, None, ExportMode::Yaml)
    }

    fn export_inner(
        &mut self,
        v: VertexId,
        json: Option<crate::Stats>,
        mode: ExportMode,
    ) -> Result<Exported, Vec<ExportError>> {
        self.finalize(v);
        let path = self.path_of(v);
        let mut x = Exporter {
            eng: self,
            yaml: mode == ExportMode::Yaml,
            json,
            errs: Vec::new(),
            checked: crate::hash::FxSet::default(),
            shared: Vec::new(),
            visited: crate::hash::FxSet::default(),
            muted: 0,
            unconvertible: None,
            structs: std::collections::VecDeque::new(),
            path,
        };
        let mut out = x.vertex(v);
        if let Some(errors) = x.eng.stopped_export(v) {
            return Err(errors);
        }
        // The traversal already emits null for incomplete leaves. Keep
        // all hard errors, including those in hidden fields and definitions.
        if mode == ExportMode::Lenient {
            x.errs.retain(|e| !e.err.is_incomplete());
        }
        if x.errs.is_empty()
            && let Some(reader) = x.json
        {
            x.eng.stats.counts.add(&reader);
        }
        if let (true, Some(e)) = (x.errs.is_empty(), x.unconvertible.take()) {
            return Err(vec![e]);
        }
        if x.errs.is_empty() {
            x.order_fields(&mut out);
            Ok(out)
        } else {
            for e in &mut x.errs {
                x.eng.render_error(&mut e.err);
            }
            // Go Value.toErr wraps each error with the exported value. A
            // pathless error uses that value's path, even in a nested field.
            if !x.path.is_empty() {
                for e in &mut x.errs {
                    apply_value_path(&mut e.err, &x.path);
                }
            }
            Err(x.errs)
        }
    }
}

fn apply_value_path(err: &mut Arc<Bottom>, path: &[Label]) {
    if err.path.as_ref().is_some_and(Vec::is_empty) {
        Arc::make_mut(err).path = Some(path.to_vec());
    }
    if !err.children.is_empty() {
        for child in &mut Arc::make_mut(err).children {
            apply_value_path(child, path);
        }
    }
}

impl Exporter<'_> {
    fn unconvertible(&mut self, err: Bottom) {
        if self.unconvertible.is_none() {
            self.unconvertible = Some(ExportError {
                path: self.path.clone(),
                err: err.arc(),
                made: true,
            });
        }
    }

    /// Records `err` at the current path.
    fn err(&mut self, err: Arc<Bottom>) {
        self.push_err(err, false);
    }

    /// Records `err`, made by the export itself, at the current path.
    fn made_err(&mut self, err: Arc<Bottom>) {
        self.push_err(err, true);
    }

    fn push_err(&mut self, err: Arc<Bottom>, made: bool) {
        // A resolver can propagate the same failure to a different
        // vertex. ValidateAll counts that Bottom once, even when both
        // vertices are exported. Independent failures keep their paths.
        if self.muted > 0 || (!made && self.errs.iter().any(|e| Arc::ptr_eq(&e.err, &err))) {
            return;
        }
        let path = err
            .path
            .as_deref()
            .filter(|p| p.is_empty())
            .unwrap_or(&self.path);
        let path = path.to_vec();
        self.errs.push(ExportError { path, err, made });
    }

    /// Runs `f` with `l` pushed on the path.
    fn at<R>(&mut self, l: Label, f: impl FnOnce(&mut Self) -> R) -> R {
        self.path.push(l);
        let r = f(self);
        self.path.pop();
        r
    }

    fn incomplete(&mut self, v: &Value, w: Option<VertexId>) {
        let s = self.eng.fmt_value(v);
        self.incomplete_msg(&s, w);
    }

    fn incomplete_msg(&mut self, s: &str, w: Option<VertexId>) {
        let mut b = Bottom::incomplete(format!("incomplete value {s}"));
        if let Some(w) = w {
            let w = self.eng.store.deref(w);
            b = b
                .at_all(&self.eng.value_pos(w))
                .at_all(&self.eng.incomplete_conjunct_positions(w))
                .at_all(&self.shared);
        }
        self.made_err(b.arc());
    }

    fn vertex(&mut self, v: VertexId) -> Exported {
        let n = self.shared.len();
        if let Some(p) = self.eng.shared_position(v) {
            self.shared.push(p);
        }
        // Go validates each dereferenced node once (`visited`); the value is still exported.
        let w = self.eng.store.deref(v);
        let mute = w != v && !self.visited.insert(w);
        self.muted += u32::from(mute);
        let out = crate::engine::grow_stack(|| self.vertex_inner(v));
        self.muted -= u32::from(mute);
        self.shared.truncate(n);
        out
    }

    /// Visit children in the original order before changing their parent's order.
    fn order_fields(&mut self, value: &mut Exported) {
        match value {
            Exported::List(items) => {
                for item in items {
                    crate::engine::grow_stack(|| self.order_fields(item));
                }
            }
            Exported::Struct(fields) => {
                let v = self
                    .structs
                    .pop_front()
                    .expect("one vertex per exported struct");
                for (_, child) in &mut *fields {
                    crate::engine::grow_stack(|| self.order_fields(child));
                }
                let order = self.eng.field_order(v);
                if order != self.eng.store.v(v).arcs {
                    let rank: crate::hash::FxMap<_, _> = order
                        .into_iter()
                        .enumerate()
                        .filter_map(|(i, a)| {
                            let l = self.eng.store.v(a).label;
                            l.is_regular().then(|| (self.eng.int.str(l.sym()), i))
                        })
                        .collect();
                    fields.sort_unstable_by_key(|(name, _)| rank[name.as_str()]);
                }
            }
            _ => {}
        }
    }

    fn vertex_inner(&mut self, v: VertexId) -> Exported {
        self.eng.finalize(v);
        let w = self.eng.store.deref(v);
        if self.eng.check_finalized_size(w).is_err() {
            return Exported::Null;
        }
        let x = self.eng.store.v(w);
        if let Some(mut e) = x.err.clone() {
            // ConcreteDefault exports the selected value at the path of
            // the disjunction, including when a reference led to it.
            if e.is_unplaced_cycle() && self.eng.is_selected_default(w) {
                apply_value_path(&mut e, &self.eng.err_path(w));
            }
            // ValidateAll reports the failure of a shared vertex once.
            // A partial visit in a definition ignored incomplete errors.
            if e.is_incomplete() || self.checked.insert(w) {
                self.err(e);
            }
            return Exported::Null;
        }
        if x.is_disjunction {
            let ds = x.disjuncts().to_vec();
            let defaults: Vec<_> = ds.iter().filter(|d| d.mode == DefaultMode::Is).collect();
            if defaults.len() == 1 {
                let d = defaults[0].value.clone();
                return self.value(&d);
            }
            if defaults.len() > 1 {
                // Go reports the default: the disjunction of the defaults, unmarked.
                let s: Vec<String> = defaults
                    .iter()
                    .map(|d| self.eng.fmt_value(&d.value))
                    .collect();
                let mut b = Bottom::incomplete(format!("incomplete value {}", s.join(" | ")));
                b = b
                    .at_all(&self.eng.value_pos(w))
                    .at_all(&self.eng.default_conjunct_positions(w))
                    .at_all(&self.shared);
                self.made_err(b.arc());
                return Exported::Null;
            }
            self.incomplete(&Value::Vertex(w), Some(w));
            return Exported::Null;
        }
        // ConcreteDefault copies a selected alternative without its
        // node state. Its children still belong to the original context.
        if let Some(reader) = &mut self.json
            && !self.eng.is_selected_default(w)
        {
            // appendJSON evaluates the selected value. structValData checks
            // the kind with a second evaluation of that same receiver.
            self.eng.stat_foreign_read(w, reader);
            if x.is_struct {
                self.eng.stat_foreign_read(w, reader);
            }
        }
        if x.is_list {
            let arcs = x.arcs.clone();
            let mut out = Vec::with_capacity(arcs.len());
            for a in arcs {
                let label = self.eng.store.v(a).label;
                if label.as_index().is_none() {
                    self.other_arc(a);
                    continue;
                }
                // Iterator.Next finalizes the original arc before Default
                // selects the value that appendJSON will read.
                if let Some(reader) = &mut self.json {
                    self.eng.stat_foreign_read(a, reader);
                }
                out.push(self.at(label, |x| x.vertex(a)));
            }
            return Exported::List(out);
        }
        if x.is_struct {
            // Go validates shared targets at the first path in insertion order.
            // Apply output order only after visiting their values.
            let arcs = x.arcs.clone();
            self.structs.push_back(w);
            let mut out = Vec::with_capacity(arcs.len());
            for &a in &arcs {
                let ax = self.eng.store.v(a);
                let (label, at) = (ax.label, ax.arc_type);
                if !label.is_regular() {
                    self.other_arc(a);
                    continue;
                }
                match at {
                    ArcType::Member => {}
                    ArcType::Required => {
                        let b = self.eng.required_not_present(a).at_all(&self.shared);
                        self.at(label, |x| x.made_err(b.arc()));
                        continue;
                    }
                    _ => continue,
                }
                out.push((label.name(&self.eng.int), self.at(label, |x| x.vertex(a))));
            }
            return Exported::Struct(out);
        }
        // Definitions and hidden fields of a scalar (embedded scalars) are still checked.
        let arcs = x.arcs.clone();
        for a in arcs {
            self.other_arc(a);
        }
        let val = self.eng.value_of(w);
        // A non-concrete scalar is reported where it was written.
        let open = match &val {
            Value::Vertex(x) => *x == w,
            Value::Bottom(_) => false,
            v => !v.is_concrete_scalar(),
        };
        if open {
            self.incomplete(&val, Some(w));
            Exported::Null
        } else {
            self.value(&val)
        }
    }

    /// Checks definitions and hidden fields for errors without exporting them.
    fn other_arc(&mut self, a: VertexId) {
        if self.eng.store.v(a).arc_type != ArcType::Member {
            return;
        }
        let label = self.eng.store.v(a).label;
        self.at(label, |x| x.check(a));
    }

    fn check(&mut self, a: VertexId) {
        self.eng.finalize(a);
        let w = self.eng.store.deref(a);
        if self.checked.insert(w) && self.eng.check_finalized_size(w).is_ok() {
            self.check_arcs(w);
        }
    }

    fn check_arcs(&mut self, w: VertexId) {
        let x = self.eng.store.v(w);
        if let Some(e) = x.err.clone() {
            if e.code != ErrCode::Incomplete && e.code != ErrCode::Cycle {
                self.err(e);
            }
            return;
        }
        let arcs = x.arcs.clone();
        for c in arcs {
            if self.eng.store.v(c).arc_type == ArcType::Member {
                let label = self.eng.store.v(c).label;
                self.at(label, |x| x.check(c));
            }
        }
    }

    fn value(&mut self, v: &Value) -> Exported {
        if self.eng.check_scalar_size(v).is_err() {
            return Exported::Null;
        }
        match v {
            Value::Null => Exported::Null,
            Value::Bool(b) => Exported::Bool(*b),
            Value::Num(n) => Exported::Num(n.clone()),
            Value::Str(s) => Exported::String(s.to_string()),
            Value::Bytes(b) => Exported::Bytes(b.to_vec()),
            Value::Vertex(w) => self.vertex(*w),
            Value::Bottom(b) => {
                self.err(b.clone());
                Exported::Null
            }
            Value::Fn(_) | Value::Func(..) if self.yaml => {
                if self.unconvertible.is_none() {
                    let msg = self.eng.yaml_function_error(v);
                    self.unconvertible = Some(ExportError {
                        path: Vec::new(),
                        err: Bottom::eval(msg).arc(),
                        made: true,
                    });
                }
                Exported::Null
            }
            // Go's `Value.appendJSON`: a function has no JSON form.
            Value::Fn(f) => {
                let s = self.eng.debug_value(v);
                let pos = self.eng.prog.pos(f.head.lit);
                let msg = format!(
                    "cannot convert value {} of type *adt.FuncValue to JSON",
                    crate::label::quote(&s)
                );
                self.unconvertible(Bottom::eval(msg).at(pos));
                Exported::Null
            }
            Value::Func(..) => {
                let s = self.eng.fmt_value(v);
                let msg = format!(
                    "cannot convert value {} of type *adt.Builtin to JSON",
                    crate::label::quote(&s)
                );
                self.unconvertible(Bottom::eval(msg));
                Exported::Null
            }
            other => {
                self.incomplete(other, None);
                Exported::Null
            }
        }
    }
}

/// Writes a JSON string literal.
pub(crate) fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for ch in b.chunks(3) {
        let n = (u32::from(ch[0]) << 16)
            | (u32::from(*ch.get(1).unwrap_or(&0)) << 8)
            | u32::from(*ch.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= ch.len() {
                s.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}
