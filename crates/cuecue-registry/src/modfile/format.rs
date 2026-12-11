//! Rendering a module file the way `cue mod tidy` writes it (Go's `format.Node` of the
//! module file's data).

use super::Lit;
use crate::module;
use std::fmt::Write as _;

pub(super) enum Line {
    /// `key value`, aligned with neighbours of the same indent and label depth.
    Field {
        indent: usize,
        key: String,
        depth: usize,
        value: String,
    },
    Raw(String),
}

pub(super) fn emit_field(out: &mut Vec<Line>, indent: usize, key: String, depth: usize, v: &Lit) {
    match v {
        Lit::Struct(f) if f.len() == 1 => {
            let (k, v) = &f[0];
            emit_field(
                out,
                indent,
                format!("{key} {}", quote_label(k)),
                depth + 1,
                v,
            );
        }
        Lit::Struct(f) if !f.is_empty() => {
            out.push(Line::Raw(format!("{}{key} {{", "\t".repeat(indent))));
            for (k, v) in f {
                emit_field(out, indent + 1, quote_label(k), 1, v);
            }
            out.push(Line::Raw(format!("{}}}", "\t".repeat(indent))));
        }
        Lit::Struct(_) | Lit::List(_) => out.push(Line::Raw(format!(
            "{}{key} {}",
            "\t".repeat(indent),
            render_inline(v)
        ))),
        _ => out.push(Line::Field {
            indent,
            key,
            depth,
            value: render_inline(v),
        }),
    }
}

pub(super) fn render_lines(lines: &[Line]) -> String {
    let mut s = String::new();
    let mut i = 0;
    while i < lines.len() {
        match &lines[i] {
            Line::Raw(r) => {
                s.push_str(r);
                s.push('\n');
                i += 1;
            }
            Line::Field { indent, depth, .. } => {
                let group = lines[i..]
                    .iter()
                    .take_while(|l| matches!(l, Line::Field { indent: n, depth: d, .. } if n == indent && d == depth))
                    .count();
                let width = lines[i..i + group]
                    .iter()
                    .map(|l| {
                        if let Line::Field { key, .. } = l {
                            key.chars().count()
                        } else {
                            0
                        }
                    })
                    .max()
                    .unwrap_or(0);
                for l in &lines[i..i + group] {
                    if let Line::Field {
                        indent, key, value, ..
                    } = l
                    {
                        let pad = width + 1 - key.chars().count();
                        let _ =
                            writeln!(s, "{}{key}{}{value}", "\t".repeat(*indent), " ".repeat(pad));
                    }
                }
                i += group;
            }
        }
    }
    s
}

pub(super) fn render_inline(v: &Lit) -> String {
    match v {
        Lit::Null => "null".into(),
        Lit::Bool(b) => b.to_string(),
        Lit::Number(n) => n.clone(),
        Lit::String(s) => quote(s),
        Lit::List(l) => format!(
            "[{}]",
            l.iter().map(render_inline).collect::<Vec<_>>().join(", ")
        ),
        Lit::Struct(f) => format!(
            "{{{}}}",
            f.iter()
                .map(|(k, v)| format!("{} {}", quote_label(k), render_inline(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Struct fields sorted by key, recursively, as Go's map encoding does.
pub(super) fn sorted(v: &Lit) -> Lit {
    match v {
        Lit::Struct(f) => {
            let mut f: Vec<_> = f.iter().map(|(k, v)| (k.clone(), sorted(v))).collect();
            f.sort_by(|a, b| a.0.cmp(&b.0));
            Lit::Struct(f)
        }
        Lit::List(l) => Lit::List(l.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

pub(super) fn quote_label(k: &str) -> String {
    if module::is_ident(k) && !k.starts_with('#') && !k.starts_with('_') {
        format!("{k}:")
    } else {
        format!("{}:", quote(k))
    }
}

fn quote(s: &str) -> String {
    let mut q = String::with_capacity(s.len() + 2);
    q.push('"');
    for c in s.chars() {
        match c {
            '"' => q.push_str("\\\""),
            '\\' => q.push_str("\\\\"),
            '\n' => q.push_str("\\n"),
            '\t' => q.push_str("\\t"),
            '\r' => q.push_str("\\r"),
            c if c.is_control() => {
                let _ = write!(q, "\\u{:04x}", c as u32);
            }
            c => q.push(c),
        }
    }
    q.push('"');
    q
}
