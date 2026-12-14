//! Values a host builds directly, without positions (Go's `convert.FromGoValue`), and
//! filled in at a path (Go's `Value.FillPath`).

use std::sync::Arc;

use crate::ir::{ArcType, Decl, ExprId, Ir, ListElem, Pos, StructLit};
use crate::label::Label;
use crate::num::{Num, NumError, parse_literal};
use crate::store::{CloseCtx, ConjExpr, Conjunct, EnvId, VertexId};
use crate::{Kind, Runtime, Selector};

/// An expression of a host value (see [`Runtime::host_fill`]).
#[derive(Clone, Copy, Debug)]
pub struct HostExpr(ExprId);

impl Runtime {
    fn host(&mut self, ir: Ir) -> HostExpr {
        HostExpr(self.eng.prog.add(ir, Pos::NONE))
    }

    /// Give a reusable host expression its own evaluation vertex.
    pub fn host_shared(&mut self, expr: HostExpr) -> HostExpr {
        let v = self.host_fill(&[], expr);
        self.eng.store.vm(v).extra().host_root = true;
        self.host(Ir::Vertex(v))
    }

    /// The unconstrained CUE value `_`.
    pub fn host_top(&mut self) -> HostExpr {
        self.host(Ir::Top)
    }

    /// `null`.
    pub fn host_null(&mut self) -> HostExpr {
        self.host(Ir::Null)
    }

    /// `true` or `false`.
    pub fn host_bool(&mut self, b: bool) -> HostExpr {
        self.host(Ir::Bool(b))
    }

    /// An integer.
    pub fn host_int(&mut self, i: i64) -> HostExpr {
        self.host_num(Num::int(i))
    }

    /// The number of the CUE literal `lit` (`1.5`, `0x10`).
    ///
    /// # Errors
    ///
    /// `lit` is not a number literal.
    pub fn host_number(&mut self, lit: &str) -> Result<HostExpr, NumError> {
        let n = parse_literal(lit)?;
        Ok(self.host_num(n))
    }

    /// A host number with its original kind and sign, including negative zero.
    pub fn host_num(&mut self, n: Num) -> HostExpr {
        self.host(Ir::Num(n))
    }

    /// A string.
    pub fn host_string(&mut self, s: &str) -> HostExpr {
        self.host(Ir::Str(Arc::from(s)))
    }

    /// Bytes.
    pub fn host_bytes(&mut self, b: &[u8]) -> HostExpr {
        self.host(Ir::Bytes(Arc::from(b)))
    }

    /// Construct a list from values in this runtime.
    pub fn new_list(&mut self, values: impl IntoIterator<Item = VertexId>) -> VertexId {
        let elems = values.into_iter().map(ListElem::Vertex).collect();
        let env = self.eng.root_env();
        self.eng.inline_list(elems, env, false)
    }

    /// The closed list `[xs...]`.
    pub fn host_list(&mut self, xs: &[HostExpr]) -> HostExpr {
        let elems = xs.iter().map(|x| ListElem::Expr(x.0)).collect();
        self.host(Ir::List {
            elems,
            rest: None,
            open_data: false,
        })
    }

    /// The disjunction `xs[0] | xs[1] | ...`.
    pub fn host_or(&mut self, xs: &[HostExpr]) -> HostExpr {
        let elems = xs.iter().map(|x| (x.0, false)).collect();
        self.host(Ir::Disjunction {
            elems,
            has_defaults: false,
        })
    }

    /// The struct `{name: x, ...}`, each name a regular string label (as Go converts a map).
    pub fn host_struct(&mut self, fields: &[(&str, HostExpr)]) -> HostExpr {
        let decls = fields
            .iter()
            .map(|&(k, x)| Decl::Field {
                label: Label::string(&mut self.eng.int, k),
                arc: ArcType::Member,
                value: x.0,
            })
            .collect();
        self.struct_of(decls)
    }

    fn struct_of(&mut self, decls: Vec<Decl>) -> HostExpr {
        let s = self.eng.prog.add_struct(StructLit {
            decls,
            ..StructLit::default()
        });
        self.host(Ir::Struct(s))
    }

    fn fill_at(&mut self, label: Label, arc: ArcType, value: HostExpr) -> HostExpr {
        if arc == ArcType::Member
            && let Some(i) = label.as_index()
        {
            return self.fill_index(i, value);
        }
        self.struct_of(vec![Decl::Field {
            label,
            arc,
            value: value.0,
        }])
    }

    fn fill_index(&mut self, index: u32, value: HostExpr) -> HostExpr {
        // The prefix uses one shared top, just as in Go's Value.FillPath.
        let mut elems = vec![ListElem::Expr(self.host(Ir::Top).0); index as usize];
        elems.push(ListElem::Expr(value.0));
        self.host(Ir::List {
            elems,
            rest: Some(None),
            open_data: false,
        })
    }

    fn selector_label(&mut self, sel: Selector<'_>) -> Result<(Label, ArcType), String> {
        let label = match sel.unconstrained() {
            Selector::Invalid(errors) => return Err(errors.join("\n")),
            Selector::Field(name) => self.string_label(name),
            Selector::AnyString => Label::ANY_STRING,
            Selector::AnyIndex => Label::ANY_INDEX,
            Selector::Definition(name) => {
                let prefixed;
                let name = if name.starts_with('#') || name.starts_with("_#") {
                    name
                } else {
                    prefixed = format!("#{name}");
                    &prefixed
                };
                if !cuecue_syntax::literal::is_valid_ident(name) {
                    return Err(format!("invalid definition {name}"));
                }
                Label::ident(&mut self.eng.int, name, "")
            }
            Selector::Hidden(name, pkg) => {
                if !cuecue_syntax::literal::is_valid_ident(name)
                    || !name.starts_with('_')
                    || pkg.is_empty()
                {
                    return Err(format!("invalid hidden field {name} in package {pkg}"));
                }
                Label::ident(&mut self.eng.int, name, pkg)
            }
            Selector::Index(i) => Label::index(Selector::checked_index(i.into())?),
            _ => return Err("expected a field or index".into()),
        };
        Ok((label, sel.arc_type()))
    }

    /// Select a member or constraint without evaluating a selector expression.
    /// A sibling's error does not prevent lookup (`cue.Value.LookupPath`).
    pub fn select(&mut self, v: VertexId, sel: Selector<'_>) -> Option<VertexId> {
        match sel.unconstrained() {
            Selector::AnyString => return self.any_field(v),
            Selector::AnyIndex => return self.any_element(v),
            _ => {}
        }
        let (label, arc) = self.selector_label(sel).ok()?;
        let w = self.checked_read(v)?;
        if let Some(a) = self.eng.store.arc(w, label) {
            let at = self.eng.store.v(a).arc_type;
            if at == ArcType::Member
                || (arc != ArcType::Member && matches!(at, ArcType::Optional | ArcType::Required))
            {
                self.eng.finalize(a);
                return Some(a);
            }
        }
        if arc == ArcType::Member {
            None
        } else if label.as_index().is_some() {
            self.constraint_element(w, label)
        } else {
            self.constraint_field(w, label)
        }
    }

    pub(crate) fn place_result(&mut self, v: VertexId, out: VertexId) -> VertexId {
        let input = self.eng.store.v(v);
        let (label, parent) = (input.label, input.parent);
        self.eng.store.vm(out).label = label;
        self.eng.store.set_parent(out, parent);
        out
    }

    /// Build the error value for a failed selector at the last successful path.
    pub fn selection_error(
        &mut self,
        v: VertexId,
        sel: Selector<'_>,
        path: Vec<Label>,
    ) -> VertexId {
        if let Some(reason) = self.stop_reason() {
            return self.eng.stop_vertex(reason);
        }
        let mut err = self.missing_selector(v, sel);
        err.path = Some(path);
        let out = self.eng.value_vertex(crate::value::Value::bottom(err));
        self.place_result(v, out)
    }

    fn missing_selector(&mut self, v: VertexId, sel: Selector<'_>) -> crate::Bottom {
        use crate::{Bottom, ErrCode};
        let w = self.resolved(v);
        let mut name = match sel.unconstrained() {
            Selector::Pattern | Selector::Filter(_) => {
                return Bottom::new(
                    ErrCode::Eval,
                    "cannot look up pattern constraints other than AnyString or AnyIndex",
                );
            }
            _ => match self.selector_label(sel) {
                Ok((label, arc)) => {
                    let mut text = label.selector(&self.eng.int);
                    match arc {
                        ArcType::Optional => text.push('?'),
                        ArcType::Required => text.push('!'),
                        _ => {}
                    }
                    text
                }
                Err(msg) => return Bottom::new(ErrCode::Eval, msg),
            },
        };
        if let Selector::Hidden(field, scope) = sel {
            let mut packages = Vec::new();
            for &a in &self.eng.store.v(w).arcs {
                if let Selector::Hidden(n, pkg) = self.path_selector(self.label(a))
                    && n == field
                    && pkg != scope
                {
                    packages.push(format!("package {}", crate::label::quote(pkg)));
                }
            }
            if !packages.is_empty() {
                use std::fmt::Write as _;
                let _ = write!(
                    name,
                    " in package {}; hidden fields are scoped by package, and this value has {field} in {}",
                    crate::label::quote(scope),
                    packages.join(" and ")
                );
            }
        }
        let code = if self.allows(v, sel) {
            ErrCode::Incomplete
        } else {
            ErrCode::Eval
        };
        let mut err = Bottom::new(code, format!("field not found: {name}"));
        err.not_exists = true;
        let x = self.eng.store.v(w);
        if x.err.is_none() && !x.is_list && !x.kind.overlaps(Kind::STRUCT) {
            err = err.at_all(&self.eng.value_pos(w)).primary_if_placed();
        }
        err
    }

    /// Construct a constraint for `value` at `path`, then unify at the
    /// original location of `base` (Go's `Value.FillPath`).
    ///
    /// # Errors
    ///
    /// The path contains an invalid label or a pattern selector.
    pub fn fill_path(
        &mut self,
        base: VertexId,
        path: &[Selector<'_>],
        value: VertexId,
    ) -> Result<VertexId, String> {
        if path.is_empty() {
            return Ok(self.unify_at(base, value));
        }
        let mut x = self.host(Ir::Vertex(value));
        for &sel in path.iter().rev() {
            x = match sel {
                Selector::AnyIndex => self.host(Ir::List {
                    elems: Vec::new(),
                    rest: Some(Some(x.0)),
                    open_data: false,
                }),
                Selector::AnyString => {
                    let filter = self.host(Ir::Basic(Kind::STRING)).0;
                    self.struct_of(vec![Decl::Pattern { filter, value: x.0 }])
                }
                s if matches!(s.unconstrained(), Selector::Pattern | Selector::Filter(_)) => {
                    return Err("cannot use pattern selector in FillPath".into());
                }
                _ => {
                    let (label, arc) = self
                        .selector_label(sel)
                        .map_err(|msg| format!("invalid path: {msg}"))?;
                    self.fill_at(label, arc, x)
                }
            };
        }
        let env = self.eng.root_env();
        let constraint = self.host_vertex(x, env);
        self.eng.finalize(constraint);
        Ok(self.unify_at(base, constraint))
    }

    /// A value that is `x` at `path`, to unify with the containing value.
    pub fn host_fill(&mut self, path: &[Label], mut x: HostExpr) -> VertexId {
        for &label in path.iter().rev() {
            x = self.fill_at(label, ArcType::Member, x);
        }
        let env = self.eng.root_env();
        self.host_vertex(x, env)
    }

    fn host_vertex(&mut self, x: HostExpr, env: EnvId) -> VertexId {
        let v = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.store.vm(v).arc_type = ArcType::Member;
        self.eng.store.vm(v).conjuncts.push(Conjunct {
            expr: ConjExpr::Expr(x.0),
            env,
            close: CloseCtx::default(),
        });
        v
    }
}
