//! Editor locations keyed by the declarations and uses in the evaluated package.
use super::package::Package;
use super::session::{Session, range};
use cuecue::{Context, SrcKind, Value as Field};
use cuecue_syntax::{
    FileId,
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
