//! Evaluate Go constants before writing their exact values into the schema.
mod complex;
mod conversions;
use conversions::Conversion;
mod extrema;
mod large;
mod layout;
use super::{BTreeSet, Decl, Expr, Scope, Spec, Writer, basic, def, exported, quote, token::Token};
use crate::go::{strconv, token};
use cuecue_num::binary::BigFloat;
use dashu_int::{
    IBig,
    ops::{BitTest, Gcd, UnsignedAbs},
};
use std::fmt::Write as _;

fn go_float(x: f64, precision: i64) -> String {
    cuecue_stdlib::text::strconv::format_float(x, b'g', precision, 64)
        .expect("valid Go float format")
}

// go/constant.floatVal.String outside the float64 range. The 512-bit
// significand is normalized before scaling to the decimal exponent.
fn extreme_float(f: &BigFloat, negative: bool) -> String {
    let exp = i32::try_from(f.e + 512).expect("Go float exponent");
    let decimal = f64::from(exp) * std::f64::consts::LOG10_2;
    let mut e = decimal.trunc();
    let mut m = f.m.to_f64().value() * 2f64.powi(-512) * 10f64.powf(decimal - e);
    if m < 1.0 - 0.5e-6 {
        m *= 10.0;
        e -= 1.0;
    } else if m >= 10.0 {
        m /= 10.0;
        e += 1.0;
    }
    format!("{}e{e:+.0}", go_float(if negative { -m } else { m }, 6))
}

pub(in crate::getgo) fn malformed_float(raw: &str) -> bool {
    let digits = raw.strip_suffix('i').unwrap_or(raw);
    let text = digits.replace('_', "").to_ascii_lowercase();
    // Only an explicit exponent can exceed the range within 10,000 characters.
    text.contains(if text.starts_with("0x") { 'p' } else { 'e' })
        && Number::float_parts(&text).is_none()
}

#[derive(Clone)]
struct Number {
    n: IBig,
    d: IBig,
    float: bool,
    /// For Go floatVal, n is the signed significand, d is one, and
    /// the value is `n × 2^binary_exp`. None denotes exact arithmetic.
    binary_exp: Option<i64>,
}

impl Number {
    fn exceeds_precision(&self) -> bool {
        !self.float && (&self.n).unsigned_abs().bit_len() > 512
    }

    fn int(n: impl Into<IBig>) -> Self {
        Self {
            n: n.into(),
            d: IBig::ONE,
            float: false,
            binary_exp: None,
        }
    }
    fn rune(source: &str) -> Option<Self> {
        let b = strconv::unquote(source.as_bytes())?;
        Some(Self::int(if b.len() == 1 {
            u32::from(b[0])
        } else {
            u32::from(std::str::from_utf8(&b).ok()?.chars().next()?)
        }))
    }

    fn float_parts(text: &str) -> Option<(dashu_int::UBig, i64, bool, BigFloat)> {
        let hex = text.starts_with("0x");
        let text = text.strip_prefix("0x").unwrap_or(text);
        let (mantissa, exp) = text
            .split_once(if hex { 'p' } else { 'e' })
            .unwrap_or((text, "0"));
        let places = mantissa.split_once('.').map_or(0, |(_, s)| s.len());
        let coefficient =
            dashu_int::UBig::from_str_radix(&mantissa.replace('.', ""), if hex { 16 } else { 10 })
                .ok()?;
        // math/big parses a signed 64-bit exponent. For nonzero values
        // it checks the normalized binary exponent before applying 5^scale.
        let exponent = exp.parse::<i64>().ok()?;
        let scale = if coefficient.is_zero() {
            0
        } else {
            let places = i64::try_from(places).ok()?;
            let scale = exponent.checked_sub(places * if hex { 4 } else { 1 })?;
            let bits = i64::try_from(coefficient.bit_len()).ok()?;
            i32::try_from(scale.checked_add(bits)?).ok()?;
            scale
        };
        // go/constant.makeFloatFromLiteral keeps exact fractions when
        // smallFloat holds, and otherwise retains the 512-bit binary value.
        // The raw scale can be below MinExp even when normalization succeeds.
        // For hex, apply that scale directly to the rounded significand.
        // For decimal, the remaining factor of five forces underflow to zero.
        let f = if hex {
            let mut f = BigFloat::scaled(coefficient.clone(), 0, true, 512);
            f.e += scale;
            f
        } else if let Ok(exp) = i32::try_from(scale) {
            BigFloat::scaled(coefficient.clone(), exp, false, 512)
        } else {
            BigFloat {
                m: dashu_int::UBig::ZERO,
                e: 0,
            }
        };
        if f.e + 512 > i64::from(i32::MAX) {
            return None;
        }
        Some((coefficient, scale, hex, f))
    }

    fn literal(raw: &str, float: bool) -> Option<Self> {
        let text = raw.replace('_', "").to_ascii_lowercase();
        if !float {
            let radix = if text.starts_with('0') { 8 } else { 10 };
            return Some(Self::int(
                IBig::from_str_with_radix_default(&text, radix).ok()?.0,
            ));
        }
        let (coefficient, scale, hex, f) = Self::float_parts(&text)?;
        Self::from_parts(coefficient, scale, hex, f)
    }
    fn from_parts(
        coefficient: dashu_int::UBig,
        scale: i64,
        hex: bool,
        f: BigFloat,
    ) -> Option<Self> {
        if f.m.is_zero() {
            return Some(Self {
                float: true,
                ..Self::int(0)
            });
        }
        if (f.e + 512).abs() >= large::MAX_EXP {
            return Self::from_float(f, false);
        }
        let mut n = IBig::from(coefficient);
        let base = if hex { 2 } else { 10 };
        let power = IBig::from(base).pow(usize::try_from(scale.unsigned_abs()).ok()?);
        let d = if scale < 0 {
            power
        } else {
            n *= power;
            IBig::ONE
        };
        Some(Self {
            n,
            d,
            float: true,
            binary_exp: None,
        })
    }
    fn into_integer(self) -> Option<IBig> {
        if self.binary_exp.is_some() {
            return self.float_integer();
        }
        if self.d == IBig::ONE {
            return Some(self.n);
        }
        (&self.n % &self.d == IBig::ZERO).then(|| self.n / self.d)
    }

    fn binary(self, op: Token, y: Self) -> Option<Self> {
        if matches!(op, Token::Shl | Token::Shr) {
            let shift = usize::try_from(y.into_integer()?).ok()?;
            let n = self.into_integer()?;
            return Some(Self::int(if op == Token::Shl {
                n << shift
            } else {
                n >> shift
            }));
        }
        if self.binary_exp.is_some() || y.binary_exp.is_some() {
            return self.float_op(op, y);
        }
        let float = self.float || y.float;

        let (a, b, c, d) = (self.n, self.d, y.n, y.d);
        let (n, d) = match op {
            Token::Add => (a * &d + c * &b, b * d),
            Token::Sub => (a * &d - c * &b, b * d),
            Token::Mul => (a * c, b * d),
            Token::Quo if c != IBig::ZERO && float => (a * d, b * c),
            Token::Quo if c != IBig::ZERO => (a / c, IBig::ONE),
            Token::Rem if c != IBig::ZERO => (a % c, IBig::ONE),
            Token::Or => (a | c, b),
            Token::And => (a & c, b),
            Token::Xor => (a ^ c, b),
            Token::AndNot => (a & !c, b),
            _ => return None,
        };
        Self {
            n,
            d,
            float,
            binary_exp: None,
        }
        .reduce()
    }
    fn representable(&self, bits: u64, signed: bool) -> bool {
        let limit =
            IBig::ONE << usize::try_from(bits - u64::from(signed)).expect("Go integer width");
        let min = if signed { -&limit } else { IBig::ZERO };
        let fits = |n: &IBig| *n >= min && *n < limit;
        if self.float {
            self.clone().into_integer().as_ref().is_some_and(fits)
        } else {
            fits(&self.n)
        }
    }

    fn rounded(&self, width: u32) -> Option<BigFloat> {
        if let Some(exp) = self.binary_exp {
            // Conversion outside the range of even binary64 never needs
            // the potentially enormous power of two.
            // math/big.Float subtracts one in int32 when normalizing
            // for IEEE conversion. MinExp wraps to MaxExp.
            if exp + 512 > 1024 || exp + 512 == i64::from(i32::MIN) {
                return None;
            }
            if exp + 512 < -1074 {
                return Self::int(0).rounded(width);
            }
            return self.clone().into_fraction().rounded(width);
        }
        BigFloat::ieee_ratio((&self.n).unsigned_abs(), (&self.d).unsigned_abs(), width)
    }

    fn diagnostic(&self) -> String {
        if !self.float {
            return self.show();
        }
        if let Some(e) = self.binary_exp {
            if (e + 512).abs() >= large::MAX_EXP {
                let f = BigFloat {
                    m: (&self.n).unsigned_abs(),
                    e,
                };
                return extreme_float(&f, self.n < IBig::ZERO);
            }
            return self.clone().into_fraction().diagnostic();
        }
        let mut x = self.n.to_f64().value() / self.d.to_f64().value();
        if self.n != IBig::ZERO && (!x.is_finite() || x == 0.0) {
            let negative = (self.n < IBig::ZERO) != (self.d < IBig::ZERO);
            let f = BigFloat::ratio((&self.n).unsigned_abs(), (&self.d).unsigned_abs(), 512)
                .expect("nonzero denominator");
            let exp = i32::try_from(f.e + 512).expect("Go float exponent");
            x = f.m.to_f64().value() * 2f64.powi(-512) * 2f64.powi(exp);
            if !x.is_finite() || x == 0.0 {
                return extreme_float(&f, negative);
            }
            if negative {
                x = -x;
            }
        }
        // go/constant.floatVal.String uses six digits unless rounding
        // would hide a fractional part.
        let text = go_float(x, 6);
        if !text.contains('.') && &self.n % &self.d != IBig::ZERO {
            go_float(x, -1)
        } else {
            text
        }
    }

    fn reduced_fraction(&self) -> (IBig, IBig) {
        if self.binary_exp.is_some() {
            return self.clone().into_fraction().reduced_fraction();
        }
        let gcd = IBig::from((&self.n).gcd(&self.d));
        let gcd = if self.d < IBig::ZERO { -gcd } else { gcd };
        (&self.n / &gcd, &self.d / gcd)
    }

    fn show(&self) -> String {
        let (n, d) = self.reduced_fraction();
        if d == IBig::ONE {
            n.to_string()
        } else {
            format!("{n} / {d}")
        }
    }
}

#[derive(Clone)]
enum Constant {
    Complex(Number, Number),
    Num(Number),
    Str(Vec<u8>),
    Bool(bool),
}

/// Keep the Go type until arithmetic is complete. A named type may render
/// as a definition, and uintptr renders as uint64 even on a 32-bit target.
#[derive(Clone, Copy)]
pub(super) enum ConstantType<'a> {
    Builtin(&'a str),
    Declared(Scope<'a>, &'a Expr),
    Local(Scope<'a>, &'a Expr, &'a str),
}

impl<'a> ConstantType<'a> {
    fn name(self) -> &'a str {
        match self {
            Self::Declared(scope, x) | Self::Local(scope, x, _) => scope.file.text(x),
            Self::Builtin(name) => name,
        }
    }

    fn basic(self, e: &'a super::Extractor<'_>) -> Option<&'a str> {
        match self {
            Self::Builtin(name) | Self::Local(_, _, name) => Some(name),
            Self::Declared(scope, expr) => basic(scope.underlying(e, expr).1.unparen()),
        }
    }

    pub(super) fn render(self, writer: &mut Writer<'a>) -> Option<String> {
        match self {
            Self::Builtin("uintptr") => Some("uint64".into()),
            Self::Builtin(_) | Self::Local(..) => Some(self.name().into()),
            Self::Declared(scope, expr) => {
                // get_go omits the type constraint for the predeclared byte type.
                if basic(expr.unparen()) == Some("byte") && scope.pkg.decl("byte").is_none() {
                    return None;
                }
                writer.typ(scope, expr)
            }
        }
    }
}

fn constant_description(
    e: &super::Extractor<'_>,
    typ: Option<ConstantType<'_>>,
    kind: &str,
    value: &str,
    source: &str,
) -> String {
    if let Some(t) = typ {
        let description = match t {
            ConstantType::Builtin(name) => format!("type {name}"),
            ConstantType::Declared(scope, x) => {
                super::Ty::new(e, scope.pkg, scope.file, x, None).described_type()
            }
            ConstantType::Local(scope, x, base) => {
                format!("{base} type {}", scope.file.operand_text(x.unparen()))
            }
        };
        format!("constant {value} of {description}")
    } else if value == source {
        format!("untyped {kind} constant")
    } else {
        format!("untyped {kind} constant {value}")
    }
}

fn compare<T: Ord>(x: &T, op: Token, y: &T) -> Option<Constant> {
    Some(Constant::Bool(match op {
        Token::Eql => x == y,
        Token::Neq => x != y,
        Token::Lss => x < y,
        Token::Gtr => x > y,
        Token::Leq => x <= y,
        Token::Geq => x >= y,
        _ => return None,
    }))
}

impl Number {
    fn compare(&self, other: &Self) -> std::cmp::Ordering {
        if self.binary_exp.is_some() || other.binary_exp.is_some() {
            return self.float_cmp(other);
        }
        let order = (&self.n * &other.d).cmp(&(&other.n * &self.d));
        if (self.d < IBig::ZERO) == (other.d < IBig::ZERO) {
            order
        } else {
            order.reverse()
        }
    }
}

impl Number {
    fn converted(mut self, base: Option<&str>) -> Option<Self> {
        match base {
            Some("float32" | "float64") => {
                let negative = (self.n < IBig::ZERO) != (self.d < IBig::ZERO);
                let width = if base == Some("float32") { 32 } else { 64 };
                let f = self.rounded(width)?;
                self.binary_exp = None;
                self.n = IBig::from(f.m);
                if negative {
                    self.n = -self.n;
                }
                self.d = IBig::ONE;
                let shift = usize::try_from(f.e.unsigned_abs()).ok()?;
                if f.e < 0 {
                    self.d <<= shift;
                } else {
                    self.n <<= shift;
                }
                self.float = true;
            }
            Some(name) if super::numeric(name) && self.float => {
                self = Number::int(self.into_integer()?);
            }
            _ => {}
        }
        Some(self)
    }
}

impl Constant {
    // go/constant.stringVal.String quotes arbitrary bytes and limits the
    // diagnostic to 72 runes, including the trailing ellipsis.
    fn string_diagnostic(bytes: &[u8]) -> String {
        let mut text = cuecue_stdlib::text::strconv::quote_bytes(bytes);
        if text.chars().count() > 72 {
            text = text.chars().take(69).collect();
            text.push_str("...");
        }
        text
    }

    // Each component rounds separately after a typed operation.
    fn converted(self, base: Option<&str>) -> Option<Self> {
        if let Some("complex64" | "complex128") = base {
            let width = if base == Some("complex64") {
                "float32"
            } else {
                "float64"
            };
            let (re, im) = self.parts()?;
            return Some(Self::Complex(
                re.converted(Some(width))?,
                im.converted(Some(width))?,
            ));
        }
        match self {
            Self::Num(n) => Some(Self::Num(n.converted(base)?)),
            Self::Complex(re, im) if base.is_some_and(super::numeric) => {
                if im.n != IBig::ZERO {
                    return None;
                }
                Some(Self::Num(re.converted(base)?))
            }
            other => Some(other),
        }
    }
    fn binary(self, op: Token, y: Self) -> Option<Self> {
        match (self, y) {
            (x @ Self::Complex(..), y) | (x, y @ Self::Complex(..)) => x.complex_binary(op, y),
            (Self::Num(x), Self::Num(y)) => {
                if matches!(
                    op,
                    Token::Eql | Token::Neq | Token::Lss | Token::Gtr | Token::Leq | Token::Geq
                ) {
                    return compare(&x.compare(&y), op, &std::cmp::Ordering::Equal);
                }
                x.binary(op, y).map(Self::Num)
            }
            (Self::Str(mut x), Self::Str(y)) => {
                if op == Token::Add {
                    x.extend(y);
                    Some(Self::Str(x))
                } else {
                    compare(&x, op, &y)
                }
            }
            (Self::Bool(x), Self::Bool(y)) => match op {
                Token::Land => Some(Self::Bool(x && y)),
                Token::Lor => Some(Self::Bool(x || y)),
                _ => compare(&x, op, &y),
            },
            _ => None,
        }
    }
}

impl<'a> Writer<'a> {
    // get_go.go groups constants by their checked type. An initializer
    // can supply the type even without an explicit declaration.
    pub(super) fn collect_constants(&mut self) -> Result<(), String> {
        for file in &self.pkg.files {
            let scope = Scope {
                pkg: self.pkg,
                file,
            };
            for d in &file.ast.decls {
                let Decl::Gen {
                    tok: Token::Const,
                    specs,
                    ..
                } = d
                else {
                    continue;
                };
                let mut last = None;
                for (i, spec) in specs.iter().enumerate() {
                    let Spec::Value {
                        names, typ, values, ..
                    } = spec
                    else {
                        continue;
                    };
                    if !values.is_empty() {
                        last = Some((typ, values));
                    }
                    let (typ, initializers) = last.ok_or("missing constant value")?;
                    for (j, n) in names.iter().enumerate() {
                        if n.name == "_" || self.excluded(self.pkg, &n.name) {
                            continue;
                        }
                        let x = initializers.get(j).ok_or("missing constant value")?;
                        let declared = typ.as_ref().map(|t| ConstantType::Declared(scope, t));
                        let (value, ty) =
                            self.constant(scope, x, i, declared, !values.is_empty())?;
                        // Only an explicit initializer has a source spelling.
                        // A repeated const inherits the expression, not its comment.
                        if let Some(Expr::BasicLit(lit)) = values.get(j)
                            && value != lit.value
                            && (matches!(lit.kind, Token::String | Token::Char)
                                || matches!(lit.kind, Token::Int | Token::Float)
                                    && !value.contains('/'))
                        {
                            self.literal_spellings.insert(def(&n.name), lit);
                        }
                        self.constants.insert(&n.name, (value, ty));
                        if let Some(ConstantType::Declared(owner, t)) = ty
                            && owner.pkg.import_path == self.pkg.import_path
                            && let Some(key) = basic(t.unparen())
                            && exported(key)
                        {
                            self.enum_members.entry(key).or_default().push(&n.name);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn enums(&mut self, scope: Scope<'a>, name: &str, typ: &'a Expr) {
        let Some(members) = self.enum_members.get(name) else {
            return;
        };
        self.body.pop();
        let _ = writeln!(
            self.body,
            " // #enum{name}\n\n#enum{name}:\n{}",
            members
                .iter()
                .map(|n| def(n))
                .collect::<Vec<_>>()
                .join(" |\n")
        );
        if basic(scope.underlying(self.e, typ).1).is_some_and(|n| n != "string") {
            let _ = writeln!(self.body, "\n#values_{name}: {{");
            for member in members {
                let _ = writeln!(self.body, "{}: {}", quote(member), def(member));
            }
            self.body.push_str("}\n");
        }
    }

    fn constant(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        declared: Option<ConstantType<'a>>,
        explicit: bool,
    ) -> Result<(String, Option<ConstantType<'a>>), String> {
        let (v, typ) = self
            .evaluate(s, x, i, &mut BTreeSet::new())
            .and_then(|(v, t)| {
                Some((
                    v.converted(declared.and_then(|t| t.basic(self.e)))?,
                    declared.or(t),
                ))
            })
            .ok_or_else(|| {
                if let Some(err) = self.render_error.take() {
                    return err;
                }
                format!(
                    "{}: cannot evaluate Go constant {}",
                    s.file.positions.position(x.pos()),
                    s.file.text(x)
                )
            })?;
        let value = match v {
            Constant::Bool(b) => return Ok((b.to_string(), typ)),
            Constant::Str(b) => {
                let value = std::str::from_utf8(&b)
                    .map_or_else(|_| cuecue_syntax::literal::quote_bytes(&b, None), quote);
                return Ok((value, typ));
            }
            Constant::Num(num) => {
                // Explicit integral decimals keep their spelling. Hex
                // exponents require a decimal value for the CUE parser.
                if explicit
                    && let Expr::BasicLit(lit) = x
                    && lit.kind == Token::Float
                    && !lit.value.starts_with("0x")
                    && !lit.value.starts_with("0X")
                    && num.binary_exp.is_some_and(|exp| exp >= 0)
                {
                    return Ok((lit.value.clone(), typ));
                }
                num.show()
            }
            Constant::Complex(re, im) => {
                // CUE has no imaginary literal. Report the failed conversion
                // without the panic in get_go.reportDecl.
                return Err(format!(
                    "{}: cannot represent complex constant ({} + {}i) in CUE",
                    s.file.positions.position(x.pos()),
                    re.show(),
                    im.show()
                ));
            }
        };
        Ok((value, typ))
    }

    fn complement(&self, n: Number, typ: Option<ConstantType<'a>>) -> Option<Number> {
        let value = n.into_integer()?;
        let Some(name @ ("byte" | "uint" | "uintptr" | "uint8" | "uint16" | "uint32" | "uint64")) =
            typ.and_then(|t| t.basic(self.e))
        else {
            return Some(Number::int(!value));
        };
        let bits = usize::try_from(self.e.target.basic(name)?.size? * 8).ok()?;
        Some(Number::int(((IBig::ONE << bits) - IBig::ONE) ^ value))
    }

    fn evaluate(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<(Constant, Option<ConstantType<'a>>)> {
        self.evaluate_origin(s, x, i, seen, &mut None)
    }

    // go/constant.StringLen returns zero for an unknown string constant.
    // A runtime string has no constant length.
    fn string_length(
        &mut self,
        value: Option<(Constant, Option<ConstantType<'a>>)>,
    ) -> Option<u64> {
        match value {
            Some((Constant::Str(bytes), _)) => Some(bytes.len() as u64),
            None if matches!(self.constant_failure, Some(ConstantFailure::UnknownBinding)) => {
                self.constant_failure = None;
                Some(0)
            }
            _ => None,
        }
    }

    // go/types.keyVal retains object identity for integral constants outside
    // both 64-bit ranges. Only parentheses and typed references preserve it.
    fn evaluate_origin(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
        origin: &mut Option<(*const Expr, usize)>,
    ) -> Option<(Constant, Option<ConstantType<'a>>)> {
        use Constant::{Bool, Num, Str};
        if let Some(local) = self.binding(x) {
            let value = local.constant.as_ref()?.value.as_deref().cloned();
            if value.is_none() {
                self.constant_failure = Some(ConstantFailure::UnknownBinding);
            }
            return value;
        }
        match x {
            Expr::BasicLit(lit) => {
                let val = match lit.kind {
                    Token::String => Str(strconv::unquote(lit.value.as_bytes())?),
                    Token::Char => Num(Number::rune(&lit.value)?),
                    Token::Imag => Constant::imaginary(&lit.value)?,

                    _ => Num(Number::literal(&lit.value, lit.kind == Token::Float)?),
                };
                self.check_precision(s, x, &val)?;
                Some((val, None))
            }
            Expr::Ident(n) if n.name == "iota" && s.pkg.value_decl(&n.name).is_none() => {
                Some((Num(Number::int(i)), None))
            }
            Expr::Ident(n)
                if matches!(n.name.as_str(), "true" | "false")
                    && s.pkg.value_decl(&n.name).is_none() =>
            {
                Some((Bool(n.name == "true"), None))
            }
            Expr::Paren { x, .. } => self.evaluate_origin(s, x, i, seen, origin),
            unary @ Expr::Unary { x, op, .. } => {
                let (v, t) = self.evaluate(s, x, i, seen)?;
                let val = match (v, op) {
                    (Bool(b), Token::Not) => Bool(!b),
                    (v @ Constant::Complex(..), Token::Add) => v,
                    (Constant::Complex(mut re, mut im), Token::Sub) => {
                        re.n = -re.n;
                        im.n = -im.n;
                        Constant::Complex(re, im)
                    }
                    (Num(n), Token::Xor | Token::Tilde) => Num(self.complement(n, t)?),
                    (Num(mut n), op) => {
                        n.n = match op {
                            Token::Sub => -n.n,
                            Token::Add => n.n,
                            _ => return None,
                        };
                        Num(n)
                    }
                    _ => return None,
                };
                let val = if let Some(target) = t {
                    self.convert(s, unary, val, t, target, Conversion::Implicit)?
                } else {
                    self.check_precision(s, unary, &val)?;
                    val
                };
                Some((val, t))
            }
            Expr::Binary { .. } => self.binary_chain(s, x, i, seen),
            Expr::Ident(_) | Expr::Selector { .. } => {
                let (p, name) = s.named(self.e, x)?;
                let decl = p.value_decl(name)?;
                let key = (p.import_path.as_str(), name);
                if decl.token != Token::Const || !seen.insert(key) {
                    return None;
                }
                let owner = Scope {
                    pkg: p,
                    file: decl.file,
                };
                let init = decl.initializer?;
                let value = self.evaluate_origin(owner, init, decl.index, seen, origin);
                seen.remove(&key);
                let declared = decl.typ.map(|x| ConstantType::Declared(owner, x));
                let value = value.and_then(|(v, t)| {
                    let v = if let Some(target) = declared {
                        self.convert(owner, init, v, t, target, Conversion::Implicit)?
                    } else {
                        v
                    };
                    let typ = declared.or(t);
                    if typ.is_some() {
                        origin.get_or_insert((std::ptr::from_ref(init), decl.index));
                    }
                    Some((v, typ))
                });
                if value.is_none() {
                    self.constant_failure = Some(
                        if declared.is_some()
                            || matches!(
                                self.constant_failure,
                                Some(
                                    ConstantFailure::Overflow(_) | ConstantFailure::UnknownBinding
                                )
                            )
                        {
                            ConstantFailure::UnknownBinding
                        } else {
                            ConstantFailure::InvalidBinding
                        },
                    );
                }
                value
            }
            Expr::Call { fun, args, .. } => {
                match self.constant_builtin(s, fun) {
                    Some("complex" | "real" | "imag") => return self.complex_call(s, x, i, seen),
                    Some("min" | "max") => return self.extremum(s, x, i, seen),
                    Some(op @ ("len" | "cap")) if args.len() == 1 => {
                        let n = self.measure(s, x, op, i, seen)?;
                        return Some((Num(Number::int(n)), Some(ConstantType::Builtin("int"))));
                    }
                    Some(op @ ("Sizeof" | "Alignof" | "Offsetof")) if args.len() == 1 => {
                        let value = self.measure(s, &args[0], op, i, seen)?;
                        return Some((
                            Num(Number::int(value)),
                            Some(ConstantType::Builtin("uintptr")),
                        ));
                    }
                    None if args.len() == 1 => {}
                    _ => return None,
                }
                let typ = self.conversion_type(s, fun.unparen())?;
                let name = typ.basic(self.e)?;
                // Only a conversion to a constant type can preserve the value.
                if matches!(name, "any" | "error") || self.e.target.basic(name).is_none() {
                    return None;
                }
                let (v, from) = self.evaluate(s, &args[0], i, seen)?;
                let value = match v {
                    Num(n) if name == "string" && !n.float => {
                        let c = u32::try_from(n.into_integer()?)
                            .ok()
                            .and_then(char::from_u32)
                            .unwrap_or(char::REPLACEMENT_CHARACTER);
                        Str(c.to_string().into_bytes())
                    }
                    other => other,
                };
                Some((
                    self.convert(s, &args[0], value, from, typ, Conversion::Explicit)?,
                    Some(typ),
                ))
            }
            _ => None,
        }
    }
}

// A repeated const expression inherits its type and operands, but
// evaluates iota at the index of the declaration that uses it.
pub(in crate::getgo) struct Binding<'a> {
    pub(in crate::getgo) file: &'a crate::getgo::File,
    pub(in crate::getgo) token: Token,
    pub(in crate::getgo) name: &'a crate::go::ast::Ident,
    // A multi-result initializer checks its entire declaration together.
    pub(in crate::getgo) names: &'a [crate::go::ast::Ident],
    pub(in crate::getgo) index: usize,
    pub(in crate::getgo) typ: Option<&'a Expr>,
    pub(in crate::getgo) initializer: Option<&'a Expr>,
    pub(in crate::getgo) result_index: Option<usize>,
}

impl crate::getgo::Package {
    pub(in crate::getgo) fn value_decl(&self, name: &str) -> Option<Binding<'_>> {
        for file in &self.files {
            for decl in &file.ast.decls {
                let Decl::Gen {
                    tok: tok @ (Token::Var | Token::Const),
                    specs,
                    ..
                } = decl
                else {
                    continue;
                };
                let mut last = None;
                for (index, spec) in specs.iter().enumerate() {
                    let Spec::Value {
                        names, typ, values, ..
                    } = spec
                    else {
                        continue;
                    };
                    if typ.is_some() || !values.is_empty() {
                        last = Some((typ, values));
                    }
                    if let Some(i) = names.iter().position(|n| n.name == name) {
                        let (typ, values) = last?;
                        let result_index =
                            (*tok == Token::Var && names.len() > 1 && values.len() == 1)
                                .then_some(i);
                        return Some(Binding {
                            file,
                            token: *tok,
                            name: &names[i],
                            names: if result_index.is_some() {
                                names
                            } else {
                                &names[i..=i]
                            },
                            index,
                            typ: typ.as_ref(),
                            initializer: values.get(if result_index.is_some() { 0 } else { i }),
                            result_index,
                        });
                    }
                }
            }
        }
        None
    }
}

impl<'a> Writer<'a> {
    fn constant_position(&self, scope: Scope<'_>, pos: token::Pos) -> token::Position {
        self.inherited
            .clone()
            .unwrap_or_else(|| scope.file.positions.position(pos))
    }

    fn inferred_length(
        &mut self,
        scope: Scope<'a>,
        elts: &'a [Expr],
        iota: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<u64> {
        let mut next = 0u64;
        let mut count = 0;
        for e in elts {
            // go/types.indexedElts keeps the running index after a
            // failed key check. Only a valid key resets the index.
            if let Expr::KeyValue { key, .. } = e
                && !self
                    .invalid
                    .is_some_and(|set| set.contains(&std::ptr::from_ref(e)))
            {
                next = self.array_bound(scope, key, iota, seen, true)?;
            }
            next = next.checked_add(1)?;
            count = count.max(next);
        }
        Some(count)
    }

    // go/types checks the bound (or the explicit key of an inferred
    // array) against int, even when the element occupies zero bytes.
    pub(super) fn array_bound(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
        keyed: bool,
    ) -> Option<u64> {
        // A length can be known even when its element layout depends on
        // the array being measured, as in type A [len([1]A{})]int.
        let key = std::ptr::from_ref(x);
        if !self.active_bounds.insert(key) {
            return None;
        }
        let value = self.evaluate(s, x, i, seen);
        self.active_bounds.remove(&key);
        let Some((constant, typ)) = value else {
            if self.render_error.is_none() {
                self.render_error = Some(format!(
                    "{}: invalid array length {}",
                    self.constant_position(s, x.pos()),
                    s.file.operand_text(x)
                ));
            }
            return None;
        };
        let bound = if keyed { Bound::Index } else { Bound::Array };
        match self.e.checked_bound(s.file, x, &constant, typ, bound, None) {
            Ok(value) => u64::try_from(value).ok(),
            Err(msg) => {
                self.render_error = Some(format!("{}: {msg}", self.constant_position(s, x.pos())));
                None
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::getgo) enum Bound {
    Array,
    Index,
    Length,
    Offset,
}

// go/types keeps a constant's type after precision overflow, or when
// an explicit type outlives a failed initializer.
pub(super) enum ConstantFailure {
    Overflow(*const Expr),
    InvalidBinding,
    UnknownBinding,
}

// A failed reference has its diagnostic at its declaration. Only a
// constant with a surviving type can cause another length error at use.
pub(in crate::getgo) struct ConstantError {
    pub(in crate::getgo) diagnostic: Option<String>,
    pub(in crate::getgo) unknown: bool,
    // Go reports precision loss at the operation and retains the operand type.
    pub(in crate::getgo) overflow: Option<(*const Expr, String)>,
}

impl From<String> for ConstantError {
    fn from(msg: String) -> Self {
        Self {
            diagnostic: Some(msg),
            unknown: false,
            overflow: None,
        }
    }
}

impl<'a> Writer<'a> {
    fn check_constant(
        mut self,
        iota: usize,
        inherited: Option<token::Pos>,
        file: &'a crate::getgo::File,
        x: &'a Expr,
    ) -> Result<Option<(Constant, Option<ConstantType<'a>>)>, ConstantError> {
        self.require_constant = false;
        self.inherited = inherited.map(|pos| file.positions.position(pos));
        let value = self.evaluate(
            Scope {
                pkg: self.pkg,
                file,
            },
            x,
            iota,
            &mut BTreeSet::new(),
        );
        if let Some(failure) = self.constant_failure {
            return Err(ConstantError {
                diagnostic: None,
                overflow: match failure {
                    ConstantFailure::Overflow(at) => self.render_error.map(|msg| (at, msg)),
                    _ => None,
                },
                unknown: !matches!(failure, ConstantFailure::InvalidBinding),
            });
        }
        self.render_error.map_or(Ok(value), |msg| Err(msg.into()))
    }
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
pub(in crate::getgo) enum MapKey {
    Bool(bool),
    String(Vec<u8>),
    Real((IBig, IBig)),
    LargeInteger((*const Expr, usize)),
    Complex((IBig, IBig), (IBig, IBig)),
}

// A repeated const specification has the same syntax but a distinct iota
// and scope. Store its value when the declaration is checked.
#[derive(Clone, Default)]
pub(in crate::getgo) struct LocalConstant<'a> {
    pub(in crate::getgo) untyped: Option<&'static str>,
    value: Option<std::rc::Rc<(Constant, Option<ConstantType<'a>>)>>,
}

impl<'a> Writer<'a> {
    fn constant_builtin(&self, s: Scope<'_>, fun: &'a Expr) -> Option<&'a str> {
        let base = match fun.unparen() {
            Expr::Selector { x, .. } => x.unparen(),
            x => x,
        };
        if self.binding(base).is_some() {
            return None;
        }
        s.pkg.builtin(fun).or_else(|| s.file.unsafe_builtin(fun))
    }

    fn checked_type(&self, s: Scope<'a>, x: &'a Expr) -> crate::getgo::check::Ty<'a> {
        let mut ty = crate::getgo::check::Ty::for_render(self.e, s.pkg, s.file, x, &self.params);
        ty.bindings.clone_from(&self.bindings);
        ty
    }

    fn conversion_type(&self, s: Scope<'a>, x: &'a Expr) -> Option<ConstantType<'a>> {
        let (base, _) = crate::getgo::check::application(x.unparen());
        let Some(binding) = self.binding(base.unparen()) else {
            return Some(ConstantType::Declared(s, x));
        };
        binding.type_spec?;
        let target = self.checked_type(s, x);
        Some(ConstantType::Local(s, x, basic(target.underlying().x)?))
    }

    fn binding(&self, x: &Expr) -> Option<&crate::getgo::check::Binding<'a>> {
        self.bindings.as_ref()?.get(&std::ptr::from_ref(x))
    }

    fn for_site(e: &'a super::Extractor<'a>, site: &crate::getgo::check::Ty<'a>) -> Self {
        let mut writer = Self::empty_for(e, site.pkg);
        writer.params = site.parameters();
        writer.invalid = site.invalid;
        writer.bindings.clone_from(&site.bindings);
        writer
    }
}

impl super::Extractor<'_> {
    fn optional_constant<'a>(
        &'a self,
        site: &crate::getgo::check::Ty<'a>,
        x: &'a Expr,
    ) -> Option<(Constant, Option<ConstantType<'a>>)> {
        Writer::for_site(self, site)
            .check_constant(site.iota, None, site.file, x)
            .ok()
            .flatten()
    }

    // go/types.goVal only uses exactly representable floating-point values.
    // An interface switch gives an untyped case its default type without
    // rounding its value. A concrete floating-point switch rounds first.
    pub(in crate::getgo) fn switch_key(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        target: &str,
        dynamic: bool,
    ) -> Option<(MapKey, String)> {
        let (value, _) = self.optional_constant(site, site.x)?;
        if let Constant::Str(bytes) = value {
            let text = Constant::string_diagnostic(&bytes);
            return Some((MapKey::String(bytes), text));
        }
        let Constant::Num(n) = value.clone().converted(Some(target))? else {
            return None;
        };
        if n.float {
            if dynamic
                && let Constant::Num(original) = value
                && !original.compare(&n).is_eq()
            {
                return None;
            }
        } else if i64::try_from(&n.n).is_err() && u64::try_from(&n.n).is_err() {
            return None;
        }
        Some((MapKey::Real(n.reduced_fraction()), n.diagnostic()))
    }

    /// go/types.keyVal after assignment to the map key type. The caller
    /// supplies the defaulted basic type for interface keys and checks
    /// dynamic type identity separately.
    pub(in crate::getgo) fn map_key(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        target: &str,
    ) -> Option<(MapKey, String)> {
        let (pkg, file, iota, x) = (site.pkg, site.file, site.iota, site.x);
        let mut writer = Writer::for_site(self, site);
        writer.require_constant = false;
        let mut origin = None;
        let (value, _) = writer.evaluate_origin(
            Scope { pkg, file },
            x,
            iota,
            &mut BTreeSet::new(),
            &mut origin,
        )?;
        if writer.render_error.is_some() {
            return None;
        }
        let real_key = |n: &Number| {
            let (num, den) = n.reduced_fraction();
            if den == IBig::ONE && i64::try_from(&num).is_err() && u64::try_from(&num).is_err() {
                MapKey::LargeInteger(origin.unwrap_or((std::ptr::from_ref(x), iota)))
            } else {
                MapKey::Real((num, den))
            }
        };
        match value.converted(Some(target))? {
            Constant::Bool(b) if target == "bool" => Some((MapKey::Bool(b), b.to_string())),
            Constant::Str(bytes) if target == "string" => {
                let text = Constant::string_diagnostic(&bytes);
                Some((MapKey::String(bytes), text))
            }
            Constant::Num(n) if super::numeric(target) => {
                if !matches!(target, "float32" | "float64") {
                    let bits = self.target.basic(target)?.size? * 8;
                    if !n.representable(bits, target.starts_with("int") || target == "rune") {
                        return None;
                    }
                }
                Some((real_key(&n), n.diagnostic()))
            }
            v @ Constant::Complex(..) if matches!(target, "complex64" | "complex128") => {
                let text = v.diagnostic().1;
                let (re, im) = v.parts()?;
                let key = if im.n == IBig::ZERO {
                    real_key(&re)
                } else {
                    MapKey::Complex(re.reduced_fraction(), im.reduced_fraction())
                };
                Some((key, text))
            }
            _ => None,
        }
    }

    pub(in crate::getgo) fn negative_shift_count(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        x: &Expr,
    ) -> Option<bool> {
        let (v, _) = self.optional_constant(site, x)?;
        Some(
            v.integer()
                && matches!(v, Constant::Num(n) | Constant::Complex(n, _) if n.n < IBig::ZERO),
        )
    }

    pub(in crate::getgo) fn integer_constant(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        x: &Expr,
    ) -> bool {
        matches!(self.optional_constant(site,x), Some((v, _)) if v.integer())
    }

    pub(in crate::getgo) fn zero_constant(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        x: &Expr,
    ) -> bool {
        matches!(self.optional_constant(site,x), Some((v, _)) if v.is_zero())
    }

    pub(in crate::getgo) fn real_constant(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        x: &Expr,
    ) -> bool {
        matches!(self.optional_constant(site,x), Some((Constant::Complex(_, im), _)) if im.n == IBig::ZERO)
    }

    pub(in crate::getgo) fn preferred_constant(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        name: &str,
        a: &Expr,
        b: &Expr,
    ) -> bool {
        let val = |x| self.optional_constant(site, x).map(|(v, _)| v);
        matches!((val(a), val(b)), (Some(left), Some(right)) if right.preferred_to(&left, name))
    }

    // A runtime operand has no constant value. A malformed constant
    // expression retains its own diagnostic even in a runtime call.
    pub(in crate::getgo) fn is_constant(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        inherited: Option<token::Pos>,
        x: &Expr,
    ) -> Result<bool, ConstantError> {
        Ok(Writer::for_site(self, site)
            .check_constant(site.iota, inherited, site.file, x)?
            .is_some())
    }

    pub(in crate::getgo) fn local_constant<'a>(
        &'a self,
        site: &crate::getgo::check::Ty<'a>,
        untyped: Option<&'static str>,
        typ: Option<&'a Expr>,
    ) -> Option<LocalConstant<'a>> {
        let mut writer = Writer::for_site(self, site);
        let scope = Scope {
            pkg: site.pkg,
            file: site.file,
        };
        let Some((mut value, mut ty)) =
            writer.evaluate(scope, site.x, site.iota, &mut BTreeSet::new())
        else {
            return matches!(
                writer.constant_failure,
                Some(ConstantFailure::Overflow(_) | ConstantFailure::UnknownBinding)
            )
            .then_some(LocalConstant {
                untyped: untyped.filter(|_| typ.is_none()),
                value: None,
            });
        };
        if let Some(t) = typ {
            let target = writer.conversion_type(scope, t)?;
            value = writer.convert(scope, site.x, value, ty, target, Conversion::Implicit)?;
            ty = Some(target);
        }
        Some(LocalConstant {
            untyped: untyped.filter(|_| typ.is_none()),
            value: Some(std::rc::Rc::new((value, ty))),
        })
    }

    pub(in crate::getgo) fn string_length(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        x: &Expr,
    ) -> Option<u64> {
        let mut writer = Writer::for_site(self, site);
        writer.require_constant = false;
        let scope = Scope {
            pkg: site.pkg,
            file: site.file,
        };
        let value = writer.evaluate(scope, x, site.iota, &mut BTreeSet::new());
        writer.string_length(value)
    }

    pub(in crate::getgo) fn literal_length(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        elts: &[Expr],
    ) -> Option<u64> {
        Writer::for_site(self, site).inferred_length(
            Scope {
                pkg: site.pkg,
                file: site.file,
            },
            elts,
            site.iota,
            &mut BTreeSet::new(),
        )
    }

    // Unlike an array length, a make size may be a nonconstant integer.
    // The caller checks such operands by type.
    pub(in crate::getgo) fn bound_constant(
        &self,
        bound: Bound,
        site: &crate::getgo::check::Ty<'_>,
        iota: usize,
        inherited: Option<token::Pos>,
        x: &Expr,
    ) -> Result<Option<u64>, ConstantError> {
        let (pkg, file) = (site.pkg, site.file);
        if bound == Bound::Index
            && matches!(x.unparen(), Expr::Ident(n) if n.name == "nil" && pkg.value_decl("nil").is_none())
        {
            return Err(format!(
                "{}: cannot convert nil to type int",
                file.positions
                    .position(inherited.unwrap_or_else(|| x.pos()))
            )
            .into());
        }
        let Some((v, typ)) =
            Writer::for_site(self, site).check_constant(iota, inherited, file, x)?
        else {
            return Ok(None);
        };
        self.checked_bound(file, x, &v, typ, bound, Some(site))
            .map(|n| u64::try_from(n).expect("non-negative index"))
            .map(Some)
            .map_err(|msg| {
                format!(
                    "{}: {msg}",
                    file.positions
                        .position(inherited.unwrap_or_else(|| x.pos()))
                )
                .into()
            })
    }

    // The builtin checker has already reported errors in the expression.
    // Only unsafe.Add accepts a signed offset, including a negative constant.
    pub(in crate::getgo) fn length_constant(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        x: &Expr,
        allow_negative: bool,
    ) -> Option<Result<i64, String>> {
        let (v, typ) = self.optional_constant(site, x)?;
        let bound = if allow_negative {
            Bound::Offset
        } else {
            Bound::Length
        };
        Some(self.checked_bound(site.file, x, &v, typ, bound, None))
    }

    fn checked_bound(
        &self,
        file: &crate::getgo::File,
        x: &Expr,
        constant: &Constant,
        typ: Option<ConstantType<'_>>,
        bound: Bound,
        site: Option<&crate::getgo::check::Ty<'_>>,
    ) -> Result<i64, String> {
        let base = typ.and_then(|t| t.basic(self));
        let number = match constant {
            Constant::Num(n) if !matches!(base, Some("float32" | "float64")) => Some(n),
            Constant::Complex(re, im) if typ.is_none() && im.n == IBig::ZERO => Some(re),
            _ => None,
        };
        let integer = number.cloned().and_then(Number::into_integer);
        let fits = integer
            .as_ref()
            .and_then(|n| i64::try_from(n).ok())
            .filter(|&n| self.target.word_bits() == 64 || i32::try_from(n).is_ok());
        if let Some(size) = fits
            && (size >= 0 || bound == Bound::Offset)
        {
            return Ok(size);
        }

        let source = file.operand_text(x);
        let (kind, value) = constant.operand_diagnostic(typ, || site?.at(x).untyped_kind());
        let desc = constant_description(self, typ, kind, &value, &source);
        if bound == Bound::Array {
            return Err(if matches!(kind, "int" | "rune") {
                format!("invalid array length {source} ({desc})")
            } else {
                format!("array length {source} ({desc}) must be integer")
            });
        }

        // go/types.isValidIndex converts untyped constants to int first.
        // For typed constants the integer and sign checks precede overflow.
        if typ.is_none() && fits.is_none() {
            return Err(match kind {
                "float" | "complex" => format!("{source} ({desc}) truncated to int"),
                "int" | "rune" => format!("{source} ({desc}) overflows int"),
                _ => format!("cannot convert {source} ({desc}) to type int"),
            });
        }
        let what = if bound == Bound::Index {
            "index"
        } else {
            "length"
        };
        let error = |desc: &str, reason: &str| {
            format!("invalid argument: {what} {source} ({desc}) {reason}")
        };
        let Some(n) = integer else {
            return Err(error(&desc, "must be integer"));
        };
        if n < IBig::ZERO && bound != Bound::Offset {
            let desc = if typ.is_some() {
                desc
            } else if n.to_string() == source {
                "constant of type int".into()
            } else {
                format!("constant {n} of type int")
            };
            return Err(error(&desc, "must not be negative"));
        }
        Err(error(&desc, "overflows int"))
    }

    // Use the same exact arithmetic for inferred arguments as for declared
    // constants. Only untyped constants undergo implicit numeric conversion.
    pub(in crate::getgo) fn argument_constant(
        &self,
        site: &crate::getgo::check::Ty<'_>,
        x: &Expr,
        target: Option<&str>,
    ) -> Option<(String, Option<&'static str>)> {
        let writer = Writer::for_site(self, site);
        let (v, _) = match writer.check_constant(site.iota, None, site.file, x) {
            Ok(value) => value?,
            Err(err) if err.unknown => {
                return Some(("unknown".into(), None));
            }
            Err(_) => return None,
        };
        let (kind, text) = v.diagnostic();
        let reason = target.and_then(|name| {
            if matches!(name, "float32" | "float64" | "complex64" | "complex128") {
                return v.converted(Some(name)).is_none().then_some(" (overflows)");
            }
            let bits = self.target.basic(name)?.size? * 8;
            let signed = name.starts_with("int") || name == "rune";
            let fits = match v {
                Constant::Num(n) => n.representable(bits, signed),
                Constant::Complex(re, im) => im.n == IBig::ZERO && re.representable(bits, signed),
                _ => return None,
            };
            (!fits).then_some(if matches!(kind, "float" | "complex") {
                " (truncated)"
            } else {
                " (overflows)"
            })
        });
        Some((text, reason))
    }

    pub(in crate::getgo) fn numeric_assignment_error(
        &self,
        target: &str,
        kind: &str,
        source: &str,
    ) -> Option<(String, &'static str)> {
        let bits = self.target.basic(target)?.size? * 8;
        let floating = matches!(target, "float32" | "float64");
        let reason = if !floating && kind == "float" {
            " (truncated)"
        } else {
            " (overflows)"
        };
        let n = match kind {
            "rune" => Number::rune(source)?,
            "float" => {
                let text = source.replace('_', "").to_ascii_lowercase();
                let (coeff, scale, hex, f) = Number::float_parts(&text)?;
                let exp = f.e + 512;
                // Check extreme exponents without constructing a huge power.
                if f.m != dashu_int::UBig::ZERO && !(-1074..=1024).contains(&exp) {
                    if exp < i64::from(i32::MIN)
                        || (exp < 0 && floating && exp != i64::from(i32::MIN))
                    {
                        return None;
                    }
                    return Some((extreme_float(&f, false), reason));
                }
                Number::from_parts(coeff, scale, hex, f)?
            }
            _ => Number::literal(source, false)?,
        };
        if n.exceeds_precision() {
            return None;
        }
        if floating {
            if n.rounded(u32::try_from(bits).ok()?).is_some() {
                return None;
            }
        } else if n.representable(bits, target.starts_with("int") || target == "rune") {
            return None;
        }
        Some((n.diagnostic(), reason))
    }
}

impl<'a> Writer<'a> {
    // go/types.overflow limits each untyped integer result to 512 bits.
    fn check_precision(&mut self, s: Scope<'_>, x: &Expr, value: &Constant) -> Option<()> {
        if let Constant::Num(n) = value
            && n.exceeds_precision()
        {
            let (pos, operation) = match x {
                Expr::Binary { op, op_pos, .. } => (
                    *op_pos,
                    match op {
                        Token::Add => "addition ",
                        Token::Sub => "subtraction ",
                        Token::Xor => "bitwise XOR ",
                        Token::Mul => "multiplication ",
                        Token::Shl => "shift ",
                        _ => "",
                    },
                ),
                Expr::Unary {
                    op: Token::Xor,
                    op_pos,
                    ..
                } => (*op_pos, "bitwise complement "),
                _ => (x.pos(), ""),
            };
            self.constant_failure = Some(ConstantFailure::Overflow(std::ptr::from_ref(x)));
            self.render_error = Some(format!(
                "{}: constant {operation}overflow",
                self.constant_position(s, pos)
            ));
            return None;
        }
        Some(())
    }

    fn shift_count(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        v: &Constant,
        t: Option<ConstantType<'a>>,
    ) -> Option<Constant> {
        // go/types permits shifts large enough for the smallest float64.
        const SHIFT_BOUND: u32 = 1023 - 1 + 52;
        let count = v.clone().converted(Some("int"));
        let negative = matches!(&count, Some(Constant::Num(n)) if n.n < IBig::ZERO);
        if !negative && matches!(&count, Some(Constant::Num(n)) if n.n <= IBig::from(SHIFT_BOUND)) {
            return count;
        }
        if !negative && t.is_none() {
            self.convert(
                s,
                x,
                v.clone(),
                None,
                ConstantType::Builtin("uint"),
                Conversion::Implicit,
            )?;
        }
        let source = s.file.operand_text(x);
        let reason = if negative { "negative" } else { "invalid" };
        let (kind, text) = v.operand_diagnostic(t, || self.checked_type(s, x).untyped_kind());
        self.render_error = Some(format!(
            "{}: invalid operation: {reason} shift count {source} ({})",
            self.constant_position(s, x.pos()),
            constant_description(self.e, t, kind, &text, &source)
        ));
        None
    }

    // Go associates binary chains to the left. Fold from the first
    // operand so long generated strings need no recursion per addition.
    fn binary_chain(
        &mut self,
        s: Scope<'a>,
        mut expr: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<(Constant, Option<ConstantType<'a>>)> {
        let mut chain = Vec::new();
        while let Expr::Binary { x, op, y, .. } = expr {
            chain.push((expr, x, op, y));
            expr = x;
        }
        let first = self.evaluate(s, expr, i, seen)?;
        chain
            .into_iter()
            .rev()
            .try_fold(first, |(mut left, t), (call, x, op, y)| {
                let (mut right, u) = self.evaluate(s, y, i, seen)?;
                let shift = matches!(op, Token::Shl | Token::Shr);
                let mut typ = if shift { t } else { t.or(u) };
                if shift {
                    if !left.integer() {
                        let source = s.file.operand_text(x);
                        self.render_error = Some(format!(
                            "{}: invalid operation: shifted operand {source} ({}) must be integer",
                            self.constant_position(s, x.pos()),
                            left.description(self.e, t, &source)
                        ));
                        return None;
                    }
                    if t.is_none() {
                        left = left.converted(Some("int"))?;
                    }
                    right = self.shift_count(s, y, &right, u)?;
                } else if let Some(target) = typ {
                    if let (Some(a), Some(b)) = (t, u)
                        && a.identity(self) != b.identity(self)
                    {
                        self.render_error = Some(format!(
                            "{}: invalid operation: {} (mismatched types {} and {})",
                            self.constant_position(s, x.pos()),
                            s.file.operand_text(call),
                            a.name(),
                            b.name()
                        ));
                        return None;
                    }
                    if t.is_none() {
                        left = self.convert(s, x, left, None, target, Conversion::Implicit)?;
                    }
                    if u.is_none() {
                        right = self.convert(s, y, right, None, target, Conversion::Implicit)?;
                    }
                }
                if matches!(op, Token::Quo | Token::Rem) && right.is_zero() {
                    self.render_error = Some(format!(
                        "{}: invalid operation: division by zero",
                        self.constant_position(s, y.pos())
                    ));
                    return None;
                }
                if matches!(
                    op,
                    Token::Eql | Token::Neq | Token::Lss | Token::Gtr | Token::Leq | Token::Geq
                ) {
                    typ = None;
                }
                let mut val = left.binary(*op, right)?;
                if let Some(target) = typ {
                    val = self.convert(s, call, val, typ, target, Conversion::Implicit)?;
                } else {
                    self.check_precision(s, call, &val)?;
                }
                Some((val, typ))
            })
    }
}
