//! Editor locations keyed by the declarations and uses in the evaluated package.
use super::package::Package;
use super::session::{Session, range};
use cuecue::{Context, SrcKind, Value as Field};
use cuecue_syntax::{
    FileId,
    ast::{Ast, Decl, ExprKind},
    lexer::{Scanner, TokenKind},
    literal,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Site {
    file: String,
    start: usize,
}

#[derive(Default)]
struct Links {
    declarations: HashSet<Field>,
    uses: HashSet<Field>,
}

#[derive(Default)]
struct Index {
    sites: BTreeMap<Site, Links>,
    seen: HashSet<Field>,
}

fn enclosing_fields(ast: &Ast, at: usize) -> Vec<cuecue_syntax::ast::Field> {
    let mut fields = Vec::new();
    let mut decls = ast.file.decls;
    while let Some(field) = ast[decls].iter().find_map(|d| match d {
        Decl::Field(f) if (f.span.start as usize..=f.span.end as usize).contains(&at) => Some(*f),
        _ => None,
    }) {
        fields.push(field);
        let ExprKind::Struct { decls: nested, .. } = ast[field.value].kind else {
            break;
        };
        decls = nested;
    }
    fields
}

impl Index {
    fn at<'a>(&self, file: &str, src: &'a str, at: usize) -> Option<(Token<'a>, &Links)> {
        let (site, links) = self
            .sites
            .range(
                ..=Site {
                    file: file.to_owned(),
                    start: at,
                },
            )
            .next_back()?;
        if site.file != file {
            return None;
        }
        let token = site.token(src)?;
        (token.start <= at && at <= token.start + token.text.len()).then_some((token, links))
    }

    fn hover(&self, ctx: &mut Context, file: &str, src: &str, at: usize) -> Option<Value> {
        let ast = cuecue_syntax::parse_file(src, FileId(0)).ast;
        let token = self
            .at(file, src, at)
            .and_then(|(_, links)| links.uses.iter().next().copied());
        let mut subject = token;
        let mut show_value = token.is_some();
        if let Some(field) = enclosing_fields(&ast, at).last() {
            let site = Site {
                file: file.to_owned(),
                start: field.span.start as usize,
            };
            let expr = &ast[field.value];
            if (token.is_none()
                || matches!(
                    expr.kind,
                    ExprKind::Ident(_) | ExprKind::Selector { .. } | ExprKind::Index { .. }
                ))
                && let Some(&v) = self.sites.get(&site)?.declarations.iter().next()
            {
                subject = Some(v);
                // A lone declaration with no references is already visible.
                show_value = self
                    .sites
                    .range(site..)
                    .take_while(|(s, _)| s.file == file && s.start < expr.span.end as usize)
                    .any(|(_, l)| !l.uses.is_empty())
                    || ctx.leaf_conjuncts(v).len() > 1;
            }
        }
        let field = subject?;
        let mut parts = Vec::new();
        if let Some(doc) = ctx.doc(token.unwrap_or(field)) {
            parts.push(doc.trim().to_owned());
        }
        if show_value {
            let mut options = cuecue::PrintOptions::default();
            options.indent = "  ".into();
            let value = ctx.print(field, &options);
            let value = value.trim();
            parts.push(if value.contains('\n') {
                format!("Unified with:\n```cue\n{value}\n```")
            } else {
                format!("Unified with: `{value}`")
            });
        }
        (!parts.is_empty()).then(||json!({"contents":{"kind":"markdown","value":parts.join("\n\n")},"range":range(src,0,0)}))
    }

    fn link(&mut self, src: cuecue::Src, field: Field, declaration: bool) {
        let links = self
            .sites
            .entry(Site {
                file: src.file,
                start: src.offset as usize,
            })
            .or_default();
        if declaration {
            links.declarations.insert(field);
        } else {
            links.uses.insert(field);
        }
    }

    fn collect(&mut self, ctx: &mut Context, root: Field) {
        let mut pending = vec![root];
        while let Some(v) = pending.pop() {
            if !self.seen.insert(v) {
                continue;
            }
            pending.extend(ctx.arcs(v));
            for info in ctx.leaf_conjuncts(v) {
                if let Some(src) = info.field
                    && matches!(src.kind, SrcKind::Field | SrcKind::Let)
                {
                    self.link(src, v, true);
                }
                for (src, w) in ctx.reference_tokens(&info.conjunct) {
                    self.link(src, w, false);
                    pending.push(w);
                }
            }
        }
    }
}

struct Token<'a> {
    text: &'a str,
    start: usize,
    name: String,
    quoted: bool,
}

impl Site {
    fn token<'a>(&self, src: &'a str) -> Option<Token<'a>> {
        let text = src.get(self.start..)?;
        let mut scan = Scanner::new(text, FileId(0));
        let mut tok = scan.scan();
        if tok.span.text(text) == "let" {
            tok = scan.scan();
        }
        let raw = tok.span.text(text);
        let quoted = tok.kind == TokenKind::String;
        let name = if quoted {
            literal::unquote(raw).ok()?.into_string().ok()?
        } else if tok.kind == TokenKind::Ident {
            raw.to_owned()
        } else {
            return None;
        };
        Some(Token {
            text: raw,
            start: self.start + tok.span.start as usize,
            name,
            quoted,
        })
    }
}

impl Token<'_> {
    fn range(&self, src: &str) -> Value {
        range(src, self.start, self.start + self.text.len())
    }
}

fn sources<'a>(inst: &'a cuecue::Instance, files: &mut HashMap<&'a str, &'a str>) {
    let mut pending = vec![inst];
    let mut seen = HashSet::new();
    while let Some(pkg) = pending.pop() {
        if !seen.insert(std::ptr::from_ref(pkg)) {
            continue;
        }
        for f in &pkg.files {
            files.insert(&f.path, &f.src);
        }
        pending.extend(pkg.imports.iter().map(|(_, i)| i.as_ref()));
    }
}

impl Session {
    pub(super) fn navigate(
        &self,
        package: &Package,
        src: &str,
        at: usize,
        method: &str,
        p: &Value,
    ) -> Option<Value> {
        let mut ctx = Context::new();
        let root = package.build(&mut ctx, src).ok()?;
        let mut files = HashMap::from([(package.key.as_str(), src)]);
        if let Some(inst) = &package.instance {
            sources(inst, &mut files);
        }
        let mut index = Index::default();
        index.collect(&mut ctx, root);
        if method == "textDocument/hover" {
            return index.hover(&mut ctx, &package.key, src, at);
        }
        let (token, links) = index.at(&package.key, src, at)?;
        let targets = if links.declarations.is_empty() {
            &links.uses
        } else {
            &links.declarations
        };
        if method == "textDocument/prepareRename" {
            return Some(json!({"range":token.range(src),"placeholder":token.name}));
        }
        let mut targets = targets.clone();
        let rename = method == "textDocument/rename";
        let definition = method == "textDocument/definition";
        let importers;
        if !definition {
            // Different package evaluations have different value handles.
            // Link those handles only at a common source declaration.
            let sites: Vec<_> = index
                .sites
                .iter()
                .filter(|(_, l)| !l.declarations.is_disjoint(&targets))
                .map(|(site, _)| site.clone())
                .collect();
            let paths = sites.iter().map(|s| s.file.clone()).collect();
            importers = package.importers(self, &paths).ok()?;
            for inst in &importers {
                sources(inst, &mut files);
                if let Ok(other) = ctx.build(inst) {
                    index.collect(&mut ctx, other);
                }
            }
            for site in sites {
                targets.extend(&index.sites[&site].declarations);
            }
        }
        let declarations = definition || rename || p["context"]["includeDeclaration"] == true;
        let mut edits: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut locations = Vec::new();
        for (site, links) in &index.sites {
            if !(declarations && !links.declarations.is_disjoint(&targets)
                || !definition && !links.uses.is_disjoint(&targets))
            {
                continue;
            }
            let Some(&text) = files.get(site.file.as_str()) else {
                continue;
            };
            let Some(other) = site.token(text) else {
                continue;
            };
            let uri = package.uri(&site.file, self);
            let r = other.range(text);
            if rename {
                if other.name != token.name {
                    continue;
                }
                let name = p["newName"].as_str()?;
                let replacement = if other.quoted || !literal::is_valid_ident(name) {
                    literal::quote(name)
                } else {
                    name.to_owned()
                };
                edits
                    .entry(uri)
                    .or_default()
                    .push(json!({"range":r,"newText":replacement}));
            } else {
                locations.push((site.file != package.key, uri, other.start, r));
            }
        }
        if rename {
            if edits.is_empty() {
                return None;
            }
            if !self.document_changes {
                return Some(json!({"changes":edits}));
            }
            let changes = edits
                .into_iter()
                .map(|(uri, edits)| {
                    let version = self.docs.get(&uri).map_or(0, |doc| doc.version);
                    json!({"textDocument":{"uri":uri,"version":version},"edits":edits})
                })
                .collect::<Vec<_>>();
            return Some(json!({"documentChanges":changes}));
        }
        locations.sort_by(|a, b| (&a.0, &a.1, a.2).cmp(&(&b.0, &b.1, b.2)));
        if locations.is_empty() {
            return None;
        }
        Some(Value::Array(
            locations
                .into_iter()
                .map(|(_, uri, _, r)| json!({"uri":uri,"range":r}))
                .collect(),
        ))
    }
}

impl Session {
    pub(super) fn completion(&self, uri: &str, src: &str, at: usize) -> Value {
        let ident = |c: char| c.is_alphanumeric() || matches!(c, '_' | '#' | '$');
        let start = src[..at].trim_end_matches(ident).len();
        let end = src.len() - src[at..].trim_start_matches(ident).len();
        let before = src[..start].trim_end();
        let parent = before.strip_suffix('.').map(|s| s.trim_end().len());
        // Resolve the receiver even when the member has not been typed yet.
        let mut text = src.to_owned();
        if let Some(dot) = parent {
            text.replace_range(dot..end, "");
        }
        let mut names = std::collections::BTreeSet::new();
        let mut ctx = Context::new();
        let mut kind = 6;
        if let Ok(pkg) = self.package(uri, &text)
            && let Ok(root) = pkg.build(&mut ctx, &text)
        {
            let mut index = Index::default();
            index.collect(&mut ctx, root);
            let mut scopes = vec![];
            if let Some(dot) = parent {
                if let Some((_, links)) = index.at(&pkg.key, &text, dot) {
                    scopes.extend(&links.uses);
                }
            } else {
                scopes.push(root);
                let ast = cuecue_syntax::parse_file(src, FileId(0)).ast;
                for field in enclosing_fields(&ast, at) {
                    let expr = &ast[field.value];
                    if at < expr.span.start as usize {
                        kind = 5;
                        scopes.drain(..scopes.len() - 1);
                        break;
                    }
                    if !matches!(expr.kind, ExprKind::Struct { .. }) {
                        break;
                    }
                    if let Some(links) = index.sites.get(&Site {
                        file: pkg.key.clone(),
                        start: field.span.start as usize,
                    }) {
                        scopes.extend(&links.declarations);
                    }
                }
                if kind == 6 {
                    for spec in &ast[ast.file.imports] {
                        let name = spec.name.map_or_else(
                            || {
                                cuecue_syntax::scope::import_qualifier(
                                    spec.path.text(src).trim_matches('"'),
                                )
                            },
                            |id| ast.name(id.name).to_owned(),
                        );
                        if !name.is_empty() && name != "_" {
                            names.insert(name);
                        }
                    }
                }
            }
            for scope in scopes {
                names.extend(ctx.fields(scope).into_iter().map(|f| f.selector));
            }
        }
        let edit = range(src, start, at);
        let items: Vec<_> = names
            .into_iter()
            .map(|name| json!({"label":name,"kind":kind,"textEdit":{"range":edit,"newText":name}}))
            .collect();
        json!({"isIncomplete":false,"items":items})
    }
}
