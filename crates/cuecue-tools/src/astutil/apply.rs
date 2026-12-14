//! Go's `astutil.Apply`: a traversal that may replace the nodes it visits.

use std::collections::HashMap;

use cuecue_format::{Node, NodeId, Tree};

use super::{Refs, copy_comments};

#[derive(Clone, Copy, Debug)]
struct Frame {
    node: NodeId,
    modified: bool,
}

/// The position of a node in an [`apply`] traversal (Go's `astutil.Cursor`): the node, its
/// ancestors, and whether anything below it was modified.
#[derive(Debug)]
pub struct Cursor<'c, 'a> {
    pub tree: &'c mut Tree<'a>,
    pub refs: &'c mut Refs,
    stack: Vec<Frame>,
    mapping: HashMap<NodeId, NodeId>,
    stopped: bool,
    deleted: bool,
}

impl Cursor<'_, '_> {
    /// The current node.
    pub fn node(&self) -> NodeId {
        self.stack.last().map_or(NodeId(0), |f| f.node)
    }

    /// The `up`th ancestor of the current node (1 for its parent).
    pub fn ancestor(&self, up: usize) -> Option<NodeId> {
        let n = self.stack.len();
        (up < n).then(|| self.stack[n - 1 - up].node)
    }

    /// Go's `Cursor.Replace`: replaces the current node by `n`, which takes over the comments
    /// of the node it replaces unless it has its own.
    pub fn replace(&mut self, n: NodeId) {
        let old = self.node();
        if let Some(f) = self.stack.last_mut() {
            f.modified = true;
            f.node = n;
        }
        if self.tree.comments(n).is_empty() {
            copy_comments(self.tree, n, old);
            self.tree.set_comments(old, Vec::new());
        }
    }

    /// Go's `Cursor.Delete`: removes the current node from the declarations of the file or
    /// struct holding it, the only lists [`apply`] deletes from.
    pub fn delete(&mut self) {
        self.deleted = true;
        if let Some(f) = self.stack.last_mut() {
            f.modified = true;
        }
    }

    /// Go's `Cursor.Modified`: whether the node or anything below it was modified.
    pub fn modified(&self) -> bool {
        self.stack.last().is_some_and(|f| f.modified)
    }

    /// Go's `Cursor.ClearEnclosingModified`: modifications below the current node no longer
    /// count as modifications of its ancestors.
    pub fn clear_enclosing_modified(&mut self) {
        if let Some(f) = self.stack.last_mut() {
            f.modified = false;
        }
    }
}

/// A callback of [`apply`].
pub type Visit<'f, 'a> = &'f mut dyn FnMut(&mut Cursor<'_, 'a>) -> bool;

/// Go's `astutil.Apply`: traverses the tree rooted at `root` in Go's `ast.Walk` order
/// (comments first), calling `before` on the way down and `after` on the way up. `before`
/// returning false, or replacing the node, skips the node's children and `after`; `after`
/// returning false stops the traversal. Returns the root, which may have been replaced.
/// References to replaced nodes are pointed at their replacements.
pub fn apply<'a>(
    tree: &mut Tree<'a>,
    refs: &mut Refs,
    root: NodeId,
    before: Option<Visit<'_, 'a>>,
    after: Option<Visit<'_, 'a>>,
) -> NodeId {
    let mut c = Cursor {
        tree,
        refs,
        stack: Vec::new(),
        mapping: HashMap::new(),
        stopped: false,
        deleted: false,
    };
    let (mut before, mut after) = (before, after);
    let new_root = visit(&mut c, &mut before, &mut after, root);
    if new_root != root {
        c.mapping.insert(root, new_root);
    }
    let root = new_root;
    let mapping = std::mem::take(&mut c.mapping);
    if !mapping.is_empty() {
        c.refs.remap(&mapping);
    }
    root
}

fn field_value(t: &Tree<'_>, n: NodeId) -> Option<NodeId> {
    match t.node(n) {
        Node::Field(f) => f.value,
        _ => None,
    }
}

fn visit<'a>(
    c: &mut Cursor<'_, 'a>,
    before: &mut Option<Visit<'_, 'a>>,
    after: &mut Option<Visit<'_, 'a>>,
    id: NodeId,
) -> NodeId {
    c.stack.push(Frame {
        node: id,
        modified: false,
    });
    let descend =
        !c.stopped && before.as_mut().is_none_or(|b| b(c)) && c.node() == id && !c.deleted;
    if descend {
        let mut kids = c.tree.comments(id).to_vec();
        c.tree.children(id, &mut kids);
        for k in kids {
            let nk = visit(c, before, after, k);
            if std::mem::take(&mut c.deleted) {
                c.tree.remove_child(id, k);
                continue;
            }
            if nk != k {
                c.tree.replace_child(id, k, nk);
                c.mapping.insert(k, nk);
            }
        }
        let before_value = field_value(c.tree, id);
        if !c.stopped
            && let Some(a) = after.as_mut()
        {
            c.stopped = !a(c);
        }
        let now = field_value(c.tree, id);
        if let (Some(b), Some(n)) = (before_value, now)
            && b != n
        {
            c.mapping.insert(b, n);
        }
    }
    let f = c.stack.pop().unwrap_or(Frame {
        node: id,
        modified: false,
    });
    if f.modified
        && let Some(p) = c.stack.last_mut()
    {
        p.modified = true;
    }
    f.node
}
