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
        let (f, diags, _) = Self::parse_partial(src, version);
        if diags.is_empty() { Ok(f) } else { Err(diags) }
    }

    /// Like [`SourceFile::parse`], but also returns the tree of a file with syntax errors, as
    /// far as the parser got, and whether the parser gave up: then, as Go's `ParseFile`
    /// returns an empty file without a name, the tree is empty.
    pub fn parse_partial(src: &'a str, version: Option<&str>) -> (Self, Vec<Diagnostic>, bool) {
        let mut opts = ParseOptions::default().with_node_comments();
        if let Some(v) = version {
            opts = opts.with_version(v);
        }
        let r = cuecue_syntax::parse_file_with(src, FileId(0), &opts);
        let (f, _) = if r.aborted {
            Self::from_ast(&cuecue_syntax::Ast::default(), src)
        } else {
            Self::from_ast(&r.ast, src)
        };
        (f, r.diagnostics, r.aborted)
    }

    /// The file `ast`, parsed from `src` with node comments, and its unresolved identifiers.
    pub fn from_ast(ast: &cuecue_syntax::Ast, src: &'a str) -> (Self, Vec<NodeId>) {
        let (mut tree, root) = cuecue_format::lower(ast, src);
        let mut refs = Refs::default();
        let unresolved = astutil::resolve(&mut tree, root, &mut refs);
        (
            SourceFile {
                tree,
                root,
                refs,
                experiments: ast.experiments(),
            },
            unresolved,
        )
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
