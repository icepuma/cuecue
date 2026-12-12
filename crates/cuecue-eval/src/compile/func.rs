//! Function literals and labeled calls (experiment `functions`), after Go's
//! `compiler.expr` for `*ast.Func` and `compiler.funcParam`.

use std::sync::Arc;

use cuecue_syntax::{BinaryOp, Constraint, ExprKind, Param};

use super::{Binding, CompileError, Compiler, Frame};
use crate::ir::{ArcType, ExprId, FuncLit, FuncParam, Ir, Pos};
use crate::label::Label;

impl Compiler<'_> {
    /// Compiles `func(params) -> ret: body`.
    pub(crate) fn func(&mut self, f: cuecue_syntax::Func, pos: Pos) -> ExprId {
        if !self.functions {
            return self.err(pos, "function syntax requires @experiment(functions)");
        }
        if f.open && f.body.is_some() {
            return self.err(pos, "open function signature cannot have a body");
        }
        let ast = self.ast;
        let params = &ast[f.params];
        // Go's resolver: parameter constraints, defaults and the result resolve in the
        // enclosing scope, where a reference to a parameter is reserved.
        let mut sig = Frame::default();
        for p in params {
            if let Some(name) = self.param_name(p) {
                sig.names.insert(name.into(), Binding::ReservedParam);
            }
        }
        self.frames.push(sig);
        let mut lit = FuncLit {
            params: Vec::with_capacity(params.len()),
            ret: None,
            body: None,
            open: f.open,
        };
        let mut seen_callable = false;
        let mut seen_name_only = false;
        let mut seen_local: Vec<Label> = Vec::new();
        let mut seen_label: Vec<Label> = Vec::new();
        let mut failed = None;
        for (i, p) in params.iter().enumerate() {
            let param = self.func_param(i, p);
            let ppos = param.pos;
            if (seen_callable && param.label.is_none()) || (seen_name_only && param.positional) {
                failed = Some(self.err(ppos, "positional parameter after named parameter"));
                break;
            }
            if let Some(l) = param.label {
                seen_callable = true;
                if !param.positional {
                    seen_name_only = true;
                }
                // The callable name must be unique even when the parameters declare distinct
                // local aliases: a labeled argument would otherwise bind to several.
                if seen_label.contains(&l) {
                    let msg = format!(
                        "parameter {} redeclared in same scope",
                        l.selector(self.int)
                    );
                    failed = Some(self.err(ppos, msg));
                    break;
                }
                seen_label.push(l);
            }
            if let Some(l) = param.local {
                if seen_local.contains(&l) {
                    let msg = format!(
                        "parameter {} redeclared in same scope",
                        l.selector(self.int)
                    );
                    failed = Some(self.err(ppos, msg));
                    break;
                }
                seen_local.push(l);
            }
            lit.params.push(param);
        }
        if failed.is_none() {
            lit.ret = f.ret.map(|r| self.expr(r));
        }
        self.frames.pop();
        if let Some(b) = failed {
            return b;
        }
        if let Some(body) = f.body {
            let mut frame = Frame {
                up: 1,
                ..Frame::default()
            };
            for p in &lit.params {
                if let Some(l) = p.local {
                    frame
                        .names
                        .insert(l.name(self.int).into(), Binding::Field(l));
                }
            }
            self.frames.push(frame);
            lit.body = Some(self.expr(body));
            self.pop_frame();
        }
        self.add(Ir::Func(Arc::new(lit)), pos)
    }

    /// The name a parameter binds in the body: its alias, else its label (Go's
    /// `funcParamLocal`, and the resolver's `newFuncScope`).
    fn param_name(&self, p: &Param) -> Option<String> {
        if let Some(a) = p.alias {
            let n = self.ast.name(a.field.name);
            return (n != "_").then(|| n.to_owned());
        }
        let l = p.label?;
        let n = self.ast.name(l.name);
        (n != "_").then(|| n.to_owned())
    }

    /// Go's `compiler.funcParam`: compiles parameter `i` in the closure scope.
    fn func_param(&mut self, i: usize, p: &Param) -> FuncParam {
        let pos = match p.label {
            Some(l) => self.pos(l.span),
            None => self.pos_of(p.value),
        };
        let local = self.param_name(p).map(|n| self.ident_label(&n));
        let mut param = FuncParam {
            label: None,
            local,
            value: None,
            default: None,
            positional: true,
            arc: ArcType::Member,
            pos,
        };
        if let Some(a) = p.alias
            && a.label.is_some()
        {
            let apos = self.pos(a.span);
            param.value = Some(self.err(
                apos,
                "dual postfix alias not supported in function parameters",
            ));
            return param;
        }
        if let Some(l) = p.label {
            let n = self.ast.name(l.name).to_owned();
            if n != "_" {
                param.label = Some(self.ident_label(&n));
            }
        }
        param.value = Some(self.expr(p.value));
        param.default = p.default.map(|d| self.expr(d));
        if let Some(b) = self.check_param_marks(i, p, &param) {
            param.value = Some(b);
            param.default = None;
            return param;
        }
        param.arc = match p.constraint {
            Constraint::Regular => ArcType::Member,
            Constraint::Required => ArcType::Required,
            Constraint::Optional => ArcType::Optional,
        };
        if param.arc != ArcType::Member {
            param.positional = false;
        }
        if param.label.is_none() && param.local.is_none() {
            param.positional = true;
        }
        param
    }

    /// Go's `funcParamName`: the callable label, else the local name, else the position.
    fn param_display(&self, i: usize, param: &FuncParam) -> String {
        match param.label.or(param.local) {
            Some(l) => l.selector(self.int),
            None => (i + 1).to_string(),
        }
    }

    /// Go's `checkFuncParamMarks`: a default mark written in the outermost disjunction of a
    /// parameter's constraint or default.
    fn check_param_marks(&mut self, i: usize, p: &Param, param: &FuncParam) -> Option<ExprId> {
        let name = self.param_display(i, param);
        if let Ir::Disjunction {
            elems,
            has_defaults: true,
        } = self.prog.ir(param.value?)
            && let ExprKind::Binary {
                op: BinaryOp::Or,
                x,
                y,
            } = self.ast[self.source_expr(p.value)].kind
        {
            let mut others = Vec::new();
            let mut def = None;
            for ((src, _), &(term, marked)) in super::expr::or_terms(self.ast, x, y).zip(elems) {
                if !marked {
                    others.push(self.term_text(src, term));
                } else if def.is_none() {
                    def = Some((self.term_text(src, term), self.prog.pos(term)));
                }
            }
            let (def, pos) = def?;
            let mut suggestion = format!("{} = {def}", others.join(" | "));
            if p.label.is_some() {
                suggestion = format!("{name}: {suggestion}");
            }
            let msg = format!(
                "parameter {name}: default mark not allowed in a constraint; write {suggestion} instead"
            );
            return Some(self.err(pos, msg));
        }
        let Ir::Disjunction {
            elems,
            has_defaults: true,
        } = self.prog.ir(param.default?)
        else {
            return None;
        };
        let pos = self.prog.pos(elems.iter().find(|(_, marked)| *marked)?.0);
        let msg = format!("parameter {name}: a default cannot itself carry a default mark");
        Some(self.err(pos, msg))
    }

    /// The labels of a call's arguments (Go's `CallExpr.ArgLabels`); empty when the call
    /// labels none.
    pub(crate) fn arg_labels(
        &mut self,
        args: &[cuecue_syntax::Arg],
    ) -> Result<Vec<Option<Label>>, ExprId> {
        if args.iter().all(|a| a.label.is_none()) {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(args.len());
        let mut seen = false;
        for a in args {
            match a.label {
                Some(l) => {
                    seen = true;
                    let n = self.ast.name(l.name).to_owned();
                    out.push((n != "_").then(|| self.ident_label(&n)));
                }
                None if seen => {
                    let p = self.pos_of(a.value);
                    return Err(self.err(p, "positional argument after labeled argument"));
                }
                None => out.push(None),
            }
        }
        Ok(out)
    }

    /// Reports a reference to a parameter from a parameter constraint, default or result
    /// (Go's resolver `reservedParam`).
    pub(crate) fn reserved_param(&mut self, name: &str, pos: Pos) -> ExprId {
        let msg =
            format!("cannot refer to parameter {name:?} in a parameter constraint or return type");
        self.errors.push(CompileError {
            path: String::new(),
            prev: None,
            msg: msg.clone(),
            pos,
        });
        self.add(Ir::Bottom(Some(Arc::from(msg.as_str()))), pos)
    }
}
