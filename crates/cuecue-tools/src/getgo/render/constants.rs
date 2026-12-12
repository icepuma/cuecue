//! Evaluate Go constants before writing their exact values into the schema.
use super::{BTreeSet, Decl, Expr, Scope, Spec, Writer, basic, def, exported, quote, token::Token};
use crate::go::strconv;
use dashu_int::{IBig, ops::Gcd};
use std::fmt::Write as _;

struct Number {
    n: IBig,
    d: IBig,
    float: bool,
}

impl Number {
    fn int(n: impl Into<IBig>) -> Self {
        Self {
            n: n.into(),
            d: IBig::ONE,
            float: false,
        }
    }
    fn literal(raw: &str, float: bool) -> Option<Self> {
        const PREC: u32 = 512;
        const MAX_EXP: i64 = 4 << 10;
        let text = raw.replace('_', "").to_ascii_lowercase();
        if !float {
            let radix = if text.starts_with('0') { 8 } else { 10 };
            return Some(Self::int(
                IBig::from_str_with_radix_default(&text, radix).ok()?.0,
            ));
        }
        let hex = text.starts_with("0x");
        let text = text.strip_prefix("0x").unwrap_or(&text);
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
        let f = cuecue_num::binary::BigFloat::scaled(coefficient.clone(), scale, hex, PREC);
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
    fn binary(self, op: Token, y: Self) -> Option<Self> {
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
            Token::Shl | Token::Shr => {
                let shift = usize::try_from(c).ok()?;
                // go/types shiftBound, enough for the smallest float64.
                if shift > 1023 - 1 + 52 {
                    return None;
                }
                (
                    if op == Token::Shl {
                        a << shift
                    } else {
                        a >> shift
                    },
                    b,
                )
            }
            _ => return None,
        };
        Some(Self { n, d, float })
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

enum Constant {
    Num(Number),
    Str(Vec<u8>),
    Bool(bool),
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

impl Constant {
    fn binary(self, op: Token, y: Self) -> Option<Self> {
        match (self, y) {
            (Self::Num(x), Self::Num(y)) => {
                if matches!(
                    op,
                    Token::Eql | Token::Neq | Token::Lss | Token::Gtr | Token::Leq | Token::Geq
                ) {
                    let diff = x.binary(Token::Sub, y)?;
                    return compare(&(diff.n * diff.d), op, &IBig::ZERO);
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
    pub(super) fn enums(&mut self, scope: Scope<'a>, name: &str, typ: &'a Expr) {
        if !exported(name) {
            return;
        }
        let mut members = Vec::new();
        for f in &self.pkg.files {
            for d in &f.ast.decls {
                let Decl::Gen {
                    tok: Token::Const,
                    specs,
                    ..
                } = d
                else {
                    continue;
                };
                let mut belongs = false;
                for spec in specs {
                    let Spec::Value {
                        names, typ, values, ..
                    } = spec
                    else {
                        continue;
                    };
                    if !values.is_empty() {
                        belongs = typ.as_ref().and_then(basic) == Some(name);
                    }
                    if belongs {
                        members.extend(
                            names
                                .iter()
                                .map(|n| n.name.as_str())
                                .filter(|n| *n != "_" && !self.excluded(self.pkg, n)),
                        );
                    }
                }
            }
        }
        if members.is_empty() {
            return;
        }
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

    pub(super) fn constant(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Result<(String, Option<String>), String> {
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
                return Ok((lit.value.clone(), None));
            }
        }
        let (v, typ) = self.evaluate(s, x, i, seen).ok_or_else(|| {
            format!(
                "{}: cannot evaluate Go constant {}",
                s.file.positions.position(x.pos()),
                s.file.text(x)
            )
        })?;
        let mut value = match v {
            Constant::Bool(b) => return Ok((b.to_string(), typ)),
            Constant::Str(b) => {
                let mut value = std::str::from_utf8(&b)
                    .map_or_else(|_| cuecue_syntax::literal::quote_bytes(&b, None), quote);
                if let Expr::BasicLit(lit) = x
                    && value != lit.value
                    && !lit.value.contains('\n')
                {
                    let _ = write!(value, " // {}", lit.value);
                }
                return Ok((value, typ));
            }
            Constant::Num(num) => num.show(),
        };
        if let Expr::BasicLit(lit) = x
            && !value.contains('/')
        {
            if lit.kind == Token::Char {
                let _ = write!(value, " // {}", lit.value);
            } else if lit.kind == Token::Int
                && lit.value.starts_with('0')
                && lit.value.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
            {
                value = format!("0o{}", &lit.value[1..]);
            } else if !lit.value.starts_with("0x") || lit.kind == Token::Int {
                value.clone_from(&lit.value);
            }
        }
        Ok((value, typ))
    }

    fn evaluate(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<(Constant, Option<String>)> {
        use Constant::{Bool, Num, Str};
        match x {
            Expr::BasicLit(lit) => {
                let val = match lit.kind {
                    Token::String => Str(strconv::unquote(lit.value.as_bytes())?),
                    Token::Char => {
                        let b = strconv::unquote(lit.value.as_bytes())?;
                        Num(Number::int(if b.len() == 1 {
                            u32::from(b[0])
                        } else {
                            u32::from(std::str::from_utf8(&b).ok()?.chars().next()?)
                        }))
                    }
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
                    (Num(mut n), op) => {
                        n.n = match op {
                            Token::Sub => -n.n,
                            Token::Xor => !n.n,
                            Token::Add => n.n,
                            _ => return None,
                        };
                        Num(n)
                    }
                    _ => return None,
                };
                Some((val, t))
            }
            Expr::Binary { x, op, y, .. } => {
                let (left, t) = self.evaluate(s, x, i, seen)?;
                let (right, u) = self.evaluate(s, y, i, seen)?;
                let val = left.binary(*op, right)?;
                let typ = if matches!(val, Bool(_)) {
                    None
                } else {
                    t.or(u)
                };
                Some((val, typ))
            }
            Expr::Ident(_) | Expr::Selector { .. } => {
                let (p, name) = match x {
                    Expr::Ident(n) => (s.pkg, n.name.as_str()),
                    _ => s.named(self.e, x)?,
                };
                if !seen.insert((&p.import_path, name)) {
                    return None;
                }
                for file in &p.files {
                    let owner = Scope { pkg: p, file };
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
                        for (index, spec) in specs.iter().enumerate() {
                            let Spec::Value {
                                names, typ, values, ..
                            } = spec
                            else {
                                continue;
                            };
                            if !values.is_empty() {
                                last = Some((typ, values));
                            }
                            if let Some(j) = names.iter().position(|n| n.name == name) {
                                let (t, vals) = last?;
                                let mut v = self.evaluate(owner, vals.get(j)?, index, seen)?;
                                if let Some(t) = t {
                                    v.1 = self.typ(owner, t);
                                }
                                seen.remove(&(&p.import_path, name));
                                return Some(v);
                            }
                        }
                    }
                }
                None
            }
            Expr::Call { fun, args, .. } if args.len() == 1 => {
                if matches!(basic(fun), Some("len" | "cap")) {
                    let n = self.array_len(s, &args[0], i, seen)?;
                    return Some((Num(Number::int(n)), Some("int".into())));
                }
                if let Expr::Selector { x, sel } = fun.as_ref()
                    && sel.name == "Sizeof"
                    && s.file
                        .imports
                        .get(s.file.text(x))
                        .is_some_and(|p| p == "unsafe")
                {
                    return Some((
                        Num(Number::int(self.sizeof(s, &args[0])?)),
                        Some("uint64".into()),
                    ));
                }
                let (v, _) = self.evaluate(s, &args[0], i, seen)?;
                Some((v, self.typ(s, fun)))
            }
            _ => None,
        }
    }
}

impl<'a> Scope<'a> {
    fn variable(self, x: &Expr) -> Option<(Self, &'a Expr)> {
        let name = basic(x)?;
        for file in &self.pkg.files {
            for d in &file.ast.decls {
                if let Decl::Gen {
                    tok: Token::Var,
                    specs,
                    ..
                } = d
                {
                    for spec in specs {
                        if let Spec::Value {
                            names, typ, values, ..
                        } = spec
                            && let Some(i) = names.iter().position(|n| n.name == name)
                        {
                            return Some((
                                Self { file, ..self },
                                typ.as_ref().or_else(|| values.get(i))?,
                            ));
                        }
                    }
                }
            }
        }
        None
    }
}

impl<'a> Writer<'a> {
    fn integer(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<IBig> {
        let (Constant::Num(n), _) = self.evaluate(s, x, i, seen)? else {
            return None;
        };
        if &n.n % &n.d != IBig::ZERO {
            return None;
        }
        Some(n.n / n.d)
    }

    fn array_len(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        i: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<usize> {
        let (s, x) = s.variable(x).unwrap_or((s, x));
        if let Expr::BasicLit(lit) = x
            && lit.kind == Token::String
        {
            return Some(strconv::unquote(lit.value.as_bytes())?.len());
        }
        let (typ, elts) = if let Expr::CompositeLit {
            typ: Some(t), elts, ..
        } = x
        {
            (t.as_ref(), elts.as_slice())
        } else {
            (x, &[][..])
        };
        let (owner, typ) = s.underlying(self.e, typ);
        let Expr::ArrayType { len: Some(len), .. } = typ else {
            return None;
        };
        if !matches!(len.as_ref(), Expr::Ellipsis { .. }) {
            return usize::try_from(self.integer(owner, len, i, seen)?).ok();
        }
        let mut next = 0usize;
        let mut length = 0;
        for elem in elts {
            if let Expr::KeyValue { key, .. } = elem {
                next = usize::try_from(self.integer(s, key, i, seen)?).ok()?;
            }
            next = next.checked_add(1)?;
            length = length.max(next);
        }
        Some(length)
    }

    fn sizeof(&self, s: Scope<'a>, x: &'a Expr) -> Option<usize> {
        let (s, mut t) = s.variable(x).unwrap_or((s, x));
        if let Expr::Call { fun, .. } = t {
            t = if let Expr::FuncLit { typ, .. } = fun.as_ref() {
                typ.results.as_ref()?.list.first()?.typ.as_ref()?
            } else {
                fun
            };
        }
        let (_, t) = s.underlying(self.e, t);
        let word = std::mem::size_of::<usize>();
        match t {
            Expr::ArrayType { len: None, .. } => Some(3 * word),
            Expr::Star { .. }
            | Expr::FuncType(_)
            | Expr::ChanType { .. }
            | Expr::MapType { .. } => Some(word),
            Expr::InterfaceType { .. } => Some(2 * word),
            _ => match basic(t)? {
                "int8" | "uint8" | "byte" | "bool" => Some(1),
                "int16" | "uint16" => Some(2),
                "int32" | "uint32" | "rune" | "float32" => Some(4),
                "int64" | "uint64" | "float64" | "complex64" => Some(8),
                "complex128" => Some(16),
                "int" | "uint" | "uintptr" => Some(word),
                "string" | "any" => Some(2 * word),
                _ => None,
            },
        }
    }
}

impl super::Extractor<'_> {
    /// Only package-level initializers participate in get go's type checking.
    pub(in crate::getgo) fn check_declarations(&self) -> Result<(), String> {
        let mut errors = Vec::new();
        for pkg in self
            .packages
            .values()
            .filter(|p| !p.standard || !p.dep_only)
        {
            for file in &pkg.files {
                let scope = Scope { pkg, file };
                for d in &file.ast.decls {
                    let Decl::Gen { tok, specs, .. } = d else {
                        continue;
                    };
                    for spec in specs {
                        if let Spec::Type {
                            name, typ, assign, ..
                        } = spec
                        {
                            if *assign != crate::go::token::NO_POS {
                                check_alias(scope, self, &name.name, typ, &mut BTreeSet::new())?;
                            }
                            continue;
                        }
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
                            if target == kind || super::numeric(target) && super::numeric(kind) {
                                continue;
                            }
                            errors.push(format!("{}: cannot use {} (untyped {kind} constant) as {} value in variable declaration",file.positions.position(x.pos()),file.text(x),file.text(typ)));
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

// Go aliases cannot refer back to themselves, even through a pointer.
// A named type ends the expansion and may be recursive.
fn check_alias<'a>(
    s: Scope<'a>,
    e: &'a super::Extractor<'_>,
    name: &'a str,
    t: &'a Expr,
    active: &mut BTreeSet<(&'a str, &'a str)>,
) -> Result<(), String> {
    let key = (s.pkg.import_path.as_str(), name);
    if !active.insert(key) {
        return Err(format!(
            "{}: invalid recursive type {name}",
            s.file.positions.position(t.pos())
        ));
    }
    let mut pending = vec![t];
    while let Some(x) = pending.pop() {
        if let Some((pkg, n)) = s.named(e, x) {
            if let Some((file, expr, true)) = pkg.decl(n) {
                check_alias(Scope { pkg, file }, e, n, expr, active)?;
            }
            continue;
        }
        match x {
            Expr::Star { x, .. }
            | Expr::Paren { x, .. }
            | Expr::ArrayType { elt: x, .. }
            | Expr::ChanType { value: x, .. } => pending.push(x),
            Expr::MapType { key, value, .. } => {
                pending.push(key);
                pending.push(value);
            }
            Expr::StructType { fields, .. }
            | Expr::InterfaceType {
                methods: fields, ..
            } => pending.extend(fields.list.iter().filter_map(|f| f.typ.as_ref())),
            _ => {}
        }
    }
    active.remove(&key);
    Ok(())
}
