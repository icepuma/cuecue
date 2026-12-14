//! CUE formatter: byte-identical to `cue fmt` of the pinned `cue` v0.18.0 (formatv2).
//!
//! The pipeline is a port of Go's `cue/format` + `internal/pretty`:
//!
//! 1. `cuecue-syntax` parses the file with [`ParseOptions::node_comments`], which records Go's
//!    comment attachment to every node, and `lower` turns that AST into a Go-shaped [`Tree`];
//! 2. `style` normalises relative positions (`ASTStyle`), plus `simplify` for `--simplify`;
//! 3. `convert` turns the tree into a Wadler-Lindig `doc`;
//! 4. `render` lays the document out into one output buffer.
//!
//! [`print()`] runs steps 2-4 on a [`Tree`] built by hand, which is how the evaluator prints
//! values as CUE syntax.
//!
//! # Why a second tree
//!
//! There is one parser (`cuecue-syntax`), but the formatter keeps its own [`Tree`] rather than
//! working on [`Ast`] directly. The passes are a line-by-line port of Go's `cue/format`, which
//! reads and *rewrites* Go's `ast`: `ASTStyle` and `--simplify` change relative positions, move
//! comments and replace nodes (unquoted labels, inlined structs), and [`print()`] must also accept
//! trees built from scratch with only layout hints and strings that are not in any source (the
//! evaluator printing values). [`Ast`] is an immutable, span-based arena tuned for parse speed and
//! for the evaluator; giving it mutable positions, owned strings and Go's node shapes would slow
//! the parser and reshape a public API other crates use. So the AST stays lean and [`Tree`] is the
//! mutable, Go-shaped output tree; lowering one to the other is a single cheap walk.

// The port keeps Go's short names and function shapes so it can be diffed against the source.
#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    clippy::match_same_arms,
    clippy::items_after_statements
)]

mod convert;
mod debug;
mod doc;
mod lower;
mod render;
mod simplify;
mod style;
pub mod tree;
mod v1;

pub use debug::{debug_expr, debug_label};
pub use simplify::doc_comments;
pub use tree::{Comment, Constraint, FieldData, Node, NodeId, Pos, RelPos, Str, Tree};

use cuecue_syntax::{Ast, ExprId, ExprKind, ParseOptions};

/// Formatting options (the `cue fmt` flags that affect output).
#[derive(Clone, Debug)]
pub struct FormatOptions {
    /// `--simplify`: drop needless label quotes, inline single-field structs, fold ellipses.
    pub simplify: bool,
    /// Indentation unit (`cue fmt` uses a tab).
    pub indent: String,
    /// Visual width of one indent unit, for line-width decisions.
    pub indent_width: usize,
    /// Target line width.
    pub line_width: usize,
    /// The language version [`format_source`] parses at, for files without a `@version`
    /// attribute (Go's `parser.Version` in `cue fmt`); `None` is the latest.
    pub language_version: Option<String>,
    /// Go's pre-v2 formatter, which `cue` uses with `CUE_EXPERIMENT=formatv2=0` (the
    /// default reads it). It indents with tabs and aligns with a tab writer of width 8, or,
    /// for an `indent` of spaces, as many spaces as there are (Go's `IndentWidth` with
    /// `TabIndent(false)`, as `cue eval` passes); `indent_width` and `line_width` are the v2
    /// formatter's.
    pub legacy: bool,
    /// Go's `format.Compact`: positions and comments are dropped and the line width is
    /// unbounded, so the only line breaks are those the syntax needs. It selects the v2
    /// formatter whatever [`FormatOptions::legacy`] says.
    pub compact: bool,
}

impl Default for FormatOptions {
    fn default() -> Self {
        FormatOptions {
            simplify: false,
            indent: "\t".into(),
            indent_width: 4,
            line_width: 120,
            language_version: None,
            legacy: legacy(),
            compact: false,
        }
    }
}

/// Whether the `formatv2` experiment is off (Go's `cueexperiment.Flags.FormatV2`, read once
/// from `CUE_EXPERIMENT`). A value `cue` rejects leaves it on.
fn legacy() -> bool {
    static LEGACY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LEGACY.get_or_init(|| {
        let env = std::env::var("CUE_EXPERIMENT").unwrap_or_default();
        cuecue_syntax::version::global_experiments(&env).is_ok_and(|e| !e.contains(&"formatv2"))
    })
}

/// The input could not be formatted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormatError {
    /// The source has syntax errors.
    Syntax,
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cannot format a file with syntax errors")
    }
}

impl std::error::Error for FormatError {}

/// Formats `src`, whose `cuecue-syntax` parse is `ast`.
///
/// `ast` should come from [`cuecue_syntax::parse_file_with`] with
/// [`ParseOptions::node_comments`] (as [`format_source`] does); otherwise, if the file has
/// comments, it is parsed again with that option. The caller must have checked that the parse
/// has no diagnostics: like `cue fmt`, the formatter only formats valid files.
///
/// # Errors
/// [`FormatError::Syntax`] if `ast` contains unparsable nodes.
pub fn format(ast: &Ast, src: &str, opts: &FormatOptions) -> Result<String, FormatError> {
    if !ast.comments().is_empty() && !ast.has_node_comments() {
        return format_source(src, opts);
    }
    #[allow(clippy::cast_possible_truncation)]
    if (0..ast.expr_count() as u32).any(|i| matches!(ast[ExprId(i)].kind, ExprKind::Bad)) {
        return Err(FormatError::Syntax);
    }
    let (mut tree, root) = lower::lower(ast, src);
    Ok(print(&mut tree, root, opts))
}

/// Lowers a parse of `src` to a [`Tree`] and returns it with its [`Node::File`], for tools
/// that rewrite a file before printing it with [`print()`] (Go's `ast.File` + `format.Node`).
///
/// `ast` must come from a parse with [`ParseOptions::node_comments`] and no diagnostics.
pub fn lower<'a>(ast: &Ast, src: &'a str) -> (Tree<'a>, NodeId) {
    lower::lower(ast, src)
}

/// Parses and formats `src`. `cue fmt` refuses files with syntax errors, and so does this.
///
/// # Errors
/// [`FormatError::Syntax`] if `src` is not valid CUE.
pub fn format_source(src: &str, opts: &FormatOptions) -> Result<String, FormatError> {
    let mut popts = ParseOptions::default().with_node_comments();
    if let Some(v) = &opts.language_version {
        popts = popts.with_version(v.clone());
    }
    let r = cuecue_syntax::parse_file_with(src, cuecue_syntax::FileId(0), &popts);
    if !r.diagnostics.is_empty() {
        return Err(FormatError::Syntax);
    }
    let (mut tree, root) = lower::lower(&r.ast, src);
    Ok(print(&mut tree, root, opts))
}

/// Print one expression with the layout rules of Go's `format.Node`.
pub fn format_expr(ast: &Ast, src: &str, id: cuecue_syntax::ExprId) -> String {
    let (mut tree, root) = lower::expression(ast, src, id);
    print(&mut tree, root, &FormatOptions::default())
}

/// Prints a hand-built tree rooted at `root` (a [`Node::File`], a declaration or an
/// expression) as CUE. Nodes without positions get the default layout; set [`RelPos`]
/// hints (e.g. [`RelPos::Newline`] on a field) to force breaks.
pub fn print(tree: &mut Tree<'_>, root: NodeId, opts: &FormatOptions) -> String {
    print_with_prefix(tree, root, opts, 0)
}

/// Print with a fixed number of indentation levels on each line.
pub fn print_with_prefix(
    tree: &mut Tree<'_>,
    root: NodeId,
    opts: &FormatOptions,
    levels: usize,
) -> String {
    if opts.compact {
        // Go's `ClearPositions` and `ClearComments`.
        unposition(tree);
        for i in 0..tree.len() {
            #[allow(clippy::cast_possible_truncation)]
            let id = NodeId(i as u32);
            // The clauses and `let`s [`unposition`] keeps too.
            tree.set_pos(id, Pos::NONE);
            if !tree.comments(id).is_empty() {
                tree.set_comments(id, Vec::new());
            }
        }
    } else if opts.legacy {
        // An identifier that is not valid (only in trees not from the parser) prints as
        // `*bad identifier*`.
        let spaces = !opts.indent.is_empty() && opts.indent.bytes().all(|b| b == b' ');
        let width = if spaces { opts.indent.len() } else { 8 };
        let out = v1::fprint(tree, root, opts.simplify, width).unwrap_or_else(|(out, _)| out);
        return if spaces {
            out.replace('\t', &opts.indent)
        } else {
            out
        };
    }
    style::apply(
        tree,
        root,
        style::Style {
            // The house-style layout hints would undo the compaction.
            rel_pos: !opts.compact,
            simplify: opts.simplify,
        },
    );
    let cfg = render::Config {
        indent: &opts.indent,
        indent_width: opts.indent_width,
        width: if opts.compact {
            usize::MAX / 2
        } else {
            opts.line_width
        },
        prefix: &opts.indent.repeat(levels),
    };
    render_tree(tree, root, &cfg)
}

/// Print a generated expression like Go's `internal/pretty` without applying
/// file layout rules. Only documentation follows the expression. Resolve it
/// before clearing braces so a field chain keeps its original leaf.
pub fn pretty_expr(tree: &mut Tree<'_>, root: NodeId, indent: &str) -> String {
    let mut docs = doc_comments(tree, root);
    for id in (0u32..).map(NodeId).take(tree.len()) {
        let groups = docs.remove(&id).unwrap_or_else(|| {
            tree.comments(id)
                .iter()
                .copied()
                .filter(|&cg| tree.cg_doc(cg) && tree.cg_position(cg) == 0)
                .collect()
        });
        tree.set_comments(id, groups);
        // Unlike export, the hover copier clears positions inside functions,
        // clauses and comments too.
        let node = tree.node_mut(id);
        match node {
            Node::For { pos, .. }
            | Node::If { pos, .. }
            | Node::Let { pos, .. }
            | Node::Try { pos, .. }
            | Node::Fallback { pos, .. } => *pos = Pos::NONE,
            Node::CommentGroup { list, .. } => {
                for comment in list {
                    comment.slash = Pos::NONE;
                }
            }
            _ => node.unposition(),
        }
    }
    let cfg = render::Config {
        indent,
        indent_width: if indent == "\t" {
            4
        } else {
            indent.chars().count()
        },
        width: 120,
        prefix: "",
    };
    render_tree(tree, root, &cfg)
}

fn render_tree(tree: &Tree<'_>, root: NodeId, cfg: &render::Config<'_>) -> String {
    let mut c = convert::Conv::new(tree);
    let d = c.node(root);
    let mut out = if matches!(tree.node(root), Node::File { .. }) {
        String::with_capacity(tree.source().len() + 64)
    } else {
        String::new()
    };
    render::render(&c.d, cfg, d, &mut out);
    out
}

/// [`format_source`] for CUE text that stands for a tree built without positions, as Go's
/// export builds one (`cue def`, `cue eval`): struct braces carry no position, so such
/// structs are laid out as generated ones (Go's `internal/pretty` finite width).
///
/// # Errors
/// [`FormatError::Syntax`] if `src` is not valid CUE.
pub fn format_generated(src: &str, opts: &FormatOptions) -> Result<String, FormatError> {
    let (mut tree, root) = generated_tree(src, None)?;
    unposition(&mut tree);
    Ok(print(&mut tree, root, opts))
}

/// The tree of [`format_generated`]'s `src`, written for language `version` (the latest if
/// `None`), with the positions in `src` still set: drop them with [`unposition`] to print it
/// as [`format_generated`] does.
///
/// # Errors
/// [`FormatError::Syntax`] if `src` is not valid CUE.
pub fn generated_tree<'a>(
    src: &'a str,
    version: Option<&str>,
) -> Result<(Tree<'a>, NodeId), FormatError> {
    let mut popts = ParseOptions::default()
        .with_node_comments()
        .with_functions();
    if let Some(v) = version {
        popts = popts.with_version(v);
    }
    let r = cuecue_syntax::parse_file_with(src, cuecue_syntax::FileId(0), &popts);
    if !r.diagnostics.is_empty() {
        return Err(FormatError::Syntax);
    }
    Ok(lower::lower(&r.ast, src))
}

/// Drops the positions of every node of `tree`, as for a tree built without them, except
/// those of function literals: Go's export re-parses a function's formatted source
/// (`reparseFunc`), so its nodes keep positions.
pub fn unposition(tree: &mut Tree<'_>) {
    let mut keep = vec![false; tree.len()];
    let mut stack = Vec::new();
    for i in 0..tree.len() {
        #[allow(clippy::cast_possible_truncation)]
        let id = NodeId(i as u32);
        if matches!(tree.node(id), Node::Func { .. }) && !keep[i] {
            stack.push(id);
            while let Some(n) = stack.pop() {
                keep[n.0 as usize] = true;
                tree.children(n, &mut stack);
            }
        }
    }
    for (i, k) in keep.into_iter().enumerate() {
        if !k {
            #[allow(clippy::cast_possible_truncation)]
            tree.node_mut(NodeId(i as u32)).unposition();
        }
    }
}

/// Runs `f` on a fresh stack segment when the current one runs low: the printer recurses
/// per nesting level, and Go's goroutine stacks grow for input as deep as the parser accepts.
pub(crate) fn grow<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, f)
}
