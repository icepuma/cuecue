//! go/types.builtin checks the result count of a single multi-valued argument.
use super::{Actual, BTreeSet, Context, Diagnostic, Expr, Ty, arity, assign, token};

// A failed check may have no new diagnostic. go/types omits messages
// that would repeat an invalid operand or print an invalid type.
pub(super) type BuiltinResult<T> = Result<T, Option<Diagnostic>>;

impl Actual<'_> {
    // go/types.ident leaves a variable or constant operand invalid
    // when its declared type is invalid. A call or index still has
    // a value mode even if its result type is unresolved.
    pub(super) fn invalid_identifier(&self) -> bool {
        matches!(self.x.unparen(), Expr::Ident(_))
            && self.ty.invalid_underlying()
            && self.ty.invalid_type()
    }
}

impl Ty<'_> {
    pub(super) fn invalid_description(&self) -> bool {
        self.invalid_underlying() || self.invalid_type()
    }
}

impl Context<'_> {
    pub(in super::super) fn builtin_argument_error(&self, x: &Expr) -> Option<String> {
        self.standalone_operand(x, "value").err()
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
            && let Err(err) = self.e.is_constant(&self.ty(arg), self.inherited, arg)
            && !err.unknown
        {
            self.errors.extend(err.diagnostic);
            return false;
        }
        let site = self.ty(call);
        let special = matches!(name, "new" | "Offsetof");
        let actual = if special {
            Vec::new()
        } else {
            match site.builtin_operands(args, &mut BTreeSet::new()) {
                Ok(actual) => actual,
                Err(error) => return self.report_builtin(Err(error)),
            }
        };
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
            return self.report_builtin(result) && (name != "Sizeof" || self.check_layout(call));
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
            return self.new_value(call, &args[0]);
        }
        if name == "recover" {
            return true;
        }
        if matches!(
            name,
            "clear" | "close" | "delete" | "panic" | "print" | "println"
        ) {
            if name == "clear" && self.file.go_minor(self.pkg).is_some_and(|v| v < 21) {
                self.error(fun.pos(), "clear requires go1.21 or later");
            }
            let (pos, msg) = match site.statement(name, &actual) {
                Err(Some(err)) => err,
                Err(None) => return false,
                Ok(errors) => {
                    self.report(errors);
                    if usage == "statement" {
                        return true;
                    }
                    (
                        call.pos(),
                        format!("{} (no value) used as {usage}", site.call_text()),
                    )
                }
            };
            self.error(pos, msg);
            return false;
        }
        let dst = &actual[0];
        if matches!(name, "len" | "cap") {
            if !dst.ty.has_length(name) {
                if dst.ty.invalid_description() {
                    return false;
                }
                let operand = dst.operand(&site);
                self.error(
                    dst.x.pos(),
                    format!("invalid argument: {operand} for built-in {name}"),
                );
                return false;
            }
            return true;
        }
        let result = site.slice_call(name, &actual, spread);
        self.report_builtin(result)
    }

    fn report_builtin(&mut self, result: BuiltinResult<Vec<Diagnostic>>) -> bool {
        match result {
            Ok(errors) => {
                self.report(errors);
                true
            }
            Err(error) => {
                if let Some((pos, msg)) = error {
                    self.error(pos, msg);
                }
                false
            }
        }
    }
}

impl<'a> Ty<'a> {
    // go/types checks all ordinary operands before copying the first
    // operand into the result. A sole call may supply several operands.
    fn builtin_operands(
        &self,
        args: &'a [Expr],
        seen: &mut BTreeSet<*const Expr>,
    ) -> BuiltinResult<Vec<Actual<'a>>> {
        let mut actual = Vec::new();
        for x in args {
            let mut values = self.at(x).values(seen).ok_or(None)?;
            if let [arg] = values.as_mut_slice() {
                arg.instantiate_without_target(self.file)?;
            }
            if values.is_empty() {
                return Err(Some((
                    x.pos(),
                    format!("{} (no value) used as value", self.file.operand_text(x)),
                )));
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
        if actual.iter().any(Actual::invalid_identifier) {
            return Err(None);
        }
        Ok(actual)
    }

    // The argument count diagnostic of an enclosing call uses the type
    // left in go/types' operand, even for an invalid or void builtin call.
    pub(super) fn builtin_operand_type(
        &self,
        name: &str,
        args: &'a [Expr],
        seen: &mut BTreeSet<*const Expr>,
    ) -> Option<String> {
        let actual = self.builtin_operands(args, seen).ok()?;
        let first = actual.first()?;
        if let Some(ty) = self.numeric_operand_type(name, &actual) {
            return Some(ty);
        }
        let assigned = match (name, actual.as_slice()) {
            ("delete", [map, key]) => map.delete_key(self).ok().map(|ty| (key, ty)),
            ("panic", [arg]) => Some((arg, arg.ty.clone())),
            _ => None,
        };
        let Some((arg, target)) = assigned else {
            return Some(arity::summary(std::slice::from_ref(first)));
        };
        // Assignment to an interface converts an untyped constant to
        // its default type before checking the method set.
        let target = if target.bound().is_none() && target.underlying().interface() {
            &arg.ty
        } else {
            &target
        };
        if arg.untyped.is_some_and(|kind| kind != "nil")
            && arg.conversion_error(self, target).is_none()
        {
            return Some(target.text());
        }
        Some(arity::summary(std::slice::from_ref(arg)))
    }

    pub(super) fn call_text(&self) -> String {
        self.file.operand_text(self.x)
    }

    // Package initializers require a value. Diagnose invalid operands
    // before reporting that a valid statement produces no value.
    fn statement(&self, name: &str, args: &[Actual<'a>]) -> BuiltinResult<Vec<Diagnostic>> {
        let mut errors = Vec::new();
        if matches!(name, "panic" | "print" | "println") {
            for arg in args {
                if arg.untyped == Some("nil") {
                    if name != "panic" {
                        return Err(Some((
                            arg.x.pos(),
                            format!("use of untyped nil in argument to built-in {name}"),
                        )));
                    }
                } else {
                    errors.extend(assign::check_value(self, arg, &arg.ty, || match name {
                        "panic" => "argument to panic".into(),
                        _ => format!("argument to built-in {name}"),
                    })?);
                }
            }
            return Ok(errors);
        }
        let arg = &args[0];
        if name == "delete" {
            let key = arg.delete_key(self)?;
            let value = &args[1];
            if value.ty.invalid_description() && assign::failure(&value.ty, &key).is_some() {
                return Err(None);
            }
            return Ok(assign::check_value(self, value, &key, || {
                "argument to delete".into()
            })?);
        }
        for base in arg.ty.underlying_types() {
            let error = match (name, base.x) {
                ("clear", Expr::MapType { .. } | Expr::ArrayType { len: None, .. }) => continue,
                ("clear", _) => format!(
                    "invalid argument: cannot clear {}: argument must be (or constrained by) map or slice",
                    arg.operand(self)
                ),
                ("close", Expr::ChanType { dir, .. }) if *dir == crate::go::ast::RECV => format!(
                    "invalid operation: cannot close receive-only channel {}",
                    arg.operand(self)
                ),
                ("close", Expr::ChanType { .. }) => continue,
                ("close", _) => format!(
                    "invalid operation: cannot close non-channel {}",
                    arg.operand(self)
                ),
                _ => unreachable!("statement builtin"),
            };
            return Err((!arg.ty.invalid_description()).then_some((arg.x.pos(), error)));
        }
        Ok(errors)
    }

    fn has_length(&self, name: &str) -> bool {
        self.underlying_types().all(|u| match u.x {
            Expr::ArrayType { .. } | Expr::ChanType { .. } => true,
            Expr::Star { x, .. } => {
                matches!(u.at(x).underlying().x, Expr::ArrayType { len: Some(_), .. })
            }
            Expr::MapType { .. } => name == "len",
            Expr::Ident(n) => name == "len" && n.name == "string" && u.bound().is_none(),
            _ => false,
        })
    }

    fn slice_call(
        &self,
        name: &str,
        args: &[Actual<'a>],
        spread: bool,
    ) -> BuiltinResult<Vec<Diagnostic>> {
        let dst = &args[0];
        let elem = dst.slice_element(self, name)?;
        // Go checks the byte/string form on the expanded tuple before
        // it applies ordinary variadic argument rules.
        if (name == "copy" || spread)
            && args.len() == 2
            && elem.key() == "uint8"
            && args[1].byte_source(spread)
        {
            return Ok(Vec::new());
        }
        if name == "copy" {
            let src = &args[1];
            let other = if src.ty.all_basic(|k| k == "string") {
                "byte".to_owned()
            } else {
                let other = src.slice_element(self, name)?;
                if elem.key() == other.key() {
                    return Ok(Vec::new());
                }
                if other.invalid_type() {
                    return Err(None);
                }
                other.text()
            };
            if dst.ty.invalid_description() || src.ty.invalid_description() || elem.invalid_type() {
                return Err(None);
            }
            return Err(Some((
                dst.x.pos(),
                format!(
                    "invalid copy: arguments {} and {} have different element types {} and {other}",
                    dst.operand(self),
                    src.operand(self),
                    elem.text()
                ),
            )));
        }
        if spread {
            if let Err(e) = arity::check(self, &[dst.ty.clone(), elem.clone().variadic()], args) {
                return Ok(vec![e]);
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
    fn delete_key(&self, site: &Ty<'_>) -> BuiltinResult<Ty<'a>> {
        let mut key_type: Option<Ty<'a>> = None;
        for base in self.ty.underlying_types() {
            let message = if let Expr::MapType { key, .. } = base.x {
                let key = base.at(key);
                if key_type.as_ref().is_none_or(|k| k.key() == key.key()) {
                    key_type = Some(key);
                    continue;
                }
                format!(
                    "maps of {} must have identical key types",
                    self.operand(site)
                )
            } else {
                format!("{} is not a map", self.operand(site))
            };
            return Err((!self.ty.invalid_description())
                .then(|| (self.x.pos(), format!("invalid argument: {message}"))));
        }
        key_type.ok_or(None)
    }

    fn byte_source(&self, spread: bool) -> bool {
        let mut has_string = false;
        for u in self.ty.underlying_types() {
            match u.x {
                Expr::Ident(n) if n.name == "string" && u.bound().is_none() => has_string = true,
                Expr::ArrayType { len: None, elt, .. } if u.at(elt).key() == "uint8" => {}
                _ => return false,
            }
        }
        !spread || has_string
    }

    fn slice_element(&self, site: &Ty<'_>, name: &str) -> BuiltinResult<Ty<'a>> {
        let mut element: Option<Ty<'a>> = None;
        let error = |msg: String| {
            (!self.ty.invalid_description())
                .then(|| (self.x.pos(), format!("invalid {name}: {msg}")))
        };
        for u in self.ty.underlying_types() {
            let Expr::ArrayType { len: None, elt, .. } = u.x else {
                let have = if self.untyped == Some("nil") {
                    "untyped nil".into()
                } else {
                    self.operand(site)
                };
                return Err(error(format!("argument must be a slice; have {have}")));
            };
            let next = u.at(elt);
            if let Some(first) = &element {
                if first.key() != next.key() {
                    return Err(error(format!(
                        "mismatched slice element types {} and {} in {}",
                        first.text(),
                        next.text(),
                        self.operand(site)
                    )));
                }
            } else {
                element = Some(next);
            }
        }
        Ok(element.expect("underlying types always includes at least one type"))
    }

    pub(super) fn operand(&self, site: &Ty<'_>) -> String {
        if self.untyped == Some("nil") {
            return "nil".into();
        }
        let s = self.source(site);
        if let Some((text, _)) = site.e.argument_constant(site, self.x, None) {
            return assign::constant(&s, &text, self.untyped, &self.ty);
        }
        format!("{s} ({})", self.description())
    }
}
