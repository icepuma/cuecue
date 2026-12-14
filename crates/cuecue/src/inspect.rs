//! Introspection: fields, docs, attributes, kinds, disjunctions, constraints and references
//! of a value, for schema export and code generation (Go's `cue.Value` accessors).

use crate::attribute::{AttrKind, Attribute};
use crate::context::{Context, Value};
use crate::error::Error;
use cuecue_eval::{
    Attr, Conjunct, Constraint, Decl, Expr, Hoisted, Kind, Literal, Op, Reference, SrcKind,
    VertexId,
};

/// A field of a struct or an element of a list.
#[derive(Clone, Debug)]
pub struct Field {
    /// The name as written in data (`a`, `#A`, `_h`, `a b`; a list index as a number).
    pub name: String,
    /// The name as a CUE selector (`"a b"` quoted).
    pub selector: String,
    /// `a?:`
    pub optional: bool,
    /// `a!:`
    pub required: bool,
    pub value: Value,
    /// The doc comment of the field's declarations.
    pub doc: Option<String>,
    /// The doc comment was written after a blank line.
    pub section: bool,
    /// Field attributes in source order.
    pub attrs: Vec<Attr>,
    /// Doc comments right before the closing brace of a struct this field ends, each with
    /// whether it follows a blank line (Go's export keeps them after the field).
    pub trailing: Vec<(String, bool)>,
}

impl Field {
    /// `#a` (also `_#a`).
    pub fn is_definition(&self) -> bool {
        self.selector.starts_with('#') || self.selector.starts_with("_#")
    }

    /// `_a` (also `_#a`).
    pub fn is_hidden(&self) -> bool {
        self.selector.starts_with('_')
    }
}

/// A field returned by [`Context::pattern_fields`]. The filter selects
/// the labels to which the constraint applies.
#[derive(Clone, Debug)]
pub struct PatternField {
    pub filter: Value,
    pub value: Value,
    label: cuecue_eval::PatternLabel,
}

impl PatternField {
    pub fn selector(&self) -> crate::Selector<'_> {
        crate::Selector::Filter(&self.label)
    }

    pub fn is_index(&self) -> bool {
        self.label.is_index
    }
}

/// An item returned by [`Context::fields_with`]. Patterns precede named fields.
#[derive(Clone, Debug)]
pub enum FieldEntry {
    Pattern(PatternField),
    Field(Field),
}

impl FieldEntry {
    /// The typed selector, including field constraints and the package of a
    /// hidden label. Use [`crate::Path::from_selectors`] to own the selector
    /// before a mutable context operation such as [`Context::lookup_path`].
    pub fn selector<'a>(&'a self, ctx: &'a Context) -> crate::Selector<'a> {
        match self {
            Self::Pattern(pattern) => pattern.selector(),
            Self::Field(field) => {
                let label = ctx.rt.label(field.value.vertex(ctx.id));
                let selector = ctx.rt.path_selector(label);
                if field.optional {
                    selector.optional()
                } else if field.required {
                    selector.required()
                } else {
                    selector
                }
            }
        }
    }

    /// The label and constraint flags for this entry.
    pub fn field_type(&self, ctx: &Context) -> crate::SelectorType {
        self.selector(ctx).selector_type()
    }

    /// The field value or the constraint applied to each matching label.
    pub fn value(&self) -> Value {
        match self {
            Self::Pattern(pattern) => pattern.value,
            Self::Field(field) => field.value,
        }
    }

    /// Whether this entry is an optional field. Patterns are separate constraints.
    pub fn is_optional(&self) -> bool {
        matches!(self, Self::Field(field) if field.optional)
    }
}

/// Options applied in order by [`Context::fields_with`], as in Go CUE's `Value.Fields`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldOption {
    /// Include hidden fields, definitions and optional fields.
    All,
    /// Omit hidden fields, definitions and optional fields. Report missing required fields.
    Final,
    /// Require concrete data when checking the operand's kind.
    Concrete,
    /// Include or exclude hidden fields and definitions together.
    Hidden(bool),
    Definitions(bool),
    Optional(bool),
    Patterns(bool),
}

/// An unresolved disjunction.
#[derive(Clone, Debug)]
pub struct Disjunction {
    pub values: Vec<Value>,
    /// Index of the default, if exactly one alternative is marked `*`.
    pub default: Option<usize>,
    /// Where each alternative points if it was written as a reference (`null | #B`).
    pub references: Vec<Option<Reference>>,
}

impl Context {
    /// The fields of struct `v` (elements of a list) in order: regular, optional, required,
    /// hidden fields and definitions.
    pub fn fields(&mut self, v: Value) -> Vec<Field> {
        self.rt
            .fields(v.vertex(self.id))
            .into_iter()
            .map(|f| Field {
                name: f.name,
                selector: f.selector,
                optional: f.optional,
                required: f.required,
                value: self.child(v, f.value),
                doc: f.doc,
                section: f.section,
                attrs: f.attrs,
                trailing: f.trailing,
            })
            .collect()
    }

    /// Iterate over the selected default, keeping errors on their individual fields.
    /// With no options, include regular fields and report missing required fields.
    pub fn fields_with(
        &mut self,
        v: Value,
        options: &[FieldOption],
    ) -> Result<Vec<FieldEntry>, crate::flow::TaskError> {
        let mut hidden = false;
        let mut definitions = false;
        let mut optional = false;
        let mut patterns = false;
        let mut explicit_visibility = false;
        let mut concrete = false;
        let mut final_data = false;
        for &option in options {
            match option {
                FieldOption::All | FieldOption::Final => {
                    let all = option == FieldOption::All;
                    hidden = all;
                    definitions = all;
                    optional = all;
                    final_data |= !all;
                }
                FieldOption::Concrete => {
                    concrete = true;
                    final_data = true;
                    if !explicit_visibility {
                        hidden = false;
                        definitions = false;
                    }
                }
                FieldOption::Hidden(include) => {
                    explicit_visibility = true;
                    hidden = include;
                    definitions = include;
                }
                FieldOption::Definitions(include) => {
                    explicit_visibility = true;
                    definitions = include;
                }
                FieldOption::Optional(include) => optional = include,
                FieldOption::Patterns(include) => patterns = include,
            }
        }
        let selected = self.resolved_default(v);
        let selected_id = selected.vertex(self.id);
        // Go permits scalar operands when inspecting schema fields. A
        // child's error must not prevent iteration over its siblings.
        if !hidden
            && !definitions
            && !patterns
            && !self
                .rt
                .child_error(selected_id)
                .is_some_and(|(origin, err)| {
                    origin != selected_id || (!final_data && err.is_incomplete())
                })
        {
            self.check_selected_kind(selected, Kind::STRUCT, v)?;
        }
        let check = |ctx: &Self| {
            ctx.check_running()
                .map_err(crate::flow::TaskError::from_error)
        };
        let fields = self.fields(selected);
        check(self)?;
        let mut entries = Vec::new();
        if patterns {
            entries.extend(self.pattern_fields(v).into_iter().map(FieldEntry::Pattern));
            check(self)?;
        }
        for mut field in fields {
            if (field.is_definition() && (!definitions || concrete))
                || (field.is_hidden() && !hidden)
                || (field.optional && !optional)
            {
                continue;
            }
            if field.required && (!optional || final_data) {
                let id = self.rt.missing_required_field(field.value.vertex(self.id));
                check(self)?;
                field.value = field.value.with_vertex(id);
                field.required = false;
            }
            if selected != v {
                field.value = self.child(v, field.value.vertex(self.id));
            }
            entries.push(FieldEntry::Field(field));
        }
        Ok(entries)
    }

    /// The doc comment of field `v`.
    pub fn doc(&self, v: Value) -> Option<String> {
        self.rt.doc(v.vertex(self.id))
    }

    /// Distinct field documentation groups in declaration order.
    pub fn doc_groups(&self, v: Value) -> Vec<String> {
        self.rt.doc_groups(v.vertex(self.id))
    }

    /// The doc comment of the first declaration of field `v` that has one.
    pub fn first_doc(&self, v: Value) -> Option<String> {
        self.rt.first_doc(v.vertex(self.id))
    }

    /// The body of field attribute `@name(...)` of `v`.
    pub fn attribute(&self, v: Value, name: &str) -> Option<String> {
        self.rt.attribute(v.vertex(self.id), name)
    }

    /// The first field attribute with this name. A missing attribute has an
    /// [`Attribute::err`] and retains its requested name.
    pub fn field_attribute(&self, v: Value, name: &str) -> Attribute {
        self.rt
            .field_attributes(v.vertex(self.id))
            .into_iter()
            .find(|(a, _)| a.name == name)
            .map_or_else(
                || Attribute::missing(name),
                |(a, _)| Attribute::new(a, AttrKind::FIELD),
            )
    }

    /// The parsed attributes selected by `mask`, in field then declaration order.
    pub fn attributes(&mut self, v: Value, mask: AttrKind) -> Vec<Attribute> {
        self.collect_attributes(v, mask, Attribute::new)
    }

    /// The raw field attributes of `v`, then the declaration attributes of its struct.
    pub fn value_attributes(&mut self, v: Value) -> Vec<Attr> {
        self.collect_attributes(v, AttrKind::VALUE, |a, _| a)
    }

    fn collect_attributes<T>(
        &mut self,
        v: Value,
        mask: AttrKind,
        convert: impl Fn(Attr, AttrKind) -> T,
    ) -> Vec<T> {
        let vertex = v.vertex(self.id);
        let mut out = Vec::new();
        if mask.contains(AttrKind::FIELD) {
            out.extend(
                self.rt
                    .field_attributes(vertex)
                    .into_iter()
                    .map(|(attr, _)| convert(attr, AttrKind::FIELD)),
            );
        }
        if mask.contains(AttrKind::DECL) {
            out.extend(
                self.rt
                    .decl_attributes(vertex)
                    .into_iter()
                    .map(|(attr, _)| convert(attr, AttrKind::DECL)),
            );
        }
        out
    }

    /// The kinds `v` can still take (Go `IncompleteKind`).
    pub fn incomplete_kind(&mut self, v: Value) -> Kind {
        self.rt.incomplete_kind(v.vertex(self.id))
    }

    /// The alternatives of `v` if it is an unresolved disjunction.
    pub fn disjunction(&mut self, v: Value) -> Option<Disjunction> {
        self.rt.disjunction(v.vertex(self.id)).map(|d| Disjunction {
            values: d.values.into_iter().map(|id| self.id.value(id)).collect(),
            default: d.default,
            references: d.references,
        })
    }

    /// The alternatives of `v` as evaluated, if it is an unresolved disjunction; with
    /// `defaults`, only its defaults when it has several (see
    /// [`cuecue_eval::Runtime::evaluated_disjunction`]).
    pub(crate) fn evaluated_disjunction(
        &mut self,
        v: Value,
        defaults: bool,
    ) -> Option<Disjunction> {
        self.rt
            .evaluated_disjunction(v.vertex(self.id), defaults)
            .map(|d| Disjunction {
                values: d.values.into_iter().map(|id| self.id.value(id)).collect(),
                default: d.default,
                references: d.references,
            })
    }

    /// Go's `Value.Default`. A tie keeps the marked alternatives as an
    /// unmarked disjunction. An explicit open list defaults to its fixed prefix.
    pub fn default(&mut self, v: Value) -> Option<Value> {
        self.rt
            .concrete_default(v.vertex(self.id))
            .map(|id| v.with_vertex(id))
    }

    /// The concrete scalar of `v` (default applied), if any.
    pub fn literal(&mut self, v: Value) -> Option<Literal> {
        self.rt.literal(v.vertex(self.id))
    }

    /// How the scalar `v` was written, when not in its canonical form (see
    /// [`cuecue_eval::Runtime::literal_text`]).
    pub fn literal_text(&mut self, v: Value) -> Option<String> {
        self.rt.literal_text(v.vertex(self.id))
    }

    /// The evaluated scalar `v` as simplified export prints it: its literal, or its kind and
    /// bounds (a predeclared type when they are exactly one, `int64`) and validators.
    pub fn scalar_syntax(&mut self, v: Value) -> Expr {
        self.rt.scalar_syntax(v.vertex(self.id))
    }

    /// Bounds and validators of `v` besides its kind.
    pub fn constraints(&mut self, v: Value) -> Vec<Constraint> {
        self.rt.constraints(v.vertex(self.id))
    }

    /// Whether a selector is allowed, including an optional or absent field.
    pub fn allows(&mut self, v: Value, selector: crate::Selector<'_>) -> bool {
        self.rt.allows(v.vertex(self.id), selector)
    }

    /// The value any regular field of struct `v` must unify with (`[string]: T`).
    pub fn any_field(&mut self, v: Value) -> Option<Value> {
        self.rt
            .any_field(v.vertex(self.id))
            .map(|id| self.id.value(id))
    }

    /// The intersection of declared patterns that match all strings. A bare
    /// ellipsis permits extra fields but does not declare a pattern.
    pub fn string_pattern(&mut self, v: Value) -> Option<Value> {
        self.rt
            .string_pattern(v.vertex(self.id))
            .map(|id| self.id.value(id))
    }

    /// The validators of `v` with every argument as a value, literal or not
    /// (`matchN(>=1, [{a!: int}])` gives `("matchN", [>=1, [{a!: int}]])`).
    pub fn validators(&mut self, v: Value) -> Vec<(String, Vec<Value>)> {
        self.rt
            .validators(v.vertex(self.id))
            .into_iter()
            .map(|(n, args)| (n, args.into_iter().map(|id| self.id.value(id)).collect()))
            .collect()
    }

    /// Whether struct `v` is declared open with `...` (`{a!: number, ...}`), as opposed to
    /// merely not closed.
    pub fn is_explicitly_open(&mut self, v: Value) -> bool {
        self.rt.is_explicitly_open(v.vertex(self.id))
    }

    /// The value elements past the fixed ones of list `v` must unify with (`[...T]`).
    pub fn any_element(&mut self, v: Value) -> Option<Value> {
        self.rt
            .any_element(v.vertex(self.id))
            .map(|id| self.id.value(id))
    }

    /// `Some(open)` if `v` is a list.
    pub fn list_info(&mut self, v: Value) -> Option<bool> {
        self.rt.list_info(v.vertex(self.id))
    }

    /// Whether a definition or an explicit close operation closed `v`.
    pub fn is_closed(&mut self, v: Value) -> bool {
        self.rt.is_closed(v.vertex(self.id))
    }

    /// Resolve `v` as data for unification, keeping constraints on nested values.
    /// This is Go CUE's `Value.Eval`. The original value is unchanged.
    pub fn eval(&mut self, v: Value) -> Value {
        v.with_vertex(self.rt.eval(v.vertex(self.id)))
    }

    /// Where `v` points if it is declared by exactly one reference (`x: #A`).
    pub fn reference(&mut self, v: Value) -> Option<Reference> {
        self.rt.reference(v.vertex(self.id))
    }

    /// Go's `Value.ReferencePath`. Get the root and absolute path of a single
    /// reference. The root can belong to an imported package. Use
    /// `ctx.lookup_path(root, &path.selectors())` to access the target.
    pub fn reference_path(&mut self, v: Value) -> Option<(Value, crate::Path)> {
        let (root, labels) = self.rt.reference_path(v.vertex(self.id))?;
        let path = match labels {
            Ok(labels) => {
                crate::Path::from_selectors(labels.into_iter().map(|l| self.rt.path_selector(l)))?
            }
            Err(errors) => crate::Path::invalid(errors),
        };
        Some((self.id.value(root), path))
    }

    /// Go's `cue.Dereference`: what `v` refers to when its single conjunct is a reference
    /// (resolved in that conjunct's environment, so it works below an unresolved
    /// disjunction), else `v`. A failed resolution returns an error value at the original path.
    pub fn dereference(&mut self, v: Value) -> Option<Value> {
        let id = self.rt.dereference(v.vertex(self.id))?;
        Some(self.at_original_path(v, id))
    }

    // Keep an alias's parent link for a value remade at the same field.
    // A reference target and an existing disjunct have their own paths.
    fn at_original_path(&self, v: Value, id: VertexId) -> Value {
        let base = v.vertex(self.id);
        if id == base
            || (self.linked_parent(v).is_some()
                && !self.rt.is_zero(id)
                && self.rt.parent(id) == self.rt.parent(base)
                && self.rt.label(id) == self.rt.label(base))
        {
            v.with_vertex(id)
        } else {
            self.id.value(id)
        }
    }

    fn expression_values(&mut self, v: Value, op: Op, ids: Vec<VertexId>) -> (Op, Vec<Value>) {
        let args = ids
            .into_iter()
            .map(|id| {
                let arg = self.at_original_path(v, id);
                // The semantic operands of and(list) and or(list) are children
                // of the remade list. Respect the parent link on the list.
                if matches!(op, Op::And | Op::Or)
                    && self.linked_parent(v).is_some()
                    && self.linked_parent(arg).is_none()
                    && self.rt.label(id).as_index().is_some()
                    && let Some(parent) = self.rt.parent(id)
                    && self.rt.list_info(parent).is_some()
                {
                    return self.child(v.with_vertex(parent), id);
                }
                arg
            })
            .collect();
        (op, args)
    }

    /// The top-level operation of `v` as written and its operands (Go's `Value.Expr`):
    /// `#Score & >0` is `(And, [#Score, >0])`, `>0` is `(Greater, [0])`, a call
    /// `(Call, [function, args...])`, a value with several conjuncts `And` of them.
    /// A slice always has three operands. Use [`Context::exists`] on each bound
    /// to tell an omitted bound from an explicit index.
    pub fn expr(&mut self, v: Value) -> (Op, Vec<Value>) {
        let (op, a) = self.rt.expr(v.vertex(self.id));
        self.expression_values(v, op, a)
    }

    /// [`Context::expr`] of `v`'s evaluated value (Go's `v.Eval().Expr()`): an unresolved
    /// disjunction is `Or` of its alternatives (also when it came from embedded
    /// disjunctions), bounds come simplified (`int32 & >10 & <1000` is
    /// `(And, [>10, <1000, int])`, a lone `>0` is `(Greater, [0])`); others `(None, [v])`.
    pub fn eval_expr(&mut self, v: Value) -> (Op, Vec<Value>) {
        let (op, a) = self.rt.eval_expr(v.vertex(self.id));
        self.expression_values(v, op, a)
    }

    /// The kind of `v` if it is concrete (Go's `Value.Kind`): structs and lists count, a
    /// value with only bounds or validators is `BOTTOM`.
    pub fn kind(&mut self, v: Value) -> Kind {
        self.rt.kind(v.vertex(self.id))
    }

    /// Reports whether the value itself is concrete, including terminal errors.
    /// A struct or list may still contain incomplete members.
    pub fn is_concrete(&mut self, v: Value) -> bool {
        self.rt.is_concrete(v.vertex(self.id))
    }

    /// Visit regular members depth first, as in Go's `Value.Walk`.
    /// Returning false from `before` on a struct or list omits its children
    /// and its `after` call. Leaves always receive both calls.
    pub fn walk(
        &mut self,
        root: Value,
        mut before: impl FnMut(&mut Self, Value) -> bool,
        mut after: impl FnMut(&mut Self, Value),
    ) {
        let mut stack = vec![(root, false)];
        while let Some((v, leaving)) = stack.pop() {
            if leaving {
                after(self, v);
                continue;
            }
            let container = matches!(self.kind(v), Kind::STRUCT | Kind::LIST);
            let descend = before(self, v);
            if !container {
                after(self, v);
            } else if descend {
                stack.push((v, true));
                let (parent, children) = self.rt.walk_members(v.vertex(self.id));
                let parent = v.with_vertex(parent);
                stack.extend(
                    children
                        .into_iter()
                        .rev()
                        .map(|id| (self.child(parent, id), false)),
                );
            }
        }
    }

    /// The builtin function `v` is, qualified (`strings.MinRunes`, `close`).
    pub fn func_name(&mut self, v: Value) -> Option<String> {
        self.rt.func_name(v.vertex(self.id))
    }

    /// The conjuncts of `v` as written (Go's `Value.Source`).
    pub fn syntax(&mut self, v: Value) -> Vec<Expr> {
        self.rt.syntax(v.vertex(self.id))
    }

    /// `v` as `cue def` prints it: literal structs merged, references and other
    /// expressions kept as written (`x: #Def & {5}`).
    pub fn def_syntax(&mut self, v: Value) -> Expr {
        self.rt.def_syntax(v.vertex(self.id))
    }

    /// Whether `v` itself is incomplete (an unresolved comprehension, a non-concrete
    /// operand): `cue eval` then prints its conjuncts as written.
    pub fn is_incomplete(&mut self, v: Value) -> bool {
        self.rt.is_incomplete(v.vertex(self.id))
    }

    /// The message of the incomplete error of `v`, if [`is_incomplete`](Self::is_incomplete).
    pub fn incomplete_error(&mut self, v: Value) -> Option<String> {
        self.rt.incomplete_error(v.vertex(self.id))
    }

    /// `v` as the file `cue def` prints (Go's `export.Def`): its declarations, and the `let`s
    /// hoisted for references that leave it. Self-contained when `v` is not a package root
    /// (`cue def -e x`, given as the compiled expression) or with `inline_imports`
    /// (`--inline-imports`); a closed struct is wrapped as `_#def; _#def: {...}`.
    pub fn def_file(&mut self, v: Value, inline_imports: bool) -> (Vec<Decl>, Vec<Hoisted>) {
        self.rt.def_file(v.vertex(self.id), inline_imports)
    }

    /// [`Context::def_file`] for a target language version: aliases print in the postfix
    /// form from v0.18.0 on (`postfix_aliases`), else as `X=`.
    pub fn def_file_for(
        &mut self,
        v: Value,
        inline_imports: bool,
        postfix_aliases: bool,
    ) -> (Vec<Decl>, Vec<Hoisted>) {
        self.rt
            .def_file_for(v.vertex(self.id), inline_imports, postfix_aliases)
    }

    /// [`Context::def_file_for`] with what its references point at (see
    /// [`cuecue_eval::Runtime::def_file_links`]).
    pub fn def_file_links(
        &mut self,
        v: Value,
        inline_imports: bool,
        postfix_aliases: bool,
    ) -> (Vec<Decl>, Vec<Hoisted>, Vec<(u32, cuecue_eval::LinkTarget)>) {
        self.rt
            .def_file_links(v.vertex(self.id), inline_imports, postfix_aliases)
    }

    /// An incomplete value as `cue eval` prints it, with the `let`s hoisted for references
    /// that leave it (see [`cuecue_eval::Runtime::eval_file_links`]).
    pub fn eval_file_links(
        &mut self,
        v: Value,
        inline_imports: bool,
        postfix_aliases: bool,
    ) -> (Vec<Decl>, Vec<Hoisted>, Vec<(u32, cuecue_eval::LinkTarget)>) {
        self.rt
            .eval_file_links(v.vertex(self.id), inline_imports, postfix_aliases)
    }

    /// The experiments the files of `v` name, and whether one has a package clause (see
    /// [`cuecue_eval::Runtime::file_experiments`]).
    pub(crate) fn file_experiments(&self, v: Value) -> (Vec<String>, bool) {
        self.rt.file_experiments(v.vertex(self.id))
    }

    /// [`Context::def_syntax`] for a target language version (see
    /// [`Context::def_file_for`]).
    pub fn def_syntax_for(&mut self, v: Value, postfix_aliases: bool) -> Expr {
        self.rt.def_syntax_for(v.vertex(self.id), postfix_aliases)
    }

    /// An incomplete value as `cue eval` prints it: its leaf conjuncts, ordered as Go's
    /// fallback to expression mode orders them, joined by `&` (`#s & {}`).
    pub fn leaf_syntax_for(&mut self, v: Value, postfix_aliases: bool) -> Expr {
        self.rt.leaf_syntax_for(v.vertex(self.id), postfix_aliases)
    }

    /// Go's `a.Subsume(b)`, with diagnostics on failure.
    pub fn subsume(&mut self, a: Value, b: Value) -> Result<(), crate::SubsumeError> {
        self.subsume_with(a, b, crate::SubsumeOptions::default())
    }

    /// Compare with raw, schema and final options. Errors retain their
    /// original order for [`crate::SubsumeError::summary`]. Use [`Error::sanitize`] for display order.
    pub fn subsume_with(
        &mut self,
        a: Value,
        b: Value,
        options: crate::SubsumeOptions,
    ) -> Result<(), crate::SubsumeError> {
        let (errors, inexact) = self
            .rt
            .subsume(a.vertex(self.id), b.vertex(self.id), options);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(crate::SubsumeError {
                error: self.error(errors),
                inexact,
            })
        }
    }

    /// Whether every instance of `b` is an instance of `a` (Go's `a.Subsume(b)`).
    pub fn subsumes(&mut self, a: Value, b: Value) -> bool {
        self.rt.subsumes(a.vertex(self.id), b.vertex(self.id))
    }

    /// Compare values with Go CUE's raw, schema and final options.
    pub fn subsumes_with(&mut self, a: Value, b: Value, options: crate::SubsumeOptions) -> bool {
        self.rt
            .subsumes_with(a.vertex(self.id), b.vertex(self.id), options)
    }

    /// [`Context::subsumes`] in schema mode (Go's `a.Subsume(b, cue.Schema())`): closedness
    /// is ignored, so `{}` subsumes `{x: string}` even in a definition.
    pub fn subsumes_schema(&mut self, a: Value, b: Value) -> bool {
        self.rt
            .subsumes_schema(a.vertex(self.id), b.vertex(self.id))
    }

    /// [`Context::subsumes_schema`], also true when the check failed only inexactly:
    /// pattern constraints could not be compared (Go's `subsume.ErrInexact`).
    pub fn subsumes_schema_inexact(&mut self, a: Value, b: Value) -> bool {
        self.rt
            .subsumes_schema_inexact(a.vertex(self.id), b.vertex(self.id))
    }

    /// Whether `a` and `b` are the same value (Go's `Value.Equals`): defaults taken,
    /// optional fields ignored, non-concrete values compared as written (`int`, `>0`).
    pub fn equals(&mut self, a: Value, b: Value) -> bool {
        self.rt.equals(a.vertex(self.id), b.vertex(self.id))
    }

    /// The values the conjuncts of `v` reference, in order (Go's `dep.Visit` with no
    /// config, each `Dependency.Node`): not those inside its fields' values (except in call
    /// arguments) nor names local to a literal; `let`s are looked through.
    pub fn dependencies(&mut self, v: Value) -> Vec<Value> {
        self.rt
            .dependencies(v.vertex(self.id))
            .into_iter()
            .map(|id| self.id.value(id))
            .collect()
    }

    /// Whether `v` is closed through a definition, recursively (Go's
    /// `IsClosedRecursively`), not only by `close()`.
    pub fn is_closed_recursively(&mut self, v: Value) -> bool {
        self.rt.is_closed_recursively(v.vertex(self.id))
    }

    /// Evaluates `v` fully, definitions included. With `concrete`, regular fields must be
    /// concrete too (like `cue vet -c`).
    pub fn validate(&mut self, v: Value, concrete: bool) -> Result<(), Error> {
        self.validate_with(v, crate::ValidateOptions::concrete(concrete))
    }

    /// Validate with independent checks for required fields and cycles.
    pub fn validate_with(
        &mut self,
        v: Value,
        options: crate::ValidateOptions,
    ) -> Result<(), Error> {
        self.validate_node(v, options).map_err(|mut err| {
            // Go's Value.toErr gives a pathless error the path of the
            // validated value, even when it came from a nested field.
            if err.diagnostics.iter().any(|d| d.path.is_empty()) {
                let path = self.path_string(v);
                for d in &mut err.diagnostics {
                    if d.path.is_empty() {
                        d.path.clone_from(&path);
                    }
                }
            }
            err
        })
    }

    /// Syntax comments show the underlying node error before Value.toErr.
    pub(crate) fn validate_node(
        &mut self,
        v: Value,
        options: crate::ValidateOptions,
    ) -> Result<(), Error> {
        let errs = self.rt.validate_with(v.vertex(self.id), options);
        if errs.is_empty() {
            Ok(())
        } else {
            Err(self.error(errs))
        }
    }
}

/// Where a conjunct or expression was written (see [`Context::leaf_conjuncts`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Src {
    /// The loader's path of the file (`cuecue_load::File::path`); for source compiled
    /// directly, the name given to it.
    pub file: String,
    /// The byte offset where the node starts.
    pub offset: u32,
    pub kind: SrcKind,
}

/// A leaf conjunct of a value with its sources (Go's `adt.Conjunct`, as `cue trim` reads it).
#[derive(Clone, Debug)]
pub struct ConjunctInfo {
    pub conjunct: Conjunct,
    /// The declaration holding it (Go's `c.Field().Source()`): a field, or the expression
    /// itself when embedded.
    pub field: Option<Src>,
    /// Its expression (Go's `c.Expr().Source()`).
    pub expr: Option<Src>,
    /// The number of `*` branches when the expression is a disjunction with defaults.
    pub default_branches: usize,
}

/// Conjunct-level queries, for `cue trim` (Go's `tools/trim` reads of `adt`).
impl Context {
    fn src(&self, s: cuecue_eval::Src) -> Src {
        Src {
            file: self.file_path(s.file),
            offset: s.offset,
            kind: s.kind,
        }
    }

    /// The conjuncts of `v` as declared, in order (Go's `Vertex.LeafConjuncts`).
    pub fn leaf_conjuncts(&mut self, v: Value) -> Vec<ConjunctInfo> {
        self.rt
            .leaf_conjuncts(v.vertex(self.id))
            .into_iter()
            .map(|c| ConjunctInfo {
                field: c.field.map(|s| self.src(s)),
                expr: c.expr.map(|s| self.src(s)),
                default_branches: c.default_branches,
                conjunct: c.conjunct,
            })
            .collect()
    }

    /// The struct literals unified into `v` (Go's `Vertex.Structs`).
    pub fn struct_sources(&mut self, v: Value) -> Vec<Src> {
        let ss = self.rt.struct_sources(v.vertex(self.id));
        ss.into_iter().map(|s| self.src(s)).collect()
    }

    /// The arcs of `v` in insertion order (Go's `Vertex.Arcs`), definitions, hidden and
    /// optional fields included.
    pub fn arcs(&mut self, v: Value) -> Vec<Value> {
        self.rt
            .evaluated_arcs(v.vertex(self.id))
            .into_iter()
            .map(|id| self.id.value(id))
            .collect()
    }

    /// The value `v` is a field or element of.
    pub fn parent(&self, v: Value) -> Option<Value> {
        self.linked_parent(v).or_else(|| {
            self.rt
                .parent(v.vertex(self.id))
                .map(|id| self.id.value(id))
        })
    }

    /// The value `v` takes from another (Go's `BaseValue.(*Vertex)`): the one it shares or
    /// the single disjunct it resolved to.
    pub fn base_vertex(&mut self, v: Value) -> Option<Value> {
        self.rt
            .base_vertex(v.vertex(self.id))
            .map(|id| self.id.value(id))
    }

    /// `v`, or the disjunct it resolved to (Go's `Vertex.DerefDisjunct`); structure sharing
    /// is not followed.
    pub fn deref_disjunct(&mut self, v: Value) -> Value {
        v.with_vertex(self.rt.deref_disjunct(v.vertex(self.id)))
    }

    /// Whether `v` evaluated to a disjunction of several values (Go's
    /// `v.BaseValue.(*adt.Disjunction)`), unlike [`Context::disjunction`] not looking at
    /// its expression.
    pub fn is_disjunction(&mut self, v: Value) -> bool {
        self.rt.is_disjunction(v.vertex(self.id))
    }

    /// Evaluated (filter, constraint) pairs, including list ellipses.
    pub fn patterns(&mut self, v: Value) -> Vec<(Value, Value)> {
        self.rt
            .patterns(v.vertex(self.id))
            .into_iter()
            .map(|(filter, constraint)| (v.with_vertex(filter), v.with_vertex(constraint)))
            .collect()
    }

    /// The pattern fields that Go's `Fields(Patterns(true))` yields before
    /// named fields. Equal filters share a constraint. Lists include a lower
    /// bound for each ellipsis, even after unification with a fixed list.
    pub fn pattern_fields(&mut self, v: Value) -> Vec<PatternField> {
        let pairs = self.patterns(v);
        let is_index = self.kind(v) == Kind::LIST;
        let opts = crate::PrintOptions {
            schema: true,
            hidden: true,
            optional: true,
            indent: "\t".into(),
            ..Default::default()
        };
        pairs
            .into_iter()
            .map(|(filter, value)| {
                let expression = self
                    .print(filter, &opts)
                    .trim_matches(['\r', '\n'])
                    .to_owned();
                PatternField {
                    filter,
                    value,
                    label: cuecue_eval::PatternLabel {
                        expression,
                        is_index,
                    },
                }
            })
            .collect()
    }

    /// The pattern constraints of `v`, one value per distinct pattern.
    pub fn pattern_constraints(&mut self, v: Value) -> Vec<Value> {
        self.rt
            .pattern_constraints(v.vertex(self.id))
            .into_iter()
            .map(|id| self.id.value(id))
            .collect()
    }

    /// The branches of the disjunctions of `v` (Go's trim `findDisjunctions`): its
    /// disjuncts, then each term of each disjunction conjunct, evaluated in place of `v`.
    pub fn disjunction_branches(&mut self, v: Value) -> Vec<Value> {
        self.rt
            .disjunction_branches(v.vertex(self.id))
            .into_iter()
            .map(|id| self.id.value(id))
            .collect()
    }

    /// The `*` branches of a disjunction conjunct, as conjuncts.
    pub fn default_branches(&self, c: &Conjunct) -> Vec<Conjunct> {
        self.rt.default_branches(c)
    }

    /// The references in a conjunct, with the values they resolve to (Go's trim
    /// `resolveElemAll`).
    pub fn resolved_references(&mut self, c: &Conjunct) -> Vec<(Src, Value)> {
        let rs = self.rt.resolved_references(c);
        rs.into_iter()
            .map(|(s, v)| (self.src(s), self.id.value(v)))
            .collect()
    }

    /// Resolve each identifier in a selector separately, including reads
    /// from comprehension clauses. Locations point to the source tokens.
    pub fn reference_tokens(&mut self, c: &Conjunct) -> Vec<(Src, Value)> {
        self.rt
            .reference_tokens(c)
            .into_iter()
            .map(|(s, v)| (self.src(s), self.id.value(v)))
            .collect()
    }

    /// The comprehensions of a struct literal conjunct, each with the values its clauses
    /// read (Go's trim `linkStructComprehension`). A comprehension's source is its body.
    pub fn comprehensions(&mut self, c: &Conjunct) -> Vec<(Src, Vec<(Src, Value)>)> {
        let cs = self.rt.comprehensions(c);
        cs.into_iter()
            .map(|(s, rs)| {
                let rs = rs
                    .into_iter()
                    .map(|(r, v)| (self.src(r), self.id.value(v)))
                    .collect();
                (self.src(s), rs)
            })
            .collect()
    }

    /// Whether the conjuncts `cs` together are as specific as `v` (Go's trim
    /// `equallySpecific`): references stand for their target's conjuncts, a list `v` closes
    /// must stay closed, and defaults are taken on both sides.
    pub fn equally_specific(&mut self, v: Value, cs: &[Conjunct]) -> bool {
        self.rt.equally_specific(v.vertex(self.id), cs)
    }

    /// The struct literal conjunct of `v` at `src`, evaluated on its own in place of `v`
    /// (Go's trim `findConjunctForStruct`), for the struct literals of a disjunction.
    pub fn struct_conjunct_vertex(&mut self, v: Value, src: &Src) -> Option<Value> {
        let id = v.vertex(self.id);
        // A path can occur in several builds. Match the file number against
        // the actual conjuncts without forcing a disjunction to evaluate.
        let files = u32::try_from(self.file_count()).unwrap_or(u32::MAX);
        (0..files).find_map(|file| {
            if self.file_path(file) != src.file {
                return None;
            }
            let s = cuecue_eval::Src {
                file,
                offset: src.offset,
                kind: src.kind,
            };
            self.rt
                .struct_conjunct_vertex(id, s)
                .map(|id| self.id.value(id))
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn introspection() {
        let mut ctx = Context::new();
        let src = r#"
import "strings"

#A: {
	// The name.
	name!: string & strings.MinRunes(3) @go(Name)
	port?: int & >=1 & <=65535
	mode: *"fast" | "slow"
	tags: [...string]
	labels: [string]: int
	b: #B
	o?: null | #B
	m: {k: int, [!~"^k$"]: string}
}
#B: {x: 1}
bad: #C
#C: {a: int & "s"}
"#;
        let root = ctx.compile_str("in.cue", src).unwrap();
        let a = ctx.lookup(root, "#A").unwrap();
        assert!(ctx.is_closed(a));
        let fs = ctx.fields(a);
        let names: Vec<_> = fs.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["name", "port", "mode", "tags", "labels", "b", "o", "m"]
        );
        let opt = ctx.disjunction(fs[6].value).unwrap();
        assert_eq!(opt.references[0], None);
        assert_eq!(opt.references[1].as_ref().unwrap().path, ["#B"]);
        let ps = ctx.patterns(fs[7].value);
        assert_eq!(ps.len(), 1);
        assert!(ctx.any_field(fs[7].value).is_none());
        assert_eq!(ctx.incomplete_kind(ps[0].1), Kind::STRING);
        assert!(matches!(
            ctx.constraints(ps[0].0).as_slice(),
            [Constraint::Bound { op: "!~", .. }]
        ));
        let name = &fs[0];
        assert!(name.required);
        assert_eq!(name.doc.as_deref(), Some("The name."));
        assert_eq!(ctx.attribute(name.value, "go").as_deref(), Some("Name"));
        assert_eq!(ctx.incomplete_kind(name.value), Kind::STRING);
        assert!(matches!(
            ctx.constraints(name.value).as_slice(),
            [Constraint::Validator { name, .. }] if name == "strings.MinRunes"
        ));
        let bounds: Vec<_> = ctx
            .constraints(fs[1].value)
            .into_iter()
            .filter_map(|c| match c {
                Constraint::Bound { op, .. } => Some(op),
                Constraint::Validator { .. } => None,
            })
            .collect();
        assert_eq!(bounds, [">=", "<="]);
        let d = ctx.disjunction(fs[2].value).unwrap();
        assert_eq!((d.values.len(), d.default), (2, Some(0)));
        let def = ctx.default(fs[2].value).unwrap();
        assert!(matches!(ctx.literal(def), Some(Literal::String(s)) if s == "fast"));
        assert_eq!(ctx.list_info(fs[3].value), Some(true));
        let el = ctx.any_element(fs[3].value).unwrap();
        assert_eq!(ctx.incomplete_kind(el), Kind::STRING);
        let any = ctx.any_field(fs[4].value).unwrap();
        assert_eq!(ctx.incomplete_kind(any), Kind::INT);
        let r = ctx.reference(fs[5].value).unwrap();
        assert_eq!(r.path, ["#B"]);
        assert!(ctx.validate(a, false).is_ok());
        let e = ctx.validate(root, false).unwrap_err().to_string();
        assert!(e.contains("conflicting values"), "{e}");
    }
}

#[cfg(test)]
mod recursion_tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn recursive_optional_and_list_disjunction() {
        let mut ctx = Context::new();
        let src = "#T: {v: int32, n?: null | #T, tags?: *[] | [...string]}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let t = ctx.lookup(root, "#T").unwrap();
        let fs = ctx.fields(t);
        let n = ctx.disjunction(fs[1].value).expect("n is a disjunction");
        assert_eq!(n.values.len(), 2);
        assert_eq!(n.references[0], None);
        assert_eq!(n.references[1].as_ref().unwrap().path, ["#T"]);
        let tags = ctx.disjunction(fs[2].value).expect("tags is a disjunction");
        assert_eq!((tags.values.len(), tags.default), (2, Some(0)));
        assert_eq!(ctx.list_info(tags.values[0]), Some(false));
        assert_eq!(ctx.list_info(tags.values[1]), Some(true));
        // Go keeps the recursive reference in Expr, but only null survives
        // evaluation of the optional field in its enclosing definition.
        assert_eq!(ctx.incomplete_kind(n.values[0]), Kind::NULL);
        assert_eq!(ctx.incomplete_kind(n.values[1]), Kind::STRUCT);
        assert_eq!(ctx.incomplete_kind(fs[1].value), Kind::NULL);
        assert_eq!(ctx.kind(fs[1].value), Kind::NULL);
        assert!(ctx.is_concrete(fs[1].value));
    }

    #[test]
    fn disjunction_terms_keep_references() {
        let mut ctx = Context::new();
        let src = "#S: {a: int}\n#C: \"r\" | *\"g\"\n#E: #S | #C | null\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let e = ctx.lookup(root, "#E").unwrap();
        let d = ctx.disjunction(e).unwrap();
        let paths: Vec<_> = d
            .references
            .iter()
            .map(|r| r.as_ref().map(|r| r.path.join(".")))
            .collect();
        assert_eq!(paths, [Some("#S".into()), Some("#C".into()), None]);
        let c = ctx.disjunction(d.values[1]).unwrap();
        assert_eq!((c.values.len(), c.default), (2, Some(1)));
    }

    #[test]
    fn incomplete_values_have_no_kind() {
        // Go's `IncompleteKind` is `Vertex.Kind`: `_|_` for an incomplete value, such as a
        // reference to an optional field or a bound on a non-concrete one (probed on v0.18).
        let mut ctx = Context::new();
        let src = "requests: cpu?: number\nlimits: cpu?: number & >=requests.cpu\n\
                   a?: int\nb?: a\n#D: {x: number, y: number & >=x, z?: string, w?: z, u: x + 1}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let mut got = Vec::new();
        let mut walk = vec![(String::new(), root)];
        while let Some((pre, v)) = walk.pop() {
            for f in ctx.fields(v) {
                let path = format!("{pre}{}", f.selector);
                got.push((path.clone(), ctx.incomplete_kind(f.value)));
                if ctx.incomplete_kind(f.value) == Kind::STRUCT {
                    walk.push((format!("{path}."), f.value));
                }
            }
        }
        got.sort_by(|a, b| a.0.cmp(&b.0));
        let want = [
            ("#D", Kind::STRUCT),
            ("#D.u", Kind::BOTTOM),
            ("#D.w", Kind::BOTTOM),
            ("#D.x", Kind::NUMBER),
            ("#D.y", Kind::BOTTOM),
            ("#D.z", Kind::STRING),
            ("a", Kind::INT),
            ("b", Kind::BOTTOM),
            ("limits", Kind::STRUCT),
            ("limits.cpu", Kind::BOTTOM),
            ("requests", Kind::STRUCT),
            ("requests.cpu", Kind::NUMBER),
        ];
        let want: Vec<(String, Kind)> = want.iter().map(|(p, k)| ((*p).to_owned(), *k)).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn default_has_the_kind_of_its_value() {
        // Go's `Value.Default().IncompleteKind()` is the default's kind, not the
        // disjunction's (probed on v0.18).
        let mut ctx = Context::new();
        let src = "#D: inner: {type: \"A\" | \"B\", if type == \"A\" {value: number | *0}}\n\
                   a: {inner: {type: \"A\"}} & #D\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let v = ctx.lookup(root, "a.inner.value").unwrap();
        assert_eq!(ctx.incomplete_kind(v), Kind::NUMBER);
        let d = ctx.default(v).unwrap();
        assert_eq!(ctx.incomplete_kind(d), Kind::INT);
    }

    #[test]
    fn fields_in_go_order() {
        let mut ctx = Context::new();
        let src = "#Base: {id: uint64, ...}\n#Derived: {#Base, name: string}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let d = ctx.lookup(root, "#Derived").unwrap();
        let names: Vec<String> = ctx.fields(d).into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["id", "name"]);
    }

    #[test]
    fn merged_field_docs_are_separated_like_go() {
        // Go's format mergeDocComments: an empty `//` line between the groups; Value.Doc
        // groups stay joined by a newline.
        let mut ctx = Context::new();
        let src = "// One.\na: int\n// Two.\na: 1\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let fs = ctx.fields(root);
        assert_eq!(fs[0].doc.as_deref(), Some("One.\n\nTwo."));
        let a = ctx.lookup(root, "a").unwrap();
        assert_eq!(ctx.doc(a).as_deref(), Some("One.\nTwo."));
    }

    #[test]
    fn struct_end_comment_trails_its_last_field() {
        // Go's parser: a group ending on the line before `}` is a doc comment kept after the
        // last field; one followed by a blank line, or on a code line, is not.
        let mut ctx = Context::new();
        let src = "s: {\n\ta: 1\n\t// between\n\n\tb: 2\n\n\t// end\n}\nt: {\n\tc: 1 // line\n}\nu: {\n\td: 1\n\t// gap\n\n}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let fs = ctx.fields(root);
        let inner = |ctx: &mut Context, i: usize| ctx.fields(fs[i].value);
        let s = inner(&mut ctx, 0);
        let none: [(String, bool); 0] = [];
        assert_eq!(s[0].trailing, none);
        assert_eq!(s[1].trailing, [("end".to_owned(), true)]);
        assert_eq!(inner(&mut ctx, 1)[0].trailing, none);
        assert_eq!(inner(&mut ctx, 2)[0].trailing, none);
    }

    #[test]
    fn root_doc() {
        let mut ctx = Context::new();
        let src = "// Package doc.\n// Two.\npackage p\n\n// A doc\na: 1\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        assert_eq!(ctx.doc(root).as_deref(), Some("Package doc.\nTwo."));
        let root = ctx
            .compile_str("in.cue", "// File doc.\n\n// A doc\na: 1\n")
            .unwrap();
        assert_eq!(ctx.doc(root).as_deref(), Some("File doc."));
        let a = ctx.lookup(root, "a").unwrap();
        assert_eq!(ctx.doc(a).as_deref(), Some("A doc"));
    }

    #[test]
    fn explicit_ellipsis() {
        let mut ctx = Context::new();
        let src = "#A: {a!: number, ...}\n#B: {a!: number}\nc: {a: 1}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let got: Vec<bool> = ["#A", "#B", "c"]
            .iter()
            .map(|n| {
                let v = ctx.lookup(root, n).unwrap();
                ctx.is_explicitly_open(v)
            })
            .collect();
        assert_eq!(got, [true, false, false]);
    }

    #[test]
    fn validator_args_are_values() {
        let mut ctx = Context::new();
        let src = "x: matchN(>=1, [{a: 1}]) & {a: 1}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let x = ctx.lookup(root, "x").unwrap();
        let vs = ctx.validators(x);
        assert_eq!(vs.len(), 1);
        assert_eq!((vs[0].0.as_str(), vs[0].1.len()), ("matchN", 2));
        assert!(
            ctx.constraints(vs[0].1[0])
                .iter()
                .any(|c| matches!(c, Constraint::Bound { op: ">=", .. }))
        );
        assert_eq!(
            ctx.export_json(vs[0].1[1]).unwrap_or_default(),
            r#"[{"a":1}]"#
        );
    }
}

#[cfg(test)]
mod syntax_tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::many_single_char_names)]

    use super::*;

    #[test]
    fn dereference_preserves_failed_selection() {
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", "a: {}\nb: a.missing\n").unwrap();
        let field = ctx.lookup(root, "b").unwrap();
        let resolved = ctx.dereference(field).unwrap();
        assert_ne!(resolved, field);
        let err = ctx.validate(resolved, true).unwrap_err();
        assert!(
            err.to_string().contains("b: undefined field: missing"),
            "{err}"
        );
    }

    #[test]
    fn references_as_written() {
        let mut ctx = Context::new();
        let src = "#D: {\n\t{} | {c: #H}\n\t#H: {} | {h: string}\n}\n\
            #E: ({a: *\"x\" | \"y\"} & {}).a\n#S: {\n\t#T: int\n\ta?: #T\n\tc?: [...#T]\n}\n\
            #P: {port: int}\n#Q: *{port: 1} | #P\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let path = |ctx: &mut Context, v| ctx.reference(v).map(|r| r.path);
        let e = ctx.lookup(root, "#E").unwrap();
        assert_eq!(path(&mut ctx, e), None);
        let q = ctx.lookup(root, "#Q").unwrap();
        assert_eq!(path(&mut ctx, q), Some(vec!["#P".to_owned()]));
        let s = ctx.lookup(root, "#S").unwrap();
        let fs = ctx.fields(s);
        let a = fs.iter().find(|f| f.selector == "a").unwrap().value;
        assert_eq!(path(&mut ctx, a), Some(vec!["#S".into(), "#T".into()]));
        let c = fs.iter().find(|f| f.selector == "c").unwrap().value;
        let el = ctx.any_element(c).unwrap();
        assert_eq!(path(&mut ctx, el), Some(vec!["#S".into(), "#T".into()]));
        // A field of a disjunction arm, which does not resolve on its own.
        let d = ctx.lookup(root, "#D").unwrap();
        let (_, xs) = ctx.expr(d);
        let (_, arms) = ctx.expr(xs[0]);
        let c = ctx.fields(arms[1])[0].value;
        assert_eq!(path(&mut ctx, c), Some(vec!["#D".into(), "#H".into()]));
        // Fields beside an embedding, reached through `expr`'s remade conjuncts.
        let src = "#S: {\n\t#T: int\n\ta?: #T\n\t{b?: #T}\n}\n";
        let root = ctx.compile_str("n.cue", src).unwrap();
        let s = ctx.lookup(root, "#S").unwrap();
        let (_, xs) = ctx.expr(s);
        for x in xs {
            for f in ctx.fields(x).into_iter().filter(|f| f.selector != "#T") {
                let r = ctx.reference(f.value).unwrap();
                assert_eq!(r.path, ["#S", "#T"], "{}", f.selector);
                assert_ne!(r.package, "");
            }
        }
    }

    #[test]
    fn expr_splits_conjuncts() {
        let mut ctx = Context::new();
        let src = "#Score: number\ns: #Score & >0\nn: int32\nx: #Def & {5}\n#Def: int\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let s = ctx.lookup(root, "s").unwrap();
        let (op, a) = ctx.expr(s);
        assert_eq!((op, a.len()), (Op::And, 2));
        assert_eq!(ctx.reference(a[0]).unwrap().path, ["#Score"]);
        let (op, b) = ctx.expr(a[1]);
        assert_eq!(op, Op::Greater);
        assert!(matches!(ctx.literal(b[0]), Some(Literal::Num(_))));
        let n = ctx.lookup(root, "n").unwrap();
        assert!(matches!(ctx.syntax(n).as_slice(), [Expr::Type("int32")]));
        let x = ctx.lookup(root, "x").unwrap();
        let def = ctx.def_syntax(x);
        let Expr::And(xs) = &def else {
            panic!("not a conjunction")
        };
        assert!(matches!(&xs[0], Expr::Ref(i, _) if i == "#Def"));
        assert!(
            matches!(&xs[1], Expr::Struct(d) if matches!(d.as_slice(), [cuecue_eval::Decl::Embed(Expr::Num(_))]))
        );
    }

    #[test]
    fn lets_keep_names() {
        let mut ctx = Context::new();
        let root = ctx
            .compile_str("in.cue", "x: {\n\tlet y = 1\n\tz: y\n}\n")
            .unwrap();
        let x = ctx.lookup(root, "x").unwrap();
        let o = crate::PrintOptions {
            schema: true,
            ..Default::default()
        };
        assert_eq!(ctx.print(x, &o), "let y = 1\nz: y\n");
    }

    #[test]
    fn subsumes_recursive_values() {
        let mut ctx = Context::new();
        let src = "#T: {a?: #T, b: int}\n#U: {a?: #U, b: int}\n#V: {a?: #V, b: string}\n\
            #W: {a?: #T, b: 1}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let [t, u, v, w] = ["#T", "#U", "#V", "#W"].map(|n| ctx.lookup(root, n).unwrap());
        assert!(ctx.subsumes(t, u) && ctx.subsumes(u, t));
        assert!(!ctx.subsumes(t, v) && !ctx.subsumes(v, t));
        // As Go: `#T`'s own `a` is a structural cycle (bottom), which `#W.a` is not.
        assert!(!ctx.subsumes(t, w) && !ctx.subsumes(w, t));
    }

    #[test]
    fn dependencies_as_go() {
        let mut ctx = Context::new();
        let src = "import \"list\"\n#A: {b?: #B, #C}\n#B: int\n#C: {x: 1}\n#D: [...#B]\n\
            let L = #B\ne: L | #C\nf: {g: #B}\nh: list.Concat([[#B], [#C]])\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let [a, b, c, d, e, f, h] =
            ["#A", "#B", "#C", "#D", "e", "f", "h"].map(|n| ctx.lookup(root, n).unwrap());
        let deps = |ctx: &mut Context, v| {
            let ds = ctx.dependencies(v);
            ds.into_iter()
                .map(|d| u8::from(ctx.equals(d, b)) + 2 * u8::from(ctx.equals(d, c)))
                .collect::<Vec<_>>()
        };
        assert_eq!(deps(&mut ctx, a), [2], "only the embedding");
        assert_eq!(deps(&mut ctx, d), Vec::<u8>::new());
        assert_eq!(deps(&mut ctx, e), [1, 2], "through the let");
        assert_eq!(deps(&mut ctx, f), Vec::<u8>::new());
        // As Go: the function `list.Concat` too.
        assert_eq!(deps(&mut ctx, h), [0, 1, 2], "call arguments in full");
    }

    #[test]
    fn embedded_disjunction_sees_sibling_fields() {
        let mut ctx = Context::new();
        let root = ctx
            .compile_str("in.cue", "#D: { {} | {c: #H}, #H: {} | {h: string} }\n")
            .unwrap();
        let d = ctx.lookup(root, "#D").unwrap();
        let (op, xs) = ctx.expr(d);
        assert_eq!((op, xs.len()), (Op::And, 2));
        let (op, arms) = ctx.expr(xs[0]);
        assert_eq!((op, arms.len()), (Op::Or, 2));
        let c = ctx.fields(arms[1])[0].value;
        assert_eq!(ctx.reference(c).unwrap().path, ["#D", "#H"]);
        let h = ctx.dereference(c).unwrap();
        assert_eq!(ctx.disjunction(h).unwrap().values.len(), 2);
        assert_eq!(ctx.dereference(d), Some(d));
        assert_eq!(ctx.incomplete_kind(c), Kind::STRUCT);
        assert_eq!(ctx.disjunction(c).unwrap().values.len(), 2);
    }

    #[test]
    fn eval_expr_as_go() {
        let mut ctx = Context::new();
        let src = "x: int32 & >10 & <1000\ny: >0\n\
            e: {a?: int, {} | {b: int}, {} | {d: int}}\nz: {a: 1}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let [x, y, e, z] = ["x", "y", "e", "z"].map(|n| ctx.lookup(root, n).unwrap());
        let (op, a) = ctx.eval_expr(x);
        assert_eq!(op, Op::And);
        let a: Vec<_> = a.into_iter().map(|v| ctx.expr(v).0).collect();
        assert_eq!(a, [Op::Greater, Op::Less, Op::None], ">10, <1000, int");
        assert_eq!(ctx.eval_expr(y).0, Op::Greater);
        let (op, a) = ctx.eval_expr(e);
        assert_eq!((op, a.len()), (Op::Or, 4), "the cross product");
        assert_eq!(ctx.eval_expr(z), (Op::None, vec![z]));
        let src = "#Port: {port: int, obj: [...int]}\n#D: #Port | *{port: 1}\n";
        let root = ctx.compile_str("d.cue", src).unwrap();
        let d = ctx.lookup(root, "#D").unwrap();
        let (op, a) = ctx.eval_expr(d);
        assert_eq!((op, a.len()), (Op::Or, 2), "the default first, as Go");
        assert_eq!(ctx.fields(a[0]).len(), 1);
    }

    #[test]
    fn equals_as_go() {
        let mut ctx = Context::new();
        let src = "a: {x: 1, y?: int}\nb: {x: 1.0}\nc: {x: 1, z: 2}\n\
            d: int & >0\ne: >0 & int\nf: *1 | 2\ng: 1\nh: 1 | 2\ni: 1 | 2\n\
            #T: {a?: #T, b: int}\n#U: {a?: #U, b: int}\nj: [1, 2]\nk: [1, 2]\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let [a, b, c, d, e, f, g, h, i, t, u, j, k] = [
            "a", "b", "c", "d", "e", "f", "g", "h", "i", "#T", "#U", "j", "k",
        ]
        .map(|n| ctx.lookup(root, n).unwrap());
        assert!(ctx.equals(a, b), "optional fields ignored, 1 == 1.0");
        assert!(!ctx.equals(a, c));
        assert!(ctx.equals(d, e));
        assert!(ctx.equals(f, g), "default taken");
        assert!(ctx.equals(h, i) && !ctx.equals(g, h));
        assert!(ctx.equals(t, u));
        assert!(ctx.equals(j, k) && !ctx.equals(a, j));
    }

    #[test]
    fn subsumes_inexactly_with_patterns() {
        let mut ctx = Context::new();
        let src = "a: {shared: [string]: int, extra: int}\nb: {shared: [string]: int}\n\
            c: {[=~\"x\"]: int}\nd: {[=~\"y\"]: int}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|n| ctx.lookup(root, n).unwrap());
        // `extra` is missing from `b`, but comparing `shared`'s patterns was inexact.
        assert!(!ctx.subsumes_schema(a, b));
        assert!(!ctx.subsumes_schema(c, d) && ctx.subsumes_schema_inexact(c, d));
        assert!(ctx.subsumes_schema(b, b));
    }

    #[test]
    fn subsumes_schema_ignores_closedness() {
        let mut ctx = Context::new();
        let root = ctx
            .compile_str("in.cue", "#A: {}\n#B: {x: string}\n#C: {x?: string}\n")
            .unwrap();
        let (a, b, c) = (
            ctx.lookup(root, "#A").unwrap(),
            ctx.lookup(root, "#B").unwrap(),
            ctx.lookup(root, "#C").unwrap(),
        );
        assert!(!ctx.subsumes(a, b));
        assert!(ctx.subsumes_schema(a, b));
        // Go's `Schema()` ignores closedness only: a regular field does not subsume an
        // optional one.
        assert!(!ctx.subsumes(b, c));
        assert!(!ctx.subsumes_schema(b, c));
        assert!(ctx.subsumes_schema(c, b));
        // A field `b` lacks is still required.
        assert!(!ctx.subsumes_schema(b, a));
    }

    #[test]
    fn self_contained_def() {
        let mut ctx = Context::new();
        let src = "#Def: int\nx: #Def & 5\n#K: string\ny: [#K, #K]\nz: int & >=0 & <10\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let o = crate::PrintOptions {
            schema: true,
            ..Default::default()
        };
        // `cue def -e x`: a reference used once is inlined.
        let x = ctx.compile_expr(root, "x").unwrap();
        assert_eq!(ctx.print(x, &o), "int & {5}\n");
        // A definition used twice is hoisted into a `let`.
        let y = ctx.compile_expr(root, "y").unwrap();
        assert_eq!(
            ctx.print(y, &o),
            "[K.#x, K.#x]\n\n//cue:path: #K\nlet K = {#x: string}\n"
        );
        let z = ctx.lookup(root, "z").unwrap();
        assert_eq!(ctx.print(z, &o), "uint & <10\n");
    }

    #[test]
    fn trim_conjuncts() {
        let mut ctx = Context::new();
        let src = "#D: {a: int}\nx: #D & {a: 1}\ny: *1 | 2\nm: {p: 1}\nc: {for k, v in m {(k): v}}\nl: [1, 2]\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let at = |s: &str| u32::try_from(src.find(s).unwrap()).unwrap();
        let [d, x, y, m, c, l] =
            ["#D", "x", "y", "m", "c", "l"].map(|n| ctx.lookup(root, n).unwrap());
        assert_eq!(ctx.arcs(root), [d, x, y, m, c, l]);
        assert_eq!(ctx.parent(x), Some(root));

        let [xc] = ctx.leaf_conjuncts(x).try_into().unwrap();
        let field = xc.field.clone().unwrap();
        assert_eq!(
            (field.file.as_str(), field.offset, field.kind),
            ("in.cue", at("x:"), SrcKind::Field)
        );
        assert_eq!(xc.expr.as_ref().map(|s| s.kind), Some(SrcKind::Binary));
        let refs = ctx.resolved_references(&xc.conjunct);
        assert_eq!(refs.len(), 1);
        assert_eq!(
            (refs[0].0.offset, refs[0].0.kind, refs[0].1),
            (at("#D &"), SrcKind::Ident, d)
        );

        // `x.a` holds `a: int` (from #D) and `a: 1`: only the latter is as specific.
        let xa = ctx.lookup(x, "a").unwrap();
        let cs = ctx.leaf_conjuncts(xa);
        assert_eq!(cs.len(), 2);
        let int = cs
            .iter()
            .find(|c| c.field.as_ref().unwrap().offset == at("a: int"))
            .unwrap();
        let one = cs
            .iter()
            .find(|c| c.field.as_ref().unwrap().offset == at("a: 1"))
            .unwrap();
        assert!(ctx.equally_specific(xa, std::slice::from_ref(&one.conjunct)));
        assert!(!ctx.equally_specific(xa, std::slice::from_ref(&int.conjunct)));

        // A default stands for the disjunction.
        let [yc] = ctx.leaf_conjuncts(y).try_into().unwrap();
        assert_eq!(yc.default_branches, 1);
        let defs = ctx.default_branches(&yc.conjunct);
        assert!(ctx.equally_specific(y, &defs));
        // The disjuncts of its value, then the terms of its conjunct.
        assert_eq!(ctx.disjunction_branches(y).len(), 4);

        // The comprehension's clauses read `m`.
        let [cc] = ctx.leaf_conjuncts(c).try_into().unwrap();
        let comps = ctx.comprehensions(&cc.conjunct);
        assert_eq!(comps.len(), 1);
        assert_eq!(comps[0].0.kind, SrcKind::Comprehension);
        assert_eq!(comps[0].1.len(), 1);
        assert_eq!(comps[0].1[0].1, m);
        assert_eq!(comps[0].1[0].0.kind, SrcKind::Ident);
        // `y` is a disjunction; its value is not a disjunct of another.
        assert!(ctx.is_disjunction(y));
        assert_eq!(ctx.deref_disjunct(y), y);
        // The literal and the body it yields for `p`.
        let ss = ctx.struct_sources(c);
        assert_eq!(
            ss.iter().map(|s| s.offset).collect::<Vec<_>>(),
            [at("{for"), at("{(k)")]
        );
    }

    #[test]
    fn trim_for_binding() {
        // `for` ranges over `s` and yields into it: `v` is the rooted `s.x`, also after `s`
        // was evaluated again.
        let mut ctx = Context::new();
        let src = "d: port: 8080\ns: x: port: 8080\nfor k, v in s {\n\ts: (k): d\n\ts: (k): portCopy: v.port\n}\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let s = ctx.lookup(root, "s").unwrap();
        let x = ctx.lookup(s, "x").unwrap();
        let port = ctx.lookup(x, "port").unwrap();
        let pc = ctx.lookup(x, "portCopy").unwrap();
        assert_eq!(ctx.base_vertex(pc), Some(port));
        let [c] = ctx.leaf_conjuncts(pc).try_into().unwrap();
        let refs = ctx.resolved_references(&c.conjunct);
        assert_eq!(refs.iter().map(|r| r.1).collect::<Vec<_>>(), [port]);
    }

    #[test]
    fn trim_lists_lets_disjuncts() {
        let mut ctx = Context::new();
        let src = "l: [1, ...int]\nlet s = {a: 1}\nx: s\ny: *1 | 2\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let at = |s: &str| u32::try_from(src.find(s).unwrap()).unwrap();
        // `[1, ...int]` holds the pattern `>=1: int`.
        let l = ctx.lookup(root, "l").unwrap();
        let [p] = ctx.pattern_constraints(l).try_into().unwrap();
        let [pc] = ctx.leaf_conjuncts(p).try_into().unwrap();
        assert_eq!(
            pc.field.map(|s| (s.offset, s.kind)),
            Some((at("int"), SrcKind::Ident))
        );
        // The let is an arc, its conjunct declared by the `let`.
        let arcs = ctx.arcs(root);
        assert_eq!(arcs.len(), 4);
        let [lc] = ctx.leaf_conjuncts(arcs[3]).try_into().unwrap();
        assert_eq!(
            lc.field.map(|s| (s.offset, s.kind)),
            Some((at("let"), SrcKind::Let))
        );
        // The values of a disjunction have no conjuncts; the branches of its terms do.
        let y = ctx.lookup(root, "y").unwrap();
        let bs = ctx.disjunction_branches(y);
        let n: Vec<usize> = bs
            .into_iter()
            .map(|b| ctx.leaf_conjuncts(b).len())
            .collect();
        assert_eq!(n, [0, 0, 1, 1]);
    }

    #[test]
    fn subsumption_and_closedness() {
        let mut ctx = Context::new();
        let src = "a: >=0\nb: >1\nc: int\n#D: {x: {y: int}}\nd: #D\ne: close({x: {}})\n";
        let root = ctx.compile_str("in.cue", src).unwrap();
        let [a, b, c, d, e] = ["a", "b", "c", "d", "e"].map(|n| ctx.lookup(root, n).unwrap());
        assert!(ctx.subsumes(a, b));
        assert!(!ctx.subsumes(b, a));
        assert!(!ctx.subsumes(c, a));
        assert!(ctx.is_closed_recursively(d));
        assert!(ctx.is_closed(e));
        assert!(!ctx.is_closed_recursively(e));
    }

    #[test]
    fn def_links_references_as_go_exporter() {
        // As Go's `linkIdentifier`/`linkField`: a reference points at the value of the
        // field of the arc it resolves to, shared ones followed (`d` is `a.b`'s `1`); a
        // reference to an aliased field at the field; a value alias at nothing; a
        // predeclared type at `PREDECLARED`.
        let src = "@version(v0.17.0)\n\na: {b: 1, c: b}\nd: a.c\ne: {f: d, g: a}\n\
                   x: int\nF=y: {p: 1}\nz: F.p\nv: X={q: 1, r: X.q}\n";
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", src).unwrap();
        let opts = crate::PrintOptions {
            schema: true,
            indent: "\t".into(),
            language_version: Some("v0.17.0".into()),
            ..Default::default()
        };
        let out = ctx.print_linked(root, &opts);
        let (mut t, r, links) = out.tree().unwrap();
        let fo = cuecue_format::FormatOptions::default();
        let text = cuecue_format::print(&mut t, r, &fo);
        assert_eq!(text, ctx.print(root, &opts), "the tree prints as the text");
        let got: Vec<String> = links
            .iter()
            .map(|&(i, n)| {
                let name = match t.node(i) {
                    cuecue_format::Node::Ident { name, .. } => t.text(*name).to_owned(),
                    _ => String::new(),
                };
                let to = if n == crate::DefOutput::PREDECLARED {
                    "predeclared".to_owned()
                } else {
                    match t.node(n) {
                        cuecue_format::Node::BasicLit { .. } => "lit".into(),
                        cuecue_format::Node::Struct { .. } => "struct".into(),
                        cuecue_format::Node::Field(_) => "field".into(),
                        n => format!("{n:?}"),
                    }
                };
                format!("{name}->{to}")
            })
            .collect();
        assert_eq!(
            got,
            [
                "b->lit",
                "a->struct",
                "d->lit",
                "a->struct",
                "int->predeclared",
                "F->field"
            ]
        );
    }
}
