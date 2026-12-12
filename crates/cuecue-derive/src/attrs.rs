//! `#[serde(...)]`, `#[cue(...)]` and doc attributes.

use std::fmt::Write as _;

use syn::meta::ParseNestedMeta;
use syn::{Attribute, Expr, LitStr, Token};

use crate::case::Rule;

/// Container (struct or enum) attributes.
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Container {
    pub(crate) doc: String,
    pub(crate) rename: Option<String>,
    pub(crate) rename_all: Option<Rule>,
    pub(crate) rename_all_fields: Option<Rule>,
    pub(crate) deny_unknown_fields: bool,
    pub(crate) tag: Option<String>,
    pub(crate) content: Option<String>,
    pub(crate) untagged: bool,
    pub(crate) default: bool,
    pub(crate) transparent: bool,
}

/// `#[serde(default)]` or `#[serde(default = "path")]`.
pub(crate) enum SerdeDefault {
    Std,
    Path(syn::Path),
}

/// Field attributes.
#[derive(Default)]
pub(crate) struct Field {
    pub(crate) doc: String,
    pub(crate) rename: Option<String>,
    pub(crate) skip: bool,
    /// Missing on input or output: `skip_serializing(_if)`, `skip_deserializing`.
    pub(crate) optional: bool,
    pub(crate) default: Option<SerdeDefault>,
    pub(crate) flatten: bool,
    /// ` & c` suffixes from `#[cue(regex, min, max, expr)]`.
    pub(crate) constraints: String,
    pub(crate) ty: Option<String>,
    pub(crate) cue_default: Option<String>,
}

/// Variant attributes.
#[derive(Default)]
pub(crate) struct Variant {
    pub(crate) rename: Option<String>,
    pub(crate) rename_all: Option<Rule>,
    pub(crate) skip: bool,
}

fn doc(attrs: &[Attribute]) -> String {
    let mut lines = Vec::new();
    for a in attrs {
        if let syn::Meta::NameValue(nv) = &a.meta
            && nv.path.is_ident("doc")
            && let Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) = &nv.value
        {
            lines.push(s.value());
        }
    }
    lines.join("\n")
}

/// Parses each `#[serde(...)]` item with `f`; unknown items are skipped (serde checks them).
fn serde_items(
    attrs: &[Attribute],
    mut f: impl FnMut(&str, &ParseNestedMeta<'_>) -> syn::Result<bool>,
) -> syn::Result<()> {
    for a in attrs.iter().filter(|a| a.path().is_ident("serde")) {
        a.parse_nested_meta(|meta| {
            let key = meta.path.get_ident().map(ToString::to_string);
            if !f(key.as_deref().unwrap_or(""), &meta)? {
                skip(&meta)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn skip(meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
    if meta.input.peek(Token![=]) {
        meta.value()?.parse::<Expr>()?;
    } else if meta.input.peek(syn::token::Paren) {
        meta.parse_nested_meta(|m| skip(&m))?;
    }
    Ok(())
}

fn string(meta: &ParseNestedMeta<'_>) -> syn::Result<String> {
    Ok(meta.value()?.parse::<LitStr>()?.value())
}

/// `rename = "x"` or `rename(serialize = "x", deserialize = "y")`: the serialized name.
fn ser_name(meta: &ParseNestedMeta<'_>) -> syn::Result<Option<String>> {
    if meta.input.peek(Token![=]) {
        return string(meta).map(Some);
    }
    let mut out = None;
    meta.parse_nested_meta(|m| {
        if m.path.is_ident("serialize") {
            out = Some(string(&m)?);
        } else {
            skip(&m)?;
        }
        Ok(())
    })?;
    Ok(out)
}

fn rule(meta: &ParseNestedMeta<'_>) -> syn::Result<Option<Rule>> {
    match ser_name(meta)? {
        None => Ok(None),
        Some(s) => Rule::parse(&s)
            .map(Some)
            .ok_or_else(|| meta.error(format!("unknown rename rule `{s}`"))),
    }
}

pub(crate) fn container(attrs: &[Attribute]) -> syn::Result<Container> {
    let mut c = Container {
        doc: doc(attrs),
        ..Container::default()
    };
    serde_items(attrs, |k, m| {
        match k {
            "rename" => c.rename = ser_name(m)?,
            "rename_all" => c.rename_all = rule(m)?,
            "rename_all_fields" => c.rename_all_fields = rule(m)?,
            "deny_unknown_fields" => c.deny_unknown_fields = true,
            "tag" => c.tag = Some(string(m)?),
            "content" => c.content = Some(string(m)?),
            "untagged" => c.untagged = true,
            "default" => {
                c.default = true;
                return Ok(false);
            }
            "transparent" => c.transparent = true,
            _ => return Ok(false),
        }
        Ok(true)
    })?;
    for a in attrs.iter().filter(|a| a.path().is_ident("cue")) {
        a.parse_nested_meta(|m| Err(m.error("no `#[cue(...)]` attributes apply to a type")))?;
    }
    Ok(c)
}

pub(crate) fn field(attrs: &[Attribute]) -> syn::Result<Field> {
    let mut f = Field {
        doc: doc(attrs),
        ..Field::default()
    };
    serde_items(attrs, |k, m| {
        match k {
            "rename" => f.rename = ser_name(m)?,
            "skip" => f.skip = true,
            "skip_serializing" | "skip_deserializing" => f.optional = true,
            "skip_serializing_if" => {
                f.optional = true;
                return Ok(false);
            }
            "flatten" => f.flatten = true,
            "default" => {
                f.default = Some(if m.input.peek(Token![=]) {
                    SerdeDefault::Path(m.value()?.parse::<LitStr>()?.parse()?)
                } else {
                    SerdeDefault::Std
                });
            }
            _ => return Ok(false),
        }
        Ok(true)
    })?;
    for a in attrs.iter().filter(|a| a.path().is_ident("cue")) {
        a.parse_nested_meta(|m| {
            let key = m.path.get_ident().map_or_else(String::new, ToString::to_string);
            match key.as_str() {
                "regex" => {
                    let re = string(&m)?;
                    let _ = write!(f.constraints, " & =~{}", quote_cue(&re));
                }
                "min" | "max" => {
                    let op = if key == "min" { ">=" } else { "<=" };
                    let n = number(&m)?;
                    let _ = write!(f.constraints, " & {op}{n}");
                }
                "expr" => {
                    let e = string(&m)?;
                    let _ = write!(f.constraints, " & ({e})");
                }
                "type" => f.ty = Some(string(&m)?),
                "default" => f.cue_default = Some(string(&m)?),
                _ => {
                    return Err(m.error(
                        "unknown cue attribute; expected `regex`, `min`, `max`, `expr`, `type` or `default`",
                    ));
                }
            }
            Ok(())
        })?;
    }
    Ok(f)
}

/// A numeric literal, optionally negated, as CUE text.
fn number(meta: &ParseNestedMeta<'_>) -> syn::Result<String> {
    let e: Expr = meta.value()?.parse()?;
    let (neg, inner) = match &e {
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => ("-", &*u.expr),
        e => ("", e),
    };
    match inner {
        Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Int(i),
            ..
        }) => Ok(format!("{neg}{}", i.base10_digits())),
        Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Float(x),
            ..
        }) => Ok(format!("{neg}{}", x.base10_digits())),
        _ => Err(syn::Error::new_spanned(e, "expected a number")),
    }
}

pub(crate) fn variant(attrs: &[Attribute]) -> syn::Result<Variant> {
    let mut v = Variant::default();
    serde_items(attrs, |k, m| {
        match k {
            "rename" => v.rename = ser_name(m)?,
            "rename_all" => v.rename_all = rule(m)?,
            "skip" | "skip_serializing" => v.skip = true,
            _ => return Ok(false),
        }
        Ok(true)
    })?;
    for a in attrs.iter().filter(|a| a.path().is_ident("cue")) {
        a.parse_nested_meta(|m| Err(m.error("no `#[cue(...)]` attributes apply to a variant")))?;
    }
    Ok(v)
}

/// A CUE string literal (JSON escaping is valid CUE).
pub(crate) fn quote_cue(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A CUE field label: bare when it is a plain identifier, quoted otherwise.
pub(crate) fn label(name: &str) -> String {
    const KEYWORDS: &[&str] = &[
        "package", "import", "for", "in", "if", "let", "true", "false", "null", "func",
    ];
    let mut cs = name.chars();
    let ident = cs.next().is_some_and(|c| c.is_ascii_alphabetic())
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ident && !KEYWORDS.contains(&name) {
        name.to_owned()
    } else {
        quote_cue(name)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn labels() {
        assert_eq!(super::label("a_b1"), "a_b1");
        assert_eq!(super::label("_x"), "\"_x\"");
        assert_eq!(super::label("if"), "\"if\"");
        assert_eq!(super::label("a-b"), "\"a-b\"");
        assert_eq!(super::quote_cue("a\\d\"\n"), r#""a\\d\"\n""#);
    }
}
