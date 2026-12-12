//! Data trees (`cuecue-encoding`) as CUE source text: for `--out cue`, `cue import`, and for
//! feeding data files to the evaluator as CUE files.

use std::fmt::Write as _;

use cuecue_encoding::{CommentPos, Kind, NodeRef};

/// A generator of CUE text. With `map` on, it records `(generated offset, source offset)` for
/// every node, so positions in the generated file can be mapped back to the data file.
#[derive(Debug, Default)]
pub(crate) struct Gen<'s> {
    pub out: String,
    pub map: Option<Vec<(u32, u32)>>,
    /// The data's source, for `cue import`: list elements on separate source lines stay on
    /// separate lines.
    pub src: Option<&'s str>,
    /// `cue import -R`: string fields holding JSON or YAML become `json.Marshal(_cue_x)`
    /// with `let _cue_x = data`.
    pub hoist: Option<Hoist>,
    /// Strings always as plain double-quoted literals (Go's `ast.NewString`, as the INI decoder
    /// builds them), never multi-line or `#`-quoted.
    pub plain: bool,
    /// JSON input (Go's `PatchExpr`): the generated offsets of the `[` and `{` of lists and
    /// structs whose layout the formatter decides, for [`format_reflowed`].
    pub reflow: Option<Vec<u32>>,
    /// How lists and structs are laid out.
    pub layout: Layout,
}

/// How `cue import` lays out a data file's lists and structs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Layout {
    /// As in the source (YAML).
    #[default]
    Source,
    /// JSON as written, with its commas and line breaks: a JSON string hoisted by
    /// `cue import -R`, which Go parses as CUE without `PatchExpr`.
    JsonSource,
    /// Go's `PatchExpr` (JSON).
    Json,
    /// Go's TOML decoder: arrays without positions, inline tables on one line, tables
    /// broken.
    Toml,
}

/// The state of `cue import -R` hoisting (Go's `hoister`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Hoist {
    /// Names in use: all field labels of the document, then generated lets.
    names: std::collections::HashSet<String>,
    /// `json` and/or `yaml`, sorted.
    pub imports: std::collections::BTreeSet<&'static str>,
}

impl Hoist {
    /// Starts with all labels of `n` in use.
    pub(crate) fn new(n: NodeRef<'_, '_>) -> Hoist {
        fn walk(h: &mut Hoist, n: NodeRef<'_, '_>) {
            for (k, v) in n.entries() {
                h.names.insert(k.as_str().unwrap_or_default().to_owned());
                walk(h, v);
            }
            for it in n.items() {
                walk(h, it);
            }
        }
        let mut h = Hoist::default();
        walk(&mut h, n);
        h
    }

    /// Go's `uniqueName(base, "_", "cue_")`.
    fn name(&mut self, base: &str) -> String {
        let base: String = base
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        let mut typ = String::from("cue_");
        loop {
            let name = format!("_{typ}{base}");
            if self.names.insert(name.clone()) {
                return name;
            }
            typ.push('x');
        }
    }

    /// Go's `tryParse`: JSON, or YAML with a newline, that holds a struct or list.
    fn parse(s: &str) -> Option<(cuecue_encoding::Data<'_>, &'static str)> {
        use cuecue_encoding::{FileId, json, yaml};
        let compound = |d: &cuecue_encoding::Data<'_>| {
            let mut docs = d.documents();
            matches!(
                (docs.next().map(NodeRef::kind), docs.next()),
                (Some(Kind::Map(_) | Kind::List(_)), None)
            )
        };
        if let Ok(d) = json::decode(s, FileId(0))
            && d.documents().count() == 1
        {
            return compound(&d).then_some((d, "json"));
        }
        if !s.contains('\n') {
            return None;
        }
        let d = yaml::decode(s, FileId(0)).ok()?;
        compound(&d).then_some((d, "yaml"))
    }
}

impl Gen<'_> {
    fn line(&self, n: NodeRef<'_, '_>) -> Option<usize> {
        let src = self.src?;
        let at = (n.span().start as usize).min(src.len());
        Some(src.as_bytes()[..at].iter().filter(|&&b| b == b'\n').count())
    }

    /// Go's `PatchExpr` rule for the list or map `n` of JSON input: reflowed unless it spans
    /// at most 50 bytes and an element (a field's label or value) has space before it.
    pub(crate) fn reflows(&self, n: NodeRef<'_, '_>) -> bool {
        match self.layout {
            // Go's TOML arrays have no positions; tables and inline tables set theirs.
            Layout::Toml => return matches!(n.kind(), Kind::List(_)) && !self.table_array(n),
            Layout::Source | Layout::JsonSource => return false,
            Layout::Json => {}
        }
        let Some(src) = self.src else {
            return true;
        };
        if n.span().end - n.span().start > 50 {
            return true;
        }
        let spaced = |x: NodeRef<'_, '_>| {
            let at = x.span().start as usize;
            at > 0
                && src
                    .as_bytes()
                    .get(at - 1)
                    .is_some_and(u8::is_ascii_whitespace)
        };
        match n.kind() {
            Kind::List(_) => !n.items().any(spaced),
            _ => !n.entries().any(|(k, v)| spaced(k) || spaced(v)),
        }
    }

    /// JSON input, laid out as Go's `PatchExpr` leaves it.
    fn json(&self) -> bool {
        matches!(self.layout, Layout::Json | Layout::JsonSource)
    }

    /// The source byte `n` starts at.
    fn first_byte(&self, n: NodeRef<'_, '_>) -> Option<u8> {
        self.src?.as_bytes().get(n.span().start as usize).copied()
    }

    /// A TOML array of tables (`[[a]]`): its elements are tables, not inline ones.
    fn table_array(&self, n: NodeRef<'_, '_>) -> bool {
        n.items()
            .next()
            .is_some_and(|t| matches!(t.kind(), Kind::Map(_)) && self.first_byte(t) != Some(b'{'))
    }

    /// Whether the source has a line break between `n` and the token before it.
    fn newline_before(&self, n: NodeRef<'_, '_>) -> bool {
        self.newline_at(n.span().start)
    }

    /// Whether the source has a line break before the token at `at`.
    fn newline_at(&self, at: u32) -> bool {
        let Some(src) = self.src else {
            return false;
        };
        let before = &src.as_bytes()[..(at as usize).min(src.len())];
        before
            .iter()
            .rev()
            .take_while(|b| b.is_ascii_whitespace())
            .any(|&b| b == b'\n')
    }

    /// Records the `[` or `{` about to be written for `n` if it is reflowed.
    fn open(&mut self, n: NodeRef<'_, '_>) -> bool {
        let reflowed = self.reflow.is_some() && self.reflows(n);
        if let (true, Some(r)) = (reflowed, &mut self.reflow) {
            r.push(u32::try_from(self.out.len()).unwrap_or(u32::MAX));
        }
        reflowed
    }

    fn mark(&mut self, n: NodeRef<'_, '_>) {
        if let Some(m) = &mut self.map {
            m.push((
                u32::try_from(self.out.len()).unwrap_or(u32::MAX),
                n.span().start,
            ));
        }
    }

    /// Comments of `n` at `pos` (YAML imports), each line followed by a newline and indent.
    fn comments(&mut self, n: NodeRef<'_, '_>, pos: CommentPos, depth: usize) {
        for c in n.comments().filter(|c| c.pos == pos) {
            if c.section && !self.out.is_empty() && !self.out.ends_with("\n\n") {
                self.out.push('\n');
            }
            for l in &c.lines {
                self.out.push_str(l);
                self.out.push('\n');
                indent(&mut self.out, depth);
            }
        }
    }

    /// The line comments of `n`, after it on its line.
    fn line_comment(&mut self, n: NodeRef<'_, '_>) {
        for c in n.comments().filter(|c| c.pos == CommentPos::Line) {
            for l in &c.lines {
                self.out.push(' ');
                self.out.push_str(l);
            }
        }
    }

    /// The fields of a top-level map, one per line (`cue import` and `--out cue` layout).
    pub(crate) fn fields(&mut self, n: NodeRef<'_, '_>, depth: usize) {
        for (i, (k, v)) in n.entries().enumerate() {
            if i > 0 {
                self.out.push('\n');
                indent(&mut self.out, depth);
            }
            self.comments(k, CommentPos::Doc, depth);
            self.mark(k);
            let name = k.as_str().unwrap_or_default();
            self.out.push_str(&label(name));
            self.out.push(':');
            for c in k.comments().filter(|c| c.pos == CommentPos::Line) {
                for l in &c.lines {
                    self.out.push(' ');
                    self.out.push_str(l);
                    self.out.push('\n');
                    indent(&mut self.out, depth);
                }
            }
            self.out.push(' ');
            if !self.hoisted(name, v, depth) {
                self.field_value(v, depth);
            }
            self.line_comment(v);
        }
        if n.comments().any(|c| c.pos == CommentPos::End) {
            self.out.push('\n');
            if depth == 0 {
                self.out.push('\n');
            }
            indent(&mut self.out, depth);
            self.comments(n, CommentPos::End, depth);
            self.out.truncate(self.out.trim_end().len());
        }
    }

    /// With hoisting on and a JSON or YAML string `v`: `enc.Marshal(_cue_name)` and the
    /// `let` after it.
    fn hoisted(&mut self, name: &str, v: NodeRef<'_, '_>, depth: usize) -> bool {
        let (Some(_), Kind::String(s)) = (&self.hoist, v.kind()) else {
            return false;
        };
        let Some((data, enc)) = Hoist::parse(s) else {
            return false;
        };
        let Some(doc) = data.root() else {
            return false;
        };
        let Some(h) = self.hoist.as_mut() else {
            return false;
        };
        let let_name = h.name(name);
        h.imports.insert(enc);
        let _ = writeln!(self.out, "{enc}.Marshal({let_name})");
        indent(&mut self.out, depth);
        let _ = write!(self.out, "let {let_name} = ");
        // The hoisted data is laid out after its own source, and hoisted in turn.
        let mut g = Gen {
            src: Some(s),
            hoist: self.hoist.take(),
            layout: if enc == "json" {
                Layout::JsonSource
            } else {
                Layout::Source
            },
            ..Gen::default()
        };
        g.value(doc, depth);
        self.out.push_str(&g.out);
        self.hoist = g.hoist;
        self.mark(v);
        true
    }

    /// A field's value: single-field structs fold into `a: b: c`.
    pub(crate) fn field_value(&mut self, v: NodeRef<'_, '_>, depth: usize) {
        // A struct with a hoisted field holds a `let` too, so it does not fold.
        let hoists = self.hoist.is_some()
            && v.entries().next().is_some_and(|(_, x)| match x.kind() {
                Kind::String(s) => Hoist::parse(s).is_some(),
                _ => false,
            });
        // A field with comments before it, or comments at the end, keeps its braces.
        let commented = v.comments().any(|c| c.pos == CommentPos::End)
            || v.entries()
                .next()
                .is_some_and(|(k, _)| k.comments().any(|c| c.pos == CommentPos::Doc));
        if v.entries().len() == 1 && !hoists && !commented {
            self.fields(v, depth);
        } else {
            self.value(v, depth);
        }
    }

    /// Nested data recurses here; it runs on a grown stack, as Go's goroutine stacks grow.
    pub(crate) fn value(&mut self, n: NodeRef<'_, '_>, depth: usize) {
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || self.value_inner(n, depth));
    }

    fn value_inner(&mut self, n: NodeRef<'_, '_>, depth: usize) {
        self.mark(n);
        match n.kind() {
            Kind::Null => self.out.push_str("null"),
            Kind::Empty => self.out.push_str("*null | _"),
            Kind::Bool(b) => self.out.push_str(if *b { "true" } else { "false" }),
            Kind::Int(s) => self.out.push_str(s),
            Kind::Float(s) => {
                // A float written like an integer (YAML `!!float 1`) keeps its type.
                if !s.contains(['.', 'e', 'E']) && !s.starts_with(['+', '-', 'N', 'I']) {
                    self.out.push_str("number & ");
                }
                self.out.push_str(&float(s));
            }
            Kind::String(s) if self.plain => self.out.push_str(&quote(s)),
            Kind::String(s) | Kind::DateTime(s, _) => self.out.push_str(&string(s, depth)),
            Kind::Bytes(b) => self.out.push_str(&bytes(b)),
            Kind::List(_) => {
                // JSON input and reflowed lists are written with JSON's commas and line breaks:
                // the formatter keeps them where Go's `PatchExpr` does.
                let reflowed = self.open(n);
                let faithful = reflowed || self.json();
                self.out.push('[');
                // Elements spread over several source lines get one line each.
                let lines: Vec<Option<usize>> = n.items().map(|it| self.line(it)).collect();
                // Go's TOML decoder breaks an array of tables before each table and `]`.
                let broke = !faithful
                    && ((self.layout == Layout::Toml && self.table_array(n))
                        || (lines.first().is_some_and(Option::is_some)
                            && lines.first() != lines.last())
                        || n.items().any(|it| it.comments().next().is_some()));
                for (i, it) in n.items().enumerate() {
                    if faithful {
                        if i > 0 {
                            self.out.push(',');
                        }
                        if self.newline_before(it) {
                            self.out.push('\n');
                            indent(&mut self.out, depth + 1);
                        } else if i > 0 {
                            self.out.push(' ');
                        }
                    } else if broke {
                        self.out.push('\n');
                        indent(&mut self.out, depth + 1);
                    } else if i > 0 {
                        self.out.push_str(", ");
                    }
                    self.comments(it, CommentPos::Doc, depth + usize::from(broke));
                    self.value(it, depth + usize::from(broke));
                    if broke {
                        self.out.push(',');
                    }
                    self.line_comment(it);
                }
                if broke || (faithful && self.newline_at(n.span().end.saturating_sub(1))) {
                    self.out.push('\n');
                    indent(&mut self.out, depth);
                }
                self.out.push(']');
            }
            Kind::Map(_) => {
                let len = n.entries().len();
                if len == 0 {
                    self.out.push_str("{}");
                    return;
                }
                // A JSON struct `PatchExpr` keeps as written: JSON's commas and line breaks.
                if self.json() && !self.reflows(n) {
                    self.out.push('{');
                    for (i, (k, v)) in n.entries().enumerate() {
                        if i > 0 {
                            self.out.push(',');
                        }
                        if self.newline_before(k) {
                            self.out.push('\n');
                            indent(&mut self.out, depth + 1);
                        } else if i > 0 {
                            self.out.push(' ');
                        }
                        self.mark(k);
                        let name = k.as_str().unwrap_or_default();
                        self.out.push_str(&label(name));
                        self.out.push_str(": ");
                        if !self.hoisted(name, v, depth + 1) {
                            self.field_value(v, depth + 1);
                        }
                    }
                    if self.newline_at(n.span().end.saturating_sub(1)) {
                        self.out.push('\n');
                        indent(&mut self.out, depth);
                    }
                    self.out.push('}');
                    return;
                }
                // A TOML inline table stays on one line, as Go's decoder builds it.
                if self.layout == Layout::Toml && self.first_byte(n) == Some(b'{') {
                    self.out.push('{');
                    for (i, (k, v)) in n.entries().enumerate() {
                        if i > 0 {
                            self.out.push_str(", ");
                        }
                        self.mark(k);
                        self.out.push_str(&label(k.as_str().unwrap_or_default()));
                        self.out.push_str(": ");
                        self.field_value(v, depth + 1);
                    }
                    self.out.push('}');
                    return;
                }
                // A single field stays on one line when its value does, but for a TOML table.
                if len == 1 && self.layout != Layout::Toml {
                    let mark = self.out.len();
                    let map_len = self.map.as_ref().map(Vec::len);
                    let reflow_len = self.reflow.as_ref().map(Vec::len);
                    let hoist = self.hoist.clone();
                    self.open(n);
                    self.out.push('{');
                    self.fields(n, depth + 1);
                    self.out.push('}');
                    if !self.out[mark..].contains('\n') {
                        return;
                    }
                    self.out.truncate(mark);
                    self.hoist = hoist;
                    if let (Some(m), Some(l)) = (&mut self.map, map_len) {
                        m.truncate(l);
                    }
                    if let (Some(r), Some(l)) = (&mut self.reflow, reflow_len) {
                        r.truncate(l);
                    }
                }
                self.open(n);
                self.out.push_str("{\n");
                indent(&mut self.out, depth + 1);
                self.fields(n, depth + 1);
                self.out.push('\n');
                indent(&mut self.out, depth);
                self.out.push('}');
            }
            _ => self.out.push('_'),
        }
    }
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push('\t');
    }
}

/// JSON number text as CUE prints it (`1E+10` → `1e+10`).
fn float(s: &str) -> String {
    s.replace('E', "e")
}

/// A label: an identifier when it is one, else a quoted string.
pub(crate) fn label(s: &str) -> String {
    let mut cs = s.chars();
    let ident = cs
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '$')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if ident { s.to_owned() } else { quote(s) }
}

/// A double-quoted CUE string (Go's `strconv.Quote` rules, printable Unicode kept).
pub(crate) fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    escape(&mut o, s, false);
    o.push('"');
    o
}

fn escape(o: &mut String, s: &str, multiline: bool) {
    for c in s.chars() {
        match c {
            '"' if !multiline => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' if !multiline => o.push_str("\\t"),
            '\t' => o.push('\t'),
            '\r' => o.push_str("\\r"),
            '\u{7}' => o.push_str("\\a"),
            '\u{8}' => o.push_str("\\b"),
            '\u{c}' => o.push_str("\\f"),
            '\u{b}' => o.push_str("\\v"),
            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => {
                let n = c as u32;
                if n < 0x10000 {
                    let _ = write!(o, "\\u{n:04x}");
                } else {
                    let _ = write!(o, "\\U{n:08x}");
                }
            }
            c => o.push(c),
        }
    }
}

/// The `#` count that lets `s` be written raw: no `"#…` or `\#…` (or `"""#…` in a block)
/// inside it.
fn hashes(s: &str, multiline: bool) -> String {
    let mut h = String::new();
    loop {
        let q = if multiline {
            format!("\"\"\"{h}")
        } else {
            format!("\"{h}")
        };
        let b = format!("\\{h}");
        if !s.contains(&q) && !s.contains(&b) {
            return h;
        }
        h.push('#');
    }
}

/// A string value as `cue` writes it: `"…"`, `#"…"#` when that avoids escaping quotes or
/// backslashes, and `"""` blocks (indented to `depth`) for multi-line text.
fn string(s: &str, depth: usize) -> String {
    let multiline = s.contains('\n');
    let ctrl = s
        .chars()
        .any(|c| (c.is_control() && c != '\n') || c == '\u{2028}' || c == '\u{2029}');
    if !multiline {
        if ctrl || !s.contains(['"', '\\']) {
            return quote(s);
        }
        let h = hashes(s, false);
        return format!("{h}\"{s}\"{h}");
    }
    if ctrl && s.contains("\"\"\"") {
        return quote(s);
    }
    let h = if ctrl { String::new() } else { hashes(s, true) };
    let mut o = format!("{h}\"\"\"\n");
    for line in s.split('\n') {
        if !line.is_empty() {
            indent(&mut o, depth + 1);
            if h.is_empty() {
                escape(&mut o, line, true);
            } else {
                o.push_str(line);
            }
        }
        o.push('\n');
    }
    // `split` yields a trailing empty line for a trailing newline; the closing quotes follow.
    if s.ends_with('\n') {
        o.pop();
        o.push('\n');
    }
    indent(&mut o, depth + 1);
    o.push_str("\"\"\"");
    o.push_str(&h);
    o
}

fn bytes(b: &[u8]) -> String {
    let mut o = String::from("'");
    for &c in b {
        match c {
            b'\'' => o.push_str("\\'"),
            b'\\' => o.push_str("\\\\"),
            b'\n' => o.push_str("\\n"),
            0x20..=0x7e => o.push(char::from(c)),
            _ => {
                let _ = write!(o, "\\x{c:02x}");
            }
        }
    }
    o.push('\'');
    o
}

/// Formats generated CUE text like `cue` prints values.
pub(crate) fn format(src: &str) -> String {
    // Go's `cue import` writes with `format.Simplify()`.
    let opts = cuecue_format::FormatOptions {
        simplify: true,
        ..cuecue_format::FormatOptions::default()
    };
    cuecue_format::format_source(src, &opts).unwrap_or_else(|_| src.to_owned())
}

/// Formats `src`, generated from JSON with [`Gen::reflow`], as Go's `cue import` does after
/// `PatchExpr`: nodes in the structs and lists at `reflowed` (sorted `{`/`[` offsets), and
/// outside any struct or list if `root`, lose their relative positions, so the formatter lays
/// them out by width rather than as written. With `no_pos`, their brackets lose their offsets
/// too, as Go's TOML decoder builds lists without positions.
pub(crate) fn format_reflowed(src: &str, root: bool, reflowed: &[u32], no_pos: bool) -> String {
    use cuecue_format::{Node, Pos, RelPos};
    let popts = cuecue_syntax::ParseOptions::default().with_node_comments();
    let r = cuecue_syntax::parse_file_with(src, cuecue_syntax::FileId(0), &popts);
    if !r.diagnostics.is_empty() {
        return src.to_owned();
    }
    let (mut tree, file) = cuecue_format::lower(&r.ast, src);
    let mut stack = vec![(file, root)];
    let mut kids = Vec::new();
    while let Some((n, outer)) = stack.pop() {
        let flag = match tree.node_mut(n) {
            Node::List {
                lbrack: l,
                rbrack: r,
                ..
            }
            | Node::Struct {
                lbrace: l,
                rbrace: r,
                ..
            } => {
                let f = l
                    .offset()
                    .is_some_and(|o| reflowed.binary_search(&o).is_ok());
                if f && no_pos {
                    *l = Pos::NONE;
                    *r = Pos::NONE;
                } else if f {
                    *l = l.with_rel(RelPos::None);
                    *r = r.with_rel(RelPos::None);
                }
                f
            }
            _ => outer,
        };
        if flag {
            tree.set_rel(n, RelPos::None);
        }
        kids.clear();
        tree.children(n, &mut kids);
        stack.extend(kids.iter().map(|&k| (k, flag)));
    }
    let opts = cuecue_format::FormatOptions {
        simplify: true,
        ..cuecue_format::FormatOptions::default()
    };
    cuecue_format::print(&mut tree, file, &opts)
}

/// A data document as a CUE file body (fields for a map, else the bare value). With `src`,
/// list layout follows the source lines (`cue import`), laid out as `layout` says.
pub(crate) fn document(n: NodeRef<'_, '_>, src: Option<&str>, layout: Layout) -> String {
    document_with(Gen::new(src, layout), n)
}

/// [`document`] for data `cue` builds as an AST without positions (INI): lists on one line,
/// plain string literals.
pub(crate) fn document_plain(n: NodeRef<'_, '_>) -> String {
    document_with(
        Gen {
            plain: true,
            ..Gen::default()
        },
        n,
    )
}

fn document_with(mut g: Gen<'_>, n: NodeRef<'_, '_>) -> String {
    if matches!(n.kind(), Kind::Map(_)) {
        g.fields(n, 0);
    } else {
        g.value(n, 0);
    }
    g.out.push('\n');
    let root = !matches!(n.kind(), Kind::Map(_)) || g.reflows(n);
    g.finish(root)
}

impl<'s> Gen<'s> {
    /// A generator for `cue import` of `src`.
    pub(crate) fn new(src: Option<&'s str>, layout: Layout) -> Self {
        Gen {
            src,
            reflow: matches!(layout, Layout::Json | Layout::Toml).then(Vec::new),
            layout,
            ..Gen::default()
        }
    }

    /// The generated text formatted: reflowed with [`format_reflowed`] for JSON input, its
    /// top-level fields too if `root`.
    pub(crate) fn finish(&self, root: bool) -> String {
        match &self.reflow {
            Some(r) => format_reflowed(&self.out, root, r, self.layout == Layout::Toml),
            None => format(&self.out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuecue_encoding::{FileId, json};

    fn cue(j: &str) -> String {
        let d = json::decode(j, FileId(0)).expect("json");
        document(d.root().expect("root"), None, Layout::Source)
    }

    /// `cue import` of JSON (Go's `PatchExpr`): large lists and lists without spaces are
    /// laid out by width, small lists with spaces as written.
    #[test]
    fn json_import_reflows_like_go() {
        let import = |j: &str| {
            let d = json::decode(j, FileId(0)).expect("json");
            document(d.root().expect("root"), Some(j), Layout::Json)
        };
        let ints: Vec<String> = (0..30).map(|i| i.to_string()).collect();
        let a = format!("[\n {}\n]", ints.join(",\n "));
        assert_eq!(
            import(&format!(r#"{{"a": {a}}}"#)),
            format!("a: [{}]\n", ints.join(", "))
        );
        assert_eq!(import("{\"b\": [\n 1,\n 2\n]}"), "b: [\n\t1,\n\t2,\n]\n");
        let deep = format!("{}1{}", "[".repeat(60), "]".repeat(60));
        let want = format!("[[[\n\t{}1{}\n]]]\n", "[".repeat(57), "]".repeat(57));
        assert_eq!(import(&deep), want);
        // A small struct with spaces keeps its layout, as do hoisted JSON strings.
        assert_eq!(
            import("{\"a\": {\"x\": 1,\n \"y\": 2}}"),
            "a: {x: 1\n\ty: 2}\n"
        );
        let j = r#"{"s": "{\"x\": 1,\n \"y\": 2}"}"#;
        let d = json::decode(j, FileId(0)).expect("json");
        let doc = d.root().expect("root");
        let mut g = Gen {
            hoist: Some(Hoist::new(doc)),
            ..Gen::new(Some(j), Layout::Json)
        };
        g.fields(doc, 0);
        g.out.push('\n');
        assert_eq!(
            g.finish(false),
            "s: json.Marshal(_cue_s)\nlet _cue_s = {x: 1\n\ty: 2}\n"
        );
    }

    /// `cue import` of TOML: arrays by width, inline tables on one line, tables broken.
    #[test]
    fn toml_import_lays_out_like_go() {
        let ints: Vec<String> = (0..60).map(|i| i.to_string()).collect();
        let src = format!(
            "a = [{}]\nf = {{x = 1, y = 2}}\n\n[[arr]]\nk = 1\n",
            ints.join(", ")
        );
        let d = cuecue_encoding::toml::decode(&src, FileId(0)).expect("toml");
        let out = document(d.root().expect("root"), Some(&src), Layout::Toml);
        let a = format!("\t{},\n", ints.join(",\n\t"));
        assert_eq!(
            out,
            format!("a: [\n{a}]\nf: {{x: 1, y: 2}}\narr: [\n\t{{\n\t\tk: 1\n\t}},\n]\n")
        );
    }

    #[test]
    fn layout_matches_cue() {
        assert_eq!(cue(r#"{"a":{"b":{"c":1}}}"#), "a: b: c: 1\n");
        assert_eq!(cue(r#"{"l":[1,{"x":2},[]]}"#), "l: [1, {x: 2}, []]\n");
        assert_eq!(cue(r#"{"a":{"b":1,"c":2}}"#), "a: {\n\tb: 1\n\tc: 2\n}\n");
        assert_eq!(
            cue(r#"{"x-y":{},"e":1E+10}"#),
            "\"x-y\": {}\ne:     1e+10\n"
        );
        assert_eq!(cue(r#"{"s":"a\nb"}"#), "s: \"\"\"\n\ta\n\tb\n\t\"\"\"\n");
        assert_eq!(
            cue(r##"{"w":"C:\\x","h":"x \"# y"}"##),
            "w: #\"C:\\x\"#\nh: ##\"x \"# y\"##\n"
        );
    }

    /// Go's JSON decoder accepts 10,000 levels; generating CUE for them must not overflow.
    #[test]
    fn deep_lists_do_not_overflow() {
        let h = std::thread::spawn(|| {
            let n = 9_990;
            let j = format!("{}1{}", "[".repeat(n), "]".repeat(n));
            let d = json::decode(&j, FileId(0)).expect("json");
            let mut g = Gen::default();
            g.value(d.root().expect("root"), 0);
            assert_eq!(g.out.matches('[').count(), n);
        });
        assert!(h.join().is_ok());
    }
}
