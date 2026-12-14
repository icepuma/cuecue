//! Form qualifiers (`data: x.cue`, `graph: x.cue`), after Go's `internal/filetypes` forms and
//! the validator of `internal/encoding`: a CUE file read in such a form may only use the
//! constructs the form allows.

use cuecue_syntax::{Ast, Decl, ExprKind, Label, UnaryOp};

/// A form a qualifier may name (`schema` checks nothing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Schema,
    Graph,
    Dag,
    Data,
}

impl Form {
    pub(crate) fn from_qualifier(q: &str) -> Option<Form> {
        Some(match q {
            "schema" => Form::Schema,
            "graph" => Form::Graph,
            "dag" => Form::Dag,
            "data" => Form::Data,
            _ => return None,
        })
    }

    /// The forms that an uninterpreted input encoding can represent.
    /// Schema interpretations determine their own supported forms.
    pub(crate) fn check_encoding(
        self,
        kind: crate::FileKind,
        mode: &str,
    ) -> Result<(), crate::LoadError> {
        use crate::FileKind;
        let allowed = match kind {
            FileKind::Json
            | FileKind::Jsonl
            | FileKind::Toml
            | FileKind::Ini(_)
            | FileKind::XmlKoala
            | FileKind::Unsupported("xml") => self == Form::Data,
            FileKind::Yaml => self != Form::Schema,
            FileKind::Unsupported("proto") => matches!(self, Form::Graph | Form::Schema),
            _ => true,
        };
        if !allowed {
            return Err(crate::LoadError::new(format!(
                "form {:?} is not supported for encoding {:?} in {mode} mode",
                self.name(),
                kind.encoding()
            )));
        }
        Ok(())
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Form::Schema => "schema",
            Form::Graph => "graph",
            Form::Dag => "dag",
            Form::Data => "data",
        }
    }
}

/// The offset of each `import` declaration's keyword.
fn import_decls(ast: &Ast, src: &str) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    for spec in &ast[ast.file.imports] {
        let at = src[..spec.span.start as usize]
            .rfind("import")
            .map_or(spec.span.start, |i| u32::try_from(i).unwrap_or(u32::MAX));
        if out.last() != Some(&at) {
            out.push(at);
        }
    }
    out
}

fn issue(form: Form, what: &str, at: u32) -> (String, u32) {
    (format!("{what} not allowed in {} mode", form.name()), at)
}

/// Go's `parser.ImportsOnly` includes the package clause and imports.
pub(crate) fn validate_header(ast: &Ast, src: &str, form: Form) -> Vec<(String, u32)> {
    let mut errs = Vec::new();
    if form == Form::Data
        && let Some(package) = ast.file.package
    {
        errs.push(issue(form, "references", package.span.start));
    }
    if form != Form::Schema {
        for at in import_decls(ast, src) {
            if errs.len() > 10 {
                break;
            }
            errs.push(issue(form, "imports", at));
        }
    }
    errs
}

enum Node {
    Expr(cuecue_syntax::ExprId),
    Decl(Decl),
}

/// The constructs of `ast` that `form` does not allow, as messages with offsets, in source
/// order (Go stops descending after 10 errors).
pub(crate) fn validate(ast: &Ast, src: &str, form: Form) -> Vec<(String, u32)> {
    if form == Form::Schema {
        return Vec::new();
    }
    let refs = form != Form::Data;
    let mut errs = validate_header(ast, src, form);
    let mut stack: Vec<Node> = ast[ast.file.decls]
        .iter()
        .rev()
        .map(|&d| Node::Decl(d))
        .collect();
    while let Some(n) = stack.pop() {
        if errs.len() > 10 {
            break;
        }
        let mut fail = |what: &str, at: u32| errs.push(issue(form, what, at));
        match n {
            Node::Decl(d) => match d {
                Decl::Field(f) => {
                    let at = f.span.start;
                    if let Label::Ident(id) = f.label {
                        let name = id.span.text(src);
                        if name.starts_with('#') || name.starts_with("_#") {
                            fail("definitions", at);
                        }
                    }
                    let dynamic = match f.label {
                        Label::Dynamic(_) | Label::Pattern(_) => true,
                        Label::String(e) => !matches!(ast[e].kind, ExprKind::String),
                        _ => false,
                    };
                    if dynamic {
                        fail("optional fields", at);
                    }
                    stack.push(Node::Expr(f.value));
                }
                Decl::Embed(e) | Decl::Comprehension(e) => stack.push(Node::Expr(e)),
                Decl::Let { span, .. } => {
                    if !refs {
                        fail("references", span.start);
                    }
                }
                Decl::Ellipsis(sp) => fail("ellipsis", sp.start),
                _ => {}
            },
            Node::Expr(e) => {
                let at = ast[e].span.start;
                match ast[e].kind {
                    ExprKind::Struct { decls, .. } => {
                        stack.extend(ast[decls].iter().rev().map(|&d| Node::Decl(d)));
                    }
                    ExprKind::List { elems, .. } => {
                        stack.extend(ast[elems].iter().rev().map(|&x| Node::Expr(x)));
                    }
                    ExprKind::Unary { op, x } => match op {
                        UnaryOp::Default => fail("default values", at),
                        UnaryOp::Pos | UnaryOp::Neg => match ast[x].kind {
                            ExprKind::Int | ExprKind::Float | ExprKind::String => {}
                            _ => fail("expressions", at),
                        },
                        UnaryOp::Not => fail("expressions", at),
                        _ => fail("constraints", at),
                    },
                    ExprKind::Binary { .. }
                    | ExprKind::Paren(_)
                    | ExprKind::Index { .. }
                    | ExprKind::Slice { .. }
                    | ExprKind::Call { .. }
                    | ExprKind::Comprehension(_)
                    | ExprKind::Interpolation { .. }
                    | ExprKind::Func(_) => fail("expressions", at),
                    ExprKind::Ellipsis(_) => fail("ellipsis", at),
                    ExprKind::Ident(_) if !refs => fail("references", at),
                    ExprKind::Selector { x, .. } if refs => stack.push(Node::Expr(x)),
                    ExprKind::Alias { expr, .. } if refs => stack.push(Node::Expr(expr)),
                    ExprKind::Selector { .. } | ExprKind::Alias { .. } => {
                        fail("references", at);
                    }
                    ExprKind::Optional(x) | ExprKind::Open(x) => stack.push(Node::Expr(x)),
                    _ => {}
                }
            }
        }
    }
    errs
}
