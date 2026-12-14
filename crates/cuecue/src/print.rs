//! Printing values as CUE syntax, like `cue eval` and `cue export --out cue`.
//!
//! The value is built as the syntax tree Go's export builds, without positions, from the
//! introspection API (fields, defaults, literals, bounds, validators): comments sit on the
//! nodes Go attaches them to (an error's on its `_|_`), and the few layout hints Go's
//! exporter sets are kept (a hoisted `let`'s section break, a doc comment's blank line).
//! `cuecue-format` lays it out.

mod syntax;
pub use syntax::SyntaxOption;

use std::collections::HashMap;
use std::fmt::Write as _;

use cuecue_eval::{Clause, Decl, Elem, Expr, Kind, LinkTarget, Literal};
use cuecue_format::{Comment, Constraint, FieldData, FormatError, Node, NodeId, Pos, RelPos, Tree};
use cuecue_syntax::lexer::TokenKind as T;
use cuecue_syntax::version::FileExperiments;

use crate::context::{Context, Value};

/// What [`Context::print`] shows: `cue eval`'s `-H`, `-O`, `-A` flags and layout.
#[derive(Clone, Debug)]
#[non_exhaustive]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent `cue eval` flags (-H, -O, -A), set one by one by hosts"
)]
pub struct PrintOptions {
    /// Hidden fields (`_a`).
    pub hidden: bool,
    /// Optional fields (`a?`).
    pub optional: bool,
    /// Field attributes.
    pub attributes: bool,
    /// Definitions (`#A`).
    pub definitions: bool,
    /// Doc comments.
    pub docs: bool,
    /// Disjunctions keep their alternatives (default marked `*`) and open lists their
    /// `...` (`cue def`), instead of defaults and closed lists (`cue eval`).
    pub schema: bool,
    /// Erroneous values print as `_|_ // path: message` (`cue eval -i`).
    pub errors: bool,
    /// With [`PrintOptions::errors`], a value that is not concrete prints as its error too
    /// (Go's export `Concrete`, `cue eval -i -c`).
    pub concrete: bool,
    /// The indentation unit: four spaces for `cue eval`, a tab for `--out cue`.
    pub indent: String,
    /// With [`PrintOptions::schema`], references into imported non-builtin packages are
    /// replaced by their values (`cue def --inline-imports`).
    pub inline_imports: bool,
    /// Everything on one line, without comments (`--out cue+compact`).
    pub compact: bool,
    /// The language version the output targets (`--language-version`, such as `v0.17.0`);
    /// the current one if unset. Before v0.18.0, aliases print as `X=`.
    pub language_version: Option<String>,
    /// Go's `format.Simplify`: the encoder applies it to values it encodes (`cue def`,
    /// `--out cue`), `cue eval` only with `-s`. Folds `[string]: _` into `...`, among others.
    pub simplify: bool,
}

impl Default for PrintOptions {
    /// `cue eval`'s defaults.
    fn default() -> Self {
        PrintOptions {
            hidden: false,
            optional: false,
            attributes: false,
            definitions: true,
            docs: false,
            schema: false,
            errors: false,
            concrete: false,
            indent: "    ".into(),
            inline_imports: false,
            compact: false,
            language_version: None,
            simplify: false,
        }
    }
}

struct Printer<'a> {
    raw: bool,
    preserve_defaults: bool,
    // Standalone formatting must disambiguate builtins without an external linker.
    scope: Option<Vec<String>>,
    // The path being printed can differ from the vertex path after sharing or
    // selecting a default. Only errors made by the concrete check use it.
    concrete_path: Option<Vec<cuecue_eval::Label>>,
    ctx: &'a mut Context,
    opts: &'a PrintOptions,
    /// In `cue eval` of a value that is not a package root, the pivot its incomplete values
    /// are exported under (Go's `initPivot` in `Profile.Vertex`).
    pivot: Option<cuecue_eval::PivotSession>,
    /// Aliases print in the postfix form (`a~(X)`), else as `X=` (see [`postfix_aliases`]).
    postfix: bool,
    t: Tree<'static>,
    /// Import specs in order of first use: the import path and the name written in the spec.
    imports: Vec<(String, Option<String>)>,
    links: Vec<(u32, LinkTarget)>,
    /// The field and value of each linked field, by its link number.
    fields: HashMap<u32, (NodeId, NodeId)>,
    /// Linked reference identifiers: their link number, or `None` if predeclared.
    refs: Vec<(NodeId, Option<u32>)>,
}

/// [`Context::print`]'s tree before layout, with what its references point at (see
/// [`DefOutput::tree`]).
#[derive(Debug)]
pub struct DefOutput {
    pub(crate) value: Value,
    pub(crate) tree: Tree<'static>,
    pub(crate) root: NodeId,
    links: Vec<(NodeId, NodeId)>,
    /// The field of the last `-l` label, which holds the placed value.
    pub(crate) placed: Option<NodeId>,
}

/// [`DefOutput::tree`]: the tree, its root, and each linked identifier with its target.
pub type LinkedTree<'a> = (Tree<'a>, NodeId, Vec<(NodeId, NodeId)>);

impl DefOutput {
    /// The [`DefOutput::tree`] link target of a predeclared identifier (Go's
    /// `ast.NewPredeclared`).
    pub const PREDECLARED: NodeId = NodeId(u32::MAX);

    /// The output on one line, without comments (`--out cue+compact`).
    pub fn source(&self) -> String {
        compact(self.tree.clone(), self.root)
    }

    /// The output as a tree without positions, as Go's exporter builds it: printed with
    /// [`cuecue_format::print`] it is [`Context::print`]'s text. With it, each linked
    /// reference identifier and its target (Go's `ast.Ident.Node`, set for
    /// `astutil.Sanitize`): the value of the field the reference resolves to, the field of
    /// an alias, or [`DefOutput::PREDECLARED`].
    ///
    /// # Errors
    /// None: the tree is built, not parsed.
    pub fn tree(&self) -> Result<LinkedTree<'_>, FormatError> {
        Ok((self.tree.clone(), self.root, self.links.clone()))
    }

    /// Places the output under the field path `labels` (`-l`), each a label as written (an
    /// identifier or a quoted string): `a: b: {...}`, as Go exports a value placed there.
    /// Imports stay in the file.
    pub fn place(&mut self, labels: &[String]) {
        if labels.is_empty() {
            return;
        }
        let t = &mut self.tree;
        let Node::File { decls } = t.node(self.root) else {
            return;
        };
        let (imports, body): (Vec<NodeId>, Vec<NodeId>) = decls
            .iter()
            .partition(|&&d| matches!(t.node(d), Node::ImportDecl { .. }));
        let mut x = t.push(Node::Struct {
            hash: Pos::NONE,
            lbrace: Pos::NONE,
            elts: body,
            rbrace: Pos::NONE,
        });
        for (i, l) in labels.iter().enumerate().rev() {
            let label = if l.starts_with(['"', '\'']) {
                let value = t.intern(l);
                t.push(Node::BasicLit {
                    pos: Pos::NONE,
                    kind: T::String,
                    value,
                })
            } else {
                let name = t.intern(l);
                t.push(Node::Ident {
                    pos: Pos::NONE,
                    name,
                })
            };
            let f = t.push(Node::Field(FieldData {
                label: Some(label),
                value: Some(x),
                ..FieldData::default()
            }));
            if self.placed.is_none() {
                self.placed = Some(f);
            }
            x = if i == 0 {
                f
            } else {
                t.push(Node::Struct {
                    hash: Pos::NONE,
                    lbrace: Pos::NONE,
                    elts: vec![f],
                    rbrace: Pos::NONE,
                })
            };
        }
        let mut decls = imports;
        decls.push(x);
        *t.node_mut(self.root) = Node::File { decls };
    }

    /// The output laid out as [`Context::print`] lays it out with `opts`.
    pub fn format(mut self, opts: &PrintOptions) -> String {
        if opts.compact {
            return self.source();
        }
        let fo = cuecue_format::FormatOptions {
            indent: opts.indent.clone(),
            simplify: opts.simplify,
            ..cuecue_format::FormatOptions::default()
        };
        cuecue_format::print(&mut self.tree, self.root, &fo)
    }
}

/// Go's `format.Compact`: no comments, no line breaks but those the syntax needs.
fn compact(mut tree: Tree<'static>, root: NodeId) -> String {
    let fo = cuecue_format::FormatOptions {
        compact: true,
        ..cuecue_format::FormatOptions::default()
    };
    cuecue_format::print(&mut tree, root, &fo)
}

impl Context {
    pub(crate) fn format_cue(&mut self, v: Value, fmt: crate::ValueFormat) -> String {
        let opts = PrintOptions {
            indent: fmt.precision.map_or_else(|| "\t".into(), |n| " ".repeat(n)),
            schema: fmt.alternate,
            definitions: fmt.alternate,
            optional: fmt.alternate,
            hidden: fmt.alternate || fmt.verb == 'a',
            docs: matches!(fmt.verb, 'a' | 'c'),
            attributes: fmt.verb == 'a',
            errors: true,
            ..PrintOptions::default()
        };
        let mut p = Printer::new(self, v, &opts);
        p.scope = Some(Vec::new());
        let (mut tree, root) = if fmt.alternate {
            let out = p.linked(v);
            (out.tree, out.root)
        } else {
            p.preserve_defaults = !fmt.plus;
            let root = if let Some((x, b)) = p.ctx.rt.child_error(v.vertex(p.ctx.id))
                && !b.is_incomplete()
                && let Some(e) = p.error(p.ctx.id.value(x), false)
            {
                p.bottom(Some(&e))
            } else {
                p.value(v, 0)
            };
            (p.t, root)
        };
        let layout = cuecue_format::FormatOptions {
            indent: opts.indent,
            indent_width: fmt.precision.unwrap_or(4),
            simplify: fmt.left,
            ..cuecue_format::FormatOptions::default()
        };
        cuecue_format::print_with_prefix(&mut tree, root, &layout, fmt.width.unwrap_or(0))
            .trim_matches(['\r', '\n'])
            .to_owned()
    }

    /// Prints `v` as CUE: the fields of a struct as a file body, any other value as an
    /// expression. Defaults are applied and closed lists print without `...`, as `cue eval`
    /// does.
    pub fn print(&mut self, v: Value, opts: &PrintOptions) -> String {
        self.print_linked(v, opts).format(opts)
    }

    /// [`Context::print`] as the tree before layout, with what the references of `cue
    /// def`'s file (with [`PrintOptions::schema`]) point at, as Go's exporter links them.
    pub fn print_linked(&mut self, v: Value, opts: &PrintOptions) -> DefOutput {
        let compact;
        let opts = if opts.compact {
            compact = PrintOptions {
                docs: false,
                ..opts.clone()
            };
            &compact
        } else {
            opts
        };
        Printer::new(self, v, opts).linked(v)
    }
}

impl Printer<'_> {
    fn linked(mut self, v: Value) -> DefOutput {
        let opts = self.opts;
        // ShowErrors bypasses validation in cue eval -i. Finish the graph
        // before formatting diagnostics that reference later fields.
        if opts.errors && !opts.schema {
            self.ctx.rt.finalize(v.vertex(self.ctx.id));
        }
        let mut decls = if opts.schema && self.ctx.rt.is_evaluated_data(v.vertex(self.ctx.id)) {
            // Value.Eval exposes data. Source conjuncts would reintroduce
            // open list tails and disjunction arms removed by Default.
            self.preserve_defaults = true;
            self.data(v)
        } else if opts.schema {
            self.file(v)
        } else {
            let v = self.resolve(v);
            if self.shows_error_fields(v) {
                self.data(v)
            } else if let Some(m) = self.error(v, false).or_else(|| self.missing(v)) {
                let b = self.bottom(Some(&m));
                vec![self.embed(b)]
            } else if self.ctx.is_incomplete(v) {
                // In concrete mode Go exports the selected value itself,
                // including a cycle on an otherwise valid default.
                if opts.concrete {
                    self.data(v)
                } else {
                    self.file(v)
                }
            } else if self.ctx.list_info(v).is_none()
                && self.ctx.literal(v).is_none()
                && !self.is_struct(v)
                && self.ctx.incomplete_kind(v) == Kind::BOTTOM
            {
                // A top value prints as `_`, even if it came from a self-reference.
                // Only a bottom still needs Go's expression fallback here.
                self.file(v)
            } else {
                let postfix = self.postfix;
                if !self.raw || opts.inline_imports {
                    self.pivot =
                        self.ctx
                            .rt
                            .eval_pivot(v.vertex(self.ctx.id), opts.inline_imports, postfix);
                }
                let mut decls = self.data(v);
                if let Some(mut s) = self.pivot.take() {
                    let lets = self.ctx.rt.pivot_lets(&mut s);
                    self.lets(lets, &mut decls);
                }
                decls
            }
        };
        if !self.imports.is_empty() {
            let specs = std::mem::take(&mut self.imports)
                .into_iter()
                .map(|(path, name)| {
                    let name = name.map(|n| self.ident(&n));
                    let path = self.lit(T::String, &format!("{path:?}"));
                    self.t.push(Node::ImportSpec { name, path })
                })
                .collect();
            let d = self.t.push(Node::ImportDecl {
                import: Pos::NONE,
                lparen: Pos::NONE,
                specs,
                rparen: Pos::NONE,
            });
            decls.insert(0, d);
        }
        let root = self.t.push(Node::File { decls });
        let target: HashMap<u32, LinkTarget> =
            std::mem::take(&mut self.links).into_iter().collect();
        let links = (self.refs.iter())
            .filter_map(|&(ident, r)| {
                let Some(r) = r else {
                    return Some((ident, DefOutput::PREDECLARED));
                };
                let (f, value) = match *target.get(&r)? {
                    LinkTarget::Value(f) => (f, true),
                    LinkTarget::Field(f) => (f, false),
                    _ => return None,
                };
                let &(field, v) = self.fields.get(&f)?;
                Some((ident, if value { v } else { field }))
            })
            .collect();
        DefOutput {
            value: v,
            tree: self.t,
            root,
            links,
            placed: None,
        }
    }
}

impl<'a> Printer<'a> {
    fn new(ctx: &'a mut Context, v: Value, opts: &'a PrintOptions) -> Self {
        let postfix = postfix_aliases(ctx, v, opts);
        Self {
            concrete_path: (opts.errors && opts.concrete).then(|| ctx.path_labels(v)),
            ctx,
            raw: false,
            preserve_defaults: false,
            scope: None,
            opts,
            pivot: None,
            postfix,
            t: Tree::new(""),
            imports: Vec::new(),
            links: Vec::new(),
            fields: HashMap::new(),
            refs: Vec::new(),
        }
    }

    fn ident(&mut self, name: &str) -> NodeId {
        let name = self.t.intern(name);
        self.t.push(Node::Ident {
            pos: Pos::NONE,
            name,
        })
    }

    fn lit(&mut self, kind: T, text: &str) -> NodeId {
        let value = self.t.intern(text);
        self.t.push(Node::BasicLit {
            pos: Pos::NONE,
            kind,
            value,
        })
    }

    fn embed(&mut self, expr: NodeId) -> NodeId {
        self.t.push(Node::Embed { expr })
    }

    fn strukt(&mut self, elts: Vec<NodeId>) -> NodeId {
        self.t.push(Node::Struct {
            hash: Pos::NONE,
            lbrace: Pos::NONE,
            elts,
            rbrace: Pos::NONE,
        })
    }

    fn paren(&mut self, x: NodeId) -> NodeId {
        self.t.push(Node::Paren {
            lparen: Pos::NONE,
            x,
            rparen: Pos::NONE,
        })
    }

    fn binary(&mut self, op: T, x: NodeId, y: NodeId) -> NodeId {
        self.t.push(Node::Binary {
            x,
            pos: Pos::NONE,
            op,
            y,
        })
    }

    fn unary(&mut self, op: T, x: NodeId) -> NodeId {
        self.t.push(Node::Unary {
            pos: Pos::NONE,
            op,
            x,
        })
    }

    /// Go's export `bottom`: `_|_`, with the error message as a line comment.
    fn bottom(&mut self, msg: Option<&str>) -> NodeId {
        let b = self.t.push(Node::Bottom { pos: Pos::NONE });
        if let Some(m) = msg {
            let text = self.t.intern(&format!("// {m}"));
            let cg = self.t.push(Node::CommentGroup {
                doc: false,
                line: true,
                position: 2,
                list: vec![Comment {
                    slash: Pos::NONE,
                    text,
                }],
            });
            self.t.add_comment(b, cg);
        }
        b
    }

    /// A doc comment group of `node`, each line a comment; `rel` is the layout before its
    /// first line (a section break for a blank line written before it).
    fn doc(&mut self, node: NodeId, doc: &str, rel: RelPos) {
        self.comment_group(node, doc, rel, 0);
    }

    /// The doc comments of field `node`, if shown: `doc` before it, `trailing` after it.
    fn field_docs(
        &mut self,
        node: NodeId,
        doc: Option<&str>,
        rel: RelPos,
        trailing: &[(String, bool)],
    ) {
        if !self.opts.docs {
            return;
        }
        if let Some(d) = doc {
            self.doc(node, d, rel);
        }
        self.trailing(node, trailing);
    }

    /// The doc comments closing a struct, kept after its last field (`node`) as Go's
    /// `extractDocs` keeps them: each a doc group placed after the field, with a blank line
    /// before it if it had one.
    fn trailing(&mut self, node: NodeId, groups: &[(String, bool)]) {
        for (doc, blank) in groups {
            let rel = if *blank {
                RelPos::NewSection
            } else {
                RelPos::Newline
            };
            // Go keeps the group's source position, the number of the field's tokens before
            // it, so it prints after the field; 5 is that of the shortest field, `a: 1`.
            self.comment_group(node, doc, rel, 5);
        }
    }

    fn comment_group(&mut self, node: NodeId, doc: &str, rel: RelPos, position: i8) {
        let mut list = Vec::new();
        // A final empty line is a real // comment in the source.
        for (i, l) in doc.split('\n').enumerate() {
            let text = if l.is_empty() {
                self.t.intern("//")
            } else {
                self.t.intern(&format!("// {l}"))
            };
            let r = if i == 0 { rel } else { RelPos::Newline };
            list.push(Comment {
                slash: Pos::rel_only(r),
                text,
            });
        }
        let cg = self.t.push(Node::CommentGroup {
            doc: true,
            line: false,
            position,
            list,
        });
        self.t.add_comment(node, cg);
    }

    fn attr(&mut self, name: &str, body: &str) -> NodeId {
        let text = self.t.intern(&format!("@{name}({body})"));
        self.t.push(Node::Attribute {
            pos: Pos::NONE,
            text,
        })
    }

    /// A field label written as a selector: an identifier, or a quoted string.
    fn label(&mut self, sel: &str) -> NodeId {
        if sel.trim_start_matches('#').starts_with(['"', '\'']) {
            self.lit(T::String, sel)
        } else {
            self.ident(sel)
        }
    }

    fn field(
        &mut self,
        label: NodeId,
        alias: Option<NodeId>,
        (optional, required): (bool, bool),
        value: NodeId,
        attrs: Vec<NodeId>,
    ) -> NodeId {
        let constraint = match (optional, required) {
            (true, _) => Constraint::Optional,
            (_, true) => Constraint::Required,
            _ => Constraint::None,
        };
        self.t.push(Node::Field(FieldData {
            label: Some(label),
            alias,
            constraint,
            value: Some(value),
            attrs,
            ..FieldData::default()
        }))
    }

    /// A reference identifier of `cue def`'s file, linked to what it points at.
    fn link(&mut self, ident: NodeId, r: Option<u32>) {
        if self.opts.schema {
            self.refs.push((ident, r));
        }
    }

    /// `v` as `cue def` prints it, with the `let`s hoisted for references that leave it.
    fn file(&mut self, v: Value) -> Vec<NodeId> {
        let postfix = self.postfix;
        if self.raw && !self.opts.schema && !self.opts.inline_imports {
            let e = self
                .ctx
                .rt
                .leaf_syntax_with(v.vertex(self.ctx.id), postfix, true);
            let x = self.expr(&e, 0, 0);
            return vec![self.embed(x)];
        }
        let (ds, lets, links) = if self.raw && self.opts.schema {
            self.ctx
                .rt
                .raw_file_links(v.vertex(self.ctx.id), self.opts.inline_imports, postfix)
        } else if self.opts.schema {
            self.ctx
                .def_file_links(v, self.opts.inline_imports, postfix)
        } else {
            self.ctx
                .eval_file_links(v, self.opts.inline_imports, postfix)
        };
        self.links = links;
        let mut decls = match ds.as_slice() {
            // `cue eval` prints expressions as they are, without `def`'s `_#def` wrapper.
            [Decl::Embed(Expr::Ident(n)), Decl::Field { value, .. }]
                if !self.opts.schema && n == "_#def" =>
            {
                match value {
                    Expr::Struct(ds) => self.decls(ds, 0),
                    e => {
                        let x = self.expr(e, 0, 0);
                        vec![self.embed(x)]
                    }
                }
            }
            _ => self.decls(&ds, 0),
        };
        self.lets(lets, &mut decls);
        decls
    }

    /// In `cue eval`, a value that is not written as an expression.
    /// Go's export of a struct that is itself incomplete, as with `ShowErrors` and `Final`
    /// in `Concrete` mode (`cue eval -i -c`): its error next to its fields rather than its
    /// conjuncts.
    fn shows_error_fields(&mut self, v: Value) -> bool {
        self.opts.errors
            && self.opts.concrete
            && self.ctx.is_incomplete(v)
            && self.ctx.list_info(v).is_none()
            && !self.ctx.fields(v).is_empty()
    }

    fn data(&mut self, v: Value) -> Vec<NodeId> {
        if self.is_struct(v) || self.shows_error_fields(v) {
            let fs = self.shown(v);
            let mut decls = Vec::new();
            // Go's `structComposite` of a struct in error: the error next to its fields.
            if self.opts.errors
                && self.opts.concrete
                && let Some(m) = self.ctx.incomplete_error(v)
            {
                let b = self.bottom(Some(&m));
                decls.push(self.embed(b));
            }
            self.declaration_attrs(v, &mut decls);
            decls.extend(self.field_list(&fs, 0));
            decls
        } else {
            let x = self.value(v, 0);
            vec![self.embed(x)]
        }
    }

    /// The `let`s hoisted for references that leave the value (Go's `completePivot`), each
    /// as Go's `addExpr` adds it: after a section break, documented with the path of what
    /// it holds.
    fn lets(&mut self, lets: Vec<cuecue_eval::Hoisted>, decls: &mut Vec<NodeId>) {
        for h in lets {
            let mut path = String::from("//cue:path: ");
            if let Some(p) = &h.pkg {
                if p.contains(['.', '/', ':']) {
                    let _ = write!(path, "{p:?}");
                } else {
                    path.push_str(p);
                }
                if !h.path.is_empty() {
                    path.push('.');
                }
            }
            path.push_str(&h.path);
            let ident = self.ident(&h.name);
            let expr = self.expr(&h.value, 0, 0);
            let l = self.t.push(Node::Let {
                pos: Pos::rel_only(RelPos::NewSection),
                ident,
                expr,
            });
            let text = self.t.intern(&path);
            let cg = self.t.push(Node::CommentGroup {
                doc: true,
                line: false,
                position: 0,
                list: vec![Comment {
                    slash: Pos::rel_only(RelPos::NewSection),
                    text,
                }],
            });
            self.t.add_comment(l, cg);
            decls.push(l);
        }
    }

    /// In `cue eval`, an incomplete value as written (Go's fallback to expressions).
    fn written(&mut self, v: Value, depth: usize) -> Option<NodeId> {
        // Go exports the conjuncts of an incomplete value (an `adt.Bottom` base); an
        // unresolved disjunction is a value (`{x: 1} | {x: 2, y: 3}`), printed arm by arm.
        if self.opts.schema || !self.ctx.is_incomplete(v) || self.alternatives(v).is_some() {
            return None;
        }
        // Go prints the conjuncts of the shared incomplete value.
        let v = self.ctx.rt.resolved(v.vertex(self.ctx.id));
        let e = if let Some(s) = &mut self.pivot {
            self.ctx.rt.leaf_syntax_in(s, v)
        } else {
            let postfix = self.postfix;
            self.ctx.rt.leaf_syntax_with(v, postfix, self.raw)
        };
        Some(self.expr(&e, depth, 0))
    }

    /// The default of a disjunction, else `v`: that of the evaluated value (Go's
    /// `Vertex.Default`), so a default nested in a term counts, as in `(string | *"x") | int`.
    fn resolve(&mut self, v: Value) -> Value {
        if self.opts.schema || self.preserve_defaults {
            return v;
        }
        // A single surviving arm needs no default. Print its value without
        // reintroducing the rejected arms from the original expression.
        // The printer handles tied alternatives and list ellipses below,
        // without allocating a new value or changing the diagnostic source.
        self.ctx
            .rt
            .default(v.vertex(self.ctx.id))
            .map_or_else(|| self.ctx.deref_disjunct(v), |id| v.with_vertex(id))
    }

    /// The alternatives of an unresolved disjunction `v`: in `cue def` as written (Go's
    /// `Expr`), in `cue eval` as evaluated, its defaults if it has several (Go's export of
    /// `Vertex.Default`), so a failed alternative is not printed.
    fn alternatives(&mut self, v: Value) -> Option<crate::Disjunction> {
        if self.opts.schema && !self.preserve_defaults {
            self.ctx.disjunction(v)
        } else {
            self.ctx.evaluated_disjunction(v, !self.preserve_defaults)
        }
    }

    /// With [`PrintOptions::errors`], the first error of a value that is an error itself.
    fn error(&mut self, v: Value, required: bool) -> Option<String> {
        if !self.opts.errors || self.ctx.rt.propagated_child_error(v.vertex(self.ctx.id)) {
            return None;
        }
        // Go's export `Concrete`: a value that is not concrete is its incomplete error.
        if self.opts.concrete
            && !self.is_struct(v)
            && self.ctx.list_info(v).is_none()
            && let Some(e) = self
                .ctx
                .rt
                .validate_with(
                    v.vertex(self.ctx.id),
                    crate::ValidateOptions::concrete(true),
                )
                .into_iter()
                .next()
        {
            let made = required || e.made;
            let error = self.ctx.error(vec![e]);
            let d = error.diagnostics.first()?;
            let path = if made && let Some(path) = &self.concrete_path {
                self.ctx.rt.path_string(path)
            } else if self.scope.is_some() && d.incomplete {
                self.ctx.rt.path_string(&self.ctx.path_labels(v))
            } else {
                d.path.clone()
            };
            return Some(Self::error_summary(&path, &error));
        }
        if self.ctx.incomplete_kind(v) != Kind::BOTTOM {
            return None;
        }
        let mut e = self
            .ctx
            .validate_node(v, crate::ValidateOptions::default())
            .err()?;
        e.diagnostics.retain(|d| !d.incomplete);
        Some(Self::error_summary(&e.diagnostics.first()?.path, &e))
    }

    fn error_summary(path: &str, error: &crate::Error) -> String {
        if path.is_empty() {
            error.summary()
        } else {
            format!("{path}: {}", error.summary())
        }
    }

    /// The error of a value that refers to a required field that has no value
    /// (`cue eval -e a` for `a!: int`): Go prints it rather than the expression.
    fn missing(&mut self, v: Value) -> Option<String> {
        self.ctx
            .incomplete_error(v)
            .filter(|m| m.starts_with("required field missing"))
    }

    /// A struct value: not a list, nor an unresolved disjunction of structs, which Go
    /// exports as the disjunction (`{x: 1} | {x: 2, y: 3}`).
    fn is_struct(&mut self, v: Value) -> bool {
        // With ShowErrors, Go exports the surviving arcs of a child
        // error. Without indexed elements the composite is a struct.
        self.ctx.list_info(v).is_none()
            && ((self.opts.errors && self.ctx.rt.propagated_child_error(v.vertex(self.ctx.id)))
                || (self.ctx.incomplete_kind(v) == Kind::STRUCT
                    && self.ctx.disjunction(v).is_none()))
    }

    fn shown(&mut self, v: Value) -> Vec<crate::Field> {
        let o = self.opts;
        self.ctx
            .fields(v)
            .into_iter()
            .filter(|f| {
                if o.concrete {
                    return !f.optional && !f.is_hidden() && !f.is_definition();
                }
                (o.hidden || !f.is_hidden())
                    && (o.optional || !f.optional)
                    && (o.definitions
                        || !f.is_definition()
                        || (self.scope.is_some() && f.is_hidden()))
            })
            .collect()
    }

    fn field_list(&mut self, fs: &[crate::Field], depth: usize) -> Vec<NodeId> {
        let start = self.scope.as_ref().map_or(0, Vec::len);
        if let Some(names) = &mut self.scope {
            names.extend(fs.iter().map(|f| f.selector.clone()));
        }
        let result = cuecue_eval::grow_stack(|| self.field_list_inner(fs, depth));
        if let Some(names) = &mut self.scope {
            names.truncate(start);
        }
        result
    }

    fn field_list_inner(&mut self, fs: &[crate::Field], depth: usize) -> Vec<NodeId> {
        let mut out = Vec::new();
        for f in fs {
            if let Some(path) = &mut self.concrete_path {
                path.push(self.ctx.rt.label(f.value.vertex(self.ctx.id)));
            }
            let v = if f.required && self.concrete_path.is_some() {
                let id = self
                    .ctx
                    .rt
                    .missing_required_field(f.value.vertex(self.ctx.id));
                f.value.with_vertex(id)
            } else {
                self.resolve(f.value)
            };
            let value = if let Some(e) = self.error(v, f.required) {
                self.bottom(Some(&e))
            } else if let Some(x) = (!f.optional).then(|| self.written(v, depth)).flatten() {
                x
            } else if f.optional && !self.opts.schema && self.ctx.incomplete_kind(v) == Kind::BOTTOM
            {
                // Go's export (`vertex`): an optional field in error, such as a structural
                // cycle (`foo?: Foo` in `Foo`), is shown as its conjuncts.
                let mut es = self.ctx.syntax(v);
                let e = if es.len() == 1 {
                    es.remove(0)
                } else {
                    Expr::And(es)
                };
                self.expr(&e, depth, 0)
            } else {
                self.value(v, depth)
            };
            if let Some(path) = &mut self.concrete_path {
                path.pop();
            }
            let attrs = if self.opts.attributes {
                (f.attrs.iter())
                    .map(|a| self.attr(&a.name, &a.body))
                    .collect()
            } else {
                Vec::new()
            };
            let label = self.label(&f.selector);
            let n = self.field(label, None, (f.optional, f.required), value, attrs);
            // A doc comment written after a blank line keeps it, as in Go.
            let rel = if f.section {
                RelPos::NewSection
            } else {
                RelPos::Newline
            };
            self.field_docs(n, f.doc.as_deref(), rel, &f.trailing);
            out.push(n);
        }
        out
    }

    fn value(&mut self, v: Value, depth: usize) -> NodeId {
        cuecue_eval::grow_stack(|| self.value_inner(v, depth))
    }

    fn value_inner(&mut self, v: Value, depth: usize) -> NodeId {
        let v = self.resolve(v);
        if let Some(x) = self.written(v, depth) {
            return x;
        }
        if let Some(d) = self.alternatives(v) {
            let defaults = if self.preserve_defaults {
                self.ctx.rt.disjunction_default_count(v.vertex(self.ctx.id))
            } else {
                0
            };
            let mut out: Option<NodeId> = None;
            for (i, x) in d.values.into_iter().enumerate() {
                // A scalar arm with definitions beside it (`#D: int, #D | string`) is
                // laid out like a struct with an embedded value, as Go does.
                let fs = if self.is_struct(x) || self.ctx.list_info(x).is_some() {
                    Vec::new()
                } else {
                    self.shown(x)
                };
                let mut arm = if fs.is_empty() {
                    self.value(x, depth)
                } else {
                    let e = self.value(x, depth + 1);
                    let mut elts = vec![self.embed(e)];
                    elts.extend(self.field_list(&fs, depth + 1));
                    self.strukt(elts)
                };
                if (d.default == Some(i) && self.opts.schema) || i < defaults {
                    arm = self.unary(T::Mul, arm);
                }
                out = Some(match out {
                    Some(o) => self.binary(T::Or, o, arm),
                    None => arm,
                });
            }
            return out.unwrap_or_else(|| self.ident("_"));
        }
        if let Some(open) = self.ctx.list_info(v) {
            let elems = self.ctx.fields(v);
            let rest = if open && (self.opts.schema || self.preserve_defaults) {
                let t = self.ctx.any_element(v).map(|t| self.value(t, depth));
                Some(t.filter(|&t| !self.is_top(t)))
            } else {
                None
            };
            return self.list(&elems, rest, depth);
        }
        if self.is_struct(v) {
            let fs = self.shown(v);
            let mut elts = Vec::new();
            self.declaration_attrs(v, &mut elts);
            elts.extend(self.field_list(&fs, depth + 1));
            return self.strukt(elts);
        }
        if let Some(l) = self.ctx.literal(v) {
            return self.literal(&l, depth);
        }
        let e = self
            .ctx
            .rt
            .scalar_syntax_with(v.vertex(self.ctx.id), self.raw);
        self.expr(&e, depth, 0)
    }

    fn declaration_attrs(&mut self, v: Value, elts: &mut Vec<NodeId>) {
        if self.scope.is_some() && self.opts.attributes {
            for (a, _) in self.ctx.rt.decl_attributes(v.vertex(self.ctx.id)) {
                let attr = self.attr(&a.name, &a.body);
                self.t.set_rel(attr, RelPos::NoSpace);
                elts.push(attr);
            }
        }
    }

    fn is_top(&self, n: NodeId) -> bool {
        matches!(self.t.node(n), Node::Ident { name, .. } if self.t.text(*name) == "_")
    }

    /// `rest` is the list's `...` with its element type, if open (`Some(None)` for `...`).
    #[expect(
        clippy::option_option,
        reason = "no `...`, `...`, or `...T`, as in `Expr::List`"
    )]
    fn list(
        &mut self,
        elems: &[crate::Field],
        rest: Option<Option<NodeId>>,
        depth: usize,
    ) -> NodeId {
        let d = depth + 1;
        let mut elts = Vec::new();
        for e in elems {
            if let Some(path) = &mut self.concrete_path {
                path.push(self.ctx.rt.label(e.value.vertex(self.ctx.id)));
            }
            let x = self.resolve(e.value);
            let n = if let Some(err) = self.error(x, false) {
                self.bottom(Some(&err))
            } else if self.is_struct(x) {
                let fs = self.shown(x);
                let inner = self.field_list(&fs, d + 1);
                self.strukt(inner)
            } else if !self.opts.schema
                && self.ctx.literal(x).is_some()
                && let Some(t) = self.ctx.literal_text(e.value)
            {
                // Go's `extractBasic`: an element as written.
                self.lit(lit_kind(&t), &t)
            } else {
                self.value(x, d)
            };
            if let Some(path) = &mut self.concrete_path {
                path.pop();
            }
            elts.push(n);
        }
        if let Some(ty) = rest {
            elts.push(self.t.push(Node::Ellipsis { pos: Pos::NONE, ty }));
        }
        self.t.push(Node::List {
            hash: Pos::NONE,
            lbrack: Pos::NONE,
            elts,
            rbrack: Pos::NONE,
        })
    }

    fn literal(&mut self, l: &Literal, depth: usize) -> NodeId {
        match l {
            Literal::Null => self.lit(T::Null, "null"),
            Literal::Bool(true) => self.lit(T::True, "true"),
            Literal::Bool(false) => self.lit(T::False, "false"),
            Literal::Num(n) => {
                let s = n.to_cue();
                self.lit(lit_kind(&s), &s)
            }
            Literal::String(s) => {
                let s = string(s, depth, &self.opts.indent);
                self.lit(T::String, &s)
            }
            Literal::Bytes(b) => {
                let s = bytes(b, depth, &self.opts.indent);
                self.lit(T::String, &s)
            }
        }
    }
}

/// The token kind of a literal as written: a string, a number, or `null`, `true`, `false`.
fn lit_kind(s: &str) -> T {
    match s {
        "null" => T::Null,
        "true" => T::True,
        "false" => T::False,
        _ if s.trim_start_matches('#').starts_with(['"', '\'']) => T::String,
        _ if s.starts_with("0x") || s.starts_with("0o") || s.starts_with("0b") => T::Int,
        _ if s.contains(['.', 'e', 'E']) => T::Float,
        _ => T::Int,
    }
}

/// The token of an operator.
fn op_token(op: &str) -> T {
    match op {
        "|" => T::Or,
        "&" => T::And,
        "||" => T::LOr,
        "&&" => T::LAnd,
        "==" => T::Eql,
        "!=" => T::Neq,
        "<" => T::Lss,
        "<=" => T::Leq,
        ">" => T::Gtr,
        ">=" => T::Geq,
        "=~" => T::Mat,
        "!~" => T::NMat,
        "+" => T::Add,
        "-" => T::Sub,
        "*" => T::Mul,
        "/" => T::Quo,
        "!" => T::Not,
        _ => T::Illegal,
    }
}

/// Binding strength of a binary operator (CUE's precedence, `|` loosest).
fn precedence(op: &str) -> u8 {
    match op {
        "|" => 1,
        "&" => 2,
        "||" => 3,
        "&&" => 4,
        "==" | "!=" | "<" | "<=" | ">" | ">=" | "=~" | "!~" => 5,
        "+" | "-" => 6,
        _ => 7,
    }
}

impl Printer<'_> {
    /// Struct declarations (`cue def`).
    fn decls(&mut self, ds: &[Decl], depth: usize) -> Vec<NodeId> {
        let mut out = Vec::new();
        let start = self.scope.as_ref().map_or(0, Vec::len);
        if let Some(names) = &mut self.scope {
            for d in ds {
                if let Decl::Field { label, .. } = d {
                    names.push(label.clone());
                }
            }
        }
        let mut blank = false;
        for d in ds {
            if self.scope.is_some() && !self.opts.attributes && matches!(d, Decl::Attr { .. }) {
                continue;
            }
            if matches!(d, Decl::Blank) {
                blank = true;
                continue;
            }
            // The blank line is the doc comment's or the aliased label's in Go.
            let rel = if blank {
                RelPos::NewSection
            } else {
                RelPos::Newline
            };
            blank = false;
            out.push(self.decl(d, depth, rel));
        }
        if let Some(names) = &mut self.scope {
            names.truncate(start);
        }
        out
    }

    fn decl(&mut self, d: &Decl, depth: usize, rel: RelPos) -> NodeId {
        // Chained fields (`a: b: 1`) recurse through the value.
        cuecue_eval::grow_stack(|| self.decl_inner(d, depth, rel))
    }

    /// A declaration; `rel` is the layout before it (a section break for a blank line).
    fn decl_inner(&mut self, d: &Decl, depth: usize, rel: RelPos) -> NodeId {
        match d {
            Decl::Field {
                label,
                alias,
                optional,
                required,
                value,
                doc,
                attrs,
                trailing,
                link,
                ..
            } => {
                let postfix = self.postfix;
                let mut l = self.label(label);
                let mut field_alias = None;
                if let Some(a) = alias {
                    // Go's `prepareAliasedField` copies the label, and with it its position.
                    self.t.set_pos(l, Pos::rel_only(rel));
                    let ident = self.ident(a);
                    if postfix {
                        field_alias = Some(self.t.push(Node::PostfixAlias {
                            tilde: Pos::NONE,
                            label: None,
                            field: ident,
                        }));
                    } else {
                        l = self.t.push(Node::Alias { ident, expr: l });
                    }
                }
                let v = self.expr(value, depth + 1, 0);
                let attrs = if self.opts.attributes {
                    attrs.iter().map(|a| self.attr(&a.name, &a.body)).collect()
                } else {
                    Vec::new()
                };
                let n = self.field(l, field_alias, (*optional, *required), v, attrs);
                self.field_docs(n, doc.as_deref(), rel, trailing);
                if let Some(l) = link
                    && self.opts.schema
                {
                    self.fields.insert(*l, (n, v));
                }
                n
            }
            Decl::Dynamic {
                key,
                optional,
                required,
                value,
            } => {
                let k = self.expr(key, depth, 0);
                let l = if matches!(
                    self.t.node(k),
                    Node::Interpolation { .. } | Node::BasicLit { .. }
                ) {
                    k
                } else {
                    self.paren(k)
                };
                let v = self.expr(value, depth + 1, 0);
                self.field(l, None, (*optional, *required), v, Vec::new())
            }
            Decl::Pattern { .. } => self.pattern(d, depth),
            Decl::Ellipsis => self.t.push(Node::Ellipsis {
                pos: Pos::NONE,
                ty: None,
            }),
            Decl::Embed(e) => {
                let x = self.expr(e, depth, 0);
                self.embed(x)
            }
            Decl::Attr { attr, doc } => {
                let n = self.attr(&attr.name, &attr.body);
                if self.scope.is_some() {
                    self.t.set_rel(n, RelPos::NoSpace);
                }
                self.field_docs(n, doc.as_deref(), rel, &[]);
                n
            }
            Decl::Let { name, value } => {
                let ident = self.ident(name);
                let expr = self.expr(value, depth, 0);
                self.t.push(Node::Let {
                    pos: Pos::rel_only(RelPos::Newline),
                    ident,
                    expr,
                })
            }
            Decl::Comprehension {
                fallback,
                clauses,
                rels,
                body,
                ..
            } => self.comprehension(clauses, rels, body, fallback.as_ref(), depth),
            _ => {
                let x = self.ident("_");
                self.embed(x)
            }
        }
    }

    /// `[filter]: value` with its label alias and field alias, in the form of the target
    /// language version.
    fn pattern(&mut self, d: &Decl, depth: usize) -> NodeId {
        let Decl::Pattern {
            filter,
            value,
            alias,
            field_alias,
        } = d
        else {
            let top = self.ident("_");
            return self.embed(top);
        };
        let (alias, field_alias) = (alias.as_deref(), field_alias.as_deref());
        let postfix = self.postfix;
        let mut filter = self.expr(filter, depth, 0);
        if let Some(name) = alias
            && !postfix
        {
            let ident = self.ident(name);
            filter = self.t.push(Node::Alias {
                ident,
                expr: filter,
            });
        }
        let mut label = self.t.push(Node::List {
            hash: Pos::NONE,
            lbrack: Pos::NONE,
            elts: vec![filter],
            rbrack: Pos::NONE,
        });
        if let Some(name) = field_alias
            && !postfix
        {
            let ident = self.ident(name);
            label = self.t.push(Node::Alias { ident, expr: label });
        }
        // Only the dual form binds a label (Go's `setLabelAlias`).
        let names = match (postfix, alias, field_alias) {
            (true, Some(key), name) => {
                let key = Some(self.ident(key));
                let field = self.ident(name.unwrap_or("_"));
                Some((key, field))
            }
            (true, None, Some(name)) => Some((None, self.ident(name))),
            _ => None,
        };
        let postfix_alias = names.map(|(key, field)| {
            self.t.push(Node::PostfixAlias {
                tilde: Pos::NONE,
                label: key,
                field,
            })
        });
        let value = self.expr(value, depth + 1, 0);
        self.field(label, postfix_alias, (false, false), value, Vec::new())
    }

    /// A comprehension, each clause on a line of its own: Go copies the clauses' source
    /// positions, as written one per line. `rel` is the layout before the first.
    /// Go's exporter copies each clause's source position (`copyMeta`), and with it the
    /// layout before the clause.
    fn comprehension(
        &mut self,
        cs: &[Clause],
        rels: &[cuecue_syntax::RelPos],
        body: &Expr,
        fallback: Option<&Expr>,
        depth: usize,
    ) -> NodeId {
        let mut clauses = Vec::new();
        for (i, c) in cs.iter().enumerate() {
            let pos = Pos::rel_only(rels.get(i).map_or(RelPos::Newline, |&r| r.into()));
            let n = match c {
                Clause::For { key, value, source } => {
                    let key = key.as_ref().map(|k| self.ident(k));
                    let value = self.ident(value);
                    let source = self.expr(source, depth, 0);
                    self.t.push(Node::For {
                        pos,
                        key,
                        value,
                        source,
                    })
                }
                Clause::If(e) => {
                    let cond = self.expr(e, depth, 0);
                    self.t.push(Node::If { pos, cond })
                }
                Clause::Try(binding) => {
                    let (ident, expr) = binding
                        .as_ref()
                        .map(|(name, x)| (self.ident(name), self.expr(x, depth, 0)))
                        .unzip();
                    self.t.push(Node::Try { pos, ident, expr })
                }
                Clause::Let { name, value } => {
                    let ident = self.ident(name);
                    let expr = self.expr(value, depth, 0);
                    self.t.push(Node::Let { pos, ident, expr })
                }
                _ => continue,
            };
            clauses.push(n);
        }
        let value = self.expr(body, depth, 0);
        let fallback = fallback.map(|fb| {
            let body = self.expr(fb, depth, 0);
            self.t.push(Node::Fallback {
                pos: Pos::NONE,
                body,
            })
        });
        self.t.push(Node::Comprehension {
            clauses,
            value,
            fallback,
        })
    }

    /// An import path's package name (`mod.test/a/pkg:x` is `x`), or `alias` as written.
    fn import(&mut self, path: &str, alias: Option<&str>) -> NodeId {
        let spec = (path.to_owned(), alias.map(str::to_owned));
        if !self.imports.contains(&spec) {
            self.imports.push(spec);
        }
        if let Some(a) = alias {
            return self.ident(a);
        }
        self.ident(&cuecue_syntax::scope::import_qualifier(path))
    }

    /// A function literal from its source, formatted (`format.Node`) and re-parsed as Go's
    /// `reparseFunc` does.
    fn func(&mut self, src: &str) -> NodeId {
        let version = self.opts.language_version.clone();
        let src = format_func(src);
        let Ok((from, root)) = cuecue_format::generated_tree(&src, version.as_deref()) else {
            return self.ident("_");
        };
        let x = match from.node(root) {
            Node::File { decls } => match decls.as_slice() {
                [d] => match from.node(*d) {
                    Node::Embed { expr } => Some(*expr),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        match x {
            Some(x) => self.t.copy_from(&from, x),
            None => self.ident("_"),
        }
    }

    /// `e` as CUE syntax; `outer` is the precedence of the enclosing operator.
    fn expr(&mut self, e: &Expr, depth: usize, outer: u8) -> NodeId {
        cuecue_eval::grow_stack(|| self.expr_inner(e, depth, outer))
    }

    fn bin(&mut self, op: &str, xs: &[&Expr], depth: usize, outer: u8) -> NodeId {
        let prec = precedence(op);
        let mut acc: Option<NodeId> = None;
        for x in xs {
            // The formatter needs the operand tree to detect adjacent
            // operators before it adds parentheses for precedence.
            let y = self.expr(x, depth, 0);
            acc = Some(match acc {
                Some(a) => self.binary(op_token(op), a, y),
                None => y,
            });
        }
        let n = acc.unwrap_or_else(|| self.ident("_"));
        if prec < outer { self.paren(n) } else { n }
    }

    #[allow(clippy::too_many_lines)] // one arm per kind of expression
    fn expr_inner(&mut self, e: &Expr, depth: usize, outer: u8) -> NodeId {
        match e {
            Expr::Bottom => self.bottom(None),
            Expr::Error(msg) => self.bottom(Some(msg)),
            Expr::Null => self.lit(T::Null, "null"),
            Expr::Bool(true) => self.lit(T::True, "true"),
            Expr::Bool(false) => self.lit(T::False, "false"),
            Expr::Num(n) => {
                let s = n.to_cue();
                self.lit(lit_kind(&s), &s)
            }
            Expr::NumText(_, t) | Expr::LitText(t) => self.lit(lit_kind(t), t),
            Expr::String(s) => {
                let s = string(s, depth, &self.opts.indent);
                self.lit(T::String, &s)
            }
            Expr::Bytes(b) => {
                let s = bytes(b, depth, &self.opts.indent);
                self.lit(T::String, &s)
            }
            Expr::Kind(k) => {
                let k = kind(*k);
                let mut acc: Option<NodeId> = None;
                for name in k.split(" | ") {
                    let n = self.ident(name);
                    // Go's `basicType`: a single predeclared type may be shadowed by a field.
                    if !k.contains('|')
                        && matches!(
                            name,
                            "bool" | "string" | "bytes" | "int" | "float" | "number"
                        )
                    {
                        self.link(n, None);
                    }
                    acc = Some(match acc {
                        Some(a) => self.binary(T::Or, a, n),
                        None => n,
                    });
                }
                let n = acc.unwrap_or_else(|| self.ident("_"));
                if k.contains('|') && outer > 1 {
                    self.paren(n)
                } else {
                    n
                }
            }
            Expr::Type(t) => self.ident(t),
            Expr::Interpolation {
                parts,
                exprs,
                bytes,
            } => {
                let q = if *bytes { '\'' } else { '"' };
                let mut elts = Vec::new();
                for (i, part) in parts.iter().enumerate() {
                    let mut s = String::new();
                    s.push(if i == 0 { q } else { ')' });
                    cuecue_syntax::literal::append_escaped(&mut s, part);
                    if exprs.get(i).is_some() {
                        s.push_str("\\(");
                    } else {
                        s.push(q);
                    }
                    elts.push(self.lit(T::String, &s));
                    if let Some(x) = exprs.get(i) {
                        elts.push(self.expr(x, depth, 0));
                    }
                }
                self.t.push(Node::Interpolation { elts })
            }
            Expr::Struct(ds) => {
                let elts = self.decls(ds, depth + 1);
                self.strukt(elts)
            }
            Expr::List { elems, rest } => {
                let d = depth + 1;
                let mut elts = Vec::new();
                for el in elems {
                    let n = match el {
                        Elem::Expr(x) => self.expr(x, d, 0),
                        Elem::Comprehension {
                            clauses,
                            rels,
                            body,
                            ..
                        } => self.comprehension(clauses, rels, body, None, d),
                        _ => self.ident("_"),
                    };
                    elts.push(n);
                }
                if let Some(r) = rest {
                    let ty = r.as_ref().map(|t| self.expr(t, depth, 8));
                    elts.push(self.t.push(Node::Ellipsis { pos: Pos::NONE, ty }));
                }
                self.t.push(Node::List {
                    hash: Pos::NONE,
                    lbrack: Pos::NONE,
                    elts,
                    rbrack: Pos::NONE,
                })
            }
            Expr::Ident(n) => {
                let i = self.ident(n);
                if n == "self" {
                    self.link(i, None);
                }
                i
            }
            Expr::Ref(n, r) => {
                let i = self.ident(n);
                self.link(i, Some(*r));
                i
            }
            Expr::Import(path) => self.import(path, None),
            Expr::ImportAs(path, alias) => self.import(path, Some(alias)),
            Expr::Builtin(name) => {
                if let Some((path, f)) = name.rsplit_once('.') {
                    let x = self.import(path, None);
                    let sel = self.ident(f);
                    self.t.push(Node::Selector { x, sel })
                } else {
                    if self
                        .scope
                        .as_ref()
                        .is_some_and(|names| names.contains(name))
                    {
                        return self.ident(&format!("__{name}"));
                    }
                    let i = self.ident(name);
                    self.link(i, None);
                    i
                }
            }
            Expr::Selector(x, sel) => {
                let x = self.expr(x, depth, 8);
                let sel = self.label(sel);
                self.t.push(Node::Selector { x, sel })
            }
            Expr::Index(x, i) => {
                let x = self.expr(x, depth, 8);
                let index = self.expr(i, depth, 0);
                self.t.push(Node::Index {
                    x,
                    lbrack: Pos::NONE,
                    index,
                    rbrack: Pos::NONE,
                })
            }
            Expr::Slice(x, lo, hi) => {
                let x = self.expr(x, depth, 8);
                let low = lo.as_ref().map(|lo| self.expr(lo, depth, 0));
                let high = hi.as_ref().map(|hi| self.expr(hi, depth, 0));
                self.t.push(Node::Slice {
                    x,
                    lbrack: Pos::NONE,
                    low,
                    high,
                    rbrack: Pos::NONE,
                })
            }
            Expr::Call(f, args) => {
                let fun = self.expr(f, depth, 8);
                let args: Vec<NodeId> = args.iter().map(|a| self.expr(a, depth, 0)).collect();
                let labels = vec![None; args.len()];
                self.t.push(Node::Call {
                    fun,
                    lparen: Pos::NONE,
                    args,
                    labels,
                    ellipsis: Pos::NONE,
                    rparen: Pos::NONE,
                })
            }
            Expr::Unary(op, x) | Expr::Bound(op, x) => {
                let x = self.expr(x, depth, 8);
                self.unary(op_token(op), x)
            }
            Expr::Binary(op, x, y) => self.bin(op, &[x, y], depth, outer),
            Expr::And(xs) => self.bin("&", &xs.iter().collect::<Vec<_>>(), depth, outer),
            Expr::Or(xs) => {
                let mut acc: Option<NodeId> = None;
                for (x, def) in xs {
                    let y = if *def {
                        // Let the formatter add parentheses for precedence so it can
                        // move a trailing line comment past the following operator.
                        let x = self.expr(x, depth, 0);
                        self.unary(T::Mul, x)
                    } else {
                        self.expr(x, depth, 1)
                    };
                    acc = Some(match acc {
                        Some(a) => self.binary(T::Or, a, y),
                        None => y,
                    });
                }
                let n = acc.unwrap_or_else(|| self.ident("_"));
                if outer > 1 { self.paren(n) } else { n }
            }
            Expr::Optional(x) => {
                let x = self.expr(x, depth, 8);
                self.t.push(Node::Postfix {
                    x,
                    op: T::Option,
                    pos: Pos::NONE,
                })
            }
            Expr::Open(x) => {
                let x = self.expr(x, depth, 8);
                self.t.push(Node::Postfix {
                    x,
                    op: T::Ellipsis,
                    pos: Pos::NONE,
                })
            }
            // The source of a function literal, formatted and re-parsed as Go's `reparseFunc`.
            Expr::Func(src) => self.func(src),
            Expr::Alias(name, x) => {
                let ident = self.ident(name);
                let expr = self.expr(x, depth, outer);
                self.t.push(Node::Alias { ident, expr })
            }
            // `Expr::Top` and kinds of expressions added later.
            _ => self.ident("_"),
        }
    }
}

/// A kind as a CUE expression (`int`, `int | string`, `_`).
fn kind(k: Kind) -> String {
    if k == Kind::BOTTOM {
        return "_".into();
    }
    k.name()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .replace('|', " | ")
}

/// Whether aliases of `v`'s output print in the postfix form (`a~(X)`) rather than as `X=`
/// (Go's `newExporter`): the target language version has `aliasv2`, or an experiment
/// carried into the output enables it. Without a package clause in the output, the
/// experiments of `v`'s files are carried, as their attributes go first in it, where
/// they are file attributes (Go's `carriedExperiments`); one invalid at the target
/// version is left out. A version named rather than numbered (`latest`) is the latest.
fn postfix_aliases(ctx: &Context, v: Value, opts: &PrintOptions) -> bool {
    let version = (opts.language_version.as_deref())
        .filter(|v| v.starts_with('v'))
        .unwrap_or("");
    let (mut carried, package) = if opts.attributes {
        ctx.file_experiments(v)
    } else {
        (Vec::new(), false)
    };
    if opts.schema && package {
        carried.clear();
    }
    carried.retain(|e| FileExperiments::new(version, &[e]).is_ok());
    let carried: Vec<&str> = carried.iter().map(String::as_str).collect();
    FileExperiments::new(version, &carried).is_ok_and(|e| e.alias_v2)
}

fn string(s: &str, depth: usize, unit: &str) -> String {
    cuecue_syntax::literal::quote_indented(
        s,
        cuecue_syntax::literal::Form {
            optional_tabs: Some(depth + 1),
            hashes: true,
        },
        unit,
    )
}

fn bytes(b: &[u8], depth: usize, unit: &str) -> String {
    cuecue_syntax::literal::quote_bytes(b, Some(&unit.repeat(depth + 1)))
}

/// The function literal `src` formatted (Go's `format.Node` in `reparseFunc`), parsed as
/// the sole embedding of a file with the functions experiment, as Go re-parses it.
fn format_func(src: &str) -> String {
    const HEAD: &str = "@experiment(functions)\n\n";
    let opts = cuecue_format::FormatOptions::default();
    match cuecue_format::format_source(&format!("{HEAD}{src}"), &opts) {
        Ok(s) => s
            .strip_prefix(HEAD)
            .map_or_else(|| src.to_owned(), |s| s.trim_end().to_owned()),
        Err(_) => src.to_owned(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    fn eval(src: &str) -> String {
        let mut ctx = crate::Context::new();
        let v = ctx.compile_str("x.cue", src).unwrap();
        let opts = crate::PrintOptions {
            optional: true,
            ..crate::PrintOptions::default()
        };
        ctx.print(v, &opts)
    }

    /// Values as deep as Go's parser accepts print (`cue eval`, `cue def`) and find their
    /// YAML tags on a 2 MiB thread: a 12,000-field chain and 9,990 nested structs.
    #[test]
    fn deep_values_print() {
        let h = std::thread::spawn(|| {
            for src in [
                format!("x: {}1\n", "a: ".repeat(12_000)),
                format!("x: {}1{}\n", "{a: ".repeat(9_990), "}".repeat(9_990)),
            ] {
                let mut ctx = crate::Context::new();
                let v = ctx.compile_str("x.cue", &src).unwrap();
                let def = crate::PrintOptions {
                    schema: true,
                    ..crate::PrintOptions::default()
                };
                assert!(ctx.print(v, &def).ends_with("1\n"));
                let e = ctx.export(v).unwrap();
                assert_eq!(ctx.yaml_tags(v, &e).unwrap(), Vec::new());
            }
        });
        assert!(h.join().is_ok());
    }

    /// Go's encoder simplifies (`cue def`): `[string]: _` folds into `...`.
    #[test]
    fn simplify_folds_top_patterns() {
        let mut ctx = crate::Context::new();
        let v = ctx
            .compile_str("x.cue", "#A: {\n\tx: int\n\t[string]: _\n}\n")
            .unwrap();
        let def = crate::PrintOptions {
            schema: true,
            indent: "\t".into(),
            simplify: true,
            ..crate::PrintOptions::default()
        };
        assert_eq!(ctx.print(v, &def), "#A: {\n\tx: int\n\t...\n}\n");
    }

    #[test]
    fn optional_fields_in_error_print_their_conjuncts() {
        let out = eval("Foo: {foo?: Foo, bar: string}\n");
        assert!(out.contains("foo?: Foo"), "{out}");
        let out = eval("a: {b?: int & string, c: 1}\n");
        assert!(out.contains("b?: int & string"), "{out}");
    }

    #[test]
    fn bytes_quote_as_go() {
        assert_eq!(
            super::bytes("Hello, 世界".as_bytes(), 0, "\t"),
            "'Hello, 世界'"
        );
        assert_eq!(super::bytes(b"\xff\x00'x\\", 0, "\t"), r"'\xff\x00\'x\\'");
        assert_eq!(
            super::bytes(b"l1\n\xfe '''#", 0, "\t"),
            "##'''\n\tl1\n\t\\##xfe '''#\n\t'''##"
        );
    }

    #[test]
    fn declaration_attributes_keep_their_doc_comment() {
        let mut ctx = crate::Context::new();
        let src = "x: {\n\t// doc\n\t@bar(y)\n\tz: 1\n}\n";
        let v = ctx.compile_str("x.cue", src).unwrap();
        let opts = crate::PrintOptions {
            schema: true,
            docs: true,
            attributes: true,
            indent: "\t".into(),
            ..crate::PrintOptions::default()
        };
        let out = ctx.print(v, &opts);
        assert!(out.contains("\t// doc\n\t@bar(y)\n\tz: 1"), "{out}");
    }

    #[test]
    fn def_splices_a_file_too_complex_to_merge() {
        // Go's `isComplexStruct` file: its declarations print as written, an alias by its
        // own name.
        let mut ctx = crate::Context::new();
        let src = "@version(v0.17.0)\n\n[=~\"^x\"]: int\nk: Y={c: 1, d: Y.c}\nq: [string]: {r: 1}\nq: t: {}\n";
        let v = ctx.compile_str("x.cue", src).unwrap();
        let opts = crate::PrintOptions {
            schema: true,
            hidden: true,
            indent: "\t".into(),
            ..crate::PrintOptions::default()
        };
        assert_eq!(
            ctx.print(v, &opts),
            "[=~\"^x\"]: int\nk: {\n\tlet Y = self\n\tc: 1\n\td: Y.c\n}\nq: [string]: r: 1\nq: t: {}\n"
        );
    }

    #[test]
    fn def_binds_aliases_for_the_target_version() {
        // The field alias makes the file too complex to merge: aliases keep their names.
        // (Go's v0.17.0 output also hoists `_alias` into a `let`: astutil.Sanitize.)
        let mut ctx = crate::Context::new();
        let src =
            "@version(v0.17.0)\n\n_alias: X={a: 1, b: X.a}\nout: _alias.b\nF=g: {a: 2}\nh: F.a\n";
        let v = ctx.compile_str("x.cue", src).unwrap();
        let mut opts = crate::PrintOptions {
            schema: true,
            hidden: true,
            indent: "\t".into(),
            ..crate::PrintOptions::default()
        };
        assert_eq!(
            ctx.print(v, &opts),
            "_alias: {\n\tlet X = self\n\ta: 1\n\tb: X.a\n}\nout: _alias.b\ng~(F): a: 2\nh: F.a\n"
        );
        opts.language_version = Some("v0.17.0".into());
        assert_eq!(
            ctx.print(v, &opts),
            "_alias: X={\n\ta: 1\n\tb: X.a\n}\nout: _alias.b\nF=g: a: 2\nh: F.a\n"
        );
    }

    #[test]
    fn def_keeps_string_literals_as_written() {
        let mut ctx = crate::Context::new();
        let src = "a: \"x\\n\"\nb: \"y\" + \"\\n\"\nc: {d: 'e'}\n";
        let v = ctx.compile_str("x.cue", src).unwrap();
        let opts = crate::PrintOptions {
            schema: true,
            indent: "\t".into(),
            ..crate::PrintOptions::default()
        };
        let out = ctx.print(v, &opts);
        assert_eq!(out, "a: \"x\\n\"\nb: \"\"\"\n\ty\n\n\t\"\"\"\nc: d: 'e'\n");
    }

    #[test]
    fn unresolved_struct_disjunction_prints_its_arms() {
        let out = eval("d: {x: 1 | 2} & ({x: 1} | {x: 2, y: 3})\n");
        assert!(out.starts_with("d: {x: 1} | {"), "{out}");
    }

    #[test]
    fn deep_nesting_prints_in_linear_time() {
        // Each level tries a one-line layout and breaks: exponential if redone per level.
        let n = 40;
        let deep = |open: &str, end: &str| format!("{}{end}{}", open.repeat(n), "}".repeat(n));
        let src = format!(
            "a: {}\nb: {}\n#c: {}\n",
            deep("{x: ", "{p: 1, q: [1, 2]}"),
            deep("[\"0123456789\", ", "\"x\"").replace('}', "]"),
            deep("{y: ", "{p: int, q: int}"),
        );
        let out = eval(&src);
        assert!(out.contains("p: 1") && out.contains("\"x\""), "{out}");
        let mut ctx = crate::Context::new();
        let v = ctx.compile_str("x.cue", &src).unwrap();
        let opts = crate::PrintOptions {
            schema: true,
            ..crate::PrintOptions::default()
        };
        assert!(ctx.print(v, &opts).contains("p: int"));
    }
}
