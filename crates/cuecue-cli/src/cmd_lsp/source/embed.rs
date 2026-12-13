//! An embedded file has one source identity even when several packages
//! constrain it. Follow the reverse links only to find schema information.
use super::{FileId, FileKind, Graph, Id, Role, Span, literal};
use cuecue_encoding::{Data, NodeId};
use cuecue_load::{DataFile, EmbedValue};

impl<'a> Graph<'a> {
    fn path(&self, mut id: Id) -> (Id, Vec<&str>) {
        let mut path = Vec::new();
        while let Some((parent, name)) = self.parents.get(&id) {
            path.push(name.as_str());
            id = *parent;
        }
        (id, path)
    }

    pub(super) fn unified(&self, id: Id) -> Vec<Id> {
        let (root, path) = self.path(id);
        let mut nodes = vec![root];
        for name in path.into_iter().rev() {
            nodes = self.select(&nodes, name);
        }
        if !nodes.contains(&id) {
            nodes.push(id);
        }
        nodes
    }

    pub(super) fn schemas(&self, id: Id) -> Vec<Id> {
        if self.embedders.is_empty() {
            return Vec::new();
        }
        let (root, path) = self.path(id);
        let Some(owners) = self.embedders.get(&root) else {
            return Vec::new();
        };
        let mut nodes = owners.clone();
        for name in path.into_iter().rev() {
            nodes = self.select(&nodes, name);
        }
        nodes
    }

    pub(super) fn child(&mut self, parent: Id, name: &str) -> Id {
        if let Some(&v) = self.nodes[parent].fields.get(name) {
            return v;
        }
        let v = self.new_node(None);
        self.nodes[parent].fields.insert(name.to_owned(), v);
        self.parents.insert(v, (parent, name.to_owned()));
        v
    }

    pub(super) fn attach(
        &mut self,
        target: Id,
        file: usize,
        attr: Span,
        value: &'a EmbedValue,
        at: Option<usize>,
    ) {
        if let Some(h) = &mut self.index {
            h.embed(file, attr, value);
        }
        match value {
            EmbedValue::File(data) => self.link_data(target, data),
            EmbedValue::Glob(files) => {
                let active =
                    at.is_some_and(|p| (attr.start as usize..=attr.end as usize).contains(&p));
                if active && at == Some(attr.end as usize) && self.cursor.fields.is_none() {
                    self.cursor.receiver = Some(target);
                }
                for (name, data) in files {
                    let key = self.child(target, name);
                    self.link_data(key, data);
                    if active
                        && let Some(h) = &mut self.index
                        && !h.navigating()
                    {
                        h.glob.push((name, key));
                    }
                }
            }
        }
    }

    fn link_data(&mut self, target: Id, file: &'a DataFile) {
        let root = if let Some(&id) = self.data.get(&file.path) {
            id
        } else {
            let Some(src) = file.text() else { return };
            let data = file.decode(FileId(0));
            if data.as_ref().is_ok_and(|d| d.documents().len() != 1) {
                return;
            }
            let root = self.new_node(None);
            self.data.insert(file.path.clone(), root);
            if let Ok(data) = data {
                let index = self
                    .index
                    .as_mut()
                    .map_or(0, |h| h.file(&file.path, src, None, None, root, false));
                self.add_data(root, index, file.kind, data, 0, (None, None));
            } else if file.kind == FileKind::Json {
                let parsed = std::sync::Arc::new(cuecue_syntax::parse_file(src, FileId(0)));
                self.file(root, None, &parsed, src, None, &file.path);
            }
            root
        };
        self.nodes[target].links.push(root);
        self.embedders.entry(root).or_default().push(target);
    }

    pub(super) fn add_data(
        &mut self,
        root: Id,
        file: usize,
        kind: FileKind,
        data: Data<'a>,
        offset: usize,
        (at, focus): (Option<usize>, Option<NodeId>),
    ) {
        let Some(doc) = data.root() else { return };

        let offset = u32::try_from(offset).unwrap_or_default();
        let render = at.is_none() && self.index.is_some() && !self.navigating();
        let mut stack = vec![(root, doc)];
        while let Some((id, node)) = stack.pop() {
            if Some(node.id()) == focus {
                self.cursor.fields = Some(id);
            }
            if id != root && render {
                self.values.insert(id, (self.documents.len(), node.id()));
            }
            for (key, value) in node.entries() {
                let Some(name) = key.as_str() else { continue };
                let child = self.child(id, name);
                let mut span = key.span();
                span.start += offset;
                span.end += offset;
                if kind == FileKind::Json && !literal::label_needs_quoting(name) {
                    span.start += 1;
                    span.end = span.end.saturating_sub(1);
                }
                self.site(file, span, child, Role::Declaration);
                if let Some(h) = &mut self.index
                    && at.is_some_and(|p| (span.start as usize..=span.end as usize).contains(&p))
                {
                    h.definition = Some(child);
                }
                stack.push((child, value));
            }
            for (i, value) in node.items().enumerate() {
                let child = self.child(id, &format!("__{i}"));
                stack.push((child, value));
            }
        }
        if render {
            self.documents.push(data);
        }
    }
}
