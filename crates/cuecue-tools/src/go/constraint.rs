//! Go's `go/build/constraint`: build lines and their minimum language version.

use std::fmt;

use super::unicode;

const MAX_SIZE: usize = 1000;
const MAX_OLD_SIZE: usize = 100;
const ERR_COMPLEX: &str = "expression too complex for // +build lines";

/// `constraint.Expr`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Expr {
    Tag(String),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

// go/build/constraint.GoVersion. A negation exchanges conjunction and
// disjunction. A negated tag by itself implies no minimum version.
pub(crate) fn go_minor(expr: &Expr) -> Option<u32> {
    fn minimum(expr: &Expr, negated: bool) -> Option<u32> {
        match expr {
            Expr::Tag(_) if negated => None,
            Expr::Tag(tag) if tag == "go1" => Some(0),
            Expr::Tag(tag) => tag.strip_prefix("go1.")?.parse().ok(),
            Expr::Not(x) => minimum(x, !negated),
            Expr::And(x, y) | Expr::Or(x, y) => {
                let left = minimum(x, negated);
                let right = minimum(y, negated);
                if matches!(expr, Expr::And(..)) == negated {
                    left.min(right)
                } else {
                    left.max(right)
                }
            }
        }
    }
    minimum(expr, false)
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Expr::Tag(t) => f.write_str(t),
            Expr::Not(x) => match **x {
                Expr::And(..) | Expr::Or(..) => write!(f, "!({x})"),
                _ => write!(f, "!{x}"),
            },
            Expr::And(x, y) => {
                let arg = |e: &Expr| match e {
                    Expr::Or(..) => format!("({e})"),
                    _ => e.to_string(),
                };
                write!(f, "{} && {}", arg(x), arg(y))
            }
            Expr::Or(x, y) => {
                let arg = |e: &Expr| match e {
                    Expr::And(..) => format!("({e})"),
                    _ => e.to_string(),
                };
                write!(f, "{} || {}", arg(x), arg(y))
            }
        }
    }
}

fn tag(t: &str) -> Expr {
    Expr::Tag(t.to_owned())
}

fn not(x: Expr) -> Expr {
    Expr::Not(Box::new(x))
}

fn and(x: Expr, y: Expr) -> Expr {
    Expr::And(Box::new(x), Box::new(y))
}

fn or(x: Expr, y: Expr) -> Expr {
    Expr::Or(Box::new(x), Box::new(y))
}

/// `constraint.Parse`; the error is the `SyntaxError` text.
pub(crate) fn parse(line: &str) -> Result<Expr, String> {
    if let Some(text) = split_go_build(line) {
        return parse_expr(text);
    }
    if let Some(text) = split_plus_build(line) {
        return parse_plus_build_expr(text);
    }
    Err("not a build constraint".to_owned())
}

/// `constraint.IsGoBuild`.
pub(crate) fn is_go_build(line: &str) -> bool {
    split_go_build(line).is_some()
}

/// `constraint.IsPlusBuild`.
pub(crate) fn is_plus_build(line: &str) -> bool {
    split_plus_build(line).is_some()
}

/// `strings.TrimSpace`.
fn trim_space(s: &str) -> &str {
    s.trim_matches(unicode::is_space)
}

fn split_go_build(line: &str) -> Option<&str> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    if line.contains('\n') || !line.starts_with("//go:build") {
        return None;
    }
    let line = &trim_space(line)["//go:build".len()..];
    let trim = trim_space(line);
    if line.len() == trim.len() && !line.is_empty() {
        return None;
    }
    Some(trim)
}

fn split_plus_build(line: &str) -> Option<&str> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    if line.contains('\n') {
        return None;
    }
    let line = trim_space(line.strip_prefix("//")?);
    let line = line.strip_prefix("+build")?;
    let trim = trim_space(line);
    if line.len() == trim.len() && !line.is_empty() {
        return None;
    }
    Some(trim)
}

struct ExprParser<'s> {
    s: &'s str,
    i: usize,
    tok: &'s str,
    is_tag: bool,
    pos: usize,
    size: usize,
}

fn parse_expr(text: &str) -> Result<Expr, String> {
    let mut p = ExprParser {
        s: text,
        i: 0,
        tok: "",
        is_tag: false,
        pos: 0,
        size: 0,
    };
    let x = p.or()?;
    if !p.tok.is_empty() {
        return Err(format!("unexpected token {}", p.tok));
    }
    Ok(x)
}

impl ExprParser<'_> {
    fn or(&mut self) -> Result<Expr, String> {
        let mut x = self.and()?;
        while self.tok == "||" {
            x = or(x, self.and()?);
        }
        Ok(x)
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut x = self.not()?;
        while self.tok == "&&" {
            x = and(x, self.not()?);
        }
        Ok(x)
    }

    fn not(&mut self) -> Result<Expr, String> {
        self.size += 1;
        if self.size > MAX_SIZE {
            return Err("build expression too large".to_owned());
        }
        self.lex()?;
        if self.tok == "!" {
            self.lex()?;
            if self.tok == "!" {
                return Err("double negation not allowed".to_owned());
            }
            return Ok(not(self.atom()?));
        }
        self.atom()
    }

    fn atom(&mut self) -> Result<Expr, String> {
        if self.tok == "(" {
            let x = self.or().map_err(|e| {
                if e == "unexpected end of expression" {
                    "missing close paren".to_owned()
                } else {
                    e
                }
            })?;
            if self.tok != ")" {
                return Err("missing close paren".to_owned());
            }
            self.lex()?;
            return Ok(x);
        }
        if !self.is_tag {
            if self.tok.is_empty() {
                return Err("unexpected end of expression".to_owned());
            }
            return Err(format!("unexpected token {}", self.tok));
        }
        let t = self.tok;
        self.lex()?;
        Ok(tag(t))
    }

    fn lex(&mut self) -> Result<(), String> {
        self.is_tag = false;
        let b = self.s.as_bytes();
        while self.i < b.len() && (b[self.i] == b' ' || b[self.i] == b'\t') {
            self.i += 1;
        }
        if self.i >= b.len() {
            self.tok = "";
            self.pos = self.i;
            return Ok(());
        }
        match b[self.i] {
            b'(' | b')' | b'!' => {
                self.pos = self.i;
                self.i += 1;
                self.tok = &self.s[self.pos..self.i];
                return Ok(());
            }
            b'&' | b'|' => {
                if self.i + 1 >= b.len() || b[self.i + 1] != b[self.i] {
                    return Err(format!("invalid syntax at {}", char::from(b[self.i])));
                }
                self.pos = self.i;
                self.i += 2;
                self.tok = &self.s[self.pos..self.i];
                return Ok(());
            }
            _ => {}
        }
        let rest = &self.s[self.i..];
        let n = rest
            .char_indices()
            .find(|&(_, c)| !is_tag_char(c))
            .map_or(rest.len(), |(i, _)| i);
        if n == 0 {
            let c = rest.chars().next().unwrap_or('\u{FFFD}');
            return Err(format!("invalid syntax at {c}"));
        }
        self.pos = self.i;
        self.i += n;
        self.tok = &self.s[self.pos..self.i];
        self.is_tag = true;
        Ok(())
    }
}

fn is_tag_char(c: char) -> bool {
    unicode::is_letter(c) || unicode::is_digit(c) || c == '_' || c == '.'
}

fn parse_plus_build_expr(text: &str) -> Result<Expr, String> {
    let mut size = 0;
    let mut x: Option<Expr> = None;
    for clause in text.split(unicode::is_space).filter(|s| !s.is_empty()) {
        let mut y: Option<Expr> = None;
        for lit in clause.split(',') {
            let z = if lit.starts_with("!!") || lit == "!" {
                tag("ignore")
            } else {
                let (neg, lit) = match lit.strip_prefix('!') {
                    Some(l) => (true, l),
                    None => (false, lit),
                };
                let z = if !lit.is_empty() && lit.chars().all(is_tag_char) {
                    tag(lit)
                } else {
                    tag("ignore")
                };
                if neg { not(z) } else { z }
            };
            y = Some(match y {
                None => z,
                Some(y) => {
                    size += 1;
                    if size > MAX_OLD_SIZE {
                        return Err(ERR_COMPLEX.to_owned());
                    }
                    and(y, z)
                }
            });
        }
        let Some(y) = y else { continue };
        x = Some(match x {
            None => y,
            Some(x) => {
                size += 1;
                if size > MAX_OLD_SIZE {
                    return Err(ERR_COMPLEX.to_owned());
                }
                or(x, y)
            }
        });
    }
    Ok(x.unwrap_or_else(|| tag("ignore")))
}

/// `constraint.PlusBuildLines`.
pub(crate) fn plus_build_lines(x: &Expr) -> Result<Vec<String>, String> {
    let x = push_not(x, false);
    let mut split: Vec<Vec<Vec<Expr>>> = Vec::new();
    for or_x in split_and(&x) {
        let mut ands = Vec::new();
        for and_x in split_or(&or_x) {
            let mut lits = Vec::new();
            for lit in split_and(&and_x) {
                match lit {
                    Expr::Tag(_) | Expr::Not(_) => lits.push(lit),
                    _ => return Err(ERR_COMPLEX.to_owned()),
                }
            }
            ands.push(lits);
        }
        split.push(ands);
    }
    let max_or = split.iter().map(Vec::len).max().unwrap_or(0);
    if max_or == 1 {
        let lits: Vec<Expr> = split.iter().flat_map(|o| o[0].clone()).collect();
        split = vec![vec![lits]];
    }
    Ok(split
        .iter()
        .map(|o| {
            let mut line = "// +build".to_owned();
            for a in o {
                line.push(' ');
                let lits: Vec<String> = a.iter().map(ToString::to_string).collect();
                line.push_str(&lits.join(","));
            }
            line
        })
        .collect())
}

fn push_not(x: &Expr, negate: bool) -> Expr {
    match x {
        Expr::Not(inner) => {
            if matches!(**inner, Expr::Tag(_)) && !negate {
                return x.clone();
            }
            push_not(inner, !negate)
        }
        Expr::Tag(_) => {
            if negate {
                not(x.clone())
            } else {
                x.clone()
            }
        }
        Expr::And(a, b) => {
            let (a, b) = (push_not(a, negate), push_not(b, negate));
            if negate { or(a, b) } else { and(a, b) }
        }
        Expr::Or(a, b) => {
            let (a, b) = (push_not(a, negate), push_not(b, negate));
            if negate { and(a, b) } else { or(a, b) }
        }
    }
}

fn split_and(x: &Expr) -> Vec<Expr> {
    match x {
        Expr::And(a, b) => {
            let mut l = split_and(a);
            l.extend(split_and(b));
            l
        }
        _ => vec![x.clone()],
    }
}

fn split_or(x: &Expr) -> Vec<Expr> {
    match x {
        Expr::Or(a, b) => {
            let mut l = split_or(a);
            l.extend(split_or(b));
            l
        }
        _ => vec![x.clone()],
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn minimum_go_version() {
        for (tags, expected) in [
            ("linux && go1.26", Some(26)),
            ("go1.25 || (linux && go1.26)", Some(25)),
            ("linux || go1.26", None),
            ("!(linux || !go1.26)", Some(26)),
            ("!go1.26", None),
            ("go1", Some(0)),
        ] {
            let expr = super::parse(&format!("//go:build {tags}")).expect("build constraint");
            assert_eq!(super::go_minor(&expr), expected, "{tags}");
        }
    }

    #[test]
    fn rewrites_plus_build_like_go() {
        let x = super::parse("// +build linux,386 darwin,!cgo").expect("parses");
        assert_eq!(x.to_string(), "(linux && 386) || (darwin && !cgo)");
        assert_eq!(
            super::plus_build_lines(&x).expect("lines"),
            ["// +build linux,386 darwin,!cgo"]
        );
        let y = super::parse("//go:build !(a || b) && c").expect("parses");
        assert_eq!(
            super::plus_build_lines(&y).expect("lines"),
            ["// +build !a,!b,c"]
        );
        assert_eq!(
            super::parse("//go:build a &&").expect_err("invalid"),
            "unexpected end of expression"
        );
    }
}
