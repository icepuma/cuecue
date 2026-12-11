//! Printing values as CUE syntax, like `cue eval` and `cue export --out cue`.
//!
//! The value is written as CUE text from the introspection API (fields, defaults, literals,
//! bounds, validators) and laid out by `cuecue-format` as a tree without positions, the one
//! Go's export builds ([`cuecue_format::generated_tree`]): the text fixes the syntax, the
//! formatter the layout.
// ponytail: builds text and re-parses it rather than a `cuecue_format::Tree`; one extra parse.

use std::collections::HashMap;
use std::fmt::Write as _;

use cuecue_eval::{Clause, Decl, Elem, Expr, Kind, LinkTarget, Literal};
use cuecue_format::{FormatError, Node, NodeId, Tree};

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
            indent: "    ".into(),
            inline_imports: false,
            compact: false,
            language_version: None,
            simplify: false,
        }
    }
}

struct Printer<'a> {
    ctx: &'a mut Context,
    opts: &'a PrintOptions,
    /// In `cue eval` of a value that is not a package root, the pivot its incomplete values
    /// are exported under (Go's `initPivot` in `Profile.Vertex`).
    pivot: Option<cuecue_eval::PivotSession>,
    out: String,
    /// Import paths in order of first use.
    imports: Vec<String>,
    /// Where the linked references, fields and predeclared identifiers of `cue def`'s file
    /// start in `out`.
    marks: Vec<(usize, Mark)>,
    links: Vec<(u32, LinkTarget)>,
    /// The file of `cue def` is being printed: its references are linked.
    linking: bool,
    /// Where the keywords written as identifiers start in `out` (see [`Printer::name`]).
    keywords: Vec<usize>,
    /// Layouts being tried (a one-line struct or list) that may be rendered again.
    trying: u32,
    /// While `trying`: values rendered at a depth and column, so that rendering a
    /// layout again costs no more than the first time, at any level of nesting.
    rendered: HashMap<(Value, usize, usize), String>,
    /// A position in `out` with the display width of its line so far.
    col: (usize, usize),
}

/// What a keyword written as an identifier starts with (see [`Printer::name`]).
const KEYWORD: &str = "_k";

/// The text of [`Context::print`] before layout.
#[derive(Debug)]
struct Raw {
    src: String,
    marks: Vec<(u32, Mark)>,
    links: Vec<(u32, LinkTarget)>,
    /// Offsets in `src` of the keywords written as identifiers.
    keywords: Vec<u32>,
}

impl Raw {
    /// The tree of the text, with the keywords restored and the positions dropped.
    fn tree(&self, version: Option<&str>) -> Result<(Tree<'_>, NodeId), FormatError> {
        let (mut tree, root) = cuecue_format::generated_tree(&self.src, version)?;
        if !self.keywords.is_empty() {
            for i in 0..tree.len() {
                #[allow(clippy::cast_possible_truncation)]
                let id = NodeId(i as u32);
                if let Node::Ident { pos, name } = *tree.node(id)
                    && pos.offset().is_some_and(|o| self.keywords.contains(&o))
                {
                    let k = tree.text(name)[KEYWORD.len()..].to_owned();
                    let s = tree.intern(&k);
                    if let Node::Ident { name, .. } = tree.node_mut(id) {
                        *name = s;
                    }
                }
            }
        }
        Ok((tree, root))
    }

    /// The text with the keywords restored.
    fn text(&self) -> String {
        let mut out = self.src.clone();
        for &k in self.keywords.iter().rev() {
            let k = k as usize;
            out.replace_range(k..k + KEYWORD.len(), "");
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Ref(u32),
    Field(u32),
    Predeclared,
}

/// [`Context::print`]'s CUE text before layout, with what its references point at (see
/// [`DefOutput::tree`]).
#[derive(Debug)]
pub struct DefOutput {
    raw: Raw,
    version: Option<String>,
    /// Offsets in the text of the reference identifiers and their targets: a field (its
    /// label) and whether its value, or `None` for a predeclared identifier.
    links: Vec<(u32, Option<(u32, bool)>)>,
}

/// [`DefOutput::tree`]: the tree, its root, and each linked identifier with its target.
pub type LinkedTree<'a> = (Tree<'a>, NodeId, Vec<(NodeId, NodeId)>);

impl DefOutput {
    /// The [`DefOutput::tree`] link target of a predeclared identifier (Go's
    /// `ast.NewPredeclared`).
    pub const PREDECLARED: NodeId = NodeId(u32::MAX);

    /// The CUE text, laid out as [`Context::print`] prints it once the tree is printed.
    pub fn source(&self) -> String {
        self.raw.text()
    }

    /// The output as a tree without positions, as Go's exporter builds it: printed with
    /// [`cuecue_format::print`] it is [`Context::print`]'s text. With it, each linked
    /// reference identifier and its target (Go's `ast.Ident.Node`, set for
    /// `astutil.Sanitize`): the value of the field the reference resolves to, the field of
    /// an alias, or [`DefOutput::PREDECLARED`].
    ///
    /// # Errors
    /// [`FormatError::Syntax`] if the text does not parse (a bug).
    pub fn tree(&self) -> Result<LinkedTree<'_>, FormatError> {
        let (mut tree, root) = self.raw.tree(self.version.as_deref())?;
        let mut idents = std::collections::HashMap::new();
        let mut fields = std::collections::HashMap::new();
        for i in 0..tree.len() {
            #[allow(clippy::cast_possible_truncation)]
            let id = NodeId(i as u32);
            let Some(at) = tree.pos(id).offset() else {
                continue;
            };
            match tree.node(id) {
                Node::Ident { .. } => {
                    idents.entry(at).or_insert(id);
                }
                Node::Field(f) => {
                    fields.entry(at).or_insert((id, f.value));
                }
                _ => {}
            }
        }
        let links = (self.links.iter())
            .filter_map(|&(at, to)| {
                let ident = *idents.get(&at)?;
                let to = match to {
                    None => Self::PREDECLARED,
                    Some((f, value)) => {
                        let (field, v) = *fields.get(&f)?;
                        if value { v? } else { field }
                    }
                };
                Some((ident, to))
            })
            .collect();
        cuecue_format::unposition(&mut tree);
        Ok((tree, root, links))
    }
}

impl Context {
    /// Prints `v` as CUE: the fields of a struct as a file body, any other value as an
    /// expression. Defaults are applied and closed lists print without `...`, as `cue eval`
    /// does.
    pub fn print(&mut self, v: Value, opts: &PrintOptions) -> String {
        let raw = self.print_src(v, opts);
        if opts.compact {
            return raw.text();
        }
        let fo = cuecue_format::FormatOptions {
            indent: opts.indent.clone(),
            simplify: opts.simplify,
            ..cuecue_format::FormatOptions::default()
        };
        match raw.tree(opts.language_version.as_deref()) {
            Ok((mut tree, root)) => {
                cuecue_format::unposition(&mut tree);
                cuecue_format::print(&mut tree, root, &fo)
            }
            Err(_) => raw.text(),
        }
    }

    /// [`Context::print`] as the text before layout, with what the references of `cue
    /// def`'s file (with [`PrintOptions::schema`]) point at, as Go's exporter links them.
    pub fn print_linked(&mut self, v: Value, opts: &PrintOptions) -> DefOutput {
        let mut raw = self.print_src(v, opts);
        let marks = std::mem::take(&mut raw.marks);
        let at = |o: u32| o;
        let fields: std::collections::HashMap<u32, u32> = (marks.iter())
            .filter_map(|&(o, m)| match m {
                Mark::Field(f) => Some((f, o)),
                _ => None,
            })
            .collect();
        let target: std::collections::HashMap<u32, LinkTarget> =
            std::mem::take(&mut raw.links).into_iter().collect();
        let links = (marks.iter())
            .filter_map(|&(o, m)| match m {
                Mark::Predeclared => Some((at(o), None)),
                Mark::Ref(r) => {
                    let (f, value) = match *target.get(&r)? {
                        LinkTarget::Value(f) => (f, true),
                        LinkTarget::Field(f) => (f, false),
                        _ => return None,
                    };
                    Some((at(o), Some((at(*fields.get(&f)?), value))))
                }
                Mark::Field(_) => None,
            })
            .collect();
        DefOutput {
            raw,
            version: opts.language_version.clone(),
            links,
        }
    }

    fn print_src(&mut self, v: Value, opts: &PrintOptions) -> Raw {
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
        let mut p = Printer {
            ctx: self,
            opts,
            pivot: None,
            out: String::new(),
            imports: Vec::new(),
            marks: Vec::new(),
            links: Vec::new(),
            linking: false,
            keywords: Vec::new(),
            trying: 0,
            rendered: HashMap::new(),
            col: (0, 0),
        };
        if opts.schema {
            p.file(v);
        } else {
            let v = p.resolve(v);
            if let Some(m) = p.missing(v) {
                let _ = write!(p.out, "_|_ // {m}");
            } else if p.ctx.is_incomplete(v) {
                p.file(v);
            } else if p.ctx.list_info(v).is_none()
                && p.ctx.literal(v).is_none()
                && !p.is_struct(v)
                && matches!(p.ctx.incomplete_kind(v), Kind::BOTTOM | Kind::TOP)
            {
                // An incomplete value prints as written, like Go's fallback to expressions.
                p.file(v);
            } else {
                let postfix = p.postfix_aliases();
                p.pivot = p.ctx.rt.eval_pivot(v.0, opts.inline_imports, postfix);
                if p.pivot.is_some() {
                    // The first pass counts the references leaving `v`.
                    p.data(v);
                    p.out.clear();
                    p.imports.clear();
                    p.marks.clear();
                    p.keywords.clear();
                    p.rendered.clear();
                    p.col = (0, 0);
                    if let Some(s) = &mut p.pivot {
                        p.ctx.rt.pivot_counted(s);
                    }
                }
                p.data(v);
                if let Some(mut s) = p.pivot.take() {
                    let lets = p.ctx.rt.pivot_lets(&mut s);
                    p.lets(lets);
                }
            }
        }
        p.out.push('\n');
        let mut src = String::new();
        match p.imports.len() {
            0 => {}
            1 => {
                let _ = writeln!(
                    src,
                    "import {}\n",
                    p.imports.first().map_or("", String::as_str)
                );
            }
            _ => {
                src.push_str("import (\n");
                for i in &p.imports {
                    let _ = writeln!(src, "\t{i}");
                }
                src.push_str(")\n\n");
            }
        }
        let at = |o: usize| u32::try_from(o + src.len()).unwrap_or(u32::MAX);
        let marks = p.marks.iter().map(|&(o, m)| (at(o), m)).collect();
        let keywords = p.keywords.iter().map(|&o| at(o)).collect();
        src.push_str(&p.out);
        Raw {
            src,
            marks,
            links: p.links,
            keywords,
        }
    }
}

impl Printer<'_> {
    /// `v` as `cue def` prints it, with the `let`s hoisted for references that leave it.
    fn file(&mut self, v: Value) {
        let postfix = self.postfix_aliases();
        let (ds, lets, links) = if self.opts.schema {
            self.ctx
                .def_file_links(v, self.opts.inline_imports, postfix)
        } else {
            self.ctx
                .eval_file_links(v, self.opts.inline_imports, postfix)
        };
        self.links = links;
        self.linking = self.opts.schema;
        match ds.as_slice() {
            // `cue eval` prints expressions as they are, without `def`'s `_#def` wrapper.
            [Decl::Embed(Expr::Ident(n)), Decl::Field { value, .. }]
                if !self.opts.schema && n == "_#def" =>
            {
                match value {
                    Expr::Struct(ds) => self.decls(ds, 0),
                    e => self.expr(e, 0, 0),
                }
            }
            _ => self.decls(&ds, 0),
        }
        self.lets(lets);
        self.linking = false;
    }

    /// In `cue eval`, a value that is not written as an expression.
    fn data(&mut self, v: Value) {
        if self.is_struct(v) {
            self.fields(v, 0);
        } else {
            self.value(v, 0);
        }
    }

    /// The `let`s hoisted for references that leave the value (Go's `completePivot`).
    fn lets(&mut self, lets: Vec<cuecue_eval::Hoisted>) {
        for h in lets {
            self.out.push_str("\n\n//cue:path: ");
            if let Some(k) = &h.pkg {
                let path = self.ctx.import_path(k).to_owned();
                if path.contains(['.', '/', ':']) {
                    let _ = write!(self.out, "{path:?}");
                } else {
                    self.out.push_str(&path);
                }
                if !h.path.is_empty() {
                    self.out.push('.');
                }
            }
            self.out.push_str(&h.path);
            self.out.push_str("\nlet ");
            self.name(&h.name);
            self.out.push_str(" = ");
            self.expr(&h.value, 0, 0);
        }
    }

    /// Writes the identifier `n`. In `cue def`'s file, a keyword, which Go's exporter may
    /// bind (`let in = self`, `g~(for)`) before `astutil.Sanitize` renames it, is written
    /// after [`KEYWORD`] for the text to parse; [`Raw`] drops it again.
    fn name(&mut self, n: &str) {
        if self.linking
            && matches!(
                n,
                "if" | "else" | "for" | "in" | "let" | "try" | "fallback" | "otherwise" | "func"
            )
        {
            self.keywords.push(self.out.len());
            self.out.push_str(KEYWORD);
        }
        self.out.push_str(n);
    }

    fn mark(&mut self, m: Mark) {
        if self.linking {
            self.marks.push((self.out.len(), m));
        }
    }

    /// In `cue eval`, an incomplete value as written (Go's fallback to expressions).
    fn written(&mut self, v: Value, depth: usize) -> bool {
        // Go exports the conjuncts of an incomplete value (an `adt.Bottom` base); an
        // unresolved disjunction is a value (`{x: 1} | {x: 2, y: 3}`), printed arm by arm.
        if self.opts.schema || !self.ctx.is_incomplete(v) || self.ctx.disjunction(v).is_some() {
            return false;
        }
        let e = match &mut self.pivot {
            Some(s) => self.ctx.rt.leaf_syntax_in(s, v.0),
            None => {
                let postfix = self.postfix_aliases();
                self.ctx.leaf_syntax_for(v, postfix)
            }
        };
        self.expr(&e, depth, 0);
        true
    }

    /// Aliases print in the postfix form (`a~(X)`) for a target language version from
    /// v0.18.0 on, else as `X=` (Go's `aliasv2` experiment of the target version).
    fn postfix_aliases(&self) -> bool {
        self.opts
            .language_version
            .as_deref()
            .is_none_or(|v| version_at_least(v, (0, 18, 0)))
    }

    /// The default of a disjunction, else `v`.
    fn resolve(&mut self, v: Value) -> Value {
        if self.opts.schema {
            return v;
        }
        match self.ctx.disjunction(v) {
            Some(d) => d
                .default
                .and_then(|i| d.values.get(i).copied())
                .unwrap_or(v),
            None => v,
        }
    }

    /// With [`PrintOptions::errors`], the first error of a value that is an error itself.
    fn error(&mut self, v: Value) -> Option<String> {
        if !self.opts.errors || self.ctx.incomplete_kind(v) != Kind::BOTTOM {
            return None;
        }
        let e = self.ctx.validate(v, false).err()?;
        let d = e.diagnostics.into_iter().find(|d| !d.incomplete)?;
        Some(if d.path.is_empty() {
            d.msg
        } else {
            format!("{}: {}", d.path, d.msg)
        })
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
        self.ctx.list_info(v).is_none()
            && self.ctx.incomplete_kind(v) == Kind::STRUCT
            && self.ctx.disjunction(v).is_none()
    }

    fn shown(&mut self, v: Value) -> Vec<crate::Field> {
        let o = self.opts;
        self.ctx
            .fields(v)
            .into_iter()
            .filter(|f| {
                (o.hidden || !f.is_hidden())
                    && (o.optional || !f.optional)
                    && (o.definitions || !f.is_definition())
            })
            .collect()
    }

    /// A doc comment, each line followed by the indentation of the declaration it documents.
    fn doc_lines(&mut self, doc: &str, depth: usize) {
        for l in doc.lines() {
            if l.is_empty() {
                self.out.push_str("//\n");
            } else {
                let _ = writeln!(self.out, "// {l}");
            }
            self.indent(depth);
        }
    }

    fn indent(&mut self, depth: usize) {
        for _ in 0..depth {
            self.out.push('\t');
        }
    }

    /// The fields of struct `v`, one per line.
    fn fields(&mut self, v: Value, depth: usize) {
        let fs = self.shown(v);
        self.field_list(&fs, depth);
    }

    fn field_list(&mut self, fs: &[crate::Field], depth: usize) {
        // Folded single-field chains (`a: b: c: 1`) recurse here directly.
        cuecue_eval::grow_stack(|| self.field_list_inner(fs, depth));
    }

    fn field_list_inner(&mut self, fs: &[crate::Field], depth: usize) {
        for (i, f) in fs.iter().enumerate() {
            if i > 0 && self.opts.compact {
                self.out.push_str(", ");
            } else if i > 0 {
                self.out.push('\n');
                // A doc comment written after a blank line keeps it, as in Go.
                if self.opts.docs && f.doc.is_some() && f.section {
                    self.out.push('\n');
                }
                self.indent(depth);
            }
            if self.opts.docs
                && let Some(d) = &f.doc
            {
                for l in d.lines() {
                    if l.is_empty() {
                        self.out.push_str("//\n");
                    } else {
                        let _ = writeln!(self.out, "// {l}");
                    }
                    self.indent(depth);
                }
            }
            self.out.push_str(&f.selector);
            if f.optional {
                self.out.push('?');
            } else if f.required {
                self.out.push('!');
            }
            self.out.push_str(": ");
            let attrs = self.opts.attributes && !f.attrs.is_empty();
            let v = self.resolve(f.value);
            if let Some(e) = self.error(v) {
                let _ = write!(self.out, "_|_ // {e}");
                continue;
            }
            if !f.optional && self.written(v, depth) {
                continue;
            }
            // Go's export (`vertex`): an optional field in error, such as a structural cycle
            // (`foo?: Foo` in `Foo`), is shown as its conjuncts.
            if f.optional && !self.opts.schema && self.ctx.incomplete_kind(v) == Kind::BOTTOM {
                let mut es = self.ctx.syntax(v);
                let e = if es.len() == 1 {
                    es.remove(0)
                } else {
                    Expr::And(es)
                };
                self.expr(&e, depth, 0);
                continue;
            }
            if !attrs && self.is_struct(v) {
                let inner = self.shown(v);
                if let [g] = inner.as_slice()
                    && !(self.opts.docs && g.doc.is_some())
                {
                    self.field_list(&inner, depth);
                    continue;
                }
                self.strukt(&inner, depth);
            } else {
                self.value(v, depth);
            }
            if attrs {
                for a in &f.attrs {
                    let _ = write!(self.out, " @{}({})", a.name, a.body);
                }
            }
        }
    }

    /// A struct literal; a single field stays on one line when it fits.
    fn strukt(&mut self, fs: &[crate::Field], depth: usize) {
        if fs.is_empty() {
            self.out.push_str("{}");
            return;
        }
        if self.opts.compact {
            self.out.push('{');
            self.field_list(fs, depth + 1);
            self.out.push('}');
            return;
        }
        // Only a single field can stay on one line: rendering more to find out would be
        // thrown away, at every level of nesting.
        if fs.len() == 1 {
            self.try_layout(|p| {
                let mark = p.out.len();
                p.out.push('{');
                p.field_list(fs, depth + 1);
                p.out.push('}');
                if p.out[mark..].contains('\n') {
                    p.truncate(mark);
                    p.broken_struct(fs, depth);
                }
            });
        } else {
            self.broken_struct(fs, depth);
        }
    }

    fn broken_struct(&mut self, fs: &[crate::Field], depth: usize) {
        self.out.push_str("{\n");
        self.indent(depth + 1);
        self.field_list(fs, depth + 1);
        self.out.push('\n');
        self.indent(depth);
        self.out.push('}');
    }

    /// Renders a layout that may be thrown away and rendered again: the values rendered
    /// meanwhile are kept, as the second rendering meets them again.
    fn try_layout(&mut self, f: impl FnOnce(&mut Self)) {
        self.trying += 1;
        f(self);
        self.trying -= 1;
        if self.trying == 0 {
            self.rendered.clear();
        }
    }

    fn truncate(&mut self, at: usize) {
        self.out.truncate(at);
        self.marks.retain(|m| m.0 < at);
        self.keywords.retain(|&k| k < at);
        if self.col.0 > at {
            self.col = (0, 0);
        }
    }

    /// The display width of the current line.
    fn column(&mut self) -> usize {
        let (from, w) = self.col;
        let tail = &self.out[from..];
        let w = match tail.rfind('\n') {
            Some(i) => width(&tail[i + 1..]),
            None => w + width(tail),
        };
        self.col = (self.out.len(), w);
        w
    }

    fn value(&mut self, v: Value, depth: usize) {
        if self.trying == 0 {
            return cuecue_eval::grow_stack(|| self.value_inner(v, depth));
        }
        let key = (v, depth, self.column());
        if let Some(t) = self.rendered.get(&key) {
            self.out.push_str(t);
            return;
        }
        let mark = self.out.len();
        cuecue_eval::grow_stack(|| self.value_inner(v, depth));
        self.rendered.insert(key, self.out[mark..].to_owned());
    }

    #[allow(clippy::too_many_lines)] // one arm per kind of value
    fn value_inner(&mut self, v: Value, depth: usize) {
        let v = self.resolve(v);
        if self.written(v, depth) {
            return;
        }
        if let Some(d) = self.ctx.disjunction(v) {
            for (i, x) in d.values.into_iter().enumerate() {
                if i > 0 {
                    self.out.push_str(" | ");
                }
                if d.default == Some(i) && self.opts.schema {
                    self.out.push('*');
                }
                // A scalar arm with definitions beside it (`#D: int, #D | string`) is
                // laid out like a struct with an embedded value, as Go does.
                let fs = if self.is_struct(x) || self.ctx.list_info(x).is_some() {
                    Vec::new()
                } else {
                    self.shown(x)
                };
                if fs.is_empty() {
                    self.value(x, depth);
                } else {
                    self.out.push_str("{\n");
                    self.indent(depth + 1);
                    self.value(x, depth + 1);
                    self.out.push('\n');
                    self.indent(depth + 1);
                    self.field_list(&fs, depth + 1);
                    self.out.push('\n');
                    self.indent(depth);
                    self.out.push('}');
                }
            }
            return;
        }
        if let Some(open) = self.ctx.list_info(v) {
            let elems = self.ctx.fields(v);
            let rest = if open && self.opts.schema {
                let t = self.ctx.any_element(v).map(|t| {
                    let mut p = Printer {
                        ctx: &mut *self.ctx,
                        opts: self.opts,
                        pivot: None,
                        out: String::new(),
                        imports: Vec::new(),
                        marks: Vec::new(),
                        links: Vec::new(),
                        linking: false,
                        keywords: Vec::new(),
                        trying: 0,
                        rendered: HashMap::new(),
                        col: (0, 0),
                    };
                    p.value(t, depth);
                    for i in p.imports {
                        if !self.imports.contains(&i) {
                            self.imports.push(i);
                        }
                    }
                    p.out
                });
                Some(t.filter(|t| t != "_").unwrap_or_default())
            } else {
                None
            };
            self.try_layout(|p| {
                let mark = p.out.len();
                p.list(&elems, rest.as_deref(), depth, false);
                // Like Go's printer: a list that does not fit in the line width breaks.
                let line = &p.out[p.out[..mark].rfind('\n').map_or(0, |i| i + 1)..];
                if !line.contains('\n') && width(line) > 120 && !elems.is_empty() && !p.opts.compact
                {
                    p.truncate(mark);
                    p.list(&elems, rest.as_deref(), depth, true);
                }
            });
            return;
        }
        if self.is_struct(v) {
            let fs = self.shown(v);
            self.strukt(&fs, depth);
            return;
        }
        if let Some(l) = self.ctx.literal(v) {
            self.literal(&l, depth);
            return;
        }
        let e = self.ctx.scalar_syntax(v);
        self.expr(&e, depth, 0);
    }

    fn list(&mut self, elems: &[crate::Field], rest: Option<&str>, depth: usize, broken: bool) {
        // An erroneous element (`cue eval -i`) gets its own line and comment.
        if !broken && elems.iter().any(|e| self.error(e.value).is_some()) {
            return self.list(elems, rest, depth, true);
        }
        self.out.push('[');
        let d = depth + usize::from(broken);
        for (i, e) in elems.iter().enumerate() {
            if broken {
                self.out.push('\n');
                self.indent(d);
            } else if i > 0 {
                self.out.push_str(", ");
            }
            let x = self.resolve(e.value);
            if let Some(err) = self.error(x) {
                let _ = write!(self.out, "_|_, // {err}");
                continue;
            }
            if self.is_struct(x) {
                let fs = self.shown(x);
                self.strukt(&fs, d);
            } else if !self.opts.schema
                && self.ctx.literal(x).is_some()
                && let Some(t) = self.ctx.literal_text(e.value)
            {
                // Go's `extractBasic`: an element as written.
                self.out.push_str(&t);
            } else {
                self.value(x, d);
            }
            if broken {
                self.out.push(',');
            }
        }
        if let Some(r) = rest {
            if broken {
                self.out.push('\n');
                self.indent(d);
            } else if !elems.is_empty() {
                self.out.push_str(", ");
            }
            self.out.push_str("...");
            self.out.push_str(r);
        }
        if broken {
            self.out.push('\n');
            self.indent(depth);
        }
        self.out.push(']');
    }

    fn literal(&mut self, l: &Literal, depth: usize) {
        match l {
            Literal::Null => self.out.push_str("null"),
            Literal::Bool(b) => self.out.push_str(if *b { "true" } else { "false" }),
            Literal::Num(n) => self.out.push_str(&n.to_cue()),
            Literal::String(s) => {
                let s = string(s, depth, &self.opts.indent);
                self.out.push_str(&s);
            }
            Literal::Bytes(b) => {
                let s = bytes(b, depth, &self.opts.indent);
                self.out.push_str(&s);
            }
        }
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
    /// Struct declarations, one per line (`cue def`).
    fn decls(&mut self, ds: &[Decl], depth: usize) {
        let mut blank = false;
        let mut first = true;
        for d in ds {
            if matches!(d, Decl::Blank) {
                blank = true;
                continue;
            }
            if !first && self.opts.compact {
                self.out.push_str(", ");
            } else if !first {
                self.newline();
                // The blank line is the doc comment's (or the comprehension's) in Go.
                if blank && (self.opts.docs || matches!(d, Decl::Comprehension { .. })) {
                    self.out.push('\n');
                }
                self.indent(depth);
            }
            (blank, first) = (false, false);
            self.decl(d, depth);
        }
    }

    fn decl(&mut self, d: &Decl, depth: usize) {
        // Chained fields (`a: b: 1`) recurse through `field_value` without `expr`.
        cuecue_eval::grow_stack(|| self.decl_inner(d, depth));
    }

    fn decl_inner(&mut self, d: &Decl, depth: usize) {
        match d {
            Decl::Field {
                label,
                alias,
                optional,
                required,
                value,
                doc,
                attrs,
                link,
            } => {
                if self.opts.docs
                    && let Some(doc) = doc
                {
                    self.doc_lines(doc, depth);
                }
                if let Some(l) = link {
                    self.mark(Mark::Field(*l));
                }
                let postfix = self.postfix_aliases();
                if let Some(a) = alias
                    && !postfix
                {
                    self.name(a);
                    self.out.push('=');
                }
                self.out.push_str(label);
                if let Some(a) = alias
                    && postfix
                {
                    self.out.push_str("~(");
                    self.name(a);
                    self.out.push(')');
                }
                self.out.push_str(match (optional, required) {
                    (true, _) => "?",
                    (_, true) => "!",
                    _ => "",
                });
                self.out.push_str(": ");
                self.field_value(value, depth, self.opts.attributes && !attrs.is_empty());
                if self.opts.attributes {
                    for a in attrs {
                        let _ = write!(self.out, " @{}({})", a.name, a.body);
                    }
                }
            }
            Decl::Dynamic {
                key,
                optional,
                required,
                value,
            } => {
                if matches!(key, Expr::Interpolation { .. }) {
                    self.expr(key, depth, 0);
                } else {
                    self.out.push('(');
                    self.expr(key, depth, 0);
                    self.out.push(')');
                }
                self.out.push_str(match (optional, required) {
                    (true, _) => "?",
                    (_, true) => "!",
                    _ => "",
                });
                self.out.push_str(": ");
                self.expr(value, depth, 0);
            }
            Decl::Pattern { .. } => self.pattern(d, depth),
            Decl::Ellipsis => self.out.push_str("..."),
            Decl::Embed(e) => self.expr(e, depth, 0),
            Decl::Attr { attr, doc } => {
                if self.opts.docs
                    && let Some(doc) = doc
                {
                    self.doc_lines(doc, depth);
                }
                let _ = write!(self.out, "@{}({})", attr.name, attr.body);
            }
            Decl::Let { name, value } => {
                self.out.push_str("let ");
                self.name(name);
                self.out.push_str(" = ");
                self.expr(value, depth, 0);
            }
            Decl::Comprehension { clauses, body } => {
                self.clauses(clauses, depth);
                self.body(body, depth);
            }
            _ => self.out.push('_'),
        }
    }

    /// `[filter]: value` with its label alias and field alias, in the form of the target
    /// language version.
    fn pattern(&mut self, d: &Decl, depth: usize) {
        let Decl::Pattern {
            filter,
            value,
            alias,
            field_alias,
        } = d
        else {
            return;
        };
        let (alias, field_alias) = (alias.as_deref(), field_alias.as_deref());
        let postfix = self.postfix_aliases();
        if let Some(v) = field_alias
            && !postfix
        {
            self.name(v);
            self.out.push('=');
        }
        self.out.push('[');
        if let Some(a) = alias
            && !postfix
        {
            self.name(a);
            self.out.push('=');
        }
        self.expr(filter, depth, 0);
        self.out.push(']');
        // Only the dual form binds a label (Go's `setLabelAlias`).
        if postfix {
            match (alias, field_alias) {
                (Some(k), v) => {
                    self.out.push_str("~(");
                    self.name(k);
                    self.out.push(',');
                    self.name(v.unwrap_or("_"));
                    self.out.push(')');
                }
                (None, Some(v)) => {
                    self.out.push_str("~(");
                    self.name(v);
                    self.out.push(')');
                }
                (None, None) => {}
            }
        }
        self.out.push_str(": ");
        self.field_value(value, depth, false);
    }

    /// A field's value; `a: b: c` for a struct of one field (Go's `inlineField`): not when
    /// either field carries attributes, nor a doc comment on the inner one.
    fn field_value(&mut self, value: &Expr, depth: usize, attrs: bool) {
        let shown = |a: &Vec<crate::Attr>| self.opts.attributes && !a.is_empty();
        match value {
            Expr::Struct(inner)
                if !attrs
                    && match inner.as_slice() {
                        [Decl::Field { doc, attrs, .. }] => {
                            !shown(attrs) && (doc.is_none() || !self.opts.docs)
                        }
                        [Decl::Pattern { .. }] => true,
                        _ => false,
                    } =>
            {
                self.decl(&inner[0], depth);
            }
            v => self.expr(v, depth, 0),
        }
    }

    /// Comprehension clauses, one per line, then a space for the body.
    fn clauses(&mut self, cs: &[Clause], depth: usize) {
        for (i, c) in cs.iter().enumerate() {
            if i > 0 {
                self.newline();
                self.indent(depth);
            }
            match c {
                Clause::For { key, value, source } => {
                    self.out.push_str("for ");
                    if let Some(k) = key {
                        self.name(k);
                        self.out.push_str(", ");
                    }
                    self.name(value);
                    self.out.push_str(" in ");
                    self.expr(source, depth, 0);
                }
                Clause::If(e) => {
                    self.out.push_str("if ");
                    self.expr(e, depth, 0);
                }
                Clause::Let { name, value } => {
                    self.out.push_str("let ");
                    self.name(name);
                    self.out.push_str(" = ");
                    self.expr(value, depth, 0);
                }
                _ => {}
            }
        }
        if self.ends_line() {
            self.indent(depth);
        } else {
            self.out.push(' ');
        }
    }

    /// A comprehension body: a non-empty struct as a block, as Go prints it.
    fn body(&mut self, body: &Expr, depth: usize) {
        match body {
            Expr::Struct(ds) if !ds.is_empty() => self.block(ds, depth),
            e => self.expr(e, depth, 0),
        }
    }

    /// Whether the output ends a line (after a line comment), ignoring indentation.
    fn ends_line(&mut self) -> bool {
        let t = self.out.trim_end_matches('\t').len();
        if self.out[..t].ends_with('\n') {
            self.truncate(t);
            true
        } else {
            false
        }
    }

    /// Ends the line unless a line comment already did.
    fn newline(&mut self) {
        if !self.ends_line() {
            self.out.push('\n');
        }
    }

    /// An import path's package name (`mod.test/a/pkg:x` is `x`), or `alias` as written.
    fn import(&mut self, key: &str, alias: Option<&str>) -> String {
        let path = self.ctx.import_path(key).to_owned();
        let spec = match alias {
            Some(a) => format!("{a} {path:?}"),
            None => format!("{path:?}"),
        };
        if !self.imports.contains(&spec) {
            self.imports.push(spec);
        }
        if let Some(a) = alias {
            return a.to_owned();
        }
        // A loaded package's key is `dir:name`; a builtin's is its import path.
        match key.rsplit_once(':') {
            Some((_, n)) => n.to_owned(),
            None => path.rsplit('/').next().unwrap_or(&path).to_owned(),
        }
    }

    /// `e` as CUE syntax; `outer` is the precedence of the enclosing operator.
    fn expr(&mut self, e: &Expr, depth: usize, outer: u8) {
        cuecue_eval::grow_stack(|| self.expr_inner(e, depth, outer));
    }

    #[allow(clippy::too_many_lines)] // one arm per kind of expression
    fn expr_inner(&mut self, e: &Expr, depth: usize, outer: u8) {
        let bin = |p: &mut Self, op: &str, xs: &[&Expr]| {
            let prec = precedence(op);
            if prec < outer {
                p.out.push('(');
            }
            for (i, x) in xs.iter().enumerate() {
                if i > 0 {
                    let _ = write!(p.out, " {op} ");
                }
                // Right operands bind tighter so `a - (b - c)` keeps its parentheses.
                p.expr(x, depth, if i > 0 && prec > 2 { prec + 1 } else { prec });
            }
            if prec < outer {
                p.out.push(')');
            }
        };
        match e {
            Expr::Bottom => self.out.push_str("_|_"),
            Expr::Error(msg) => {
                let _ = writeln!(self.out, "_|_ // {msg}");
                self.indent(depth);
            }
            Expr::Null => self.out.push_str("null"),
            Expr::Bool(b) => self.out.push_str(if *b { "true" } else { "false" }),
            Expr::Num(n) => self.out.push_str(&n.to_cue()),
            Expr::NumText(_, t) | Expr::LitText(t) => self.out.push_str(t),
            Expr::String(s) => {
                let s = string(s, depth, &self.opts.indent);
                self.out.push_str(&s);
            }
            Expr::Bytes(b) => {
                let s = bytes(b, depth, &self.opts.indent);
                self.out.push_str(&s);
            }
            Expr::Kind(k) => {
                let k = kind(*k);
                if k.contains('|') && outer > 1 {
                    let _ = write!(self.out, "({k})");
                } else {
                    // Go's `basicType`: a single predeclared type may be shadowed by a field.
                    if matches!(
                        &*k,
                        "bool" | "string" | "bytes" | "int" | "float" | "number"
                    ) {
                        self.mark(Mark::Predeclared);
                    }
                    self.out.push_str(&k);
                }
            }
            Expr::Type(t) => self.out.push_str(t),
            Expr::Interpolation {
                parts,
                exprs,
                bytes,
            } => {
                let q = if *bytes { '\'' } else { '"' };
                self.out.push(q);
                for (i, part) in parts.iter().enumerate() {
                    escape(&mut self.out, part, false);
                    if let Some(x) = exprs.get(i) {
                        self.out.push_str("\\(");
                        self.expr(x, depth, 0);
                        self.out.push(')');
                    }
                }
                self.out.push(q);
            }
            Expr::Struct(ds) => match ds.as_slice() {
                [] => self.out.push_str("{}"),
                [
                    d @ (Decl::Field { doc: None, .. }
                    | Decl::Embed(_)
                    | Decl::Ellipsis
                    | Decl::Pattern { .. }),
                ] => {
                    // Syntax prints the same at any column: a declaration that spans
                    // lines moves into the block as printed, not printed again.
                    let mark = self.out.len();
                    self.out.push('{');
                    self.decl(d, depth + 1);
                    if !self.opts.compact && self.out[mark..].contains('\n') {
                        let d = self.out.split_off(mark + 1);
                        let (marks, keywords) = (self.marks.clone(), self.keywords.clone());
                        self.truncate(mark + 1);
                        self.out.push('\n');
                        self.indent(depth + 1);
                        // The marks of the declaration move with it.
                        let by = self.out.len() - (mark + 1);
                        let moved = |o: usize| if o > mark { o + by } else { o };
                        self.marks = marks.into_iter().map(|(o, m)| (moved(o), m)).collect();
                        self.keywords = keywords.into_iter().map(moved).collect();
                        self.out.push_str(&d);
                        self.newline();
                        self.indent(depth);
                    }
                    self.out.push('}');
                }
                _ => self.block(ds, depth),
            },
            Expr::List { elems, rest } => {
                // Like Go's printer, a list with comprehensions has one element per line.
                let lines = elems
                    .iter()
                    .any(|e| matches!(e, Elem::Comprehension { .. }));
                let d = depth + usize::from(lines);
                self.out.push('[');
                for (i, el) in elems.iter().enumerate() {
                    if lines {
                        self.out.push('\n');
                        self.indent(d);
                    } else if i > 0 {
                        self.out.push_str(", ");
                    }
                    match el {
                        Elem::Expr(x) => self.expr(x, d, 0),
                        Elem::Comprehension { clauses, body } => {
                            self.clauses(clauses, d);
                            self.body(body, d);
                        }
                        _ => self.out.push('_'),
                    }
                    if lines {
                        self.out.push(',');
                    }
                }
                if lines && rest.is_none() {
                    self.out.push('\n');
                    self.indent(depth);
                }
                if let Some(r) = rest {
                    if !elems.is_empty() {
                        self.out.push_str(", ");
                    }
                    self.out.push_str("...");
                    if let Some(t) = r {
                        self.expr(t, depth, 8);
                    }
                }
                self.out.push(']');
            }
            Expr::Ident(n) => {
                if n == "self" {
                    self.mark(Mark::Predeclared);
                }
                self.name(n);
            }
            Expr::Ref(n, r) => {
                self.mark(Mark::Ref(*r));
                self.name(n);
            }
            Expr::Import(path) => {
                let n = self.import(path, None);
                self.out.push_str(&n);
            }
            Expr::ImportAs(path, alias) => {
                let n = self.import(path, Some(alias));
                self.out.push_str(&n);
            }
            Expr::Builtin(name) => {
                if let Some((path, f)) = name.rsplit_once('.') {
                    let n = self.import(path, None);
                    let _ = write!(self.out, "{n}.{f}");
                } else {
                    self.mark(Mark::Predeclared);
                    self.out.push_str(name);
                }
            }
            Expr::Selector(x, sel) => {
                self.expr(x, depth, 8);
                self.out.push('.');
                self.out.push_str(sel);
            }
            Expr::Index(x, i) => {
                self.expr(x, depth, 8);
                self.out.push('[');
                self.expr(i, depth, 0);
                self.out.push(']');
            }
            Expr::Slice(x, lo, hi) => {
                self.expr(x, depth, 8);
                self.out.push('[');
                if let Some(lo) = lo {
                    self.expr(lo, depth, 0);
                }
                self.out.push(':');
                if let Some(hi) = hi {
                    self.expr(hi, depth, 0);
                }
                self.out.push(']');
            }
            Expr::Call(f, args) => {
                self.expr(f, depth, 8);
                self.out.push('(');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(", ");
                    }
                    self.expr(a, depth, 0);
                }
                self.out.push(')');
            }
            Expr::Unary(op, x) | Expr::Bound(op, x) => {
                self.out.push_str(op);
                self.expr(x, depth, 8);
            }
            Expr::Binary(op, x, y) => bin(self, op, &[x, y]),
            Expr::And(xs) => bin(self, "&", &xs.iter().collect::<Vec<_>>()),
            Expr::Or(xs) => {
                if outer > 1 {
                    self.out.push('(');
                }
                for (i, (x, def)) in xs.iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(" | ");
                    }
                    if *def {
                        self.out.push('*');
                        self.expr(x, depth, 8);
                    } else {
                        self.expr(x, depth, 1);
                    }
                }
                if outer > 1 {
                    self.out.push(')');
                }
            }
            Expr::Open(x) => {
                self.expr(x, depth, 8);
                self.out.push_str("...");
            }
            // The source of a function literal, formatted as Go's `reparseFunc` formats it
            // (`format.Node`) before re-parsing it.
            Expr::Func(src) => self.out.push_str(&format_func(src)),
            Expr::Alias(name, x) => {
                self.out.push_str(name);
                self.out.push('=');
                self.expr(x, depth, outer);
            }
            // `Expr::Top` and kinds of expressions added later.
            _ => self.out.push('_'),
        }
    }

    fn block(&mut self, ds: &[Decl], depth: usize) {
        if self.opts.compact {
            self.out.push('{');
            self.decls(ds, depth + 1);
            self.out.push('}');
            return;
        }
        self.out.push_str("{\n");
        self.indent(depth + 1);
        self.decls(ds, depth + 1);
        self.newline();
        self.indent(depth);
        self.out.push('}');
    }
}

/// A kind as a CUE expression (`int`, `int | string`, `_`).
/// The display width of `s`, a tab counting 4.
fn width(s: &str) -> usize {
    s.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

fn kind(k: Kind) -> String {
    if k == Kind::BOTTOM {
        return "_".into();
    }
    k.name()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .replace('|', " | ")
}

fn escape(o: &mut String, s: &str, multiline: bool) {
    for c in s.chars() {
        match c {
            '"' if !multiline => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' if !multiline => o.push_str("\\t"),
            '\t' => o.push('\t'),
            '\r' => o.push_str("\\r"),
            '\u{7}' => o.push_str("\\a"),
            '\u{8}' => o.push_str("\\b"),
            '\u{c}' => o.push_str("\\f"),
            '\u{b}' => o.push_str("\\v"),
            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => {
                let n = c as u32;
                if n < 0x10000 {
                    let _ = write!(o, "\\u{n:04x}");
                } else {
                    let _ = write!(o, "\\U{n:08x}");
                }
            }
            c => o.push(c),
        }
    }
}

/// Whether language version `v` (`v0.17.0`) is at least `min`; a name such as `current`
/// or `latest` is.
fn version_at_least(v: &str, min: (u64, u64, u64)) -> bool {
    let Some(v) = v.strip_prefix('v') else {
        return true;
    };
    let mut parts = v
        .split(['.', '-', '+'])
        .map(|p| p.parse::<u64>().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    (next(), next(), next()) >= min
}

/// The `#` count that lets `s` be written raw: no `"#…` or `\#…` (`"""#…` in a block).
fn hashes(s: &str, multiline: bool) -> String {
    let mut h = String::new();
    loop {
        let q = if multiline {
            format!("\"\"\"{h}")
        } else {
            format!("\"{h}")
        };
        if !s.contains(&q) && !s.contains(&format!("\\{h}")) {
            return h;
        }
        h.push('#');
    }
}

/// A string as `cue` writes it: `"…"`, `#"…"#` when that avoids escapes, and `"""` blocks
/// (indented one level past `depth`) for multi-line text.
fn string(s: &str, depth: usize, unit: &str) -> String {
    let multiline = s.contains('\n');
    let ctrl = s
        .chars()
        .any(|c| (c.is_control() && c != '\n') || c == '\u{2028}' || c == '\u{2029}');
    if !multiline {
        let mut o = String::new();
        if ctrl || !s.contains(['"', '\\']) {
            o.push('"');
            escape(&mut o, s, false);
            o.push('"');
            return o;
        }
        let h = hashes(s, false);
        return format!("{h}\"{s}\"{h}");
    }
    if ctrl && s.contains("\"\"\"") {
        let mut o = String::from("\"");
        escape(&mut o, s, false);
        o.push('"');
        return o;
    }
    let pad = unit.repeat(depth + 1);
    let h = if ctrl { String::new() } else { hashes(s, true) };
    let mut o = format!("{h}\"\"\"\n");
    for line in s.split('\n') {
        if !line.is_empty() {
            o.push_str(&pad);
            if h.is_empty() {
                escape(&mut o, line, true);
            } else {
                o.push_str(line);
            }
        }
        o.push('\n');
    }
    if s.ends_with('\n') {
        o.pop();
        o.push('\n');
    }
    o.push_str(&pad);
    o.push_str("\"\"\"");
    o.push_str(&h);
    o
}

/// Go's `literal.Bytes.WithOptionalTabIndent(depth).Quote`: single-line with `\xNN` for
/// bytes that are not UTF-8 and escapes for runes `strconv.IsPrint` rejects; multi-line
/// (with as many `#` as a `'''` in the data needs) when the data has a newline.
fn bytes(b: &[u8], depth: usize, unit: &str) -> String {
    let multiline = b.contains(&b'\n');
    let hash = "#".repeat(if multiline { triple_quote_hashes(b) } else { 0 });
    let pad = unit.repeat(depth + 1);
    let mut o = hash.clone();
    if multiline {
        o.push_str("'''\n");
        if b[0] != b'\n' {
            o.push_str(&pad);
        }
    } else {
        o.push('\'');
    }
    let esc = |o: &mut String| {
        o.push('\\');
        o.push_str(&hash);
    };
    let mut at = 0;
    for chunk in b.utf8_chunks() {
        for c in chunk.valid().chars() {
            at += c.len_utf8();
            if multiline && c == '\n' {
                o.push('\n');
                if b.get(at).is_some_and(|&n| n != b'\n') {
                    o.push_str(&pad);
                }
                continue;
            }
            if (!multiline && c == '\'') || c == '\\' {
                esc(&mut o);
                o.push(c);
                continue;
            }
            if cuecue_stdlib::text::strconv::is_print(i64::from(u32::from(c))) {
                o.push(c);
                continue;
            }
            esc(&mut o);
            let _ = match c {
                '\u{7}' => write!(o, "a"),
                '\u{8}' => write!(o, "b"),
                '\u{c}' => write!(o, "f"),
                '\n' => write!(o, "n"),
                '\r' => write!(o, "r"),
                '\t' => write!(o, "t"),
                '\u{b}' => write!(o, "v"),
                c if u32::from(c) < 0x20 || c == '\u{7f}' => write!(o, "x{:02x}", u32::from(c)),
                c if u32::from(c) < 0x10000 => write!(o, "u{:04x}", u32::from(c)),
                c => write!(o, "U{:08x}", u32::from(c)),
            };
        }
        for &x in chunk.invalid() {
            at += 1;
            esc(&mut o);
            let _ = write!(o, "x{x:02x}");
        }
    }
    if multiline {
        o.push('\n');
        o.push_str(&pad);
        o.push_str("'''");
    } else {
        o.push('\'');
    }
    o.push_str(&hash);
    o
}

/// Go's `requiredHashCount`: one more `#` than follows any `'''` in `b`.
fn triple_quote_hashes(b: &[u8]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while let Some(j) = b[i..].windows(3).position(|w| w == b"'''") {
        i += j + 3;
        while b.get(i) == Some(&b'\'') {
            i += 1;
        }
        let e = i - 1;
        while b.get(i) == Some(&b'#') {
            i += 1;
        }
        n = n.max(i - e);
    }
    n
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
