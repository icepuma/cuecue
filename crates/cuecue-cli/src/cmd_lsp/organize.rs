//! Merge imports without reformatting the rest of the editor buffer.
//! See internal/lsp/cache/organizeimports.go.
use cuecue_format::{Comment, Node, NodeId, Pos, RelPos, Tree};
use cuecue_registry::{ImportPath, is_stdlib_package};
use cuecue_tools::{SourceFile, astutil};
use std::collections::{HashMap, HashSet};

// Import comment slots in the parser and pretty printer.
const DOC: i8 = 0;
const SUFFIX: i8 = 2;
const AFTER_RPAREN: i8 = 5;

fn offset(tree: &Tree<'_>, id: NodeId) -> usize {
    tree.pos(id).offset().unwrap_or_default() as usize
}

fn region(tree: &Tree<'_>, decls: &[NodeId]) -> Option<(usize, usize)> {
    let first = *decls.first()?;
    let last = *decls.last()?;
    let mut start = offset(tree, first);
    for &cg in tree.comments(first) {
        if tree.cg_position(cg) == DOC {
            start = start.min(offset(tree, cg));
        }
    }
    let Node::ImportDecl { specs, rparen, .. } = tree.node(last) else {
        return None;
    };
    let mut end = if let Some(close) = rparen.offset() {
        close as usize + 1
    } else {
        let Node::ImportSpec { path, .. } = tree.node(*specs.last()?) else {
            return None;
        };
        let Node::BasicLit { value, .. } = tree.node(*path) else {
            return None;
        };
        offset(tree, *path) + tree.text(*value).len()
    };
    for &node in std::iter::once(&last).chain(specs) {
        for &cg in tree.comments(node) {
            if matches!(tree.node(cg), Node::CommentGroup { line: true, .. })
                && offset(tree, cg) >= end
            {
                let last = tree.cg_list(cg).last()?;
                end = last.slash.offset()? as usize + tree.text(last.text).len();
            }
        }
    }
    Some((start, end))
}

fn breaks(pos: Pos) -> usize {
    match pos.rel() {
        RelPos::NewSection => 2,
        RelPos::Newline => 1,
        _ => 0,
    }
}

struct Import {
    id: NodeId,
    run: usize,
    module: bool,
    path: String,
}

// Compute run boundaries before discarding unused imports. In particular,
// two adjacent single-line declarations may form one run.
fn sorted_imports(
    tree: &Tree<'_>,
    decls: &[NodeId],
    used: &HashSet<NodeId>,
) -> Option<Vec<Import>> {
    let mut kept = Vec::new();
    let mut run = 0;
    let mut gap = 2;
    for &d in decls {
        let Node::ImportDecl {
            import,
            lparen,
            specs,
            rparen,
        } = tree.node(d)
        else {
            return None;
        };
        for &cg in tree.comments(d) {
            if tree.cg_position(cg) == DOC {
                gap += breaks(tree.pos(cg));
            }
        }
        gap += breaks(*import) + breaks(*lparen);
        for &id in specs {
            let lead = tree
                .comments(id)
                .iter()
                .copied()
                .find(|&cg| tree.cg_position(cg) == DOC && tree.cg_doc(cg))
                .unwrap_or(id);
            if gap + breaks(tree.pos(lead)) != 1 {
                run += 1;
            }
            gap = 0;
            if used.contains(&id) {
                let Node::ImportSpec { path, .. } = tree.node(id) else {
                    return None;
                };
                let Node::BasicLit { value, .. } = tree.node(*path) else {
                    return None;
                };
                let path = tree.text(*value).to_owned();
                let info = astutil::parse_import_spec(tree, id)?;
                let module = !is_stdlib_package(&ImportPath::parse(&info.id).path);
                kept.push(Import {
                    id,
                    run,
                    module,
                    path,
                });
            }
        }
        gap += breaks(*rparen);
    }
    kept.sort_by(|a, b| (a.run, a.module, &a.path).cmp(&(b.run, b.module, &b.path)));
    Some(kept)
}

fn move_comment(tree: &mut Tree<'_>, cg: NodeId, slot: i8) {
    if let Node::CommentGroup {
        position,
        doc,
        line,
        ..
    } = tree.node_mut(cg)
    {
        *position = slot;
        *doc = false;
        *line = false;
    }
}

#[derive(Default)]
struct Comments {
    docs: Vec<NodeId>,
    parens: Vec<NodeId>,
    after: Vec<NodeId>,
    front: Vec<NodeId>,
    end: Vec<NodeId>,
    headers: HashMap<NodeId, Vec<(NodeId, bool)>>,
}

impl Comments {
    fn collect(tree: &mut Tree<'_>, decls: &[NodeId], kept: &[Import], end: usize) -> Self {
        let mut comments = Self::default();
        let mut detached = Vec::new();
        let ids: HashSet<_> = kept.iter().map(|s| s.id).collect();
        for (i, &d) in decls.iter().enumerate() {
            for &cg in tree.comments(d) {
                if offset(tree, cg) >= end {
                    continue;
                }
                let line = matches!(tree.node(cg), Node::CommentGroup { line: true, .. });
                match tree.cg_position(cg) {
                    DOC if tree.cg_doc(cg) => comments.docs.push(cg),
                    pos if line && pos >= SUFFIX && i == 0 => comments.parens.push(cg),
                    SUFFIX if line => detached.push((cg, true)),
                    pos if line && pos > SUFFIX => comments.after.push(cg),
                    _ => detached.push((cg, false)),
                }
            }
            let Node::ImportDecl { specs, .. } = tree.node(d) else {
                continue;
            };
            for spec in specs.clone() {
                let mut direct = Vec::new();
                for &cg in tree.comments(spec) {
                    let off = offset(tree, cg);
                    if off >= end {
                        continue;
                    }
                    if tree.cg_position(cg) == DOC && tree.cg_doc(cg)
                        || matches!(tree.node(cg), Node::CommentGroup { line: true, .. })
                        || ids.contains(&spec)
                            && off > offset(tree, spec)
                            && tree.pos(cg).rel() == RelPos::Newline
                    {
                        direct.push(cg);
                    } else {
                        detached.push((cg, false));
                    }
                }
                tree.set_comments(spec, direct);
            }
        }

        // Detached headers follow the first surviving run below them, but
        // never move into a different pair of parentheses.
        detached.sort_by_key(|&(cg, _)| offset(tree, cg));
        for (cg, glued) in detached {
            let at = offset(tree, cg);
            let close = decls.iter().find_map(|&d| {
                let Node::ImportDecl { lparen, rparen, .. } = tree.node(d) else {
                    return None;
                };
                let right = rparen.offset()? as usize;
                ((lparen.offset()? as usize) < at && at < right).then_some(right)
            });
            let Some(close) = close else {
                comments.front.push(cg);
                continue;
            };
            let target = kept
                .iter()
                .find(|s| (at + 1..close).contains(&offset(tree, s.id)));
            if let Some(target) = target {
                if kept.len() == 1 && !glued {
                    comments.front.push(cg);
                } else {
                    comments
                        .headers
                        .entry(target.id)
                        .or_default()
                        .push((cg, glued));
                }
            } else {
                comments.end.push(cg);
            }
        }
        comments
    }

    fn arrange(&mut self, tree: &mut Tree<'_>, kept: &[Import]) {
        let mut previous = None;
        for spec in kept {
            let group = (spec.run, spec.module);
            let opens = previous.replace(group).is_some_and(|p| p != group);
            let mut lead = if opens {
                RelPos::NewSection
            } else {
                RelPos::Newline
            };
            let mut groups = Vec::new();
            for (cg, glued) in self.headers.remove(&spec.id).unwrap_or_default() {
                move_comment(tree, cg, DOC);
                let sep = if glued {
                    RelPos::Newline
                } else {
                    RelPos::NewSection
                };
                tree.set_rel(
                    cg,
                    if groups.is_empty() && opens {
                        RelPos::NewSection
                    } else {
                        sep
                    },
                );
                lead = sep;
                groups.push(cg);
            }
            let own = tree.comments(spec.id);
            let first = own
                .iter()
                .copied()
                .find(|&cg| tree.cg_position(cg) == DOC)
                .unwrap_or(spec.id);
            groups.extend_from_slice(own);
            if kept.len() == 1 {
                groups.retain(|&cg| {
                    if tree.cg_position(cg) == DOC {
                        self.docs.push(cg);
                        false
                    } else {
                        true
                    }
                });
                tree.set_rel(spec.id, RelPos::None);
            } else {
                tree.set_rel(first, lead);
            }
            tree.set_comments(spec.id, groups);
        }
    }

    fn merge(mut self, tree: &mut Tree<'_>, kept: &[Import]) -> Vec<NodeId> {
        self.arrange(tree, kept);
        let merged = tree.push(Node::ImportDecl {
            import: Pos::NONE,
            lparen: Pos::NONE,
            rparen: Pos::NONE,
            specs: kept.iter().map(|s| s.id).collect(),
        });
        if !self.docs.is_empty() {
            self.docs.sort_by_key(|&cg| offset(tree, cg));
            let separator = Comment {
                slash: Pos::NONE,
                text: tree.intern("//"),
            };
            let mut list = Vec::new();
            for cg in self.docs {
                if !list.is_empty() {
                    list.push(separator);
                }
                list.extend_from_slice(tree.cg_list(cg));
            }
            let doc = tree.push(Node::CommentGroup {
                doc: true,
                line: false,
                position: DOC,
                list,
            });
            tree.set_rel(doc, RelPos::NewSection);
            tree.add_comment(merged, doc);
        }
        for cg in self.parens {
            tree.add_comment(merged, cg);
        }
        for cg in self.end {
            match kept {
                [] => self.front.push(cg),
                [_] => {
                    move_comment(tree, cg, AFTER_RPAREN);
                    tree.add_comment(merged, cg);
                }
                [.., last] => {
                    move_comment(tree, cg, SUFFIX);
                    tree.add_comment(last.id, cg);
                }
            }
        }
        for cg in self.after {
            move_comment(tree, cg, AFTER_RPAREN);
            tree.set_rel(cg, RelPos::Newline);
            tree.add_comment(merged, cg);
        }
        self.front.sort_by_key(|&cg| offset(tree, cg));
        for &cg in &self.front {
            move_comment(tree, cg, DOC);
            tree.set_rel(cg, RelPos::NewSection);
        }
        if !kept.is_empty() {
            self.front.push(merged);
        }
        self.front
    }
}

pub(super) fn organize(src: &str, mut file: SourceFile<'_>) -> Option<String> {
    let tree = &mut file.tree;
    let decls = astutil::import_decls(tree, file.root);
    if decls.is_empty() {
        return Some(src.to_owned());
    }
    let (start, end) = region(tree, &decls)?;
    let used = file.refs.targets().collect();
    let kept = sorted_imports(tree, &decls, &used)?;
    let comments = Comments::collect(tree, &decls, &kept, end);
    let parts = comments.merge(tree, &kept);
    let newline = super::actions::newline(src);
    let before = src.get(..start)?;
    let after = src.get(end..)?;
    if parts.is_empty() {
        let prefix = before.trim_end_matches(['\r', '\n']);
        let suffix = after.trim_start_matches(['\r', '\n', '\t', ' ']);
        return Some(if prefix.is_empty() {
            suffix.to_owned()
        } else if suffix.is_empty() {
            format!("{prefix}{newline}")
        } else {
            format!("{prefix}{newline}{newline}{suffix}")
        });
    }
    file.root = tree.push(Node::File { decls: parts });
    let rendered = file.format();
    let body = rendered.trim_end_matches('\n').replace('\n', newline);
    Some(format!("{before}{body}{after}"))
}

#[cfg(test)]
mod tests {
    fn organize(src: &str) -> Option<String> {
        super::organize(src, cuecue_tools::SourceFile::parse(src, None).ok()?)
    }

    #[test]
    fn imports_use_resolved_names() {
        let src = "package p\r\nimport s \"strings\"\r\nimport \"math\"\r\n\r\nx:{math:1,y:math}\r\nz:s.ToUpper(\"a\")\r\n";
        let expected = src.replace("import \"math\"\r\n", "");
        assert_eq!(organize(src), Some(expected));
        assert_eq!(organize("package p\nimport \"math\"\nx: {"), None);
        assert_eq!(
            organize("package p\nimport \"math\"\nx:1"),
            Some("package p\n\nx:1".to_owned())
        );
    }

    #[test]
    fn headers_and_attached_comments_follow_groups() {
        let src = "package p\n\nimport (\n\t\"list\"\n\n\t// section\n\n\t// schema\n\t\"mod.com/b\"\n\t\"strings\"\n\t\"mod.com/a\" // trailing\n)\n\nx:[a,b,list,strings]\n";
        let expected = "package p\n\nimport (\n\t\"list\"\n\n\t// section\n\n\t\"strings\"\n\n\t\"mod.com/a\" // trailing\n\t// schema\n\t\"mod.com/b\"\n)\n\nx:[a,b,list,strings]\n";
        assert_eq!(organize(src).as_deref(), Some(expected));
        assert_eq!(organize(expected).as_deref(), Some(expected));
    }
}
