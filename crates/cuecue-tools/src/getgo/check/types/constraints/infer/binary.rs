//! go/types/expr.go matches untyped operands before applying operator rules.
use super::{Actual, BTreeSet, Context, Diagnostic, Expr, Token, Ty, assign, values};
use crate::getgo::render::numeric;

pub(super) fn number(kind: &str) -> bool {
    numeric(kind) || matches!(kind, "complex64" | "complex128")
}

fn integer(kind: &str) -> bool {
    numeric(kind) && !matches!(kind, "float32" | "float64")
}

impl Context<'_> {
    pub(in super::super) fn binary(&mut self, expr: &Expr) -> bool {
        let Expr::Binary { x, op, y, .. } = expr else {
            return false;
        };
        let operands = (
            self.standalone_operand(x, "value"),
            self.standalone_operand(y, "value"),
        );
        let (a, b) = match operands {
            (Ok(Some(a)), Ok(Some(b))) => (a, b),
            (x, y) => {
                let errors = [x.err(), y.err()];
                self.errors.extend(errors.into_iter().flatten());
                return false;
            }
        };
        self.binary_operands(a, *op, b)
    }

    pub(super) fn binary_operands<'a>(
        &mut self,
        mut a: Actual<'a>,
        token: Token,
        mut b: Actual<'a>,
    ) -> bool {
        let site = self.ty(a.x);
        let op = match token {
            Token::AddAssign => Token::Add,
            Token::SubAssign => Token::Sub,
            Token::MulAssign => Token::Mul,
            Token::QuoAssign => Token::Quo,
            Token::RemAssign => Token::Rem,
            Token::AndAssign => Token::And,
            Token::OrAssign => Token::Or,
            Token::XorAssign => Token::Xor,
            Token::ShlAssign => Token::Shl,
            Token::ShrAssign => Token::Shr,
            Token::AndNotAssign => Token::AndNot,
            op => op,
        };
        if a.ty.invalid_type() || b.ty.invalid_type() {
            return false;
        }
        let mut errors = Vec::new();
        let result = if matches!(op, Token::Shl | Token::Shr) {
            site.shift(&a, &b, &mut errors)
        } else if let Some(error) = site.match_operands(&mut a, &mut b, &mut errors) {
            Err(Some(error))
        } else {
            site.binary_operation(&a, op, token, &b, &mut errors)
        };
        self.report(errors);
        if let Err(Some((pos, msg))) = &result {
            self.error(*pos, msg);
        }
        result.is_ok()
    }
}

impl Ty<'_> {
    // Go's allBasic checks each term separately. For example, int|string
    // permits addition but cannot take an untyped numeric operand.
    pub(super) fn all_basic(&self, test: impl Fn(&str) -> bool) -> bool {
        self.underlying_types().all(|u| {
            u.signature.is_none()
                && matches!(u.x, Expr::Ident(n) if u.bound().is_none() && test(&n.name))
        })
    }

    pub(super) fn all_integer(&self) -> bool {
        self.all_basic(integer)
    }

    fn match_operands<'a>(
        &self,
        a: &mut Actual<'a>,
        b: &mut Actual<'a>,
        errors: &mut Vec<Diagnostic>,
    ) -> Option<Diagnostic> {
        let (val, other) = match (a.untyped, b.untyped) {
            (None, None) => return None,
            (Some(x), Some(y)) => {
                if let (Some(i), Some(j)) = (values::rank(x), values::rank(y)) {
                    if i < j {
                        a.ty = b.ty.clone();
                        a.untyped = Some(y);
                    } else {
                        b.ty = a.ty.clone();
                        b.untyped = Some(x);
                    }
                }
                return None;
            }
            (Some(_), None) => (a, b),
            (None, Some(_)) => (b, a),
        };
        let kind = val.untyped?;
        if kind == "nil" {
            return None;
        }
        let is_number = values::rank(kind).is_some();
        if is_number != other.ty.all_basic(number) {
            return None;
        }
        if other.ty.underlying().interface() {
            val.untyped = None;
        } else if is_number || other.ty.all_basic(|k| k == kind) {
            if let Some(error) = val.conversion_error(self, &other.ty) {
                return Some(error);
            }
            errors.extend(self.update_expr_type(val.x, &other.ty));
            val.ty = other.ty.clone();
            val.untyped = None;
        }
        None
    }

    fn binary_operation(
        &self,
        a: &Actual<'_>,
        op: Token,
        token: Token,
        b: &Actual<'_>,
        errors: &mut Vec<Diagnostic>,
    ) -> Result<(), Option<Diagnostic>> {
        let compare = matches!(
            op,
            Token::Eql | Token::Neq | Token::Lss | Token::Leq | Token::Gtr | Token::Geq
        );
        let same = a.untyped == b.untyped && a.ty.key() == b.ty.key();
        let op_text = op.as_str();
        let error = |arg: &Actual<'_>, cause: String| {
            let text = format!(
                "{} {} {}",
                self.file.operand_text(a.x),
                token.as_str(),
                self.file.operand_text(b.x)
            );
            Some((arg.x.pos(), format!("invalid operation: {text} ({cause})")))
        };
        if !(same || compare && (a.assignable_for_comparison(b) || b.assignable_for_comparison(a)))
        {
            return Err(error(
                if compare { b } else { a },
                format!("mismatched types {} and {}", a.type_name(), b.type_name()),
            ));
        }
        if compare {
            if matches!(op, Token::Eql | Token::Neq) {
                if a.untyped == Some("nil") && b.untyped == Some("nil") {
                    return Err(error(
                        b,
                        format!("operator {op_text} not defined on untyped nil"),
                    ));
                }
                if a.untyped != Some("nil") && b.untyped != Some("nil") {
                    for arg in [a, b] {
                        if let Some(reason) = arg.ty.incomparable_cause() {
                            return Err(error(arg, reason));
                        }
                    }
                }
            } else {
                for arg in [a, b] {
                    if let Some(reason) = arg.ordering_error(op_text) {
                        return Err(error(arg, reason));
                    }
                }
            }
            // go/types.comparison materializes both operands when either
            // side is nonconstant, including a constant on the other side.
            if a.untyped.and_then(values::rank).is_some()
                && [a, b]
                    .iter()
                    .any(|v| matches!(self.e.is_constant(self, None, v.x), Ok(false)))
            {
                for v in [a, b] {
                    errors.extend(self.finalize_promoted_type(v.x, &v.ty, v.untyped));
                }
            }
            return Ok(());
        }
        let valid = a.ty.all_basic(|kind| match op {
            Token::Add => number(kind) || kind == "string",
            Token::Sub | Token::Mul | Token::Quo => number(kind),
            Token::Land | Token::Lor => kind == "bool",
            _ => integer(kind),
        });
        if !valid {
            // A mismatched pair can still name both declared types. An
            // operand description also needs the underlying type.
            if a.ty.invalid_underlying() {
                return Err(None);
            }
            return Err(Some((
                a.x.pos(),
                format!(
                    "invalid operation: operator {op_text} not defined on {}",
                    a.operand(self)
                ),
            )));
        }
        if matches!(op, Token::Quo | Token::Rem)
            && a.ty.all_integer()
            && self.e.zero_constant(self, b.x)
        {
            return Err(Some((
                b.x.pos(),
                "invalid operation: division by zero".into(),
            )));
        }
        Ok(())
    }

    fn shift(
        &self,
        a: &Actual<'_>,
        b: &Actual<'_>,
        errors: &mut Vec<Diagnostic>,
    ) -> Result<(), Option<Diagnostic>> {
        if a.ty.invalid_underlying() {
            return Err(None);
        }
        if !(a.ty.all_integer() || a.untyped.is_some() && self.e.integer_constant(self, a.x)) {
            return Err(Some((
                a.x.pos(),
                format!(
                    "invalid operation: shifted operand {} must be integer",
                    a.operand(self)
                ),
            )));
        }
        if b.ty.invalid_underlying() {
            return Err(None);
        }
        // A constant count only has to fit uint for a non-constant shift.
        // Constant evaluation also enforces Go's precision limit.
        let negative = self.e.negative_shift_count(self, b.x);
        if negative == Some(true) {
            return Err(Some((
                b.x.pos(),
                format!(
                    "invalid operation: negative shift count {}",
                    b.operand(self)
                ),
            )));
        }
        if b.untyped.is_some() {
            if negative.is_none() && !b.ty.all_integer() {
                let uint = self.at(values::basic("uint").expect("predeclared uint"));
                errors.extend(self.update_expr_type(b.x, &uint));
            }
            return b
                .implicit_error(self, "uint")
                .map_or(Ok(()), |err| Err(Some(err)));
        }
        if negative.is_none() && !b.ty.all_integer() {
            return Err(Some((
                b.x.pos(),
                format!(
                    "invalid operation: shift count {} must be integer",
                    b.operand(self)
                ),
            )));
        }
        Ok(())
    }

    // go/types.updateExprType finalizes the operands of untyped runtime
    // arithmetic. A folded subexpression is converted as a whole; the
    // right operand of a shift already has its own type.
    pub(super) fn update_expr_type(&self, x: &Expr, target: &Ty<'_>) -> Vec<Diagnostic> {
        if !matches!(self.e.is_constant(self, None, x), Ok(false)) {
            return Vec::new();
        }
        self.finalize_expr_type(x, target)
    }

    // Conversions to nonconstant types also finalize a constant root.
    // Go checks each enclosing pair of parentheses after its operand.
    pub(super) fn finalize_expr_type(&self, x: &Expr, target: &Ty<'_>) -> Vec<Diagnostic> {
        self.finalize_promoted_type(x, target, None)
    }

    pub(super) fn finalize_promoted_type(
        &self,
        x: &Expr,
        target: &Ty<'_>,
        promoted: Option<&'static str>,
    ) -> Vec<Diagnostic> {
        let mut errors = Vec::new();
        // matchTypes propagates the common untyped kind through runtime
        // arithmetic before updateExprType converts each operand.
        let promoted = promoted.or_else(|| self.at(x).untyped_kind());
        let mut pending = vec![(x, false, false)];
        while let Some((expr, lhs, finalize)) = pending.pop() {
            if finalize {
                if lhs && !target.all_integer() {
                    errors.push((
                        expr.pos(),
                        format!(
                            "invalid operation: shifted operand {} (type {}) must be integer",
                            self.file.operand_text(expr),
                            target.text()
                        ),
                    ));
                } else if let Some(mut arg) = self.at(expr).single(&mut BTreeSet::new()) {
                    arg.x = expr;
                    if arg.untyped.and_then(values::rank).is_some()
                        && promoted.and_then(values::rank).is_some()
                    {
                        arg.untyped = promoted;
                    }
                    if let Some(err) = arg.conversion_error(self, target) {
                        errors.push(err);
                    }
                }
                continue;
            }
            if let Expr::Paren { x, .. } = expr {
                pending.push((expr, lhs, true));
                pending.push((x, false, false));
                continue;
            }
            if matches!(self.e.is_constant(self, None, expr), Ok(true)) {
                pending.push((expr, lhs, true));
                continue;
            }
            if lhs {
                pending.push((expr, true, true));
            }
            match expr {
                Expr::Binary {
                    x,
                    op: Token::Shl | Token::Shr,
                    ..
                } => pending.push((x, true, false)),
                Expr::Binary {
                    op: Token::Eql | Token::Neq | Token::Lss | Token::Leq | Token::Gtr | Token::Geq,
                    ..
                } => {}
                Expr::Binary { x, y, .. } => {
                    pending.push((y, false, false));
                    pending.push((x, false, false));
                }
                Expr::Unary { x, .. } => pending.push((x, false, false)),
                _ => {}
            }
        }
        errors
    }

    pub(super) fn composite_kind(&self) -> Option<&'static str> {
        match self.x {
            _ if self.signature.is_some() => Some("func"),
            Expr::ArrayType { len: None, .. } => Some("slice"),
            Expr::ArrayType { .. } => Some("array"),
            Expr::StructType { .. } => Some("struct"),
            Expr::Star { .. } => Some("pointer"),
            Expr::MapType { .. } => Some("map"),
            Expr::FuncType(_) => Some("func"),
            Expr::ChanType { .. } => Some("chan"),
            _ if self.interface() => Some("interface"),
            _ => None,
        }
    }

    pub(super) fn incomparable_cause(&self) -> Option<String> {
        if self.comparable(false, &mut BTreeSet::new()) {
            return None;
        }
        if let Some(bound) = self.bound() {
            return Some(if bound.set().terms.as_ref().is_some_and(Vec::is_empty) {
                "empty type set".into()
            } else {
                "incomparable types in type set".into()
            });
        }
        let u = self.underlying();
        if let Some(kind @ ("func" | "map" | "slice")) = u.composite_kind() {
            return Some(format!("{kind} can only be compared to nil"));
        }
        if let Expr::StructType { fields, .. } = u.x {
            for field in &fields.list {
                let ty = u.at(field.typ.as_ref()?);
                if !ty.comparable(false, &mut BTreeSet::new()) {
                    return Some(format!(
                        "struct containing {} cannot be compared",
                        ty.text()
                    ));
                }
            }
        }
        Some(format!("{} cannot be compared", self.text()))
    }
}

impl Actual<'_> {
    fn assignable_for_comparison(&self, other: &Self) -> bool {
        if self.untyped == Some("nil") {
            return other.ty.underlying_types().all(|u| assign::nilable(&u));
        }
        other.untyped != Some("nil") && assign::failure(&self.ty, &other.ty).is_none()
    }

    fn ordering_error(&self, op: &str) -> Option<String> {
        if self.ty.all_basic(|k| numeric(k) || k == "string") {
            return None;
        }
        if self.ty.bound().is_some() {
            return Some(format!(
                "type parameter {} cannot use operator {op}",
                self.type_name()
            ));
        }
        let what = self
            .ty
            .underlying()
            .composite_kind()
            .map_or_else(|| self.type_name(), str::to_owned);
        Some(format!("operator {op} not defined on {what}"))
    }
}
