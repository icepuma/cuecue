//! Data documents (YAML, TOML, ...) as CUE source text, with an offset map back to the data
//! file so errors point into it. JSON is valid CUE and is compiled as written.

use std::fmt::Write as _;

use cuecue_encoding::{Kind, NodeRef};

/// The source offset of text that has no position in its data file.
pub(crate) const NOPOS: u32 = u32::MAX;

/// CUE text and `(text offset, source offset)` pairs, sorted by text offset. A source offset
/// of [`NOPOS`] means the text from there has no position.
#[derive(Debug, Default)]
#[allow(clippy::struct_field_names)] // `text` is the CUE text, used throughout
pub(crate) struct Text {
    pub text: String,
    pub map: Vec<(u32, u32)>,
    /// Import specs the text needs (a converted schema placed as an expression), declared at
    /// the top of the file it is compiled in: Go's `astutil.Sanitize` adds them.
    pub imports: Vec<String>,
}

impl Text {
    pub(crate) fn off(&self) -> u32 {
        u32::try_from(self.text.len()).unwrap_or(u32::MAX)
    }

    /// Appends source text that maps to itself at `src_offset`.
    pub(crate) fn source(&mut self, s: &str, src_offset: u32) {
        let o = self.off();
        self.map.push((o, src_offset));
        self.text.push_str(s);
    }

    /// Appends text of another `Text`.
    pub(crate) fn append(&mut self, t: &Text) {
        let o = self.off();
        self.map.extend(t.map.iter().map(|&(g, s)| (g + o, s)));
        self.text.push_str(&t.text);
        for i in &t.imports {
            if !self.imports.contains(i) {
                self.imports.push(i.clone());
            }
        }
    }

    /// Appends a document node: JSON as written, other formats generated.
    pub(crate) fn node(&mut self, n: NodeRef<'_, '_>, src: &str, json: bool) {
        if json {
            let sp = n.span();
            let s = src
                .get(sp.start as usize..sp.end as usize)
                .unwrap_or("null");
            let o = self.off();
            self.source(s, sp.start);
            self.json_labels(n, o, sp.start);
        } else {
            self.value(n);
        }
    }

    /// Go's `json.PatchExpr` turns labels that need no quotes into identifiers starting one
    /// past the opening quote, so they are reported there.
    fn json_labels(&mut self, n: NodeRef<'_, '_>, text: u32, src: u32) {
        match n.kind() {
            Kind::List(_) => {
                for it in n.items() {
                    self.json_labels(it, text, src);
                }
            }
            Kind::Map(_) => {
                for (k, v) in n.entries() {
                    if !label_needs_quoting(k.as_str().unwrap_or_default()) {
                        let at = k.span().start;
                        let t = text + (at - src);
                        self.map.push((t, at + 1));
                        self.map.push((t + 1, at + 1));
                    }
                    self.json_labels(v, text, src);
                }
            }
            _ => {}
        }
    }

    /// Appends a node as generated CUE (whatever its format).
    pub(crate) fn value(&mut self, n: NodeRef<'_, '_>) {
        let o = self.off();
        self.map.push((o, n.span().start));
        let t = &mut self.text;
        match n.kind() {
            Kind::Null => t.push_str("null"),
            Kind::Empty => t.push_str("*null | _"),
            Kind::Bool(b) => t.push_str(if *b { "true" } else { "false" }),
            Kind::Int(s) => t.push_str(s),
            Kind::Float(s) => {
                // A float written like an integer (YAML `!!float 1`) keeps its type.
                if !s.contains(['.', 'e', 'E']) && !s.starts_with(['+', '-', 'N', 'I']) {
                    t.push_str("number & ");
                }
                t.push_str(s);
            }
            Kind::String(s) | Kind::DateTime(s, _) => quote(t, s, '"'),
            Kind::Bytes(b) => quote_bytes(t, b),
            Kind::List(_) => {
                t.push('[');
                for (i, it) in n.items().enumerate() {
                    if i > 0 {
                        self.text.push_str(", ");
                    }
                    self.value(it);
                }
                self.text.push(']');
            }
            Kind::Map(_) => {
                t.push('{');
                for (i, (k, v)) in n.entries().enumerate() {
                    if i > 0 {
                        self.text.push_str(", ");
                    }
                    let o = self.off();
                    self.map.push((o, k.span().start));
                    quote(&mut self.text, k.as_str().unwrap_or_default(), '"');
                    self.text.push_str(": ");
                    self.value(v);
                }
                self.text.push('}');
            }
            _ => t.push('_'),
        }
    }
}

/// A CUE bytes literal.
pub(crate) fn quote_bytes(t: &mut String, b: &[u8]) {
    t.push('\'');
    for &c in b {
        match c {
            b'\'' | b'\\' => {
                t.push('\\');
                t.push(char::from(c));
            }
            0x20..=0x7e => t.push(char::from(c)),
            _ => {
                let _ = write!(t, "\\x{c:02x}");
            }
        }
    }
    t.push('\'');
}

/// A quoted CUE string or label.
pub(crate) fn quote(t: &mut String, s: &str, q: char) {
    t.push(q);
    for c in s.chars() {
        match c {
            '\\' => t.push_str("\\\\"),
            '\n' => t.push_str("\\n"),
            '\r' => t.push_str("\\r"),
            '\t' => t.push_str("\\t"),
            c if c == q => {
                t.push('\\');
                t.push(c);
            }
            c if c.is_control() => {
                let _ = write!(t, "\\u{:04x}", c as u32);
            }
            c => t.push(c),
        }
    }
    t.push(q);
}

/// A placement label (`-l`): its name, and whether it was written as an identifier (Go's
/// `ast.Ident`: `#A:` places a definition) rather than computed as a string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Label {
    pub name: String,
    pub ident: bool,
}

/// Appends `labels: … : value` (just `value` without labels), each placement on its own line.
pub(crate) fn place(out: &mut Text, labels: &[Label], value: &Text) {
    for l in labels {
        if l.ident {
            out.text.push_str(&l.name);
        } else {
            quote(&mut out.text, &l.name, '"');
        }
        out.text.push_str(": ");
    }
    out.append(value);
    out.text.push('\n');
}

/// Go's `ast.StringLabelNeedsQuoting`.
fn label_needs_quoting(s: &str) -> bool {
    let mut cs = s.chars();
    s.starts_with(['#', '_'])
        || !cs.next().is_some_and(|c| c.is_alphabetic() || c == '$')
        || !cs.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// Whether `s` is a CUE identifier (a label written without quotes).
pub(crate) fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$' || c == '#')
        && cs.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// Text read like `cue`'s decoders, through `unicode.BOMOverride`: a leading UTF-8 byte
/// order mark is dropped.
pub(crate) fn strip_bom(src: &str) -> &str {
    src.strip_prefix('\u{feff}').unwrap_or(src)
}
