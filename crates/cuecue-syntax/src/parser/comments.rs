//! Comment attachment, two ways:
//!
//! - [`attach`] groups comments and attaches them to declarations after parsing (cheap: nothing
//!   is done for files without comments). Like Go: adjacent comments with no blank line between
//!   them form a group; a group on the same line as the end of a declaration (optionally followed
//!   by `,`) is its line comment; a group ending on the line right before a declaration is its
//!   doc comment.
//! - [`Tracker`] reproduces Go's parser-driven attachment to every node (`commentState`,
//!   `openComments`, `closeNode`, ...), for [`crate::ParseOptions::node_comments`]. The parser
//!   calls the `c_*` hooks at the same points as Go's parser; they are no-ops when tracking is
//!   off, so a normal parse pays one branch per hook.

use super::{FxMap, Parser};
use crate::ast::{Ast, CommentGroup, CommentKind, DeclId, NodeComment, NodeKey, Slice};
use crate::lexer::TokenKind as T;
use crate::{RelPos, SourceMap, Span};
use std::collections::HashMap;

/// Go's `commentState`, kept as a stack (Go's states nest strictly).
#[derive(Default)]
struct State {
    pos: i8,
    groups: Vec<u32>,
    is_list: i32,
    last_child: Option<NodeKey>,
    last_pos: i8,
}

/// Go's comment bookkeeping during a parse.
pub(super) struct Tracker {
    map: SourceMap,
    states: Vec<State>,
    groups: Vec<NodeComment>,
    /// Comment spans of all groups; `NodeComment::comments` index here until [`Tracker::finish`].
    spans: Vec<Span>,
    lead: Option<u32>,
    attached: FxMap<NodeKey, Vec<u32>>,
    has_prev: bool,
    /// The parse went off Go's track (only after syntax errors); give up.
    failed: bool,
}

impl Tracker {
    pub(super) fn new(src: &str) -> Self {
        Self {
            map: SourceMap::new(src),
            states: vec![State {
                pos: -1,
                ..State::default()
            }],
            groups: Vec::new(),
            spans: Vec::new(),
            lead: None,
            attached: FxMap::default(),
            has_prev: false,
            failed: false,
        }
    }

    fn line(&self, off: u32) -> u32 {
        self.map.line_col(off).line
    }

    fn add(&mut self, g: u32) {
        let Some(st) = self.states.last_mut() else {
            self.failed = true;
            return;
        };
        self.groups[g as usize].position = st.pos;
        st.groups.push(g);
    }

    /// Go's `ast.AddComment`: keeps the list sorted by position, stably.
    fn add_comment(&mut self, n: NodeKey, g: u32) {
        let p = self.groups[g as usize].position;
        let list = self.attached.entry(n).or_default();
        list.push(g);
        let mut i = list.len() - 1;
        while i > 0 && self.groups[list[i - 1] as usize].position > p {
            list.swap(i - 1, i);
            i -= 1;
        }
    }

    fn open(&mut self) -> usize {
        let mut child = State::default();
        let Some(cur) = self.states.last_mut() else {
            self.failed = true;
            return 0;
        };
        if cur.is_list > 0 {
            let groups = std::mem::take(&mut cur.groups);
            if let Some(last) = cur.last_child {
                let last_pos = cur.last_pos;
                let mut all: Vec<u32> = groups
                    .iter()
                    .copied()
                    .filter(|&g| self.groups[g as usize].position == 0)
                    .collect();
                all.extend(self.attached.get(&last).into_iter().flatten());
                for &g in &groups {
                    if self.groups[g as usize].position != 0 {
                        self.groups[g as usize].position = last_pos;
                        all.push(g);
                    }
                }
                self.attached.insert(last, all);
            } else {
                for &g in &groups {
                    self.groups[g as usize].position = 0;
                }
                child.groups = groups;
            }
        }
        if let Some(lead) = self.lead.take() {
            child.groups.push(lead);
        }
        self.states.push(child);
        self.states.len() - 1
    }

    fn close(&mut self, c: usize, n: Option<NodeKey>) {
        if self.states.len() != c + 1 {
            self.failed = true;
            return;
        }
        let Some(st) = self.states.pop() else { return };
        if let Some(p) = self.states.last_mut() {
            p.last_child = n;
            p.last_pos = st.pos;
            p.pos = p.pos.wrapping_add(1);
        }
        if let Some(n) = n {
            for g in st.groups {
                self.add_comment(n, g);
            }
        }
    }

    fn open_list(&mut self) {
        match self.states.last_mut() {
            Some(cur) if cur.is_list > 0 => cur.is_list += 1,
            Some(_) => self.states.push(State {
                is_list: 1,
                ..State::default()
            }),
            None => self.failed = true,
        }
    }

    fn close_list(&mut self) {
        let Some(cur) = self.states.last_mut() else {
            self.failed = true;
            return;
        };
        if let Some(last) = cur.last_child {
            let last_pos = cur.last_pos;
            for g in std::mem::take(&mut cur.groups) {
                self.groups[g as usize].position = last_pos;
                self.add_comment(last, g);
            }
        }
        let Some(cur) = self.states.last_mut() else {
            return;
        };
        cur.is_list -= 1;
        if cur.is_list < 0 {
            self.failed = true;
            return;
        }
        if cur.is_list == 0 {
            if self.states.len() < 2 {
                self.failed = true;
                return;
            }
            let Some(st) = self.states.pop() else { return };
            if let Some(p) = self.states.last_mut() {
                p.groups.extend(st.groups);
                p.pos = p.pos.wrapping_add(1);
            }
        }
    }

    /// Moves the result into `ast`.
    pub(super) fn finish(self, ast: &mut Ast) {
        if self.failed {
            return;
        }
        #[allow(clippy::cast_possible_truncation)]
        let base = ast.spans.len() as u32;
        ast.spans.extend_from_slice(&self.spans);
        let mut entries: Vec<_> = self.attached.into_iter().collect();
        entries.sort_unstable_by_key(|e| e.0);
        for (key, list) in entries {
            #[allow(clippy::cast_possible_truncation)]
            let start = ast.node_comment_list.len() as u32;
            ast.node_comment_list.extend(list.iter().map(|&g| {
                let mut c = self.groups[g as usize];
                c.comments.start += base;
                c
            }));
            #[allow(clippy::cast_possible_truncation)]
            ast.node_comment_index.push((key, start, list.len() as u32));
        }
    }
}

impl Parser<'_> {
    /// Go's `openComments`. Returns the state to pass to [`Parser::c_close`].
    pub(super) fn c_open(&mut self) -> usize {
        match &mut self.cmt {
            Some(t) if !t.failed => t.open(),
            _ => 0,
        }
    }

    /// Go's `closeNode`.
    pub(super) fn c_close(&mut self, c: usize, n: Option<NodeKey>) {
        if let Some(t) = &mut self.cmt
            && !t.failed
        {
            t.close(c, n);
        }
    }

    /// `c_close` for an expression node.
    pub(super) fn c_close_expr(&mut self, c: usize, x: crate::ExprId) {
        if self.cmt.is_some() {
            let key = NodeKey::new(crate::NodeKind::Expr, self.span_of(x));
            self.c_close(c, Some(key));
        }
    }

    pub(super) fn c_open_list(&mut self) {
        if let Some(t) = &mut self.cmt
            && !t.failed
        {
            t.open_list();
        }
    }

    pub(super) fn c_close_list(&mut self) {
        if let Some(t) = &mut self.cmt
            && !t.failed
        {
            t.close_list();
        }
    }

    /// Sets the token counter of state `c`, like Go's `c.pos = n`.
    pub(super) fn c_set_pos(&mut self, c: usize, pos: i8) {
        if let Some(t) = &mut self.cmt
            && let Some(st) = t.states.get_mut(c)
        {
            st.pos = pos;
        }
    }

    /// Go's `next` with comment grouping; `self.tok` has not been advanced yet.
    pub(super) fn next_tracked(&mut self, mut t: Box<Tracker>) {
        if let Some(lead) = t.lead.take() {
            t.add(lead);
        }
        let prev_valid = std::mem::replace(&mut t.has_prev, true);
        let prev_off = self.tok.span.start;
        self.next0();
        if let Some(st) = t.states.last_mut() {
            st.pos = st.pos.wrapping_add(1);
        }
        if self.tok.kind == T::Comment {
            let mut comment = None;
            let mut current_line = t.line(self.tok.span.start);
            let mut prev_line = if prev_valid { t.line(prev_off) } else { 0 };
            if prev_line == current_line {
                let (g, endline) = self.consume_group(&mut t, prev_line, 0);
                if t.line(self.tok.span.start) != endline || self.tok.kind == T::Eof {
                    t.groups[g as usize].line = true;
                }
                comment = Some(g);
            }
            let mut endline: i64 = -1;
            while self.tok.kind == T::Comment {
                if let Some(g) = comment {
                    t.add(g);
                }
                let (g, e) = self.consume_group(&mut t, prev_line, 1);
                comment = Some(g);
                endline = i64::from(e);
                prev_line = current_line;
                current_line = t.line(self.tok.span.start);
            }
            if let Some(g) = comment {
                let next_line = i64::from(t.line(self.tok.span.start));
                if endline + 1 == next_line && self.tok.kind != T::Eof {
                    t.groups[g as usize].doc = true;
                    t.lead = Some(g);
                } else {
                    t.add(g);
                }
            }
        }
        self.cmt = Some(t);
    }

    /// Go's `consumeCommentGroup`.
    fn consume_group(&mut self, t: &mut Tracker, prev_line: u32, n: u32) -> (u32, u32) {
        let mut endline = t.line(self.tok.span.start);
        let rel = match endline.wrapping_sub(prev_line) {
            0 => RelPos::Blank,
            1 => RelPos::Newline,
            _ => RelPos::NewSection,
        };
        #[allow(clippy::cast_possible_truncation)]
        let start = t.spans.len() as u32;
        while self.tok.kind == T::Comment && t.line(self.tok.span.start) <= endline + n {
            endline = t.line(self.tok.span.start);
            t.spans.push(self.tok.span);
            self.comments.push(self.tok.span);
            self.next0();
        }
        #[allow(clippy::cast_possible_truncation)]
        let g = t.groups.len() as u32;
        #[allow(clippy::cast_possible_truncation)]
        t.groups.push(NodeComment {
            comments: Slice::new(start, t.spans.len() as u32 - start),
            doc: false,
            line: false,
            position: 0,
            rel,
        });
        (g, endline)
    }
}

pub(super) fn attach(ast: &mut Ast, src: &str, comments: &[Span]) {
    if comments.is_empty() {
        return;
    }
    let map = SourceMap::new(src);
    let line = |off: u32| map.line_col(off).line;

    // Outermost declaration starting / ending at each offset.
    let mut starts: HashMap<u32, (DeclId, u32)> = HashMap::new();
    let mut ends: HashMap<u32, (DeclId, u32)> = HashMap::new();
    for (i, d) in ast.decls.iter().enumerate() {
        let span = ast.decl_span(d);
        #[allow(clippy::cast_possible_truncation)]
        let id = DeclId(i as u32);
        let len = span.end - span.start;
        for (m, k) in [(&mut starts, span.start), (&mut ends, span.end)] {
            let e = m.entry(k).or_insert((id, len));
            if len > e.1 {
                *e = (id, len);
            }
        }
    }

    let bytes = src.as_bytes();
    let mut i = 0;
    while i < comments.len() {
        let first = comments[i];
        // A comment after code on its line is a group of its own.
        let prev = prev_code_end(bytes, first.start);
        let mut j = i + 1;
        if prev.is_none() {
            while j < comments.len()
                && line(comments[j].start) == line(comments[j - 1].start) + 1
                && prev_code_end(bytes, comments[j].start).is_none()
            {
                j += 1;
            }
        }
        let last = comments[j - 1];
        let (kind, decl) = if let Some(p) = prev {
            match ends.get(&p) {
                Some(&(d, _)) => (CommentKind::Line, Some(d)),
                None => (CommentKind::Free, None),
            }
        } else {
            let next = next_code_start(bytes, last.end);
            match next.and_then(|n| starts.get(&n).map(|&(d, _)| (n, d))) {
                Some((n, d)) if line(n) == line(last.start) + 1 => (CommentKind::Doc, Some(d)),
                _ => (CommentKind::Free, None),
            }
        };
        #[allow(clippy::cast_possible_truncation)]
        let start = ast.spans.len() as u32;
        ast.spans.extend_from_slice(&comments[i..j]);
        #[allow(clippy::cast_possible_truncation)]
        let g = ast.comment_groups.len() as u32;
        ast.comment_groups.push(CommentGroup {
            span: Span::new(first.start, last.end),
            #[allow(clippy::cast_possible_truncation)]
            comments: Slice::new(start, (j - i) as u32),
            kind,
            decl,
        });
        if let Some(d) = decl {
            ast.comment_index.push((d, g));
        }
        i = j;
    }
    ast.comment_index.sort_unstable();
}

/// End of the code before `off` on the same line (skipping one `,`), if any.
fn prev_code_end(b: &[u8], off: u32) -> Option<u32> {
    let mut i = off as usize;
    let skip_ws = |i: &mut usize| {
        while *i > 0 && matches!(b[*i - 1], b' ' | b'\t' | b'\r') {
            *i -= 1;
        }
    };
    skip_ws(&mut i);
    if i == 0 || b[i - 1] == b'\n' {
        return None;
    }
    if b[i - 1] == b',' {
        i -= 1;
        skip_ws(&mut i);
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(i as u32)
}

fn next_code_start(b: &[u8], off: u32) -> Option<u32> {
    let i = off as usize
        + b.get(off as usize..)?
            .iter()
            .position(|c| !c.is_ascii_whitespace())?;
    #[allow(clippy::cast_possible_truncation)]
    Some(i as u32)
}

#[cfg(test)]
mod tests {
    use crate::{CommentKind, Decl, FileId, parse_file};

    #[test]
    fn attachment() {
        let src = "// file\n\n// doc a\n// more\na: 1 // line a\nb: {\n\t// doc c\n\tc: 2, // line c\n}\n// free\n";
        let r = parse_file(src, FileId(0));
        assert_eq!(r.diagnostics, []);
        let ast = &r.ast;
        let kinds: Vec<_> = ast
            .comments()
            .iter()
            .map(|g| (g.kind, g.span.text(src)))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (CommentKind::Free, "// file"),
                (CommentKind::Doc, "// doc a\n// more"),
                (CommentKind::Line, "// line a"),
                (CommentKind::Doc, "// doc c"),
                (CommentKind::Line, "// line c"),
                (CommentKind::Free, "// free"),
            ]
        );
        let mut ids = ast.file.decls.ids();
        let (Some(a), Some(b)) = (ids.next(), ids.next()) else {
            unreachable!("two decls")
        };
        let doc = ast.doc_comment(a).map(|g| g.comments);
        assert_eq!(doc.map(|s| s.len), Some(2));
        assert!(ast.line_comment(a).is_some());
        let Decl::Field(b) = ast.decl(b) else {
            unreachable!("b is a field")
        };
        let crate::ExprKind::Struct { decls, .. } = ast[b.value].kind else {
            unreachable!("struct")
        };
        let c = decls.ids().next().unwrap_or(crate::DeclId(0));
        assert_eq!(
            ast.doc_comment(c).map(|g| g.span.text(src)),
            Some("// doc c")
        );
    }
}
