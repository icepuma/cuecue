//! The file `cue def` and `cue eval` print around a value: Go's export `toFile` (the package
//! clause and the file and package comments of the value's files) and the CUE encoder's
//! `--package` rule.

use cuecue_load::{Instance, Interpretation};
use cuecue_syntax::{NodeKey, NodeKind, ParseOptions, Span, parse_file_with};

use crate::context::Context;

/// A comment group, as lines.
#[derive(Clone, Debug)]
struct Group {
    lines: Vec<String>,
    /// Go's `CommentGroup.Doc`.
    doc: bool,
    /// Printed with a blank line after it (its source had one; generated comments have no
    /// position and none).
    gap: bool,
    /// Where the group goes around the package clause.
    place: Place,
}

/// Go's `Position` and `Line` of a comment group of the package clause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Before the clause (`Position` 0).
    Before,
    /// After it, on its line if `Line`.
    After { line: bool },
}

/// The comments of a file as Go's `internal.FileComments` splits them, with its package name.
#[derive(Debug, Default)]
struct FileComments {
    package: Option<String>,
    docs: Vec<Group>,
    rest: Vec<Group>,
}

impl Context {
    /// Wraps the printed value `body` in the file `cue` prints: with `inst` (`cue def` of an
    /// instance) the package clause and file comments of its files (Go's export `toFile`),
    /// then `package` (`-p`) as the CUE encoder adds it to a file without a package clause.
    pub fn file_text(&self, inst: Option<&Instance>, package: Option<&str>, body: &str) -> String {
        let (mut name, mut comments, mut pkg_docs) = (None, Vec::new(), Vec::new());
        let mut add = |fc: FileComments| {
            if name.is_none() {
                name.clone_from(&fc.package);
            }
            pkg_docs.extend(fc.docs);
            comments.extend(fc.rest);
        };
        match inst {
            Some(inst) if inst.data.is_empty() => {
                for f in &inst.files {
                    add(self.file_comments(f));
                }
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
                    add(fc);
                }
            }
            _ => {}
        }
        if let Some(name) = name {
            return render(&comments, Some((&name, &merge_docs(pkg_docs))), body, false);
        }
        // Without a package the package comments go first, then the file's (`toFile`).
        pkg_docs.append(&mut comments);
        let comments = merge_docs(pkg_docs);
        match package {
            // The encoder's clause takes the file's doc comment (`FileComments`).
            Some(p) => {
                let (docs, rest) = split(comments);
                render(&rest, Some((p, &docs)), body, true)
            }
            None => render(&comments, None, body, false),
        }
    }

    /// Go's `internal.FileComments` of a file of the instance.
    fn file_comments(&self, f: &cuecue_load::File) -> FileComments {
        let opts = ParseOptions::default().with_node_comments();
        let parsed = parse_file_with(&f.src, cuecue_syntax::FileId(0), &opts);
        let ast = &parsed.ast;
        let src = f.src.as_str();
        let group = |c: &cuecue_syntax::NodeComment, gap: bool| Group {
            lines: ast[c.comments]
                .iter()
                .map(|s| s.text(src).trim_end().to_owned())
                .collect(),
            doc: c.doc,
            gap,
            place: Place::Before,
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
            out.docs
                .extend(ast.node_comments(key).iter().map(|c| Group {
                    place: if c.position > 0 {
                        Place::After { line: c.line }
                    } else {
                        Place::Before
                    },
                    ..group(c, true)
                }));
        }
        for c in ast.node_comments(NodeKey::new(NodeKind::File, Span::default())) {
            if c.doc {
                out.docs.push(group(c, true));
            } else {
                out.rest.push(group(c, true));
            }
        }
        if ast.file.package.is_none() {
            out.package = None;
        }
        finish(out)
    }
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
    let lines: Vec<String> = ast[g.comments]
        .iter()
        .map(|s| s.text(src).trim_end().to_owned())
        .collect();
    match i {
        Interpretation::OpenApi if package => out.docs.push(Group {
            lines,
            doc: true,
            gap: false,
            place: Place::Before,
        }),
        Interpretation::OpenApi => {}
        _ => out.rest.push(Group {
            lines,
            doc: false,
            gap: false,
            place: Place::Before,
        }),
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

/// `FileComments` of an output file without a package: its doc comments, else its first
/// comment, and the rest.
fn split(comments: Vec<Group>) -> (Vec<Group>, Vec<Group>) {
    let (mut docs, mut rest): (Vec<Group>, Vec<Group>) = comments.into_iter().partition(|g| g.doc);
    if docs.is_empty() && !rest.is_empty() {
        let mut d = rest.remove(0);
        d.doc = true;
        docs.push(d);
    }
    (docs, rest)
}

/// Go's export `mergeDocs`: the doc comments joined into one (with a `//` line between), first,
/// then the others.
fn merge_docs(comments: Vec<Group>) -> Vec<Group> {
    if comments.len() <= 1 || !comments.iter().any(|g| g.doc) {
        return comments;
    }
    let mut doc: Option<Group> = None;
    let mut rest = Vec::new();
    for c in comments {
        if !c.doc {
            rest.push(c);
            continue;
        }
        match &mut doc {
            None => doc = Some(c),
            Some(d) => {
                d.lines.push("//".to_owned());
                d.lines.extend(c.lines);
                d.gap = c.gap;
            }
        }
    }
    doc.into_iter().chain(rest).collect()
}

/// Prints the file: its comments, the package clause with its doc comment, and `body`. With
/// `after_attrs` (the encoder's clause) the clause follows the body's leading attributes.
fn render(
    comments: &[Group],
    pkg: Option<(&str, &[Group])>,
    body: &str,
    after_attrs: bool,
) -> String {
    let mut out = String::new();
    let (attrs, rest) = if after_attrs {
        leading_attrs(body)
    } else {
        ("", body)
    };
    out.push_str(attrs);
    for (i, g) in comments.iter().enumerate() {
        if !out.is_empty() && i == 0 {
            out.push('\n');
        }
        for l in &g.lines {
            out.push_str(l);
            out.push('\n');
        }
        let last = i + 1 == comments.len();
        if g.gap && !(last && pkg.is_some()) {
            out.push('\n');
        }
    }
    let Some((name, docs)) = pkg else {
        out.push_str(rest);
        return out;
    };
    // The clause starts a new section.
    if !out.is_empty() && !out.ends_with("\n\n") {
        out.push('\n');
    }
    for g in docs.iter().filter(|g| g.place == Place::Before) {
        for l in &g.lines {
            out.push_str(l);
            out.push('\n');
        }
    }
    out.push_str("package ");
    out.push_str(name);
    // The comments after the clause: a line comment on its line, the others each in a
    // new section (`setLeadingRelPos(c, token.NewSection)`).
    for (i, g) in docs.iter().filter(|g| g.place != Place::Before).enumerate() {
        if i == 0 && g.place == (Place::After { line: true }) {
            out.push(' ');
        } else {
            out.push_str("\n\n");
        }
        out.push_str(&g.lines.join("\n"));
    }
    out.push('\n');
    if !rest.trim().is_empty() {
        out.push('\n');
        out.push_str(rest);
    }
    out
}

/// The leading attribute declarations of printed CUE, and the rest.
fn leading_attrs(body: &str) -> (&str, &str) {
    let parsed = cuecue_syntax::parse_file(body, cuecue_syntax::FileId(0));
    let ast = &parsed.ast;
    let Some(last) = ast[ast.file.attrs].last() else {
        return ("", body);
    };
    let end = body[last.span.end as usize..]
        .find('\n')
        .map_or(body.len(), |i| last.span.end as usize + i + 1);
    let (a, r) = body.split_at(end);
    (a, r.trim_start_matches('\n'))
}
