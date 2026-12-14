//! Go reflect.StructTag lookup and CUE attribute serialization.
use super::{BTreeMap, Expr, File, quote, unquote};
use std::fmt::Write as _;

pub(super) fn key(codec: &str) -> &str {
    if codec == "jsonv2" { "json" } else { codec }
}

pub(super) type Tags = BTreeMap<String, String>;

pub(super) fn parse(field: &crate::go::ast::Field) -> Tags {
    let mut tags = Tags::new();
    let Some(raw) = field.tag.as_ref().and_then(|t| unquote(&t.value)) else {
        return tags;
    };
    let mut s = raw.as_str();
    while !s.is_empty() {
        s = s.trim_start_matches(' ');
        let Some((name, rest)) = s.split_once(':') else {
            break;
        };
        if name.is_empty()
            || name.bytes().any(|b| b <= b' ' || b == b'"' || b == 127)
            || !rest.starts_with('"')
        {
            break;
        }
        let mut i = 1;
        let bytes = rest.as_bytes();
        while i < bytes.len() && bytes[i] != b'"' {
            i += if bytes[i] == b'\\' { 2 } else { 1 };
        }
        let Some(value) = rest.get(..=i).and_then(unquote) else {
            break;
        };
        tags.entry(name.to_owned()).or_insert(value);
        s = &rest[i + 1..];
    }
    tags
}

fn attr(out: &mut String, name: &str, body: &str) {
    let text = format!("@{name}({body})");
    let parsed = cuecue_syntax::parse_file(&text, cuecue_syntax::FileId(0));
    if parsed.is_ok()
        && parsed.ast.file.decls.is_empty()
        && parsed.ast.file.attrs.len == 1
        && parsed.ast[parsed.ast.file.attrs][0].body(&text) == body
    {
        out.push(' ');
        out.push_str(&text);
    } else {
        let _ = write!(out, " @{name}({})", quote(body));
    }
}

pub(super) fn attributes(
    out: &mut String,
    tags: &Tags,
    name: &str,
    original: &str,
    go: &str,
    cue: &str,
) {
    let typ = cue.replace("_#", "").replace('#', "");
    if name != original || go != typ {
        let mut body = if name == original {
            String::new()
        } else {
            original.to_owned()
        };
        if go != typ {
            body.push(',');
            if go.contains(['#', '"', '\'', ',', '(', ')', '=']) {
                body.push_str(&quote(go));
            } else {
                body.push_str(go);
            }
        }
        attr(out, "go", &body);
    }
    if let Some(proto) = tags.get("protobuf").filter(|p| !p.is_empty()) {
        let mut items: Vec<_> = proto
            .split(',')
            .filter(|s| s.strip_prefix("name=") != Some(name))
            .map(str::to_owned)
            .collect();
        if items.len() >= 2 {
            items.swap(0, 1);
        }
        if items.len() > 2
            && items[1] == "bytes"
            && let (Some(k), Some(v)) = (tags.get("protobuf_key"), tags.get("protobuf_val"))
        {
            items[1] = format!(
                "map[{}]{}",
                k.split(',').next().unwrap_or_default(),
                v.split(',').next().unwrap_or_default()
            );
        }
        attr(out, "protobuf", &items.join(","));
    }
    for key in ["xml", "toml"] {
        if let Some(body) = tags.get(key).filter(|s| !s.is_empty()) {
            attr(out, key, body);
        }
    }
}

pub(super) fn expr_name<'a>(
    file: &File,
    x: &'a Expr,
    length: &mut impl FnMut(&'a Expr) -> String,
) -> String {
    qualified_name(file, x, length, &|_| None)
}

pub(super) fn qualified_name<'a>(
    file: &File,
    x: &'a Expr,
    length: &mut impl FnMut(&'a Expr) -> String,
    qualify: &impl Fn(&'a Expr) -> Option<String>,
) -> String {
    if matches!(
        x,
        Expr::StructType { .. } | Expr::Index { .. } | Expr::IndexList { .. }
    ) && let Some(name) = qualify(x)
    {
        return name;
    }
    match x {
        Expr::Star { x, .. } => format!("*{}", qualified_name(file, x, length, qualify)),
        Expr::Paren { x, .. } => qualified_name(file, x, length, qualify),
        Expr::ArrayType { len, elt, .. } => format!(
            "[{}]{}",
            len.as_deref().map_or_else(String::new, &mut *length),
            qualified_name(file, elt, length, qualify)
        ),
        Expr::MapType { key, value, .. } => {
            format!(
                "map[{}]{}",
                qualified_name(file, key, length, qualify),
                qualified_name(file, value, length, qualify)
            )
        }
        Expr::InterfaceType { methods, .. } if methods.list.is_empty() => "interface{}".into(),
        Expr::InterfaceType { methods, .. } => {
            if let Some(name) = qualify(x) {
                return name;
            }
            let mut rows = Vec::new();
            for f in &methods.list {
                if let Some(t) = &f.typ {
                    if f.names.is_empty() {
                        rows.push(qualified_name(file, t, length, qualify));
                    } else {
                        let sig = qualified_name(file, t, length, qualify);
                        rows.push(format!(
                            "{}{}",
                            f.names[0].name,
                            sig.strip_prefix("func").unwrap_or(&sig)
                        ));
                    }
                }
            }
            format!("interface{{{}}}", rows.join("; "))
        }
        Expr::StructType { fields, .. } => {
            let mut rows = Vec::new();
            for f in &fields.list {
                let Some(t) = &f.typ else { continue };
                let tag = f
                    .tag
                    .as_ref()
                    .and_then(|v| unquote(&v.value))
                    .map_or_else(String::new, |v| {
                        format!(" {}", cuecue_syntax::literal::go_quote(&v))
                    });
                if f.names.is_empty() {
                    rows.push(format!("{}{tag}", qualified_name(file, t, length, qualify)));
                }
                for n in &f.names {
                    rows.push(format!(
                        "{} {}{tag}",
                        n.name,
                        qualified_name(file, t, length, qualify)
                    ));
                }
            }
            format!("struct{{{}}}", rows.join("; "))
        }
        Expr::Index { x, index, .. } => format!(
            "{}[{}]",
            qualified_name(file, x, length, qualify),
            qualified_name(file, index, length, qualify)
        ),
        Expr::IndexList { x, indices, .. } => {
            let base = qualified_name(file, x, length, qualify);
            let args = indices
                .iter()
                .map(|arg| qualified_name(file, arg, length, qualify))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{base}[{args}]")
        }
        Expr::Ident(_) | Expr::Selector { .. } | Expr::FuncType(_) | Expr::ChanType { .. } => {
            qualify(x).unwrap_or_else(|| file.text(x).to_owned())
        }
        _ => file.text(x).to_owned(),
    }
}
