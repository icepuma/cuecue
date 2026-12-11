//! Struct literals, fields, lets and comprehensions.

use cuecue_syntax::{
    Clause as AstClause, Constraint, Decl as AstDecl, DeclId, ExprKind, Field, Label as AstLabel,
    Slice, Span, literal,
};

use super::{Binding, Compiler, Frame};
use std::sync::Arc;

use crate::ir::{ArcType, Clause, Comprehension, Decl, ExprId, FieldMeta, Ir, StructLit};
use crate::label::Label;

fn arc_type(c: Constraint) -> ArcType {
    match c {
        Constraint::Regular => ArcType::Member,
        Constraint::Optional => ArcType::Optional,
        Constraint::Required => ArcType::Required,
    }
}

impl Compiler<'_> {
    /// Compiles a struct literal (or a file's declarations when `is_file`).
    pub(crate) fn struct_lit(
        &mut self,
        decls: Slice<AstDecl>,
        closed: bool,
        span: Span,
        is_file: bool,
    ) -> ExprId {
        let pos = self.pos(span);
        self.push_frame(u32::from(!is_file));
        let ast = self.ast;
        let decls_ids = decls.ids();
        let decls = &ast[decls];
        // Bind names first: fields, lets and field aliases are visible in the whole literal.
        for d in decls {
            self.bind_decl(d);
        }
        let mut out = Vec::with_capacity(decls.len());
        for (id, ad) in decls_ids.zip(decls) {
            if let Some(d) = self.decl(ad) {
                if let (
                    AstDecl::Field(f),
                    Decl::Field { value, .. } | Decl::Dynamic { value, .. },
                ) = (ad, &d)
                {
                    self.record_meta(id, f, *value);
                }
                out.push(d);
            }
        }
        self.pop_frame();
        let id = self.prog.add_struct(StructLit {
            decls: out,
            closed,
            legacy_embed: self.legacy_embed,
        });
        self.add(Ir::Struct(id), pos)
    }

    /// The text of a comment group without the `//` markers.
    pub(super) fn comment_text(&self, g: &cuecue_syntax::CommentGroup) -> Arc<str> {
        let lines: Vec<&str> = self.ast[g.comments]
            .iter()
            .map(|c| {
                let t = c.text(self.src);
                let t = t.strip_prefix("//").unwrap_or(t);
                t.strip_prefix(' ').unwrap_or(t)
            })
            .collect();
        Arc::from(lines.join("\n"))
    }

    /// The doc comment of the current file (Go: the comments before the package clause, or
    /// a comment group opening a file without one that documents no declaration).
    pub(super) fn file_doc(&self) -> Option<Arc<str>> {
        let groups = self.ast.comments();
        let docs: Vec<Arc<str>> = match self.ast.file.package {
            Some(p) => groups
                .iter()
                .filter(|g| g.span.end <= p.span.start)
                .map(|g| self.comment_text(g))
                .collect(),
            None => groups
                .first()
                .filter(|g| g.decl.is_none() && self.src[..g.span.start as usize].trim().is_empty())
                .map(|g| self.comment_text(g))
                .into_iter()
                .collect(),
        };
        (!docs.is_empty()).then(|| Arc::from(docs.join("\n")))
    }

    /// Records the doc comment and attributes of field `f` (declaration `id`).
    fn record_meta(&mut self, id: DeclId, f: &Field, value: ExprId) {
        let doc = self.ast.doc_comment(id).map(|g| self.comment_text(g));
        let attrs: Vec<_> = self.ast[f.attrs]
            .iter()
            .map(|a| (Arc::from(a.name(self.src)), Arc::from(a.body(self.src))))
            .collect();
        if doc.is_some() || !attrs.is_empty() {
            self.prog.meta.insert(value, FieldMeta { doc, attrs });
        }
    }

    fn bind_decl(&mut self, d: &AstDecl) {
        match d {
            AstDecl::Field(f) => {
                let label = self.static_label(f.label);
                if let AstLabel::Ident(id) = f.label {
                    let name = self.ast.name(id.name).to_owned();
                    let l = self.ident_label(&name);
                    self.bind(&name, Binding::Field(l));
                }
                if let Some(l) = label {
                    if let Some(a) = f.alias {
                        let n = self.ast.name(a.name).to_owned();
                        self.bind(&n, Binding::Field(l));
                    }
                    if let Some(pa) = f.postfix_alias
                        && !matches!(f.label, AstLabel::Pattern(_))
                    {
                        let n = self.ast.name(pa.field.name).to_owned();
                        if n != "_" {
                            self.bind(&n, Binding::Field(l));
                        }
                        if let Some(k) = pa.label {
                            let n = self.ast.name(k.name).to_owned();
                            if n != "_" {
                                self.bind(&n, Binding::LabelString(l));
                            }
                        }
                    }
                }
            }
            AstDecl::Let { ident, expr, span } => {
                let name = self.ast.name(ident.name).to_owned();
                // The expression is compiled later; reserve the id now so references resolve.
                let id = self.prog.add_let(ExprId(u32::MAX));
                let pos = self.pos(*span);
                let _ = expr;
                if let Some(f) = self.frames.last_mut() {
                    f.names.insert(name.as_str().into(), Binding::Let(id));
                    f.lets.push((name.into(), pos, id));
                }
            }
            _ => {}
        }
    }

    /// The label of an identifier or simple string label.
    fn static_label(&mut self, l: AstLabel) -> Option<Label> {
        match l {
            AstLabel::Ident(id) => {
                let n = self.ast.name(id.name).to_owned();
                Some(self.ident_label(&n))
            }
            AstLabel::String(e) if matches!(self.ast[e].kind, ExprKind::String) => {
                let text = self.ast[e].span.text(self.src);
                match literal::unquote(text) {
                    Ok(literal::Unquoted::Str(s)) => Some(Label::string(self.int, &s)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn decl(&mut self, d: &AstDecl) -> Option<Decl> {
        Some(match *d {
            AstDecl::Field(f) => return self.field(&f),
            AstDecl::Embed(e) => Decl::Embed(self.expr(e)),
            AstDecl::Let { ident, expr, .. } => {
                let name = self.ast.name(ident.name).to_owned();
                let id = match self.frames.last().and_then(|f| f.names.get(name.as_str())) {
                    Some(Binding::Let(id)) => *id,
                    _ => return None,
                };
                self.path.push(format!("let[{}]", ""));
                let e = self.expr(expr);
                self.path.pop();
                self.prog.lets[id.0 as usize] = e;
                return None;
            }
            AstDecl::Comprehension(e) => match self.ast[e].kind {
                ExprKind::Comprehension(c) => Decl::Comprehension(self.comprehension(c)),
                _ => Decl::Embed(self.expr(e)),
            },
            AstDecl::Ellipsis(_) => Decl::Ellipsis,
            AstDecl::Attribute(_) => return None,
            AstDecl::Bad(span) => {
                let p = self.pos(span);
                Decl::Embed(self.err(p, "invalid declaration"))
            }
            _ => return None,
        })
    }

    fn field(&mut self, f: &Field) -> Option<Decl> {
        let pos = self.pos(f.span);
        let arc = arc_type(f.constraint);
        match f.label {
            AstLabel::Ident(_) | AstLabel::String(_) => {
                if let Some(label) = self.static_label(f.label) {
                    self.path.push(label.selector(self.int));
                    let value = self.field_value(f);
                    self.path.pop();
                    return Some(Decl::Field { label, arc, value });
                }
                // Interpolated string label.
                let AstLabel::String(e) = f.label else {
                    return None;
                };
                let key = self.expr(e);
                self.path.push("?".into());
                let value = self.field_value(f);
                self.path.pop();
                Some(Decl::Dynamic {
                    key,
                    arc,
                    value,
                    pos,
                })
            }
            AstLabel::Dynamic(e) => {
                let key = self.expr(e);
                self.path.push("?".into());
                let value = self.field_value(f);
                self.path.pop();
                Some(Decl::Dynamic {
                    key,
                    arc,
                    value,
                    pos,
                })
            }
            AstLabel::Pattern(e) => {
                let (filter_expr, alias) = match self.ast[e].kind {
                    ExprKind::Alias { ident, expr } => (expr, Some(ident)),
                    _ => (e, None),
                };
                let filter = self.expr(filter_expr);
                // Field frame (no runtime scope) holding the pattern aliases.
                self.frames.push(Frame::default());
                if let Some(a) = alias {
                    let n = self.ast.name(a.name).to_owned();
                    self.bind(&n, Binding::LabelAlias);
                }
                if let Some(pa) = f.postfix_alias {
                    let n = self.ast.name(pa.field.name).to_owned();
                    if n != "_" {
                        self.bind(&n, Binding::ValueAlias);
                    }
                    if let Some(k) = pa.label {
                        let n = self.ast.name(k.name).to_owned();
                        if n != "_" {
                            self.bind(&n, Binding::LabelAlias);
                        }
                    }
                }
                self.path.push("[]".into());
                let value = self.expr(f.value);
                self.path.pop();
                self.pop_frame();
                Some(Decl::Pattern { filter, value })
            }
            AstLabel::Bad(span) => {
                let p = self.pos(span);
                Some(Decl::Embed(self.err(p, "invalid label")))
            }
            _ => None,
        }
    }

    fn field_value(&mut self, f: &Field) -> ExprId {
        match self.ast[f.value].kind {
            ExprKind::Alias { ident, expr } => {
                let n = self.ast.name(ident.name).to_owned();
                let p = self.pos(ident.span);
                let _ = expr;
                self.err(
                    p,
                    format!("old-style alias {n} no longer supported: use let clause"),
                )
            }
            _ => self.expr(f.value),
        }
    }

    /// Compiles a comprehension; clause scopes stay open while compiling the body.
    pub(crate) fn comprehension(&mut self, c: cuecue_syntax::Comprehension) -> Comprehension {
        let ast = self.ast;
        let mut clauses = Vec::new();
        let mut pushed = 0;
        for cl in &ast[c.clauses] {
            match *cl {
                AstClause::For {
                    key, value, source, ..
                } => {
                    let src = self.expr(source);
                    self.push_frame(1);
                    pushed += 1;
                    let key = key.map(|k| {
                        let n = self.ast.name(k.name).to_owned();
                        let l = self.ident_label(&n);
                        self.bind(&n, Binding::Var(l));
                        l
                    });
                    let n = self.ast.name(value.name).to_owned();
                    let vl = self.ident_label(&n);
                    self.bind(&n, Binding::Var(vl));
                    clauses.push(Clause::For {
                        key,
                        value: vl,
                        src,
                    });
                }
                AstClause::If { condition, .. } => {
                    clauses.push(Clause::If(self.expr(condition)));
                }
                AstClause::Let { ident, expr, .. } => {
                    let e = self.expr(expr);
                    self.push_frame(1);
                    pushed += 1;
                    let n = self.ast.name(ident.name).to_owned();
                    let l = self.ident_label(&n);
                    self.bind(&n, Binding::Var(l));
                    clauses.push(Clause::Let { label: l, expr: e });
                }
                AstClause::Try { span, .. } => {
                    let p = self.pos(span);
                    let e = self.err(p, "try clauses are not supported");
                    clauses.push(Clause::If(e));
                }
                _ => {}
            }
        }
        let body = self.expr(c.value);
        for _ in 0..pushed {
            self.pop_frame();
        }
        Comprehension { clauses, body }
    }
}
