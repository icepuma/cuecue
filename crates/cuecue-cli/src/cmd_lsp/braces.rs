//! Add or remove one layer of struct braces at a field label.
use cuecue_format::{Node, NodeId, Tree};
use cuecue_tools::{SourceFile, astutil};
use std::ops::Range;

fn span(tree: &Tree<'_>, id: NodeId) -> Option<Range<usize>> {
    Some(tree.pos(id).offset()? as usize..astutil::end_pos(tree, id).offset()? as usize)
}

// A chained field has an implicit struct parent. A top-level field has
// a file parent and does not qualify. Walk children first because a
// computed label can contain another struct with its own field labels.
pub(super) fn target(file: &SourceFile<'_>, src: &str, at: usize) -> Option<Target> {
    let mut found = None;
    let tree = &file.tree;
    tree.walk(file.root, &mut |_, _| true, &mut |tree, node| {
        if found.is_some() {
            return;
        }
        let Node::Struct { elts, .. } = tree.node(node) else {
            return;
        };
        for &id in elts {
            if let Node::Field(field) = tree.node(id)
                && let Some(label) = field.label.and_then(|l| span(tree, l))
                && (label.start..=label.end).contains(&at)
            {
                found = Some((node, id));
                return;
            }
        }
    });
    let (parent, id) = found?;
    let Node::Struct {
        elts,
        hash,
        lbrace,
        rbrace,
    } = tree.node(parent)
    else {
        return None;
    };
    if elts.len() != 1 {
        return None;
    }
    let field = span(tree, id)?;
    let braces = match (lbrace.offset(), rbrace.offset()) {
        // Removing the hash of a closed struct would change its constraints.
        (Some(l), Some(r)) if !hash.is_valid() && src.as_bytes().get(r as usize) == Some(&b'}') => {
            Some(l as usize..r as usize + 1)
        }
        _ => None,
    };
    Some(Target { field, braces })
}

pub(super) struct Target {
    field: Range<usize>,
    braces: Option<Range<usize>>,
}

impl Target {
    pub(super) fn can_remove(&self) -> bool {
        self.braces.is_some()
    }

    pub(super) fn convert(&self, src: &str, remove: bool) -> Option<String> {
        let edit = if remove {
            self.braces.as_ref()?
        } else {
            &self.field
        };
        let newline = super::actions::newline(src);
        let prefix = src.get(..edit.start)?;
        let line = prefix.rsplit('\n').next()?;
        let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
        let text = src.get(self.field.clone())?;
        let mut out = prefix.to_owned();
        if remove {
            // Like Go, retain only the field's own span inside the braces.
            for (i, s) in text.lines().enumerate() {
                if i > 0 {
                    out.push_str(newline);
                    out.push_str(indent);
                    out.push('\t');
                }
                out.push_str(s.strip_prefix(indent).unwrap_or(s));
            }
        } else {
            out.push('{');
            out.push_str(newline);
            for s in text.split_inclusive('\n') {
                out.push_str(indent);
                out.push('\t');
                out.push_str(s);
            }
            if !text.ends_with('\n') {
                out.push_str(newline);
            }
            out.push_str(indent);
            out.push('}');
        }

        // A following declaration moves to its own line, replacing a comma.
        let rest = src.get(edit.end..)?.trim_start_matches([',', ' ', '\t']);
        if !rest.is_empty() && !rest.starts_with(newline) {
            out.push_str(newline);
            out.push_str(indent);
        }
        out.push_str(rest);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    fn convert(src: &str, at: usize, remove: bool) -> Option<String> {
        let (file, _, _) = cuecue_tools::SourceFile::parse_partial(src, None);
        super::target(&file, src, at)?.convert(src, remove)
    }

    #[test]
    fn struct_braces() {
        for (input, label, expanded, collapsed) in [
            (
                "foo: bar: \"baz\"\n",
                "bar",
                "foo: {\n\tbar: \"baz\"\n}\n",
                "foo: bar: \"baz\"\n",
            ),
            (
                "a: [{x: y: z: _, w: \"foo\"}.w]: {}\n",
                "y",
                "a: [{x: {\n\ty: z: _\n}\nw: \"foo\"}.w]: {}\n",
                "a: [{x: y: z: _\nw: \"foo\"}.w]: {}\n",
            ),
            (
                "  a: b: _, x: y: _\n",
                "b",
                "  a: {\n  \tb: _\n  }\n  x: y: _\n",
                "  a: b: _\n  x: y: _\n",
            ),
            (
                "a:\n\tb: _\n",
                "b",
                "a:\n\t{\n\t\tb: _\n\t}\n",
                "a:\n\tb: _\n",
            ),
            (
                "  foo: bar: {\n\t\"baz\"\n}\n",
                "bar",
                "  foo: {\n  \tbar: {\n  \t\t\"baz\"\n  \t}\n  }\n",
                "  foo: bar: {\n  \t\t\t\"baz\"\n  \t\t}\n",
            ),
            ("a: \"🌍\": 1", "🌍", "a: {\n\t\"🌍\": 1\n}", "a: \"🌍\": 1"),
        ] {
            for (src, want, remove) in [(input, expanded, false), (expanded, collapsed, true)] {
                for eol in ["\n", "\r\n"] {
                    let expected_eol = if src.contains('\n') { eol } else { "\n" };
                    let src = src.replace('\n', eol);
                    let at = src.find(label).expect("label");
                    assert_eq!(
                        convert(&src, at, remove),
                        Some(want.replace('\n', expected_eol)),
                        "{src:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn only_single_field_structs() {
        for (src, at) in [("a: b: 1", 0), ("a: b: 1", 6), ("a: {b: 1, c: 2}", 4)] {
            for remove in [false, true] {
                assert_eq!(convert(src, at, remove), None);
            }
        }
        let closed = "@experiment(openlists)\n\na: #{b: 1}\n";
        assert_eq!(
            convert(closed, closed.find('b').expect("label"), true),
            None
        );
        assert_eq!(convert("a: b: 1", 3, true), None);
    }

    #[test]
    fn remove_only_keeps_the_field_span() {
        let src = "a: {\n\t// doc\n\tb: 1 // value\n}\n";
        assert_eq!(
            convert(src, src.find('b').expect("label"), true).as_deref(),
            Some("a: b: 1\n")
        );
    }
}
