//! Comments: go-yaml's placement rules of `parser.mapping` and CUE's rules of
//! `internal/encoding/yaml` (`addHeadCommentsToPending`, `addCommentsToNode`) that attach them
//! to the decoded nodes.

use super::{Composer, Extractor, YKind, YNode};
use crate::data::{Comment, CommentPos, Kind, NodeId};

impl Composer<'_> {
    /// The comments of the end event of collection `id`; a block mapping's foot comment is
    /// its last key's.
    pub(super) fn end_comments(&mut self, id: usize) {
        let c = std::mem::take(&mut self.p.comments);
        let n = &mut self.nodes[id];
        n.line_comment = c.line;
        n.foot = c.foot;
        if n.kind == YKind::Map && !n.flow && !n.foot.is_empty() && n.children.len() > 1 {
            let foot = std::mem::take(&mut n.foot);
            let k = n.children[n.children.len() - 2];
            self.nodes[k].foot = foot;
        }
    }

    /// The decode rules of go-yaml's `parser.mapping` for comments, once child `id` of
    /// `parent` is complete.
    pub(super) fn completed(&mut self, parent: usize, id: usize) {
        if self.nodes[parent].kind != YKind::Map {
            return;
        }
        let n = self.nodes[parent].children.len();
        if n % 2 == 1 {
            // A dedented foot comment of a key is the prior value's.
            if !self.nodes[parent].flow && !self.nodes[id].foot.is_empty() && n > 2 {
                let foot = std::mem::take(&mut self.nodes[id].foot);
                let prior = self.nodes[parent].children[n - 3];
                self.nodes[prior].foot = foot;
            }
        } else {
            let k = self.nodes[parent].children[n - 2];
            if self.nodes[k].foot.is_empty() && !self.nodes[id].foot.is_empty() {
                self.nodes[k].foot = std::mem::take(&mut self.nodes[id].foot);
            }
        }
    }
}

/// go-yaml comment text as CUE comment lines.
fn cue_comments(src: &str) -> Vec<String> {
    src.split('\n')
        .filter(|l| !l.is_empty())
        .map(|l| format!("//{}", l.get(1..).unwrap_or_default()))
        .collect()
}

impl<'a> Extractor<'a> {
    /// CUE's `addHeadCommentsToPending` for a node on `line` with head comment `head`.
    pub(super) fn add_head(&mut self, head: &str, line: usize) {
        let cs = cue_comments(head);
        if self.pending.is_empty()
            && !cs.is_empty()
            && self
                .last_line
                .is_some_and(|last| line.saturating_sub(cs.len()) >= last + 2)
        {
            self.pending_section = true;
        }
        self.pending.extend(cs);
    }

    /// CUE's `addCommentsToNode`: pending head comments and foot comments of non-structs go
    /// before the node, the line comment after it, and a struct's foot comments at its end.
    /// Without a node, the comments are dropped.
    pub(super) fn add_comments(
        &mut self,
        id: Option<NodeId>,
        line: &str,
        foot: &str,
        is_struct: bool,
    ) {
        let mut foot = cue_comments(foot);
        if !is_struct {
            self.pending.append(&mut foot);
        }
        let lines = std::mem::take(&mut self.pending);
        let section = std::mem::take(&mut self.pending_section);
        let Some(id) = id else {
            return;
        };
        let mut add = |pos, section, lines: Vec<String>| {
            if !lines.is_empty() {
                self.b.comment(
                    id,
                    Comment {
                        pos,
                        section,
                        lines,
                    },
                );
            }
        };
        add(CommentPos::Doc, section, lines);
        add(CommentPos::Line, false, cue_comments(line));
        add(CommentPos::End, false, foot);
    }

    pub(super) fn node_comments(&mut self, id: NodeId, n: &YNode<'a>) {
        let is_struct = matches!(self.b.get(id).kind, Kind::Map(_));
        self.add_comments(Some(id), &n.line_comment, &n.foot, is_struct);
    }
}
