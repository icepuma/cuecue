//! Go's complex constants use two rational components. Arithmetic stays
//! exact until a typed expression rounds the components to its precision.
use super::{
    BTreeSet, Constant, ConstantType, Expr, IBig, Number, Scope, Token, Writer, basic,
    go_expression,
};

impl Constant {
    pub(super) fn imaginary(raw: &str) -> Option<Self> {
        let digits = raw.strip_suffix('i')?;
        // Unlike an integer literal, a leading zero alone is decimal.
        let radix_prefix = matches!(digits.as_bytes().get(1), Some(b'b' | b'B' | b'o' | b'O'));
        let im = Number::literal(digits, !radix_prefix)?;
        Some(Self::Complex(Number::int(0), im))
    }

    pub(super) fn parts(self) -> Option<(Number, Number)> {
        let (mut re, mut im) = match self {
            Self::Num(n) => (n, Number::int(0)),
            Self::Complex(re, im) => (re, im),
            _ => return None,
        };
        re.float = true;
        im.float = true;
        Some((re, im))
    }

    pub(super) fn complex_binary(self, op: Token, y: Self) -> Option<Self> {
        use Token::{Add, Eql, Mul, Neq, Quo, Sub};
        let (a, b) = self.parts()?;
        let (c, d) = y.parts()?;
        match op {
            Eql | Neq => {
                let equal = a.compare(&c).is_eq() && b.compare(&d).is_eq();
                Some(Self::Bool(equal == (op == Eql)))
            }
            Add | Sub => Some(Self::Complex(a.binary(op, c)?, b.binary(op, d)?)),
            Mul | Quo => {
                // Division multiplies by the conjugate, then divides
                // each component by the squared modulus.
                let norm = if op == Quo {
                    Some(
                        c.clone()
                            .binary(Mul, c.clone())?
                            .binary(Add, d.clone().binary(Mul, d.clone())?)?,
                    )
                } else {
                    None
                };
                let mut d = d;
                if op == Quo {
                    d.n = -d.n;
                }
                let mut re = a
                    .clone()
                    .binary(Mul, c.clone())?
                    .binary(Sub, b.clone().binary(Mul, d.clone())?)?;
                let mut im = a.binary(Mul, d)?.binary(Add, b.binary(Mul, c)?)?;
                if let Some(n) = norm {
                    re = re.binary(Quo, n.clone())?;
                    im = im.binary(Quo, n)?;
                }
                Some(Self::Complex(re, im))
            }
            _ => None,
        }
    }
}

impl<'a> Writer<'a> {
    pub(super) fn complex_call(
        &mut self,
        s: Scope<'a>,
        call: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<(Constant, Option<ConstantType<'a>>)> {
        let Expr::Call {
            fun, args, rparen, ..
        } = call
        else {
            return None;
        };
        let name = basic(fun.unparen())?;
        let expected = if name == "complex" { 2 } else { 1 };
        if args.len() != expected {
            let count = if args.len() < expected {
                "not enough"
            } else {
                "too many"
            };
            self.constant_error = Some(format!(
                "{}: invalid operation: {count} arguments for {} (expected {expected}, found {})",
                s.file.positions.position(*rparen),
                go_expression(s, call),
                args.len()
            ));
            return None;
        }
        let mut x = self.argument(s, &args[0], i, seen)?;
        let pos = s.file.positions.position(args[0].pos());
        if name != "complex" {
            let typ = match x.typ.map(|t| t.basic(self.e)) {
                Some(Some("complex64")) => Some(ConstantType::Builtin("float32")),
                Some(Some("complex128")) => Some(ConstantType::Builtin("float64")),
                None if matches!(x.kind, "int" | "rune" | "float" | "complex") => None,
                _ => {
                    self.constant_error = Some(format!(
                        "{pos}: invalid argument: argument has type {}, expected complex type",
                        x.type_name()
                    ));
                    return None;
                }
            };
            let (re, im) = x.value?.parts()?;
            return Some((Constant::Num(if name == "real" { re } else { im }), typ));
        }
        let mut y = self.argument(s, &args[1], i, seen)?;
        let typ = x.typ.or(y.typ);
        if let Some(t) = typ {
            self.coerce(s, &mut x, t)?;
            self.coerce(s, &mut y, t)?;
        } else {
            // go/types uses untyped float for numeric arguments with
            // zero imaginary part. The constructor takes their real parts.
            for a in [&mut x, &mut y] {
                if matches!(&a.value, Some(Constant::Num(_)))
                    || matches!(&a.value,Some(Constant::Complex(_,im)) if im.n==IBig::ZERO)
                {
                    a.kind = "float";
                }
            }
        }
        if x.typ.map(|t| t.identity(self.e)) != y.typ.map(|t| t.identity(self.e))
            || (typ.is_none() && x.kind != y.kind)
        {
            self.constant_error = Some(format!(
                "{pos}: invalid operation: {} (mismatched types {} and {})",
                go_expression(s, call),
                x.type_name(),
                y.type_name()
            ));
            return None;
        }
        let result = match typ.map(|t| t.basic(self.e)) {
            Some(Some("float32")) => Some(ConstantType::Builtin("complex64")),
            Some(Some("float64")) => Some(ConstantType::Builtin("complex128")),
            None if x.kind == "float" => None,
            _ => {
                self.constant_error = Some(format!(
                    "{pos}: invalid argument: arguments have type {}, expected floating-point",
                    x.type_name()
                ));
                return None;
            }
        };
        let value = Constant::Complex(x.value?.parts()?.0, y.value?.parts()?.0);
        Some((value.converted(result.map(ConstantType::name))?, result))
    }
}
