//! Original syntax for a value, before formatting or export.

use cuecue_eval::{SrcKind, ValueSource};
use cuecue_syntax::{Ast, BinaryOp, Decl, DeclId, ExprId, ExprKind};

use crate::{Context, Value};

/// A node in the original syntax tree of a [`Source`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceNode {
    File,
    Declaration(DeclId),
    Expression(ExprId),
}

/// Syntax and source text of the file that supplied a value.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub filename: &'a str,
    /// Full file contents. All syntax spans refer to this text.
    pub src: &'a str,
    pub ast: &'a Ast,
    pub node: SourceNode,
}

impl<'a> Source<'a> {
    /// Original text of the node, including the label of a field.
    pub fn text(&self) -> &'a str {
        match self.node {
            SourceNode::File => self.src,
            SourceNode::Declaration(d) => self.ast.decl_span(self.ast.decl(d)).text(self.src),
            SourceNode::Expression(e) => self.ast[e].span.text(self.src),
        }
    }
}

impl Context {
    /// Go's `Value.Source`. A single field retains its declaration, including
    /// references. Multiple declarations may resolve to a scalar expression.
    /// Returns `None` if no single syntax node supplied the value.
    pub fn source(&mut self, value: Value) -> Option<Source<'_>> {
        let origin = match self.rt.value_source(value.vertex(self.id))? {
            ValueSource::Syntax(origin) => origin,
            ValueSource::Expression(file, id) => {
                let (filename, src, ast) = self.syntax_file(file)?;
                return Some(Source {
                    filename,
                    src,
                    ast,
                    node: SourceNode::Expression(id),
                });
            }
            ValueSource::BuiltinRange(text) => {
                if !self.ranges.contains_key(&text) {
                    let parsed = cuecue_syntax::parse_file(&text, cuecue_syntax::FileId(0));
                    self.ranges.insert(text.clone(), parsed.ast);
                }
                let (src, ast) = self.ranges.get_key_value(&text)?;
                let [Decl::Embed(e)] = &ast[ast.file.decls] else {
                    return None;
                };
                return Some(Source {
                    filename: "",
                    src,
                    ast,
                    node: SourceNode::Expression(*e),
                });
            }
        };
        let (filename, src, ast) = self.syntax_file(origin.file)?;
        let node = match origin.kind {
            SrcKind::File => SourceNode::File,
            SrcKind::Field | SrcKind::Let => {
                let d = (0..u32::try_from(ast.decl_count()).ok()?)
                    .map(DeclId)
                    .find(|&id| {
                        let decl = ast.decl(id);
                        matches!(decl, Decl::Field(_) | Decl::Let { .. })
                            && ast.decl_span(decl).start == origin.offset
                    })?;
                SourceNode::Declaration(d)
            }
            _ => {
                // In x.y[i] the identifier, selector and index start together.
                // The enclosing expression supplies the value.
                let e = (0..u32::try_from(ast.expr_count()).ok()?)
                    .map(ExprId)
                    .filter(|&id| ast[id].span.start == origin.offset)
                    .filter(|&id| {
                        origin.kind != SrcKind::Scalar
                            || !matches!(
                                ast[id].kind,
                                ExprKind::Binary {
                                    op: BinaryOp::And | BinaryOp::Or,
                                    ..
                                }
                            )
                    })
                    .max_by_key(|&id| ast[id].span.end)?;
                SourceNode::Expression(e)
            }
        };
        Some(Source {
            filename,
            src,
            ast,
            node,
        })
    }
}
