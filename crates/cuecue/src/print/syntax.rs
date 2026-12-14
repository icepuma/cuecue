//! Go's Value.Syntax applies options in order, then unwraps files with no preamble.

use super::{Context, DefOutput, Node, Pos, PrintOptions, Printer, Value};

/// Options for [`Context::syntax_with`]. Later options can change earlier choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxOption {
    /// Select defaults and omit optional fields, definitions and hidden fields.
    Final,
    /// Require concrete values and expand references.
    Concrete(bool),
    /// Leave references to the containing scope in the expression.
    Raw,
    /// Include optional fields, definitions, hidden fields and attributes.
    All,
    Attributes(bool),
    Definitions(bool),
    /// Go CUE v0.18 includes documentation even for `Docs(false)`.
    Docs(bool),
    ErrorsAsValues(bool),
    /// Include or exclude both hidden fields and definitions.
    Hidden(bool),
    InlineImports(bool),
    Optional(bool),
}

impl Context {
    /// Build a syntax tree for a possibly incomplete value (Go's `Value.Syntax`).
    /// The zero value returns `None`. Use [`DefOutput::tree`] for the syntax nodes
    /// and reference links, or [`DefOutput::format`] to print the result.
    pub fn syntax_with(&mut self, v: Value, options: &[SyntaxOption]) -> Option<DefOutput> {
        use SyntaxOption as O;
        let id = v.vertex(self.id);
        if self.rt.is_zero(id) {
            return None;
        }
        let mut opts = PrintOptions {
            schema: true,
            optional: true,
            hidden: true,
            attributes: true,
            errors: true,
            language_version: self
                .compiled_instance(self.root_of(v))
                .and_then(|i| i.language_version.clone()),
            ..PrintOptions::default()
        };
        let mut raw = false;
        let mut show_errors = false;
        for &option in options {
            match option {
                O::Final => {
                    opts.schema = false;
                    opts.optional = false;
                    opts.hidden = false;
                    opts.definitions = false;
                }
                O::Concrete(true) => {
                    opts.concrete = true;
                    opts.schema = false;
                }
                O::Concrete(false) => {}
                O::Raw => raw = true,
                O::All => {
                    opts.attributes = true;
                    opts.hidden = true;
                    opts.definitions = true;
                    opts.optional = true;
                }
                O::Attributes(b) => opts.attributes = b,
                O::Definitions(b) => opts.definitions = b,
                O::Docs(_) => opts.docs = true,
                O::ErrorsAsValues(b) => show_errors = b,
                O::Hidden(b) => {
                    opts.hidden = b;
                    opts.definitions = b;
                }
                O::InlineImports(b) => opts.inline_imports = b,
                O::Optional(b) => opts.optional = b,
            }
        }
        if opts.concrete {
            opts.hidden = false;
            opts.definitions = false;
            opts.optional = false;
        }
        let mut printer = Printer::new(self, v, &opts);
        printer.scope = Some(Vec::new());
        printer.raw = raw;
        if !opts.schema
            && !show_errors
            && let Some((x, b)) = printer.ctx.rt.child_error(id)
            && !b.is_incomplete()
            && let Some(msg) = printer.error(printer.ctx.id.value(x), false)
        {
            let root = printer.bottom(Some(&msg));
            return Some(DefOutput {
                value: v,
                tree: printer.t,
                root,
                links: Vec::new(),
                placed: None,
            });
        }
        let mut out = printer.linked(v);
        if opts.schema
            && let Some(inst) = self.compiled_instance(v)
        {
            if opts.docs {
                self.add_file_head(&mut out, Some(inst), None);
            } else if let Some(name) = inst
                .files
                .iter()
                .filter_map(|f| f.package.as_deref())
                .find(|&p| p != "_")
            {
                self.add_file_head(&mut out, None, Some(name));
            }
        }
        out.unwrap_file();
        Some(out)
    }
}

impl DefOutput {
    fn unwrap_file(&mut self) {
        let t = &mut self.tree;
        let Node::File { decls } = t.node(self.root) else {
            return;
        };
        if decls
            .iter()
            .any(|&d| matches!(t.node(d), Node::Package { .. } | Node::ImportDecl { .. }))
        {
            return;
        }
        let mut comments = t.comments(self.root).to_vec();
        if let &[d] = decls.as_slice()
            && let Node::Embed { expr } = *t.node(d)
        {
            comments.extend_from_slice(t.comments(d));
            comments.extend_from_slice(t.comments(expr));
            t.set_comments(expr, comments);
            self.root = expr;
        } else {
            let Node::File { decls } = t.node_mut(self.root) else {
                unreachable!()
            };
            *t.node_mut(self.root) = Node::Struct {
                hash: Pos::NONE,
                lbrace: Pos::NONE,
                elts: std::mem::take(decls),
                rbrace: Pos::NONE,
            };
        }
    }
}
