//! Statements that survive the `purgeFuncBodies` pass inside `[...]T` literals.
//! Go filters missing returns even for these bodies (isPurgedBodyError).
mod assignment;
mod clauses;
mod constants;
mod range;
mod returns;
use super::{Actual, BTreeSet, Context, Expr, FuncType, Mode, Token, assign, binary};
use crate::getgo::check::{
    components, package_names,
    types::{
        Checker, Checks, Initializer, Local,
        constraints::{Check, Pending},
        import_base, is_type, labels,
    },
};
use crate::go::ast::{self, BlockStmt, Decl, FieldList, Ident, Spec, Stmt};

#[derive(Default, Clone, Copy)]
struct Branches {
    loops: bool,
    breaks: bool,
    fallthrough: bool,
    final_case: bool,
    type_case: bool,
    start: usize,
}

#[derive(Default)]
struct Body<'a> {
    locals: Vec<Local<'a>>,
    invalid: BTreeSet<*const Expr>,
    delayed: Vec<Pending<'a>>,
    unused: Vec<(usize, &'a Ident)>,
    scope: usize,
    next_scope: usize,
    results: Option<&'a FieldList>,
}

impl<'a> Context<'a> {
    pub(in super::super) fn function_body(&mut self, sig: &'a FuncType, body: &'a BlockStmt) {
        Body {
            invalid: self.invalid.clone(),
            ..Body::default()
        }
        .function(self, sig, body);
    }
}

impl<'a> Body<'a> {
    fn function(&mut self, c: &mut Context<'a>, sig: &'a FuncType, body: &'a BlockStmt) {
        let start = self.locals.len();
        let outer = std::mem::replace(&mut self.results, sig.results.as_ref());
        let unused = std::mem::take(&mut self.unused);
        let mut names = BTreeSet::new();
        for (list, kind) in std::iter::once((&sig.params, "parameter"))
            .chain(sig.results.iter().map(|r| (r, "result variable")))
        {
            for field in &list.list {
                // A variadic parameter has type []T inside the function.
                // Keep the ellipsis on the signature for call checking.
                let (typ, init) = match field.typ.as_ref() {
                    Some(Expr::Ellipsis { elt: Some(t), .. }) => {
                        (None, Some(Initializer::inferred(&c.ty(t).slice())))
                    }
                    typ => (typ, None),
                };
                for id in &field.names {
                    // The signature check reports redeclarations. As in Go,
                    // only the first declaration binds a name in this body.
                    if id.name == "_" || !names.insert(id.name.as_str()) {
                        continue;
                    }
                    self.locals.push(Local {
                        kind,
                        id,
                        typ,
                        init: init.clone(),
                        used: true,
                        type_spec: None,
                        constant: None,
                    });
                }
            }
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
    }

    fn leave(&mut self, start: usize) {
        for local in self.locals.drain(start..) {
            if !local.used && local.id.name != "_" {
                self.unused.push((self.scope, local.id));
            }
        }
    }

    fn list(&mut self, c: &mut Context<'a>, list: &'a [Stmt], scope: Branches) {
        self.list_from(c, list, scope, self.locals.len());
    }

    fn list_from(&mut self, c: &mut Context<'a>, list: &'a [Stmt], scope: Branches, start: usize) {
        let first = self.locals.len();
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
        self.leave(first);
        self.scope = parent;
    }

    fn declare(&mut self, c: &mut Context<'a>, start: usize, local: Local<'a>) {
        let id = local.id;
        if id.name == "_" {
            return;
        }
        if let Some(old) = self.locals[start..].iter().find(|l| l.id.name == id.name) {
            c.error(id.pos(), format!("{} redeclared in this block", id.name));
            c.error(old.id.pos(), format!("\tother declaration of {}", id.name));
        } else {
            self.locals.push(local);
        }
    }

    fn variables(&mut self, c: &mut Context<'a>, spec: &'a Spec, start: usize) {
        let Spec::Value {
            names, typ, values, ..
        } = spec
        else {
            return;
        };
        c.file.check_arity(spec, None, c.errors);
        let top = self.delayed.len();
        let mut tuple = None;
        if let [v] = values.as_slice()
            && names.len() > 1
        {
            if let Some(t) = typ {
                self.operand(c, t, "type");
            }
            if self.expr(c, v)
                && let Some(vals) = Self::multi_expr(c, v, names.len() == 2)
            {
                if vals.len() == names.len() {
                    if typ.is_some() {
                        c.init(v, typ.as_ref(), Token::Var, names.len());
                    }
                    tuple = Some(vals);
                } else {
                    c.assignment_mismatch(names.len(), values, vals.len());
                }
            }
        } else {
            for (i, name) in names.iter().enumerate() {
                let valid = typ.as_ref().is_none_or(|t| self.operand(c, t, "type"));
                if let Some(v) = values.get(i)
                    && let Some(arg) = self.single_expr(c, v)
                    && valid
                {
                    if arg.mode != Mode::Variable
                        && arg
                            .ty
                            .signature
                            .is_some_and(|sig| sig.type_params.is_some())
                    {
                        c.assignment(&name.name, typ.as_ref(), v);
                    }
                    c.init(v, typ.as_ref(), Token::Var, 1);
                }
            }
        }
        self.process_delayed(c, top);
        for (i, id) in names.iter().enumerate() {
            self.declare(
                c,
                start,
                Local {
                    kind: "local variable",
                    id,
                    typ: typ
                        .as_ref()
                        .filter(|t| !self.invalid.contains(&std::ptr::from_ref(t.unparen()))),
                    init: if typ.is_some() {
                        None
                    } else if let Some(vals) = &tuple {
                        Some(Initializer::inferred(&vals[i].ty))
                    } else {
                        values
                            .get(i)
                            .filter(|_| names.len() == values.len())
                            .map(Initializer::Expression)
                    },
                    used: false,
                    type_spec: None,
                    constant: None,
                },
            );
        }
    }

    fn local(&self, x: &Expr) -> Option<&Local<'a>> {
        Local::lookup(&self.locals, x)
    }

    fn bind(&mut self, c: &mut Context<'a>, e: &'a Expr, read: bool) {
        if let Expr::Ident(n) = e
            && n.name != "_"
            && let Some(local) = self.locals.iter_mut().rev().find(|l| l.id.name == n.name)
        {
            local.used |= read;
            std::rc::Rc::make_mut(c.bindings.get_or_insert_with(Default::default)).insert(
                std::ptr::from_ref(e),
                super::super::Binding {
                    type_spec: local.type_spec,
                    typ: local.typ,
                    init: local.init.clone(),
                    constant: local.constant.clone(),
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
        self.check_operand(c, x, usage, None)
    }

    // A closure signature belongs to the enclosing scope. Its body is
    // resolved later, in the scope that includes the parameters.
    fn walk_operand(x: &'a Expr, visit: &mut dyn FnMut(&'a Expr) -> bool) {
        ast::inspect_exprs(x, &mut |e| {
            if !visit(e) {
                return false;
            }
            if let Expr::FuncLit { typ, .. } = e {
                ast::func_type_exprs(typ, &mut |t| Self::walk_operand(t, visit));
                return false;
            }
            true
        });
    }

    fn check_operand(
        &mut self,
        c: &mut Context<'a>,
        x: &'a Expr,
        usage: &'static str,
        decl: Option<&'a Spec>,
    ) -> bool {
        let params = match decl {
            Some(Spec::Type { type_params, .. }) => type_params.as_ref(),
            _ => None,
        };
        if let Some(list) = params {
            crate::getgo::check::type_parameter_names(c.file, list, c.errors);
        }
        // Immediate and deferred checks need the same lexical bindings.
        let inputs = || {
            params
                .into_iter()
                .flat_map(|list| list.list.iter().filter_map(|f| f.typ.as_ref()))
                .chain(std::iter::once(x))
        };
        let parameter = |e: &Expr| {
            let Expr::Ident(id) = e else { return false };
            params.is_some_and(|p| {
                p.list
                    .iter()
                    .flat_map(|f| &f.names)
                    .any(|n| n.name == id.name)
            })
        };
        for input in inputs() {
            Self::walk_operand(input, &mut |e| {
                if !parameter(e) {
                    self.bind(c, e, false);
                }
                true
            });
        }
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
        // Function bodies run after all package declarations have been checked.
        let mut checks = Checks {
            package_complete: true,
            // Later statements and nested closures use the same local
            // types. Keep their resolution errors for the entire body.
            invalid: std::mem::take(&mut self.invalid),
            ..Checks::default()
        };
        let mut delayed = Vec::new();
        let before = c.errors.len();
        let mut checker = Checker {
            e: c.e,
            pkg: c.pkg,
            file: c.file,
            dots: c.file.dot_imports(c.e),
            checks: &mut checks,
            names: &names,
            defining: None,
            locals: &self.locals,
            bindings: c.bindings.clone(),
            bounds: c.bounds.clone(),
            errors: c.errors,
            delayed: &mut delayed,
            iota: (usage == "constant").then_some(c.iota),
            in_argument: true,
            inherited: c.inherited,
        };
        if let Some(spec) = decl {
            checker.spec(spec);
        } else if usage == "use" {
            if matches!(x.unparen(), Expr::Call { .. }) {
                checker.initializer_usage(x, "statement");
            } else {
                checker.use_operand(x);
            }
        } else if usage == "type" {
            checker.type_argument(x);
        } else if usage == "constant" {
            checker.initializer(x);
        } else {
            checker.initializer_usage(x, usage);
        }
        let valid = c.errors.len() == before;
        for task in delayed {
            task.run(
                c.e,
                c.pkg,
                &mut checks.invalid,
                &mut checks.unused_args,
                c.errors,
                Some(&mut self.delayed),
            );
        }
        if let Some(spec) = decl
            && crate::getgo::check::cycles::check_local(
                c.pkg,
                c.file,
                &mut self.locals,
                spec,
                &checks,
                c.errors,
            )
        {
            checks.invalid.insert(std::ptr::from_ref(x));
        }
        for input in inputs() {
            Self::walk_operand(input, &mut |e| {
                if parameter(e) || checks.unused_args.contains(&std::ptr::from_ref(e)) {
                    return false;
                }
                if let Expr::Ident(n) = e
                    && let Some(local) = self.locals.iter_mut().rev().find(|l| l.id.name == n.name)
                {
                    local.used = true;
                }
                true
            });
        }
        self.invalid = checks.invalid;
        valid
            && !self.invalid.contains(&std::ptr::from_ref(x))
            && !self.invalid.contains(&std::ptr::from_ref(x.unparen()))
    }

    fn expression_statement(&mut self, c: &mut Context<'a>, x: &'a Expr, keyword: Option<&str>) {
        if !self.operand(c, x, "statement") {
            return;
        }
        let local = self.local(import_base(x)).is_some();
        if c.ty(x).is_type_operand() {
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
                if self
                    .local(import_base(fun))
                    .is_some_and(|l| l.type_spec.is_none())
                {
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
                ) || name.is_none() && !c.ty(fun).is_type_operand()
                {
                    return;
                }
            }
            _ => {}
        }
        if let Some(arg) = Self::value(c, x) {
            let site = c.ty(x);
            let text = arg.operand(&site);
            let msg = if let Some(keyword) = keyword {
                if matches!(x.unparen(),Expr::Call{fun,..} if c.ty(fun).is_type_operand()) {
                    format!("{keyword} requires function call, not conversion {text}")
                } else {
                    format!("{keyword} discards result of {text}")
                }
            } else {
                format!("{text} is not used")
            };
            c.error(x.pos(), msg);
        }
    }

    // Standalone expressions have no assignment target that could supply
    // missing type arguments for a generic function.
    fn standalone_expr(&mut self, c: &mut Context<'a>, x: &'a Expr) -> Option<Actual<'a>> {
        let mut arg = self.single_expr(c, x)?;
        if let Err((pos, msg)) = arg.instantiate_without_target(c.file) {
            c.error(pos, msg);
            return None;
        }
        Some(arg)
    }

    fn condition(&mut self, c: &mut Context<'a>, x: &'a Expr, kind: &str) {
        if let Some(v) = self.standalone_expr(c, x)
            && !v.ty.all_basic(|s| s == "bool")
        {
            c.error(
                x.pos(),
                format!("non-boolean condition in {kind} statement"),
            );
        }
    }

    // A closure sees the enclosing scope before a short declaration
    // introduces new variables. Check its body after the expression.
    fn process_delayed(&mut self, c: &mut Context<'a>, start: usize) {
        for task in self.delayed.split_off(start) {
            if let Check::Body(typ, body) = task.check {
                self.function(c, typ, body);
            } else {
                task.run(
                    c.e,
                    c.pkg,
                    &mut self.invalid,
                    &mut BTreeSet::new(),
                    c.errors,
                    None,
                );
            }
        }
    }

    fn stmt(&mut self, c: &mut Context<'a>, s: &'a Stmt, scope: Branches) {
        let delayed = self.delayed.len();
        let first = self.locals.len();
        // go/types.usage visits a block's variables before its child scopes.
        // Headers belong to implicit blocks, even when the body is empty.
        let parent = self.scope;
        let header = matches!(
            s,
            Stmt::If { .. } | Stmt::For { .. } | Stmt::Switch { .. } | Stmt::TypeSwitch { .. }
        );
        let clause = matches!(s, Stmt::Range { .. } | Stmt::CommClause { .. });
        if header || clause {
            self.next_scope += 1;
            self.scope = self.next_scope;
        }
        self.statement(c, s, scope);
        // A range or receive expression precedes its new bindings. A
        // condition, switch tag or case follows the header initializer.
        if clause {
            self.leave(first);
        }
        self.process_delayed(c, delayed);
        if header {
            self.leave(first);
        }
        self.scope = parent;
    }

    fn statement(&mut self, c: &mut Context<'a>, s: &'a Stmt, scope: Branches) {
        let start = self.locals.len();
        let nested = Branches {
            fallthrough: false,
            final_case: false,
            type_case: false,
            start,
            ..scope
        };
        let cycle = Branches {
            loops: true,
            breaks: true,
            ..nested
        };
        match s {
            Stmt::Labeled { stmt, .. } => self.stmt(c, stmt, scope),
            Stmt::Branch {
                tok, label: None, ..
            } => match tok {
                Token::Break if !scope.breaks => {
                    c.error(s.pos(), "break not in for, switch, or select statement");
                }
                Token::Continue if !scope.loops => {
                    c.error(s.pos(), "continue not in for statement");
                }
                Token::Fallthrough if scope.type_case => {
                    c.error(s.pos(), "cannot fallthrough in type switch");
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
            Stmt::Expr(x) => self.expression_statement(c, x, None),
            Stmt::Block(b) => self.list(c, &b.list, nested),
            Stmt::Decl(d) => {
                if let Decl::Gen { tok, specs, .. } = d.as_ref() {
                    if *tok == Token::Const {
                        self.constants(c, specs, scope.start);
                    } else {
                        for spec in specs {
                            match spec {
                                Spec::Value { .. } => self.variables(c, spec, scope.start),
                                Spec::Type { name, typ, .. } => {
                                    self.declare(
                                        c,
                                        scope.start,
                                        Local {
                                            kind: "type",
                                            id: name,
                                            typ: Some(typ),
                                            init: None,
                                            used: true,
                                            type_spec: Some(spec),
                                            constant: None,
                                        },
                                    );
                                    self.check_operand(c, typ, "type", Some(spec));
                                }
                                Spec::Import { .. } => {}
                            }
                        }
                    }
                }
            }
            Stmt::Assign {
                lhs,
                rhs,
                tok,
                tok_pos,
            } => self.assignment(c, lhs, rhs, *tok, *tok_pos, scope.start),
            Stmt::Return { ret, results } => self.returns(c, *ret, results),
            Stmt::IncDec { x, tok, .. } => {
                if let Some(v) = self.standalone_expr(c, x) {
                    if v.ty.all_basic(binary::number) {
                        // Go checks x++ as an arithmetic expression and then
                        // checks x again as the assignment target.
                        let one = Expr::BasicLit(ast::BasicLit {
                            value_pos: x.pos(),
                            value_end: x.pos() + 1,
                            kind: Token::Int,
                            value: "1".into(),
                        });
                        let op = if *tok == Token::Inc {
                            Token::Add
                        } else {
                            Token::Sub
                        };
                        if let Some(lhs) = self.standalone_expr(c, x)
                            && let Some(rhs) = Self::value(c, &one)
                            && c.binary_operands(lhs, op, rhs)
                        {
                            self.lhs(c, x);
                        }
                    } else {
                        let text = c.file.operand_text(x);
                        c.error(
                            x.pos(),
                            format!(
                                "invalid operation: {text}{} (non-numeric type {})",
                                tok.as_str(),
                                v.type_name()
                            ),
                        );
                    }
                }
            }
            Stmt::Send { chan, value, arrow } => {
                let channel = self.standalone_expr(c, chan);
                // go/types.genericExpr permits a bare function to use the
                // channel's element type. A partial instantiation is checked
                // first, even if the channel expression was invalid.
                let sent = if matches!(value.as_ref(), Expr::Ident(_) | Expr::Selector { .. }) {
                    self.single_expr(c, value)
                } else {
                    self.standalone_expr(c, value)
                };
                if let (Some(ch), Some(mut arg)) = (channel, sent) {
                    let site = c.ty(chan);
                    match ch.channel_element(&site, ast::SEND) {
                        Err(msg) => c.error(*arrow, format!("invalid operation: {msg}")),
                        Ok(ty) => {
                            match arg
                                .instantiate_for(c.file, Some(&ty), "send")
                                .and_then(|()| {
                                    assign::check_value(&site, &arg, &ty, || "send".into())
                                }) {
                                Ok(errors) => c.report(errors),
                                Err((pos, msg)) => c.error(pos, msg),
                            }
                        }
                    }
                }
            }
            Stmt::Defer { call, .. } => self.expression_statement(c, call, Some("defer")),
            Stmt::Go { call, .. } => self.expression_statement(c, call, Some("go")),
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
                    if let Stmt::Assign {
                        tok: Token::Define,
                        lhs,
                        ..
                    } = p.as_ref()
                    {
                        c.error(p.pos(), "cannot declare in post statement");
                        for x in lhs {
                            self.bind(c, x, true);
                        }
                    }
                }
                self.list(c, &body.list, cycle);
            }
            Stmt::Range { body, .. } => {
                self.range(c, s);
                self.list(c, &body.list, cycle);
            }
            Stmt::Switch { init, body, .. } | Stmt::TypeSwitch { init, body, .. } => {
                if let Some(i) = init {
                    self.stmt(c, i, nested);
                }
                self.switch(c, s, body, scope);
            }
            Stmt::CaseClause { body, .. } => self.list(c, body, scope),
            Stmt::Select { body, .. } => {
                Self::clauses(c, body);
                let case = Branches {
                    breaks: true,
                    ..nested
                };
                for clause in &body.list {
                    self.stmt(c, clause, case);
                }
            }
            Stmt::CommClause { comm, body, .. } => {
                if let Some(s) = comm {
                    if !Self::valid_comm(c, s) {
                        return;
                    }
                    self.stmt(c, s, nested);
                }
                // The receive variables and the case body share one scope.
                for stmt in body {
                    self.stmt(c, stmt, nested);
                }
            }
        }
    }
}
