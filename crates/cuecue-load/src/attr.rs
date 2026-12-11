//! Attribute bodies (`@tag(name, type=int)`, `@embed(file="a.json")`) and build attributes
//! (`@if(expr)`, `@ignore()`), after Go's `internal.ParseAttr` and `internal/buildattr`.

use cuecue_syntax::literal::unquote;
use cuecue_syntax::{Ast, Attribute, BinaryOp, Decl, ExprId, ExprKind, UnaryOp, parse_file};

/// One comma-separated element of an attribute body: `key=value` or a bare `value`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttrField {
    pub(crate) key: Option<String>,
    /// The value, unquoted if it is a string literal.
    pub(crate) value: String,
}

/// Splits an attribute body at top-level commas, respecting quotes and brackets.
pub(crate) fn parse_body(body: &str) -> Vec<AttrField> {
    let mut parts = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None::<char>, 0usize);
    let mut chars = body.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match (quote, c) {
            (Some(_), '\\') => {
                chars.next();
            }
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth -= 1,
            (None, ',') if depth == 0 => {
                parts.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&body[start..]);
    parts
        .into_iter()
        .map(|p| {
            let (key, value) = match p.split_once('=') {
                Some((k, v)) if is_ident(k.trim()) => (Some(k.trim().to_owned()), v.trim()),
                _ => (None, p.trim()),
            };
            let value = if value.starts_with(['"', '\'', '#']) {
                unquote(value)
                    .ok()
                    .and_then(|u| u.into_string().ok())
                    .unwrap_or_else(|| value.to_owned())
            } else {
                value.to_owned()
            };
            AttrField { key, value }
        })
        .collect()
}

/// The value of `key=` among the fields from index `from` on (Go's `Attr.Lookup`).
pub(crate) fn lookup<'a>(fields: &'a [AttrField], from: usize, key: &str) -> Option<&'a str> {
    fields
        .iter()
        .skip(from)
        .find(|f| f.key.as_deref() == Some(key))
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
                value: "env".into()
            }
        );
        assert_eq!(lookup(&f, 1, "type"), Some("int"));
        assert_eq!(lookup(&f, 1, "short"), Some("a|b"));
        assert_eq!(lookup(&f, 0, "file"), Some("x,y.json"));
    }
}
