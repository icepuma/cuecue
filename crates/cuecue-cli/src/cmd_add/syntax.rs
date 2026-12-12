//! The parsed files visible to a template through build.Instance.Files.
use cuecue_format::{Node, NodeId, Pos};
use cuecue_load::File;
use cuecue_stdlib::template::{Data, Method, Object};
use cuecue_tools::{
    SourceFile,
    astinternal::{Nodes, Val, go_type, start_pos},
    astutil::end_pos,
};

pub(super) fn file(f: &File, filename: &str, references: &mut Vec<Data>) -> Data {
    let source = SourceFile::from_ast(&f.parsed.ast, &f.src);
    let base = references.len();
    references.resize(base + source.tree.len(), Data::Null);
    let mut view = View {
        source: &source,
        filename,
        nodes: Nodes::new(&source.tree, &source.refs, filename),
        base,
        references,
    };
    view.node(source.root)
}

struct View<'a> {
    source: &'a SourceFile<'a>,
    filename: &'a str,
    nodes: Nodes<'a, 'a>,
    base: usize,
    references: &'a mut Vec<Data>,
}

impl View<'_> {
    fn position(&self, p: Pos) -> Data {
        let mut pos = Object::new("token.Pos");
        let s = self.nodes.position(p);
        pos.display = Some(s.clone());
        let (line, col) = self.nodes.line_col(p).unwrap_or_default();
        pos.methods = vec![
            ("String", Method::Getter(Data::String(s))),
            ("IsValid", Method::Getter(Data::Bool(p.is_valid()))),
            (
                "Offset",
                Method::Getter(Data::Int(p.offset().unwrap_or_default().into())),
            ),
            (
                "Filename",
                Method::Getter(Data::String(if p.is_valid() {
                    self.filename.into()
                } else {
                    String::new()
                })),
            ),
            ("Line", Method::Getter(Data::Int(line.into()))),
            ("Column", Method::Getter(Data::Int(col.into()))),
        ];
        pos.into()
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
            if let Val::Ref(Some(target)) = v {
                node.methods
                    .push((key, Method::Reference(self.base + target.0 as usize)));
            } else {
                node.fields.push((key, self.value(v)));
            }
        }
        match t.node(id) {
            Node::File { .. } => node.methods.push((
                "PackageName",
                Method::Getter(Data::String(self.source.package_name())),
            )),
            Node::Ident { name, .. } => {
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
            Val::Nodes(_, _, ids) => Data::List(
                ids.into_iter()
                    .map(|id| self.value(Val::Node(id)))
                    .collect(),
            ),
            Val::Comments(comments) => Data::List(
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
