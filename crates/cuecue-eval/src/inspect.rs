//! Introspection of evaluated values, for schema export and code generation (Go's
//! `cue.Value.Fields`, `Expr`, `Default`, `IncompleteKind`, `ReferencePath`, `Attribute`, ...).

mod compare;
mod dep;
mod equal;
mod expr;
mod selector;
mod subsume;
mod syntax;
pub(crate) mod trim;

pub use dep::{Dependency, DependencyVisitor};
pub use expr::Op;
pub use selector::SelectorType;
pub use subsume::SubsumeOptions;
pub use syntax::{Clause, Decl, Elem, Expr, Hoisted, LinkTarget, PivotSession};

use crate::engine::closedness::Closing;
use crate::export::ExportError;
use crate::ir::{ArcType, Ir};
use crate::kind::{DefaultMode, Kind};
use crate::label::{Feature, Label};
use crate::num::Num;
use crate::runtime::Runtime;
use crate::store::{ConjExpr, Conjunct, VertexId};
use crate::value::Value;

/// Go compares CommentGroup.Text but prints the original group.
fn doc_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut blank = true;
    text.trim_end_matches([' ', '\t', '\r', '\n'])
        .lines()
        .map(|line| line.trim_end_matches([' ', '\t', '\r']))
        .filter(move |line| {
            let keep = !blank || !line.is_empty();
            blank = line.is_empty();
            keep
        })
}

/// A selector for a field or list element, as in Go's cue.Value.Allows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Selector<'a> {
    /// An invalid reference path, with errors in selector order.
    Invalid(&'a [String]),
    /// A regular string label, including names that start with # or _.
    Field(&'a str),
    /// An optional regular field (`a?:`).
    Optional(&'a str),
    /// A required regular field (`a!:`).
    Required(&'a str),
    Index(u32),
    /// Look up a list constraint even beyond the fixed prefix.
    OptionalIndex(u32),
    RequiredIndex(u32),
    AnyString,
    OptionalAnyString,
    RequiredAnyString,
    AnyIndex,
    OptionalAnyIndex,
    RequiredAnyIndex,
    /// A definition name, with or without the leading `#`.
    Definition(&'a str),
    OptionalDefinition(&'a str),
    RequiredDefinition(&'a str),
    /// A hidden field or definition and its package ID.
    Hidden(&'a str, &'a str),
    OptionalHidden(&'a str, &'a str),
    RequiredHidden(&'a str, &'a str),
    Pattern,
    OptionalPattern,
    RequiredPattern,
    /// An evaluated pattern from a field iterator.
    Filter(&'a PatternLabel),
    OptionalFilter(&'a PatternLabel),
    RequiredFilter(&'a PatternLabel),
}

/// The printed filter expression and label type of a pattern selector.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatternLabel {
    pub expression: String,
    pub is_index: bool,
}

/// A field (or list element) of a struct, as listed by [`Runtime::fields`].
#[derive(Clone, Debug)]
pub struct FieldInfo {
    pub label: Label,
    /// The name as written in data (`a`, `#A`, `_h`, `a b`; list index as a number).
    pub name: String,
    /// The name as a CUE selector (`"a b"` quoted).
    pub selector: String,
    /// `a?:`
    pub optional: bool,
    /// `a!:`
    pub required: bool,
    pub value: VertexId,
    pub doc: Option<String>,
    /// The doc comment was written after a blank line.
    pub section: bool,
    pub attrs: Vec<Attr>,
    /// Doc comments right before the closing brace of a struct this field ends, each with
    /// whether it follows a blank line; they print after the field.
    pub trailing: Vec<(String, bool)>,
}

impl FieldInfo {
    /// `#a` (also `_#a`).
    pub fn is_definition(&self) -> bool {
        self.label.is_def()
    }

    /// `_a` (also `_#a`).
    pub fn is_hidden(&self) -> bool {
        self.label.is_hidden()
    }
}

/// A field attribute `@name(body)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr {
    pub name: String,
    pub body: String,
}

/// A concrete scalar.
#[derive(Clone, Debug)]
pub enum Literal {
    Null,
    Bool(bool),
    Num(Num),
    String(String),
    Bytes(Vec<u8>),
}

/// A constraint of a value besides its kind: a bound (`>=1`, `=~"a"`, `!=null`) or a validator
/// (`strings.MinRunes(3)`).
#[derive(Clone, Debug)]
pub enum Constraint {
    /// `op` is the operator token: `<`, `<=`, `>`, `>=`, `!=`, `==`, `=~`, `!~`.
    Bound { op: &'static str, value: Literal },
    /// `name` is qualified with the import path (`strings.MinRunes`).
    Validator { name: String, args: Vec<Literal> },
}

/// The alternatives of a disjunction.
#[derive(Clone, Debug)]
pub struct Disjunction {
    pub values: Vec<VertexId>,
    /// The index of the default, if exactly one alternative is marked.
    pub default: Option<usize>,
    /// For each alternative, where it points if it was written as a reference
    /// (`null | #B`).
    pub references: Vec<Option<Reference>>,
}

/// The package root with either its reference labels or the invalid index errors.
pub type ReferencePath = (VertexId, Result<Vec<Label>, Vec<String>>);

/// Where a reference points: a path in a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The import path of the package holding the target (`""` for an unnamed root).
    pub package: String,
    /// Selectors from the package root (`["#Base", "env"]`).
    pub path: Vec<String>,
}

impl Runtime {
    /// Expand the value and follow its sharing chain, as in Go's `DerefValue`.
    pub fn resolved(&mut self, v: VertexId) -> VertexId {
        self.eng.expand(v);
        self.eng.store.deref(v)
    }

    // Expansion can return a cached or thawed node evaluated under other limits.
    // Check just the requested node before copying its contents to the host.
    pub(crate) fn checked_read(&mut self, v: VertexId) -> Option<VertexId> {
        let w = self.resolved(v);
        self.eng.check_finalized_size(w).ok()?;
        Some(w)
    }

    /// The regular members of a struct in export order, or list elements in index order.
    pub fn walk_members(&mut self, v: VertexId) -> (VertexId, Vec<VertexId>) {
        let Some(w) = self.checked_read(v) else {
            return (v, Vec::new());
        };
        let x = self.eng.store.v(w);
        // Go's List iterator takes the dereferenced list as its parent.
        // Struct iteration retains the reference that led to the struct.
        if x.is_list {
            let elements = x
                .arcs
                .iter()
                .copied()
                .filter(|&a| self.eng.store.v(a).label.as_index().is_some())
                .collect();
            return (w, elements);
        }
        let mut arcs = self.eng.field_order(w);
        arcs.retain(|&a| {
            let child = self.eng.store.v(a);
            child.arc_type == ArcType::Member && child.label.is_regular()
        });
        (v, arcs)
    }

    /// The fields of a struct (or elements of a list) in declaration order, including
    /// optional, required, hidden fields and definitions.
    pub fn fields(&mut self, v: VertexId) -> Vec<FieldInfo> {
        let Some(w) = self.checked_read(v) else {
            return Vec::new();
        };
        let arcs = self.eng.field_order(w);
        let mut out = Vec::with_capacity(arcs.len());
        for a in arcs {
            let x = self.eng.store.v(a);
            let (label, at) = (x.label, x.arc_type);
            if at == ArcType::NotPresent {
                continue;
            }
            let (docs, attrs, section) = self.meta(a);
            let trailing = self.trailing(a);
            // Go's format joins a field's doc comment groups with an empty `//` line
            // (`mergeDocComments`).
            let doc = (!docs.is_empty()).then(|| docs.join("\n\n"));
            out.push(FieldInfo {
                label,
                name: label.name(&self.eng.int),
                selector: label.selector(&self.eng.int),
                optional: at == ArcType::Optional,
                required: at == ArcType::Required,
                value: a,
                doc,
                section,
                attrs,
                trailing,
            });
        }
        out
    }

    /// Go's structValOpts returns a separate error value for each missing
    /// required field. The original constraint remains available to callers.
    pub fn missing_required_field(&mut self, field: VertexId) -> VertexId {
        let source = self.eng.store.v(field);
        let mut value = crate::store::Vertex::new(source.label, source.parent);
        value.conjuncts.clone_from(&source.conjuncts);
        value.arc_type = ArcType::Member;
        value.err = Some(self.eng.required_not_present(field).arc());
        value.kind = Kind::BOTTOM;
        value.status = crate::store::Status::Final;
        self.eng.store.push_vertex(value)
    }

    /// The overlay of a disjunction shares its field declaration and path.
    pub(crate) fn declaration_vertex(&self, v: VertexId) -> VertexId {
        let x = self.eng.store.v(v);
        if x.is_disjunct
            && let Some(parent) = x.parent
            && self.eng.store.v(parent).is_disjunction
        {
            return parent;
        }
        v
    }

    /// Go's `finalizeDisjunctions` clears the conjuncts of individual
    /// alternatives. A selected default retains the original declaration.
    fn source_conjuncts(&self, v: VertexId) -> &[Conjunct] {
        let owner = self.declaration_vertex(v);
        let x = self.eng.store.v(owner);
        if owner != v
            && x.disjuncts()
                .iter()
                .any(|d| matches!(d.value, Value::Vertex(w) if w == v))
        {
            return &[];
        }
        &x.conjuncts
    }

    /// The doc comment and attributes declared with the field `v`.
    fn meta(&self, v: VertexId) -> (Vec<String>, Vec<Attr>, bool) {
        let mut docs: Vec<String> = Vec::new();
        let mut section = false;
        let mut attrs = Vec::new();
        for c in self.source_conjuncts(v) {
            let ConjExpr::Expr(e) = c.expr else { continue };
            let Some(m) = self.eng.prog.meta.get(&e) else {
                continue;
            };
            if let Some(d) = &m.doc
                && !docs.iter().any(|text| doc_lines(text).eq(doc_lines(d)))
            {
                section |= docs.is_empty() && m.section;
                docs.push(d.to_string());
            }
            for (n, b) in &m.attrs {
                attrs.push(Attr {
                    name: n.to_string(),
                    body: b.to_string(),
                });
            }
        }
        (docs, attrs, section)
    }

    /// The doc comments after the declarations of field `v` that end a struct, each once
    /// (Go's `extractDocs` keeps those of `Position != 0`, skipping repeated texts).
    fn trailing(&self, v: VertexId) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = Vec::new();
        for c in self.source_conjuncts(v) {
            let ConjExpr::Expr(e) = c.expr else { continue };
            if let Some((d, section)) = self.eng.prog.meta.get(&e).and_then(|m| m.trailing.as_ref())
                && !out.iter().any(|(t, _)| doc_lines(t).eq(doc_lines(d)))
            {
                out.push((d.to_string(), *section));
            }
        }
        out
    }

    /// The doc comment of the first declaration of field `v` that has one (Go's
    /// `Value.Doc()[0]`).
    pub fn first_doc(&self, v: VertexId) -> Option<String> {
        self.source_conjuncts(v).iter().find_map(|c| {
            let ConjExpr::Expr(e) = c.expr else {
                return None;
            };
            self.eng
                .prog
                .meta
                .get(&e)?
                .doc
                .as_ref()
                .map(ToString::to_string)
        })
    }

    /// Distinct field documentation groups in declaration order.
    pub fn doc_groups(&self, v: VertexId) -> Vec<String> {
        self.meta(v).0
    }

    /// The field documentation groups joined with a newline.
    pub fn doc(&self, v: VertexId) -> Option<String> {
        let docs = self.doc_groups(v);
        (!docs.is_empty()).then(|| docs.join("\n"))
    }

    /// The body of the first field attribute `@name(...)` of `v`.
    pub fn attribute(&self, v: VertexId, name: &str) -> Option<String> {
        self.meta(v)
            .1
            .into_iter()
            .find(|a| a.name == name)
            .map(|a| a.body)
    }

    /// Whether `v` itself is incomplete (its value is an incomplete error, such as an
    /// unresolved comprehension or a non-concrete operand): Go's printers then show its
    /// conjuncts as written.
    pub fn is_incomplete(&mut self, v: VertexId) -> bool {
        self.incomplete_error(v).is_some()
    }

    /// The message of the incomplete error [`is_incomplete`](Self::is_incomplete) finds
    /// (`required field missing: a`).
    pub fn incomplete_error(&mut self, v: VertexId) -> Option<String> {
        let w = self.resolved(v);
        let x = self.eng.store.v(w);
        let e = x.err.as_ref().filter(|e| e.is_incomplete())?;
        (!x.conjuncts.is_empty()).then(|| e.msg.clone())
    }

    /// The kinds `v` can still take (Go `IncompleteKind`).
    pub fn incomplete_kind(&mut self, v: VertexId) -> Kind {
        if self.eng.finalized_fault(v).is_some() {
            return Kind::BOTTOM;
        }
        // A disjunction is of the kinds of its terms (Go's `Disjunction.Kind`), unevaluated
        // as `disjunction` splits them; a disjunct (such as the vertex `default` returns, Go's
        // `ConcreteDefault`) is of its own value.
        if !self.eng.store.v(v).is_disjunct
            && let Some(d) = self.expr_disjunction(v)
        {
            return d.values.iter().fold(Kind::BOTTOM, |k, &x| {
                k | self.eng.kind_of(&Value::Vertex(x))
            });
        }
        // Go's `Vertex.Kind`: `_|_` for an incomplete value too.
        self.eng.kind_of(&Value::Vertex(v))
    }

    /// The alternatives of `v` if it is an unresolved disjunction. A value declared by one
    /// disjunction expression is split like Go's `Expr()`: one alternative per term, references
    /// kept and not evaluated (so `n?: null | #T` inside `#T` keeps `#T`). A disjunct (such as
    /// the vertex [`Runtime::default`] returns) is not split, as it is one of the alternatives.
    pub fn disjunction(&mut self, v: VertexId) -> Option<Disjunction> {
        if !self.eng.store.v(v).is_disjunct
            && let Some(d) = self.expr_disjunction(v)
        {
            return Some(d);
        }
        // Preserve term order for references to a disjunction, too.
        let w = self.resolved(v);
        let x = self.eng.store.v(w);
        x.is_disjunction
            .then(|| x.disjuncts().to_vec())
            .map(|ds| self.disjunction_terms(ds))
    }

    /// The alternatives of `v` as evaluated (Go's `Disjunction.Values`), if it is an
    /// unresolved disjunction. With `defaults`, only its defaults when it has several, as
    /// Go's `Vertex.Default` gives them.
    pub fn evaluated_disjunction(&mut self, v: VertexId, defaults: bool) -> Option<Disjunction> {
        let w = self.resolved(v);
        let x = self.eng.store.v(w);
        if !x.is_disjunction {
            return None;
        }
        let mut ds = x.disjunction_values();
        if defaults && ds.iter().filter(|d| d.mode == DefaultMode::Is).count() > 1 {
            ds.retain(|d| d.mode == DefaultMode::Is);
        }
        Some(self.disjunction_terms(ds))
    }

    /// Number of leading defaults in [`Self::evaluated_disjunction`] (Go's
    /// `Disjunction.NumDefaults`). Unlike [`Self::default`], this includes ties.
    pub fn disjunction_default_count(&mut self, v: VertexId) -> usize {
        let w = self.resolved(v);
        let x = self.eng.store.v(w);
        if !x.is_disjunction {
            return 0;
        }
        x.disjuncts()
            .iter()
            .filter(|d| d.mode == DefaultMode::Is)
            .count()
    }

    fn disjunction_terms(&mut self, ds: Vec<crate::store::Disjunct>) -> Disjunction {
        let mut marked = (0..ds.len()).filter(|&i| ds[i].mode == DefaultMode::Is);
        let default = marked.next().filter(|_| marked.next().is_none());
        let references = vec![None; ds.len()];
        let values = ds
            .into_iter()
            .map(|d| self.eng.value_vertex(d.value))
            .collect();
        Disjunction {
            values,
            default,
            references,
        }
    }

    fn expr_disjunction(&mut self, v: VertexId) -> Option<Disjunction> {
        let cs = self.eng.store.v(v).conjuncts.clone();
        let [c] = cs.as_slice() else { return None };
        let ConjExpr::Expr(e) = c.expr else {
            return None;
        };
        let Ir::Disjunction { elems, .. } = self.eng.prog.ir(e) else {
            return None;
        };
        let elems = elems.clone();
        let mut marked = (0..elems.len()).filter(|&i| elems[i].1);
        let default = marked.next().filter(|_| marked.next().is_none());
        let mut values = Vec::with_capacity(elems.len());
        let mut references = Vec::with_capacity(elems.len());
        for (x, _) in elems {
            references.push(
                self.expr_reference(x, c.env)
                    .and_then(|r| self.describe_reference(r)),
            );
            // Detached: a reference to an enclosing definition is not a structural cycle here.
            let t = self.eng.store.new_vertex(Label::index(0), None);
            let tx = self.eng.store.vm(t);
            tx.arc_type = ArcType::Member;
            tx.conjuncts.push(Conjunct {
                expr: ConjExpr::Expr(x),
                env: c.env,
                close: c.close,
            });
            values.push(t);
        }
        Some(Disjunction {
            values,
            default,
            references,
        })
    }

    /// Go's `Value.Default`, including tied defaults and explicit open lists.
    pub fn concrete_default(&mut self, v: VertexId) -> Option<VertexId> {
        self.eng.expand(v);
        self.eng.concrete_default(v)
    }

    /// The default of a disjunction `v`, if it has exactly one.
    pub fn default(&mut self, v: VertexId) -> Option<VertexId> {
        let w = self.resolved(v);
        if !self.eng.store.v(w).is_disjunction {
            return None;
        }
        self.eng.default_vertex(w)
    }

    /// How the scalar `v` was written, when not in its canonical form (`0x1`, `"r\n"`):
    /// the text of its first literal conjunct (Go's `extractBasic`). The conjuncts of an
    /// element of a list literal are its literals; those of a field are not (Go's conjunct
    /// source is then the field).
    pub fn literal_text(&mut self, v: VertexId) -> Option<String> {
        let prog = &self.eng.prog;
        self.eng
            .store
            .v(v)
            .conjuncts
            .iter()
            .find_map(|c| match c.expr {
                ConjExpr::Expr(e)
                    if matches!(prog.ir(e), Ir::Num(_) | Ir::Str(_) | Ir::Bytes(_)) =>
                {
                    Some(prog.lit_text(e).map(ToOwned::to_owned))
                }
                _ => None,
            })?
    }

    /// The concrete scalar value of `v`, if any (defaults applied).
    pub fn literal(&mut self, v: VertexId) -> Option<Literal> {
        let w = self.checked_read(v)?;
        let val = self.eng.value_of(w);
        let val = match val {
            Value::Vertex(d) if self.eng.store.v(self.eng.store.deref(d)).is_disjunction => {
                let d = self.eng.store.deref(d);
                let dv = self.eng.default_vertex(d)?;
                let dv = self.checked_read(dv)?;
                self.eng.value_of(dv)
            }
            other => other,
        };
        literal(&val)
    }

    // Bound and validator operands can be stored inline, without a vertex
    // of their own. Check those literals without expanding referenced fields.
    fn checked_constraints(&mut self, v: VertexId) -> Vec<(Value, crate::Pos)> {
        let Some(w) = self.checked_read(v) else {
            return Vec::new();
        };
        let constraints = self.eng.store.v(w).constraints().to_vec();
        for (c, _) in &constraints {
            let args = match c {
                Value::Bound(_, b, ..) => std::slice::from_ref(b.as_ref()),
                Value::Validator(vd) => vd.args.as_slice(),
                _ => continue,
            };
            if args.iter().any(|a| self.eng.check_scalar_size(a).is_err()) {
                return Vec::new();
            }
        }
        constraints
    }

    /// Bounds and validators constraining `v` that a concrete value has not settled.
    pub fn constraints(&mut self, v: VertexId) -> Vec<Constraint> {
        let mut out = Vec::new();
        for (c, _) in self.checked_constraints(v) {
            match c {
                Value::Bound(op, b, ..) => {
                    if let Some(value) = literal(&b) {
                        out.push(Constraint::Bound {
                            op: op.token(),
                            value,
                        });
                    }
                }
                Value::Validator(vd) => {
                    let name = self
                        .eng
                        .registry
                        .func(vd.func)
                        .map_or_else(Default::default, |f| f.name.clone());
                    out.push(Constraint::Validator {
                        name,
                        args: vd.args.iter().filter_map(literal).collect(),
                    });
                }
                _ => {}
            }
        }
        out
    }

    /// The validators of `v` with every argument as a value, including non-literal ones
    /// (`matchN(>=1, [{a!: int}])`, `list.MatchN(1, #S)`), in the order of
    /// `constraints`.
    pub fn validators(&mut self, v: VertexId) -> Vec<(String, Vec<VertexId>)> {
        let mut out = Vec::new();
        for (c, _) in self.checked_constraints(v) {
            if let Value::Validator(vd) = c {
                let name = self
                    .eng
                    .registry
                    .func(vd.func)
                    .map_or_else(Default::default, |f| f.name.clone());
                let mut args = Vec::with_capacity(vd.args.len());
                for arg in &vd.args {
                    args.push(self.eng.value_vertex(arg.clone()));
                    if self.stop_reason().is_some() {
                        return Vec::new();
                    }
                }
                out.push((name, args));
            }
        }
        out
    }

    /// Whether struct `v` is declared open with `...` (`{a!: number, ...}`), as opposed to
    /// merely not closed.
    pub fn is_explicitly_open(&mut self, v: VertexId) -> bool {
        let w = self.resolved(v);
        self.eng.explicitly_open(w)
    }

    /// Whether a selector is permitted, even if it is absent.
    pub fn allows(&mut self, v: VertexId, selector: Selector<'_>) -> bool {
        let feature = match selector.unconstrained() {
            Selector::Field(name) => Feature::Field(self.string_label(name)),
            Selector::Index(i) => Feature::Index(i),
            Selector::AnyIndex => Feature::AnyIndex,
            Selector::AnyString => Feature::AnyString,
            _ => return true,
        };
        self.eng.finalize(v);
        let w = self.eng.store.deref(v);
        // Value.Allows checks an effective struct ellipsis before Vertex.Accept
        // checks the label kind. An ellipsis in a separate conjunct cannot
        // override a closed group, and this exception does not recurse into
        // disjunction alternatives.
        (self.eng.explicitly_open(w) && self.eng.is_open_struct(w))
            || self.eng.accepts_feature(w, feature)
    }

    /// The constraints that match every string, or top for a bare ellipsis.
    pub fn any_field(&mut self, v: VertexId) -> Option<VertexId> {
        let w = self.checked_read(v)?;
        self.constraint_field(w, Label::ANY_STRING)
    }

    /// Go's `Vertex.MatchAndInsert` checks admission before instantiating
    /// patterns. Only a specific label binds the dynamic name.
    pub(crate) fn constraint_field(&mut self, w: VertexId, label: Label) -> Option<VertexId> {
        self.instantiate_patterns(w, label, true)
    }

    /// The intersection of declared patterns that match all string labels.
    pub fn string_pattern(&mut self, v: VertexId) -> Option<VertexId> {
        let w = self.checked_read(v)?;
        self.instantiate_patterns(w, Label::ANY_STRING, false)
    }

    fn instantiate_patterns(
        &mut self,
        w: VertexId,
        label: Label,
        include_ellipsis: bool,
    ) -> Option<VertexId> {
        let any = label == Label::ANY_STRING;
        let feature = if any {
            Feature::AnyString
        } else {
            Feature::Field(label)
        };
        if !self.eng.accepts_feature(w, feature) {
            return None;
        }
        let mut conj = self.eng.matching_constraints(w, label);
        if include_ellipsis && conj.is_empty() && self.is_explicitly_open(w) {
            conj.push(self.ellipsis_top(w));
        }
        (!conj.is_empty()).then(|| self.constraint_vertex(Some(w), conj, label))
    }

    /// The constraint for elements past the fixed ones of list `v` (`[...T]`, Go
    /// `LookupPath(AnyIndex)`): top for `[...]`, none without an ellipsis (also for a list
    /// that is open data under `@experiment(openlists)`).
    pub fn any_element(&mut self, v: VertexId) -> Option<VertexId> {
        let w = self.checked_read(v)?;
        self.constraint_element(w, Label::ANY_INDEX)
    }

    pub(crate) fn constraint_element(&mut self, w: VertexId, label: Label) -> Option<VertexId> {
        let x = self.eng.store.v(w);
        if !x.is_list || crate::Engine::fixed_length_list(x) {
            return None;
        }
        Some(self.list_constraint(w, label, Some(w)))
    }

    fn list_constraint(&mut self, w: VertexId, label: Label, parent: Option<VertexId>) -> VertexId {
        let mut conj = self.eng.matching_constraints(w, label);
        if conj.is_empty() {
            conj.push(self.ellipsis_top(w));
        }
        self.constraint_vertex(parent, conj, label)
    }

    fn ellipsis_top(&mut self, parent: VertexId) -> Conjunct {
        Conjunct {
            expr: ConjExpr::value(Value::Top),
            env: self.eng.new_env(None, parent),
            close: crate::store::CloseCtx::default(),
        }
    }

    fn constraint_vertex(
        &mut self,
        parent: Option<VertexId>,
        conj: Vec<Conjunct>,
        label: Label,
    ) -> VertexId {
        let c = self.eng.store.new_vertex(label, parent);
        let x = self.eng.store.vm(c);
        x.arc_type = ArcType::Member;
        x.conjuncts = conj;
        c
    }

    /// Whether `v` is a list, and whether it is open (`[...]`).
    pub fn list_info(&mut self, v: VertexId) -> Option<bool> {
        let w = self.resolved(v);
        let x = self.eng.store.v(w);
        x.is_list.then_some(!crate::Engine::fixed_length_list(x))
    }

    /// Whether a definition or an explicit close operation closed this value.
    pub fn is_closed(&mut self, v: VertexId) -> bool {
        self.closing(v) != Closing::No
    }

    /// Whether this value was closed recursively through a definition.
    pub fn is_closed_recursively(&mut self, v: VertexId) -> bool {
        self.closing(v) == Closing::Recursively
    }

    // Value.IsClosed inspects every vertex in the forwarding chain. An
    // ellipsis can admit additional fields without removing the closing.
    fn closing(&mut self, v: VertexId) -> Closing {
        self.eng.expand(v);
        let mut closing = Closing::No;
        let mut current = Some(v);
        while let Some(id) = current {
            let node = self.eng.store.v(id);
            if node.closed_recursive {
                return Closing::Recursively;
            }
            for allowed in node.allowed() {
                closing = closing.max(self.eng.groups.closing(allowed.group));
            }
            current = node.forward;
        }
        closing
    }

    /// If `v` is declared by exactly one reference (`x: #A`, `x: pkg.#B`), where it points.
    pub fn reference(&mut self, v: VertexId) -> Option<Reference> {
        self.reference_path(v)
            .and_then(|r| self.describe_reference(r))
    }

    fn describe_reference(&self, (root, labels): ReferencePath) -> Option<Reference> {
        let labels = labels.ok()?;
        let package = self
            .eng
            .pkgs
            .iter()
            .find(|p| p.root == Some(root))
            .map_or_else(String::new, |p| p.path.clone());
        let path = labels.into_iter().map(|l| self.label_selector(l)).collect();
        Some(Reference { package, path })
    }

    /// The actual root and typed labels of a single reference (Go's `ReferencePath`).
    pub fn reference_path(&mut self, v: VertexId) -> Option<ReferencePath> {
        if self.eng.store.v(v).evaluated_data() {
            return None;
        }
        let cs = self.eng.store.v(v).conjuncts.clone();
        let [c] = cs.as_slice() else { return None };
        let ConjExpr::Expr(mut e) = c.expr else {
            return None;
        };
        let mut env = c.env;
        // Like Go's `ReferencePath`: a file holding a single embedding is that embedding,
        // and a disjunction with one surviving term (`*{port: 1} | #P`) is that term.
        if let Ir::Struct(sid) = self.eng.prog.ir(e)
            && self.eng.store.v(v).parent.is_none()
            && let [crate::ir::Decl::Embed(x)] = self.eng.prog.strukt(*sid).decls.as_slice()
        {
            e = *x;
            env = self.eng.new_env(Some(env), v);
        }
        if let Ir::Disjunction { elems, .. } = self.eng.prog.ir(e).clone()
            && let [x] = self.surviving(&elems, env, c.close).as_slice()
        {
            e = *x;
        }
        self.expr_reference(e, env)
    }

    fn expr_reference(
        &mut self,
        e: crate::ir::ExprId,
        env: crate::store::EnvId,
    ) -> Option<ReferencePath> {
        // A name or import, possibly with selectors and indices (Go's `reference` follows
        // `IndexExpr` with the label of the evaluated index); not a selection from an
        // inline expression (`({a: 1} & {}).a`).
        let mut base = e;
        let mut sels = Vec::new();
        let mut errors = Vec::new();
        loop {
            match self.eng.prog.ir(base).clone() {
                Ir::Selector { x, label } => {
                    sels.push(label);
                    base = x;
                }
                Ir::Index { x, index } => {
                    let raw = self.eng.eval_expr(index, env);
                    match self.reference_index(raw) {
                        Ok(label) => sels.push(label),
                        Err(error) => errors.push(error),
                    }
                    base = x;
                }
                _ => break,
            }
        }
        sels.reverse();
        errors.reverse();
        let finish = |root, path| {
            let labels = if errors.is_empty() {
                Ok(path)
            } else {
                Err(errors)
            };
            Some((root, labels))
        };
        // A field reference starts at its lexical frame, even when its target
        // is shared with another value or lies inside an unresolved disjunction.
        let (frame, label) = match *self.eng.prog.ir(base) {
            Ir::FieldRef { up, label } => {
                let frame = self.eng.store.env(self.eng.env_up(env, up)).vertex;
                // Comprehension variables and remade expression frames have no
                // package path of their own. Follow the binding to its target.
                if self.eng.store.v(frame).parent.is_none()
                    && !self.eng.pkgs.iter().any(|p| p.root == Some(frame))
                {
                    let target = self.eng.resolve(e, env).ok()??;
                    return finish(self.root_of(target), self.eng.path_of(target));
                }
                (frame, Some(label))
            }
            Ir::LabelRef { up } => (self.eng.store.env(self.eng.env_up(env, up)).vertex, None),
            Ir::ValueRef {
                up,
                field_alias: true,
            } => {
                let frame = self.eng.store.env(self.eng.env_up(env, up));
                (frame.vertex, frame.label)
            }
            // The scope operand made by Expr. Host literals lower their
            // embedded vertices to ConjExpr::Value before inspection.
            Ir::Vertex(scope) => (scope, None),
            Ir::Import(p) => return finish(self.eng.pkg_root(p), sels),
            _ => return None,
        };
        let mut path = self.eng.path_of(frame);
        path.extend(label);
        path.extend(sels);
        finish(self.root_of(frame), path)
    }

    // Go's valueToSel unwraps the index without choosing a default. Unlike
    // evaluation, reference inspection also accepts integral decimal values.
    fn reference_index(&mut self, raw: Value) -> Result<Label, String> {
        let value = match raw {
            Value::Vertex(v) => {
                let w = self.resolved(v);
                self.eng.store.v(w).scalar.clone()
            }
            other => Some(other),
        };
        match value {
            Some(Value::Str(s)) => Ok(self.string_label(&s)),
            Some(Value::Num(n)) => {
                let i = n
                    .value()
                    .int64()
                    .map_err(|msg| format!("invalid number: {msg}"))?;
                Selector::checked_index(i).map(Label::index)
            }
            _ => Err("dynamic selector".into()),
        }
    }

    /// The errors of `v`, definitions and hidden fields included (Go's `Value.Validate` with
    /// `Concrete(concrete)`, which is also final): with `concrete`, every value outside
    /// definitions must be concrete and every required field present.
    pub fn validate(&mut self, v: VertexId, concrete: bool) -> Vec<ExportError> {
        self.validate_with(v, crate::ValidateOptions::concrete(concrete))
    }

    /// Check all validation conditions selected by the caller.
    pub fn validate_with(
        &mut self,
        v: VertexId,
        options: crate::ValidateOptions,
    ) -> Vec<ExportError> {
        let cfg = crate::validate::Config {
            concrete: options.concrete,
            final_: options.concrete || options.final_data,
            disallow_cycles: options.disallow_cycles,
            ..crate::validate::Config::default()
        };
        self.eng.validate_all(v, cfg)
    }
}

fn literal(v: &Value) -> Option<Literal> {
    Some(match v {
        Value::Null => Literal::Null,
        Value::Bool(b) => Literal::Bool(*b),
        Value::Num(n) => Literal::Num(n.clone()),
        Value::Str(s) => Literal::String(s.to_string()),
        Value::Bytes(b) => Literal::Bytes(b.to_vec()),
        _ => return None,
    })
}
