//! Data documents (YAML, TOML, ...) as CUE source text, with an offset map back to the data
//! file so errors point into it. JSON is valid CUE and is compiled as written.

use cuecue_encoding::{Kind, NodeRef};
use cuecue_syntax::Span;

/// The source offset of text that has no position in its data file.
pub(crate) const NOPOS: u32 = u32::MAX;

/// CUE text and `(text offset, source offset)` pairs, sorted by text offset. A source offset
/// of [`NOPOS`] means the text from there has no position.
#[derive(Debug, Default)]
#[allow(clippy::struct_field_names)] // `text` is the CUE text, used throughout
pub(crate) struct Text {
    pub text: String,
    pub map: Vec<(u32, u32)>,
    /// The decoder supplies an embedded expression for this document.
    pub embedded_document: bool,
    /// Decoded numeric literals whose spelling is not a CUE number token.
    pub floats: Vec<Span>,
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
        self.floats
            .extend(t.floats.iter().map(|s| Span::new(o + s.start, o + s.end)));
        self.text.push_str(&t.text);
        for i in &t.imports {
            if !self.imports.contains(i) {
                self.imports.push(i.clone());
            }
        }
    }

    /// Go's Decoder.EvalFile embeds an expression unless the first field
    /// already has the position of its struct. Stream positions carry no
    /// language experiments. Ordinary JSON keeps the CUE parser's settings.
    pub(crate) fn document(n: NodeRef<'_, '_>, src: &str, kind: cuecue_load::FileKind) -> Self {
        use cuecue_load::FileKind;
        let mut text = Self::default();
        text.node(n, src, matches!(kind, FileKind::Json | FileKind::Jsonl));
        text.embedded_document = matches!(kind, FileKind::Jsonl | FileKind::Yaml)
            && n.entries()
                .next()
                .is_none_or(|(key, _)| key.span().start != n.span().start);
        text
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
                if matches!(
                    s.trim_start_matches(['+', '-']),
                    "NaN" | "Inf" | "nan" | "inf"
                ) {
                    // YAML MakeNum puts a minus in a separate unary expression
                    // at the same position. TOML keeps both signs in the literal.
                    let start = if s == "-Inf" {
                        self.map.push((o + 1, n.span().start));
                        o + 1
                    } else {
                        o
                    };
                    t.push_str(s);
                    self.floats.push(Span::new(start, self.off()));
                } else {
                    // A float written like an integer (YAML `!!float 1`) keeps its type.
                    if !s.contains(['.', 'e', 'E']) && !s.starts_with(['+', '-']) {
                        t.push_str("number & ");
                    }
                    t.push_str(s);
                }
            }
            Kind::String(s) => quote(t, s),
            Kind::DateTime(s, kind) => {
                const IMPORT: &str = "_tomlTime \"time\"";
                if !self.imports.iter().any(|i| i == IMPORT) {
                    self.imports.push(IMPORT.into());
                }
                quote(t, s);
                self.map
                    .push((u32::try_from(t.len()).unwrap_or(u32::MAX), NOPOS));
                kind.append_constraint(t, "_tomlTime");
            }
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
                    quote(&mut self.text, k.as_str().unwrap_or_default());
                    self.text.push_str(": ");
                    self.value(v);
                }
                self.text.push('}');
            }
            _ => t.push('_'),
        }
    }
}

pub(crate) use cuecue_syntax::literal::append_quote as quote;
pub(crate) fn quote_bytes(t: &mut String, b: &[u8]) {
    t.push_str(&cuecue_syntax::literal::quote_bytes(b, None));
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
            quote(&mut out.text, &l.name);
        }
        out.text.push_str(": ");
    }
    out.append(value);
    out.text.push('\n');
}

pub(crate) use cuecue_syntax::literal::{is_valid_ident as is_ident, label_needs_quoting};

/// Text read like `cue`'s decoders, through `unicode.BOMOverride`: a leading UTF-8 byte
/// order mark is dropped.
pub(crate) fn strip_bom(src: &str) -> &str {
    src.strip_prefix('\u{feff}').unwrap_or(src)
}
