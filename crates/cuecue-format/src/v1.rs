//! The pre-v2 formatter of Go's `cue/format` (`node.go`, `printer.go` and `config.fprint`),
//! which `cue` uses when the `formatv2` experiment is disabled (`CUE_EXPERIMENT=formatv2=0`).
//!
//! A formatter walks the tree and hands a stream of tokens and whitespace directives to a
//! printer, which adjusts the spacing by the source's relative positions; the result goes
//! through Go's `text/tabwriter` ([`tabwriter`]), which aligns the cells the printer separated
//! with vertical tabs.

mod tabwriter;

use cuecue_syntax::SourceMap;
use cuecue_syntax::lexer::TokenKind as T;

use crate::convert::{is_valid_ident, quote_info, quote_label};
use crate::style::is_definition;
use crate::tree::{Comment, Node, NodeId, Pos, RelPos, Tree};

/// Formats the tree rooted at `root` as Go's pre-v2 `format.Node` does. `simplify` is
/// `format.Simplify()`; `tab_width` the indentation width of the tab writer (Go's default 8).
///
/// # Errors
/// The messages of identifiers that are not valid (Go's `invalid identifier %q`), with the
/// partial output.
pub(crate) fn fprint(
    tree: &mut Tree<'_>,
    root: NodeId,
    simplify: bool,
    tab_width: usize,
) -> Result<String, (String, Vec<String>)> {
    if simplify {
        // Go's `printNode`: `ls.markReferences(x)` on the node.
        crate::simplify::labels(tree, root);
    }
    let lines = line_starts(tree.source());
    let mut f = Formatter::new(tree, simplify, lines);
    // Go's `printNode`: gobble initial whitespace.
    f.allowed = NOOVERRIDE;
    match f.t.node(root) {
        Node::File { .. } => f.file(root),
        n if is_decl_only(n) => f.decl(Some(root)),
        _ => f.expr(root),
    }
    let errs = std::mem::take(&mut f.errs);
    let out = tabwriter::write(&f.output, tab_width);
    if errs.is_empty() {
        Ok(out)
    } else {
        Err((out, errs))
    }
}

/// Nodes that are declarations but no expressions (Go's `ast.Decl` cases of `printNode`).
fn is_decl_only(n: &Node) -> bool {
    matches!(
        n,
        Node::Field(_)
            | Node::BadDecl { .. }
            | Node::Package { .. }
            | Node::ImportDecl { .. }
            | Node::Let { .. }
            | Node::Embed { .. }
            | Node::Attribute { .. }
            | Node::CommentGroup { .. }
    )
}

fn line_starts(src: &str) -> SourceMap {
    SourceMap::new(src)
}

// Go's `whiteSpace` flags.
const BLANK: u32 = 1 << 1;
const VTAB: u32 = 1 << 2;
const NOBLANK: u32 = 1 << 3;
const NOOVERRIDE: u32 = 1 << 4;
const COMMA: u32 = 1 << 5;
const TRAILCOMMA: u32 = 1 << 6;
const DECLCOMMA: u32 = 1 << 7;
const NEWLINE: u32 = 1 << 8;
const FORMFEED: u32 = 1 << 9;
const NEWSECTION: u32 = 1 << 10;
const INDENT: u32 = 1 << 11;
const UNINDENT: u32 = 1 << 12;
const INDENTED: u32 = 1 << 13;

// Go's `token` precedences.
const LOWEST_PREC: i32 = 0;
const UNARY_PREC: i32 = 8;
const HIGHEST_PREC: i32 = 9;

/// What the formatter hands the printer (the argument types of Go's `printer.Print`).
#[derive(Clone)]
enum P {
    Tok(T),
    /// A `*ast.BasicLit`.
    Lit(NodeId),
    /// A `*ast.Ident`.
    Ident(NodeId),
    Str(String),
    /// A `*ast.CommentGroup`.
    Cg(NodeId),
    /// A `*ast.Attribute`.
    Attr(NodeId),
    Comment(Comment),
    Ws(u32),
    Pos(Pos),
}

#[derive(Clone, Copy, Default)]
struct Settings {
    node_sep: u32,
    parent_sep: u32,
}

#[derive(Clone, Default)]
struct Frame {
    cg: Vec<NodeId>,
    pos: i8,
    s: Settings,
}

struct Formatter<'t, 'a> {
    t: &'t mut Tree<'a>,
    simplify: bool,
    lines: SourceMap,
    errs: Vec<String>,

    // Go's `printer`.
    allowed: u32,
    indent_stack: Vec<u32>,
    /// `pos.Column`.
    col: usize,
    lineout: i64,
    last_tok: T,
    output: Vec<u8>,
    indent: i32,
    space_before: bool,
    prev_lbrace_on_line: bool,
    printing_comment: bool,

    // Go's `formatter`.
    stack: Vec<Frame>,
    current: Frame,
}

impl<'t, 'a> Formatter<'t, 'a> {
    fn new(t: &'t mut Tree<'a>, simplify: bool, lines: SourceMap) -> Self {
        Formatter {
            t,
            simplify,
            lines,
            errs: Vec::new(),
            allowed: 0,
            indent_stack: Vec::new(),
            col: 1,
            lineout: 0,
            last_tok: T::Illegal,
            output: Vec::new(),
            indent: 0,
            space_before: false,
            prev_lbrace_on_line: false,
            printing_comment: false,
            stack: Vec::new(),
            current: Frame {
                s: Settings {
                    node_sep: NEWLINE,
                    parent_sep: NEWLINE,
                },
                ..Frame::default()
            },
        }
    }

    // ------------------------------------------------------------------
    // Positions

    /// Go's `pos.Line()`: 0 for a position without an offset.
    fn line_for(&self, p: Pos) -> u32 {
        p.offset().map_or(0, |o| self.lines.line_col(o).line)
    }

    /// Go's `formatter.onOneLine`.
    fn on_one_line(&self, n: NodeId) -> bool {
        let a = self.t.pos(n);
        let b = self.end(n);
        if a.is_valid() && b.is_valid() {
            return self.line_for(a) == self.line_for(b);
        }
        false
    }

    /// Go's `Node.End()`.
    fn end(&self, id: NodeId) -> Pos {
        let t = &*self.t;
        let len = |p: Pos, n: usize| p.offset_by(u32::try_from(n).unwrap_or(u32::MAX));
        match t.node(id) {
            Node::BadExpr { to, .. } | Node::BadDecl { to, .. } => *to,
            Node::Bottom { pos } => len(*pos, 1),
            Node::Ident { pos, name } => len(*pos, t.text(*name).len()),
            Node::BasicLit { pos, value, .. } => len(*pos, t.text(*value).len()),
            Node::Interpolation { elts } => elts.last().map_or(Pos::NONE, |&e| self.end(e)),
            Node::Func {
                rparen, ret, body, ..
            } => match (body, ret) {
                (Some(b), _) => self.end(*b),
                (None, Some(r)) => self.end(*r),
                _ => len(*rparen, 1),
            },
            Node::FuncParam(f) | Node::Field(f) => {
                if let Some(&a) = f.attrs.last() {
                    return self.end(a);
                }
                if let Some(d) = f.default {
                    return self.end(d);
                }
                f.value
                    .or(f.alias)
                    .or(f.label)
                    .map_or(Pos::NONE, |v| self.end(v))
            }
            Node::Struct { elts, rbrace, .. } => {
                if *rbrace == Pos::NONE && !elts.is_empty() {
                    return self.end(elts[elts.len() - 1]);
                }
                len(*rbrace, 1)
            }
            Node::List { rbrack, .. } | Node::Index { rbrack, .. } | Node::Slice { rbrack, .. } => {
                len(*rbrack, 1)
            }
            Node::Ellipsis { pos, ty } => ty.map_or_else(|| len(*pos, 3), |t| self.end(t)),
            Node::For { source: e, .. }
            | Node::If { cond: e, .. }
            | Node::Let { expr: e, .. }
            | Node::Fallback { body: e, .. }
            | Node::Selector { sel: e, .. }
            | Node::Unary { x: e, .. }
            | Node::Binary { y: e, .. }
            | Node::Alias { expr: e, .. }
            | Node::Embed { expr: e } => self.end(*e),
            Node::Try { pos, expr, .. } => expr.map_or_else(|| len(*pos, 3), |e| self.end(e)),
            Node::Paren { rparen, .. } | Node::Call { rparen, .. } => len(*rparen, 1),
            Node::Postfix { op, pos, .. } => len(*pos, if *op == T::Ellipsis { 3 } else { 1 }),
            Node::PostfixAlias { field, .. } => self.end(*field),
            Node::Comprehension {
                value, fallback, ..
            } => self.end(fallback.unwrap_or(*value)),
            Node::Attribute { pos, text } => len(*pos, t.text(*text).len()),
            Node::CommentGroup { list, .. } => list
                .last()
                .map_or(Pos::NONE, |c| len(c.slash, t.text(c.text).len())),
            Node::ImportSpec { path, .. } => self.end(*path),
            Node::ImportDecl { rparen, specs, .. } => {
                if rparen.is_valid() {
                    len(*rparen, 1)
                } else {
                    specs.first().map_or(Pos::NONE, |&s| self.end(s))
                }
            }
            Node::Package { name, .. } => self.end(*name),
            Node::File { decls } => decls.last().map_or(Pos::NONE, |&d| self.end(d)),
        }
    }

    // ------------------------------------------------------------------
    // Go's `formatter` frames and comments

    fn print(&mut self, args: &[P]) {
        for x in args {
            self.pr(x.clone());
            if matches!(x, P::Str(_) | P::Tok(_)) {
                self.current.pos = self.current.pos.wrapping_add(1);
            }
        }
    }

    fn formfeed(&self) -> u32 {
        if self.current.s.node_sep == BLANK {
            return BLANK;
        }
        FORMFEED
    }

    fn before(&mut self, node: Option<NodeId>) -> bool {
        self.stack.push(self.current.clone());
        self.current = Frame {
            cg: Vec::new(),
            pos: 0,
            s: self.current.s,
        };
        self.current.s.parent_sep = self.current.s.node_sep;
        let Some(n) = node else {
            return false;
        };
        if let Node::Struct { elts, .. } = self.t.node(n)
            && elts.len() <= 1
            && self.current.s.node_sep != BLANK
            && self.on_one_line(n)
        {
            self.current.s.node_sep = BLANK;
        }
        self.current.cg = self.t.comments(n).to_vec();
        self.visit_comments(self.current.pos);
        true
    }

    fn after(&mut self, _node: Option<NodeId>) {
        self.visit_comments(127);
        self.current = self.stack.pop().unwrap_or_default();
        self.current.pos = self.current.pos.wrapping_add(1);
        self.visit_comments(self.current.pos);
    }

    fn visit_comments(&mut self, until: i8) {
        let mut printed = false;
        while let Some(&cg) = self.current.cg.first() {
            if self.t.cg_position(cg) > until {
                break;
            }
            self.current.cg.remove(0);
            if printed {
                self.pr(P::Ws(NEWSECTION));
            }
            printed = true;
            self.print_comment(cg);
        }
    }

    fn print_comment(&mut self, cg: NodeId) {
        self.pr(P::Cg(cg));
        let doc = self.t.cg_doc(cg);
        if doc && !self.output.is_empty() {
            self.pr(P::Ws(NEWLINE));
        }
        for c in self.t.cg_list(cg).to_vec() {
            if self.col > 1 {
                // Vertically align inline comments.
                self.pr(P::Ws(VTAB));
            }
            self.pr(P::Pos(c.slash));
            self.pr(P::Comment(c));
            self.printing_comment = true;
            self.pr(P::Ws(NEWLINE));
            if doc {
                self.pr(P::Ws(NOOVERRIDE));
            }
        }
    }

    // ------------------------------------------------------------------
    // Go's `printer`

    fn pr(&mut self, v: P) {
        let mut is_lit = false;
        let mut next_ws = 0;
        let data: String = match v {
            P::Tok(x) => {
                let s = x.as_str();
                let (before, after) = may_combine(self.last_tok, x);
                if before && !self.space_before {
                    self.allowed |= BLANK;
                }
                if after {
                    next_ws = BLANK;
                }
                self.last_tok = x;
                if x == T::Eof {
                    self.allowed = NEWLINE;
                    String::new()
                } else {
                    s.to_owned()
                }
            }
            P::Lit(id) => {
                let Node::BasicLit { kind, value, .. } = self.t.node(id) else {
                    return;
                };
                let kind = *kind;
                let data = lit_data(kind, self.t.text(*value), self.indent);
                is_lit = true;
                self.last_tok = kind;
                data
            }
            P::Ident(id) => {
                let Node::Ident { name, .. } = self.t.node(id) else {
                    return;
                };
                let mut data = self.t.text(*name).to_owned();
                if !is_valid_ident(&data) {
                    self.errs.push(format!("invalid identifier {data:?}"));
                    "*bad identifier*".clone_into(&mut data);
                }
                self.last_tok = T::Ident;
                data
            }
            P::Str(s) => {
                is_lit = true;
                self.last_tok = T::String;
                s
            }
            P::Cg(cg) => {
                let mut rel = self.t.pos(cg).rel();
                if self.t.cg_line(cg) {
                    rel = RelPos::Blank;
                }
                match rel {
                    RelPos::None | RelPos::Newline | RelPos::NewSection => {}
                    RelPos::Blank | RelPos::Elided => {
                        self.allowed |= BLANK;
                        self.allowed &= !(NEWLINE | NEWSECTION | FORMFEED | DECLCOMMA);
                    }
                    RelPos::NoSpace => {
                        self.allowed &= !(NEWLINE | NEWSECTION | FORMFEED | DECLCOMMA);
                    }
                }
                return;
            }
            P::Attr(id) => {
                let Node::Attribute { text, .. } = self.t.node(id) else {
                    return;
                };
                is_lit = true;
                self.last_tok = T::Attribute;
                self.t.text(*text).to_owned()
            }
            P::Comment(c) => {
                is_lit = true;
                self.last_tok = T::Comment;
                self.t.text(c.text).to_owned()
            }
            P::Ws(x) => {
                self.allowed |= x;
                return;
            }
            P::Pos(x) => {
                if x.rel() != RelPos::None && self.allowed & NOOVERRIDE == 0 {
                    let mut requested = self.allowed;
                    match x.rel() {
                        RelPos::NoSpace => requested &= !(NEWLINE | NEWSECTION | FORMFEED),
                        RelPos::Blank => {
                            requested |= BLANK;
                            requested &= !(NEWLINE | NEWSECTION | FORMFEED);
                        }
                        RelPos::Newline => requested |= NEWLINE,
                        RelPos::NewSection => requested |= NEWSECTION,
                        RelPos::None | RelPos::Elided => {}
                    }
                    if self.printing_comment {
                        requested |= NEWLINE;
                    }
                    self.write_whitespace(requested);
                    self.allowed = 0;
                }
                return;
            }
        };
        self.write_whitespace(self.allowed);
        self.allowed = 0;
        self.printing_comment = false;
        self.write_string(&data, is_lit);
        self.allowed = next_ws;
    }

    fn write_whitespace(&mut self, ws: u32) {
        if ws & COMMA != 0 && (ws & (NEWSECTION | NEWLINE | FORMFEED) != 0 || ws & TRAILCOMMA == 0)
        {
            self.write_byte(b',', 1);
        }
        if ws & INDENT != 0 {
            self.indent_stack.push(ws);
        }
        if ws & UNINDENT != 0 {
            self.mark_unindent_line();
        }
        if ws & NEWSECTION != 0 {
            self.maybe_indent_line(ws);
            self.write_byte(0x0C, 2);
            self.increment_line(2);
            self.space_before = true;
        } else if ws & FORMFEED != 0 {
            self.maybe_indent_line(ws);
            self.write_byte(0x0C, 1);
            self.increment_line(1);
            self.space_before = true;
        } else if ws & NEWLINE != 0 {
            self.maybe_indent_line(ws);
            self.write_byte(b'\n', 1);
            self.increment_line(1);
            self.space_before = true;
        } else if ws & DECLCOMMA != 0 {
            self.write_byte(b',', 1);
            self.write_byte(b' ', 1);
            self.space_before = true;
        } else if ws & NOBLANK != 0 {
        } else if ws & VTAB != 0 {
            self.write_byte(0x0B, 1);
            self.space_before = true;
        } else if ws & BLANK != 0 {
            self.write_byte(b' ', 1);
            self.space_before = true;
        }
    }

    fn increment_line(&mut self, n: i64) {
        if n != 0 {
            self.prev_lbrace_on_line = false;
        }
        self.lineout += n;
    }

    fn mark_unindent_line(&mut self) {
        if let Some(ws) = self.indent_stack.pop()
            && ws & INDENTED != 0
        {
            self.indent -= 1;
        }
    }

    fn maybe_indent_line(&mut self, ws: u32) {
        if ws & UNINDENT == 0
            && let Some(last) = self.indent_stack.last_mut()
        {
            if *last & INDENTED != 0 || *last & INDENT == 0 {
                return;
            }
            *last |= INDENTED;
            self.indent += 1;
        }
    }

    /// Go's `formatter.matchUnindent`.
    fn match_unindent(&mut self) {
        self.allowed |= UNINDENT;
    }

    fn write_string(&mut self, s: &str, is_lit: bool) {
        if !s.is_empty() {
            self.space_before = false;
        }
        if is_lit {
            self.output.push(tabwriter::ESCAPE);
        }
        self.output.extend_from_slice(s.as_bytes());
        if is_lit {
            self.output.push(tabwriter::ESCAPE);
        }
        match s.rfind('\n') {
            Some(li) => self.col = s.len() - li,
            None => self.col += s.len(),
        }
    }

    fn write_byte(&mut self, ch: u8, n: usize) {
        self.output.extend(std::iter::repeat_n(ch, n));
        if ch == b'\n' || ch == 0x0C {
            self.col = 1;
            let n = usize::try_from(self.indent).unwrap_or(0);
            self.output.extend(std::iter::repeat_n(b'\t', n));
            self.col += n;
            return;
        }
        self.col += n;
    }

    // ------------------------------------------------------------------
    // Go's `node.go`

    fn walk_decl_list(&mut self, list: &[NodeId]) {
        self.before(None);
        let mut d = 0;
        let mut ellipsis = None;
        for (i, &x) in list.iter().enumerate() {
            if i > 0 {
                self.print(&[P::Ws(DECLCOMMA)]);
                let nd = match self.t.node(x) {
                    Node::Field(_) => self.nest_depth(x),
                    _ => 0,
                };
                if self.current.s.parent_sep == NEWLINE && (d == 0 || nd != d) {
                    let ff = self.formfeed();
                    self.print(&[P::Ws(ff)]);
                }
                if self.has_doc_comments(x) {
                    match self.t.node(list[i - 1]) {
                        Node::Field(fd) => {
                            if is_definition(self.t, fd.label) {
                                self.print(&[P::Ws(NEWSECTION)]);
                            }
                        }
                        _ => self.print(&[P::Ws(NEWSECTION)]),
                    }
                }
            }
            if self.simplify && self.is_ellipsis(x) {
                ellipsis = Some(x);
                continue;
            }
            self.decl(Some(x));
            d = match self.t.node(x) {
                Node::Field(_) => self.nest_depth(x),
                _ => 0,
            };
            if let Some(&next) = list.get(i + 1)
                && let Node::Field(fd) = self.t.node(next)
            {
                match fd.value.map(|v| self.t.node(v)) {
                    Some(Node::Struct { lbrace, elts, .. })
                        if lbrace.is_valid() || elts.len() != 1 =>
                    {
                        let ff = self.formfeed();
                        self.print(&[P::Ws(ff)]);
                        continue;
                    }
                    Some(Node::List { .. }) => {
                        let ff = self.formfeed();
                        self.print(&[P::Ws(ff)]);
                        continue;
                    }
                    _ => {}
                }
            }
            let ps = self.current.s.parent_sep;
            self.print(&[P::Ws(ps)]);
        }
        if let Some(e) = ellipsis {
            // Keep the comments of the original ellipsis.
            let n = self.t.push(Node::Ellipsis {
                pos: Pos::NONE,
                ty: None,
            });
            let cgs = self.t.comments(e).to_vec();
            self.t.set_comments(n, cgs);
            self.decl(Some(n));
            let ps = self.current.s.parent_sep;
            self.print(&[P::Ws(ps)]);
        }
        self.after(None);
    }

    fn nest_depth(&self, f: NodeId) -> i32 {
        let mut d = 1;
        if let Node::Field(fd) = self.t.node(f)
            && let Some(v) = fd.value
            && let Node::Struct { elts, .. } = self.t.node(v)
        {
            if elts.len() == 1 {
                if let Node::Field(_) = self.t.node(elts[0]) {
                    d += self.nest_depth(elts[0]);
                }
            } else {
                d = 0;
            }
        }
        d
    }

    /// Go's `hasDocComments`.
    fn has_doc_comments(&self, d: NodeId) -> bool {
        if !self.t.comments(d).is_empty() {
            return true;
        }
        match self.t.node(d) {
            Node::Field(fd) => fd.label.is_some_and(|l| !self.t.comments(l).is_empty()),
            Node::Alias { ident, .. } | Node::Let { ident, .. } => {
                !self.t.comments(*ident).is_empty()
            }
            _ => false,
        }
    }

    /// Go's `isEllipsis`.
    fn is_ellipsis(&self, x: NodeId) -> bool {
        let t = &*self.t;
        match t.node(x) {
            Node::Ellipsis { .. } => true,
            Node::Field(fd) => {
                let (Some(v), Some(l)) = (fd.value, fd.label) else {
                    return false;
                };
                if !matches!(t.node(v), Node::Ident { name, .. } if t.text(*name) == "_") {
                    return false;
                }
                let Node::List { elts, .. } = t.node(l) else {
                    return false;
                };
                elts.len() == 1
                    && matches!(t.node(elts[0]), Node::Ident { name, .. }
                        if matches!(t.text(*name), "string" | "_"))
            }
            _ => false,
        }
    }

    fn walk_spec_list(&mut self, list: &[NodeId]) {
        self.before(None);
        for &x in list {
            self.before(Some(x));
            self.import_spec(x);
            self.after(Some(x));
        }
        self.after(None);
    }

    fn walk_clause_list(&mut self, list: &[NodeId], ws: u32) {
        self.before(None);
        for (i, &x) in list.iter().enumerate() {
            self.before(Some(x));
            if i > 0 {
                self.print(&[P::Ws(ws)]);
            }
            self.clause(x);
            self.after(Some(x));
        }
        self.after(None);
    }

    /// Go's `fallbackKeyword`.
    fn fallback_keyword(&self, clauses: &[NodeId]) -> T {
        if clauses.len() > 1 || matches!(self.t.node(clauses[0]), Node::For { .. }) {
            T::Otherwise
        } else {
            T::Else
        }
    }

    /// Go's `listOmitsCommas`.
    fn list_omits_commas(&self, list: &[NodeId], lbrack: Pos, rbrack: Pos) -> bool {
        if list.is_empty() || !lbrack.is_scanned() {
            return false;
        }
        if list[1..].iter().any(|&x| !self.t.pos(x).has_comma()) {
            return true;
        }
        if list.len() == 1 {
            return !rbrack.has_comma();
        }
        false
    }

    fn walk_list_elems(&mut self, list: &[NodeId], lbrack: Pos, rbrack: Pos) {
        self.before(None);
        let new_comma_style = self.list_omits_commas(list, lbrack, rbrack);
        for (i, &x) in list.iter().enumerate() {
            if i > 0 && new_comma_style {
                self.print(&[P::Ws(DECLCOMMA)]);
            }
            self.before(Some(x));
            // Comments after the element's start are printed after the comma.
            let mut after = Vec::new();
            let xp = self.t.pos(x);
            let split = xp.is_valid();
            if split {
                for &cg in self.t.comments(x) {
                    if compare(xp, self.t.pos(cg)) < 0 {
                        after.push(cg);
                    }
                }
                self.current.cg = Vec::new();
            }
            match self.t.node(x).clone() {
                Node::Comprehension {
                    clauses,
                    value,
                    fallback,
                } => self.comprehension(&clauses, value, fallback),
                Node::Ellipsis { pos, ty } => {
                    self.print(&[P::Pos(pos), P::Tok(T::Ellipsis)]);
                    if let Some(ty) = ty
                        && !self.is_top(ty)
                    {
                        let tp = self.t.pos(ty);
                        for &cg in self.t.comments(ty) {
                            if compare(tp, self.t.pos(cg)) < 0 {
                                after.push(cg);
                            }
                        }
                        self.expr_raw(ty, LOWEST_PREC, 1);
                    }
                }
                Node::Alias { ident, expr } => {
                    self.expr(ident);
                    self.print(&[P::Tok(T::Bind)]);
                    self.expr(expr);
                }
                _ => self.expr_raw(x, LOWEST_PREC, 1),
            }
            if !new_comma_style {
                self.print(&[P::Ws(COMMA), P::Ws(BLANK)]);
            }
            if split {
                self.current.cg = after;
            }
            self.after(Some(x));
        }
        self.after(None);
    }

    fn walk_call_args_list(&mut self, args: &[NodeId], labels: &[Option<NodeId>], depth: i32) {
        self.before(None);
        for (i, &x) in args.iter().enumerate() {
            self.before(Some(x));
            if let Some(&Some(l)) = labels.get(i) {
                self.label(l);
                self.print(&[P::Tok(T::Colon), P::Ws(BLANK)]);
            }
            self.expr_raw(x, LOWEST_PREC, depth);
            self.print(&[P::Ws(COMMA), P::Ws(BLANK)]);
            self.after(Some(x));
        }
        self.after(None);
    }

    /// Go's `funcParamDocComments`.
    fn func_param_doc_comments(&mut self, e: Option<NodeId>) {
        let Some(e) = e else { return };
        for cg in self.t.comments(e).to_vec() {
            if self.t.cg_doc(cg) {
                self.print_comment(cg);
            }
        }
    }

    fn postfix_alias(&mut self, a: Option<NodeId>) {
        let Some(a) = a else { return };
        let Node::PostfixAlias {
            tilde,
            label,
            field,
        } = self.t.node(a).clone()
        else {
            return;
        };
        self.print(&[P::Pos(tilde), P::Tok(T::Tilde), P::Ws(NOBLANK)]);
        self.print(&[P::Tok(T::LParen), P::Ws(NOBLANK)]);
        if let Some(l) = label {
            self.expr(l);
            self.print(&[P::Tok(T::Comma), P::Ws(NOBLANK)]);
        }
        self.expr(field);
        self.print(&[P::Tok(T::RParen), P::Ws(NOBLANK)]);
    }

    fn file(&mut self, file: NodeId) {
        self.before(Some(file));
        let decls = match self.t.node(file) {
            Node::File { decls } => decls.clone(),
            _ => Vec::new(),
        };
        self.walk_decl_list(&decls);
        self.after(Some(file));
        self.print(&[P::Tok(T::Eof)]);
    }

    /// Go's `formatter.inlineField`.
    fn inline_field(&self, n: NodeId) -> Option<NodeId> {
        let Node::Field(fd) = self.t.node(n) else {
            return None;
        };
        let label = fd.label?;
        let regular = !matches!(self.label_ident(label), Some(name)
            if name.starts_with('#') || name.starts_with('_'));
        if !(self.t.pos(label).is_valid() || self.simplify && regular) {
            return None;
        }
        let Some(Node::Struct { lbrace, elts, .. }) = fd.value.map(|v| self.t.node(v)) else {
            return None;
        };
        if elts.len() != 1
            || (lbrace.is_valid() && !self.simplify)
            || (lbrace.is_valid() && self.has_doc_comments(n))
            || !fd.attrs.is_empty()
        {
            return None;
        }
        let mem = elts[0];
        let Node::Field(m) = self.t.node(mem) else {
            return None;
        };
        if !m.attrs.is_empty() || self.has_doc_comments(mem) {
            return None;
        }
        Some(mem)
    }

    /// The identifier a label names, through an old-style alias.
    fn label_ident(&self, l: NodeId) -> Option<&str> {
        let l = match self.t.node(l) {
            Node::Alias { expr, .. } => *expr,
            _ => l,
        };
        match self.t.node(l) {
            Node::Ident { name, .. } => Some(self.t.text(*name)),
            _ => None,
        }
    }

    fn decl(&mut self, decl: Option<NodeId>) {
        let Some(decl) = decl else { return };
        if self.before(Some(decl)) {
            self.decl_body(decl);
        }
        self.after(Some(decl));
    }

    fn decl_body(&mut self, decl: NodeId) {
        match self.t.node(decl).clone() {
            Node::Field(fd) => {
                if let Some(l) = fd.label {
                    self.label(l);
                }
                self.postfix_alias(fd.alias);
                match fd.constraint {
                    crate::tree::Constraint::None => {}
                    crate::tree::Constraint::Optional => self.print(&[P::Tok(T::Option)]),
                    crate::tree::Constraint::Required => self.print(&[P::Tok(T::Not)]),
                }
                self.print(&[
                    P::Ws(NOBLANK),
                    P::Ws(NOOVERRIDE),
                    P::Pos(fd.token_pos),
                    P::Tok(T::Colon),
                ]);
                self.visit_comments(self.current.pos);

                if let Some(mem) = self.inline_field(decl) {
                    let newline = match self.t.node(mem) {
                        Node::Field(m) => m.label.is_some_and(|l| self.t.pos(l).is_newline()),
                        _ => false,
                    };
                    if !self.simplify && newline {
                        self.print(&[P::Ws(INDENT), P::Ws(FORMFEED)]);
                        self.decl(Some(mem));
                        self.indent -= 1;
                    } else {
                        self.print(&[P::Ws(BLANK), P::Ws(NOOVERRIDE)]);
                        self.decl(Some(mem));
                    }
                    return;
                }

                let next_ff = fd.value.is_some_and(|v| self.next_needs_formfeed(v));
                let tab = if next_ff || self.prev_lbrace_on_line {
                    BLANK
                } else {
                    VTAB
                };
                self.print(&[P::Ws(tab)]);

                if let Some(v) = fd.value {
                    if matches!(self.t.node(v), Node::List { .. } | Node::Struct { .. }) {
                        self.expr(v);
                    } else {
                        self.print(&[P::Ws(INDENT)]);
                        self.expr(v);
                        self.mark_unindent_line();
                    }
                } else {
                    self.current.pos = self.current.pos.wrapping_add(1);
                    self.visit_comments(self.current.pos);
                }

                let mut space = tab;
                for &a in &fd.attrs {
                    if self.before(Some(a)) {
                        let ap = self.t.pos(a);
                        self.print(&[P::Ws(space), P::Pos(ap), P::Attr(a)]);
                    }
                    self.after(Some(a));
                    space = BLANK;
                }

                if next_ff {
                    self.print(&[P::Ws(FORMFEED)]);
                }
            }
            Node::BadDecl { from, .. } => {
                self.print(&[P::Pos(from), P::Str("*bad decl*".into()), P::Ws(DECLCOMMA)]);
            }
            Node::Package { pos, name } => {
                self.print(&[P::Pos(pos), P::Str("package".into())]);
                self.print(&[
                    P::Ws(BLANK),
                    P::Ident(name),
                    P::Ws(NEWSECTION),
                    P::Ws(NOOVERRIDE),
                ]);
            }
            Node::ImportDecl {
                import,
                lparen,
                specs,
                rparen,
            } => {
                self.print(&[P::Pos(import), P::Str("import".into())]);
                if specs.is_empty() {
                    self.print(&[
                        P::Ws(BLANK),
                        P::Pos(lparen),
                        P::Tok(T::LParen),
                        P::Pos(rparen),
                        P::Tok(T::RParen),
                        P::Ws(NEWLINE),
                    ]);
                } else {
                    let single = specs.len() == 1
                        && self
                            .t
                            .comments(specs[0])
                            .iter()
                            .all(|&cg| self.t.cg_position(cg) > 1);
                    if single && !lparen.is_valid() {
                        self.print(&[P::Ws(BLANK)]);
                        self.walk_spec_list(&specs);
                    } else {
                        self.print(&[
                            P::Ws(BLANK),
                            P::Pos(lparen),
                            P::Tok(T::LParen),
                            P::Ws(NEWLINE),
                            P::Ws(INDENT),
                        ]);
                        self.walk_spec_list(&specs);
                        self.print(&[
                            P::Ws(UNINDENT),
                            P::Ws(NEWLINE),
                            P::Pos(rparen),
                            P::Tok(T::RParen),
                            P::Ws(NEWLINE),
                        ]);
                    }
                    self.print(&[P::Ws(NEWSECTION), P::Ws(NOOVERRIDE)]);
                }
            }
            Node::Let { pos, ident, expr } => {
                if self.starts_line(decl) {
                    self.print(&[P::Ws(FORMFEED)]);
                }
                self.print(&[P::Pos(pos), P::Tok(T::Let), P::Ws(BLANK), P::Ws(NOOVERRIDE)]);
                self.expr(ident);
                self.print(&[
                    P::Ws(BLANK),
                    P::Ws(NOOVERRIDE),
                    P::Tok(T::Bind),
                    P::Ws(BLANK),
                ]);
                self.expr(expr);
                self.print(&[P::Ws(DECLCOMMA)]);
            }
            Node::Embed { expr } => {
                if self.starts_line(decl) {
                    self.print(&[P::Ws(FORMFEED)]);
                }
                self.expr(expr);
                self.print(&[P::Ws(NEWLINE)]);
            }
            Node::Attribute { pos, .. } => self.print(&[P::Pos(pos), P::Attr(decl)]),
            Node::CommentGroup { .. } => {
                self.print_comment(decl);
                self.print(&[P::Ws(NEWSECTION)]);
            }
            _ => self.embedding(decl),
        }
    }

    /// `!n.Pos().HasRelPos() || n.Pos().RelPos() >= token.Newline`.
    fn starts_line(&self, n: NodeId) -> bool {
        let r = self.t.pos(n).rel();
        r == RelPos::None || r >= RelPos::Newline
    }

    fn comprehension(&mut self, clauses: &[NodeId], value: NodeId, fallback: Option<NodeId>) {
        self.walk_clause_list(clauses, BLANK);
        self.print(&[P::Ws(BLANK), P::Ws(NOOVERRIDE)]);
        self.expr(value);
        if let Some(fb) = fallback
            && let Node::Fallback { pos, body } = *self.t.node(fb)
        {
            let kw = self.fallback_keyword(clauses);
            self.print(&[P::Ws(BLANK), P::Pos(pos), P::Tok(kw), P::Ws(BLANK)]);
            self.expr(body);
        }
    }

    fn embedding(&mut self, decl: NodeId) {
        match self.t.node(decl).clone() {
            Node::Comprehension {
                clauses,
                value,
                fallback,
            } => {
                if self.starts_line(decl) {
                    self.print(&[P::Ws(FORMFEED)]);
                }
                self.comprehension(&clauses, value, fallback);
            }
            Node::Ellipsis { pos, ty } => self.ellipsis(pos, ty),
            Node::Alias { ident, expr } => {
                if self.starts_line(decl) {
                    self.print(&[P::Ws(FORMFEED)]);
                }
                self.expr(ident);
                self.print(&[P::Ws(BLANK), P::Tok(T::Bind), P::Ws(BLANK)]);
                self.expr(expr);
                self.print(&[P::Ws(DECLCOMMA)]);
            }
            _ => self.expr_raw(decl, LOWEST_PREC, 1),
        }
    }

    /// Go's `formatter.nextNeedsFormfeed`.
    fn next_needs_formfeed(&self, n: NodeId) -> bool {
        let t = &*self.t;
        match t.node(n) {
            Node::Struct { .. } | Node::List { .. } => true,
            Node::BasicLit { value, .. } => t.text(*value).contains('\n'),
            Node::Paren { x, .. }
            | Node::Unary { x, .. }
            | Node::Postfix { x, .. }
            | Node::Index { x, .. }
            | Node::Selector { x, .. } => self.next_needs_formfeed(*x),
            Node::Binary { x, y, .. } => {
                self.next_needs_formfeed(*x) || self.next_needs_formfeed(*y)
            }
            Node::Call { args, .. } => args.iter().any(|&a| self.next_needs_formfeed(a)),
            Node::Func {
                params, ret, body, ..
            } => {
                for &p in params {
                    let Node::FuncParam(fp) = t.node(p) else {
                        continue;
                    };
                    if !t.comments(p).is_empty()
                        || fp.label.is_some_and(|l| !t.comments(l).is_empty())
                    {
                        return true;
                    }
                    if let Some(v) = fp.value
                        && (!t.comments(v).is_empty() || self.next_needs_formfeed(v))
                    {
                        return true;
                    }
                    if let Some(d) = fp.default
                        && (!t.comments(d).is_empty() || self.next_needs_formfeed(d))
                    {
                        return true;
                    }
                }
                ret.is_some_and(|r| self.next_needs_formfeed(r))
                    || body.is_some_and(|b| self.next_needs_formfeed(b))
            }
            _ => false,
        }
    }

    fn import_spec(&mut self, x: NodeId) {
        let Node::ImportSpec { name, path } = *self.t.node(x) else {
            return;
        };
        if let Some(n) = name {
            self.label(n);
            self.print(&[P::Ws(BLANK)]);
        } else {
            self.current.pos = self.current.pos.wrapping_add(1);
            self.visit_comments(self.current.pos);
        }
        self.expr(path);
        self.print(&[P::Ws(NEWLINE)]);
    }

    fn label(&mut self, l: NodeId) {
        self.before(Some(l));
        match self.t.node(l).clone() {
            Node::Alias { .. }
            | Node::List { .. }
            | Node::Paren { .. }
            | Node::Interpolation { .. } => self.expr(l),
            Node::Ident { pos, name } => {
                // Quote an identifier with invalid characters (an AST not from the parser).
                let mut name = self.t.text(name).to_owned();
                if !is_valid_ident(&name) {
                    name = quote_label(&name);
                }
                self.print(&[P::Pos(pos), P::Str(name)]);
            }
            Node::BasicLit { pos, value, .. } => {
                let mut s = self.t.text(value).to_owned();
                // Any CUE string is allowed in the AST; print it as the spec says.
                if (s.starts_with("\"\"\"") || s.starts_with('#'))
                    && let Ok(u) = cuecue_syntax::literal::unquote(&s)
                    && let Ok(u) = u.into_string()
                {
                    s = quote_label(&u);
                }
                self.print(&[P::Pos(pos), P::Str(s)]);
            }
            _ => self.expr(l),
        }
        self.after(Some(l));
    }

    fn ellipsis(&mut self, pos: Pos, ty: Option<NodeId>) {
        self.print(&[P::Pos(pos), P::Tok(T::Ellipsis)]);
        if let Some(ty) = ty
            && !self.is_top(ty)
        {
            self.expr(ty);
        }
    }

    fn is_top(&self, e: NodeId) -> bool {
        matches!(self.t.node(e), Node::Ident { name, .. } if self.t.text(*name) == "_")
    }

    fn expr(&mut self, x: NodeId) {
        self.expr1(x, LOWEST_PREC, 1);
    }

    fn expr0(&mut self, x: NodeId, depth: i32) {
        self.expr1(x, LOWEST_PREC, depth);
    }

    fn expr1(&mut self, x: NodeId, prec1: i32, depth: i32) {
        if self.before(Some(x)) {
            crate::grow(|| self.expr_raw(x, prec1, depth));
        }
        self.after(Some(x));
    }

    fn expr_raw(&mut self, expr: NodeId, prec1: i32, depth: i32) {
        match self.t.node(expr).clone() {
            Node::BadExpr { from, .. } => self.print(&[P::Pos(from), P::Str("_|_".into())]),
            Node::Bottom { pos } => self.print(&[P::Pos(pos), P::Tok(T::Bottom)]),
            Node::Alias { ident, expr } => {
                // Aliases in expression positions are printed in short form.
                self.label(ident);
                self.print(&[P::Tok(T::Bind)]);
                self.expr(expr);
            }
            Node::Ident { pos, .. } => self.print(&[P::Pos(pos), P::Ident(expr)]),
            Node::Binary { .. } => {
                let depth = depth.max(1);
                let c = self.cutoff(expr, depth);
                self.binary_expr(expr, prec1, c, depth);
            }
            Node::Unary { pos, op, x } => {
                if UNARY_PREC < prec1 {
                    self.print(&[P::Tok(T::LParen), P::Ws(NOOVERRIDE)]);
                    self.expr(expr);
                    self.print(&[P::Tok(T::RParen)]);
                } else {
                    self.print(&[P::Pos(pos), P::Tok(op), P::Ws(NOOVERRIDE)]);
                    self.expr1(x, UNARY_PREC, depth);
                }
            }
            Node::Postfix { x, op, .. } => {
                self.expr1(x, HIGHEST_PREC, depth);
                self.print(&[P::Tok(op)]);
            }
            Node::BasicLit { pos, .. } => self.print(&[P::Pos(pos), P::Lit(expr)]),
            Node::Interpolation { elts } => {
                self.before(None);
                let force = self.interpolation_normalize(&elts);
                for (i, &el) in elts.iter().enumerate() {
                    if force.get(i).copied().unwrap_or(false) {
                        self.print(&[P::Ws(NEWLINE), P::Ws(NOOVERRIDE)]);
                    }
                    self.expr0(el, depth + 1);
                }
                self.after(None);
            }
            Node::Func {
                func,
                lparen,
                params,
                ellipsis,
                rparen,
                ret,
                body,
            } => {
                let parens = prec1 > LOWEST_PREC && (ret.is_some() || body.is_some());
                if parens {
                    self.print(&[P::Tok(T::LParen), P::Ws(NOOVERRIDE)]);
                }
                self.print(&[P::Pos(func), P::Tok(T::Func)]);
                self.print(&[P::Pos(lparen), P::Tok(T::LParen)]);
                self.before(None);
                for &p in &params {
                    let Node::FuncParam(fp) = self.t.node(p).clone() else {
                        continue;
                    };
                    self.before(Some(p));
                    self.func_param_doc_comments(fp.value);
                    self.func_param_doc_comments(fp.default);
                    if let Some(l) = fp.label {
                        self.label(l);
                        self.postfix_alias(fp.alias);
                        match fp.constraint {
                            crate::tree::Constraint::None => {}
                            crate::tree::Constraint::Optional => self.print(&[P::Tok(T::Option)]),
                            crate::tree::Constraint::Required => self.print(&[P::Tok(T::Not)]),
                        }
                        self.print(&[
                            P::Ws(NOBLANK),
                            P::Ws(NOOVERRIDE),
                            P::Pos(fp.token_pos),
                            P::Tok(T::Colon),
                            P::Ws(BLANK),
                        ]);
                        self.visit_comments(self.current.pos);
                    }
                    if let Some(v) = fp.value {
                        self.expr_raw(v, LOWEST_PREC, depth);
                    }
                    if let Some(d) = fp.default {
                        self.print(&[
                            P::Ws(BLANK),
                            P::Ws(NOOVERRIDE),
                            P::Pos(fp.equal),
                            P::Tok(T::Bind),
                            P::Ws(BLANK),
                        ]);
                        self.expr_raw(d, LOWEST_PREC, depth);
                    }
                    for &a in &fp.attrs {
                        if self.before(Some(a)) {
                            let ap = self.t.pos(a);
                            self.print(&[P::Ws(BLANK), P::Pos(ap), P::Attr(a)]);
                        }
                        self.after(Some(a));
                    }
                    self.print(&[P::Ws(COMMA), P::Ws(BLANK)]);
                    self.after(Some(p));
                }
                if ellipsis.is_valid() {
                    self.print(&[P::Pos(ellipsis), P::Tok(T::Ellipsis)]);
                    self.print(&[P::Ws(COMMA), P::Ws(BLANK)]);
                }
                self.after(None);
                self.print(&[
                    P::Ws(TRAILCOMMA),
                    P::Ws(NOBLANK),
                    P::Pos(rparen),
                    P::Tok(T::RParen),
                ]);
                if let Some(r) = ret {
                    self.print(&[P::Ws(BLANK), P::Tok(T::RArrow), P::Ws(BLANK)]);
                    self.expr(r);
                }
                if let Some(b) = body {
                    self.print(&[P::Tok(T::Colon), P::Ws(BLANK)]);
                    self.expr(b);
                }
                if parens {
                    self.print(&[P::Tok(T::RParen)]);
                }
            }
            Node::Paren { lparen, x, rparen } => {
                if matches!(self.t.node(x), Node::Paren { .. }) {
                    // Don't parenthesize an already parenthesized expression.
                    self.expr0(x, depth);
                } else {
                    self.print(&[P::Pos(lparen), P::Tok(T::LParen)]);
                    self.expr0(x, reduce_depth(depth));
                    self.print(&[P::Pos(rparen), P::Tok(T::RParen)]);
                }
            }
            Node::Selector { .. } => {
                self.selector_expr(expr, depth);
            }
            Node::Index {
                x,
                lbrack,
                index,
                rbrack,
            } => {
                self.expr1(x, HIGHEST_PREC, 1);
                self.print(&[P::Pos(lbrack), P::Tok(T::LBrack)]);
                self.expr0(index, depth + 1);
                self.print(&[P::Pos(rbrack), P::Tok(T::RBrack)]);
            }
            Node::Slice {
                x,
                lbrack,
                low,
                high,
                rbrack,
            } => {
                self.expr1(x, HIGHEST_PREC, 1);
                self.print(&[P::Pos(lbrack), P::Tok(T::LBrack)]);
                let indices = [low, high];
                for (i, &y) in indices.iter().enumerate() {
                    if i > 0 {
                        // Blanks around ":" if both sides exist and either is binary.
                        let x = indices[i - 1];
                        let bin = |n: NodeId| matches!(self.t.node(n), Node::Binary { .. });
                        if depth <= 1
                            && let (Some(x), Some(y)) = (x, y)
                            && (bin(x) || bin(y))
                        {
                            self.print(&[P::Ws(BLANK), P::Tok(T::Colon), P::Ws(BLANK)]);
                        } else {
                            self.print(&[P::Tok(T::Colon)]);
                        }
                    }
                    if let Some(y) = y {
                        self.expr0(y, depth + 1);
                    }
                }
                self.print(&[P::Pos(rbrack), P::Tok(T::RBrack)]);
            }
            Node::Call {
                fun,
                lparen,
                args,
                labels,
                ellipsis,
                rparen,
            } => {
                let depth = if args.len() > 1 { depth + 1 } else { depth };
                let was_indented = if matches!(self.t.node(fun), Node::Selector { .. }) {
                    self.selector_expr(fun, depth)
                } else {
                    self.expr1(fun, HIGHEST_PREC, depth);
                    false
                };
                self.print(&[P::Pos(lparen), P::Tok(T::LParen)]);
                self.walk_call_args_list(&args, &labels, depth);
                if ellipsis.is_valid() {
                    if !args.is_empty() {
                        self.print(&[P::Tok(T::Comma), P::Ws(BLANK)]);
                    }
                    self.print(&[P::Pos(ellipsis), P::Tok(T::Ellipsis)]);
                }
                self.print(&[
                    P::Ws(TRAILCOMMA),
                    P::Ws(NOBLANK),
                    P::Pos(rparen),
                    P::Tok(T::RParen),
                ]);
                if was_indented {
                    self.print(&[P::Ws(UNINDENT)]);
                }
            }
            Node::Struct {
                hash,
                lbrace,
                elts,
                rbrace,
            } => {
                let mut ws = NOBLANK;
                let mut ff = self.formfeed();
                if elts.is_empty() {
                    // Collapse the braces of an empty body.
                    let mut alt = BLANK | NOOVERRIDE;
                    if self
                        .t
                        .comments(expr)
                        .iter()
                        .any(|&c| self.t.cg_position(c) == 1)
                    {
                        alt = ff;
                    }
                    ff = alt;
                } else if rbrace.rel() == RelPos::None || self.t.pos(elts[0]).rel() == RelPos::None
                {
                    ws |= NEWLINE | NOOVERRIDE;
                }
                if hash.is_valid() {
                    self.print(&[P::Pos(hash), P::Str("#".into()), P::Ws(NOBLANK)]);
                }
                self.print(&[P::Pos(lbrace), P::Tok(T::LBrace)]);
                let l = self.lineout;
                self.print(&[P::Ws(ws), P::Ws(ff), P::Ws(INDENT)]);
                self.prev_lbrace_on_line = l == self.lineout;

                self.walk_decl_list(&elts);
                self.match_unindent();

                let mut ws = NOBLANK;
                if self.lineout != l {
                    ws |= NEWLINE;
                    if self.last_tok != T::RBrace && self.last_tok != T::RBrack {
                        ws |= NOOVERRIDE;
                    }
                }
                self.print(&[P::Ws(ws), P::Pos(rbrace), P::Tok(T::RBrace)]);
            }
            Node::List {
                hash,
                lbrack,
                elts,
                rbrack,
            } => {
                let mut ws = NOBLANK | INDENT;
                if elts.is_empty() {
                    // Collapse the brackets of an empty body.
                    let mut collapse = BLANK | NOOVERRIDE;
                    if self
                        .t
                        .comments(expr)
                        .iter()
                        .any(|&c| self.t.cg_position(c) == 1)
                    {
                        collapse = ws;
                    }
                    ws |= collapse;
                }
                if hash.is_valid() {
                    self.print(&[P::Pos(hash), P::Str("#".into()), P::Ws(NOBLANK)]);
                }
                self.print(&[P::Pos(lbrack), P::Tok(T::LBrack), P::Ws(ws)]);
                self.walk_list_elems(&elts, lbrack, rbrack);
                self.print(&[P::Ws(TRAILCOMMA), P::Ws(NOBLANK)]);
                self.visit_comments(self.current.pos);
                self.match_unindent();
                self.print(&[P::Ws(NOBLANK), P::Pos(rbrack), P::Tok(T::RBrack)]);
            }
            Node::Ellipsis { pos, ty } => self.ellipsis(pos, ty),
            Node::Comprehension {
                clauses,
                value,
                fallback,
            } => self.comprehension(&clauses, value, fallback),
            _ => {}
        }
    }

    /// Go's `interpolationNormalize`.
    fn interpolation_normalize(&mut self, elts: &[NodeId]) -> Vec<bool> {
        let lit = |t: &Tree<'_>, n: Option<&NodeId>| match n.map(|&n| t.node(n)) {
            Some(Node::BasicLit { value, .. }) => t.text(*value).to_owned(),
            _ => String::new(),
        };
        let first = lit(self.t, elts.first());
        let last = lit(self.t, elts.last());
        let multi = quote_info(&first, &last).is_some_and(|(m, _)| m);
        if !multi {
            // Collapse the newlines of every element but the first.
            for &e in elts.iter().skip(1) {
                let mut ns = Vec::new();
                self.t.walk(
                    e,
                    &mut |_, n| {
                        ns.push(n);
                        true
                    },
                    &mut |_, _| {},
                );
                for n in ns {
                    if self.t.pos(n).rel() >= RelPos::Newline {
                        self.t.set_rel(n, RelPos::None);
                    }
                }
            }
            return Vec::new();
        }
        let mut force = Vec::new();
        let mut i = 1;
        while i + 1 < elts.len() {
            let (prev, x, next) = (elts[i - 1], elts[i], elts[i + 1]);
            let (xp, pe, np, xe) = (self.t.pos(x), self.end(prev), self.t.pos(next), self.end(x));
            if xp.is_valid() && pe.is_valid() && np.is_valid() && xe.is_valid() {
                let leading = self.line_for(xp) > self.line_for(pe);
                let trailing = self.line_for(np) > self.line_for(xe);
                if leading != trailing {
                    if force.is_empty() {
                        force = vec![false; elts.len()];
                    }
                    if leading {
                        force[i + 1] = true;
                    } else {
                        force[i] = true;
                    }
                }
            }
            i += 2;
        }
        force
    }

    fn clause(&mut self, c: NodeId) {
        match self.t.node(c).clone() {
            Node::For {
                pos,
                key,
                value,
                source,
            } => {
                self.print(&[P::Pos(pos), P::Str("for".into()), P::Ws(BLANK)]);
                self.print(&[P::Ws(INDENT)]);
                if let Some(k) = key {
                    self.label(k);
                    self.print(&[P::Tok(T::Comma), P::Ws(BLANK)]);
                } else {
                    self.current.pos = self.current.pos.wrapping_add(1);
                    self.visit_comments(self.current.pos);
                }
                self.label(value);
                self.print(&[P::Ws(BLANK), P::Str("in".into()), P::Ws(BLANK)]);
                self.expr(source);
                self.mark_unindent_line();
            }
            Node::If { pos, cond } => {
                self.print(&[P::Pos(pos), P::Str("if".into()), P::Ws(BLANK)]);
                self.print(&[P::Ws(INDENT)]);
                self.expr(cond);
                self.mark_unindent_line();
            }
            Node::Let { pos, ident, expr } => {
                self.print(&[P::Pos(pos), P::Tok(T::Let), P::Ws(BLANK), P::Ws(NOOVERRIDE)]);
                self.print(&[P::Ws(INDENT)]);
                self.expr(ident);
                self.print(&[
                    P::Ws(BLANK),
                    P::Ws(NOOVERRIDE),
                    P::Tok(T::Bind),
                    P::Ws(BLANK),
                ]);
                self.expr(expr);
                self.mark_unindent_line();
            }
            Node::Try { pos, ident, expr } => {
                self.print(&[P::Pos(pos), P::Tok(T::Try)]);
                if let (Some(i), Some(e)) = (ident, expr) {
                    self.print(&[P::Ws(BLANK), P::Ws(NOOVERRIDE), P::Ws(INDENT)]);
                    self.expr(i);
                    self.print(&[
                        P::Ws(BLANK),
                        P::Ws(NOOVERRIDE),
                        P::Tok(T::Bind),
                        P::Ws(BLANK),
                    ]);
                    self.expr(e);
                    self.mark_unindent_line();
                }
            }
            _ => {}
        }
    }

    fn cutoff(&self, e: NodeId, depth: i32) -> i32 {
        let (has6, has7, has8, max_problem) = self.walk_binary(e);
        if max_problem > 0 {
            return max_problem + 1;
        }
        if (has6 || has7) && has8 {
            if depth == 1 {
                return 8;
            }
            if has7 {
                return 7;
            }
            return 6;
        }
        if has6 && has7 {
            if depth == 1 {
                return 7;
            }
            return 6;
        }
        if depth == 1 {
            return 8;
        }
        6
    }

    /// Go's `walkBinary`.
    fn walk_binary(&self, e: NodeId) -> (bool, bool, bool, i32) {
        let Node::Binary { x, op, y, .. } = *self.t.node(e) else {
            return (false, false, false, 0);
        };
        let prec = i32::from(op.precedence());
        let (mut has6, mut has7, mut has8) = (prec == 6, prec == 7, prec == 8);
        let mut max_problem = 0;
        if let Node::Binary { op: lop, .. } = *self.t.node(x)
            && i32::from(lop.precedence()) >= prec
        {
            let (h6, h7, h8, mp) = self.walk_binary(x);
            has6 |= h6;
            has7 |= h7;
            has8 |= h8;
            max_problem = max_problem.max(mp);
        }
        match *self.t.node(y) {
            Node::Binary { op: rop, .. } => {
                if i32::from(rop.precedence()) > prec {
                    let (h6, h7, h8, mp) = self.walk_binary(y);
                    has6 |= h6;
                    has7 |= h7;
                    has8 |= h8;
                    max_problem = max_problem.max(mp);
                }
            }
            Node::Unary { op: rop, .. } => match (op.as_str(), rop.as_str()) {
                ("/", "*") => max_problem = 8,
                ("+", "+") | ("-", "-") => max_problem = max_problem.max(6),
                _ => {}
            },
            _ => {}
        }
        (has6, has7, has8, max_problem)
    }

    fn binary_expr(&mut self, x: NodeId, prec1: i32, cutoff: i32, depth: i32) {
        let Node::Binary { x: l, pos, op, y } = *self.t.node(x) else {
            return;
        };
        let prec = i32::from(op.precedence());
        if prec < prec1 {
            // Parenthesis needed: only for trees not from the parser.
            self.print(&[P::Tok(T::LParen), P::Ws(NOOVERRIDE)]);
            self.expr0(x, reduce_depth(depth));
            self.print(&[P::Tok(T::RParen)]);
            return;
        }
        let mut print_blank = prec < cutoff;
        let dp = match *self.t.node(l) {
            Node::Binary { op: lop, .. } if i32::from(lop.precedence()) == prec => 0,
            _ => 1,
        };
        self.expr1(l, prec, depth + dp);
        self.print(&[P::Ws(NOOVERRIDE)]);
        if print_blank {
            self.print(&[P::Ws(BLANK)]);
        }
        self.print(&[P::Pos(pos), P::Tok(op)]);
        if self.t.pos(y).is_newline() {
            // At least one line break, respecting an extra empty line in the source.
            self.print(&[P::Ws(FORMFEED)]);
            print_blank = false;
        } else {
            self.print(&[P::Ws(NOOVERRIDE)]);
        }
        if print_blank {
            self.print(&[P::Ws(BLANK)]);
        }
        self.expr1(y, prec + 1, depth + 1);
    }

    /// Go's `selectorExpr`: whether the selector is on a line of its own.
    fn selector_expr(&mut self, x: NodeId, depth: i32) -> bool {
        let Node::Selector { x: recv, sel } = *self.t.node(x) else {
            return false;
        };
        self.expr1(recv, HIGHEST_PREC, depth);
        self.print(&[P::Tok(T::Period)]);
        if self.t.pos(sel).is_newline() {
            self.print(&[P::Ws(INDENT), P::Ws(FORMFEED)]);
            self.expr(sel);
            self.print(&[P::Ws(UNINDENT)]);
            return true;
        }
        self.print(&[P::Ws(NOBLANK)]);
        self.expr(sel);
        false
    }
}

fn reduce_depth(depth: i32) -> i32 {
    (depth - 1).max(1)
}

/// Go's `Pos.Compare` for positions of one file.
fn compare(p: Pos, q: Pos) -> i32 {
    if p == q {
        return 0;
    }
    if !p.is_valid() {
        return 1;
    }
    if !q.is_valid() {
        return -1;
    }
    match p.offset().unwrap_or(0).cmp(&q.offset().unwrap_or(0)) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// Go's `mayCombine`: whether a blank must go before and after `next`.
fn may_combine(prev: T, next: T) -> (bool, bool) {
    let s = next.as_str();
    let c = s.as_bytes()[0];
    // Go's `'a' <= s[0] && s[0] < 'z'`: `z` is excluded.
    #[allow(clippy::almost_complete_range)]
    if (b'a'..b'z').contains(&c) {
        if prev == T::Illegal {
            // The first token needs no blank before it.
            return (false, true);
        }
        return (true, true);
    }
    let before = match prev {
        T::Int => next == T::Period,
        T::Add => c == b'+',
        T::Sub => c == b'-',
        T::Quo => c == b'*',
        _ => false,
    };
    (before, false)
}

/// The text of a basic literal as `printer.Print` writes it.
fn lit_data(kind: T, value: &str, indent: i32) -> String {
    let mut data = value.to_owned();
    match kind {
        T::String => {
            // Go's `literal.IndentTabs(data, p.indent+1)`.
            if indent < 6 {
                data = indent_tabs(&data, usize::try_from(indent + 1).unwrap_or(0));
            }
        }
        T::Int => {
            let b = data.as_bytes();
            if b.len() > 1 && b[0] == b'0' && b[1].is_ascii_digit() {
                data = format!("0o{}", &data[1..]);
            }
            // Pad a trailing dot before a multiplier.
            if let Some(p) = data.find('.')
                && data.as_bytes().get(p + 1).is_some_and(|&c| c > b'9')
            {
                data = format!("{}0{}", &data[..=p], &data[p + 1..]);
            }
            // Lowercase E, unless last: E may come to mean Exa.
            if let Some(p) = data.find('E')
                && p < data.len() - 1
            {
                data = data.to_lowercase();
            }
        }
        T::Float => {
            if let Some(p) = data.find('.') {
                if p == 0 {
                    data = format!("0{data}");
                } else if p == data.len() - 1 {
                    data.push('0');
                } else if data.as_bytes()[p + 1] > b'9' {
                    data = format!("{}0{}", &data[..=p], &data[p + 1..]);
                }
            }
            if data.contains('E') {
                data = data.to_lowercase();
            }
        }
        _ => {}
    }
    data
}

/// Go's `literal.IndentTabs`: a multi-line string re-indented to `n` tabs.
fn indent_tabs(s: &str, n: usize) -> String {
    let indent = "\t".repeat(n);
    // Go's `ParseQuotes(s, s)` fails for a fragment of an interpolation: `s` must open with
    // a quote and a newline and end with the same quote.
    let hashes = s.bytes().take_while(|&b| b == b'#').count();
    let quote = s.get(..hashes + 3).unwrap_or_default();
    let open = s[hashes..].starts_with("\"\"\"\n")
        || s[hashes..].starts_with("'''\n")
        || s[hashes..].starts_with("\"\"\"\r\n")
        || s[hashes..].starts_with("'''\r\n");
    let closed = s.ends_with(&quote.chars().rev().collect::<String>());
    if !open || !closed {
        return s.to_owned();
    }
    let Some((true, ws)) = quote_info(s, s) else {
        return s.to_owned();
    };
    if ws == indent {
        return s.to_owned();
    }
    s.replace(&format!("\n{ws}"), &format!("\n{indent}"))
}

#[cfg(test)]
mod tests {
    use crate::{FormatOptions, format_source};

    /// `CUE_EXPERIMENT=formatv2=0 cue fmt`: no alignment next to a list, aligned columns
    /// otherwise, padded floats and multi-line strings re-indented with tabs.
    #[test]
    fn formats_as_go_pre_v2() {
        let src = "a: 1\nbbbb: [1, 2, 3]\nc: 1\ndd: 2 // x\ne: {\n  f: 1.\n  g: \"\"\"\n      s\n      \"\"\"\n}\n";
        let opts = FormatOptions {
            legacy: true,
            ..FormatOptions::default()
        };
        assert_eq!(
            format_source(src, &opts).ok().as_deref(),
            Some(
                "a: 1\nbbbb: [1, 2, 3]\nc:  1\ndd: 2 // x\ne: {\n\tf: 1.0\n\tg: \"\"\"\n\t\ts\n\t\t\"\"\"\n}\n"
            )
        );
    }
}
