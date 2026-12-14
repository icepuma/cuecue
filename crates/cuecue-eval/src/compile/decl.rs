//! Struct literals, fields, lets and comprehensions.

use cuecue_syntax::{
    Clause as AstClause, Constraint, Decl as AstDecl, DeclId, ExprKind, Field, Label as AstLabel,
    Slice, Span, literal,
};

use super::{Binding, Compiler, Frame};
use cuecue_syntax::ExprId as AstExpr;
use cuecue_syntax::RelPos;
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
        let mut lets = Vec::new();
        let mut attrs = Vec::new();
        let mut attr_pos = Vec::new();
        let mut attr_docs = Vec::new();
        let mut sections = Vec::new();
        let mut first_section = false;
        // The end of the last declaration and, for a field, its value.
        let mut last: Option<(u32, Option<ExprId>)> = None;
        for (id, ad) in decls_ids.zip(decls) {
            last = Some((ast.decl_span(ad).end, None));
            let section = !out.is_empty() && self.new_section(id, ad);
            if let AstDecl::Attribute(a) = ad {
                let at = u32::try_from(out.len()).unwrap_or(u32::MAX);
                attrs.push((at, Arc::from(a.name(self.src)), Arc::from(a.body(self.src))));
                attr_pos.push(self.pos(a.span));
                attr_docs.push(self.ast.doc_comment(id).map(|g| self.comment_text(g)));
                if !self.injections.is_empty() {
                    for x in self.injected(a.span.start, true) {
                        out.push(Decl::Embed(x));
                    }
                }
            }
            if let AstDecl::Let { ident, .. } = ad
                && let Some(super::Binding::Let(l)) = self
                    .frames
                    .last()
                    .and_then(|f| f.names.get(self.ast.name(ident.name)))
            {
                lets.push((u32::try_from(out.len()).unwrap_or(u32::MAX), *l));
            }
            let docs = match ad {
                AstDecl::Field(f) => self.field_docs(id, f),
                _ => None,
            };
            if let Some(d) = self.decl(ad) {
                if let (
                    AstDecl::Field(f),
                    Decl::Field { value, .. }
                    | Decl::Dynamic { value, .. }
                    | Decl::Pattern { value, .. },
                ) = (ad, &d)
                {
                    // The doc comment keeps a blank line before it also as a struct's first
                    // declaration, as Go's copied comment group keeps its position.
                    let blank = section || (out.is_empty() && self.new_section(id, ad));
                    self.record_meta(f, *value, docs, blank);
                    last = last.map(|(end, _)| (end, Some(*value)));
                }
                if section {
                    sections.push(u32::try_from(out.len()).unwrap_or(u32::MAX));
                } else if out.is_empty() {
                    first_section = self.new_section(id, ad);
                }
                out.push(d);
            }
        }
        if !is_file && let Some((end, Some(value))) = last {
            self.trailing_doc(span, end, value);
        }
        self.pop_frame();
        let id = self.prog.add_struct(StructLit {
            decls: out,
            closed,
            // Go's injectEmbedNode reads the experiment from the expression
            // position. Stream decoder positions have no explicitopen flag.
            legacy_embed: (is_file && ast.embedded_document)
                || !self.prog.explicit_open.contains(&pos.file),
        });
        if !lets.is_empty() {
            self.prog.struct_lets.insert(id, lets);
        }
        if !attrs.is_empty() {
            self.prog.struct_attrs.insert(id, attrs);
            self.prog.struct_attr_pos.insert(id, attr_pos);
            if attr_docs.iter().any(Option::is_some) {
                self.prog.struct_attr_docs.insert(id, attr_docs);
            }
        }
        if !sections.is_empty() {
            self.prog.struct_sections.insert(id, sections);
        }
        if first_section {
            self.prog.first_sections.insert(id);
        }
        self.add(Ir::Struct(id), pos)
    }

    /// Go's parser makes a comment group that ends on the line right before a struct's closing
    /// brace a doc comment it cannot lead, so it stays on the last declaration, after it;
    /// export carries it along with that field (`extractDocs`: `cg.Doc && cg.Position != 0`).
    /// Records it for the field whose value is `value`, which ends at `after`.
    fn trailing_doc(&mut self, span: Span, after: u32, value: ExprId) {
        let close = span.end.saturating_sub(1);
        if self.src.as_bytes().get(close as usize) != Some(&b'}') {
            return;
        }
        let Some(g) = (self.ast.comments().iter().rev())
            .find(|g| g.span.start >= after && g.span.end <= close)
        else {
            return;
        };
        let newlines = |s: &str| s.bytes().filter(|&b| b == b'\n').count();
        let next = &self.src[g.span.end as usize..close as usize];
        // The brace follows on the next line.
        if !next.trim().is_empty() || newlines(next) != 1 {
            return;
        }
        let blank = &self.src[..g.span.start as usize];
        let blank = &blank[blank.trim_end().len()..];
        // A group on the line of the code before it is a line comment, not a doc comment.
        if newlines(blank) == 0 {
            return;
        }
        let doc = self.comment_text(g);
        self.prog.meta.entry(value).or_default().trailing = Some((doc, newlines(blank) > 1));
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

    /// Whether comment group `g` ends on the line right before `span` (a doc comment of the
    /// declaration there).
    pub(super) fn documents(&self, g: &cuecue_syntax::CommentGroup, span: Span) -> bool {
        g.span.end <= span.start
            && self.src[g.span.end as usize..span.start as usize]
                .chars()
                .all(char::is_whitespace)
            && self.src[g.span.end as usize..span.start as usize]
                .matches('\n')
                .count()
                == 1
    }

    /// The doc comment of the current file (Go: the comments before the package clause and
    /// the file's floating comments, or a comment group opening a file without a package
    /// clause that documents no declaration).
    pub(super) fn file_doc(&self) -> Option<Arc<str>> {
        let groups = self.ast.comments();
        let docs: Vec<Arc<str>> = match self.ast.file.package {
            // Go's root `Doc()`: the comments before `package`, then the file's floating
            // comments (attached to no declaration, outside every top-level declaration).
            Some(p) => {
                let ast = self.ast;
                let tops: Vec<_> = ast[ast.file.decls]
                    .iter()
                    .map(|d| ast.decl_span(d))
                    .collect();
                groups
                    .iter()
                    .filter(|g| {
                        g.span.end <= p.span.start
                            || (g.decl.is_none()
                                && !tops
                                    .iter()
                                    .any(|s| s.start <= g.span.start && g.span.end <= s.end))
                    })
                    .map(|g| self.comment_text(g))
                    .collect()
            }
            // A group right before a file attribute documents it (Go's parser attaches it to
            // the attribute declaration).
            None => groups
                .first()
                .filter(|g| {
                    g.decl.is_none()
                        && self.src[..g.span.start as usize].trim().is_empty()
                        && !self.ast[self.ast.file.attrs]
                            .iter()
                            .any(|a| self.documents(g, a.span))
                })
                .map(|g| self.comment_text(g))
                .into_iter()
                .collect(),
        };
        (!docs.is_empty()).then(|| Arc::from(docs.join("\n")))
    }

    /// The doc comment of field `f` (declaration `id`), with those of the field-chain heads
    /// above it if it ends a chain (Go's `ast.DocComments`); `None` for a chain head, whose
    /// comment goes to the leaf.
    fn field_docs(&mut self, id: DeclId, f: &Field) -> Option<Arc<str>> {
        let own = self.ast.doc_comment(id).map(|g| self.comment_text(g));
        if !self.is_chain_leaf(f) {
            self.chain_docs.extend(own);
            return None;
        }
        let mut docs = std::mem::take(&mut self.chain_docs);
        docs.extend(own);
        (!docs.is_empty()).then(|| Arc::from(docs.join("\n")))
    }

    /// Go's `isFieldChainLeaf`: `f` does not continue a chain `a: b: x`, whose value is a
    /// struct literal without braces holding one field with a name label.
    fn is_chain_leaf(&self, f: &Field) -> bool {
        let e = &self.ast[f.value];
        let ExprKind::Struct { decls, .. } = e.kind else {
            return true;
        };
        if self.src.as_bytes().get(e.span.start as usize) == Some(&b'{') {
            return true;
        }
        match self.ast[decls] {
            [AstDecl::Field(child)] => match child.label {
                AstLabel::Ident(_) => false,
                AstLabel::String(s) => !matches!(self.ast[s].kind, ExprKind::String),
                _ => true,
            },
            _ => true,
        }
    }

    /// Records the doc comment and attributes of field `f`.
    fn record_meta(&mut self, f: &Field, value: ExprId, doc: Option<Arc<str>>, section: bool) {
        let attrs: Vec<_> = self.ast[f.attrs]
            .iter()
            .map(|a| (Arc::from(a.name(self.src)), Arc::from(a.body(self.src))))
            .collect();
        let attr_pos = self.ast[f.attrs].iter().map(|a| self.pos(a.span)).collect();
        if doc.is_some() || !attrs.is_empty() || section {
            self.prog.meta.insert(
                value,
                FieldMeta {
                    doc,
                    attrs,
                    attr_pos,
                    section,
                    trailing: None,
                },
            );
        }
    }

    /// Whether a declaration follows a blank line (Go's `token.NewSection`), measured at its
    /// doc comment if it has one.
    fn new_section(&self, id: DeclId, d: &AstDecl) -> bool {
        let start = match *d {
            AstDecl::Field(f) => f.span.start,
            AstDecl::Embed(e) | AstDecl::Comprehension(e) => self.ast[e].span.start,
            AstDecl::Let { span, .. } | AstDecl::Ellipsis(span) => span.start,
            _ => return false,
        };
        let start = self
            .ast
            .doc_comment(id)
            .map_or(start, |g| g.span.start.min(start));
        // At least two line breaks in the blanks before it.
        self.src.as_bytes()[..start as usize]
            .iter()
            .rev()
            .take_while(|b| b.is_ascii_whitespace())
            .filter(|&&b| b == b'\n')
            .count()
            > 1
    }

    fn bind_decl(&mut self, d: &AstDecl) {
        match d {
            AstDecl::Field(f) => {
                // Go's markAlias: the aliases of a field, reported if unused.
                let alias = f.alias.map(|a| (a.name, a.span));
                let postfix = (f.postfix_alias)
                    .filter(|_| !matches!(f.label, AstLabel::Pattern(_)))
                    .map(|pa| (pa.field.name, pa.span));
                for (n, span) in alias.into_iter().chain(postfix) {
                    let n = self.ast.name(n).to_owned();
                    if n != "_" {
                        let pos = self.pos(span);
                        if let Some(fr) = self.frames.last_mut() {
                            fr.aliases.push((n.into(), pos, false));
                        }
                    }
                }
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
                if let Some(key) = self.dynamic_key(f) {
                    let names = f
                        .alias
                        .map(|a| a.name)
                        .into_iter()
                        .chain(f.postfix_alias.map(|pa| pa.field.name));
                    for n in names.collect::<Vec<_>>() {
                        let n = self.ast.name(n).to_owned();
                        if n != "_" {
                            self.bind(&n, Binding::Dynamic(key));
                        }
                    }
                    if let Some(k) = f.postfix_alias.and_then(|pa| pa.label) {
                        let n = self.ast.name(k.name).to_owned();
                        if n != "_" {
                            self.bind(&n, Binding::DynamicLabel);
                        }
                    }
                }
            }
            AstDecl::Let { ident, expr, span } => {
                let name = self.ast.name(ident.name).to_owned();
                // Go's insertAlias.
                if name == "_" {
                    let pos = self.pos(ident.span);
                    self.errors.push(super::CompileError {
                        path: self.path.join("."),
                        prev: None,
                        msg: "cannot use _ as alias or let clause".into(),
                        pos,
                    });
                    return;
                }
                // The expression is compiled later; reserve the id now so references resolve.
                let pos = self.pos(*span);
                let id = self.prog.add_let(ExprId(u32::MAX), &name, pos);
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
                    Ok(literal::Unquoted::Str(s)) => Some(Label::literal(self.int, s.as_bytes())),
                    Ok(literal::Unquoted::Bytes(b)) => Some(Label::literal(self.int, &b)),
                    Err(_) => None,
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
                let frame = self.frames.len() - 1;
                self.let_stack.push((frame, id));
                let e = self.expr(expr);
                self.let_stack.pop();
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
                    if let AstLabel::Ident(id) = f.label
                        && self.ast.name(id.name) == "_"
                    {
                        return Some(Decl::Embed(self.err(pos, "cannot use _ as label")));
                    }
                    self.prog.label_pos.insert(value, pos);
                    let alias = f
                        .alias
                        .map(|a| a.name)
                        .or_else(|| f.postfix_alias.map(|pa| pa.field.name))
                        .map(|n| self.ast.name(n))
                        .filter(|n| *n != "_");
                    if let Some(n) = alias {
                        self.prog.field_aliases.insert(value, Arc::from(n));
                    }
                    return Some(Decl::Field { label, arc, value });
                }
                // Interpolated string label.
                let AstLabel::String(e) = f.label else {
                    return None;
                };
                let key = self.dynamic_label(e);
                self.path.push("?".into());
                let value = self.dynamic_value(f);
                self.path.pop();
                self.prog.label_pos.insert(value, pos);
                Some(Decl::Dynamic { key, arc, value })
            }
            AstLabel::Dynamic(e) => {
                let key = self.dynamic_label(e);
                self.path.push("<unknown>".into());
                let value = self.dynamic_value(f);
                self.path.pop();
                self.prog.label_pos.insert(value, pos);
                Some(Decl::Dynamic { key, arc, value })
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
                // An old-style label alias `X=[x]: y` names the field the pattern applies
                // to (Go's `DynamicReference`); the enclosing struct declares it.
                if let Some(a) = f.alias {
                    let n = self.ast.name(a.name).to_owned();
                    let k = self.frames.len() - 1;
                    if let Some(j) = k
                        .checked_sub(1)
                        .and_then(|p| self.frames[p].aliases.iter().position(|x| *x.0 == *n))
                    {
                        self.frames[k]
                            .alias_ref
                            .insert(n.as_str().into(), (k - 1, j));
                    }
                    if n != "_" {
                        self.bind(&n, Binding::FieldAlias);
                    }
                }
                if let Some(pa) = f.postfix_alias {
                    let n = self.ast.name(pa.field.name).to_owned();
                    if n != "_" {
                        self.bind(&n, Binding::FieldAlias);
                        // Go's markAlias registers it in the pattern's value scope.
                        let pos = self.pos(pa.span);
                        if let Some(fr) = self.frames.last_mut() {
                            fr.aliases.push((n.as_str().into(), pos, false));
                        }
                    }
                    if let Some(k) = pa.label {
                        let n = self.ast.name(k.name).to_owned();
                        if n != "_" {
                            self.bind(&n, Binding::LabelAlias);
                        }
                    }
                }
                self.path.push("[]".into());
                let value = self.field_value(f);
                self.path.pop();
                self.pop_frame();
                self.prog.label_pos.insert(value, pos);
                let label = alias
                    .map(|a| self.ast.name(a.name).to_owned())
                    .or_else(|| {
                        let k = f.postfix_alias?.label?;
                        Some(self.ast.name(k.name).to_owned())
                    })
                    .filter(|n| n != "_");
                if let Some(n) = label {
                    self.prog.label_aliases.insert(value, Arc::from(n.as_str()));
                }
                let field_alias = (f.alias.map(|a| a.name))
                    .or_else(|| f.postfix_alias.map(|pa| pa.field.name))
                    .map(|n| self.ast.name(n))
                    .filter(|n| *n != "_");
                if let Some(n) = field_alias {
                    self.prog.pattern_aliases.insert(value, Arc::from(n));
                }
                Some(Decl::Pattern { filter, value })
            }
            AstLabel::Bad(span) => {
                let p = self.pos(span);
                Some(Decl::Embed(self.err(p, "invalid label")))
            }
            _ => None,
        }
    }

    /// Compiles the label expression of a dynamic field.
    fn dynamic_label(&mut self, e: AstExpr) -> ExprId {
        let frame = self.frames.len().saturating_sub(1);
        self.dynamic_key_in(e, frame)
    }

    /// The label expression `e` of a dynamic field declared in frame `frame`, compiled once
    /// in that frame's scope (a reference to the field's alias may come first).
    pub(super) fn dynamic_key_in(&mut self, e: AstExpr, frame: usize) -> ExprId {
        if let Some(&k) = self.dyn_keys.get(&(self.file, e)) {
            return k;
        }
        let inner = self.frames.split_off((frame + 1).min(self.frames.len()));
        self.keys.push((frame, self.ast[e].span.start));
        let key = self.expr(e);
        self.keys.pop();
        self.frames.extend(inner);
        self.dyn_keys.insert((self.file, e), key);
        key
    }

    /// The label expression of a field with a dynamic or interpolated label.
    fn dynamic_key(&mut self, f: &Field) -> Option<AstExpr> {
        match f.label {
            AstLabel::Dynamic(e) => Some(e),
            AstLabel::String(e) if self.static_label(f.label).is_none() => Some(e),
            _ => None,
        }
    }

    /// The value of a field with a dynamic label: within it, the field's aliases name the
    /// field itself (its environment carries the label).
    fn dynamic_value(&mut self, f: &Field) -> ExprId {
        self.frames.push(Frame::default());
        // The aliases are those the enclosing struct declares (Go's single alias entry).
        let k = self.frames.len() - 1;
        let names = f
            .alias
            .into_iter()
            .chain(f.postfix_alias.map(|pa| pa.field));
        for id in names.collect::<Vec<_>>() {
            let n = self.ast.name(id.name).to_owned();
            if let Some(j) = k
                .checked_sub(1)
                .and_then(|p| self.frames[p].aliases.iter().position(|a| *a.0 == *n))
            {
                self.frames[k].alias_ref.insert(n.into(), (k - 1, j));
            }
        }
        let names: Vec<_> = f
            .alias
            .map(|a| a.name)
            .into_iter()
            .chain(f.postfix_alias.map(|pa| pa.field.name))
            .collect();
        for n in names {
            let n = self.ast.name(n).to_owned();
            if n != "_" {
                self.bind(&n, Binding::FieldAlias);
            }
        }
        if let Some(k) = f.postfix_alias.and_then(|pa| pa.label) {
            let n = self.ast.name(k.name).to_owned();
            if n != "_" {
                self.bind(&n, Binding::LabelAlias);
            }
        }
        let v = self.field_value(f);
        self.frames.pop();
        v
    }

    /// The value of field `f`. An old-style value alias `f: X=v` (accepted by the parser
    /// before language version v0.18.0) names the field's value within `v`, like Go's
    /// `ValueReference`.
    fn field_value(&mut self, f: &Field) -> ExprId {
        let v0 = self.field_value_ast(f);
        let mut v = v0;
        if !self.injections.is_empty() {
            let span = self.ast[f.value].span;
            for x in self.injected(span.start, false) {
                let pos = self.pos(span);
                v = self.add(Ir::Unify(v, x), pos);
            }
        }
        if v != v0
            && let Some(n) = self.prog.value_aliases.remove(&v0)
        {
            self.prog.value_aliases.insert(v, n);
        }
        v
    }

    fn field_value_ast(&mut self, f: &Field) -> ExprId {
        let ExprKind::Alias { ident, expr } = self.ast[f.value].kind else {
            return self.expr(f.value);
        };
        let n = self.ast.name(ident.name).to_owned();
        let b = match self.static_label(f.label) {
            Some(l) if !matches!(f.label, AstLabel::Pattern(_)) => Binding::FieldValue(l),
            _ => Binding::ValueAlias,
        };
        self.frames.push(Frame::default());
        if n != "_" {
            self.bind(&n, b);
        }
        let v = self.expr(expr);
        self.frames.pop();
        if n != "_" {
            self.prog.value_aliases.insert(v, Arc::from(n.as_str()));
        }
        v
    }

    /// Compiles a comprehension; clause scopes stay open while compiling the body.
    pub(crate) fn comprehension(&mut self, c: cuecue_syntax::Comprehension) -> Comprehension {
        let ast = self.ast;
        let mut clauses = Vec::new();
        let mut rels = Vec::new();
        let mut pushed = 0;
        let outer = self.try_owner;
        for cl in &ast[c.clauses] {
            let n = clauses.len();
            match *cl {
                AstClause::For {
                    key,
                    value,
                    source,
                    span,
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
                    self.prog.for_vars.extend(key.into_iter().chain([vl]));
                    // Go's forScope: errors below carry `for[]` in their path.
                    self.path.push("for[]".into());
                    clauses.push(Clause::For {
                        key,
                        value: vl,
                        source: Arc::from(self.range_source(src, " & ").unwrap_or_else(|| {
                            cuecue_format::format_expr(ast, self.src, self.source_expr(source))
                        })),
                        src,
                        pos: self.pos(span),
                    });
                }
                AstClause::If {
                    condition, span, ..
                } => {
                    clauses.push(Clause::If(self.expr(condition), self.pos(span)));
                }
                AstClause::Let { ident, expr, .. } => {
                    let e = self.expr(expr);
                    self.push_frame(1);
                    pushed += 1;
                    let n = self.ast.name(ident.name).to_owned();
                    let l = self.ident_label(&n);
                    self.bind(&n, Binding::Var(l));
                    self.path.push("let[]".into());
                    clauses.push(Clause::Let { label: l, expr: e });
                }
                AstClause::Try { span, binding } => {
                    let pos = self.pos(span);
                    self.try_owner = Some(pos);
                    let binding = if let Some((ident, source)) = binding {
                        let expr = self.expr(source);
                        self.try_owner = outer;
                        self.push_frame(1);
                        pushed += 1;
                        let name = ast.name(ident.name).to_owned();
                        let label = self.ident_label(&name);
                        self.bind(&name, Binding::Var(label));
                        self.path.push("try[]".into());
                        Some((label, expr))
                    } else {
                        if n + 1 != ast[c.clauses].len() {
                            self.err(
                                pos,
                                "struct-form try clause must be the last clause in a comprehension",
                            );
                        }
                        None
                    };
                    clauses.push(Clause::Try { pos, binding });
                }
                _ => {}
            }
            if let (Some(_), Some(span)) = (clauses.get(n), clause_span(cl)) {
                rels.push(RelPos::of(self.src, span.start));
            }
        }
        let body = self.expr(c.value);
        self.try_owner = outer;
        for _ in 0..pushed {
            self.pop_frame();
            self.path.pop();
        }
        let fallback = c.fallback.map(|fb| self.expr(fb));
        Comprehension {
            fallback,
            pos: ast[c.clauses]
                .first()
                .and_then(clause_span)
                .map_or(crate::ir::Pos::NONE, |span| self.pos(span)),
            clauses,
            rels,
            body,
        }
    }
}

fn clause_span(c: &AstClause) -> Option<cuecue_syntax::Span> {
    match *c {
        AstClause::For { span, .. }
        | AstClause::If { span, .. }
        | AstClause::Let { span, .. }
        | AstClause::Try { span, .. } => Some(span),
        _ => None,
    }
}
