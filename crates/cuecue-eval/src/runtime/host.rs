//! Values a host builds directly, without positions (Go's `convert.FromGoValue`), and
//! filled in at a path (Go's `Value.FillPath`).

use std::sync::Arc;

use crate::Runtime;
use crate::ir::{ArcType, Decl, ExprId, Ir, ListElem, Pos, StructLit};
use crate::label::Label;
use crate::num::{Num, NumError, parse_literal};
use crate::store::{CloseCtx, ConjExpr, Conjunct, VertexId};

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

    /// A value that is `x` at `path` (Go's `Value.FillPath`): nested in a struct for each
    /// field, and in a list `[_, ..., x, ...]` for each index. Unify it with the value the
    /// path is in to fill `x` in.
    pub fn host_fill(&mut self, path: &[Label], x: HostExpr) -> VertexId {
        let mut x = x;
        for &l in path.iter().rev() {
            x = match l.as_index() {
                Some(n) => {
                    let mut elems = Vec::new();
                    for _ in 0..n {
                        elems.push(ListElem::Expr(self.host(Ir::Top).0));
                    }
                    elems.push(ListElem::Expr(x.0));
                    self.host(Ir::List {
                        elems,
                        rest: Some(None),
                        open_data: false,
                    })
                }
                None => self.struct_of(vec![Decl::Field {
                    label: l,
                    arc: ArcType::Member,
                    value: x.0,
                }]),
            };
        }
        let v = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.store.vm(v).arc_type = ArcType::Member;
        let env = self.eng.root_env();
        self.eng.store.vm(v).conjuncts.push(Conjunct {
            expr: ConjExpr::Expr(x.0),
            env,
            close: CloseCtx::default(),
        });
        v
    }
}
