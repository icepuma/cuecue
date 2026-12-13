//! Navigation uses the exact token spans recorded by the source visitor.
//! An import binds a local name, but its own definition is a package clause.
use super::super::super::{
    package::Package,
    session::{Session, range},
};
use super::{Graph, Id, Index, Span};
use cuecue_syntax::literal;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Role {
    Declaration,
    Import(Id),
    Alias,
    Reference,
    Element,
}

pub(in super::super) struct Site {
    pub(super) file: usize,
    pub(super) span: Span,
    pub(super) node: Id,
    pub(super) role: Role,
}

impl Site {
    fn declaration(&self) -> bool {
        matches!(
            self.role,
            Role::Declaration | Role::Import(_) | Role::Element
        )
    }
    fn range(&self, src: &str) -> Value {
        range(src, self.span.start as usize, self.span.end as usize)
    }
    fn name(&self, src: &str) -> Option<(String, bool)> {
        let text = self.span.text(src);
        if literal::is_valid_ident(text) {
            Some((text.to_owned(), false))
        } else {
            Some((literal::unquote(text).ok()?.into_string().ok()?, true))
        }
    }
}

impl Index<'_> {
    fn targets(&self, g: &Graph, site: &Site) -> Vec<Id> {
        if site.role == Role::Reference {
            self.resolve(g, site.node)
        } else {
            self.unified(g, site.node)
        }
    }

    pub(in super::super) fn navigate(
        &self,
        g: &Graph,
        session: &Session,
        package: Option<&Package>,
        method: &str,
        p: &Value,
    ) -> Option<Value> {
        let sites = self.sites.as_ref()?;
        let definition = method == "textDocument/definition";
        let rename = method == "textDocument/rename";
        let active = sites.iter().find(|s| {
            if s.role == Role::Element {
                return false;
            }
            let Some(at) = self.files[s.file].at else {
                return false;
            };
            let on_token = (s.span.start as usize..=s.span.end as usize).contains(&at);
            if s.role == Role::Reference {
                return self.reference == Some(s.node)
                    && (on_token || definition || method == "textDocument/references");
            }
            on_token
        })?;
        let source = &self.files[active.file];
        let mut targets = self.targets(g, active);
        if definition && let Role::Import(pkg) = active.role {
            targets = vec![pkg];
        }
        if targets.is_empty() {
            return None;
        }
        let token = active.name(source.src);
        if method == "textDocument/prepareRename" {
            return Some(
                json!({"range":active.range(source.src),"placeholder":token.map_or_else(String::new,|t|t.0)}),
            );
        }
        let declarations = definition || rename || p["context"]["includeDeclaration"] == true;
        let mut edits: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut locations = Vec::new();
        let mut unmapped = false;
        let mut seen = HashSet::new();
        for site in sites {
            if definition {
                if !site.declaration() || !targets.contains(&site.node) {
                    continue;
                }
            } else if (site.declaration() && !declarations)
                || !self.targets(g, site).iter().any(|id| targets.contains(id))
            {
                continue;
            }
            let file = &self.files[site.file];
            if file.builtin {
                unmapped = true;
                if rename {
                    return None;
                }
                continue;
            }
            if !seen.insert((&file.path, site.span.start, site.span.end)) {
                continue;
            }
            let uri = package.map_or_else(|| file.path.clone(), |pkg| pkg.uri(&file.path, session));
            let r = site.range(file.src);
            if rename {
                let Some((other, quoted)) = site.name(file.src) else {
                    continue;
                };
                if other != token.as_ref()?.0 {
                    continue;
                }
                let name = p["newName"].as_str()?;
                let replacement = if quoted || !literal::is_valid_ident(name) {
                    literal::quote(name)
                } else {
                    name.to_owned()
                };
                edits
                    .entry(uri)
                    .or_default()
                    .push(json!({"range":r,"newText":replacement}));
            } else {
                locations.push((file.path != source.path, uri, site.span.start, r));
            }
        }
        if rename {
            if edits.is_empty() {
                return None;
            }
            if !session.document_changes {
                return Some(json!({"changes":edits}));
            }
            let changes = edits
                .into_iter()
                .map(|(uri, edits)| {
                    let version = session.docs.get(&uri).map_or(0, |doc| doc.version);
                    json!({"textDocument":{"uri":uri,"version":version},"edits":edits})
                })
                .collect::<Vec<_>>();
            return Some(json!({"documentChanges":changes}));
        }
        locations.sort_by(|a, b| (&a.0, &a.1, a.2).cmp(&(&b.0, &b.1, b.2)));
        if locations.is_empty() && !unmapped {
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
