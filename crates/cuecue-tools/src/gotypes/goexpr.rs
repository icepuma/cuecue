//! The Go type expressions of `@go(,type=...)`: Go's `parseTypeExpr` (`go/scanner` tokens,
//! with a quoted import path before a `.` replaced by the package name), `go/parser` and
//! `go/format.Node` for the types written there.

use std::collections::BTreeMap;

/// A Go type expression.
#[derive(Debug)]
pub(crate) enum TypeExpr {
    /// `name` or `pkg.Name`.
    Name(Option<String>, String),
    /// `T[A, B]`
    Generic(Box<TypeExpr>, Vec<TypeExpr>),
    Pointer(Box<TypeExpr>),
    /// `[]T`, or `[n]T` with the length as written.
    Slice(Option<String>, Box<TypeExpr>),
    Map(Box<TypeExpr>, Box<TypeExpr>),
    /// `struct{}`, `interface{}`.
    Empty(&'static str),
    Paren(Box<TypeExpr>),
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Int(String),
    Str(String),
    Punct(String),
}

/// Go's scanner tokens of `src`; `None` if it holds a token Go's types here cannot use.
fn scan(src: &str) -> Result<Vec<Tok>, String> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] >= 0x80) {
                i += 1;
            }
            out.push(Tok::Ident(src[s..i].to_owned()));
        } else if c.is_ascii_digit() {
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Int(src[s..i].to_owned()));
        } else if c == b'"' || c == b'`' {
            let s = i;
            i += 1;
            while i < b.len() && b[i] != c {
                if c == b'"' && b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            if i >= b.len() {
                return Err("string literal not terminated".to_owned());
            }
            i += 1;
            out.push(Tok::Str(src[s..i].to_owned()));
        } else {
            out.push(Tok::Punct((c as char).to_string()));
            i += 1;
        }
    }
    Ok(out)
}

fn unquote(s: &str) -> String {
    if let Some(r) = s.strip_prefix('`') {
        return r.trim_end_matches('`').to_owned();
    }
    super::unquote(s).unwrap_or_else(|| s.trim_matches('"').to_owned())
}

/// Go's `parseTypeExpr`: the expression and the packages it names by quoted import path.
pub(crate) fn parse_type_expr(src: &str) -> Result<(TypeExpr, BTreeMap<String, String>), String> {
    let toks = scan(src)?;
    let mut imported = BTreeMap::new();
    let mut out: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if let Tok::Str(s) = &toks[i] {
            if toks.get(i + 1) == Some(&Tok::Punct(".".to_owned())) {
                let imp = unquote(s);
                let name = imp.rsplit('/').next().unwrap_or(&imp).to_owned();
                imported.insert(name.clone(), imp);
                out.push(Tok::Ident(name));
            } else {
                out.push(toks[i].clone());
            }
        } else {
            out.push(toks[i].clone());
        }
        i += 1;
    }
    let mut p = Parser { toks: out, i: 0 };
    let e = p.typ()?;
    if p.i != p.toks.len() {
        return Err(format!("1:{}: expected 'EOF'", p.i + 1));
    }
    Ok((e, imported))
}

struct Parser {
    toks: Vec<Tok>,
    i: usize,
}

impl Parser {
    fn punct(&mut self, s: &str) -> bool {
        if self.toks.get(self.i) == Some(&Tok::Punct(s.to_owned())) {
            self.i += 1;
            return true;
        }
        false
    }

    fn expect(&mut self, s: &str) -> Result<(), String> {
        if self.punct(s) {
            Ok(())
        } else {
            Err(format!("1:{}: expected '{s}'", self.i + 1))
        }
    }

    fn ident(&mut self) -> Option<String> {
        match self.toks.get(self.i) {
            Some(Tok::Ident(s)) => {
                self.i += 1;
                Some(s.clone())
            }
            _ => None,
        }
    }

    // ponytail: the type syntax of names, pointers, slices, arrays, maps, generic
    // instances and empty struct and interface types; others (func, chan, non-empty
    // struct literals) are reported as unsupported until a generator needs them.
    fn typ(&mut self) -> Result<TypeExpr, String> {
        if self.punct("*") {
            return Ok(TypeExpr::Pointer(Box::new(self.typ()?)));
        }
        if self.punct("(") {
            let t = self.typ()?;
            self.expect(")")?;
            return Ok(TypeExpr::Paren(Box::new(t)));
        }
        if self.punct("[") {
            let len = match self.toks.get(self.i) {
                Some(Tok::Int(n)) => {
                    let n = n.clone();
                    self.i += 1;
                    Some(n)
                }
                _ => None,
            };
            self.expect("]")?;
            return Ok(TypeExpr::Slice(len, Box::new(self.typ()?)));
        }
        let Some(name) = self.ident() else {
            return Err(format!("1:{}: expected type", self.i + 1));
        };
        match name.as_str() {
            "map" => {
                self.expect("[")?;
                let k = self.typ()?;
                self.expect("]")?;
                return Ok(TypeExpr::Map(Box::new(k), Box::new(self.typ()?)));
            }
            "struct" | "interface" => {
                self.expect("{")?;
                if !self.punct("}") {
                    return Err(format!(
                        "unsupported Go type expression: {name} with members"
                    ));
                }
                return Ok(TypeExpr::Empty(if name == "struct" {
                    "struct{}"
                } else {
                    "interface{}"
                }));
            }
            "func" | "chan" => return Err(format!("unsupported Go type expression: {name}")),
            _ => {}
        }
        let mut t = if self.punct(".") {
            let Some(sel) = self.ident() else {
                return Err(format!(
                    "1:{}: expected selector or type assertion",
                    self.i + 1
                ));
            };
            TypeExpr::Name(Some(name), sel)
        } else {
            TypeExpr::Name(None, name)
        };
        if self.punct("[") {
            let mut args = vec![self.typ()?];
            while self.punct(",") {
                args.push(self.typ()?);
            }
            self.expect("]")?;
            t = TypeExpr::Generic(Box::new(t), args);
        }
        Ok(t)
    }
}

impl TypeExpr {
    /// Go's `astutil.Apply` over the selectors: package names not given by import path.
    pub(crate) fn packages(&self, out: &mut Vec<String>) {
        match self {
            TypeExpr::Name(Some(p), _) => out.push(p.clone()),
            TypeExpr::Name(None, _) | TypeExpr::Empty(_) => {}
            TypeExpr::Generic(t, args) => {
                t.packages(out);
                for a in args {
                    a.packages(out);
                }
            }
            TypeExpr::Pointer(t) | TypeExpr::Slice(_, t) | TypeExpr::Paren(t) => t.packages(out),
            TypeExpr::Map(k, v) => {
                k.packages(out);
                v.packages(out);
            }
        }
    }

    /// `go/format.Node`.
    pub(crate) fn print(&self, out: &mut String) {
        match self {
            TypeExpr::Name(p, n) => {
                if let Some(p) = p {
                    out.push_str(p);
                    out.push('.');
                }
                out.push_str(n);
            }
            TypeExpr::Generic(t, args) => {
                t.print(out);
                out.push('[');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    a.print(out);
                }
                out.push(']');
            }
            TypeExpr::Pointer(t) => {
                out.push('*');
                t.print(out);
            }
            TypeExpr::Slice(n, t) => {
                out.push('[');
                if let Some(n) = n {
                    out.push_str(n);
                }
                out.push(']');
                t.print(out);
            }
            TypeExpr::Map(k, v) => {
                out.push_str("map[");
                k.print(out);
                out.push(']');
                v.print(out);
            }
            TypeExpr::Empty(s) => out.push_str(s),
            TypeExpr::Paren(t) => {
                out.push('(');
                t.print(out);
                out.push(')');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn import_paths_become_package_names() {
        let (e, imp) = super::parse_type_expr(r#"*[]*"go/constant".Kind"#).expect("parses");
        let mut s = String::new();
        e.print(&mut s);
        assert_eq!(s, "*[]*constant.Kind");
        assert_eq!(imp.get("constant").map(String::as_str), Some("go/constant"));
    }
}
