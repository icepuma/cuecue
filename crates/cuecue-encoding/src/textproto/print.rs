//! txtpbfmt's `printer` package.

use super::ast::{Node, Value};

const INDENT: &str = "  ";

/// The nodes as formatted text at indentation `depth` (txtpbfmt's `parser.Pretty`).
pub fn pretty(nodes: &[Node], depth: usize) -> String {
    let nodes = remove_deleted(nodes);
    let mut out = String::new();
    write_nodes(&mut out, &nodes, depth, false, false);
    out
}

fn remove_deleted(nodes: &[Node]) -> Vec<Node> {
    let mut res = Vec::new();
    let mut add_empty_line = false;
    for n in nodes {
        if n.deleted {
            if n.pre_comments.first().is_some_and(String::is_empty) {
                add_empty_line = true;
            }
            continue;
        }
        let mut n = n.clone();
        if let Some(cs) = &n.children
            && !cs.is_empty()
        {
            n.children = Some(remove_deleted(cs));
        }
        if add_empty_line && n.pre_comments.first().is_none_or(|c| !c.is_empty()) {
            n.pre_comments.insert(0, String::new());
        }
        add_empty_line = false;
        res.push(n);
    }
    res
}

fn write_node(
    out: &mut String,
    nd: &Node,
    depth: usize,
    same_line: bool,
    as_list: bool,
    index: usize,
    last_non_comment: usize,
) {
    if !nd.raw.is_empty() {
        out.push_str(&nd.raw);
        return;
    }
    let indent = if same_line {
        " ".to_owned()
    } else {
        INDENT.repeat(depth)
    };
    for c in &nd.pre_comments {
        if c.is_empty() {
            if !(depth == 0 && index == 0) {
                out.push('\n');
            }
            continue;
        }
        out.push_str(&indent);
        out.push_str(c);
        out.push('\n');
    }
    if nd.is_comment_only() {
        return;
    }
    out.push_str(&indent);
    if !nd.name.is_empty() {
        out.push_str(&nd.name);
        if !nd.skip_colon {
            out.push(':');
        }
        let single = nd.values.len() == 1 && nd.values[0].pre_comments.is_empty();
        if nd.children.is_some() || single || nd.values_as_list {
            if nd.put_single_value_on_next_line {
                out.push('\n');
                out.push_str(&indent);
                out.push_str(INDENT);
            } else {
                out.push(' ');
            }
        }
    }
    let vindent = format!("{indent}{INDENT}");
    if nd.values_as_list {
        write_values_as_list(out, nd, &nd.values, &vindent);
    } else if !nd.values.is_empty() {
        write_values(out, nd, &nd.values, &vindent);
    }
    if let Some(cs) = &nd.children {
        let same = same_line || nd.children_same_line;
        let (open, close) = if nd.children_as_list {
            ("[", "]")
        } else if nd.is_angle_bracket {
            ("<", ">")
        } else {
            ("{", "}")
        };
        if same && cs.is_empty() {
            out.push_str(open);
            out.push_str(close);
        } else if same {
            out.push_str(open);
            write_nodes(out, cs, depth + 1, true, nd.children_as_list);
            out.push(' ');
            out.push_str(close);
        } else {
            out.push_str(open);
            out.push('\n');
            write_nodes(out, cs, depth + 1, false, nd.children_as_list);
            out.push_str(&INDENT.repeat(depth));
            out.push_str(close);
        }
    }
    if as_list && index < last_non_comment {
        out.push(',');
    }
    if (nd.children.is_some() || nd.values_as_list) && !nd.closing_brace_comment.is_empty() {
        out.push_str(INDENT);
        out.push_str(&nd.closing_brace_comment);
    }
}

fn write_nodes(out: &mut String, nodes: &[Node], depth: usize, same_line: bool, as_list: bool) {
    let last_non_comment = if as_list {
        nodes
            .iter()
            .rposition(|n| !n.is_comment_only())
            .unwrap_or(0)
    } else {
        0
    };
    for (i, n) in nodes.iter().enumerate() {
        write_node(out, n, depth, same_line, as_list, i, last_non_comment);
        if !same_line && n.raw.is_empty() && !n.is_comment_only() {
            out.push('\n');
        }
    }
}

fn write_values(out: &mut String, nd: &Node, vals: &[Value], indent: &str) {
    let sep = if vals.len() == 1 && vals[0].pre_comments.is_empty() {
        String::new()
    } else {
        format!("\n{indent}")
    };
    for v in vals {
        out.push_str(&sep);
        for c in &v.pre_comments {
            out.push_str(c);
            out.push_str(&sep);
        }
        out.push_str(&v.value);
        if !v.inline_comment.is_empty() {
            out.push_str(INDENT);
            out.push_str(&v.inline_comment);
        }
    }
    for c in &nd.post_values_comments {
        out.push_str(&sep);
        out.push_str(c);
    }
}

fn write_values_as_list(out: &mut String, nd: &Node, vals: &[Value], indent: &str) {
    let same_line = nd.children_same_line
        && nd.post_values_comments.is_empty()
        && vals
            .iter()
            .all(|v| v.pre_comments.is_empty() && v.inline_comment.is_empty());
    let sep = if same_line {
        String::new()
    } else {
        format!("\n{indent}")
    };
    out.push('[');
    for (i, v) in vals.iter().enumerate() {
        for c in &v.pre_comments {
            out.push_str(&sep);
            out.push_str(c);
        }
        out.push_str(&sep);
        out.push_str(&v.value);
        if i + 1 < vals.len() {
            out.push(',');
            if same_line {
                out.push(' ');
            }
        }
        if !v.inline_comment.is_empty() {
            out.push_str(INDENT);
            out.push_str(&v.inline_comment);
        }
    }
    for c in &nd.post_values_comments {
        out.push_str(&sep);
        out.push_str(c);
    }
    out.push_str(&sep.replacen(INDENT, "", 1));
    out.push(']');
}

#[cfg(test)]
mod tests {
    use super::super::parse::parse;
    use super::pretty;

    #[test]
    fn round_trip() {
        let src = "# c\na: 1  # l\nb {\n  c: \"x\"\n}\nd: [1, 2]\ne { f: 1 }\n";
        assert_eq!(pretty(&parse(src.as_bytes()).unwrap(), 0), src);
    }
}
