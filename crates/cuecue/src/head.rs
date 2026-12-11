//! The file `cue def` and `cue eval` print around a value: Go's export `toFile` (the package
//! clause and the file and package comments of the value's files) and the CUE encoder's
//! `--package` rule, added to the printed tree so that the formatter lays them out as Go's.

use cuecue_format::{Comment, Node, NodeId, Pos, RelPos, Tree};
use cuecue_load::{Instance, Interpretation};
use cuecue_syntax::{NodeKey, NodeKind, ParseOptions, Span, parse_file_with};

use crate::context::Context;
use crate::print::DefOutput;

/// A comment group of a source file, as Go's `ast.Clone` copies it: each comment with the
/// layout before it (none for a generated one).
#[derive(Clone, Debug)]
struct Group {
    comments: Vec<(String, RelPos)>,
    /// Go's `CommentGroup.Doc`, `Line` and `Position`.
    doc: bool,
    line: bool,
    position: i8,
}

/// The comments of a file as Go's `internal.FileComments` splits them, with its package name.
#[derive(Debug, Default)]
struct FileComments {
    package: Option<String>,
    docs: Vec<Group>,
    rest: Vec<Group>,
}

impl Context {
    /// Adds the file `cue` prints around `out` to it: with `inst` (`cue def` or `cue eval` of
    /// an instance) the package clause and file comments of its files (Go's export
    /// `toFile`), then `package` (`-p`) as the CUE encoder adds it to a file without a
    /// package clause.
    ///
    /// Placed with [`DefOutput::place`], the value is no longer the files: the field holding
    /// it takes their doc comments instead, as Go's export `extractDocs` gives a field
    /// whose value is a file.
    pub fn add_file_head(
        &self,
        out: &mut DefOutput,
        inst: Option<&Instance>,
        package: Option<&str>,
    ) {
        if let Some(f) = out.placed {
            for fc in inst
                .iter()
                .flat_map(|i| &i.files)
                .map(|f| self.file_comments(f))
            {
                for g in &fc.docs {
                    let cg = push_group(&mut out.tree, g);
                    out.tree.add_comment(f, cg);
                }
            }
            if let Some(p) = package {
                encoder_package(&mut out.tree, out.root, p);
            }
            return;
        }
        let mut files = Vec::new();
        match inst {
            Some(inst) if inst.data.is_empty() => {
                files.extend(inst.files.iter().map(|f| self.file_comments(f)));
            }
            // Schemas alone are Go's orphaned values, placed into a file of the instance
            // (`placeOrphans`) that has the comments of each file's first document and the
            // `-p` package.
            Some(inst)
                if inst.files.is_empty()
                    && inst
                        .data
                        .iter()
                        .all(|d| self.orphan_heads.contains_key(&d.path)) =>
            {
                for d in &inst.data {
                    let (i, text) = &self.orphan_heads[&d.path];
                    let mut fc = converted_comments(*i, text, package.is_some());
                    fc.package = package.map(str::to_owned);
                    files.push(fc);
                }
            }
            _ => {}
        }
        let (t, root) = (&mut out.tree, out.root);
        let name = to_file(t, root, files);
        if name.is_none()
            && let Some(p) = package
        {
            encoder_package(t, root, p);
        }
    }

    /// Go's `internal.FileComments` of a file of the instance.
    fn file_comments(&self, f: &cuecue_load::File) -> FileComments {
        let opts = ParseOptions::default().with_node_comments();
        let parsed = parse_file_with(&f.src, cuecue_syntax::FileId(0), &opts);
        let ast = &parsed.ast;
        let src = f.src.as_str();
        let group = |c: &cuecue_syntax::NodeComment| Group {
            comments: ast[c.comments]
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let rel = if i == 0 {
                        c.rel
                    } else {
                        cuecue_syntax::RelPos::of(src, s.start)
                    };
                    (s.text(src).trim_end().to_owned(), rel.into())
                })
                .collect(),
            doc: c.doc,
            line: c.line,
            position: c.position,
        };
        let mut out = FileComments {
            package: f.package.clone().filter(|p| p != "_"),
            ..FileComments::default()
        };
        if let Some(i) = self.interpreted.get(&(f.path.clone(), f.src.clone())) {
            let mut fc = converted_comments(*i, src, out.package.is_some());
            fc.package = out.package;
            return finish(fc);
        }
        if let Some(p) = ast.file.package {
            let kw = src[..p.span.start as usize].rfind("package").unwrap_or(0);
            let key = NodeKey::new(
                NodeKind::Package,
                Span::new(u32::try_from(kw).unwrap_or(0), p.span.end),
            );
            out.docs.extend(ast.node_comments(key).iter().map(group));
        }
        for c in ast.node_comments(NodeKey::new(NodeKind::File, Span::default())) {
            if c.doc {
                out.docs.push(group(c));
            } else {
                out.rest.push(group(c));
            }
        }
        if ast.file.package.is_none() {
            out.package = None;
        }
        finish(out)
    }
}

/// Go's export `toFile` with `AddPackage`: the comments of `files` on the package clause,
/// which is added if they name a package, else on the file. Returns the package name.
fn to_file(t: &mut Tree<'static>, root: NodeId, files: Vec<FileComments>) -> Option<String> {
    let mut name = None;
    let placeholder = ident(t, "");
    let pkg = t.push(Node::Package {
        // Go: so that the file comment does not attach to the clause without its own.
        pos: Pos::rel_only(RelPos::NewSection),
        name: placeholder,
    });
    for fc in files {
        if name.is_none() {
            name.clone_from(&fc.package);
        }
        for g in fc.docs {
            let cg = push_group(t, &g);
            // Go: a new line between the previous file comment and the package comments.
            set_leading_rel(t, cg, RelPos::NewSection);
            t.add_comment(pkg, cg);
        }
        for g in fc.rest {
            let cg = push_group(t, &g);
            t.add_comment(root, cg);
        }
    }
    if let Some(n) = &name {
        let id = ident(t, n);
        if let Node::Package { name, .. } = t.node_mut(pkg) {
            *name = id;
        }
        if let Node::File { decls } = t.node_mut(root) {
            decls.insert(0, pkg);
        }
        let cgs = merge_docs(t, t.comments(pkg).to_vec());
        t.set_comments(pkg, cgs);
    } else {
        for cg in t.comments(root).to_vec() {
            t.add_comment(pkg, cg);
        }
        let cgs = merge_docs(t, t.comments(pkg).to_vec());
        t.set_comments(root, cgs);
    }
    name
}

/// The CUE encoder's `--package`: a package clause for a file without one, which takes the
/// file's doc comment (`internal.FileComments`) and goes after its leading attributes.
fn encoder_package(t: &mut Tree<'static>, root: NodeId, name: &str) {
    let (mut docs, mut rest): (Vec<NodeId>, Vec<NodeId>) =
        t.comments(root).iter().partition(|&&cg| t.cg_doc(cg));
    if docs.is_empty() && !rest.is_empty() {
        // Go uses a copy of the first file comment as the doc comment.
        let first = rest.remove(0);
        if let Node::CommentGroup {
            line,
            position,
            list,
            ..
        } = t.node(first).clone()
        {
            docs.push(t.push(Node::CommentGroup {
                doc: true,
                line,
                position,
                list,
            }));
        }
    }
    let id = ident(t, name);
    let pkg = t.push(Node::Package {
        pos: Pos::rel_only(RelPos::NewSection),
        name: id,
    });
    t.set_comments(pkg, docs);
    t.set_comments(root, rest);
    let Node::File { decls } = t.node(root) else {
        return;
    };
    let at = decls
        .iter()
        .take_while(|&&d| matches!(t.node(d), Node::Attribute { .. }))
        .count();
    if let Node::File { decls } = t.node_mut(root) {
        decls.insert(at, pkg);
    }
}

fn ident(t: &mut Tree<'static>, name: &str) -> NodeId {
    let name = t.intern(name);
    t.push(Node::Ident {
        pos: Pos::NONE,
        name,
    })
}

fn push_group(t: &mut Tree<'static>, g: &Group) -> NodeId {
    let list = g
        .comments
        .iter()
        .map(|(text, rel)| Comment {
            slash: Pos::rel_only(*rel),
            text: t.intern(text),
        })
        .collect();
    t.push(Node::CommentGroup {
        doc: g.doc,
        line: g.line,
        position: g.position,
        list,
    })
}

/// Go's `setLeadingRelPos`.
fn set_leading_rel(t: &mut Tree<'static>, cg: NodeId, rel: RelPos) {
    if let Node::CommentGroup { list, .. } = t.node_mut(cg)
        && let Some(c) = list.first_mut()
    {
        c.slash = c.slash.with_rel(rel);
    }
}

/// Go's export `mergeDocs`: the doc comments joined into the first (with a `//` line between),
/// placed first, then the others.
fn merge_docs(t: &mut Tree<'static>, cgs: Vec<NodeId>) -> Vec<NodeId> {
    if cgs.len() <= 1 || !cgs.iter().any(|&cg| t.cg_doc(cg)) {
        return cgs;
    }
    let mut doc: Option<NodeId> = None;
    let mut rest = Vec::new();
    for cg in cgs {
        if !t.cg_doc(cg) {
            rest.push(cg);
            continue;
        }
        let Some(d) = doc else {
            doc = Some(cg);
            continue;
        };
        let more = match t.node(cg) {
            Node::CommentGroup { list, .. } => list.clone(),
            _ => Vec::new(),
        };
        let sep = Comment {
            slash: Pos::NONE,
            text: t.intern("//"),
        };
        if let Node::CommentGroup { list, .. } = t.node_mut(d) {
            list.push(sep);
            list.extend(more);
        }
    }
    doc.into_iter().chain(rest).collect()
}

/// The comments of a converted schema: where Go's generator attaches its title (the leading
/// comment), which the text cannot show. JSON Schema makes it a file comment; `OpenAPI` the
/// package clause's doc, or, without a package, a comment declaration that is not printed.
fn converted_comments(i: Interpretation, src: &str, package: bool) -> FileComments {
    let parsed = cuecue_syntax::parse_file(src, cuecue_syntax::FileId(0));
    let ast = &parsed.ast;
    let mut out = FileComments::default();
    let lead = ast
        .comments()
        .first()
        .filter(|g| src[..g.span.start as usize].trim().is_empty());
    let Some(g) = lead else {
        return out;
    };
    // Generated comments have no position.
    let comments = ast[g.comments]
        .iter()
        .map(|s| (s.text(src).trim_end().to_owned(), RelPos::None))
        .collect();
    let group = |doc| Group {
        comments,
        doc,
        line: false,
        position: 0,
    };
    match i {
        Interpretation::OpenApi if package => out.docs.push(group(true)),
        Interpretation::OpenApi => {}
        _ => out.rest.push(group(false)),
    }
    out
}

/// The end of `FileComments`: without a package and doc comments, the first file comment
/// is the doc comment.
fn finish(mut fc: FileComments) -> FileComments {
    if fc.package.is_none() && fc.docs.is_empty() && !fc.rest.is_empty() {
        let mut d = fc.rest.remove(0);
        d.doc = true;
        fc.docs.push(d);
    }
    fc
}
