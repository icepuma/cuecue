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
        self.host(Ir::Num(Num::int(i)))
    }

    /// The number of the CUE literal `lit` (`1.5`, `0x10`).
    ///
    /// # Errors
    ///
    /// `lit` is not a number literal.
    pub fn host_number(&mut self, lit: &str) -> Result<HostExpr, NumError> {
        let n = parse_literal(lit)?;
        Ok(self.host(Ir::Num(n)))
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
        if let Some(i) = label.as_index() {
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
        match sel {
            Selector::Field(name) | Selector::Optional(name) | Selector::Required(name) => {
                let label = self.string_label(name);
                let arc = match sel {
                    Selector::Optional(_) => ArcType::Optional,
                    Selector::Required(_) => ArcType::Required,
                    _ => ArcType::Member,
                };
                Ok((label, arc))
            }
            Selector::Definition(name) => {
                let name = format!("#{}", name.strip_prefix('#').unwrap_or(name));
                if !cuecue_syntax::literal::is_valid_ident(&name) {
                    return Err(format!("invalid definition {name}"));
                }
                let label = Label::ident(&mut self.eng.int, &name, "");
                Ok((label, ArcType::Member))
            }
            Selector::Hidden(name, pkg) => {
                if !cuecue_syntax::literal::is_valid_ident(name)
                    || !name.starts_with('_')
                    || pkg.is_empty()
                {
                    return Err(format!("invalid hidden field {name} in package {pkg}"));
                }
                let label = Label::ident(&mut self.eng.int, name, pkg);
                Ok((label, ArcType::Member))
            }
            Selector::Index(i) => {
                // Go's adt.Feature reserves four tag bits and the wildcard.
                const LAST: u32 = (1 << 28) - 2;
                if i > LAST {
                    return Err(format!(
                        "invalid path: int label out of range ({i} not >=0 and <= {LAST})"
                    ));
                }
                Ok((Label::index(i), ArcType::Member))
            }
            _ => Err("expected a field or index".into()),
        }
    }

    /// Select a member or constraint without evaluating a selector expression.
    /// A sibling's error does not prevent lookup (`cue.Value.LookupPath`).
    pub fn select(&mut self, v: VertexId, sel: Selector<'_>) -> Option<VertexId> {
        match sel {
            Selector::AnyString => return self.any_field(v),
            Selector::AnyIndex => return self.any_element(v),
            _ => {}
        }
        let (label, arc) = self.selector_label(sel).ok()?;
        let w = self.resolved(v);
        if let Some(a) = self.eng.store.arc(w, label) {
            let at = self.eng.store.v(a).arc_type;
            if at == ArcType::Member
                || (arc != ArcType::Member && matches!(at, ArcType::Optional | ArcType::Required))
            {
                self.eng.finalize(a);
                return Some(a);
            }
        }
        match sel {
            Selector::Optional(name) | Selector::Required(name) => self.template_field(v, name),
            _ => None,
        }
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
        // Every enclosing struct or list introduces one scope. Bind the
        // reference outside those scopes so the original vertex retains
        // its lexical bindings, even beneath a pattern or list ellipsis.
        let up = u32::try_from(path.len()).map_err(|_| "invalid path: too many selectors")?;
        let mut x = self.host(Ir::ValueRef {
            up,
            field_alias: false,
        });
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
                Selector::Pattern => return Err("cannot use pattern selector in FillPath".into()),
                _ => {
                    let (label, arc) = self.selector_label(sel)?;
                    self.fill_at(label, arc, x)
                }
            };
        }
        let env = self.eng.new_env(None, value);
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
