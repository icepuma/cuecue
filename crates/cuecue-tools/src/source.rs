//! A parsed file in rewritable form.

use cuecue_format::{FormatOptions, Node, NodeId, Tree};
use cuecue_syntax::version::FileExperiments;
use cuecue_syntax::{Diagnostic, FileId, ParseOptions};

use crate::astutil::{self, Refs};

/// A CUE file as Go's `ast.File` holds it: the syntax tree, the resolution of its
/// identifiers, and the experiments it is written for.
#[derive(Debug)]
pub struct SourceFile<'a> {
    pub tree: Tree<'a>,
    /// The [`Node::File`].
    pub root: NodeId,
    pub refs: Refs,
    /// Go's `File.Experiment`: those the file was parsed with, until a rewrite records the
    /// ones it is written for now (`File.SetExperiments`).
    pub experiments: FileExperiments,
}

impl<'a> SourceFile<'a> {
    /// Parses `src` at language `version` (the latest if `None`) with comments, as
    /// `parser.ParseFile(.., parser.ParseComments, parser.Version(v))` does, and resolves its
    /// identifiers.
    ///
    /// # Errors
    /// The syntax errors of the file.
    pub fn parse(src: &'a str, version: Option<&str>) -> Result<Self, Vec<Diagnostic>> {
        let mut opts = ParseOptions::default().with_node_comments();
        if let Some(v) = version {
            opts = opts.with_version(v);
        }
        let r = cuecue_syntax::parse_file_with(src, FileId(0), &opts);
        if !r.diagnostics.is_empty() {
            return Err(r.diagnostics);
        }
        let (mut tree, root) = cuecue_format::lower(&r.ast, src);
        let mut refs = Refs::default();
        astutil::resolve(&mut tree, root, &mut refs);
        Ok(SourceFile {
            tree,
            root,
            refs,
            experiments: r.ast.experiments(),
        })
    }

    /// Prints the file as Go's `format.Node` does.
    pub fn format(&mut self) -> String {
        cuecue_format::print(&mut self.tree, self.root, &FormatOptions::default())
    }

    /// The declarations of the file.
    pub fn decls(&self) -> &[NodeId] {
        match self.tree.node(self.root) {
            Node::File { decls } => decls,
            _ => &[],
        }
    }

    /// Go's `File.PackageName`: the package clause's name, `""` for none or `_`.
    pub fn package_name(&self) -> String {
        for &d in self.decls() {
            match self.tree.node(d) {
                Node::Package { name, .. } => {
                    let n = astutil::ident_name(&self.tree, *name).unwrap_or_default();
                    return if n == "_" {
                        String::new()
                    } else {
                        n.to_owned()
                    };
                }
                Node::CommentGroup { .. } | Node::Attribute { .. } => {}
                _ => return String::new(),
            }
        }
        String::new()
    }
}
