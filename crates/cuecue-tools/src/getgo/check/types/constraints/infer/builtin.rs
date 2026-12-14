//! go/types.builtin checks the result count of a single multi-valued argument.
use super::{Actual, BTreeSet, Context, Diagnostic, Expr, Ty, arity, assign, token};

impl Context<'_> {
    pub(in super::super) fn builtin_argument_error(&self, x: &Expr) -> Option<String> {
        match self.checked_operand(x, "value") {
            Err(msg) => Some(msg),
            Ok(None) => None,
            Ok(Some(mut arg)) => arg
                .instantiate_builtin_operand(self)
                .err()
                .map(|(pos, msg)| self.diagnostic(pos, msg)),
        }
    }

    // True when the result type remains usable after diagnostics, as with
    // invalid appended elements or a shift checked after numeric conversion.
    pub(in super::super) fn builtin(&mut self, call: &Expr, usage: &str) -> bool {
        let Expr::Call {
            fun,
            args,
            rparen,
            ellipsis,
            ..
        } = call
        else {
            return false;
        };
        let imported = self.file.unsafe_builtin(fun);
        let Some(name) = imported.or_else(|| self.pkg.builtin(fun)) else {
            return false;
        };
        let spread = *ellipsis != token::NO_POS;
        if let [arg] = args.as_slice()
            && name != "Offsetof"
            && matches!(arg.unparen(), Expr::Binary { .. } | Expr::Unary { .. })
            && let Err(msg) =
                self.e
                    .is_constant(self.pkg, self.iota, self.inherited, self.file, arg)
        {
            self.errors.push(msg);
            return false;
        }
        let site = self.ty(call);
        let mut actual = Vec::new();
        let special = matches!(name, "new" | "Offsetof");
        if !special {
            let mut seen = BTreeSet::new();
            for x in args {
                let Some(mut values) = site.at(x).values(&mut seen) else {
                    return false;
                };
                if let [arg] = values.as_mut_slice()
                    && let Err((pos, msg)) = arg.instantiate_builtin_operand(self)
                {
                    self.error(pos, msg);
                    return false;
                }
                if values.is_empty() {
                    self.error(
                        x.pos(),
                        format!("{} (no value) used as value", self.file.operand_text(x)),
                    );
                    return false;
                }
                let tuple = values.len() > 1;
                actual.extend(values.into_iter().enumerate().map(|(i, arg)| Actual {
                    x,
                    mode: if tuple {
                        super::Mode::FunctionResult(i)
                    } else {
                        arg.mode
                    },
                    ..arg
                }));
            }
        }
        let found = if special { args.len() } else { actual.len() };
        let expected = match name {
            "print" | "println" | "recover" => 0,
            "copy" | "delete" | "complex" | "Add" | "Slice" | "String" => 2,
            _ => 1,
        };
        let variadic = matches!(name, "append" | "print" | "println" | "min" | "max");
        if found < expected || (found > expected && !variadic) {
            let reason = if found < expected {
                "not enough"
            } else {
                "too many"
            };
            let text = site.call_text();
            self.error(
                *rparen,
                format!("invalid operation: {reason} arguments for {text} (expected {expected}, found {found})"),
            );
            return false;
        }
        if name == "Offsetof" {
            return self.offset(&args[0]) && self.check_layout(call);
        }
        if imported.is_some() {
            let result = site.unsafe_call(name, &actual);
            let version = match name {
                "Add" | "Slice" => 17,
                "String" | "StringData" | "SliceData" => 20,
                _ => 0,
            };
            if self.file.go_minor(self.pkg).is_some_and(|v| v < version) {
                self.error(
                    fun.pos(),
                    format!("unsafe.{name} requires go1.{version} or later"),
                );
            }
            match result {
                Err((pos, msg)) => {
                    self.error(pos, msg);
                    return false;
                }
                Ok(errors) => self.report(errors),
            }
            return name != "Sizeof" || self.check_layout(call);
        }
        if super::numeric_builtin(name) {
            let result = site.numeric_call(name, &actual);
            if matches!(name, "min" | "max") && self.file.go_minor(self.pkg).is_some_and(|v| v < 21)
            {
                self.error(
                    fun.pos(),
                    format!("built-in {name} requires go1.21 or later"),
                );
            }
            let valid = result.is_ok();
            let (Ok(errors) | Err(errors)) = result;
            for (pos, msg) in errors {
                self.error(pos, msg);
            }
            return valid;
        }
        if name == "new" {
            self.new_value(call);
            return false;
        }
        if name == "recover" {
            return false;
        }
        if matches!(
            name,
            "clear" | "close" | "delete" | "panic" | "print" | "println"
        ) {
            let (pos, msg) = match site.statement(name, &actual) {
                Err(err) => err,
                Ok(errors) => {
                    self.report(errors);
                    (
                        call.pos(),
                        format!("{} (no value) used as {usage}", site.call_text()),
                    )
                }
            };
            if name == "clear" && self.file.go_minor(self.pkg).is_some_and(|v| v < 21) {
                self.error(fun.pos(), "clear requires go1.21 or later");
            }
            self.error(pos, msg);
            return false;
        }
        let dst = &actual[0];
        if matches!(name, "len" | "cap") {
            if !dst.ty.has_length(name) {
                let operand = dst.operand(&site);
                self.error(
                    dst.x.pos(),
                    format!("invalid argument: {operand} for built-in {name}"),
                );
            }
            return false;
        }
        match site.slice_call(name, &actual, spread) {
            Ok(diagnostics) => {
                for (pos, msg) in diagnostics {
                    self.error(pos, msg);
                }
                true
            }
            Err((pos, msg)) => {
                self.error(pos, msg);
                false
            }
        }
    }
}

impl<'a> Ty<'a> {
    pub(super) fn call_text(&self) -> String {
        self.file.operand_text(self.x)
    }

    // Package initializers require a value. Diagnose invalid operands
    // before reporting that a valid statement produces no value.
    fn statement(&self, name: &str, args: &[Actual<'a>]) -> Result<Vec<Diagnostic>, Diagnostic> {
        let mut errors = Vec::new();
        if matches!(name, "panic" | "print" | "println") {
            for arg in args {
                if arg.untyped == Some("nil") {
                    if name != "panic" {
                        return Err((
                            arg.x.pos(),
                            format!("use of untyped nil in argument to built-in {name}"),
                        ));
                    }
                } else {
                    errors.extend(assign::check(self, arg, &arg.ty)?);
                }
            }
            return Ok(errors);
        }
        let arg = &args[0];
        let base = arg.ty.underlying();
        let error = match (name, base.x) {
            ("clear", Expr::MapType { .. } | Expr::ArrayType { len: None, .. }) => {
                return Ok(errors);
            }
            ("clear", _) => format!(
                "invalid argument: cannot clear {}: argument must be (or constrained by) map or slice",
                arg.operand(self)
            ),
            ("close", Expr::ChanType { dir, .. }) if *dir == crate::go::ast::RECV => format!(
                "invalid operation: cannot close receive-only channel {}",
                arg.operand(self)
            ),
            ("close", Expr::ChanType { .. }) => return Ok(errors),
            ("close", _) => format!(
                "invalid operation: cannot close non-channel {}",
                arg.operand(self)
            ),
            ("delete", Expr::MapType { key, .. }) => {
                return assign::check(self, &args[1], &base.at(key));
            }
            ("delete", _) => format!("invalid argument: {} is not a map", arg.operand(self)),
            _ => unreachable!("statement builtin"),
        };
        Err((arg.x.pos(), error))
    }

    fn has_length(&self, name: &str) -> bool {
        let u = self.underlying();
        match u.x {
            Expr::ArrayType { .. } | Expr::ChanType { .. } => true,
            Expr::Star { x, .. } => {
                matches!(u.at(x).underlying().x, Expr::ArrayType { len: Some(_), .. })
            }
            Expr::MapType { .. } => name == "len",
            Expr::Ident(n) => name == "len" && n.name == "string",
            _ => false,
        }
    }

    fn slice_call(
        &self,
        name: &str,
        args: &[Actual<'a>],
        spread: bool,
    ) -> Result<Vec<Diagnostic>, Diagnostic> {
        let dst = &args[0];
        let elem = dst.slice_element(self, name)?;
        if name == "copy" {
            let src = &args[1];
            let other = if src.is_string() {
                if elem.key() == "uint8" {
                    return Ok(Vec::new());
                }
                "byte".to_owned()
            } else {
                let other = src.slice_element(self, name)?;
                if elem.key() == other.key() {
                    return Ok(Vec::new());
                }
                other.text()
            };
            return Err((
                dst.x.pos(),
                format!(
                    "invalid copy: arguments {} and {} have different element types {} and {other}",
                    dst.operand(self),
                    src.operand(self),
                    elem.text()
                ),
            ));
        }
        if spread {
            if let Err(e) = arity::check(self, &[dst.ty.clone(), elem.clone().variadic()], args) {
                return Ok(vec![e]);
            }
            if elem.key() == "uint8" && args[1].is_string() {
                return Ok(Vec::new());
            }
            return Ok(assign::check(self, &args[1], &elem.slice()).unwrap_or_else(|e| vec![e]));
        }
        Ok(args[1..]
            .iter()
            .flat_map(|arg| assign::check(self, arg, &elem).unwrap_or_else(|e| vec![e]))
            .collect())
    }
}

impl<'a> Actual<'a> {
    // Go checks builtins with exprList, which supplies no target signature
    // for a generic function. Only explicit type arguments and their
    // constraints can determine missing type arguments here.
    pub(super) fn instantiate_builtin_operand(
        &mut self,
        ctx: &Context<'_>,
    ) -> Result<(), Diagnostic> {
        let Some(params) = self.ty.signature.and_then(|sig| sig.type_params.as_ref()) else {
            return Ok(());
        };
        if self.ty.args.len() >= params.num_fields() {
            return Ok(());
        }
        let x = self.x.unparen();
        if self.ty.args.is_empty() {
            return Err((
                x.pos(),
                format!(
                    "cannot use generic function {} without instantiation",
                    ctx.file.expression(x)
                ),
            ));
        }
        let mut state = super::Inference::default();
        state.register(&mut self.ty, params, 0);
        state
            .constrain(&[(&self.ty, params)])
            .and_then(|()| state.finish(&mut self.ty, params))
            .map_err(|msg| (x.pos(), msg))?;
        self.ty
            .verify_inferred(params, super::application(x).1, x.pos())
    }

    fn is_string(&self) -> bool {
        matches!(self.ty.underlying().x, Expr::Ident(n) if n.name == "string")
    }

    fn slice_element(&self, site: &Ty<'_>, name: &str) -> Result<Ty<'a>, Diagnostic> {
        let u = self.ty.underlying();
        if let Expr::ArrayType { len: None, elt, .. } = u.x {
            return Ok(u.at(elt));
        }
        let have = if self.untyped == Some("nil") {
            "untyped nil".into()
        } else {
            self.operand(site)
        };
        Err((
            self.x.pos(),
            format!("invalid {name}: argument must be a slice; have {have}"),
        ))
    }

    pub(super) fn operand(&self, site: &Ty<'_>) -> String {
        if self.untyped == Some("nil") {
            return "nil".into();
        }
        let s = self.source(site);
        if let Some((text, _)) = site
            .e
            .argument_constant(site.pkg, site.iota, site.file, self.x, None)
        {
            return assign::constant(&s, &text, self.untyped, &self.ty);
        }
        format!("{s} ({})", self.description())
    }
}
