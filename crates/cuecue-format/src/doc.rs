//! The Wadler-Lindig document algebra of Go's `internal/pretty` (doc.go), as an arena.
//!
//! A [`Doc`] is `Option<DocId>`; `None` is Go's nil (the empty document). Go compares a few
//! shared singletons by pointer identity (`sep == lineBreakOrComma`); here they live at fixed
//! ids, so `==` on ids is the same test. String contents are copied into one text buffer.

/// Identifies a document node in a [`Docs`] arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DocId(u32);

pub(crate) type Doc = Option<DocId>;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Text {
    pub(crate) start: u32,
    pub(crate) len: u32,
    pub(crate) width: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum D {
    Str(Text),
    Soft(Text),
    Hard,
    Bare,
    Cat(DocId, DocId),
    Nest(DocId),
    Group(DocId),
    NextGroupNoop(DocId),
    BodyShape { body: DocId, trailing: Doc },
    Infinite(DocId),
    Finite(DocId),
    Switch { broken: Doc, flat: Doc },
    Table { start: u32, len: u32 },
}

/// One table row under construction (Go's `row`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Row {
    pub(crate) sep: Doc,
    pub(crate) raw: Doc,
    pub(crate) cells: Vec<Doc>,
    pub(crate) doc_comment: Doc,
    pub(crate) has_comment: bool,
    pub(crate) opener: bool,
    pub(crate) allow_row_break: bool,
    pub(crate) merged_first_cell: Doc,
}

/// A row stored in the arena; cells are a range of [`Docs::cells`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct StoredRow {
    pub(crate) sep: Doc,
    pub(crate) raw: Doc,
    pub(crate) cells: (u32, u32),
    pub(crate) doc_comment: Doc,
    pub(crate) has_comment: bool,
    pub(crate) allow_row_break: bool,
    pub(crate) merged_first_cell: Doc,
}

#[derive(Debug)]
pub(crate) struct Docs {
    nodes: Vec<(D, bool, bool)>,
    text: String,
    rows: Vec<StoredRow>,
    cells: Vec<Doc>,
}

macro_rules! singletons {
    ($($name:ident = $idx:expr;)*) => {
        $(pub(crate) const $name: DocId = DocId($idx);)*
    };
}

singletons! {
    HARD = 0;
    BARE = 1;
    BREAK_OR_EMPTY = 2;
    BREAK_OR_SPACE = 3;
    BREAK_OR_COMMA = 4;
    BLANK_LINE = 5;
    COMMA = 6;
    COMMA_WHEN_BROKEN = 7;
    LBRACKET = 8;
    HASH_LBRACKET = 9;
    HASH_LBRACE = 10;
    RBRACKET = 11;
    LBRACE = 12;
    RBRACE = 13;
    LPAREN = 14;
    RPAREN = 15;
    SPACE = 16;
    COMMA_SPACE = 17;
    PERIOD = 18;
    COLON = 19;
    EQUALS = 20;
    EQUALS_SPACE = 21;
    SPACE_EQUALS = 22;
    FOR = 23;
    FOR_SPACE = 24;
    IN_SPACE = 25;
    BOTTOM = 26;
    ELLIPSIS = 27;
    SWITCH_HARD = 28;
}

impl Docs {
    pub(crate) fn new() -> Self {
        let mut d = Docs {
            nodes: Vec::with_capacity(1024),
            text: String::with_capacity(1024),
            rows: Vec::new(),
            cells: Vec::new(),
        };
        d.push(D::Hard, false, true);
        d.push(D::Bare, false, true);
        d.soft("");
        d.soft(" ");
        d.soft(", ");
        d.push(D::Cat(BARE, HARD), false, true);
        let comma = d.lit_raw(",");
        d.switch_mode(Some(comma), None);
        for s in [
            "[", "#[", "#{", "]", "{", "}", "(", ")", " ", ", ", ".", ":", "=", " = ", " =", "for",
            "for ", " in ", "_|_", "...",
        ] {
            d.lit_raw(s);
        }
        d.switch_mode(None, Some(HARD));
        debug_assert_eq!(d.nodes.len(), 29);
        d
    }

    fn push(&mut self, n: D, converts: bool, breaks: bool) -> DocId {
        #[allow(clippy::cast_possible_truncation)]
        let id = DocId(self.nodes.len() as u32);
        self.nodes.push((n, converts, breaks));
        id
    }

    pub(crate) fn get(&self, d: DocId) -> D {
        self.nodes[d.0 as usize].0
    }

    pub(crate) fn converts(&self, d: Doc) -> bool {
        d.is_some_and(|d| self.nodes[d.0 as usize].1)
    }

    /// Go's `docCanBreak`.
    pub(crate) fn can_break(&self, d: Doc) -> bool {
        d.is_some_and(|d| self.nodes[d.0 as usize].2)
    }

    fn text_of(&mut self, s: &str) -> Text {
        #[allow(clippy::cast_possible_truncation)]
        let t = Text {
            start: self.text.len() as u32,
            len: s.len() as u32,
            width: s.chars().count() as u32,
        };
        self.text.push_str(s);
        t
    }

    pub(crate) fn str(&self, t: Text) -> &str {
        &self.text[t.start as usize..(t.start + t.len) as usize]
    }

    fn lit_raw(&mut self, s: &str) -> DocId {
        let t = self.text_of(s);
        self.push(D::Str(t), false, false)
    }

    /// Go's `stringLit`: `None` for the empty string.
    pub(crate) fn lit(&mut self, s: &str) -> Doc {
        if s.is_empty() {
            return None;
        }
        Some(self.lit_raw(s))
    }

    /// Go's `lineBreakSoft`.
    pub(crate) fn soft(&mut self, flat: &str) -> DocId {
        let t = self.text_of(flat);
        self.push(D::Soft(t), true, true)
    }

    pub(crate) fn cat(&mut self, a: Doc, b: Doc) -> Doc {
        match (a, b) {
            (None, x) | (x, None) => x,
            (Some(x), Some(y)) => {
                let c = self.converts(a) || self.converts(b);
                let br = self.can_break(a) || self.can_break(b);
                Some(self.push(D::Cat(x, y), c, br))
            }
        }
    }

    /// Go's `cats`.
    pub(crate) fn cats<const N: usize>(&mut self, docs: [Doc; N]) -> Doc {
        docs.into_iter().fold(None, |acc, d| self.cat(acc, d))
    }

    pub(crate) fn cats_slice(&mut self, docs: &[Doc]) -> Doc {
        docs.iter().fold(None, |acc, &d| self.cat(acc, d))
    }

    /// Go's `sep`.
    pub(crate) fn sep(&mut self, sep: Doc, docs: &[Doc]) -> Doc {
        let mut result: Doc = None;
        for &d in docs {
            if d.is_none() {
                continue;
            }
            result = if result.is_none() {
                d
            } else {
                let r = self.cat(result, sep);
                self.cat(r, d)
            };
        }
        result
    }

    pub(crate) fn nest(&mut self, d: Doc) -> Doc {
        let x = d?;
        let (c, b) = (self.converts(d), self.can_break(d));
        Some(self.push(D::Nest(x), c, b))
    }

    pub(crate) fn group(&mut self, d: Doc) -> Doc {
        let x = d?;
        let b = self.can_break(d);
        Some(self.push(D::Group(x), false, b))
    }

    pub(crate) fn next_group_noop(&mut self, d: Doc) -> Doc {
        let x = d?;
        let b = self.can_break(d);
        Some(self.push(D::NextGroupNoop(x), false, b))
    }

    pub(crate) fn body_shape(&mut self, body: Doc, trailing: Doc) -> Doc {
        let body = body?;
        Some(self.push(D::BodyShape { body, trailing }, false, true))
    }

    pub(crate) fn infinite_width(&mut self, d: Doc) -> Doc {
        d?;
        let a = self.as_infinite_width(d);
        let child = self.group(a);
        let b = self.can_break(child);
        Some(self.push(D::Infinite(child?), false, b))
    }

    pub(crate) fn finite_width(&mut self, d: Doc) -> Doc {
        d?;
        let child = self.group(d);
        let b = self.can_break(child);
        Some(self.push(D::Finite(child?), false, b))
    }

    pub(crate) fn switch_mode(&mut self, broken: Doc, flat: Doc) -> DocId {
        let b = self.can_break(broken);
        self.push(D::Switch { broken, flat }, true, b)
    }

    pub(crate) fn table(&mut self, rows: Vec<Row>) -> Doc {
        if rows.is_empty() {
            return None;
        }
        let converts = rows.iter().any(|r| {
            self.converts(r.sep)
                || self.converts(r.raw)
                || self.converts(r.doc_comment)
                || r.cells.iter().any(|&c| self.converts(c))
        });
        #[allow(clippy::cast_possible_truncation)]
        let start = self.rows.len() as u32;
        #[allow(clippy::cast_possible_truncation)]
        let len = rows.len() as u32;
        for r in rows {
            #[allow(clippy::cast_possible_truncation)]
            let cs = self.cells.len() as u32;
            #[allow(clippy::cast_possible_truncation)]
            let cl = r.cells.len() as u32;
            self.cells.extend_from_slice(&r.cells);
            self.rows.push(StoredRow {
                sep: r.sep,
                raw: r.raw,
                cells: (cs, cl),
                doc_comment: r.doc_comment,
                has_comment: r.has_comment,
                allow_row_break: r.allow_row_break,
                merged_first_cell: r.merged_first_cell,
            });
        }
        Some(self.push(D::Table { start, len }, converts, true))
    }

    pub(crate) fn rows(&self, start: u32, len: u32) -> &[StoredRow] {
        &self.rows[start as usize..(start + len) as usize]
    }

    pub(crate) fn row_cells(&self, r: &StoredRow) -> &[Doc] {
        &self.cells[r.cells.0 as usize..(r.cells.0 + r.cells.1) as usize]
    }

    /// Go's `asInfiniteWidth`.
    pub(crate) fn as_infinite_width(&mut self, d: Doc) -> Doc {
        let Some(id) = d else { return d };
        if !self.converts(d) {
            return d;
        }
        match self.get(id) {
            D::Soft(t) => Some(self.push(D::Str(t), false, false)),
            D::Cat(l, r) => {
                let l = self.as_infinite_width(Some(l));
                let r = self.as_infinite_width(Some(r));
                self.cat(l, r)
            }
            D::Nest(c) => {
                let c = self.as_infinite_width(Some(c));
                self.nest(c)
            }
            D::Switch { broken, flat } => {
                let b = self.as_infinite_width(broken);
                let f = self.as_infinite_width(flat);
                Some(self.switch_mode(b, f))
            }
            D::Table { start, len } => {
                let mut rows = Vec::with_capacity(len as usize);
                for i in start..start + len {
                    let r = self.rows[i as usize];
                    let cells: Vec<Doc> = self.row_cells(&r).to_vec();
                    let cells = cells
                        .into_iter()
                        .map(|c| self.as_infinite_width(c))
                        .collect();
                    rows.push(Row {
                        sep: self.as_infinite_width(r.sep),
                        raw: self.as_infinite_width(r.raw),
                        doc_comment: self.as_infinite_width(r.doc_comment),
                        cells,
                        has_comment: r.has_comment,
                        opener: false,
                        allow_row_break: r.allow_row_break,
                        merged_first_cell: self.as_infinite_width(r.merged_first_cell),
                    });
                }
                self.table(rows)
            }
            _ => d,
        }
    }
}
