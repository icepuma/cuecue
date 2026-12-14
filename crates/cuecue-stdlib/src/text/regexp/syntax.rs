//! A port of Go's `regexp/syntax` parser (Perl flags, as `regexp.Compile` uses them). It
//! reports Go's errors verbatim and translates the pattern into an equivalent `regex` crate
//! pattern with explicit semantics: ASCII `\d \s \w \b`, Go's flag scoping, and unnamed capture
//! groups (Go's names are kept separately, since Go allows names `regex` rejects).

use super::tables::{NEW_SCRIPTS, UNICODE_CLASSES};
use crate::StdError;
use std::fmt::Write as _;

/// The translated pattern and Go's `SubexpNames` (index 0 is the whole match, always `""`).
#[derive(Debug)]
pub(super) struct Translated {
    pub(super) pattern: String,
    pub(super) names: Vec<String>,
}

// Go's parse flags that matter here (a byte, inverted wholesale by `(?-…)` like Go does).
const FOLD_CASE: u8 = 1;
const ONE_LINE: u8 = 2;
const DOT_NL: u8 = 4;
const NON_GREEDY: u8 = 8;

const MAX_HEIGHT: usize = 1000;
const MAX_SIZE: i64 = (128 << 20) / 40;

#[derive(Clone, Copy, PartialEq)]
enum Rep {
    Star,
    Plus,
    Quest,
    Range(i32, i32),
}

enum Node {
    Lit(char, bool),
    /// A `regex` class body (`[...]` contents), negation and case folding.
    Class(String, bool, bool),
    AnyNotNl,
    AnyChar,
    BeginLine,
    EndLine,
    BeginText,
    EndText,
    WordBoundary,
    NoWordBoundary,
    Empty,
    Capture(Box<Node>),
    Repeat(Rep, bool, Box<Node>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    // Pseudo-operators that only live on the parse stack.
    LeftParen {
        capture: bool,
        flags: u8,
    },
    Bar,
}

impl Node {
    fn is_pseudo(&self) -> bool {
        matches!(self, Node::LeftParen { .. } | Node::Bar)
    }
}

fn error(code: &str, expr: &str) -> StdError {
    StdError::new(format!("error parsing regexp: {code}: `{expr}`"))
}

const INVALID_ESCAPE: &str = "invalid escape sequence";
const INVALID_CHAR_RANGE: &str = "invalid character class range";

struct Parser<'a> {
    whole: &'a str,
    flags: u8,
    stack: Vec<Node>,
    names: Vec<String>,
}

/// Parses `s` like Go's `regexp.Compile` and translates it.
pub(super) fn translate(s: &str) -> Result<Translated, StdError> {
    let mut p = Parser {
        whole: s,
        flags: ONE_LINE,
        stack: Vec::new(),
        names: vec![String::new()],
    };
    let mut t = s;
    let mut last_repeat = "";
    while let Some(c) = t.chars().next() {
        let mut repeat = "";
        match c {
            '(' => {
                if t[1..].starts_with('?') {
                    t = p.parse_perl_flags(t)?;
                } else {
                    p.names.push(String::new());
                    p.stack.push(Node::LeftParen {
                        capture: true,
                        flags: p.flags,
                    });
                    t = &t[1..];
                }
            }
            '|' => {
                p.concat();
                p.stack.push(Node::Bar);
                t = &t[1..];
            }
            ')' => {
                p.parse_right_paren()?;
                t = &t[1..];
            }
            '^' => {
                p.push(if p.flags & ONE_LINE != 0 {
                    Node::BeginText
                } else {
                    Node::BeginLine
                });
                t = &t[1..];
            }
            '$' => {
                p.push(if p.flags & ONE_LINE != 0 {
                    Node::EndText
                } else {
                    Node::EndLine
                });
                t = &t[1..];
            }
            '.' => {
                p.push(if p.flags & DOT_NL != 0 {
                    Node::AnyChar
                } else {
                    Node::AnyNotNl
                });
                t = &t[1..];
            }
            '[' => t = p.parse_class(t)?,
            '*' | '+' | '?' => {
                let op = match c {
                    '*' => Rep::Star,
                    '+' => Rep::Plus,
                    _ => Rep::Quest,
                };
                let after = p.repeat(op, t, &t[1..], last_repeat)?;
                repeat = t;
                t = after;
            }
            '{' => {
                let Some((min, max, after)) = parse_repeat(t) else {
                    p.literal('{');
                    t = &t[1..];
                    last_repeat = repeat;
                    continue;
                };
                if !(0..=1000).contains(&min) || max > 1000 || (max >= 0 && min > max) {
                    return Err(error("invalid repeat count", &t[..t.len() - after.len()]));
                }
                let after = p.repeat(Rep::Range(min, max), t, after, last_repeat)?;
                repeat = t;
                t = after;
            }
            '\\' => t = p.parse_backslash(t)?,
            c => {
                p.literal(c);
                t = &t[c.len_utf8()..];
            }
        }
        last_repeat = repeat;
    }
    p.finish()
}

impl Parser<'_> {
    /// Completes the parse and checks Go's whole-expression limits.
    fn finish(mut self) -> Result<Translated, StdError> {
        let s = self.whole;
        let p = &mut self;
        p.concat();
        p.alternate();
        if p.stack.len() != 1 {
            return Err(error("missing closing )", s));
        }
        let root = p.stack.pop().unwrap_or(Node::Empty);
        if height(&root) > MAX_HEIGHT {
            return Err(error("expression nests too deeply", s));
        }
        if size(&root) > MAX_SIZE {
            return Err(error("expression too large", s));
        }
        let mut pattern = String::with_capacity(s.len() + 16);
        emit(&root, &mut pattern);
        Ok(Translated {
            pattern,
            names: self.names,
        })
    }
}

/// Go's `parseRepeat`: `{n}`, `{n,}` or `{n,m}`; `None` if `t` is not a repeat (then `{` is a
/// literal).
fn parse_repeat(t: &str) -> Option<(i32, i32, &str)> {
    let s = t.strip_prefix('{')?;
    let (min, s) = parse_int(s)?;
    let (min, max, s) = match s.strip_prefix(',') {
        None => (min, min, s),
        Some(s) if s.starts_with('}') => (min, -1, s),
        Some(s) => {
            let (max, s) = parse_int(s)?;
            // An overflowing maximum makes the repeat invalid.
            (if max < 0 { -1 } else { min }, max, s)
        }
    };
    let rest = s.strip_prefix('}')?;
    Some((min, max, rest))
}

/// Go's `parseInt`: decimal without leading zeros; values >= 1e8 become -1.
fn parse_int(s: &str) -> Option<(i32, &str)> {
    let b = s.as_bytes();
    if !b.first()?.is_ascii_digit() || (b.len() >= 2 && b[0] == b'0' && b[1].is_ascii_digit()) {
        return None;
    }
    let len = b.iter().take_while(|c| c.is_ascii_digit()).count();
    let mut n: i32 = 0;
    for &d in &b[..len] {
        if n >= 100_000_000 {
            n = -1;
            break;
        }
        n = n * 10 + i32::from(d - b'0');
    }
    Some((n, &s[len..]))
}

impl Parser<'_> {
    fn push(&mut self, n: Node) {
        self.stack.push(n);
    }

    fn literal(&mut self, c: char) {
        let fold = self.flags & FOLD_CASE != 0;
        self.push(Node::Lit(c, fold));
    }

    /// Go's `repeat`: applies a repetition to the top of the stack.
    fn repeat<'t>(
        &mut self,
        op: Rep,
        before: &'t str,
        after: &'t str,
        last_repeat: &str,
    ) -> Result<&'t str, StdError> {
        let mut after = after;
        let mut flags = self.flags;
        if let Some(rest) = after.strip_prefix('?') {
            after = rest;
            flags ^= NON_GREEDY;
        }
        if !last_repeat.is_empty() {
            return Err(error(
                "invalid nested repetition operator",
                &last_repeat[..last_repeat.len() - after.len()],
            ));
        }
        let op_text = &before[..before.len() - after.len()];
        let Some(sub) = self.stack.pop_if(|n| !n.is_pseudo()) else {
            return Err(error("missing argument to repetition operator", op_text));
        };
        let node = Node::Repeat(op, flags & NON_GREEDY == 0, Box::new(sub));
        if let Rep::Range(min, max) = op
            && (min >= 2 || max >= 2)
            && !repeat_is_valid(&node, 1000)
        {
            return Err(error("invalid repeat count", op_text));
        }
        self.push(node);
        Ok(after)
    }

    /// Replaces the items above the topmost pseudo-operator with their concatenation.
    fn concat(&mut self) {
        let i = self
            .stack
            .iter()
            .rposition(Node::is_pseudo)
            .map_or(0, |i| i + 1);
        let mut items: Vec<Node> = self.stack.drain(i..).collect();
        let node = match items.len() {
            0 => Node::Empty,
            1 => items.pop().unwrap_or(Node::Empty),
            _ => Node::Concat(items),
        };
        self.push(node);
    }

    /// Folds `alt | alt | alt` (separated by `Bar`s) above the topmost `(` into one node.
    fn alternate(&mut self) {
        let mut alts = Vec::new();
        if let Some(last) = self.stack.pop_if(|n| !n.is_pseudo()) {
            alts.push(last);
        }
        while matches!(self.stack.last(), Some(Node::Bar)) {
            self.stack.pop();
            if let Some(n) = self.stack.pop_if(|n| !n.is_pseudo()) {
                alts.push(n);
            }
        }
        alts.reverse();
        let node = if alts.len() == 1 {
            alts.pop().unwrap_or(Node::Empty)
        } else {
            Node::Alt(alts)
        };
        self.push(node);
    }

    fn parse_right_paren(&mut self) -> Result<(), StdError> {
        self.concat();
        self.alternate();
        let inner = self.stack.pop().unwrap_or(Node::Empty);
        let Some(Node::LeftParen { capture, flags }) = self.stack.pop() else {
            return Err(error("unexpected )", self.whole));
        };
        self.flags = flags;
        self.push(if capture {
            Node::Capture(Box::new(inner))
        } else {
            inner
        });
        Ok(())
    }

    /// Go's `parsePerlFlags`: `(?P<name>`, `(?<name>`, `(?flags)` and `(?flags:`.
    fn parse_perl_flags<'t>(&mut self, s: &'t str) -> Result<&'t str, StdError> {
        let b = s.as_bytes();
        let starts_with_p = b.len() > 4 && b[2] == b'P' && b[3] == b'<';
        let starts_with_name = b.len() > 3 && b[2] == b'<';
        if starts_with_p || starts_with_name {
            let start = if starts_with_p { 4 } else { 3 };
            let Some(end) = s.find('>') else {
                return Err(error("invalid named capture", s));
            };
            let name = &s[start..end];
            if name.is_empty() || !name.bytes().all(|c| c == b'_' || c.is_ascii_alphanumeric()) {
                return Err(error("invalid named capture", &s[..=end]));
            }
            self.names.push(name.to_owned());
            self.push(Node::LeftParen {
                capture: true,
                flags: self.flags,
            });
            return Ok(&s[end + 1..]);
        }
        let mut t = &s[2..];
        let mut flags = self.flags;
        let mut negated = false;
        let mut saw_flag = false;
        while let Some(c) = t.chars().next() {
            t = &t[c.len_utf8()..];
            match c {
                'i' => (flags, saw_flag) = (flags | FOLD_CASE, true),
                'm' => (flags, saw_flag) = (flags & !ONE_LINE, true),
                's' => (flags, saw_flag) = (flags | DOT_NL, true),
                'U' => (flags, saw_flag) = (flags | NON_GREEDY, true),
                '-' if !negated => {
                    negated = true;
                    flags = !flags;
                    saw_flag = false;
                }
                ':' | ')' => {
                    if negated {
                        if !saw_flag {
                            break;
                        }
                        flags = !flags;
                    }
                    if c == ':' {
                        self.push(Node::LeftParen {
                            capture: false,
                            flags: self.flags,
                        });
                    }
                    self.flags = flags;
                    return Ok(t);
                }
                _ => break,
            }
        }
        Err(error(
            "invalid or unsupported Perl syntax",
            &s[..s.len() - t.len()],
        ))
    }

    /// A `\` outside a class: assertions, `\Q…\E`, classes or an escaped literal.
    fn parse_backslash<'t>(&mut self, t: &'t str) -> Result<&'t str, StdError> {
        match t.as_bytes().get(1) {
            Some(b'A') => return Ok(self.op(Node::BeginText, t)),
            Some(b'b') => return Ok(self.op(Node::WordBoundary, t)),
            Some(b'B') => return Ok(self.op(Node::NoWordBoundary, t)),
            Some(b'z') => return Ok(self.op(Node::EndText, t)),
            Some(b'C') => return Err(error(INVALID_ESCAPE, &t[..2])),
            Some(b'Q') => {
                let (lit, rest) = t[2..].split_once("\\E").unwrap_or((&t[2..], ""));
                for c in lit.chars() {
                    self.literal(c);
                }
                return Ok(rest);
            }
            _ => {}
        }
        let fold = self.flags & FOLD_CASE != 0;
        if let Some((class, rest)) = parse_unicode_class(t)? {
            self.push(Node::Class(class, false, fold));
            return Ok(rest);
        }
        if let Some((class, rest)) = parse_perl_class(t) {
            self.push(Node::Class(class, false, fold));
            return Ok(rest);
        }
        let (r, rest) = parse_escape(t)?;
        match char::from_u32(r) {
            Some(c) => self.literal(c),
            // A surrogate (`\x{D800}`) never matches valid UTF-8.
            None => self.push(Node::Class(String::new(), false, false)),
        }
        Ok(rest)
    }

    fn op<'t>(&mut self, n: Node, t: &'t str) -> &'t str {
        self.push(n);
        &t[2..]
    }

    /// Go's `parseClass`: `[...]`, translated item by item.
    fn parse_class<'t>(&mut self, s: &'t str) -> Result<&'t str, StdError> {
        let mut t = &s[1..];
        let negated = t.starts_with('^');
        if negated {
            t = &t[1..];
        }
        let mut class = String::new();
        let mut first = true;
        while t.is_empty() || !t.starts_with(']') || first {
            first = false;
            if t.len() > 2
                && t.starts_with("[:")
                && let Some((named, rest)) = parse_named_class(t)?
            {
                class.push_str(named);
                t = rest;
                continue;
            }
            if let Some((named, rest)) = parse_unicode_class(t)? {
                class.push_str(&named);
                t = rest;
                continue;
            }
            if let Some((named, rest)) = parse_perl_class(t) {
                class.push_str(&named);
                t = rest;
                continue;
            }
            let rng = t;
            let (lo, rest) = parse_class_char(t, s)?;
            t = rest;
            let mut hi = lo;
            if t.len() >= 2 && t.starts_with('-') && !t[1..].starts_with(']') {
                let (h, rest) = parse_class_char(&t[1..], s)?;
                t = rest;
                if h < lo {
                    return Err(error(INVALID_CHAR_RANGE, &rng[..rng.len() - t.len()]));
                }
                hi = h;
            }
            push_range(&mut class, lo, hi);
        }
        let fold = self.flags & FOLD_CASE != 0;
        self.push(Node::Class(class, negated, fold));
        Ok(&t[1..])
    }
}

fn parse_class_char<'t>(s: &'t str, whole_class: &str) -> Result<(u32, &'t str), StdError> {
    match s.chars().next() {
        None => Err(error("missing closing ]", whole_class)),
        Some('\\') => parse_escape(s),
        Some(c) => Ok((u32::from(c), &s[c.len_utf8()..])),
    }
}

/// Appends the range `lo..=hi` as `regex` class items, leaving out surrogates.
fn push_range(class: &mut String, lo: u32, hi: u32) {
    for (a, b) in [(lo, hi.min(0xD7FF)), (lo.max(0xE000), hi)] {
        if a <= b {
            let _ = write!(class, "\\x{{{a:X}}}-\\x{{{b:X}}}");
        }
    }
}

/// Go's `perlGroup`: `\d \D \s \S \w \W` as `regex` class items (ASCII, as in Go).
fn parse_perl_class(t: &str) -> Option<(String, &str)> {
    let b = t.as_bytes();
    if b.len() < 2 || b[0] != b'\\' {
        return None;
    }
    let body = match b[1].to_ascii_lowercase() {
        b'd' => "0-9",
        b's' => "\\x{9}\\x{A}\\x{C}\\x{D}\\x{20}",
        b'w' => "0-9A-Za-z_",
        _ => return None,
    };
    let item = if b[1].is_ascii_uppercase() {
        format!("[^{body}]")
    } else {
        body.to_owned()
    };
    Some((item, &t[2..]))
}

/// Go's `posixGroup`: `[:alpha:]`, `[:^alpha:]`, … (`regex` has the same ASCII classes).
fn parse_named_class(t: &str) -> Result<Option<(&str, &str)>, StdError> {
    let Some(i) = t[2..].find(":]") else {
        return Ok(None);
    };
    let name = &t[..i + 4];
    let base = name[2..name.len() - 2].trim_start_matches('^');
    let known = [
        "alnum", "alpha", "ascii", "blank", "cntrl", "digit", "graph", "lower", "print", "punct",
        "space", "upper", "word", "xdigit",
    ];
    if !known.contains(&base) || name[2..].starts_with("^^") {
        return Err(error(INVALID_CHAR_RANGE, name));
    }
    Ok(Some((name, &t[i + 4..])))
}

/// Go's `canonicalName`: case- and separator-insensitive Unicode class names.
fn canonical_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut first = true;
    for c in name.bytes() {
        if matches!(c, b'_' | b'-' | b' ') {
            continue;
        }
        out.push(char::from(if first {
            first = false;
            c.to_ascii_uppercase()
        } else {
            c.to_ascii_lowercase()
        }));
    }
    out
}

/// Go's `parseUnicodeClass`: `\pL`, `\p{Greek}`, `\P{^Lu}`, … as a `regex` class item.
fn parse_unicode_class(src: &str) -> Result<Option<(String, &str)>, StdError> {
    let bytes = src.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'\\' || (bytes[1] != b'p' && bytes[1] != b'P') {
        return Ok(None);
    }
    let mut positive = bytes[1] == b'p';
    let Some(c) = src[2..].chars().next() else {
        return Err(error(INVALID_CHAR_RANGE, src));
    };
    let (seq, mut name, rest) = if c == '{' {
        let Some(end) = src.find('}') else {
            return Err(error(INVALID_CHAR_RANGE, src));
        };
        (&src[..=end], &src[3..end], &src[end + 1..])
    } else {
        let n = 2 + c.len_utf8();
        (&src[..n], &src[2..n], &src[n..])
    };
    if let Some(n) = name.strip_prefix('^') {
        positive = !positive;
        name = n;
    }
    let canon = canonical_name(name);
    let Ok(i) = UNICODE_CLASSES.binary_search_by(|e| e.0.cmp(canon.as_str())) else {
        return Err(error(INVALID_CHAR_RANGE, seq));
    };
    let actual = UNICODE_CLASSES[i].1;
    let item = if actual == "Cs" {
        // Surrogates never occur in valid UTF-8.
        if positive {
            String::new()
        } else {
            "\\p{Any}".to_owned()
        }
    } else if let Some((_, ranges)) = NEW_SCRIPTS.iter().find(|e| e.0 == actual) {
        let mut body = String::new();
        for &(lo, hi) in *ranges {
            push_range(&mut body, lo, hi);
        }
        if positive { body } else { format!("[^{body}]") }
    } else {
        let p = if positive { 'p' } else { 'P' };
        format!("\\{p}{{{actual}}}")
    };
    Ok(Some((item, rest)))
}

/// Go's `parseEscape`: the literal rune of an escape sequence.
fn parse_escape(src: &str) -> Result<(u32, &str), StdError> {
    let t = &src[1..];
    let Some(c) = t.chars().next() else {
        return Err(error("trailing backslash at end of expression", ""));
    };
    let mut t = &t[c.len_utf8()..];
    let invalid = |t: &str| error(INVALID_ESCAPE, &src[..src.len() - t.len()]);
    let octal = |t: &str| {
        t.as_bytes()
            .first()
            .is_some_and(|d| (b'0'..=b'7').contains(d))
    };
    match c {
        '1'..='7' if !octal(t) => Err(invalid(t)),
        '0'..='7' => {
            let mut r = u32::from(c) - u32::from('0');
            for _ in 1..3 {
                if !octal(t) {
                    break;
                }
                r = r * 8 + u32::from(t.as_bytes()[0] - b'0');
                t = &t[1..];
            }
            Ok((r, t))
        }
        'x' => {
            let Some(c) = t.chars().next() else {
                return Err(invalid(t));
            };
            t = &t[c.len_utf8()..];
            if c == '{' {
                let mut r: u32 = 0;
                let mut nhex = 0;
                loop {
                    let Some(c) = t.chars().next() else {
                        return Err(invalid(t));
                    };
                    t = &t[c.len_utf8()..];
                    if c == '}' {
                        break;
                    }
                    let Some(v) = c.to_digit(16) else {
                        return Err(invalid(t));
                    };
                    r = r * 16 + v;
                    if r > 0x10_FFFF {
                        return Err(invalid(t));
                    }
                    nhex += 1;
                }
                if nhex == 0 {
                    return Err(invalid(t));
                }
                return Ok((r, t));
            }
            let Some(y) = t.chars().next() else {
                return Err(invalid(t));
            };
            t = &t[y.len_utf8()..];
            match (c.to_digit(16), y.to_digit(16)) {
                (Some(x), Some(y)) => Ok((x * 16 + y, t)),
                _ => Err(invalid(t)),
            }
        }
        'a' => Ok((0x07, t)),
        'f' => Ok((0x0c, t)),
        'n' => Ok((0x0a, t)),
        'r' => Ok((0x0d, t)),
        't' => Ok((0x09, t)),
        'v' => Ok((0x0b, t)),
        c if c.is_ascii() && !c.is_ascii_alphanumeric() => Ok((u32::from(c), t)),
        _ => Err(invalid(t)),
    }
}

/// Go's `repeatIsValid`: nested counted repetitions may not exceed 1000 in total.
fn repeat_is_valid(n: &Node, mut limit: i32) -> bool {
    if let Node::Repeat(Rep::Range(min, max), _, _) = n {
        let mut m = *max;
        if m == 0 {
            return true;
        }
        if m < 0 {
            m = *min;
        }
        if m > limit {
            return false;
        }
        if m > 0 {
            limit /= m;
        }
    }
    children(n).iter().all(|c| repeat_is_valid(c, limit))
}

fn children(n: &Node) -> &[Node] {
    match n {
        Node::Capture(s) | Node::Repeat(_, _, s) => std::slice::from_ref(s),
        Node::Concat(v) | Node::Alt(v) => v,
        _ => &[],
    }
}

fn height(n: &Node) -> usize {
    1 + children(n).iter().map(height).max().unwrap_or(0)
}

/// Go's `calcSize`: an estimate of the compiled program size.
fn size(n: &Node) -> i64 {
    let s = match n {
        Node::Capture(sub) | Node::Repeat(Rep::Star, _, sub) => 2 + size(sub),
        Node::Repeat(Rep::Plus | Rep::Quest, _, sub) => 1 + size(sub),
        Node::Concat(v) => v.iter().map(size).sum(),
        Node::Alt(v) => v.iter().map(size).sum::<i64>() + i64::try_from(v.len()).unwrap_or(0) - 1,
        Node::Repeat(Rep::Range(min, max), _, sub) => {
            let sub = size(sub);
            let (min, max) = (i64::from(*min), i64::from(*max));
            match (min, max) {
                (0, -1) => 2 + sub,
                (_, -1) => 1 + min * sub,
                _ => max * sub + (max - min),
            }
        }
        _ => 1,
    };
    s.max(1)
}

fn push_char(out: &mut String, c: char) {
    if c.is_ascii_alphanumeric() || !c.is_ascii() && !c.is_control() {
        out.push(c);
    } else {
        let _ = write!(out, "\\x{{{:X}}}", u32::from(c));
    }
}

/// Writes `n` as a `regex` pattern.
fn emit(n: &Node, out: &mut String) {
    match n {
        Node::Lit(c, false) => push_char(out, *c),
        Node::Lit(c, true) => {
            out.push_str("(?i:");
            push_char(out, *c);
            out.push(')');
        }
        Node::Class(body, negated, _) if body.is_empty() => {
            out.push_str(if *negated {
                "(?s:.)"
            } else {
                "[^\\x{0}-\\x{10FFFF}]"
            });
        }
        Node::Class(body, negated, fold) => {
            out.push_str(if *fold { "(?i:[" } else { "(?-i:[" });
            if *negated {
                out.push('^');
            }
            out.push_str(body);
            out.push_str("])");
        }
        Node::AnyNotNl => out.push_str("[^\\n]"),
        Node::AnyChar => out.push_str("(?s:.)"),
        Node::BeginLine => out.push_str("(?m:^)"),
        Node::EndLine => out.push_str("(?m:$)"),
        Node::BeginText => out.push_str("\\A"),
        Node::EndText => out.push_str("\\z"),
        Node::WordBoundary => out.push_str("(?-u:\\b)"),
        Node::NoWordBoundary => out.push_str("(?-u:\\B)"),
        Node::Empty | Node::LeftParen { .. } | Node::Bar => out.push_str("(?:)"),
        Node::Capture(sub) => {
            out.push('(');
            emit(sub, out);
            out.push(')');
        }
        Node::Repeat(op, greedy, sub) => {
            out.push_str("(?:");
            emit(sub, out);
            out.push(')');
            match op {
                Rep::Star => out.push('*'),
                Rep::Plus => out.push('+'),
                Rep::Quest => out.push('?'),
                Rep::Range(min, -1) => {
                    let _ = write!(out, "{{{min},}}");
                }
                Rep::Range(min, max) => {
                    let _ = write!(out, "{{{min},{max}}}");
                }
            }
            if !greedy {
                out.push('?');
            }
        }
        Node::Concat(v) => {
            for n in v {
                emit(n, out);
            }
        }
        Node::Alt(v) => {
            out.push_str("(?:");
            for (i, n) in v.iter().enumerate() {
                if i > 0 {
                    out.push('|');
                }
                emit(n, out);
            }
            out.push(')');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(p: &str) -> String {
        translate(p).map_or_else(|e| e.to_string(), |t| t.pattern)
    }

    #[test]
    fn go_errors() {
        assert_eq!(
            err("invalid)"),
            "error parsing regexp: unexpected ): `invalid)`"
        );
        assert_eq!(
            err("a**"),
            "error parsing regexp: invalid nested repetition operator: `**`"
        );
        assert_eq!(
            err("*"),
            "error parsing regexp: missing argument to repetition operator: `*`"
        );
        assert_eq!(
            err("(?x)"),
            "error parsing regexp: invalid or unsupported Perl syntax: `(?x`"
        );
        assert_eq!(
            err("a{1001}"),
            "error parsing regexp: invalid repeat count: `{1001}`"
        );
        assert_eq!(
            err("[z-a]"),
            "error parsing regexp: invalid character class range: `z-a`"
        );
        assert_eq!(
            err("\\"),
            "error parsing regexp: trailing backslash at end of expression: ``"
        );
        assert_eq!(err("(a"), "error parsing regexp: missing closing ): `(a`");
        assert_eq!(err("[a"), "error parsing regexp: missing closing ]: `[a`");
        assert_eq!(
            err("\\p{Foo}"),
            "error parsing regexp: invalid character class range: `\\p{Foo}`"
        );
    }
}

#[cfg(test)]
mod unicode_names {
    use super::UNICODE_CLASSES;

    /// Handled specially by `parse_unicode_class`.
    const MISSING_IN_REGEX: &[&str] = &[
        "Beria_Erfe",
        "Beria_Erfe",
        "Cs",
        "Sidetic",
        "Cs",
        "Tai_Yo",
        "Tai_Yo",
        "Tolong_Siki",
        "Tolong_Siki",
    ];

    #[test]
    fn every_go_class_compiles() {
        let missing: Vec<&str> = UNICODE_CLASSES
            .iter()
            .map(|e| e.1)
            .filter(|n| regex::Regex::new(&format!("\\p{{{n}}}")).is_err())
            .collect();
        assert_eq!(missing, MISSING_IN_REGEX);
    }
}
