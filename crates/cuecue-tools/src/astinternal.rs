//! Go's `internal/astinternal` debug printer (`AppendDebug`): a Go-like rendering of a syntax
//! tree, field by field in the order of Go's `cue/ast` structs, as `cue exp ast print` shows it.
//!
//! The [`Tree`] keeps the positions the formatter needs; the few other token positions of Go's
//! nodes (a selector's `.`, an alias's `=`, ...) are found in the source after the node they
//! follow, where Go's parser read them.

use std::collections::HashMap;
use std::fmt::Write as _;

use cuecue_encoding::json::go_quote;
use cuecue_format::{Comment, Constraint, Node, NodeId, Pos, RelPos, Tree};
use cuecue_syntax::lexer::TokenKind;

use crate::astutil::{self, Refs, end_pos};

/// Go's `astinternal.DebugConfig`, with the options `cue exp ast print` sets.
#[derive(Clone, Copy, Debug)]
pub struct DebugConfig<'a> {
    /// Omit empty strings, empty structs and lists, nil pointers, invalid positions and
    /// missing tokens.
    pub omit_empty: bool,
    /// Show which node an identifier refers to.
    pub include_node_refs: bool,
    /// Show the start and end position of every node.
    pub all_positions: bool,
    /// The file name to show for the tree's source, in positions and `File.Filename`.
    pub filename: &'a str,
}

/// Go's `AppendDebug`: the debug rendering of `root`, ending in a newline.
pub fn append_debug(t: &Tree<'_>, refs: &Refs, root: NodeId, cfg: &DebugConfig<'_>) -> String {
    let mut d = Printer {
        nodes: Nodes::new(t, refs, cfg.filename),
        cfg,
        buf: String::new(),
        level: 0,
        node_refs: HashMap::new(),
        ref_id: 0,
    };
    if cfg.include_node_refs {
        d.add_node_refs(root);
    }
    if d.value(&Val::Node(Some(root)), false) {
        d.newline();
    }
    d.buf
}

/// A field value of a Go node.
#[derive(Debug)]
pub enum Val {
    Pos(Pos),
    /// `None` is `token.ILLEGAL`, Go's "no token".
    Tok(Option<&'static str>),
    Str(String),
    Bool(bool),
    Int(i8),
    /// A pointer or interface field.
    Node(Option<NodeId>),
    /// A slice of nodes: its Go type, whether elements are pointers of the element type
    /// (so their type is implied), and the elements.
    Nodes(&'static str, bool, Vec<Option<NodeId>>),
    /// `CommentGroup.List`.
    Comments(Vec<Comment>),
    /// `Ident.Node`.
    Ref(Option<NodeId>),
}

/// The fields and source positions of Go AST nodes shared by templates and the debug printer.
#[derive(Debug)]
pub struct Nodes<'p, 't> {
    t: &'p Tree<'t>,
    refs: &'p Refs,
    filename: &'p str,
    line_starts: Vec<u32>,
}

struct Printer<'p, 't> {
    nodes: Nodes<'p, 't>,
    cfg: &'p DebugConfig<'p>,
    buf: String,
    level: usize,
    node_refs: HashMap<NodeId, u32>,
    ref_id: u32,
}

impl Printer<'_, '_> {
    fn value(&mut self, v: &Val, implied: bool) -> bool {
        let start = self.buf.len();
        self.value0(v, implied);
        self.buf.len() > start
    }

    fn value0(&mut self, v: &Val, implied: bool) {
        let omit = self.cfg.omit_empty;
        match v {
            Val::Pos(p) => {
                if omit && !p.is_valid() {
                    return;
                }
                let s = self.nodes.position(*p);
                self.buf.push_str("token.Pos(");
                self.buf.push_str(&go_quote(&s));
                if let Some(r) = rel_name(p.rel()) {
                    self.buf.push_str(", ");
                    self.buf.push_str(r);
                }
                self.buf.push(')');
            }
            Val::Tok(tok) => {
                if omit && tok.is_none() {
                    return;
                }
                self.buf.push_str("token.Token(");
                self.buf.push_str(&go_quote(tok.unwrap_or("ILLEGAL")));
                self.buf.push(')');
            }
            Val::Str(s) => {
                if !(omit && s.is_empty()) {
                    self.buf.push_str(&go_quote(s));
                }
            }
            Val::Bool(b) => {
                if !omit || *b {
                    self.buf.push_str(if *b { "true" } else { "false" });
                }
            }
            Val::Int(i) => {
                if !(omit && *i == 0) {
                    let _ = write!(self.buf, "{i}");
                }
            }
            Val::Node(None) | Val::Ref(None) => {
                if !omit {
                    self.buf.push_str("nil");
                }
            }
            Val::Node(Some(id)) | Val::Ref(Some(id)) => self.node(*id, implied),
            Val::Nodes(ty, elem_implied, elems) => {
                let start = self.buf.len();
                self.buf.push_str(ty);
                self.buf.push('{');
                self.level += 1;
                let mut any = false;
                for e in elems {
                    let el = self.buf.len();
                    self.newline();
                    if self.value(&Val::Node(*e), *elem_implied) {
                        any = true;
                    } else {
                        self.buf.truncate(el);
                    }
                }
                self.close(start, any);
            }
            Val::Comments(list) => {
                let start = self.buf.len();
                self.buf.push_str("[]*ast.Comment{");
                self.level += 1;
                let mut any = false;
                for c in list {
                    let el = self.buf.len();
                    self.newline();
                    if self.comment(c) {
                        any = true;
                    } else {
                        self.buf.truncate(el);
                    }
                }
                self.close(start, any);
            }
        }
    }

    /// Closes a struct or slice opened at `start` with `{`, one level in.
    fn close(&mut self, start: usize, any: bool) {
        self.level -= 1;
        if !any && self.cfg.omit_empty {
            self.buf.truncate(start);
        } else {
            if any {
                self.newline();
            }
            self.buf.push('}');
        }
    }

    fn node(&mut self, id: NodeId, implied: bool) {
        let start = self.buf.len();
        if !implied {
            self.buf.push_str(go_type(self.nodes.t.node(id)));
        }
        if let Some(&r) = self.node_refs.get(&id) {
            let _ = write!(self.buf, "@{}", ref_name(r));
        }
        if self.cfg.all_positions {
            let p0 = match self.nodes.t.node(id) {
                // A file without declarations starts at the start of its named file.
                Node::File { decls } if decls.is_empty() && !self.cfg.filename.is_empty() => {
                    Pos::scanned(0, RelPos::None, false)
                }
                _ => start_pos(self.nodes.t, id),
            };
            if p0.is_valid() {
                let r = self.position_range(p0, end_pos(self.nodes.t, id));
                let _ = write!(self.buf, "[{r}]");
            }
        }
        self.buf.push('{');
        self.level += 1;
        let mut any = false;
        for (name, v) in self.nodes.fields(id) {
            if name == "Node" {
                let Val::Ref(Some(n)) = v else { continue };
                if !self.cfg.include_node_refs {
                    continue;
                }
                self.newline();
                let r = ref_name(self.node_refs.get(&n).copied().unwrap_or(0));
                let _ = write!(self.buf, "Node: @{r} ({})", go_type(self.nodes.t.node(n)));
                continue;
            }
            let el = self.buf.len();
            self.newline();
            self.buf.push_str(name);
            self.buf.push_str(": ");
            if self.value(&v, false) {
                any = true;
            } else {
                self.buf.truncate(el);
            }
        }
        let cgs = self.nodes.t.comments(id);
        if !cgs.is_empty() {
            any = true;
            self.newline();
            self.buf.push_str("Comments: ");
            let v = Val::Nodes(
                "[]*ast.CommentGroup",
                true,
                cgs.iter().map(|&c| Some(c)).collect(),
            );
            self.value(&v, false);
        }
        self.close(start, any);
    }

    /// A `*ast.Comment` in a list of them, whose type is implied.
    fn comment(&mut self, c: &Comment) -> bool {
        let start = self.buf.len();
        if self.cfg.all_positions && c.slash.is_valid() {
            let end = c.slash.offset_by(len(self.nodes.t.text(c.text)));
            let r = self.position_range(c.slash, end);
            let _ = write!(self.buf, "[{r}]");
        }
        self.buf.push('{');
        self.level += 1;
        let mut any = false;
        for (name, v) in [
            ("Slash", Val::Pos(c.slash)),
            ("Text", Val::Str(self.nodes.t.text(c.text).to_owned())),
        ] {
            let el = self.buf.len();
            self.newline();
            self.buf.push_str(name);
            self.buf.push_str(": ");
            if self.value(&v, false) {
                any = true;
            } else {
                self.buf.truncate(el);
            }
        }
        self.close(start, any);
        self.buf.len() > start
    }

    fn newline(&mut self) {
        self.buf.push('\n');
        for _ in 0..self.level {
            self.buf.push('\t');
        }
    }

    fn position_range(&self, p0: Pos, p1: Pos) -> String {
        if !p1.is_valid() {
            return self.nodes.position(p0);
        }
        match (self.nodes.line_col(p0), self.nodes.line_col(p1)) {
            (Some((l0, c0)), Some((l1, c1))) => {
                let mut s = String::new();
                if !self.cfg.filename.is_empty() {
                    s.push_str(self.cfg.filename);
                    s.push(':');
                }
                let _ = write!(s, "{l0}:{c0},{l1}:{c1}");
                s
            }
            _ => format!("{},{}", self.nodes.position(p0), self.nodes.position(p1)),
        }
    }
}

impl<'p, 't> Nodes<'p, 't> {
    pub fn new(t: &'p Tree<'t>, refs: &'p Refs, filename: &'p str) -> Self {
        let src = t.source();
        let mut line_starts = vec![0];
        #[allow(clippy::cast_possible_truncation)]
        line_starts.extend(
            src.bytes()
                .enumerate()
                .filter(|&(i, b)| b == b'\n' && i + 1 < src.len())
                .map(|(i, _)| (i + 1) as u32),
        );
        Self {
            t,
            refs,
            filename,
            line_starts,
        }
    }
    /// Go's `Position.String` of `p`, with the configured file name.
    pub fn position(&self, p: Pos) -> String {
        match self.line_col(p) {
            Some((l, c)) if self.filename.is_empty() => format!("{l}:{c}"),
            Some((l, c)) => format!("{}:{l}:{c}", self.filename),
            None => "-".to_owned(),
        }
    }

    /// 1-based line and column of `p`, as Go's `token.File` reports them: a newline that
    /// ends the source starts no line.
    pub fn line_col(&self, p: Pos) -> Option<(u32, u32)> {
        let off = p.offset()?;
        let line = self.line_starts.partition_point(|&s| s <= off) - 1;
        #[allow(clippy::cast_possible_truncation)]
        Some((line as u32 + 1, off - self.line_starts[line] + 1))
    }

    fn end(&self, id: NodeId) -> Pos {
        end_pos(self.t, id)
    }

    fn tok_after(&self, after: Pos, tok: &str) -> Pos {
        astutil::tok_after(self.t, after, tok)
    }

    /// The exported fields of the Go node of `id`, in struct order.
    #[allow(clippy::too_many_lines)]
    pub fn fields(&self, id: NodeId) -> Vec<(&'static str, Val)> {
        let t = self.t;
        let s = |x: cuecue_format::Str| Val::Str(t.text(x).to_owned());
        let n = |x: NodeId| Val::Node(Some(x));
        let on = Val::Node;
        let tok = |k: TokenKind| Val::Tok(Some(k.as_str()));
        let exprs =
            |xs: &[NodeId]| Val::Nodes("[]ast.Expr", false, xs.iter().map(|&x| Some(x)).collect());
        match t.node(id) {
            Node::BadExpr { from, to } | Node::BadDecl { from, to } => {
                vec![("From", Val::Pos(*from)), ("To", Val::Pos(*to))]
            }
            Node::Bottom { pos } => vec![("Bottom", Val::Pos(*pos))],
            Node::Ident { pos, name } => vec![
                ("NamePos", Val::Pos(*pos)),
                ("Name", s(*name)),
                (
                    "Node",
                    Val::Ref(
                        self.refs
                            .node(id)
                            .filter(|&r| r != crate::astutil::PREDECLARED),
                    ),
                ),
            ],
            Node::BasicLit { pos, kind, value } => vec![
                ("ValuePos", Val::Pos(*pos)),
                ("Kind", tok(*kind)),
                ("Value", s(*value)),
            ],
            Node::Interpolation { elts } => vec![("Elts", exprs(elts))],
            Node::Func {
                func,
                lparen,
                params,
                ellipsis,
                rparen,
                ret,
                body,
            } => {
                let arrow = self.tok_after(rparen.offset_by(1), "->");
                let colon = if arrow.is_valid() {
                    match (ret, body) {
                        (Some(r), Some(_)) => self.tok_after(self.end(*r), ":"),
                        _ => Pos::NONE,
                    }
                } else if ret.is_some() || body.is_some() {
                    self.tok_after(rparen.offset_by(1), ":")
                } else {
                    Pos::NONE
                };
                let args: Vec<Option<NodeId>> = params
                    .iter()
                    .map(|&p| match t.node(p) {
                        Node::FuncParam(f) => f.value,
                        _ => None,
                    })
                    .collect();
                vec![
                    ("Func", Val::Pos(*func)),
                    ("Lparen", Val::Pos(*lparen)),
                    (
                        "Params",
                        Val::Nodes(
                            "[]*ast.FuncParam",
                            true,
                            params.iter().map(|&p| Some(p)).collect(),
                        ),
                    ),
                    ("Ellipsis", Val::Pos(*ellipsis)),
                    ("Rparen", Val::Pos(*rparen)),
                    ("Arrow", Val::Pos(arrow)),
                    ("Ret", on(*ret)),
                    ("Colon", Val::Pos(colon)),
                    ("Body", on(*body)),
                    ("Args", Val::Nodes("[]ast.Expr", false, args)),
                ]
            }
            Node::FuncParam(f) | Node::Field(f) => vec![
                ("Label", on(f.label)),
                ("Alias", on(f.alias)),
                (
                    "Constraint",
                    Val::Tok(match f.constraint {
                        Constraint::None => None,
                        Constraint::Optional => Some("?"),
                        Constraint::Required => Some("!"),
                    }),
                ),
                ("TokenPos", Val::Pos(f.token_pos)),
                ("Value", on(f.value)),
                ("Equal", Val::Pos(f.equal)),
                ("Default", on(f.default)),
                (
                    "Attrs",
                    Val::Nodes(
                        "[]*ast.Attribute",
                        true,
                        f.attrs.iter().map(|&a| Some(a)).collect(),
                    ),
                ),
            ],
            Node::Struct {
                hash,
                lbrace,
                elts,
                rbrace,
            } => vec![
                ("Hash", Val::Pos(*hash)),
                ("Lbrace", Val::Pos(*lbrace)),
                (
                    "Elts",
                    Val::Nodes("[]ast.Decl", false, elts.iter().map(|&x| Some(x)).collect()),
                ),
                ("Rbrace", Val::Pos(*rbrace)),
            ],
            Node::List {
                hash,
                lbrack,
                elts,
                rbrack,
            } => vec![
                ("Hash", Val::Pos(*hash)),
                ("Lbrack", Val::Pos(*lbrack)),
                ("Elts", exprs(elts)),
                ("Rbrack", Val::Pos(*rbrack)),
            ],
            Node::Ellipsis { pos, ty } => vec![("Ellipsis", Val::Pos(*pos)), ("Type", on(*ty))],
            Node::For {
                pos,
                key,
                value,
                source,
            } => vec![
                ("For", Val::Pos(*pos)),
                ("Key", on(*key)),
                (
                    "Colon",
                    Val::Pos(key.map_or(Pos::NONE, |k| self.tok_after(self.end(k), ","))),
                ),
                ("Value", n(*value)),
                ("In", Val::Pos(self.tok_after(self.end(*value), "in"))),
                ("Source", n(*source)),
            ],
            Node::If { pos, cond } => vec![("If", Val::Pos(*pos)), ("Condition", n(*cond))],
            Node::Let { pos, ident, expr } => vec![
                ("Let", Val::Pos(*pos)),
                ("Ident", n(*ident)),
                ("Equal", Val::Pos(self.tok_after(self.end(*ident), "="))),
                ("Expr", n(*expr)),
            ],
            Node::Try { pos, ident, expr } => vec![
                ("Try", Val::Pos(*pos)),
                ("Ident", on(*ident)),
                (
                    "Equal",
                    Val::Pos(ident.map_or(Pos::NONE, |i| self.tok_after(self.end(i), "="))),
                ),
                ("Expr", on(*expr)),
            ],
            Node::Fallback { pos, body } => {
                vec![("Fallback", Val::Pos(*pos)), ("Body", n(*body))]
            }
            Node::Paren { lparen, x, rparen } => vec![
                ("Lparen", Val::Pos(*lparen)),
                ("X", n(*x)),
                ("Rparen", Val::Pos(*rparen)),
            ],
            Node::Selector { x, sel } => vec![
                ("X", n(*x)),
                ("Period", Val::Pos(self.tok_after(self.end(*x), "."))),
                ("Sel", n(*sel)),
            ],
            Node::Index {
                x,
                lbrack,
                index,
                rbrack,
            } => vec![
                ("X", n(*x)),
                ("Lbrack", Val::Pos(*lbrack)),
                ("Index", n(*index)),
                ("Rbrack", Val::Pos(*rbrack)),
            ],
            Node::Slice {
                x,
                lbrack,
                low,
                high,
                rbrack,
            } => vec![
                ("X", n(*x)),
                ("Lbrack", Val::Pos(*lbrack)),
                ("Low", on(*low)),
                ("High", on(*high)),
                ("Rbrack", Val::Pos(*rbrack)),
            ],
            Node::Call {
                fun,
                lparen,
                args,
                labels,
                ellipsis,
                rparen,
            } => vec![
                ("Fun", n(*fun)),
                ("Lparen", Val::Pos(*lparen)),
                ("Args", exprs(args)),
                (
                    "ArgLabels",
                    Val::Nodes("[]ast.Label", false, labels.clone()),
                ),
                ("Ellipsis", Val::Pos(*ellipsis)),
                ("Rparen", Val::Pos(*rparen)),
            ],
            Node::Unary { pos, op, x } => {
                vec![("OpPos", Val::Pos(*pos)), ("Op", tok(*op)), ("X", n(*x))]
            }
            Node::Binary { x, pos, op, y } => vec![
                ("X", n(*x)),
                ("OpPos", Val::Pos(*pos)),
                ("Op", tok(*op)),
                ("Y", n(*y)),
            ],
            Node::Postfix { x, op, pos } => {
                vec![("X", n(*x)), ("Op", tok(*op)), ("OpPos", Val::Pos(*pos))]
            }
            Node::Alias { ident, expr } => vec![
                ("Ident", n(*ident)),
                ("Equal", Val::Pos(self.tok_after(self.end(*ident), "="))),
                ("Expr", n(*expr)),
            ],
            Node::PostfixAlias {
                tilde,
                label,
                field,
            } => {
                let lparen = astutil::postfix_alias_lparen(t, *tilde);
                let comma = label.map_or(Pos::NONE, |l| self.tok_after(self.end(l), ","));
                let rparen = astutil::postfix_alias_rparen(t, *tilde, *field);
                vec![
                    ("Tilde", Val::Pos(*tilde)),
                    ("Lparen", Val::Pos(lparen)),
                    ("Label", on(*label)),
                    ("Comma", Val::Pos(comma)),
                    ("Rparen", Val::Pos(rparen)),
                    ("Field", n(*field)),
                ]
            }
            Node::Comprehension {
                clauses,
                value,
                fallback,
            } => vec![
                (
                    "Clauses",
                    Val::Nodes(
                        "[]ast.Clause",
                        false,
                        clauses.iter().map(|&c| Some(c)).collect(),
                    ),
                ),
                ("Value", n(*value)),
                ("Fallback", on(*fallback)),
            ],
            Node::Attribute { pos, text } => vec![("At", Val::Pos(*pos)), ("Text", s(*text))],
            Node::CommentGroup {
                doc,
                line,
                position,
                list,
            } => vec![
                ("Doc", Val::Bool(*doc)),
                ("Line", Val::Bool(*line)),
                ("Position", Val::Int(*position)),
                ("List", Val::Comments(list.clone())),
            ],
            Node::ImportSpec { name, path } => vec![
                ("Name", on(*name)),
                ("Path", n(*path)),
                ("EndPos", Val::Pos(Pos::NONE)),
            ],
            Node::ImportDecl {
                import,
                lparen,
                specs,
                rparen,
            } => vec![
                ("Import", Val::Pos(*import)),
                ("Lparen", Val::Pos(*lparen)),
                (
                    "Specs",
                    Val::Nodes(
                        "[]*ast.ImportSpec",
                        true,
                        specs.iter().map(|&x| Some(x)).collect(),
                    ),
                ),
                ("Rparen", Val::Pos(*rparen)),
            ],
            Node::Embed { expr } => vec![("Expr", n(*expr))],
            Node::Package { pos, name } => {
                vec![("PackagePos", Val::Pos(*pos)), ("Name", n(*name))]
            }
            Node::File { decls } => vec![
                ("Filename", Val::Str(self.filename.to_owned())),
                (
                    "Decls",
                    Val::Nodes(
                        "[]ast.Decl",
                        false,
                        decls.iter().map(|&x| Some(x)).collect(),
                    ),
                ),
            ],
        }
    }
}

impl Printer<'_, '_> {
    /// Go's `addNodeRefs`: numbers the nodes identifiers refer to, in field order.
    fn add_node_refs(&mut self, id: NodeId) {
        if let Node::Ident { .. } = self.nodes.t.node(id) {
            if let Some(n) = self
                .nodes
                .refs
                .node(id)
                .filter(|&r| r != crate::astutil::PREDECLARED)
                && !self.node_refs.contains_key(&n)
            {
                self.ref_id += 1;
                self.node_refs.insert(n, self.ref_id);
            }
            return;
        }
        for (_, v) in self.nodes.fields(id) {
            match v {
                Val::Node(Some(n)) => self.add_node_refs(n),
                Val::Nodes(_, _, xs) => {
                    for n in xs.into_iter().flatten() {
                        self.add_node_refs(n);
                    }
                }
                _ => {}
            }
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn len(s: &str) -> u32 {
    s.len() as u32
}

fn ref_name(id: u32) -> String {
    if id == 0 {
        "unknown".to_owned()
    } else {
        format!("ref{id:03}")
    }
}

/// Go's `token.RelPos` names, for positions that have one.
fn rel_name(r: RelPos) -> Option<&'static str> {
    match r {
        RelPos::None => None,
        RelPos::Elided => Some("elided"),
        RelPos::NoSpace => Some("nospace"),
        RelPos::Blank => Some("blank"),
        RelPos::Newline => Some("newline"),
        RelPos::NewSection => Some("section"),
    }
}

/// The Go type of a node.
pub fn go_type(n: &Node) -> &'static str {
    match n {
        Node::BadExpr { .. } => "*ast.BadExpr",
        Node::Bottom { .. } => "*ast.BottomLit",
        Node::Ident { .. } => "*ast.Ident",
        Node::BasicLit { .. } => "*ast.BasicLit",
        Node::Interpolation { .. } => "*ast.Interpolation",
        Node::Func { .. } => "*ast.Func",
        Node::FuncParam(_) => "*ast.FuncParam",
        Node::Field(_) => "*ast.Field",
        Node::Struct { .. } => "*ast.StructLit",
        Node::List { .. } => "*ast.ListLit",
        Node::Ellipsis { .. } => "*ast.Ellipsis",
        Node::For { .. } => "*ast.ForClause",
        Node::If { .. } => "*ast.IfClause",
        Node::Let { .. } => "*ast.LetClause",
        Node::Try { .. } => "*ast.TryClause",
        Node::Fallback { .. } => "*ast.FallbackClause",
        Node::Paren { .. } => "*ast.ParenExpr",
        Node::Selector { .. } => "*ast.SelectorExpr",
        Node::Index { .. } => "*ast.IndexExpr",
        Node::Slice { .. } => "*ast.SliceExpr",
        Node::Call { .. } => "*ast.CallExpr",
        Node::Unary { .. } => "*ast.UnaryExpr",
        Node::Binary { .. } => "*ast.BinaryExpr",
        Node::Postfix { .. } => "*ast.PostfixExpr",
        Node::Alias { .. } => "*ast.Alias",
        Node::PostfixAlias { .. } => "*ast.PostfixAlias",
        Node::Comprehension { .. } => "*ast.Comprehension",
        Node::Attribute { .. } => "*ast.Attribute",
        Node::CommentGroup { .. } => "*ast.CommentGroup",
        Node::ImportSpec { .. } => "*ast.ImportSpec",
        Node::ImportDecl { .. } => "*ast.ImportDecl",
        Node::Embed { .. } => "*ast.EmbedDecl",
        Node::BadDecl { .. } => "*ast.BadDecl",
        Node::Package { .. } => "*ast.Package",
        Node::File { .. } => "*ast.File",
    }
}

/// Go's `n.Pos()`.
pub fn start_pos(t: &Tree<'_>, id: NodeId) -> Pos {
    match t.node(id) {
        Node::BadExpr { from: p, .. }
        | Node::BadDecl { from: p, .. }
        | Node::Bottom { pos: p }
        | Node::Ident { pos: p, .. }
        | Node::BasicLit { pos: p, .. }
        | Node::Ellipsis { pos: p, .. }
        | Node::Unary { pos: p, .. }
        | Node::Attribute { pos: p, .. }
        | Node::Func { func: p, .. }
        | Node::For { pos: p, .. }
        | Node::If { pos: p, .. }
        | Node::Let { pos: p, .. }
        | Node::Try { pos: p, .. }
        | Node::Fallback { pos: p, .. }
        | Node::Paren { lparen: p, .. }
        | Node::PostfixAlias { tilde: p, .. }
        | Node::ImportDecl { import: p, .. } => *p,
        Node::Interpolation { elts } => elts.first().map_or(Pos::NONE, |&e| start_pos(t, e)),
        Node::Field(f) => f.label.map_or(Pos::NONE, |l| start_pos(t, l)),
        Node::FuncParam(f) => f.label.or(f.value).map_or(Pos::NONE, |x| start_pos(t, x)),
        Node::Struct {
            hash, lbrace, elts, ..
        } => {
            if hash.is_valid() {
                *hash
            } else if *lbrace == Pos::NONE && !elts.is_empty() {
                start_pos(t, elts[0])
            } else {
                *lbrace
            }
        }
        Node::List { hash, lbrack, .. } => {
            if hash.is_valid() {
                *hash
            } else {
                *lbrack
            }
        }
        Node::Selector { x, .. }
        | Node::Index { x, .. }
        | Node::Slice { x, .. }
        | Node::Call { fun: x, .. }
        | Node::Binary { x, .. }
        | Node::Postfix { x, .. }
        | Node::Alias { ident: x, .. }
        | Node::Embed { expr: x } => start_pos(t, *x),
        Node::Comprehension { clauses, .. } => {
            clauses.first().map_or(Pos::NONE, |&c| start_pos(t, c))
        }
        Node::CommentGroup { list, .. } => list.first().map_or(Pos::NONE, |c| c.slash),
        Node::ImportSpec { name, path } => start_pos(t, name.unwrap_or(*path)),
        Node::Package { pos, name } => {
            if pos.is_valid() {
                *pos
            } else {
                start_pos(t, *name)
            }
        }
        Node::File { decls } => decls.first().map_or(Pos::NONE, |&d| start_pos(t, d)),
    }
}
