//! Go's internal/astinternal.DebugStr, used for suggested corrections.
use crate::{Node, NodeId, Tree};
use cuecue_syntax::{Ast, ExprId};

/// Render a parameter term using the compiler's compact diagnostic syntax.
pub fn debug_expr(ast: &Ast, src: &str, expr: ExprId) -> String {
    debug_node(crate::lower::expression(ast, src, expr))
}

/// Render a field label, including a prefix alias, in diagnostic syntax.
pub fn debug_label(ast: &Ast, src: &str, field: &cuecue_syntax::Field) -> String {
    debug_node(crate::lower::field_label(ast, src, field))
}

fn debug_node((tree, root): (Tree<'_>, NodeId)) -> String {
    let mut out = String::new();
    node(&tree, root, &mut out);
    out
}

fn sequence(t: &Tree<'_>, ids: &[NodeId], sep: &str, s: &mut String) {
    for (i, &id) in ids.iter().enumerate() {
        if i != 0 {
            s.push_str(sep);
        }
        node(t, id, s);
    }
}

fn node(t: &Tree<'_>, id: NodeId, s: &mut String) {
    crate::grow(|| {
        let comments = t.comments(id);
        if !comments.is_empty() {
            s.push('<');
            sequence(t, comments, "", s);
        }
        render(t, id, s);
        if !comments.is_empty() {
            s.push('>');
        }
    });
}

fn render(t: &Tree<'_>, id: NodeId, s: &mut String) {
    let emit = |n: &NodeId, s: &mut String| node(t, *n, s);
    match t.node(id) {
        Node::BadExpr { .. } => s.push_str("<*ast.BadExpr>"),
        Node::BadDecl { .. } => s.push_str("<*ast.BadDecl>"),
        Node::Bottom { .. } => s.push_str("_|_"),
        Node::BasicLit { value, .. }
        | Node::Ident { name: value, .. }
        | Node::Attribute { text: value, .. } => s.push_str(t.text(*value)),
        Node::Interpolation { elts } => sequence(t, elts, "", s),
        Node::Struct { hash, elts, .. } | Node::List { hash, elts, .. } => {
            if hash.is_valid() {
                s.push('#');
            }
            let (left, right) = if matches!(t.node(id), Node::List { .. }) {
                ('[', ']')
            } else {
                ('{', '}')
            };
            s.push(left);
            sequence(t, elts, ", ", s);
            s.push(right);
        }
        Node::Ellipsis { ty, .. } => {
            s.push_str("...");
            if let Some(ty) = ty {
                emit(ty, s);
            }
        }
        Node::Func {
            params,
            ellipsis,
            ret,
            body,
            ..
        } => {
            s.push_str("func(");
            sequence(t, params, ", ", s);
            if ellipsis.is_valid() {
                if !params.is_empty() {
                    s.push_str(", ");
                }
                s.push_str("...");
            }
            s.push(')');
            if let Some(ret) = ret {
                s.push_str(" -> ");
                emit(ret, s);
            }
            if let Some(body) = body {
                s.push_str(": ");
                emit(body, s);
            }
        }
        Node::FuncParam(f) | Node::Field(f) => {
            if let Some(label) = &f.label {
                emit(label, s);
                if let Some(alias) = &f.alias {
                    emit(alias, s);
                }
                s.push_str(f.constraint.as_str());
                if f.value.is_some() {
                    s.push_str(": ");
                }
            }
            if let Some(value) = &f.value {
                emit(value, s);
            }
            if let Some(default) = &f.default {
                s.push_str(" = ");
                emit(default, s);
            }
            for a in &f.attrs {
                s.push(' ');
                emit(a, s);
            }
        }
        Node::PostfixAlias { label, field, .. } => {
            s.push('~');
            if let Some(label) = label {
                s.push('(');
                emit(label, s);
                s.push(',');
            }
            emit(field, s);
            if label.is_some() {
                s.push(')');
            }
        }
        Node::Let { ident, expr, .. } | Node::Alias { ident, expr } => {
            if matches!(t.node(id), Node::Let { .. }) {
                s.push_str("let ");
            }
            emit(ident, s);
            s.push('=');
            emit(expr, s);
        }
        Node::Comprehension {
            clauses,
            value,
            fallback,
        } => {
            for clause in clauses {
                emit(clause, s);
                s.push(' ');
            }
            emit(value, s);
            if let Some(fb) = fallback {
                let otherwise = clauses.len() > 1
                    || clauses
                        .first()
                        .is_some_and(|&n| matches!(t.node(n), Node::For { .. }));
                s.push_str(if otherwise { " otherwise " } else { " else " });
                emit(fb, s);
            }
        }
        Node::For {
            key, value, source, ..
        } => {
            s.push_str("for ");
            if let Some(key) = key {
                emit(key, s);
                s.push_str(": ");
            }
            emit(value, s);
            s.push_str(" in ");
            emit(source, s);
        }
        Node::If { cond, .. } => {
            s.push_str("if ");
            emit(cond, s);
        }
        Node::Try { ident, expr, .. } => {
            s.push_str("try");
            if let (Some(name), Some(x)) = (ident, expr) {
                s.push(' ');
                emit(name, s);
                s.push_str(" = ");
                emit(x, s);
            }
        }
        Node::Fallback { body, .. } | Node::Embed { expr: body } => emit(body, s),
        Node::Paren { x, .. } => {
            s.push('(');
            emit(x, s);
            s.push(')');
        }
        Node::Selector { x, sel } => {
            emit(x, s);
            s.push('.');
            emit(sel, s);
        }
        Node::Index { x, index, .. } => {
            emit(x, s);
            s.push('[');
            emit(index, s);
            s.push(']');
        }
        Node::Slice { x, low, high, .. } => {
            emit(x, s);
            s.push('[');
            if let Some(lo) = low {
                emit(lo, s);
            }
            s.push(':');
            if let Some(hi) = high {
                emit(hi, s);
            }
            s.push(']');
        }
        Node::Call {
            fun,
            args,
            labels,
            ellipsis,
            ..
        } => {
            emit(fun, s);
            s.push('(');
            for (i, a) in args.iter().enumerate() {
                if i != 0 {
                    s.push_str(", ");
                }
                if let Some(Some(label)) = labels.get(i) {
                    emit(label, s);
                    s.push_str(": ");
                }
                emit(a, s);
            }
            if ellipsis.is_valid() {
                if !args.is_empty() {
                    s.push_str(", ");
                }
                s.push_str("...");
            }
            s.push(')');
        }
        Node::Unary { op, x, .. } => {
            s.push_str(op.as_str());
            emit(x, s);
        }
        Node::Postfix { op, x, .. } => {
            emit(x, s);
            s.push_str(op.as_str());
        }
        Node::Binary { x, op, y, .. } => {
            emit(x, s);
            let op = op.as_str();
            let word = op.starts_with(|c: char| c.is_ascii_lowercase());
            if word {
                s.push(' ');
            }
            s.push_str(op);
            if word {
                s.push(' ');
            }
            emit(y, s);
        }
        Node::CommentGroup {
            doc,
            line,
            position,
            list,
        } => {
            s.push('[');
            if *doc {
                s.push('d');
            }
            if *line {
                s.push('l');
            }
            s.push_str(&position.to_string());
            for (i, c) in list.iter().enumerate() {
                if i > 0 {
                    s.push(' ');
                }
                s.push_str(t.text(c.text));
            }
            s.push_str("] ");
        }
        Node::File { decls } => sequence(t, decls, ", ", s),
        Node::Package { name, .. } => {
            s.push_str("package ");
            emit(name, s);
        }
        Node::ImportDecl { lparen, specs, .. } => {
            s.push_str("import ");
            if lparen.is_valid() {
                s.push_str("( ");
            }
            sequence(t, specs, ", ", s);
            if lparen.is_valid() {
                s.push_str(" )");
            }
        }
        Node::ImportSpec { name, path } => {
            if let Some(name) = name {
                emit(name, s);
                s.push(' ');
            }
            emit(path, s);
        }
    }
}
