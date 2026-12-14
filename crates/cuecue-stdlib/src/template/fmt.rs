//! Go's `fmt` printing (`Sprint`, `Sprintln`, `Sprintf`) over template values (Go 1.27 `fmt`).
//!
//! An argument is an `any`: `None` is a nil interface.

use dashu_int::IBig;

use super::ReferenceField;
use super::strconv;
use super::unicode::decode_rune;
use super::unicode::is_print;
use super::value::{Data, Go, Object};

mod format;

pub(crate) type Arg<'a> = Option<Go<'a>>;

const LDIGITS: &[u8; 17] = b"0123456789abcdefx";
const UDIGITS: &[u8; 17] = b"0123456789ABCDEFX";

#[derive(Debug, Default, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)] // mirrors Go's fmtFlags
struct Flags {
    wid_present: bool,
    prec_present: bool,
    minus: bool,
    plus: bool,
    sharp: bool,
    space: bool,
    zero: bool,
    plus_v: bool,
    sharp_v: bool,
}

type Fields<'a> = dyn Fn(usize, usize) -> Option<Vec<ReferenceField<'a>>> + 'a;

#[derive(Default)]
struct Printer<'a> {
    fields: Option<&'a Fields<'a>>,
    buf: Vec<u8>,
    f: Flags,
    wid: i64,
    prec: i64,
    reordered: bool,
    good_arg_num: bool,
    erroring: bool,
}

/// `fmt.Sprint`.
pub(crate) fn sprint(args: &[Arg<'_>]) -> Vec<u8> {
    let mut p = Printer::default();
    let mut prev_string = false;
    for (i, arg) in args.iter().enumerate() {
        let is_string = matches!(arg, Some(Go::Str(_, _)));
        if i > 0 && !is_string && !prev_string {
            p.buf.push(b' ');
        }
        p.print_arg(arg.as_ref(), 'v');
        prev_string = is_string;
    }
    p.buf
}

/// `fmt.Sprintln`.
pub(crate) fn sprintln(args: &[Arg<'_>]) -> Vec<u8> {
    let mut p = Printer::default();
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            p.buf.push(b' ');
        }
        p.print_arg(arg.as_ref(), 'v');
    }
    p.buf.push(b'\n');
    p.buf
}

/// `fmt.Sprintf`.
pub(crate) fn sprintf(format: &[u8], args: &[Arg<'_>]) -> Vec<u8> {
    sprintf_with_fields(format, args, &|_, _| None)
}

pub(super) fn sprintf_with_fields<'a>(
    format: &[u8],
    args: &[Arg<'_>],
    fields: &'a Fields<'a>,
) -> Vec<u8> {
    let mut p = Printer {
        fields: Some(fields),
        ..Printer::default()
    };
    p.do_printf(format, args);
    p.buf
}

/// `fmt.Sprintf("%s"/"%v", …)` of a single value, as used for error messages.
pub(crate) fn sprint_verb(verb: char, arg: Option<&Go<'_>>) -> String {
    let mut p = Printer::default();
    p.print_arg(arg, verb);
    String::from_utf8_lossy(&p.buf).into_owned()
}

fn rune_count(s: &[u8]) -> i64 {
    let mut n = 0;
    let mut i = 0;
    while i < s.len() {
        i += decode_rune(&s[i..]).1;
        n += 1;
    }
    n
}

fn push_rune(buf: &mut Vec<u8>, r: u32) {
    let c = char::from_u32(r).unwrap_or('\u{FFFD}');
    let mut tmp = [0u8; 4];
    buf.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
}

fn too_large(x: i64) -> bool {
    !(-1_000_000..=1_000_000).contains(&x)
}

fn parsenum(s: &[u8], start: usize, end: usize) -> (i64, bool, usize) {
    if start >= end {
        return (0, false, end);
    }
    let mut num = 0;
    let mut isnum = false;
    let mut i = start;
    while i < end && s[i].is_ascii_digit() {
        if too_large(num) {
            return (0, false, end);
        }
        num = num * 10 + i64::from(s[i] - b'0');
        isnum = true;
        i += 1;
    }
    (num, isnum, i)
}

impl Printer<'_> {
    fn reference_fields(&mut self, fields: &[ReferenceField<'_>]) {
        for (i, field) in fields.iter().enumerate() {
            if i != 0 {
                self.buf.push(b' ');
            }
            match field {
                ReferenceField::Nil => self.pad(b"<nil>"),
                ReferenceField::Pointer(v) => {
                    self.fmt0x64(std::ptr::from_ref(*v).addr() as u64, !self.f.sharp);
                }
                ReferenceField::Int(i) => self.print_value(&Go::Int(*i), 'v', 1),
                ReferenceField::Bool(b) => self.print_value(&Go::Bool(*b), 'v', 1),
                ReferenceField::List(items) => {
                    self.buf.push(b'[');
                    self.reference_fields(items);
                    self.buf.push(b']');
                }
            }
        }
    }

    fn bad_verb(&mut self, arg: Option<&Go<'_>>, verb: char) {
        self.erroring = true;
        self.buf.extend_from_slice(b"%!");
        push_rune(&mut self.buf, u32::from(verb));
        self.buf.push(b'(');
        match arg {
            Some(g) => {
                self.buf.extend_from_slice(g.type_name().as_bytes());
                self.buf.push(b'=');
                self.print_arg(Some(g), 'v');
            }
            None => self.buf.extend_from_slice(b"<nil>"),
        }
        self.buf.push(b')');
        self.erroring = false;
    }

    fn fmt_bool(&mut self, g: &Go<'_>, v: bool, verb: char) {
        match verb {
            't' | 'v' => self.fmt_boolean(v),
            _ => self.bad_verb(Some(g), verb),
        }
    }

    fn fmt0x64(&mut self, v: u64, leading0x: bool) {
        let sharp = self.f.sharp;
        self.f.sharp = leading0x;
        self.fmt_integer(v, 16, false, 'v', LDIGITS);
        self.f.sharp = sharp;
    }

    fn fmt_int(&mut self, g: &Go<'_>, v: u64, is_signed: bool, verb: char) {
        match verb {
            'v' => {
                if self.f.sharp_v && !is_signed {
                    self.fmt0x64(v, true);
                } else {
                    self.fmt_integer(v, 10, is_signed, verb, LDIGITS);
                }
            }
            'd' => self.fmt_integer(v, 10, is_signed, verb, LDIGITS),
            'b' => self.fmt_integer(v, 2, is_signed, verb, LDIGITS),
            'o' | 'O' => self.fmt_integer(v, 8, is_signed, verb, LDIGITS),
            'x' => self.fmt_integer(v, 16, is_signed, verb, LDIGITS),
            'X' => self.fmt_integer(v, 16, is_signed, verb, UDIGITS),
            'c' => self.fmt_c(v),
            'q' => self.fmt_qc(v),
            'U' => self.fmt_unicode(v),
            _ => self.bad_verb(Some(g), verb),
        }
    }

    fn fmt_float(&mut self, g: &Go<'_>, v: f64, verb: char) {
        match verb {
            'v' => self.fmt_float_raw(v, 'g', -1),
            'b' | 'g' | 'G' | 'x' | 'X' => self.fmt_float_raw(v, verb, -1),
            'f' | 'e' | 'E' => self.fmt_float_raw(v, verb, 6),
            'F' => self.fmt_float_raw(v, 'f', 6),
            _ => self.bad_verb(Some(g), verb),
        }
    }

    fn fmt_complex(&mut self, g: &Go<'_>, re: f64, im: f64, verb: char) {
        match verb {
            'v' | 'b' | 'g' | 'G' | 'x' | 'X' | 'f' | 'F' | 'e' | 'E' => {
                let old_plus = self.f.plus;
                self.buf.push(b'(');
                self.fmt_float(g, re, verb);
                self.f.plus = true;
                self.fmt_float(g, im, verb);
                self.buf.extend_from_slice(b"i)");
                self.f.plus = old_plus;
            }
            _ => self.bad_verb(Some(g), verb),
        }
    }

    fn fmt_string(&mut self, g: &Go<'_>, v: &[u8], verb: char) {
        match verb {
            'v' => {
                if self.f.sharp_v {
                    self.fmt_q(v);
                } else {
                    self.fmt_s(v);
                }
            }
            's' => self.fmt_s(v),
            'x' => self.fmt_sbx(v, LDIGITS),
            'X' => self.fmt_sbx(v, UDIGITS),
            'q' => self.fmt_q(v),
            _ => self.bad_verb(Some(g), verb),
        }
    }

    fn fmt_bytes(&mut self, v: &[u8], verb: char, type_string: &str) {
        match verb {
            'v' | 'd' => {
                if self.f.sharp_v {
                    self.buf.extend_from_slice(type_string.as_bytes());
                    self.buf.push(b'{');
                    for (i, &c) in v.iter().enumerate() {
                        if i > 0 {
                            self.buf.extend_from_slice(b", ");
                        }
                        self.fmt0x64(u64::from(c), true);
                    }
                    self.buf.push(b'}');
                } else {
                    self.buf.push(b'[');
                    for (i, &c) in v.iter().enumerate() {
                        if i > 0 {
                            self.buf.push(b' ');
                        }
                        self.fmt_integer(u64::from(c), 10, false, verb, LDIGITS);
                    }
                    self.buf.push(b']');
                }
            }
            's' => self.fmt_s(v),
            'x' => self.fmt_sbx(v, LDIGITS),
            'X' => self.fmt_sbx(v, UDIGITS),
            'q' => self.fmt_q(v),
            _ => {
                // printValue of a []uint8: element-wise.
                if self.f.sharp_v {
                    self.buf.extend_from_slice(b"[]uint8{");
                } else {
                    self.buf.push(b'[');
                }
                for (i, &c) in v.iter().enumerate() {
                    if i > 0 {
                        self.buf
                            .extend_from_slice(if self.f.sharp_v { b", " } else { b" " });
                    }
                    self.print_value(&Go::Uint8(c), verb, 1);
                }
                self.buf.push(if self.f.sharp_v { b'}' } else { b']' });
            }
        }
    }

    /// Go's `fmtPointer`. Slices use the start of their backing data.
    fn fmt_pointer(&mut self, g: &Go<'_>, verb: char) {
        let u = match g {
            Go::List(v) => v.as_ptr().addr(),
            Go::Bytes(v) => v.as_ptr().addr(),
            Go::Map(v, ..) => std::ptr::from_ref(*v).addr(),
            Go::Object(v) if v.integer.is_none() => std::sync::Arc::as_ptr(v).addr(),
            Go::Big(v) => std::ptr::from_ref(*v).addr(),
            Go::Reference(_, value, ..) => std::ptr::from_ref(*value).addr(),
            _ => {
                self.bad_verb(Some(g), verb);
                return;
            }
        } as u64;
        match verb {
            'v' if self.f.sharp_v => {
                self.buf.push(b'(');
                self.buf.extend_from_slice(g.type_name().as_bytes());
                self.buf.extend_from_slice(b")(");
                self.fmt0x64(u, true);
                self.buf.push(b')');
            }
            'v' | 'p' => self.fmt0x64(u, !self.f.sharp),
            'b' | 'o' | 'd' | 'x' | 'X' => self.fmt_int(g, u, false, verb),
            _ => self.bad_verb(Some(g), verb),
        }
    }

    fn print_arg(&mut self, arg: Option<&Go<'_>>, verb: char) {
        // A nil interface has no dynamic type. A typed nil pointer still does.
        let Some(g) =
            arg.filter(|g| !matches!(g, Go::Object(o) if o.nil && !o.name.starts_with('*')))
        else {
            match verb {
                'T' | 'v' => self.pad(b"<nil>"),
                _ => self.bad_verb(None, verb),
            }
            return;
        };
        match verb {
            'T' => {
                self.fmt_s(g.type_name().as_bytes());
                return;
            }
            'p' => {
                self.fmt_pointer(g, 'p');
                return;
            }
            _ => {}
        }
        match g {
            // `%w` is only valid in `Errorf`; `handleMethods` rejects it for composite values.
            Go::List(_) | Go::Map(..) | Go::Big(_) | Go::Stringer(..)
                if verb == 'w' && !self.erroring =>
            {
                self.bad_verb(Some(g), verb);
            }
            Go::Bytes(b) => self.fmt_bytes(b, verb, "[]byte"),
            Go::Big(b) if !self.erroring => self.format_big(b, verb),
            _ => self.print_value(g, verb, 0),
        }
    }

    fn print_value(&mut self, g: &Go<'_>, verb: char, depth: usize) {
        match g {
            Go::Bool(b) => self.fmt_bool(g, *b, verb),
            Go::Int(i) | Go::Int64(i) => self.fmt_int(g, i.cast_unsigned(), true, verb),
            Go::Uint8(u) => self.fmt_int(g, u64::from(*u), false, verb),
            Go::Float(f) => self.fmt_float(g, *f, verb),
            Go::Complex(re, im) => self.fmt_complex(g, *re, *im, verb),
            Go::Str(s, _) => self.fmt_string(g, s, verb),
            Go::Bytes(b) => match verb {
                's' | 'q' | 'x' | 'X' => self.fmt_bytes(b, verb, "[]uint8"),
                _ => self.fmt_bytes_value(b, verb, depth),
            },
            Go::Map(m, _, nil) => {
                if self.f.sharp_v {
                    self.buf.extend_from_slice(g.type_name().as_bytes());
                    if *nil {
                        self.buf.extend_from_slice(b"(nil)");
                        return;
                    }
                    self.buf.push(b'{');
                } else {
                    self.buf.extend_from_slice(b"map[");
                }
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        self.buf
                            .extend_from_slice(if self.f.sharp_v { b", " } else { b" " });
                    }
                    self.print_value(&Go::Str(k.as_bytes().into(), "string"), verb, depth + 1);
                    self.buf.push(b':');
                    self.print_elem(v, verb, depth + 1);
                }
                self.buf.push(if self.f.sharp_v { b'}' } else { b']' });
            }
            Go::List(l) if l.nil && g.type_name() == "[]uint8" => {
                if self.f.sharp_v {
                    self.buf.extend_from_slice(b"[]byte(nil)");
                } else {
                    self.fmt_bytes(&[], verb, "[]byte");
                }
            }
            Go::List(l) => {
                if self.f.sharp_v {
                    self.buf.extend_from_slice(g.type_name().as_bytes());
                    if l.nil {
                        self.buf.extend_from_slice(b"(nil)");
                        return;
                    }
                    self.buf.push(b'{');
                } else {
                    self.buf.push(b'[');
                }
                for (i, v) in l.iter().enumerate() {
                    if i > 0 {
                        self.buf
                            .extend_from_slice(if self.f.sharp_v { b", " } else { b" " });
                    }
                    self.print_elem(v, verb, depth + 1);
                }
                self.buf.push(if self.f.sharp_v { b'}' } else { b']' });
            }
            Go::Object(o) => self.fmt_object(o, verb, depth),
            Go::Stringer(index, s) => self.fmt_stringer(g, *index, s, verb),
            Go::Reference(_, _, arg, field) if depth == 0 && self.erroring => {
                if let Some(fields) = self.fields.and_then(|get| get(*arg, *field)) {
                    self.buf.extend_from_slice(b"&{");
                    self.reference_fields(&fields);
                    self.buf.push(b'}');
                } else {
                    self.fmt_pointer(g, verb);
                }
            }
            Go::Big(b) if depth == 0 => {
                self.buf.push(b'&');
                self.buf.extend_from_slice(big_struct(b).as_bytes());
            }
            Go::Big(b) if !self.erroring => self.format_big(b, verb),
            Go::Big(_) | Go::Reference(..) => self.fmt_pointer(g, verb),
        }
    }

    fn fmt_stringer(&mut self, g: &Go<'_>, index: usize, s: &super::StringArg<'_>, verb: char) {
        if !self.erroring && !self.f.sharp_v && matches!(verb, 'v' | 's' | 'x' | 'X' | 'q') {
            self.fmt_string(g, s.text, verb);
            return;
        }
        if self.f.sharp_v {
            self.buf.extend_from_slice(s.name.as_bytes());
        }
        self.buf.push(b'{');
        for (i, &(field, name, target)) in s.fields.iter().enumerate() {
            if i != 0 {
                self.buf
                    .extend_from_slice(if self.f.sharp_v { b", " } else { b" " });
            }
            if self.f.plus_v || self.f.sharp_v {
                self.buf.extend_from_slice(field.as_bytes());
                self.buf.push(b':');
            }
            self.fmt_pointer(&Go::Reference(name, target, index, i), verb);
        }
        self.buf.push(b'}');
    }

    fn fmt_object(&mut self, o: &std::sync::Arc<Object>, verb: char, depth: usize) {
        let g = &Go::Object(o);
        let rendered = o.render.map(|f| f(o));
        if o.nil {
            self.buf.extend_from_slice(b"<nil>");
        } else if let Some(text) = rendered.as_ref().or(o.display.as_ref())
            && !self.erroring
            && !self.f.sharp_v
            && matches!(verb, 'v' | 's' | 'x' | 'X' | 'q')
        {
            // Go only calls String for verbs that accept a string.
            self.fmt_string(g, text.as_bytes(), verb);
        } else if let Some(i) = o.integer_value() {
            self.fmt_int(g, i.cast_unsigned(), true, verb);
        } else if depth > 0 && o.name.starts_with('*') {
            self.fmt_pointer(g, verb);
        } else {
            if o.name.starts_with('*') {
                self.buf.push(b'&');
            }
            if self.f.sharp_v {
                self.buf
                    .extend_from_slice(o.name.trim_start_matches('*').as_bytes());
            }
            self.buf.push(b'{');
            for (i, (name, field)) in o.fields.iter().enumerate() {
                if i > 0 {
                    self.buf
                        .extend_from_slice(if self.f.sharp_v { b", " } else { b" " });
                }
                if self.f.plus_v || self.f.sharp_v {
                    self.buf.extend_from_slice(name.as_bytes());
                    self.buf.push(b':');
                }
                // A field with a bound getter may have changed since the
                // object was created. Format the same value a selector sees.
                let current = o.methods.iter().find_map(|(key, m)| match m {
                    super::Method::Bound([], f) if key == name => f(o, &[]).ok(),
                    _ => None,
                });
                self.print_elem(current.as_ref().unwrap_or(field), verb, depth + 1);
            }
            self.buf.push(b'}');
        }
    }

    /// `printValue` of a `[]uint8` reflect value for verbs other than `s q x X`.
    fn fmt_bytes_value(&mut self, b: &[u8], verb: char, depth: usize) {
        if self.f.sharp_v {
            self.buf.extend_from_slice(b"[]uint8{");
        } else {
            self.buf.push(b'[');
        }
        for (i, &c) in b.iter().enumerate() {
            if i > 0 {
                self.buf
                    .extend_from_slice(if self.f.sharp_v { b", " } else { b" " });
            }
            self.print_value(&Go::Uint8(c), verb, depth + 1);
        }
        self.buf.push(if self.f.sharp_v { b'}' } else { b']' });
    }

    /// `printValue` of an `interface{}` element of a list or map.
    fn print_elem(&mut self, d: &Data, verb: char, depth: usize) {
        match Go::of(d) {
            None => {
                if self.f.sharp_v {
                    self.buf.extend_from_slice(b"interface {}(nil)");
                } else {
                    self.buf.extend_from_slice(b"<nil>");
                }
            }
            Some(g) => self.print_value(&g, verb, depth + 1),
        }
    }

    /// `(*big.Int).Format`.
    fn format_big(&mut self, x: &IBig, verb: char) {
        let base = match verb {
            'b' => 2,
            'o' | 'O' => 8,
            'd' | 's' | 'v' => 10,
            'x' | 'X' => 16,
            _ => {
                self.buf.extend_from_slice(b"%!");
                push_rune(&mut self.buf, u32::from(verb));
                self.buf
                    .extend_from_slice(format!("(big.Int={x})").as_bytes());
                return;
            }
        };
        let neg = x.sign() == dashu_int::Sign::Negative;
        let sign: &[u8] = if neg {
            b"-"
        } else if self.f.plus || self.f.plus_v {
            b"+"
        } else if self.f.space {
            b" "
        } else {
            b""
        };
        let sharp = self.f.sharp || self.f.sharp_v;
        let mut prefix: &[u8] = b"";
        if sharp {
            prefix = match verb {
                'b' => b"0b",
                'o' => b"0",
                'x' => b"0x",
                'X' => b"0X",
                _ => b"",
            };
        }
        if verb == 'O' {
            prefix = b"0o";
        }
        let text = x.in_radix(base).to_string();
        let mut digits = text.trim_start_matches('-').as_bytes().to_vec();
        if verb == 'X' {
            digits.make_ascii_uppercase();
        }
        let digits_len = i64::try_from(digits.len()).unwrap_or(i64::MAX);
        let (mut left, mut zeros, mut right) = (0, 0, 0);
        if self.f.prec_present {
            if digits_len < self.prec {
                zeros = self.prec - digits_len;
            } else if digits == b"0" && self.prec == 0 {
                return;
            }
        }
        let length = i64::try_from(sign.len() + prefix.len()).unwrap_or(0) + zeros + digits_len;
        if self.f.wid_present && length < self.wid {
            let d = self.wid - length;
            if self.f.minus {
                right = d;
            } else if self.f.zero && !self.f.prec_present {
                zeros = d;
            } else {
                left = d;
            }
        }
        let n = |x: i64| usize::try_from(x).unwrap_or(0);
        self.buf.extend(std::iter::repeat_n(b' ', n(left)));
        self.buf.extend_from_slice(sign);
        self.buf.extend_from_slice(prefix);
        self.buf.extend(std::iter::repeat_n(b'0', n(zeros)));
        self.buf.extend_from_slice(&digits);
        self.buf.extend(std::iter::repeat_n(b' ', n(right)));
    }

    // ---- doPrintf ----

    fn int_from_arg(args: &[Arg<'_>], arg_num: usize) -> (i64, bool, usize) {
        let mut new_arg_num = arg_num;
        let (mut num, mut is_int) = (0, false);
        if arg_num < args.len() {
            match &args[arg_num] {
                Some(Go::Int(i) | Go::Int64(i)) => {
                    num = *i;
                    is_int = true;
                }
                Some(Go::Object(o)) if let Some(i) = o.integer_value() => {
                    num = i;
                    is_int = true;
                }
                Some(Go::Uint8(u)) => {
                    num = i64::from(*u);
                    is_int = true;
                }
                _ => {}
            }
            new_arg_num = arg_num + 1;
            if too_large(num) {
                num = 0;
                is_int = false;
            }
        }
        (num, is_int, new_arg_num)
    }

    fn parse_arg_number(format: &[u8]) -> (i64, usize, bool) {
        if format.len() < 3 {
            return (0, 1, false);
        }
        for i in 1..format.len() {
            if format[i] == b']' {
                let (width, ok, newi) = parsenum(format, 1, i);
                if !ok || newi != i {
                    return (0, i + 1, false);
                }
                return (width - 1, i + 1, true);
            }
        }
        (0, 1, false)
    }

    fn arg_number(
        &mut self,
        arg_num: usize,
        format: &[u8],
        i: usize,
        num_args: usize,
    ) -> (usize, usize, bool) {
        if format.len() <= i || format[i] != b'[' {
            return (arg_num, i, false);
        }
        self.reordered = true;
        let (index, wid, ok) = Self::parse_arg_number(&format[i..]);
        if ok
            && let Ok(index) = usize::try_from(index)
            && index < num_args
        {
            return (index, i + wid, true);
        }
        self.good_arg_num = false;
        (arg_num, i + wid, ok)
    }

    #[allow(clippy::too_many_lines)]
    fn do_printf(&mut self, format: &[u8], a: &[Arg<'_>]) {
        let end = format.len();
        let mut arg_num = 0;
        let mut after_index;
        self.reordered = false;
        let mut i = 0;
        'format_loop: while i < end {
            self.good_arg_num = true;
            let lasti = i;
            while i < end && format[i] != b'%' {
                i += 1;
            }
            if i > lasti {
                self.buf.extend_from_slice(&format[lasti..i]);
            }
            if i >= end {
                break;
            }
            i += 1;
            self.clearflags();
            while i < end {
                let c = format[i];
                match c {
                    b'#' => self.f.sharp = true,
                    b'0' => self.f.zero = true,
                    b'+' => self.f.plus = true,
                    b'-' => self.f.minus = true,
                    b' ' => self.f.space = true,
                    _ => {
                        if c.is_ascii_lowercase() && arg_num < a.len() {
                            if c == b'v' || c == b'w' {
                                self.f.sharp_v = self.f.sharp;
                                self.f.sharp = false;
                                self.f.plus_v = self.f.plus;
                                self.f.plus = false;
                            }
                            self.print_arg(a[arg_num].as_ref(), char::from(c));
                            arg_num += 1;
                            i += 1;
                            continue 'format_loop;
                        }
                        break;
                    }
                }
                i += 1;
            }
            (arg_num, i, after_index) = self.arg_number(arg_num, format, i, a.len());
            if i < end && format[i] == b'*' {
                i += 1;
                (self.wid, self.f.wid_present, arg_num) = Self::int_from_arg(a, arg_num);
                if !self.f.wid_present {
                    self.buf.extend_from_slice(b"%!(BADWIDTH)");
                }
                if self.wid < 0 {
                    self.wid = -self.wid;
                    self.f.minus = true;
                    self.f.zero = false;
                }
                after_index = false;
            } else {
                (self.wid, self.f.wid_present, i) = parsenum(format, i, end);
                if after_index && self.f.wid_present {
                    self.good_arg_num = false;
                }
            }
            if i + 1 < end && format[i] == b'.' {
                i += 1;
                if after_index {
                    self.good_arg_num = false;
                }
                (arg_num, i, after_index) = self.arg_number(arg_num, format, i, a.len());
                if i < end && format[i] == b'*' {
                    i += 1;
                    (self.prec, self.f.prec_present, arg_num) = Self::int_from_arg(a, arg_num);
                    if self.prec < 0 {
                        self.prec = 0;
                        self.f.prec_present = false;
                    }
                    if !self.f.prec_present {
                        self.buf.extend_from_slice(b"%!(BADPREC)");
                    }
                    after_index = false;
                } else {
                    (self.prec, self.f.prec_present, i) = parsenum(format, i, end);
                    if !self.f.prec_present {
                        self.prec = 0;
                        self.f.prec_present = true;
                    }
                }
            }
            if !after_index {
                (arg_num, i, _) = self.arg_number(arg_num, format, i, a.len());
            }
            if i >= end {
                self.buf.extend_from_slice(b"%!(NOVERB)");
                break;
            }
            let (verb, size) = decode_rune(&format[i..]);
            let verb = char::from_u32(verb).unwrap_or('\u{FFFD}');
            i += size;
            if verb == '%' {
                self.buf.push(b'%');
            } else if !self.good_arg_num {
                self.buf.extend_from_slice(b"%!");
                push_rune(&mut self.buf, u32::from(verb));
                self.buf.extend_from_slice(b"(BADINDEX)");
            } else if arg_num >= a.len() {
                self.buf.extend_from_slice(b"%!");
                push_rune(&mut self.buf, u32::from(verb));
                self.buf.extend_from_slice(b"(MISSING)");
            } else {
                if verb == 'v' || verb == 'w' {
                    self.f.sharp_v = self.f.sharp;
                    self.f.sharp = false;
                    self.f.plus_v = self.f.plus;
                    self.f.plus = false;
                }
                self.print_arg(a[arg_num].as_ref(), verb);
                arg_num += 1;
            }
        }
        if !self.reordered && arg_num < a.len() {
            self.clearflags();
            self.buf.extend_from_slice(b"%!(EXTRA ");
            for (i, arg) in a[arg_num..].iter().enumerate() {
                if i > 0 {
                    self.buf.extend_from_slice(b", ");
                }
                match arg {
                    None => self.buf.extend_from_slice(b"<nil>"),
                    Some(g) => {
                        self.buf.extend_from_slice(g.type_name().as_bytes());
                        self.buf.push(b'=');
                        self.print_arg(Some(g), 'v');
                    }
                }
            }
            self.buf.push(b')');
        }
    }
}

/// `%v` of the `big.Int` struct a `*big.Int` points to.
pub(crate) fn big_struct(b: &dashu_int::IBig) -> String {
    let neg = b.sign() == dashu_int::Sign::Negative;
    let words: Vec<String> = b
        .unsigned_abs_words()
        .iter()
        .map(ToString::to_string)
        .collect();
    format!("{{{neg} [{}]}}", words.join(" "))
}

trait Words {
    fn unsigned_abs_words(&self) -> Vec<u64>;
}

impl Words for dashu_int::IBig {
    fn unsigned_abs_words(&self) -> Vec<u64> {
        let text = self.in_radix(16).to_string();
        let hex = text.trim_start_matches('-');
        if hex == "0" {
            return Vec::new();
        }
        let bytes = hex.as_bytes();
        bytes
            .rchunks(16)
            .map(|c| u64::from_str_radix(std::str::from_utf8(c).unwrap_or("0"), 16).unwrap_or(0))
            .collect()
    }
}
