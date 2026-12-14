//! The file level: attributes, package clause, imports, `@version` and `@experiment`.

use super::{Parser, Stop, is_def};
use crate::ast::{Attribute, Decl, ImportDecl, ImportSpec, NodeKey, NodeKind, Slice};
use crate::lexer::TokenKind as T;
use crate::version::{self, Experiments};
use crate::{Diagnostic, Span};

impl Parser<'_> {
    pub(super) fn add_file_attribute(&mut self, a: Attribute, before_package: bool) {
        let n = self.file_attrs;
        self.file_attrs += 1;
        match a.name(self.src) {
            "experiment" => self.exp_list.push(a.body(self.src)),
            "version" => {
                if n > 0 || !before_package {
                    return;
                }
                self.version_attr = Some(a.span);
                match parse_version_attr(a.body(self.src)) {
                    Ok(v) => self.file_version = Some(v),
                    Err(e) => {
                        self.errf(a.span.start, format!("invalid @version attribute: {e}"));
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn parse_import_spec(&mut self) {
        traced!(self, "ImportSpec", self.parse_import_spec_inner());
    }

    fn parse_import_spec_inner(&mut self) {
        let c = self.c_open();
        let start = self.pos();
        let mut name = None;
        if self.tok.kind == T::Ident {
            let id = self.parse_ident_decl();
            if is_def(self.name(id.name)) {
                self.errf(self.pos(), "cannot import package as definition identifier");
            }
            name = Some(id);
        }
        let pos = self.pos();
        let mut path = Span::new(pos, pos);
        match self.tok.kind {
            T::String => {
                path = self.tok.span;
                let lit = self.lit();
                if !is_valid_import(lit) {
                    self.errf(pos, format!("invalid import path: {lit}"));
                }
                self.next();
            }
            T::Interpolation => {
                self.errf(pos, "import path must not be interpolated");
                self.parse_interpolation();
            }
            k if k.is_literal() => {
                self.errf(pos, "import path must be a string");
                self.next();
            }
            _ => {
                self.error_expected(pos, "import path");
                self.skip_import_spec();
            }
        }
        let span = Span::new(start, self.prev_end.max(start));
        self.expect_comma();
        self.ast.imports.push(ImportSpec { name, path, span });
        self.c_close(c, Some(NodeKey::new(NodeKind::ImportSpec, span)));
    }

    pub(super) fn skip_import_spec(&mut self) {
        let mut depth = 0u32;
        while self.tok.kind != T::Eof {
            match self.tok.kind {
                T::Comma if depth == 0 => return,
                T::LParen | T::LBrack | T::LBrace => depth += 1,
                T::RParen | T::RBrack | T::RBrace => {
                    if depth > 0 {
                        depth -= 1;
                    } else if self.at_closer() {
                        return;
                    }
                }
                T::Interpolation => {
                    self.parse_interpolation();
                    continue;
                }
                _ => {}
            }
            self.next();
        }
    }

    pub(super) fn parse_imports(&mut self) {
        traced!(self, "Imports", self.parse_imports_inner());
    }

    fn parse_imports_inner(&mut self) {
        let c = self.c_open();
        let start = self.pos();
        #[allow(clippy::cast_possible_truncation)]
        let first = self.ast.imports.len() as u32;
        self.parse_ident();
        let (mut lparen, mut rparen) = (None, None);
        if self.tok.kind == T::LParen {
            lparen = Some(self.pos());
            self.next();
            self.closers.push(T::RParen);
            self.c_open_list();
            while self.tok.kind != T::RParen && self.tok.kind != T::Eof {
                self.parse_import_spec();
            }
            self.c_close_list();
            rparen = self.expect(T::RParen);
            self.expect_comma();
            self.closers.pop();
        } else {
            self.parse_import_spec();
        }
        let span = Span::new(start, self.prev_end.max(start));
        #[allow(clippy::cast_possible_truncation)]
        let specs = Slice::new(first, self.ast.imports.len() as u32 - first);
        self.ast.import_decls.push(ImportDecl {
            span,
            lparen,
            rparen,
            specs,
        });
        self.c_close(c, Some(NodeKey::new(NodeKind::ImportDecl, span)));
    }

    pub(super) fn set_experiments(&mut self) -> bool {
        match Experiments::new(&self.version, &self.exp_list) {
            Ok(e) => {
                self.exp = e;
                self.exp.functions |= self.cfg_functions;
                self.ast.experiments =
                    version::FileExperiments::new(&self.version, &self.exp_list).ok();
                self.ast.alias_v2 = e.alias_v2;
            }
            Err(e) => {
                let v = if self.version.is_empty() {
                    version::LATEST
                } else {
                    &self.version
                };
                self.diags.push(Diagnostic {
                    file: self.file,
                    span: Span::new(self.pos(), self.pos()),
                    message: format!("parsing experiments for version {v:?}: {e}"),
                });
                self.origins.push(super::DiagnosticOrigin::Experiments(e));
                return false;
            }
        }
        self.scanner.set_functions(self.exp.functions);
        true
    }

    pub(super) fn parse_file(&mut self) {
        traced!(self, "File", self.parse_file_inner());
    }

    #[allow(clippy::too_many_lines)] // mirrors Go's parseFile
    fn parse_file_inner(&mut self) {
        if !self.diags.is_empty() {
            return; // likely not a CUE file at all
        }
        // (attribute, leading) for every top-level attribute, for check_version_attrs.
        let mut top: Vec<(Attribute, bool)> = Vec::new();
        let attr_start = self.ast.attrs.len();
        self.c_open_list();
        while self.tok.kind == T::Attribute {
            let a = self.parse_attribute(true);
            self.ast.attrs.push(a);
            top.push((a, true));
            self.consume_decl_comma();
        }
        let mut leading = true;
        if self.tok.kind == T::Ident && self.lit() == "package" {
            let c = self.c_open();
            let kw = self.pos();
            self.next();
            let name = self.parse_ident();
            if is_def(self.name(name.name)) {
                let msg = format!("invalid package name {}", self.name(name.name));
                self.errf(self.pos(), msg);
            }
            self.ast.file.package = Some(name);
            leading = false;
            self.expect_comma();
            let key = NodeKey::new(NodeKind::Package, Span::new(kw, name.span.end));
            self.c_close(c, Some(key));
        }
        let mut post: Vec<Attribute> = Vec::new();
        while self.tok.kind == T::Attribute {
            let a = self.parse_attribute(false);
            post.push(a);
            top.push((a, leading));
            self.consume_decl_comma();
        }
        let has_imports = self.tok.kind == T::Ident && self.lit() == "import";
        let mut post_decls: Slice<Decl> = Slice::EMPTY;
        if has_imports {
            for &a in &post {
                self.add_file_attribute(a, false);
                self.ast.attrs.push(a);
            }
        } else if !post.is_empty() {
            #[allow(clippy::cast_possible_truncation)]
            let s = self.ast.decls.len() as u32;
            self.ast
                .decls
                .extend(post.iter().map(|&a| Decl::Attribute(a)));
            #[allow(clippy::cast_possible_truncation)]
            {
                post_decls = Slice::new(s, post.len() as u32);
            }
        }
        #[allow(clippy::cast_possible_truncation)]
        {
            self.ast.file.attrs = Slice::new(
                attr_start as u32,
                (self.ast.attrs.len() - attr_start) as u32,
            );
        }

        self.version = self
            .file_version
            .clone()
            .unwrap_or_else(|| self.cfg_version.clone());
        if !self.set_experiments() {
            return;
        }

        #[allow(clippy::cast_possible_truncation)]
        let imp_start = self.ast.imports.len() as u32;
        while self.stop != Stop::AfterPackageClause
            && self.tok.kind == T::Ident
            && self.lit() == "import"
        {
            self.parse_imports();
            leading = false;
        }
        #[allow(clippy::cast_possible_truncation)]
        {
            self.ast.file.imports =
                Slice::new(imp_start, self.ast.imports.len() as u32 - imp_start);
        }

        let decls = if self.stop == Stop::End {
            let decls = self.parse_field_list();
            self.expect(T::Eof);
            decls
        } else {
            Slice::EMPTY
        };
        self.c_close_list();
        self.c_close(0, Some(NodeKey::new(NodeKind::File, Span::default())));

        // Merge attribute-only post-package decls in front of the field list.
        self.ast.file.decls = if post_decls.is_empty() {
            decls
        } else if decls.is_empty() || post_decls.start + post_decls.len == decls.start {
            Slice::new(post_decls.start, post_decls.len + decls.len)
        } else {
            let s = self.ast.decls.len();
            let all: Vec<Decl> = self.ast[post_decls]
                .iter()
                .chain(&self.ast[decls])
                .copied()
                .collect();
            self.ast.decls.extend(all);
            #[allow(clippy::cast_possible_truncation)]
            Slice::new(s as u32, (self.ast.decls.len() - s) as u32)
        };

        for &d in &self.ast[decls] {
            match d {
                Decl::Attribute(a) => top.push((a, leading)),
                _ => leading = false,
            }
        }
        self.check_version_attrs(&top);
    }

    pub(super) fn check_version_attrs(&mut self, top: &[(Attribute, bool)]) {
        for &(a, leading) in top {
            if Some(a.span) == self.version_attr || a.name(self.src) != "version" {
                continue;
            }
            if leading && self.version_attr.is_some() {
                self.errf(a.span.start, "repeated @version attribute");
            } else {
                self.errf(
                    a.span.start,
                    "@version must be the first file attribute, before the package clause, any @experiment attribute, and any declaration",
                );
            }
        }
    }
}

/// The single language version in a `@version(...)` body.
fn parse_version_attr(body: &str) -> Result<String, String> {
    let fields: Vec<&str> = if body.trim().is_empty() {
        Vec::new()
    } else {
        body.split(',').map(str::trim).collect()
    };
    let [field] = fields[..] else {
        return Err("want a single language version".into());
    };
    let v = if field.starts_with('"') || field.starts_with('#') || field.starts_with('\'') {
        unquote_lossy(field).ok_or_else(|| format!("invalid attribute string {field}"))?
    } else {
        field.to_owned()
    };
    version::check_language_version(&v)?;
    Ok(v)
}

/// Like Go's `literal.Unquote`, which yields a (possibly invalid UTF-8) string for bytes too.
fn unquote_lossy(lit: &str) -> Option<String> {
    match crate::literal::unquote(lit).ok()? {
        crate::literal::Unquoted::Str(s) => Some(s),
        crate::literal::Unquoted::Bytes(b) => Some(String::from_utf8_lossy(&b).into_owned()),
    }
}

fn is_valid_import(lit: &str) -> bool {
    const ILLEGAL: &str = "!\"#$%&'()*,:;<=>?[\\]^{|}`\u{FFFD}";
    let Some(s) = unquote_lossy(lit) else {
        return false;
    };
    let s = match s.rfind(':') {
        Some(p) => &s[..p],
        None => &s[..],
    };
    !s.is_empty()
        && s.chars().all(|c| {
            !c.is_control()
                && !c.is_whitespace()
                && !ILLEGAL.contains(c)
                && !matches!(c, '\u{AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..)
        })
}
