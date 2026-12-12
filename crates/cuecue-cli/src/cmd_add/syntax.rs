//! The parsed files visible to a template through build.Instance.Files.
use cuecue_format::{Node, NodeId, Pos};
use cuecue_load::Instance;
use cuecue_stdlib::template::{Data, Method, Object};
use cuecue_tools::{
    SourceFile,
    astinternal::{Nodes, Val, go_type, start_pos},
    astutil::{self, end_pos},
};

use super::{Env, instance::slice};
use std::collections::{HashMap, HashSet};

/// Resolve file-local names first. Package fields can refer to values in another file.
/// The table indices remain valid across files, even for mutual references.
pub(super) fn package(env: &Env, inst: &Instance, references: &mut Vec<Data>) -> (Vec<Data>, Data) {
    let mut fields = HashMap::new();
    let mut files = Vec::new();
    for f in &inst.files {
        let (source, unresolved) = SourceFile::from_ast(&f.parsed.ast, &f.src);
        let base = references.len();
        references.resize(base + source.tree.len(), Data::Null);
        if !source.package_name().is_empty() {
            for (name, _, value) in declarations(&source) {
                fields.insert(name.to_owned(), base + value.0 as usize);
            }
        }
        files.push((
            env.root.join(&f.path).display().to_string(),
            source,
            base,
            unresolved,
        ));
    }
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for (filename, source, base, unresolved) in files {
        let mut view = View {
            source: &source,
            filename: &filename,
            nodes: Nodes::new(&source.tree, &source.refs, &filename),
            base,
            references,
            links: HashMap::new(),
            unresolved,
        };
        view.resolve(inst, &fields, &mut errors);
        out.push(view.node(source.root));
    }
    let err = if let Some((first, pos)) = errors.first() {
        let (kind, message) = if errors.len() == 1 {
            ("*errors.posError", first.clone())
        } else {
            (
                "errors.list",
                format!("{first} (and {} more errors)", errors.len() - 1),
            )
        };
        let mut e = super::instance::error_object(kind, &message);
        e.methods.push(("Position", Method::Getter(pos.clone())));
        e.into()
    } else {
        super::instance::nil_error()
    };
    (out, err)
}

fn declarations<'a>(f: &'a SourceFile<'_>) -> impl Iterator<Item = (&'a str, NodeId, NodeId)> {
    f.decls().iter().filter_map(|&id| {
        let Node::Field(field) = f.tree.node(id) else {
            return None;
        };
        Some((
            astutil::ident_name(&f.tree, field.label?)?,
            id,
            field.value?,
        ))
    })
}

struct View<'a> {
    source: &'a SourceFile<'a>,
    filename: &'a str,
    nodes: Nodes<'a, 'a>,
    base: usize,
    links: HashMap<NodeId, usize>,
    unresolved: Vec<NodeId>,
    references: &'a mut Vec<Data>,
}

impl View<'_> {
    /// Go build.Instance.resolveFile.
    fn resolve(
        &mut self,
        inst: &Instance,
        fields: &HashMap<String, usize>,
        errors: &mut Vec<(String, Data)>,
    ) {
        let f = self.source;
        let t = &f.tree;
        let mut declared: HashMap<_, _> = declarations(f)
            .map(|(name, id, _)| (name.to_owned(), id))
            .collect();
        let mut used: HashSet<_> = f.refs.targets().collect();
        let mut unused = Vec::new();
        for spec in astutil::import_specs(t, f.root) {
            let Some(info) = astutil::parse_import_spec(t, spec) else {
                continue;
            };
            let Node::ImportSpec { name, path } = t.node(spec) else {
                continue;
            };
            let Node::BasicLit { value, .. } = t.node(*path) else {
                continue;
            };
            let ident = if name.is_none() {
                inst.imports
                    .iter()
                    .find(|(p, _)| p == &info.id)
                    .map_or(info.ident, |(_, i)| i.package.clone())
            } else {
                info.ident
            };
            let pos = self.position(start_pos(t, spec));
            if let Some(&prev) = declared.get(&ident) {
                errors.push((
                    format!(
                        "{ident} redeclared as imported package name\n\tprevious declaration at {}",
                        self.nodes.position(start_pos(t, prev))
                    ),
                    pos,
                ));
                continue;
            }
            declared.insert(ident.clone(), spec);
            for &id in &self.unresolved {
                if astutil::ident_name(t, id) == Some(&ident) {
                    self.links.insert(id, self.base + spec.0 as usize);
                    used.insert(spec);
                }
            }
            if !used.contains(&spec) {
                let mut msg = format!("imported and not used: {}", t.text(*value));
                if name.is_some() {
                    msg.push_str(" as ");
                    msg.push_str(&ident);
                }
                unused.push((msg, pos));
            }
        }
        errors.extend(unused);
        self.unresolved.retain(|&id| {
            if let Some(&target) = astutil::ident_name(t, id).and_then(|name| fields.get(name)) {
                self.links.insert(id, target);
            }
            !self.links.contains_key(&id)
        });
    }

    fn position(&self, p: Pos) -> Data {
        position(self.filename, p.offset(), self.nodes.line_col(p))
    }

    fn node(&mut self, id: NodeId) -> Data {
        let t = &self.source.tree;
        let mut node = Object::new(go_type(t.node(id)));
        node.methods = vec![
            ("Pos", Method::Getter(self.position(start_pos(t, id)))),
            ("End", Method::Getter(self.position(end_pos(t, id)))),
        ];
        for (key, v) in self.nodes.fields(id) {
            // Ident.Node is a non-owning edge, including for self references.
            if let Val::Ref(None) = v
                && let Some(&index) = self.links.get(&id)
            {
                node.methods.push((key, Method::Reference(index)));
            } else if let Val::Ref(Some(target)) = v {
                node.methods
                    .push((key, Method::Reference(self.base + target.0 as usize)));
            } else {
                node.fields.push((key, self.value(v)));
            }
        }
        match t.node(id) {
            Node::File { .. } => {
                node.fields.push((
                    "Unresolved",
                    slice(
                        "[]*ast.Ident",
                        self.unresolved
                            .iter()
                            .map(|id| self.references[self.base + id.0 as usize].clone())
                            .collect(),
                    ),
                ));
                node.methods.push((
                    "PackageName",
                    Method::Getter(Data::String(self.source.package_name())),
                ));
            }
            Node::Ident { name, .. } => {
                let scope = self
                    .source
                    .refs
                    .scope(id)
                    .or_else(|| self.links.contains_key(&id).then_some(self.source.root));
                if let Some(scope) = scope {
                    node.methods
                        .push(("Scope", Method::Reference(self.base + scope.0 as usize)));
                } else {
                    node.fields.push(("Scope", Data::Null));
                }
                let name = t.text(*name);
                node.display = Some(name.to_owned());
                node.methods
                    .push(("String", Method::Getter(Data::String(name.into()))));
            }
            _ => {}
        }
        let data = Data::from(node);
        self.references[self.base + id.0 as usize] = data.clone();
        data
    }

    fn value(&mut self, v: Val) -> Data {
        match v {
            Val::Node(id) | Val::Ref(id) => id.map_or(Data::Null, |id| self.node(id)),
            Val::Nodes(ty, _, ids) => slice(
                ty,
                ids.into_iter()
                    .map(|id| self.value(Val::Node(id)))
                    .collect(),
            ),
            Val::Comments(comments) => slice(
                "[]*ast.Comment",
                comments
                    .into_iter()
                    .map(|c| {
                        let mut comment = Object::new("*ast.Comment");
                        comment.fields = vec![
                            ("Slash", self.position(c.slash)),
                            (
                                "Text",
                                Data::String(self.source.tree.text(c.text).to_owned()),
                            ),
                        ];
                        comment.into()
                    })
                    .collect(),
            ),
            Val::Pos(p) => self.position(p),
            Val::Str(s) => Data::String(s),
            Val::Bool(b) => Data::Bool(b),
            Val::Int(n) => Data::Int(n.into()),
            Val::Tok(k) => Data::String(k.unwrap_or("ILLEGAL").into()),
        }
    }
}

pub(super) fn position(filename: &str, offset: Option<u32>, lc: Option<(u32, u32)>) -> Data {
    let mut pos = Object::new("token.Pos");
    let s = lc.map_or_else(|| "-".into(), |(l, c)| format!("{filename}:{l}:{c}"));
    pos.display = Some(s.clone());
    let (line, col) = lc.unwrap_or_default();
    pos.methods = vec![
        ("String", Method::Getter(Data::String(s))),
        ("IsValid", Method::Getter(Data::Bool(offset.is_some()))),
        (
            "Offset",
            Method::Getter(Data::Int(offset.unwrap_or_default().into())),
        ),
        (
            "Filename",
            Method::Getter(Data::String(if offset.is_some() {
                filename.into()
            } else {
                String::new()
            })),
        ),
        ("Line", Method::Getter(Data::Int(line.into()))),
        ("Column", Method::Getter(Data::Int(col.into()))),
    ];
    pos.into()
}
