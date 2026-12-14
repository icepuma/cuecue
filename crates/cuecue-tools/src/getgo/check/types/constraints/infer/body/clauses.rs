//! Clause checks from go/types/stmt.go. Defaults precede all other clause
//! diagnostics. Case values are checked immediately before their statements.
use super::super::{Actual, Ty, methods, values};
use super::{BlockStmt, Body, Branches, Context, Expr, Local, Stmt, Token, assign};
use crate::getgo::render::MapKey;
use std::collections::{BTreeMap, btree_map::Entry};

type Cases = BTreeMap<(String, Option<MapKey>), usize>;

impl<'a> Body<'a> {
    pub(super) fn clauses(c: &mut Context<'a>, body: &BlockStmt) {
        let mut first = None;
        for clause in &body.list {
            match clause {
                Stmt::CaseClause { list, .. } if list.is_empty() => {}
                Stmt::CommClause { comm: None, .. } => {}
                _ => continue,
            }
            if let Some(pos) = &first {
                c.error(clause.pos(), format!("multiple defaults (first at {pos})"));
            } else {
                first = Some(c.file.positions.position(clause.pos()));
            }
        }
    }

    pub(super) fn valid_comm(c: &mut Context<'a>, stmt: &Stmt) -> bool {
        let rhs = match stmt {
            Stmt::Send { .. } => return true,
            Stmt::Assign { rhs, .. } if rhs.len() == 1 => Some(&rhs[0]),
            Stmt::Expr(x) => Some(x.as_ref()),
            _ => None,
        };
        if matches!(
            rhs.map(Expr::unparen),
            Some(Expr::Unary {
                op: Token::Arrow,
                ..
            })
        ) {
            return true;
        }
        c.error(
            stmt.pos(),
            "select case must be send or receive (possibly with assignment)",
        );
        false
    }

    pub(super) fn switch(
        &mut self,
        c: &mut Context<'a>,
        s: &'a Stmt,
        body: &'a BlockStmt,
        scope: Branches,
    ) {
        let mut lhs = None;
        let mut guard = None;
        let mut used = false;
        let mut tag = None;
        let type_case = matches!(s, Stmt::TypeSwitch { .. });
        match s {
            Stmt::Switch { tag: Some(x), .. } => {
                tag = self.switch_tag(c, x).map(|ty| (ty, c.file.operand_text(x)));
            }
            Stmt::Switch { tag: None, .. } => {
                tag = Some((
                    c.ty(values::basic("bool").expect("predeclared bool type")),
                    "true".to_owned(),
                ));
            }
            Stmt::TypeSwitch { assign, .. } => {
                let rhs = match assign.as_ref() {
                    Stmt::Expr(x) => x.as_ref(),
                    Stmt::Assign {
                        lhs: names, rhs, ..
                    } => {
                        if let [Expr::Ident(n)] = names.as_slice() {
                            if n.name == "_" {
                                c.error(n.pos(), "no new variable on left side of :=");
                            } else {
                                lhs = Some(n);
                            }
                        }
                        let [x] = rhs.as_slice() else { return };
                        x
                    }
                    _ => return,
                };
                if let Expr::TypeAssert { x, .. } = rhs
                    && let Some(base) = self.standalone_expr(c, x)
                {
                    if base.ty.bound().is_some() {
                        c.error(
                            x.pos(),
                            format!(
                                "cannot use type switch on type parameter value {}",
                                base.operand(&c.ty(x))
                            ),
                        );
                    } else if base.ty.underlying().interface() {
                        guard = Some(base);
                    } else {
                        c.error(
                            x.pos(),
                            format!("{} is not an interface", base.operand(&c.ty(x))),
                        );
                    }
                }
            }
            _ => unreachable!(),
        }
        Self::clauses(c, body);
        let mut seen = Cases::new();
        for (i, clause) in body.list.iter().enumerate() {
            let Stmt::CaseClause {
                list, body: stmts, ..
            } = clause
            else {
                continue;
            };
            let mut typ = None;
            for x in list {
                if type_case {
                    typ = self.case_type(c, x, guard.as_ref(), &mut seen);
                } else if let Some(arg) = self.standalone_expr(c, x)
                    && let Some((ty, name)) = &tag
                {
                    Self::case_value(c, arg, ty, name, &mut seen);
                }
            }
            let start = self.locals.len();
            if let Some(id) = lhs {
                self.locals.push(Local {
                    kind: "local variable",
                    id,
                    typ: if list.len() == 1 { typ } else { None },
                    init: guard.as_ref().map(|g| super::Initializer::Expression(g.x)),
                    used: false,
                    type_spec: None,
                    constant: None,
                });
            }
            let last = i + 1 == body.list.len();
            self.list_from(
                c,
                stmts,
                Branches {
                    breaks: true,
                    type_case,
                    final_case: !type_case && last,
                    fallthrough: !type_case && !last,
                    ..scope
                },
                start,
            );
            if lhs.is_some() {
                used |= self
                    .locals
                    .pop()
                    .expect("implicit type switch variable")
                    .used;
            }
        }
        if let Some(id) = lhs
            && !used
        {
            c.error(id.pos(), format!("{} declared and not used", id.name));
        }
    }

    fn case_type(
        &mut self,
        c: &mut Context<'a>,
        x: &'a Expr,
        guard: Option<&Actual<'a>>,
        seen: &mut Cases,
    ) -> Option<&'a Expr> {
        let nil =
            matches!(x.unparen(), Expr::Ident(n) if n.name == "nil") && self.local(x).is_none();
        if !nil && !self.operand(c, x, "type") {
            return None;
        }
        let ty = c.ty(x);
        let key = if nil { "<nil>".to_string() } else { ty.key() };
        match seen.entry((key, None)) {
            Entry::Occupied(old) => {
                let text = if nil { "nil".to_owned() } else { ty.text() };
                c.error(x.pos(), format!("duplicate case {text} in type switch"));
                c.error(*old.get(), "\tprevious case");
            }
            Entry::Vacant(slot) => {
                slot.insert(x.pos());
                if !nil
                    && let Some(base) = guard
                    && !ty.underlying().interface()
                    && let Some(reason) = methods::missing(&ty, &base.ty.set().methods)
                {
                    let name = ty.text();
                    let operand = base.operand(&c.ty(base.x));
                    c.error(
                        x.pos(),
                        format!("impossible type switch case: {name}\n\t{operand} cannot have dynamic type {name} {reason}"),
                    );
                }
            }
        }
        (!nil).then_some(x)
    }

    // go/types assigns the switch expression to an implicit variable.
    // If it fails, still check each case expression on its own.
    fn switch_tag(&mut self, c: &mut Context<'a>, x: &'a Expr) -> Option<Ty<'a>> {
        let arg = self.standalone_expr(c, x)?;
        if arg.untyped == Some("nil") {
            c.error(x.pos(), "use of untyped nil in switch expression");
            return None;
        }
        let site = c.ty(x);
        match assign::check_value(&site, &arg, &arg.ty, || "switch expression".into()) {
            Ok(errors) => c.report(errors),
            Err((pos, msg)) => {
                c.error(pos, msg);
                return None;
            }
        }
        if !assign::nilable(&arg.ty.underlying()) && arg.ty.incomparable_cause().is_some() {
            c.error(
                x.pos(),
                format!(
                    "cannot switch on {} ({} is not comparable)",
                    arg.operand(&site),
                    arg.ty.text()
                ),
            );
            return None;
        }
        Some(arg.ty)
    }

    fn case_value(
        c: &mut Context<'a>,
        mut arg: Actual<'a>,
        tag: &Ty<'a>,
        name: &str,
        seen: &mut Cases,
    ) {
        let x = arg.x;
        let site = c.ty(x);
        let base = tag.underlying();
        if arg.untyped == Some("nil") && assign::nilable(&base) {
            return;
        }
        let dynamic = arg.untyped.is_some() && base.interface() && base.set().methods.is_empty();
        if arg.untyped.is_some() {
            let target = if dynamic { &arg.ty } else { tag };
            if let Some((pos, msg)) = arg.conversion_error(&site, target) {
                c.error(pos, msg);
                // For an empty interface, conversion to the interface succeeded.
                // Defaulting may report overflow while the case still has a value.
                if !dynamic {
                    return;
                }
            }
            c.report(site.update_expr_type(x, target));
            if !dynamic {
                arg.ty.clone_from(tag);
            }
        }
        let ty = &arg.ty;
        let cause = if assign::failure(ty, tag).is_some() && assign::failure(tag, ty).is_some() {
            Some(format!("mismatched types {} and {}", ty.text(), tag.text()))
        } else {
            ty.incomparable_cause().or_else(|| tag.incomparable_cause())
        };
        if let Some(reason) = cause {
            c.error(
                x.pos(),
                format!(
                    "invalid case {} in switch on {name} ({reason})",
                    c.file.operand_text(x)
                ),
            );
            return;
        }
        // go/types.goVal only checks integers, floating-point constants
        // and strings. Interface tags preserve the case's dynamic type.
        let Expr::Ident(n) = ty.underlying().x else {
            return;
        };
        if matches!(n.name.as_str(), "bool" | "complex64" | "complex128") {
            return;
        }
        let Some((id, text)) = c.e.switch_key(&site, &n.name, dynamic) else {
            return;
        };
        match seen.entry((ty.key(), Some(id))) {
            Entry::Vacant(slot) => {
                slot.insert(x.pos());
            }
            Entry::Occupied(old) => {
                let desc = assign::constant(&arg.source(&site), &text, None, ty);
                c.error(
                    x.pos(),
                    format!("duplicate case {desc} in expression switch"),
                );
                c.error(*old.get(), "\tprevious case");
            }
        }
    }
}
