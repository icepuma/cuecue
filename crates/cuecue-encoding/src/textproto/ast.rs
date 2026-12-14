//! txtpbfmt's `ast` package: the syntax tree of a textproto file.

/// A position in the input (txtpbfmt's `ast.Position`): byte offset, 1-based line and column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub byte: u32,
    pub line: i32,
    pub column: i32,
}

/// A field with a value, or a comment not attached to a field (txtpbfmt's `ast.Node`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Node {
    /// Where the node starts: the first character of its first line, or of the node itself
    /// in one-line message literals.
    pub start: Position,
    /// Comment lines before the field (`#...`), `""` for a blank line.
    pub pre_comments: Vec<String>,
    /// The field name; empty for comment-only nodes and unnamed messages.
    pub name: String,
    /// The values of a scalar field (several for adjacent strings or a `[...]` list).
    pub values: Vec<Value>,
    /// The fields of a message; `Some(vec![])` for `{}`.
    pub children: Option<Vec<Node>>,
    /// Removed by duplicate removal or grouping; the printer leaves it out.
    pub deleted: bool,
    /// `name {` rather than `name: {`.
    pub skip_colon: bool,
    /// All children are on one line.
    pub children_same_line: bool,
    /// The comment on the line of the closing brace.
    pub closing_brace_comment: String,
    /// Where items can be appended.
    pub end: Position,
    /// Values written as a `[...]` list.
    pub values_as_list: bool,
    /// Children written as a `[{...}, ...]` list.
    pub children_as_list: bool,
    /// Comment lines after the last value of a list.
    pub post_values_comments: Vec<String>,
    /// `<...>` rather than `{...}` (kept only with `preserve_angle_brackets`).
    pub is_angle_bracket: bool,
    /// The text of a `# txtpbfmt: off` block, written as is.
    pub raw: String,
    /// The single value goes on the line after the name (string wrapping).
    pub put_single_value_on_next_line: bool,
}

impl Node {
    /// A node of comments or a blank line only (`ast.Node.IsCommentOnly`).
    pub fn is_comment_only(&self) -> bool {
        self.name.is_empty() && self.children.is_none()
    }
}

/// A field value (txtpbfmt's `ast.Value`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Value {
    /// Comment lines before the value.
    pub pre_comments: Vec<String>,
    /// The value as written (`ERROR`, `"a\n"`, `1e3`).
    pub value: String,
    /// The comment on the line of the value.
    pub inline_comment: String,
}

/// A string field (`ast.StringNode`): the value quoted with Go's `strconv.Quote`.
pub fn string_node(name: &str, unquoted: &str) -> Node {
    Node {
        name: name.to_owned(),
        values: vec![Value {
            value: crate::json::go_quote(unquoted),
            ..Value::default()
        }],
        ..Node::default()
    }
}

/// The nodes at `path` below `nodes` (`ast.GetFromPath`).
pub(crate) fn get_from_path<'a>(nodes: &'a [Node], path: &[String]) -> Vec<&'a Node> {
    let Some((first, rest)) = path.split_first() else {
        return Vec::new();
    };
    let mut res = Vec::new();
    for n in nodes.iter().filter(|n| n.name == *first) {
        if rest.is_empty() {
            res.push(n);
        } else {
            res.extend(get_from_path(n.children.as_deref().unwrap_or(&[]), rest));
        }
    }
    res
}
