//! Width-driven layout of CUE expressions assembled by the hover renderer.
use cuecue_format::{Node, generated_tree, pretty_expr};

pub(super) fn format(src: &str) -> String {
    // Parse in value position, where a field chain or legacy alias can be
    // an expression. The surrounding declaration is never printed.
    let input = format!("@experiment(try)\nvalue: {src}");
    // A single hover can include declarations from different modules.
    // Retry legacy prefix aliases with the last grammar that accepts them.
    let Ok((mut tree, file)) =
        generated_tree(&input, None).or_else(|_| generated_tree(&input, Some("v0.17.0")))
    else {
        return src.trim().to_owned();
    };
    let Node::File { decls } = tree.node(file) else {
        return src.trim().to_owned();
    };
    let Some(value) = decls.iter().find_map(|&decl| match tree.node(decl) {
        Node::Field(field) => field.value,
        _ => None,
    }) else {
        return src.trim().to_owned();
    };
    pretty_expr(&mut tree, value, "  ").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::format;

    #[test]
    fn expressions_ignore_source_layout() {
        assert_eq!(format("{\n a: 1,\n b: {c: 2},\n}"), "{a: 1, b: c: 2}");
        assert_eq!(
            format("{if true {a:1} else {b:2}}"),
            "{if true {a: 1} else {b: 2}}"
        );
        assert_eq!(format("A=5"), "A=5");
        assert_eq!(format("a:b:3"), "{a: b: 3}");
    }

    #[test]
    fn keep_documentation_and_drop_line_comments() {
        assert_eq!(
            format("{\n// retained\na:1 // omitted\n}"),
            "{\n  // retained\n  a: 1\n}"
        );
    }

    #[test]
    fn long_fields_break_and_align() {
        let value = "x".repeat(60);
        let src = format!("{{a: \"{value}\", long: \"{value}\"}}");
        assert_eq!(
            format(&src),
            format!("{{\n  a:    \"{value}\"\n  long: \"{value}\"\n}}")
        );
    }
}
