//! Evaluate Go constants before writing their exact values into the schema.
mod complex;
mod conversions;
use conversions::Conversion;
mod extrema;
mod layout;
use super::{BTreeSet, Decl, Expr, Scope, Spec, Writer, basic, def, exported, quote, token::Token};
use crate::go::strconv;
use dashu_int::{IBig, ops::Gcd};
use std::fmt::Write as _;

fn go_float(x: f64, precision: i64) -> String {
    cuecue_stdlib::text::strconv::format_float(x, b'g', precision, 64)
        .expect("valid Go float format")
}

#[derive(Clone)]
struct Number {
    n: IBig,
    d: IBig,
    float: bool,
}

struct Operand<'a> {
    expr: &'a Expr,
    typ: Option<ConstantType<'a>>,
    value: Option<Constant>,
    kind: &'static str,
}

impl Operand<'_> {
    fn type_name(&self) -> String {
        self.typ
            .map_or_else(|| format!("untyped {}", self.kind), |t| t.name().to_owned())
    }
}
impl Number {
    fn int(n: impl Into<IBig>) -> Self {
        Self {
            n: n.into(),
            d: IBig::ONE,
            float: false,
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

    fn float_parts(
        text: &str,
    ) -> Option<(dashu_int::UBig, i32, bool, cuecue_num::binary::BigFloat)> {
        let hex = text.starts_with("0x");
        let text = text.strip_prefix("0x").unwrap_or(text);
        let (mantissa, exp) = text
            .split_once(if hex { 'p' } else { 'e' })
            .unwrap_or((text, "0"));
        let places = mantissa.split_once('.').map_or(0, |(_, s)| s.len());
        let coefficient =
            dashu_int::UBig::from_str_radix(&mantissa.replace('.', ""), if hex { 16 } else { 10 })
                .ok()?;
        let scale = exp
            .parse::<i32>()
            .ok()?
            .checked_sub(i32::try_from(places).ok()? * if hex { 4 } else { 1 })?;
        // go/constant.makeFloatFromLiteral keeps exact fractions when
        // smallFloat holds, and otherwise retains the 512-bit binary value.
        let f = cuecue_num::binary::BigFloat::scaled(coefficient.clone(), scale, hex, 512);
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
        scale: i32,
        hex: bool,
        f: cuecue_num::binary::BigFloat,
    ) -> Option<Self> {
        const PREC: u32 = 512;
        const MAX_EXP: i64 = 4 << 10;
        let exp = f.e + i64::from(PREC);
        if exp < i64::from(i32::MIN) || f.m == dashu_int::UBig::ZERO {
            return Some(Self {
                float: true,
                ..Self::int(0)
            });
        }
        if exp > i64::from(i32::MAX) {
            return None;
        }
        let (mut n, base, scale) = if exp.abs() < MAX_EXP {
            (
                IBig::from(coefficient),
                if hex { 2 } else { 10 },
                i64::from(scale),
            )
        } else {
            (IBig::from(f.m), 2, f.e)
        };
        let power = IBig::from(base).pow(usize::try_from(scale.unsigned_abs()).ok()?);
        let d = if scale < 0 {
            power
        } else {
            n *= power;
            IBig::ONE
        };
        Some(Self { n, d, float: true })
    }
    fn into_integer(self) -> Option<IBig> {
        if self.d == IBig::ONE {
            return Some(self.n);
        }
        (&self.n % &self.d == IBig::ZERO).then(|| self.n / self.d)
    }

    fn binary(self, op: Token, y: Self) -> Option<Self> {
        if matches!(op, Token::Shl | Token::Shr) {
            let shift = usize::try_from(y.into_integer()?).ok()?;
            // go/types shiftBound, enough for the smallest float64.
            if shift > 1023 - 1 + 52 {
                return None;
            }
            let n = self.into_integer()?;
            return Some(Self::int(if op == Token::Shl {
                n << shift
            } else {
                n >> shift
            }));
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
        Some(Self { n, d, float })
    }
    fn representable(&self, bits: u64, signed: bool) -> Result<(), &'static str> {
        if &self.n % &self.d != IBig::ZERO {
            return Err("truncated to");
        }
        let n = &self.n / &self.d;
        let limit =
            IBig::ONE << usize::try_from(bits - u64::from(signed)).expect("Go integer width");
        if n >= limit || if signed { n < -limit } else { n < IBig::ZERO } {
            return Err("overflows");
        }
        Ok(())
    }

    fn rounded(&self, width: u32) -> Option<cuecue_num::binary::BigFloat> {
        use dashu_int::ops::UnsignedAbs;
        cuecue_num::binary::BigFloat::ieee_ratio(
            (&self.n).unsigned_abs(),
            (&self.d).unsigned_abs(),
            width,
        )
    }

    fn diagnostic(&self) -> String {
        if !self.float {
            return self.show();
        }
        let x = self.n.to_f64().value() / self.d.to_f64().value();
        // go/constant.floatVal.String uses six digits unless rounding
        // would hide a fractional part.
        let text = go_float(x, 6);
        if !text.contains('.') && &self.n % &self.d != IBig::ZERO {
            go_float(x, -1)
        } else {
            text
        }
    }

    fn show(&self) -> String {
        let gcd = IBig::from((&self.n).gcd(&self.d));
        let gcd = if self.d < IBig::ZERO { -gcd } else { gcd };
        let n = &self.n / &gcd;
        let d = &self.d / gcd;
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
    Builtin(&'static str),
    Declared(Scope<'a>, &'a Expr),
}

impl<'a> ConstantType<'a> {
    fn name(self) -> &'a str {
        match self {
            Self::Declared(scope, x) => scope.file.text(x),
            Self::Builtin(name) => name,
        }
    }

    fn basic(self, e: &'a super::Extractor<'_>) -> Option<&'a str> {
        match self {
            Self::Builtin(name) => Some(name),
            Self::Declared(scope, expr) => basic(scope.underlying(e, expr).1.unparen()),
        }
    }

    pub(super) fn render(self, writer: &mut Writer<'a>) -> Option<String> {
        match self {
            Self::Builtin("uintptr") => Some("uint64".into()),
            Self::Builtin(name) => Some(name.into()),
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
    typ: Option<ConstantType<'_>>,
    kind: &str,
    value: &str,
    source: &str,
) -> String {
    if let Some(t) = typ {
        format!("constant {value} of type {}", t.name())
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
                        let (value, ty) = self.constant(scope, x, i, declared)?;
                        // Only an explicit initializer has a source spelling.
                        // A repeated const inherits the expression, not its comment.
                        if let Some(Expr::BasicLit(lit)) = values.get(j)
                            && value != lit.value
                            && (matches!(lit.kind, Token::String | Token::Char)
                                || lit.kind == Token::Float && !value.contains('/'))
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
    ) -> Result<(String, Option<ConstantType<'a>>), String> {
        // A whole decimal literal keeps its spelling. Avoid materializing
        // all the decimal digits when a large exponent only adds zeros.
        if let Expr::BasicLit(lit) = x
            && lit.kind == Token::Float
            && !lit.value.starts_with("0x")
            && !lit.value.starts_with("0X")
        {
            let raw = lit.value.replace('_', "");
            let (m, e) = raw.split_once(['e', 'E']).unwrap_or((&raw, "0"));
            let places = m
                .split_once('.')
                .map_or(0, |(_, f)| f.trim_end_matches('0').len());
            if e.parse::<usize>().is_ok_and(|n| n >= places) {
                return Ok((lit.value.clone(), declared));
            }
        }
        let (v, typ) = self
            .evaluate(s, x, i, &mut BTreeSet::new())
            .and_then(|(v, t)| {
                Some((
                    v.converted(declared.and_then(|t| t.basic(self.e)))?,
                    declared.or(t),
                ))
            })
            .ok_or_else(|| {
                if let Some(err) = self.constant_error.take() {
                    return err;
                }
                format!(
                    "{}: cannot evaluate Go constant {}",
                    s.file.positions.position(x.pos()),
                    s.file.text(x)
                )
            })?;
        let mut value = match v {
            Constant::Bool(b) => return Ok((b.to_string(), typ)),
            Constant::Str(b) => {
                let value = std::str::from_utf8(&b)
                    .map_or_else(|_| cuecue_syntax::literal::quote_bytes(&b, None), quote);
                return Ok((value, typ));
            }
            Constant::Num(num) => num.show(),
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
        if let Expr::BasicLit(lit) = x
            && lit.kind == Token::Int
            && !value.contains('/')
        {
            if lit.value.starts_with('0')
                && lit.value.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
            {
                value = format!("0o{}", &lit.value[1..]);
            } else {
                value.clone_from(&lit.value);
            }
        }
        Ok((value, typ))
    }

    fn complement(&self, n: Number, typ: Option<ConstantType<'a>>) -> Option<Number> {
        let value = n.into_integer()?;
        let Some(name @ ("byte" | "uint" | "uintptr" | "uint8" | "uint16" | "uint32" | "uint64")) =
            typ.and_then(|t| t.basic(self.e))
        else {
            return Some(Number::int(!value));
        };
        let bits = usize::try_from(self.e.target.basic(name)?.size * 8).ok()?;
        Some(Number::int(((IBig::ONE << bits) - IBig::ONE) ^ value))
    }

    fn argument(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<Operand<'a>> {
        let (value, typ) = if let Some((value, t)) = self.evaluate(s, x, i, seen) {
            (Some(value), t)
        } else {
            let typ = match x.unparen() {
                Expr::Ident(n) => {
                    let v = s.pkg.value_decl(&n.name)?;
                    Some(ConstantType::Declared(
                        Scope {
                            pkg: s.pkg,
                            file: v.file,
                        },
                        v.typ?,
                    ))
                }
                Expr::CompositeLit { typ: Some(t), .. } => Some(ConstantType::Declared(s, t)),
                _ => return None,
            };
            (None, typ)
        };
        let kind = match &value {
            Some(Constant::Bool(_)) => "bool",
            Some(Constant::Str(_)) => "string",
            Some(Constant::Num(n)) if n.float => "float",
            Some(Constant::Num(_)) if matches!(x.unparen(),Expr::BasicLit(l) if l.kind==Token::Char) => {
                "rune"
            }
            Some(Constant::Num(_)) => "int",
            Some(Constant::Complex(..)) => "complex",
            None => match typ?.basic(self.e) {
                Some("complex64" | "complex128") => "complex",
                Some("string") => "string",
                Some("float32" | "float64") => "float",
                Some(n) if super::numeric(n) => "int",
                _ => "other",
            },
        };
        Some(Operand {
            expr: x,
            typ,
            value,
            kind,
        })
    }

    fn evaluate(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<(Constant, Option<ConstantType<'a>>)> {
        use Constant::{Bool, Num, Str};
        match x {
            Expr::BasicLit(lit) => {
                let val = match lit.kind {
                    Token::String => Str(strconv::unquote(lit.value.as_bytes())?),
                    Token::Char => Num(Number::rune(&lit.value)?),
                    Token::Imag => Constant::imaginary(&lit.value)?,

                    _ => Num(Number::literal(&lit.value, lit.kind == Token::Float)?),
                };
                Some((val, None))
            }
            Expr::Ident(n) if n.name == "iota" => Some((Num(Number::int(i)), None)),
            Expr::Ident(n) if matches!(n.name.as_str(), "true" | "false") => {
                Some((Bool(n.name == "true"), None))
            }
            Expr::Paren { x, .. } => self.evaluate(s, x, i, seen),
            Expr::Unary { x, op, .. } => {
                let (v, t) = self.evaluate(s, x, i, seen)?;
                let val = match (v, op) {
                    (Bool(b), Token::Not) => Bool(!b),
                    (v @ Constant::Complex(..), Token::Add) => v,
                    (Constant::Complex(mut re, mut im), Token::Sub) => {
                        re.n = -re.n;
                        im.n = -im.n;
                        Constant::Complex(re, im)
                    }
                    (Num(n), Token::Xor) => Num(self.complement(n, t)?),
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
                Some((val, t))
            }
            Expr::Binary { .. } => self.binary_chain(s, x, i, seen),
            Expr::Ident(_) | Expr::Selector { .. } => {
                let (p, name) = match x {
                    Expr::Ident(n) => (s.pkg, n.name.as_str()),
                    _ => s.named(self.e, x)?,
                };
                let decl = p.value_decl(name)?;
                let key = (p.import_path.as_str(), name);
                if decl.token != Token::Const || !seen.insert(key) {
                    return None;
                }
                let owner = Scope {
                    pkg: p,
                    file: decl.file,
                };
                let value = self.evaluate(owner, decl.initializer?, decl.index, seen);
                seen.remove(&key);
                let (v, t) = value?;
                let typ = decl.typ.map(|x| ConstantType::Declared(owner, x)).or(t);
                Some((v.converted(typ.and_then(|t| t.basic(self.e)))?, typ))
            }
            Expr::Call { fun, .. }
                if matches!(s.pkg.builtin(fun), Some("complex" | "real" | "imag")) =>
            {
                self.complex_call(s, x, i, seen)
            }
            Expr::Call { fun, .. } if matches!(s.pkg.builtin(fun), Some("min" | "max")) => {
                self.extremum(s, x, i, seen)
            }
            Expr::Call { fun, args, .. } if args.len() == 1 => {
                if matches!(s.pkg.builtin(fun), Some("len" | "cap")) {
                    let n = self.measure(s, x, basic(fun.unparen())?, i, seen)?;
                    return Some((Num(Number::int(n)), Some(ConstantType::Builtin("int"))));
                }
                if let Some(op) = layout::operation(s, fun) {
                    let value = self.measure(s, &args[0], op, i, seen)?;
                    return Some((
                        Num(Number::int(value)),
                        Some(ConstantType::Builtin("uintptr")),
                    ));
                }
                let typ = ConstantType::Declared(s, fun.unparen());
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
    index: usize,
    pub(in crate::getgo) typ: Option<&'a Expr>,
    pub(in crate::getgo) initializer: Option<&'a Expr>,
    pub(in crate::getgo) result_index: Option<usize>,
}

impl crate::getgo::Package {
    // A package declaration takes precedence over the universe block.
    // Methods have their own namespace and cannot shadow a builtin here.
    pub(in crate::getgo) fn builtin<'b>(&self, fun: &'b Expr) -> Option<&'b str> {
        let name = basic(fun.unparen())?;
        if !matches!(
            name,
            "min"
                | "max"
                | "len"
                | "cap"
                | "copy"
                | "append"
                | "make"
                | "new"
                | "real"
                | "imag"
                | "complex"
        ) {
            return None;
        }
        if self
            .files
            .iter()
            .flat_map(|f| &f.ast.decls)
            .flat_map(crate::getgo::check::package_names)
            .any(|n| n.name == name)
        {
            return None;
        }
        Some(name)
    }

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
        let Some((constant, typ)) = self.evaluate(s, x, i, seen) else {
            self.constant_error.get_or_insert_with(|| {
                format!(
                    "{}: invalid array length {}",
                    s.file.positions.position(x.pos()),
                    s.file.expression(x)
                )
            });
            return None;
        };
        match self.e.checked_bound(s.file, x, &constant, typ, keyed) {
            Ok(value) => Some(value),
            Err(msg) => {
                self.constant_error = Some(msg);
                None
            }
        }
    }
}

impl super::Extractor<'_> {
    // Runtime expressions are legal in variable initializers. An invalid
    // constant still has to report its original diagnostic.
    fn optional_constant<'a>(
        &'a self,
        pkg: &'a crate::getgo::Package,
        file: &'a crate::getgo::File,
        x: &'a Expr,
    ) -> Result<Option<(Constant, Option<ConstantType<'a>>)>, String> {
        let mut writer = Writer::empty_for(self, pkg);
        writer.require_constant = false;
        let value = writer.evaluate(Scope { pkg, file }, x, 0, &mut BTreeSet::new());
        writer.constant_error.map_or(Ok(value), Err)
    }

    // A conversion to a basic type is checked with exact arithmetic.
    // Other conversions require the source and target types instead.
    pub(in crate::getgo) fn constant_conversion(
        &self,
        pkg: &crate::getgo::Package,
        file: &crate::getgo::File,
        call: &Expr,
    ) -> Result<bool, String> {
        Ok(self.optional_constant(pkg, file, call)?.is_some())
    }

    // Unlike an array length, a make size may be a nonconstant integer.
    // The caller checks such operands by type.
    pub(in crate::getgo) fn index_constant(
        &self,
        pkg: &crate::getgo::Package,
        file: &crate::getgo::File,
        x: &Expr,
    ) -> Result<Option<u64>, String> {
        if matches!(x.unparen(), Expr::Ident(n) if n.name == "nil" && pkg.value_decl("nil").is_none())
        {
            return Err(format!(
                "{}: cannot convert nil to type int",
                file.positions.position(x.pos())
            ));
        }
        self.optional_constant(pkg, file, x)?
            .map(|(v, typ)| self.checked_bound(file, x, &v, typ, true))
            .transpose()
    }

    fn checked_bound(
        &self,
        file: &crate::getgo::File,
        x: &Expr,
        constant: &Constant,
        typ: Option<ConstantType<'_>>,
        keyed: bool,
    ) -> Result<u64, String> {
        let base = typ.and_then(|t| t.basic(self));
        let number = match constant {
            Constant::Num(n) if !matches!(base, Some("float32" | "float64")) => Some(n),
            Constant::Complex(re, im) if typ.is_none() && im.n == IBig::ZERO => Some(re),
            _ => None,
        };
        let integer = number.filter(|n| &n.n % &n.d == IBig::ZERO);
        let fits = integer.filter(|n| n.representable(self.target.word().size * 8, true).is_ok());
        if let Some(n) = fits
            && let Ok(size) = u64::try_from(&n.n / &n.d)
        {
            return Ok(size);
        }

        let source = file.expression(x);
        let pos = file.positions.position(x.pos());
        let (kind, value) = constant.diagnostic();
        let desc = match (typ, base) {
            (Some(t), Some(name)) if t.name() != name => {
                format!("constant {value} of {name} type {}", t.name())
            }
            _ => constant_description(typ, kind, &value, &source),
        };
        if !keyed {
            return Err(if integer.is_some() {
                format!("{pos}: invalid array length {source} ({desc})")
            } else {
                format!("{pos}: array length {source} ({desc}) must be integer")
            });
        }

        // go/types.isValidIndex converts untyped constants to int first.
        // For typed constants the integer and sign checks precede overflow.
        if typ.is_none() && fits.is_none() {
            return Err(match kind {
                "float" | "complex" => format!("{pos}: {source} ({desc}) truncated to int"),
                "int" => format!("{pos}: {source} ({desc}) overflows int"),
                _ => format!("{pos}: cannot convert {source} ({desc}) to type int"),
            });
        }
        let error = |desc: &str, reason: &str| {
            format!("{pos}: invalid argument: index {source} ({desc}) {reason}")
        };
        let Some(n) = integer else {
            return Err(error(&desc, "must be integer"));
        };
        let n = &n.n / &n.d;
        if n < IBig::ZERO {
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
        pkg: &crate::getgo::Package,
        file: &crate::getgo::File,
        x: &Expr,
        target: Option<&str>,
    ) -> Option<(String, Option<&'static str>)> {
        let mut writer = Writer::empty_for(self, pkg);
        let (v, _) = writer.evaluate(Scope { pkg, file }, x, 0, &mut BTreeSet::new())?;
        let (kind, text) = v.diagnostic();
        let reason = target.and_then(|name| {
            if matches!(name, "float32" | "float64" | "complex64" | "complex128") {
                return v.converted(Some(name)).is_none().then_some(" (overflows)");
            }
            let bits = self.target.basic(name)?.size * 8;
            let signed = name.starts_with("int") || name == "rune";
            let fits = match v {
                Constant::Num(n) => n.representable(bits, signed).is_ok(),
                Constant::Complex(re, im) => {
                    im.n == IBig::ZERO && re.representable(bits, signed).is_ok()
                }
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
        let bits = self.target.basic(target)?.size * 8;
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
                    if exp < i64::from(i32::MIN) || (exp < 0 && floating) {
                        return None;
                    }
                    // go/constant.floatVal.String outside the float64 range.
                    let decimal = f64::from(i32::try_from(exp).ok()?) * std::f64::consts::LOG10_2;
                    let mut e = decimal.trunc();
                    let mut m = f.m.to_f64().value() * 2f64.powi(-512) * 10f64.powf(decimal - e);
                    if m < 1.0 - 0.5e-6 {
                        m *= 10.0;
                        e -= 1.0;
                    } else if m >= 10.0 {
                        m /= 10.0;
                        e += 1.0;
                    }
                    return Some((format!("{}e{e:+.0}", go_float(m, 6)), reason));
                }
                Number::from_parts(coeff, scale, hex, f)?
            }
            _ => Number::literal(source, false)?,
        };
        if floating {
            if n.rounded(u32::try_from(bits).ok()?).is_some() {
                return None;
            }
        } else if n
            .representable(bits, target.starts_with("int") || target == "rune")
            .is_ok()
        {
            return None;
        }
        Some((n.diagnostic(), reason))
    }

    /// Only package-level initializers participate in get go's type checking.
    pub(in crate::getgo) fn check_declarations(&self) -> Result<(), String> {
        let mut errors = Vec::new();
        for pkg in self
            .packages
            .values()
            .filter(|p| !p.standard || !p.dep_only)
        {
            self.check_scopes(pkg, &mut errors);
            for file in &pkg.files {
                let scope = Scope { pkg, file };
                for d in &file.ast.decls {
                    let Decl::Gen { tok, specs, .. } = d else {
                        continue;
                    };
                    for spec in specs {
                        if !matches!(tok, Token::Var | Token::Const) {
                            continue;
                        }
                        let Spec::Value {
                            typ: Some(typ),
                            values,
                            ..
                        } = spec
                        else {
                            continue;
                        };
                        let Some(target) = basic(scope.underlying(self, typ).1) else {
                            continue;
                        };
                        if !super::numeric(target) && !matches!(target, "bool" | "string") {
                            continue;
                        }
                        for x in values {
                            let kind = match x {
                                Expr::BasicLit(l) => match l.kind {
                                    Token::String => "string",
                                    Token::Int => "int",
                                    Token::Float => "float",
                                    Token::Char => "rune",
                                    _ => continue,
                                },
                                Expr::Ident(n) if matches!(n.name.as_str(), "true" | "false") => {
                                    "bool"
                                }
                                _ => continue,
                            };
                            if target == kind {
                                continue;
                            }
                            let source = file.text(x);
                            let (value, reason) = if super::numeric(target)
                                && matches!(kind, "int" | "float" | "rune")
                            {
                                let Some(error) =
                                    self.numeric_assignment_error(target, kind, source)
                                else {
                                    continue;
                                };
                                error
                            } else {
                                (source.to_owned(), "")
                            };
                            let desc = constant_description(None, kind, &value, source);
                            let decl = if *tok == Token::Const {
                                "constant"
                            } else {
                                "variable"
                            };
                            errors.push(format!("{}: cannot use {source} ({desc}) as {} value in {decl} declaration{reason}",file.positions.position(x.pos()),file.text(typ)));
                        }
                    }
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }
}

impl<'a> Writer<'a> {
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
                        let source = s.file.expression(x);
                        self.constant_error = Some(format!(
                            "{}: invalid operation: shifted operand {source} ({}) must be integer",
                            s.file.positions.position(x.pos()),
                            left.description(t, &source)
                        ));
                        return None;
                    }
                    if t.is_none() {
                        left = left.converted(Some("int"))?;
                    }
                    if u.is_none() {
                        right = self.convert(
                            s,
                            y,
                            right,
                            None,
                            ConstantType::Builtin("uint"),
                            Conversion::Implicit,
                        )?;
                    }
                } else if let Some(target) = typ {
                    if let (Some(a), Some(b)) = (t, u)
                        && a.identity(self.e) != b.identity(self.e)
                    {
                        self.constant_error = Some(format!(
                            "{}: invalid operation: {} (mismatched types {} and {})",
                            s.file.positions.position(x.pos()),
                            s.file.expression(call),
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
                    self.constant_error = Some(format!(
                        "{}: invalid operation: division by zero",
                        s.file.positions.position(y.pos())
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
                }
                Some((val, typ))
            })
    }
}
