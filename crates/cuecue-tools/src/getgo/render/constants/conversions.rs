//! Type identity and representability checks shared by Go constant operations.
use super::super::numeric;
use super::{Constant, ConstantType, Expr, IBig, Scope, Writer, constant_description};

impl<'a> ConstantType<'a> {
    // Use the checker's identity for aliases, scoped declarations and type arguments.
    pub(super) fn identity(self, writer: &Writer<'a>) -> String {
        match self {
            Self::Builtin(name) => name.to_owned(),
            Self::Declared(s, x) | Self::Local(s, x, _) => writer.checked_type(s, x).key(),
        }
    }
}

impl Constant {
    pub(super) fn description(&self, typ: Option<ConstantType<'_>>, source: &str) -> String {
        let (kind, text) = self.diagnostic();
        constant_description(typ, kind, &text, source)
    }

    // go/constant stores runes as integers. Their type distinguishes
    // them in diagnostics, including through references and arithmetic.
    pub(super) fn operand_diagnostic(
        &self,
        typ: Option<ConstantType<'_>>,
        untyped: impl FnOnce() -> Option<&'static str>,
    ) -> (&'static str, String) {
        let (kind, text) = self.diagnostic();
        if typ.is_none() && kind == "int" && untyped() == Some("rune") {
            ("rune", text)
        } else {
            (kind, text)
        }
    }

    pub(super) fn diagnostic(&self) -> (&'static str, String) {
        match self {
            Self::Num(n) => (if n.float { "float" } else { "int" }, n.diagnostic()),
            Self::Complex(re, im) => (
                "complex",
                format!("({} + {}i)", re.diagnostic(), im.diagnostic()),
            ),
            Self::Bool(b) => ("bool", b.to_string()),
            Self::Str(b) => ("string", Self::string_diagnostic(b)),
        }
    }

    pub(super) fn is_zero(&self) -> bool {
        match self {
            Self::Num(n) => n.n == IBig::ZERO,
            Self::Complex(re, im) => re.n == IBig::ZERO && im.n == IBig::ZERO,
            _ => false,
        }
    }

    pub(super) fn integer(&self) -> bool {
        match self {
            Self::Num(n) => n.clone().into_integer().is_some(),
            Self::Complex(re, im) => im.n == IBig::ZERO && re.clone().into_integer().is_some(),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Conversion {
    Explicit,
    Implicit,
}

impl<'a> Writer<'a> {
    pub(super) fn convert(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        v: Constant,
        from: Option<ConstantType<'a>>,
        to: ConstantType<'a>,
        mode: Conversion,
    ) -> Option<Constant> {
        let target = to.basic(self.e)?;
        let number = matches!(v, Constant::Num(_) | Constant::Complex(..));
        let numeric_target = numeric(target) || matches!(target, "complex64" | "complex128");
        let floating = matches!(target, "float32" | "float64" | "complex64" | "complex128");
        let mut reason = "overflows";
        let mut rounded = None;
        if number && numeric_target {
            if floating {
                if let Some(value) = v.clone().converted(Some(target)) {
                    return Some(value);
                }
            } else {
                let bits = self.e.target.basic(target)?.size? * 8;
                let signed = target.starts_with("int") || target == "rune";
                // go/types.representableConst assigns ToInt's exact value
                // before checking its width. Only explicit conversions pass
                // the operand itself as the destination of that rounding.
                if let Some(Constant::Num(n)) = v.clone().converted(Some(target)) {
                    if n.representable(bits, signed) {
                        return Some(Constant::Num(n));
                    }
                    if mode == Conversion::Explicit {
                        rounded = Some(n.n.to_string());
                    }
                } else {
                    reason = "truncated to";
                }
            }
        } else if matches!(
            (&v, target),
            (Constant::Str(_), "string") | (Constant::Bool(_), "bool")
        ) {
            return Some(v);
        }
        let source = s.file.operand_text(x);
        let (kind, original) =
            v.operand_diagnostic(from, || self.checked_type(s, x).untyped_kind());
        let text = rounded.unwrap_or(original);
        let desc = if let Some(t) = from
            && let Some(base) = t.basic(self.e)
            && base != t.name()
        {
            format!("constant {text} of {base} type {}", t.name())
        } else {
            constant_description(from, kind, &text, &source)
        };
        let pos = self.constant_position(s, x.pos());
        // go/types checks arithmetic results against their underlying basic type.
        let name = if mode == Conversion::Implicit {
            target
        } else {
            to.name()
        };
        self.render_error = Some(
            if mode == Conversion::Explicit
                && reason == "overflows"
                && numeric_target
                && let Constant::Num(n) = &v
                && !n.float
                && !floating
            {
                format!("{pos}: constant {text} overflows {name}")
            } else if mode == Conversion::Explicit || !number || !numeric_target {
                format!("{pos}: cannot convert {source} ({desc}) to type {name}")
            } else {
                format!("{pos}: {source} ({desc}) {reason} {name}")
            },
        );
        None
    }
}
