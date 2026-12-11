//! txtpbfmt's `impl` parser, its `config` meta comments, and the `quote` and `unquote`
//! packages.

use super::ast::{Node, Position, Value};

/// txtpbfmt's `config.Config`, as meta comments (`# txtpbfmt: ...`) set it.
#[derive(Clone, Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Config {
    pub disable: bool,
    pub expand_all_children: bool,
    pub skip_all_colons: bool,
    pub allow_unnamed_nodes_everywhere: bool,
    pub sort_fields_by_field_name: bool,
    pub sort_repeated_fields_by_content: bool,
    pub sort_repeated_fields_by_subfield: Vec<String>,
    pub reverse_sort: bool,
    pub dns_sort_order: bool,
    /// `(node name, field order)`, in the order given.
    pub field_sort_order: Vec<(String, Vec<String>)>,
    pub require_field_sort_order_to_match_all_fields_in_node: bool,
    pub remove_duplicate_values_for_repeated_fields: bool,
    pub allow_triple_quoted_strings: bool,
    pub wrap_strings_at_column: usize,
    pub wrap_html_strings: bool,
    pub wrap_strings_after_newlines: bool,
    pub wrap_strings_without_wordwrap: bool,
    pub preserve_angle_brackets: bool,
    pub smart_quotes: bool,
    pub use_short_repeated_primitive_fields: bool,
}

/// Parses a textproto file (txtpbfmt's `parser.ParseWithConfig` with an empty config).
///
/// # Errors
///
/// txtpbfmt's error text, such as `unfinished string at index ...`.
pub fn parse(src: &[u8]) -> Result<Vec<Node>, String> {
    let mut c = Config::default();
    add_meta_comments(src, &mut c)?;
    let mut p = Parser::new(src, c.clone())?;
    let mut nodes = p.parse(true)?.0;
    if p.index < p.length {
        return Err(format!(
            "parser didn't consume all input. Stopped at {}",
            p.error_context()
        ));
    }
    super::wrap::strings(&mut nodes, 0, &c)?;
    super::sort::process(None, &mut nodes, &c)?;
    Ok(nodes)
}

/// txtpbfmt's `addToConfig`.
fn add_to_config(meta: &str, c: &mut Config) -> Result<(), String> {
    let (key, val, has_eq) = match meta.split_once('=') {
        Some((k, v)) => (k, v, true),
        None => (meta, "", false),
    };
    match key {
        "allow_triple_quoted_strings" => c.allow_triple_quoted_strings = true,
        "allow_unnamed_nodes_everywhere" => c.allow_unnamed_nodes_everywhere = true,
        "disable" => c.disable = true,
        "expand_all_children" => c.expand_all_children = true,
        "field_sort_order" => {
            if !has_eq {
                return Err(format!("format should be {key}=<string>, got: {meta}"));
            }
            let Some((name, fields)) = val.split_once(':') else {
                return Err(format!(
                    "format should be {key}=NodeName:field1 field2..., got: {meta}"
                ));
            };
            let name = name.trim().to_owned();
            let fields = fields.split_ascii_whitespace().map(str::to_owned).collect();
            match c.field_sort_order.iter_mut().find(|(n, _)| *n == name) {
                Some(e) => e.1 = fields,
                None => c.field_sort_order.push((name, fields)),
            }
        }
        "preserve_angle_brackets" => c.preserve_angle_brackets = true,
        "remove_duplicate_values_for_repeated_fields" => {
            c.remove_duplicate_values_for_repeated_fields = true;
        }
        "require_field_sort_order_to_match_all_fields_in_node" => {
            c.require_field_sort_order_to_match_all_fields_in_node = true;
        }
        "skip_all_colons" => c.skip_all_colons = true,
        "smartquotes" => c.smart_quotes = true,
        "sort_fields_by_field_name" => c.sort_fields_by_field_name = true,
        "sort_repeated_fields_by_content" => c.sort_repeated_fields_by_content = true,
        "sort_repeated_fields_by_subfield" => {
            if !has_eq {
                return Err(format!("format should be {key}=<string>, got: {meta}"));
            }
            c.sort_repeated_fields_by_subfield.push(val.to_owned());
        }
        "reverse_sort" => c.reverse_sort = true,
        "dns_sort_order" => c.dns_sort_order = true,
        "wrap_strings_at_column" => {
            if !has_eq {
                return Err(format!("format should be {key}=<int>, got: {meta}"));
            }
            match go_atoi(val.trim()) {
                Some(i) => c.wrap_strings_at_column = usize::try_from(i).unwrap_or(0),
                None => {
                    return Err(format!(
                        "error parsing {key} value {} (skipping): strconv.Atoi: parsing {}: \
                         invalid syntax",
                        quote_go(val.as_bytes()),
                        quote_go(val.trim().as_bytes())
                    ));
                }
            }
        }
        "wrap_html_strings" => c.wrap_html_strings = true,
        "wrap_strings_after_newlines" => c.wrap_strings_after_newlines = true,
        "wrap_strings_without_wordwrap" => c.wrap_strings_without_wordwrap = true,
        "use_short_repeated_primitive_fields" => c.use_short_repeated_primitive_fields = true,
        "on" | "off" => {}
        _ => return Err(format!("unrecognized MetaComment: {meta}")),
    }
    Ok(())
}

/// Go's `strconv.Atoi` for the values meta comments take (no range error: an out of range
/// value is an error there too, worded differently; the column is then irrelevant).
fn go_atoi(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// txtpbfmt's `AddMetaCommentsToConfig`: `# txtpbfmt: a, b=c` lines of the leading comment
/// block.
fn add_meta_comments(src: &[u8], c: &mut Config) -> Result<(), String> {
    // bufio.Scanner's ScanLines: lines split at '\n', a trailing '\r' dropped.
    let mut lines: Vec<&[u8]> = src.split(|&b| b == b'\n').collect();
    if src.last() == Some(&b'\n') || src.is_empty() {
        lines.pop();
    }
    for line in lines {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        if line[0] != b'#' {
            break;
        }
        let line = String::from_utf8_lossy(&line[1..]);
        if let Some((key, value)) = line.split_once(':')
            && key.trim() == "txtpbfmt"
        {
            for s in value.trim().split(',') {
                add_to_config(s.trim(), c)?;
            }
        }
    }
    Ok(())
}

const SPACE_SEPARATORS: &[u8] = b" \t\n\r";
const VALUE_SEPARATORS: &[u8] = b" \t\n\r{}:,[]<>;#";

struct Parser {
    input: Vec<u8>,
    index: usize,
    length: usize,
    /// Offsets of `{` and `<` whose closing bracket is on the same line.
    bracket_same_line: Vec<usize>,
    config: Config,
    line: i32,
    column: i32,
}

/// txtpbfmt's `bracketState`.
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
struct BracketState {
    inside_comment: bool,
    inside_string: bool,
    inside_template: bool,
    inside_triple_quoted_string: bool,
    string_delimiter: &'static [u8],
    is_escaped_char: bool,
}

impl BracketState {
    fn process_char(&mut self, c: u8, i: usize, input: &[u8], triple: bool) {
        match c {
            b'#' if !self.inside_string => self.inside_comment = true,
            b'%' if !self.inside_comment && !self.inside_string => {
                self.inside_template = !self.inside_template;
            }
            b'"' | b'\'' if !self.inside_comment => self.handle_quotes(c, i, input, triple),
            _ => {}
        }
    }

    fn handle_quotes(&mut self, c: u8, i: usize, input: &[u8], allow_triple: bool) {
        let mut delim: &'static [u8] = if c == b'"' { b"\"" } else { b"'" };
        let mut triple = false;
        if allow_triple && i + 3 <= input.len() {
            match &input[i..i + 3] {
                b"\"\"\"" => (delim, triple) = (b"\"\"\"", true),
                b"'''" => (delim, triple) = (b"'''", true),
                _ => {}
            }
        }
        if self.inside_string {
            if self.string_delimiter == delim
                && (self.inside_triple_quoted_string || !self.is_escaped_char)
            {
                self.inside_string = false;
                self.inside_triple_quoted_string = false;
            }
        } else {
            self.inside_string = true;
            self.inside_triple_quoted_string = triple;
            self.string_delimiter = delim;
        }
    }
}

/// txtpbfmt's `sameLineBrackets`.
fn same_line_brackets(input: &[u8], allow_triple: bool) -> Result<Vec<usize>, String> {
    let mut line = 1;
    let mut open: Vec<(usize, i32)> = Vec::new();
    let mut res = Vec::new();
    let mut state = BracketState::default();
    for (i, &c) in input.iter().enumerate() {
        state.process_char(c, i, input, allow_triple);
        let skip = state.inside_comment || state.inside_string || state.inside_template;
        match c {
            b'\n' => {
                line += 1;
                state.inside_comment = false;
            }
            b'{' | b'<' if !skip => open.push((i, line)),
            b'}' | b'>' if !skip => {
                let Some((index, l)) = open.pop() else {
                    return Err(format!("too many '}}' or '>' at line {line}, index {i}"));
                };
                if l == line {
                    res.push(index);
                }
            }
            _ => {}
        }
        if state.is_escaped_char {
            state.is_escaped_char = false;
        } else if c == b'\\' && state.inside_string && !state.inside_triple_quoted_string {
            state.is_escaped_char = true;
        }
    }
    if state.inside_string {
        return Err("unterminated string literal".into());
    }
    Ok(res)
}

impl Parser {
    fn new(src: &[u8], config: Config) -> Result<Parser, String> {
        let bracket_same_line = if config.expand_all_children {
            Vec::new()
        } else {
            same_line_brackets(src, config.allow_triple_quoted_strings)?
        };
        let mut input = src.to_vec();
        if input.last().is_some_and(|&b| b != b'\n') {
            input.push(b'\n');
        }
        Ok(Parser {
            length: input.len(),
            input,
            index: 0,
            bracket_same_line,
            config,
            line: 1,
            column: 1,
        })
    }

    fn next_input_is(&self, b: u8) -> bool {
        self.index < self.length && self.input[self.index] == b
    }

    fn consume(&mut self, b: u8) -> bool {
        if !self.next_input_is(b) {
            return false;
        }
        self.index += 1;
        self.column += 1;
        if b == b'\n' {
            self.line += 1;
            self.column = 1;
        }
        true
    }

    fn consume_string(&mut self, s: &str) -> bool {
        if self.index + s.len() > self.length
            || &self.input[self.index..self.index + s.len()] != s.as_bytes()
        {
            return false;
        }
        self.index += s.len();
        self.column += i32::try_from(s.len()).unwrap_or(i32::MAX);
        true
    }

    fn error_context(&self) -> String {
        let index = if self.index >= self.length {
            self.length.saturating_sub(1)
        } else {
            self.index
        };
        let last = (index + 20).min(self.length.saturating_sub(1));
        let prev = index.saturating_sub(20);
        let before = &self.input[prev..index];
        let after = &self.input[index..last.max(index)];
        let mut both = before.to_vec();
        both.extend_from_slice(after);
        let p = self.position();
        format!(
            "index {index}\nposition {{Byte:{} Line:{} Column:{}}}\nbefore: {}\nafter: {}\n\
             before+after: {}",
            p.byte,
            p.line,
            p.column,
            quote_go(before),
            quote_go(after),
            quote_go(&both)
        )
    }

    fn position(&self) -> Position {
        Position {
            byte: u32::try_from(self.index).unwrap_or(u32::MAX),
            line: self.line,
            column: self.column,
        }
    }

    fn rollback(&mut self, p: Position) {
        self.index = p.byte as usize;
        self.line = p.line;
        self.column = p.column;
    }

    fn consume_optional_separator(&mut self) -> Result<(), String> {
        if self.index > 0 && !self.is_blank_sep(self.index - 1) && self.consume(b':') {
            return Err(
                "parser encountered unexpected character ':' (should be whitespace, ',', or ';')"
                    .into(),
            );
        }
        self.consume(b';');
        self.consume(b',');
        Ok(())
    }

    /// Go's `loopDetector.iter`.
    fn no_progress(&self, last: &mut usize, count: &mut u32) -> Result<(), String> {
        if self.index == *last {
            *count += 1;
            if *count < 2 {
                return Ok(());
            }
            return Err(format!(
                "parser failed to make progress at {}",
                self.error_context()
            ));
        }
        *last = self.index;
        *count = 0;
        Ok(())
    }

    /// txtpbfmt's `parser.parse`: the nodes up to the end of the input or a closing bracket,
    /// and the position to append more.
    fn parse(&mut self, is_root: bool) -> Result<(Vec<Node>, Position), String> {
        let mut res = Vec::new();
        let (mut last, mut count) = (self.index, 0);
        while self.index < self.length {
            self.no_progress(&mut last, &mut count)?;
            self.consume(b'\r');
            self.consume(b'\n');
            let start = self.position();

            let disabled = self.read_formatter_disabled_block()?;
            if !disabled.is_empty() {
                res.push(Node {
                    start,
                    raw: disabled,
                    ..Node::default()
                });
                continue;
            }

            let (mut comments, blank_lines) = self.skip_white_space_and_read_comments(true);
            if blank_lines > 0 {
                comments.insert(0, String::new());
            }
            while self.next_input_is(b'%') {
                comments.push(self.read_template());
                let (c, _) = self.skip_white_space_and_read_comments(false);
                comments.extend(c);
            }

            if let Some(end) = self.handle_end_of_message(start, &mut comments, &mut res)? {
                return Ok((res, end));
            }

            let mut nd = Node {
                start,
                pre_comments: comments,
                ..Node::default()
            };
            while self.consume(b' ') || self.consume(b'\t') {}
            if self.next_input_is(b'\n') {
                res.push(nd);
                continue;
            }
            if self.index >= self.length {
                nd.end = self.position();
                if !nd.pre_comments.is_empty() {
                    res.push(nd);
                }
                break;
            }

            self.parse_field_name(&mut nd, is_root)?;
            let (before_colon, _) = self.skip_white_space_and_read_comments(true);
            nd.skip_colon = !self.consume(b':');
            let previous = self.position();
            let (after_colon, _) = self.skip_white_space_and_read_comments(true);
            self.parse_field_value(&mut nd, before_colon, after_colon, previous)?;
            res.push(nd);
        }
        Ok((res, self.position()))
    }

    fn parse_field_value(
        &mut self,
        nd: &mut Node,
        before_colon: Vec<String>,
        after_colon: Vec<String>,
        previous: Position,
    ) -> Result<(), String> {
        if self.consume(b'{') || self.consume(b'<') {
            self.parse_message(nd)
        } else if self.consume(b'[') {
            self.parse_list(nd, before_colon, after_colon)
        } else {
            self.rollback(previous);
            nd.values = self.read_values()?;
            self.consume_optional_separator()
        }
    }

    fn handle_end_of_message(
        &mut self,
        start: Position,
        comments: &mut Vec<String>,
        res: &mut Vec<Node>,
    ) -> Result<Option<Position>, String> {
        let mut end = self.position();
        if !(self.consume(b'}') || self.consume(b'>') || self.consume(b']')) {
            return Ok(None);
        }
        if !comments.is_empty() {
            res.push(Node {
                start,
                pre_comments: std::mem::take(comments),
                ..Node::default()
            });
        }
        while end.byte > 0 && self.input[end.byte as usize - 1] == b' ' {
            end.byte -= 1;
            end.column -= 1;
        }
        self.consume_optional_separator()?;
        Ok(Some(end))
    }

    fn parse_field_name(&mut self, nd: &mut Node, is_root: bool) -> Result<(), String> {
        if self.consume(b'[') {
            nd.name = format!("[{}]", self.read_extension());
            self.consume(b']');
        } else {
            nd.name = self.read_field_name();
            if nd.name.is_empty() && !is_root && !self.config.allow_unnamed_nodes_everywhere {
                return Err(format!(
                    "Failed to find a FieldName at {}",
                    self.error_context()
                ));
            }
        }
        Ok(())
    }

    fn parse_message(&mut self, nd: &mut Node) -> Result<(), String> {
        if self.config.skip_all_colons {
            nd.skip_colon = true;
        }
        nd.children_same_line = self.bracket_same_line.contains(&(self.index - 1));
        nd.is_angle_bracket =
            self.config.preserve_angle_brackets && self.input[self.index - 1] == b'<';
        let (nodes, last) = self.parse(false)?;
        nd.children = Some(nodes);
        nd.end = last;
        nd.closing_brace_comment = self.read_inline_comment();
        Ok(())
    }

    fn parse_list(
        &mut self,
        nd: &mut Node,
        before_colon: Vec<String>,
        after_colon: Vec<String>,
    ) -> Result<(), String> {
        let open_line = self.line;
        let after_start = self.read_continuous_blocks_of_comments();
        let mut pre = before_colon;
        pre.extend(after_colon);
        pre.extend(after_start);
        if self.next_input_is(b'{') {
            nd.children_as_list = true;
            let (mut nodes, last) = self.parse(true)?;
            if let Some(n) = nodes.first_mut() {
                n.pre_comments = pre;
            }
            nd.children = Some(nodes);
            nd.end = last;
            nd.closing_brace_comment = self.read_inline_comment();
            nd.children_same_line = open_line == self.line;
            return Ok(());
        }
        nd.values_as_list = true;
        let (mut last, mut count) = (self.index, 0);
        while !self.consume(b']') && self.index < self.length {
            self.no_progress(&mut last, &mut count)?;
            let mut vals = self.read_values()?;
            if vals.len() != 1 {
                return Err(format!(
                    "multiple-string value not supported ({}). Please add comma explicitly, see \
                     http://b/162070952",
                    debug_values(&vals)
                ));
            }
            if !pre.is_empty() {
                let mut p = std::mem::take(&mut pre);
                p.append(&mut vals[0].pre_comments);
                vals[0].pre_comments = p;
            }
            self.skip_white_space_and_read_comments(false);
            if self.consume(b',') {
                vals[0].inline_comment = self.read_inline_comment();
            }
            nd.values.extend(vals);
            pre = self.skip_white_space_and_read_comments(true).0;
        }
        nd.children_same_line = open_line == self.line;
        nd.post_values_comments = pre;
        nd.closing_brace_comment = self.read_inline_comment();
        self.consume_optional_separator()
    }

    fn read_field_name(&mut self) -> String {
        let mut i = self.index;
        while i < self.length && !self.is_value_sep(i) {
            i += 1;
        }
        self.advance(i)
    }

    fn read_extension(&mut self) -> String {
        let mut i = self.index;
        while i < self.length && (self.is_blank_sep(i) || !self.is_value_sep(i)) {
            i += 1;
        }
        let s = self.advance(i);
        s.chars().filter(|c| !" \t\n\r".contains(*c)).collect()
    }

    fn read_continuous_blocks_of_comments(&mut self) -> Vec<String> {
        let mut pre: Vec<String> = Vec::new();
        loop {
            let (mut comments, blank) = self.skip_white_space_and_read_comments(true);
            if comments.is_empty() {
                break;
            }
            if blank > 0 && !pre.is_empty() {
                comments.insert(0, String::new());
            }
            pre.extend(comments);
        }
        pre
    }

    fn consume_whitespace(&mut self) -> Result<usize, String> {
        let mut start = self.index;
        while self.index < self.length && self.is_blank_sep(self.index) {
            if self.consume(b'\n') || (self.consume(b'\r') && self.consume(b'\n')) {
                start = self.index - 1;
            } else if self.consume(b' ') || self.consume(b'\t') {
            } else {
                return Err(format!("unhandled isBlankSep at {}", self.error_context()));
            }
        }
        Ok(start)
    }

    /// The text of a `# txtpbfmt: off` ... `# txtpbfmt: on` block.
    fn read_formatter_disabled_block(&mut self) -> Result<String, String> {
        let previous = self.position();
        let start = self.consume_whitespace()?;
        if !self.consume_string("# txtpbfmt: off") {
            self.rollback(previous);
            return Ok(String::new());
        }
        if !self.consume(b'\n') {
            return Err(format!(
                "txtpbfmt off should be followed by newline at {}",
                self.error_context()
            ));
        }
        while self.index < self.length {
            if self.consume_string("# txtpbfmt: on") {
                if !self.consume(b'\n') {
                    return Err(format!(
                        "txtpbfmt on should be followed by newline at {}",
                        self.error_context()
                    ));
                }
                self.consume(b'\n');
                return Ok(String::from_utf8_lossy(&self.input[start..self.index]).into_owned());
            }
            self.index += 1;
        }
        self.rollback(previous);
        Err(format!(
            "unterminated txtpbfmt off at {}",
            self.error_context()
        ))
    }

    /// The comment lines up to the next content (all of them with `multi_line`, else those
    /// on the current line), and the number of blank lines before them.
    fn skip_white_space_and_read_comments(&mut self, multi_line: bool) -> (Vec<String>, usize) {
        let mut i = self.index;
        let (mut found, mut inside) = (false, false);
        let mut begin = 0;
        let mut comments = Vec::new();
        let mut blank_lines = 0;
        while i < self.length {
            if self.input[i] == b'#' && !inside {
                inside = true;
                found = true;
                begin = i;
            } else if self.input[i] == b'\n' {
                if inside {
                    comments.push(String::from_utf8_lossy(&self.input[begin..i]).into_owned());
                    inside = false;
                } else if found {
                    i -= 1;
                    break;
                } else {
                    blank_lines += 1;
                }
                if !multi_line {
                    break;
                }
            }
            if !inside && !self.is_blank_sep(i) {
                break;
            }
            i += 1;
        }
        self.advance(i);
        (comments, blank_lines)
    }

    fn is_blank_sep(&self, i: usize) -> bool {
        SPACE_SEPARATORS.contains(&self.input[i])
    }

    fn is_value_sep(&self, i: usize) -> bool {
        VALUE_SEPARATORS.contains(&self.input[i])
    }

    fn advance(&mut self, i: usize) -> String {
        let i = i.min(self.length);
        let res = &self.input[self.index..i];
        self.index = i;
        #[allow(clippy::naive_bytecount)]
        let newlines = res.iter().filter(|&&b| b == b'\n').count();
        let len = i32::try_from(res.len()).unwrap_or(i32::MAX);
        if newlines == 0 {
            self.column += len;
        } else {
            let last = res.iter().rposition(|&b| b == b'\n').unwrap_or(0);
            self.column = len - i32::try_from(last).unwrap_or(0);
            self.line += i32::try_from(newlines).unwrap_or(0);
        }
        String::from_utf8_lossy(res).into_owned()
    }

    fn read_values(&mut self) -> Result<Vec<Value>, String> {
        let mut values = Vec::new();
        let mut previous: Option<Position> = None;
        let (mut pre, _) = self.skip_white_space_and_read_comments(true);
        if self.next_input_is(b'%') {
            let t = self.read_template();
            values.push(self.populate_value(t, Vec::new()));
            previous = Some(self.position());
        }
        if self.config.allow_triple_quoted_strings
            && let Some(v) = self.read_triple_quoted_string()?
        {
            values.push(v);
            previous = Some(self.position());
        }
        while self.consume(b'"') || self.consume(b'\'') {
            let v = self.read_single_quoted_string_value(std::mem::take(&mut pre))?;
            values.push(v);
            previous = Some(self.position());
            pre = self.skip_white_space_and_read_comments(true).0;
        }
        // Go compares the position with the zero value: positions are never zero here.
        if let Some(p) = previous {
            self.rollback(p);
        } else {
            let mut i = self.index;
            while i < self.length && !self.is_value_sep(i) {
                i += 1;
            }
            let vl = self.advance(i);
            values.push(self.populate_value(vl, pre));
        }
        Ok(values)
    }

    fn read_single_quoted_string_value(&mut self, pre: Vec<String>) -> Result<Value, String> {
        let begin = self.index - 1;
        let mut i = self.index;
        while i < self.length {
            if self.input[i] == b'\\' {
                i += 2;
                continue;
            }
            if self.input[i] == b'\n' {
                self.index = i;
                return Err(format!(
                    "found literal (unescaped) new line in string at {}",
                    self.error_context()
                ));
            }
            if self.input[i] == self.input[begin] {
                let s = self.advance(i);
                let vl = if self.config.smart_quotes {
                    smart_quote(s.as_bytes())
                } else {
                    fix_quote(s.as_bytes())
                };
                self.advance(i + 1);
                return Ok(self.populate_value(vl, pre));
            }
            i += 1;
        }
        self.index = self.length;
        Err(format!("unfinished string at {}", self.error_context()))
    }

    fn read_triple_quoted_string(&mut self) -> Result<Option<Value>, String> {
        let start = self.index;
        let mut delim = "\"\"\"";
        if !self.consume_string(delim) {
            delim = "'''";
            if !self.consume_string(delim) {
                return Ok(None);
            }
        }
        loop {
            if self.consume_string(delim) {
                break;
            }
            if self.index == self.length {
                self.index = start;
                return Err(format!("unfinished string at {}", self.error_context()));
            }
            self.index += 1;
        }
        let s = String::from_utf8_lossy(&self.input[start..self.index]).into_owned();
        Ok(Some(self.populate_value(s, Vec::new())))
    }

    fn populate_value(&mut self, value: String, pre: Vec<String>) -> Value {
        Value {
            value,
            inline_comment: self.read_inline_comment(),
            pre_comments: pre,
        }
    }

    fn read_inline_comment(&mut self) -> String {
        self.skip_white_space_and_read_comments(false)
            .0
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    fn read_string_in_template(&self, mut i: usize) -> usize {
        let begin = i - 1;
        while i < self.length {
            if self.input[i] == b'\\' {
                i += 2;
                continue;
            }
            if self.input[i] == self.input[begin] {
                i += 1;
                break;
            }
            i += 1;
        }
        i
    }

    fn read_template(&mut self) -> String {
        if !self.next_input_is(b'%') {
            return String::new();
        }
        let mut i = self.index + 1;
        while i < self.length {
            if self.input[i] == b'"' || self.input[i] == b'\'' {
                i += 1;
                i = self.read_string_in_template(i);
            }
            if i < self.length && self.input[i] == b'%' {
                i += 1;
                break;
            }
            i += 1;
        }
        self.advance(i)
    }
}

/// Go's `%v` of a `[]*ast.Value`.
fn debug_values(vals: &[Value]) -> String {
    let items: Vec<String> = vals
        .iter()
        .map(|v| {
            format!(
                "{{Value: {}, PreComments: {}, InlineComment: {}}}",
                quote_go(v.value.as_bytes()),
                quote_go(v.pre_comments.join("\n").as_bytes()),
                quote_go(v.inline_comment.as_bytes())
            )
        })
        .collect();
    format!("[{}]", items.join(" "))
}

/// txtpbfmt's `quote.Fix`: the string body in double quotes, `"` escaped.
fn fix_quote(s: &[u8]) -> String {
    let mut res = Vec::with_capacity(s.len() + 2);
    res.push(b'"');
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'"' {
            res.push(b'\\');
        } else if s[i] == b'\\' {
            res.push(s[i]);
            i += 1;
        }
        if let Some(&c) = s.get(i) {
            res.push(c);
        }
        i += 1;
    }
    res.push(b'"');
    String::from_utf8_lossy(&res).into_owned()
}

/// txtpbfmt's `quote.Smart`.
fn smart_quote(s: &[u8]) -> String {
    let mut res = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\\' {
            if i == s.len() - 1 || (s[i + 1] != b'"' && s[i + 1] != b'\'') {
                res.push(b'\\');
            }
            i += 1;
        }
        if let Some(&c) = s.get(i) {
            res.push(c);
        }
        i += 1;
    }
    if res.contains(&b'"') && !res.contains(&b'\'') {
        let mut out = vec![b'\''];
        out.extend_from_slice(&res);
        out.push(b'\'');
        return String::from_utf8_lossy(&out).into_owned();
    }
    fix_quote(&res)
}

/// Go's `strconv.Quote` of bytes that may not be UTF-8 (`%q`).
pub(crate) fn quote_go(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::from("\"");
    let mut rest = b;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                push_quoted(&mut out, s);
                break;
            }
            Err(e) => {
                let (good, bad) = rest.split_at(e.valid_up_to());
                push_quoted(&mut out, std::str::from_utf8(good).unwrap_or_default());
                let n = e.error_len().unwrap_or(bad.len()).max(1);
                for &c in &bad[..n] {
                    let _ = write!(out, "\\x{c:02x}");
                }
                rest = &bad[n..];
            }
        }
    }
    out.push('"');
    out
}

fn push_quoted(out: &mut String, s: &str) {
    let q = crate::json::go_quote(s);
    out.push_str(&q[1..q.len() - 1]);
}

/// The value of a string field and the quote it was written with (txtpbfmt's
/// `unquote.Unquote`): the concatenation of its values, which are each quoted.
///
/// # Errors
///
/// txtpbfmt's message, such as `invalid quote character 2`.
pub fn unquote(n: &Node) -> Result<(Vec<u8>, char), String> {
    unquote_values(&n.values, |s| {
        let q = quote_rune(s)?;
        Ok((unquote_c(&s[1..s.len() - 1], q)?, q))
    })
}

/// The raw text of a string field, escapes kept (`unquote.Raw`).
pub(crate) fn unquote_raw(n: &Node) -> Result<(Vec<u8>, char), String> {
    unquote_values(&n.values, |s| {
        let q = quote_rune(s)?;
        Ok((s.as_bytes()[1..s.len() - 1].to_vec(), q))
    })
}

fn unquote_values(
    values: &[Value],
    f: impl Fn(&str) -> Result<(Vec<u8>, char), String>,
) -> Result<(Vec<u8>, char), String> {
    let mut ret = Vec::new();
    let mut first = '\0';
    for v in values {
        let (uq, q) = f(&v.value)?;
        if first == '\0' {
            first = q;
        }
        ret.extend(uq);
    }
    Ok((ret, first))
}

fn quote_rune(s: &str) -> Result<char, String> {
    let b = s.as_bytes();
    if b.len() < 2 {
        return Err("not a quoted string".into());
    }
    let q = b[0];
    if q != b'"' && q != b'\'' {
        // Go's `string(quote)` of a byte: the rune with that value.
        return Err(format!("invalid quote character {}", char::from(q)));
    }
    if b[b.len() - 1] != q {
        return Err("unmatched quote".into());
    }
    Ok(char::from(q))
}

/// txtpbfmt's `unquoteC` (protobuf's text parser rules).
fn unquote_c(s: &str, quote: char) -> Result<Vec<u8>, String> {
    if !s.contains(['\\', quote]) {
        return Ok(s.as_bytes().to_vec());
    }
    let mut buf = Vec::with_capacity(3 * s.len() / 2);
    let mut chars = s;
    while let Some(c) = chars.chars().next() {
        chars = &chars[c.len_utf8()..];
        if c != '\\' {
            let mut b = [0; 4];
            buf.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            continue;
        }
        let (ch, tail) = unescape(chars)?;
        buf.extend(ch);
        chars = tail;
    }
    Ok(buf)
}

fn unescape(s: &str) -> Result<(Vec<u8>, &str), String> {
    let Some(r) = s.chars().next() else {
        // Go decodes RuneError from an empty string: an unknown escape.
        return Err("unknown escape \\\u{FFFD}".into());
    };
    let s = &s[r.len_utf8()..];
    let simple = |c: u8| Ok((vec![c], s));
    match r {
        'a' => simple(7),
        'b' => simple(8),
        'f' => simple(12),
        'n' => simple(b'\n'),
        'r' => simple(b'\r'),
        't' => simple(b'\t'),
        'v' => simple(11),
        '?' => simple(b'?'),
        '\'' | '"' | '\\' => simple(r as u8),
        '0'..='7' => {
            if s.len() < 2 {
                return Err(format!("\\{r} requires 2 following digits"));
            }
            let ss = format!("{r}{}", s.get(..2).unwrap_or(""));
            let tail = s.get(2..).unwrap_or("");
            match u8::from_str_radix(&ss, 8) {
                Ok(i) if ss.len() == 3 => Ok((vec![i], tail)),
                _ => Err(format!("\\{ss} contains non-octal digits")),
            }
        }
        'x' | 'X' => unescape_hex(r, s, 2),
        'u' => unescape_hex(r, s, 4),
        'U' => unescape_hex(r, s, 8),
        _ => Err(format!("unknown escape \\{r}")),
    }
}

fn unescape_hex(r: char, s: &str, n: usize) -> Result<(Vec<u8>, &str), String> {
    if s.len() < n {
        return Err(format!("\\{r} requires {n} following digits"));
    }
    let (Some(ss), Some(tail)) = (s.get(..n), s.get(n..)) else {
        return Err(format!(
            "\\{r}{} contains non-hexadecimal digits",
            String::from_utf8_lossy(&s.as_bytes()[..n])
        ));
    };
    let Ok(i) = u64::from_str_radix(ss, 16).map_err(drop).and_then(|i| {
        // Go's ParseUint accepts no sign.
        if ss.starts_with('+') { Err(()) } else { Ok(i) }
    }) else {
        return Err(format!("\\{r}{ss} contains non-hexadecimal digits"));
    };
    if r == 'x' || r == 'X' {
        return Ok((vec![u8::try_from(i & 0xff).unwrap_or(0)], tail));
    }
    if i > 0x10_FFFF {
        return Err(format!("\\{r}{ss} is not a valid Unicode code point"));
    }
    // txtpbfmt returns the code point's decimal digits (`strconv.FormatUint(i, 10)`).
    Ok((i.to_string().into_bytes(), tail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_comments() {
        let n = parse(b"# c\na: 1 # l\nb { c: \"x\" }\nd: [1, 2]\n").unwrap();
        assert_eq!(n[0].pre_comments, ["# c"]);
        assert_eq!(n[0].name, "a");
        assert_eq!(n[0].values[0].value, "1");
        assert_eq!(n[0].values[0].inline_comment, "# l");
        assert!(n[1].skip_colon && n[1].children_same_line);
        assert_eq!(n[1].children.as_ref().unwrap()[0].values[0].value, "\"x\"");
        assert!(n[2].values_as_list);
        assert_eq!(n[2].values.len(), 2);
        assert_eq!(
            parse(b"\n// Silent nights\na: 1\n\n").unwrap_err(),
            "parser encountered unexpected character ':' (should be whitespace, ',', or ';')"
        );
        assert_eq!(
            unquote(&Node {
                values: vec![Value {
                    value: "234".into(),
                    ..Value::default()
                }],
                ..Node::default()
            })
            .unwrap_err(),
            "invalid quote character 2"
        );
        let s = &parse(b"a: 'x\\'y' \"\\321\\202\"\n").unwrap()[0];
        assert_eq!(unquote(s).unwrap(), ("x'yт".as_bytes().to_vec(), '"'));
    }
}
