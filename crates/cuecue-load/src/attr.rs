//! Attribute bodies (`@tag(name, type=int)`, `@embed(file="a.json")`) and build attributes
//! (`@if(expr)`, `@ignore()`), after Go's `internal.ParseAttr` and `internal/buildattr`.

use cuecue_syntax::literal::unquote;
use cuecue_syntax::{Ast, Attribute, BinaryOp, Decl, ExprId, ExprKind, UnaryOp, parse_file};

/// One comma-separated element of an attribute body: `key=value` or a bare `value` (Go's
/// `internal.KeyValue`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttrField {
    /// The key before `=`, trimmed; `None` for a bare value.
    pub key: Option<String>,
    /// The value, trimmed and unquoted if it is quoted (Go's `KeyValue.Value`).
    pub value: String,
    /// The element as written (Go's `KeyValue.Text`).
    pub text: String,
}

impl AttrField {
    /// Go's Attr.String returns the full argument for a key-value pair.
    #[must_use]
    pub fn string(&self) -> &str {
        if self.key.is_some() {
            &self.text
        } else {
            &self.value
        }
    }
}

/// A parsed attribute body (Go's `internal.ParseAttr`): its fields, and the error if the body
/// does not scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedAttr {
    /// The comma-separated fields.
    pub fields: Vec<AttrField>,
    /// Why the body does not scan, if it does not.
    pub err: Option<String>,
}

impl ParsedAttr {
    /// Return the first value with this key at or after `pos`.
    /// An empty key selects a positional argument.
    ///
    /// # Errors
    ///
    /// The body's scan error, or `field does not exist` if there are fewer than `pos` fields.
    pub fn lookup(&self, pos: usize, key: &str) -> Result<Option<&str>, String> {
        if let Some(e) = &self.err {
            return Err(e.clone());
        }
        if pos > self.fields.len() {
            return Err("field does not exist".into());
        }
        Ok(lookup(&self.fields, pos, key))
    }
}

/// Go's `internal.ParseAttr` of an attribute body (the text between the parentheses): fields
/// split at top-level commas, `key=value` split at the first top-level `=`, scanned as CUE
/// tokens so that strings and brackets nest.
pub fn parse_attr(body: &str) -> ParsedAttr {
    use cuecue_syntax::lexer::{Scanner, TokenKind as T};
    let mut a = ParsedAttr {
        fields: Vec::new(),
        err: None,
    };
    let push = |a: &mut ParsedAttr, k: &str, v: &str, text: &str| {
        let k = k.trim();
        a.fields.push(AttrField {
            key: (!k.is_empty()).then(|| k.to_owned()),
            value: maybe_unquote(v.trim()),
            text: text.to_owned(),
        });
    };
    let mut sc = Scanner::new(body, cuecue_syntax::FileId(0));
    let mut start = 0;
    loop {
        let tok = match scan_attr_tokens(&mut sc, &[T::Comma, T::Bind, T::Eof]) {
            Ok(t) => t,
            Err(e) => {
                a.err = Some(e);
                return a;
            }
        };
        match tok.kind {
            T::Eof => {
                push(&mut a, "", &body[start..], &body[start..]);
                return a;
            }
            T::Comma => {
                let v = &body[start..tok.span.start as usize];
                push(&mut a, "", v, v);
                start = tok.span.end as usize;
                continue;
            }
            _ => {}
        }
        let key = &body[start..tok.span.start as usize];
        let val_start = tok.span.end as usize;
        let end = match scan_attr_tokens(&mut sc, &[T::Comma, T::Eof]) {
            Ok(t) => t,
            Err(e) => {
                a.err = Some(e);
                return a;
            }
        };
        let val_end = if end.kind == T::Eof {
            body.len()
        } else {
            end.span.start as usize
        };
        push(
            &mut a,
            key,
            &body[val_start..val_end],
            &body[start..val_end],
        );
        if end.kind == T::Eof {
            return a;
        }
        start = end.span.end as usize;
    }
}

/// Go's `scanAttributeTokens`: the next token of `close` at this nesting level.
fn scan_attr_tokens(
    sc: &mut cuecue_syntax::lexer::Scanner<'_>,
    close: &[cuecue_syntax::lexer::TokenKind],
) -> Result<cuecue_syntax::lexer::Token, String> {
    use cuecue_syntax::lexer::TokenKind as T;
    loop {
        let tok = sc.scan();
        if !sc.take_errors().is_empty() {
            return Err("error scanning attribute text".into());
        }
        // Go scans with `DontInsertCommas`.
        if tok.is_inserted_comma() {
            continue;
        }
        if close.contains(&tok.kind) {
            return Ok(tok);
        }
        match tok.kind {
            T::Eof => {
                let names: Vec<String> = close.iter().map(ToString::to_string).collect();
                return Err(format!("attribute missing '{}'", names.join("|")));
            }
            T::LParen => {
                scan_attr_tokens(sc, &[T::RParen])?;
            }
            T::LBrace => {
                scan_attr_tokens(sc, &[T::RBrace])?;
            }
            T::LBrack => {
                scan_attr_tokens(sc, &[T::RBrack])?;
            }
            T::RParen | T::RBrack | T::RBrace => {
                return Err(format!("unexpected '{}'", tok.kind));
            }
            _ => {}
        }
    }
}

/// Go's `internal.MaybeUnquote`: `s` unquoted if it starts and ends with the same quote
/// character (`"`, `'` or `#`) and unquotes.
fn maybe_unquote(s: &str) -> String {
    let b = s.as_bytes();
    if b.len() < 2 || b[0] != b[b.len() - 1] || !matches!(b[0], b'#' | b'"' | b'\'') {
        return s.to_owned();
    }
    unquote(s)
        .ok()
        .and_then(|u| u.into_string().ok())
        .unwrap_or_else(|| s.to_owned())
}

/// The fields of an attribute body, ignoring a scan error (see [`parse_attr`]).
pub(crate) fn parse_body(body: &str) -> Vec<AttrField> {
    parse_attr(body).fields
}

/// The value of `key=` among the fields from index `from` on (Go's `Attr.Lookup`).
pub(crate) fn lookup<'a>(fields: &'a [AttrField], from: usize, key: &str) -> Option<&'a str> {
    fields
        .iter()
        .skip(from)
        .find(|f| f.key.as_deref().unwrap_or_default() == key)
        .map(|f| f.value.as_str())
}

pub(crate) fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    let first = match cs.next() {
        Some('#') => cs.next(),
        c => c,
    };
    matches!(first, Some(c) if c == '_' || c == '$' || c.is_alphabetic())
        && cs.all(|c| c == '_' || c == '$' || c.is_alphanumeric())
}

/// The file's leading attributes (Go's `ast.File.Preamble` attributes): those before the
/// package clause, or before the first declaration if there is none. With `after_package`,
/// also those between the package clause and the first other declaration.
pub(crate) fn preamble_attrs(ast: &Ast, after_package: bool) -> Vec<Attribute> {
    let pkg = ast.file.package.map(|p| p.span.start);
    let mut out: Vec<Attribute> = ast[ast.file.attrs]
        .iter()
        .copied()
        .filter(|a| after_package || pkg.is_none_or(|p| a.span.start < p))
        .collect();
    if after_package || pkg.is_none() {
        for d in &ast[ast.file.decls] {
            match d {
                Decl::Attribute(a) => out.push(*a),
                _ => break,
            }
        }
    }
    out
}

/// Why a file is not built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Exclude {
    /// `@if(body) did not match` or `@ignore() attribute found`; the attribute span start.
    Excluded(String, u32),
    /// A malformed build attribute (a load error), with the attribute offset if `cue` gives one.
    Invalid(String, Option<u32>),
}

/// Go's `buildattr.ShouldBuildFile`.
pub(crate) fn should_build(
    ast: &Ast,
    src: &str,
    tag_is_set: &mut dyn FnMut(&str) -> bool,
) -> Result<(), Exclude> {
    let mut found: Option<Attribute> = None;
    for a in preamble_attrs(ast, false) {
        match a.name(src) {
            "ignore" => {
                return Err(Exclude::Excluded(
                    "@ignore() attribute found".into(),
                    a.span.start,
                ));
            }
            "if" => {
                if found.is_some() {
                    return Err(Exclude::Invalid(
                        "multiple @if attributes".into(),
                        Some(a.span.start),
                    ));
                }
                found = Some(a);
            }
            _ => {}
        }
    }
    let Some(a) = found else { return Ok(()) };
    let body = a.body(src);
    let text = format!("_x: {body}\n");
    let parsed = parse_file(&text, cuecue_syntax::FileId(0));
    if let Some(d) = parsed.diagnostics.first() {
        return Err(Exclude::Invalid(d.message.clone(), Some(a.span.start)));
    }
    let east = &parsed.ast;
    let Some(Decl::Field(f)) = east[east.file.decls].first() else {
        return Err(Exclude::Invalid(
            "invalid build attribute".into(),
            Some(a.span.start),
        ));
    };
    match eval(east, &text, f.value, tag_is_set) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Exclude::Excluded(
            format!("@if({body}) did not match"),
            a.span.start,
        )),
        Err(m) => Err(Exclude::Invalid(m, None)),
    }
}

#[allow(clippy::many_single_char_names)]
fn eval(
    ast: &Ast,
    src: &str,
    e: ExprId,
    tag_is_set: &mut dyn FnMut(&str) -> bool,
) -> Result<bool, String> {
    let x = ast[e];
    match x.kind {
        ExprKind::Ident(_) | ExprKind::Bool(_) | ExprKind::Null => Ok(tag_is_set(x.span.text(src))),
        ExprKind::Paren(inner) => eval(ast, src, inner, tag_is_set),
        ExprKind::Binary { op, x: l, y: r } => {
            if !matches!(op, BinaryOp::LAnd | BinaryOp::LOr) {
                let op = src[ast[l].span.end as usize..ast[r].span.start as usize].trim();
                return Err(format!("invalid operator {op} in build attribute"));
            }
            let a = eval(ast, src, l, tag_is_set)?;
            let b = eval(ast, src, r, tag_is_set)?;
            Ok(if op == BinaryOp::LAnd { a && b } else { a || b })
        }
        ExprKind::Unary { op, x: inner } => {
            if op != UnaryOp::Not {
                let op = src[x.span.start as usize..ast[inner].span.start as usize].trim();
                return Err(format!("invalid operator {op} in build attribute"));
            }
            Ok(!eval(ast, src, inner, tag_is_set)?)
        }
        k => {
            let ty = match k {
                ExprKind::Int | ExprKind::Float | ExprKind::String => "*ast.BasicLit",
                ExprKind::Bottom => "*ast.BottomLit",
                ExprKind::Struct { .. } => "*ast.StructLit",
                ExprKind::List { .. } => "*ast.ListLit",
                ExprKind::Selector { .. } => "*ast.SelectorExpr",
                ExprKind::Index { .. } => "*ast.IndexExpr",
                ExprKind::Call { .. } => "*ast.CallExpr",
                ExprKind::Interpolation { .. } => "*ast.Interpolation",
                _ => "*ast.BadExpr",
            };
            Err(format!("invalid type {ty} in build attribute"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(src: &str, tags: &[&str]) -> Result<(), Exclude> {
        let p = parse_file(src, cuecue_syntax::FileId(0));
        should_build(&p.ast, src, &mut |t| tags.contains(&t))
    }

    #[test]
    fn build_attrs() {
        assert!(build("@if(foo)\npackage x\n", &["foo"]).is_ok());
        assert!(matches!(
            build("@if(foo && !bar)\npackage x\n", &["foo", "bar"]),
            Err(Exclude::Excluded(m, 0)) if m == "@if(foo && !bar) did not match"
        ));
        assert!(build("@if(foo || (bar))\n\na: 1\n", &["bar"]).is_ok());
        // After the package clause it is an ordinary attribute.
        assert!(build("package x\n@if(foo)\n", &[]).is_ok());
        assert!(matches!(
            build("@if(a == b)\npackage x\n", &[]),
            Err(Exclude::Invalid(m, _)) if m == "invalid operator == in build attribute"
        ));
        assert!(matches!(
            build("@if(\"a\")\npackage x\n", &[]),
            Err(Exclude::Invalid(m, _)) if m == "invalid type *ast.BasicLit in build attribute"
        ));
        assert!(matches!(
            build("@if(a)\n@if(b)\npackage x\n", &[]),
            Err(Exclude::Invalid(m, _)) if m == "multiple @if attributes"
        ));
        assert!(matches!(
            build("@ignore()\npackage x\n", &[]),
            Err(Exclude::Excluded(..))
        ));
    }

    #[test]
    fn bodies() {
        let f = parse_body(r#"env, type=int, short=a|b, file="x,y.json""#);
        assert_eq!(
            f[0],
            AttrField {
                key: None,
                value: "env".into(),
                text: "env".into(),
            }
        );
        assert_eq!(f[1].text, " type=int");
        assert_eq!(lookup(&f, 1, "type"), Some("int"));
        assert_eq!(lookup(&f, 1, "short"), Some("a|b"));
        assert_eq!(lookup(&f, 0, "file"), Some("x,y.json"));
        // Go's `ParseAttr`: `=` and `,` inside brackets do not split; `MaybeUnquote` needs
        // matching quotes.
        let a = parse_attr(r#",tag="!T", k=f(a=1, b), x=#y"#);
        assert_eq!(a.lookup(0, ""), Ok(Some("")));
        assert_eq!(a.lookup(1, ""), Ok(None));
        assert_eq!(parse_attr(r#"k=x, "a=b""#).lookup(0, ""), Ok(Some("a=b")));
        assert_eq!(a.lookup(1, "tag"), Ok(Some("!T")));
        assert_eq!(a.lookup(1, "k"), Ok(Some("f(a=1, b)")));
        assert_eq!(a.lookup(1, "x"), Ok(Some("#y")));
        assert_eq!(a.lookup(5, "x"), Err("field does not exist".to_owned()));
        assert!(parse_attr("a, b)").err.is_some());
    }
}
