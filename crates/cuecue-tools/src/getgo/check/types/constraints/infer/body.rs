//! Statements that survive the `purgeFuncBodies` pass inside `[...]T` literals.
//! Go filters missing returns even for these bodies (isPurgedBodyError).
use super::{Actual, BTreeSet, Context, Expr, FuncType, Token, arity, assign};
use crate::getgo::check::{
    components, package_names,
    types::{Checker, Checks, constraints::Check, is_type, labels},
};
use crate::go::ast::{self, BlockStmt, Decl, Ident, Spec, Stmt};

struct Local<'a> {
    id: &'a Ident,
    typ: Option<&'a Expr>,
    init: Option<&'a Expr>,
    used: bool,
    constant: bool,
}

#[derive(Default, Clone, Copy)]
struct Branches {
    loops: bool,
    breaks: bool,
    fallthrough: bool,
    final_case: bool,
    start: usize,
}

#[derive(Default)]
struct Body<'a> {
    locals: Vec<Local<'a>>,
    unused: Vec<(usize, &'a Ident)>,
    scope: usize,
    next_scope: usize,
    results: Vec<&'a Expr>,
    named: bool,
}

impl<'a> Context<'a> {
    pub(in super::super) fn function_body(&mut self, sig: &'a FuncType, body: &'a BlockStmt) {
        Body::default().function(self, sig, body);
    }
}

impl<'a> Body<'a> {
    fn function(&mut self, c: &mut Context<'a>, sig: &'a FuncType, body: &'a BlockStmt) {
        let start = self.locals.len();
        let outer = std::mem::take(&mut self.results);
        let named = std::mem::take(&mut self.named);
        let unused = std::mem::take(&mut self.unused);
        for list in std::iter::once(&sig.params).chain(&sig.results) {
            for field in &list.list {
                for id in &field.names {
                    self.locals.push(Local {
                        id,
                        typ: field.typ.as_ref(),
                        init: None,
                        used: true,
                        constant: false,
                    });
                }
            }
        }
        if let Some(results) = &sig.results {
            self.named = results.list.iter().any(|field| !field.names.is_empty());
            self.results.extend(components(results));
        }
        for stmt in &body.list {
            self.stmt(
                c,
                stmt,
                Branches {
                    start,
                    ..Default::default()
                },
            );
        }
        self.leave(start);
        labels::check(c.file, body, c.errors);

        self.unused.sort_by_key(|(scope, id)| (*scope, id.pos()));
        for (_, id) in &self.unused {
            c.error(id.pos(), format!("declared and not used: {}", id.name));
        }
        self.unused = unused;
        self.results = outer;
        self.named = named;
    }

    fn leave(&mut self, start: usize) {
        for local in self.locals.drain(start..) {
            if !local.used && local.id.name != "_" {
                self.unused.push((self.scope, local.id));
            }
        }
    }

    fn list(&mut self, c: &mut Context<'a>, list: &'a [Stmt], scope: Branches) {
        let start = self.locals.len();
        self.next_scope += 1;
        let parent = std::mem::replace(&mut self.scope, self.next_scope);
        for (i, s) in list.iter().enumerate() {
            self.stmt(
                c,
                s,
                Branches {
                    fallthrough: scope.fallthrough && i + 1 == list.len(),
                    final_case: scope.final_case && i + 1 == list.len(),
                    start,
                    ..scope
                },
            );
        }
        self.leave(start);
        self.scope = parent;
    }

    fn local(&self, x: &Expr) -> Option<&Local<'a>> {
        let Expr::Ident(n) = x.unparen() else {
            return None;
        };
        self.locals
            .iter()
            .rev()
            .find(|l| l.id.name == n.name && n.name != "_")
    }

    fn bind(&mut self, c: &mut Context<'a>, e: &'a Expr, read: bool) {
        if let Expr::Ident(n) = e
            && let Some(local) = self.locals.iter_mut().rev().find(|l| l.id.name == n.name)
        {
            local.used |= read;
            std::rc::Rc::make_mut(c.bindings.get_or_insert_with(Default::default)).insert(
                std::ptr::from_ref(e),
                super::super::Binding {
                    typ: local.typ,
                    init: local.init,
                    constant: local.constant,
                },
            );
        }
    }

    fn value<'s>(c: &Context<'s>, x: &'s Expr) -> Option<Actual<'s>> {
        let mut arg = c.ty(x).single(&mut BTreeSet::new())?;
        arg.x = x;
        Some(arg)
    }

    fn expr(&mut self, c: &mut Context<'a>, x: &'a Expr) -> bool {
        self.operand(c, x, "value")
    }

    fn operand(&mut self, c: &mut Context<'a>, x: &'a Expr, usage: &'static str) -> bool {
        // Resolve local declarations in the same checker as package initializers.
        let names = c
            .pkg
            .files
            .iter()
            .flat_map(|file| {
                file.ast
                    .decls
                    .iter()
                    .flat_map(package_names)
                    .map(|n| (n.name.as_str(), file.positions.position(n.pos())))
            })
            .chain(
                self.locals
                    .iter()
                    .filter(|l| l.id.name != "_")
                    .map(|l| (l.id.name.as_str(), c.file.positions.position(l.id.pos()))),
            )
            .collect();
        let mut checks = Checks::default();
        let mut delayed = Vec::new();
        let before = c.errors.len();
        let mut checker = Checker {
            e: c.e,
            pkg: c.pkg,
            file: c.file,
            dots: c.file.dot_imports(c.e),
            checks: &mut checks,
            names: &names,
            bounds: c.bounds.clone(),
            errors: c.errors,
            delayed: &mut delayed,
            iota: None,
            in_argument: true,
            inherited: None,
        };
        if usage == "type" {
            checker.var_type(x);
        } else {
            checker.initializer_usage(x, usage);
        }
        let valid = c.errors.len() == before;
        ast::inspect_exprs(x, &mut |e| {
            if matches!(e, Expr::FuncLit { .. })
                || checks.unused_args.contains(&std::ptr::from_ref(e))
            {
                return false;
            }
            self.bind(c, e, true);
            true
        });
        for mut task in delayed {
            task.bindings.clone_from(&c.bindings);
            if let Check::Body(typ, body) = task.check {
                self.function(c, typ, body);
            } else {
                task.run(
                    c.e,
                    c.pkg,
                    &mut checks.invalid,
                    &mut checks.unused_args,
                    c.errors,
                );
            }
        }
        valid && !checks.invalid.contains(&std::ptr::from_ref(x))
    }

    fn expression_statement(&mut self, c: &mut Context<'a>, x: &'a Expr) {
        if !self.operand(c, x, "statement") {
            return;
        }
        let local = self.local(x).is_some();
        if !local && is_type(c.e, c.pkg, c.file, &c.bounds, x) {
            c.error(
                x.pos(),
                format!("{} (type) is not an expression", c.file.operand_text(x)),
            );
            return;
        }
        if !local && (c.pkg.builtin(x).is_some() || c.file.unsafe_builtin(x).is_some()) {
            c.error(
                x.pos(),
                format!("{} (built-in) must be called", c.file.operand_text(x)),
            );
            return;
        }
        match x.unparen() {
            Expr::Unary {
                op: Token::Arrow, ..
            } => return,
            Expr::Call { fun, .. } => {
                if self.local(fun).is_some() {
                    return;
                }
                let name = c.pkg.builtin(fun).or_else(|| c.file.unsafe_builtin(fun));
                if matches!(
                    name,
                    Some(
                        "clear"
                            | "close"
                            | "copy"
                            | "delete"
                            | "panic"
                            | "print"
                            | "println"
                            | "recover"
                    )
                ) || name.is_none() && !is_type(c.e, c.pkg, c.file, &c.bounds, fun)
                {
                    return;
                }
            }
            _ => {}
        }
        if let Some(arg) = Self::value(c, x) {
            let site = c.ty(x);
            let text = if let Some(local) = self.local(x)
                && local.constant
                && let Some(init) = local.init
                && let Some((text, _)) = c.e.argument_constant(&site, init, None)
            {
                assign::constant(&arg.source(&site), &text, arg.untyped, &arg.ty)
            } else {
                arg.operand(&site)
            };
            c.error(x.pos(), format!("{text} is not used"));
        }
    }

    fn condition(&mut self, c: &mut Context<'a>, x: &'a Expr, kind: &str) {
        if self.expr(c, x)
            && let Some(v) = Self::value(c, x)
            && !v.ty.all_basic(|s| s == "bool")
        {
            c.error(
                x.pos(),
                format!("non-boolean condition in {kind} statement"),
            );
        }
    }

    fn returns(&mut self, c: &mut Context<'a>, pos: usize, results: &'a [Expr]) {
        if results.is_empty() && self.named {
            return;
        }
        let mut args = vec![];
        let before = c.errors.len();
        for x in results {
            if !self.expr(c, x) {
                continue;
            }
            if let Some(v) = Self::value(c, x) {
                args.push(v);
            } else if let Some(vals) = c.ty(x).values(&mut BTreeSet::new()) {
                args.extend(vals);
            }
        }
        if c.errors.len() > before {
            return;
        }
        if args.len() == self.results.len() {
            for (arg, t) in args.iter().zip(&self.results) {
                match assign::check_value(&c.ty(arg.x), arg, &c.ty(t), || "return statement".into())
                {
                    Ok(errors) => c.report(errors),
                    Err((pos, msg)) => c.error(pos, msg),
                }
            }
        } else {
            let (at, kind) = args
                .get(self.results.len())
                .map_or((results.last().map_or(pos, Expr::pos), "not enough"), |v| {
                    (v.x.pos(), "too many")
                });
            let have = arity::summary(&args);
            let want = self
                .results
                .iter()
                .map(|x| c.ty(x).text())
                .collect::<Vec<_>>()
                .join(", ");
            c.error(
                at,
                format!("{kind} return values\n\thave ({have})\n\twant ({want})"),
            );
        }
    }

    fn stmt(&mut self, c: &mut Context<'a>, s: &'a Stmt, scope: Branches) {
        let start = self.locals.len();
        let nested = Branches {
            fallthrough: false,
            final_case: false,
            start,
            ..scope
        };
        let cycle = Branches {
            loops: true,
            breaks: true,
            ..nested
        };
        match s {
            Stmt::Labeled { stmt, .. } => {
                self.stmt(c, stmt, scope);
                return;
            }
            Stmt::Branch {
                tok, label: None, ..
            } => match tok {
                Token::Break if !scope.breaks => {
                    c.error(s.pos(), "break not in for, switch, or select statement");
                }
                Token::Continue if !scope.loops => {
                    c.error(s.pos(), "continue not in for statement");
                }
                Token::Fallthrough if scope.final_case => {
                    c.error(s.pos(), "cannot fallthrough final case in switch");
                }
                Token::Fallthrough if !scope.fallthrough => {
                    c.error(s.pos(), "fallthrough statement out of place");
                }
                _ => {}
            },
            Stmt::Bad { .. } | Stmt::Empty { .. } | Stmt::Branch { .. } => {}
            Stmt::Expr(x) => self.expression_statement(c, x),
            Stmt::Block(b) => self.list(c, &b.list, nested),
            Stmt::Decl(d) => {
                if let Decl::Gen { tok, specs, .. } = d.as_ref() {
                    for spec in specs {
                        match spec {
                            Spec::Value {
                                names, typ, values, ..
                            } => {
                                if let Some(t) = typ {
                                    self.operand(c, t, "type");
                                }
                                for v in values {
                                    if self.expr(c, v) {
                                        c.init(
                                            v,
                                            typ.as_ref(),
                                            *tok,
                                            if values.len() == 1 { names.len() } else { 1 },
                                        );
                                    }
                                }
                                for (i, id) in names.iter().enumerate() {
                                    if id.name != "_"
                                        && let Some(old) = self.locals[scope.start..]
                                            .iter()
                                            .find(|l| l.id.name == id.name)
                                    {
                                        c.error(
                                            id.pos(),
                                            format!("{} redeclared in this block", id.name),
                                        );
                                        c.error(
                                            old.id.pos(),
                                            format!("\tother declaration of {}", id.name),
                                        );
                                        continue;
                                    }
                                    self.locals.push(Local {
                                        id,
                                        typ: typ.as_ref(),
                                        init: values.get(i),
                                        used: *tok == Token::Const,
                                        constant: *tok == Token::Const,
                                    });
                                }
                            }
                            Spec::Type { name, typ, .. } => self.locals.push(Local {
                                id: name,
                                typ: Some(typ),
                                init: None,
                                used: true,
                                constant: false,
                            }),
                            Spec::Import { .. } => {}
                        }
                    }
                }
                return;
            }
            Stmt::Assign {
                lhs,
                rhs,
                tok,
                tok_pos,
            } => {
                for x in rhs {
                    self.expr(c, x);
                }
                for (i, x) in lhs.iter().enumerate() {
                    if let Expr::Ident(id) = x {
                        if let Some(v) = rhs.get(i)
                            && let Some(arg) = Self::value(c, v)
                            && arg.untyped == Some("nil")
                        {
                            if id.name == "_" {
                                c.error(
                                    v.pos(),
                                    "use of untyped nil in assignment to _ identifier",
                                );
                            } else if *tok == Token::Define && self.local(x).is_none() {
                                c.error(v.pos(), "use of untyped nil in assignment");
                            }
                        }
                        if id.name == "_" {
                            continue;
                        }
                        self.bind(c, x, false);
                        if *tok == Token::Define
                            && !self.locals[scope.start..]
                                .iter()
                                .any(|l| l.id.name == id.name)
                        {
                            self.locals.push(Local {
                                id,
                                typ: None,
                                init: rhs.get(i),
                                used: false,
                                constant: false,
                            });
                        } else if self.local(x).is_none() {
                            self.expr(c, x);
                        } else if let Some(v) = rhs.get(i)
                            && let Some(arg) = Self::value(c, v)
                            && let Some(dest) = Self::value(c, x)
                        {
                            match assign::check_value(&c.ty(v), &arg, &dest.ty, || {
                                "assignment".into()
                            }) {
                                Ok(errors) => c.report(errors),
                                Err((pos, msg)) => c.error(pos, msg),
                            }
                        }
                    } else {
                        self.expr(c, x);
                    }
                }
                if *tok == Token::Define && start == self.locals.len() {
                    c.error(*tok_pos, "no new variables on left side of :=");
                }
                return;
            }
            Stmt::Return { ret, results } => self.returns(c, *ret, results),
            Stmt::IncDec { x, .. } => {
                self.expr(c, x);
            }
            Stmt::Send { chan, value, .. } => {
                self.expr(c, chan);
                self.expr(c, value);
            }
            Stmt::Defer { call, .. } | Stmt::Go { call, .. } => {
                self.expr(c, call);
            }
            Stmt::If {
                init,
                cond,
                body,
                els,
                ..
            } => {
                if let Some(i) = init {
                    self.stmt(c, i, nested);
                }
                self.condition(c, cond, "if");
                self.list(c, &body.list, nested);
                if let Some(e) = els {
                    self.stmt(c, e, nested);
                }
            }
            Stmt::For {
                init,
                cond,
                post,
                body,
                ..
            } => {
                if let Some(i) = init {
                    self.stmt(c, i, nested);
                }
                if let Some(x) = cond {
                    self.condition(c, x, "for");
                }
                if let Some(p) = post {
                    self.stmt(c, p, nested);
                }
                self.list(c, &body.list, cycle);
            }
            Stmt::Range {
                key,
                value,
                tok,
                x,
                body,
                ..
            } => {
                self.expr(c, x);
                for name in key.iter().chain(value) {
                    if *tok == Token::Define
                        && let Expr::Ident(id) = name.as_ref()
                    {
                        self.locals.push(Local {
                            id,
                            typ: None,
                            init: None,
                            used: false,
                            constant: false,
                        });
                    } else if !matches!(name.as_ref(),Expr::Ident(n) if n.name=="_") {
                        self.expr(c, name);
                    }
                }
                self.list(c, &body.list, cycle);
            }
            Stmt::Switch { init, body, .. } | Stmt::TypeSwitch { init, body, .. } => {
                if let Some(i) = init {
                    self.stmt(c, i, nested);
                }
                match s {
                    Stmt::Switch { tag: Some(tag), .. } => {
                        self.expr(c, tag);
                    }
                    Stmt::TypeSwitch { assign, .. } => self.stmt(c, assign, nested),
                    _ => {}
                }
                for (i, clause) in body.list.iter().enumerate() {
                    self.stmt(
                        c,
                        clause,
                        Branches {
                            breaks: true,
                            final_case: matches!(s, Stmt::Switch { .. })
                                && i + 1 == body.list.len(),
                            fallthrough: matches!(s, Stmt::Switch { .. })
                                && i + 1 < body.list.len(),
                            ..scope
                        },
                    );
                }
            }
            Stmt::CaseClause { list, body, .. } => {
                for x in list {
                    self.expr(c, x);
                }
                self.list(c, body, scope);
            }
            Stmt::Select { body, .. } => self.list(
                c,
                &body.list,
                Branches {
                    breaks: true,
                    ..nested
                },
            ),
            Stmt::CommClause { comm, body, .. } => {
                if let Some(s) = comm {
                    self.stmt(c, s, nested);
                }
                self.list(c, body, nested);
            }
        }
        self.leave(start);
    }
}
