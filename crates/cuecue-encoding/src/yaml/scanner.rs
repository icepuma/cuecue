//! A port of the libyaml scanner as found in `go.yaml.in/yaml/v3` (`scannerc.go`).
//!
//! Comments are collected as go-yaml collects them (see `comments.rs`), and consumed exactly
//! where go-yaml consumes them, since that affects which tabs are accepted. Marks carry byte
//! offsets for spans plus go-yaml's character-based index and column, which drive indentation
//! and error lines.

// Columns and indents are bounded by the input length; go-yaml uses signed ints for them.
#![allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]

use std::borrow::Cow;

use crate::fxhash::FxHashMap;

mod comments;

pub(crate) use comments::Comment;

/// A position. `index` and `column` count characters, like go-yaml; `byte` is the offset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mark {
    pub(crate) byte: usize,
    pub(crate) index: usize,
    pub(crate) line: usize,
    pub(crate) column: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarStyle {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Tok<'a> {
    StreamStart,
    StreamEnd,
    ReservedDirective,
    VersionDirective(u8, u8),
    TagDirective(String, String),
    DocumentStart,
    DocumentEnd,
    BlockSequenceStart,
    BlockMappingStart,
    BlockEnd,
    FlowSequenceStart,
    FlowSequenceEnd,
    FlowMappingStart,
    FlowMappingEnd,
    BlockEntry,
    FlowEntry,
    Key,
    Value,
    Alias(Cow<'a, str>),
    Anchor(Cow<'a, str>),
    Tag(String, String),
    Scalar(Cow<'a, str>, ScalarStyle),
}

#[derive(Clone, Debug)]
pub(crate) struct Token<'a> {
    pub(crate) tok: Tok<'a>,
    pub(crate) start: Mark,
    pub(crate) end: Mark,
}

/// A libyaml error: `context`/`context_mark` are optional.
#[derive(Clone, Debug)]
pub(crate) struct YamlError {
    pub(crate) kind: ErrorKind,
    pub(crate) context_mark: Option<Mark>,
    pub(crate) problem: String,
    pub(crate) problem_mark: Mark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    Reader,
    Scanner,
    Parser,
    Goccy,
}

impl YamlError {
    /// go-yaml's `parser.fail`: the line reported (0 for none), with its off-by-one quirks.
    pub(crate) fn line(&self) -> usize {
        if self.kind == ErrorKind::Goccy {
            return self.problem_mark.line + 1;
        }
        let bump = usize::from(self.kind == ErrorKind::Scanner);
        match self.context_mark {
            Some(m) if m.line != 0 => m.line + bump,
            _ if self.problem_mark.line != 0 => self.problem_mark.line + bump,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct SimpleKey {
    possible: bool,
    required: bool,
    token_number: usize,
    mark: Mark,
}

type R<T> = Result<T, YamlError>;

const MAX_FLOW_LEVEL: usize = 10_000;
const MAX_INDENTS: usize = 10_000;

pub(crate) struct Scanner<'a> {
    src: &'a str,
    /// `src` plus NUL padding, so lookahead never goes out of bounds.
    b: Vec<u8>,
    pos: usize,
    mark: Mark,
    newlines: usize,
    tokens: Vec<Token<'a>>,
    head: usize,
    parsed: usize,
    token_available: bool,
    stream_start_produced: bool,
    indent: isize,
    indents: Vec<isize>,
    simple_key_allowed: bool,
    simple_keys: Vec<SimpleKey>,
    simple_keys_by_tok: FxHashMap<usize, usize>,
    flow_level: usize,
    /// Only the preview codec distinguishes flow map depth from sequence depth.
    goccy_flow_maps: Option<usize>,
    /// Source cursor for goccy's rune-based columns after a tag.
    tag_cursor: Option<Mark>,
    /// goccy ends a plain continuation on return to the last delimiter column.
    last_delimiter: Option<usize>,
    /// goccy lexes the whole input before checking key and value placement.
    mapping_error: Option<(Mark, &'static str)>,
    /// Start of the 512-byte read chunk holding the first character go-yaml's reader rejects.
    bad_chunk: Option<usize>,
    pub(crate) error: Option<YamlError>,
    /// go-yaml's `parser.comments`: collected comments, consumed by the parser from
    /// `comments_head` on.
    pub(crate) comments: Vec<Comment>,
    pub(crate) comments_head: usize,
}

fn width(c: u8) -> usize {
    match c {
        _ if c & 0x80 == 0 => 1,
        _ if c & 0xe0 == 0xc0 => 2,
        _ if c & 0xf0 == 0xe0 => 3,
        _ if c & 0xf8 == 0xf0 => 4,
        _ => 0,
    }
}

/// Characters go-yaml's reader accepts.
fn allowed(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='~' | '\u{85}' | '\u{a0}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}')
        || c >= '\u{10000}'
}

fn is_alpha(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

impl<'a> Scanner<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        let goccy = super::goccy();
        let mut b = Vec::with_capacity(src.len() + 8);
        b.extend_from_slice(src.as_bytes());
        b.extend_from_slice(&[0; 8]);
        Self {
            src,
            b,
            pos: 0,
            mark: Mark::default(),
            newlines: 0,
            tokens: Vec::new(),
            head: 0,
            parsed: 0,
            token_available: false,
            stream_start_produced: false,
            indent: -1,
            indents: Vec::new(),
            simple_key_allowed: false,
            simple_keys: Vec::new(),
            simple_keys_by_tok: FxHashMap::default(),
            flow_level: 0,
            goccy_flow_maps: goccy.then_some(0),
            tag_cursor: None,
            last_delimiter: None,
            mapping_error: None,
            bad_chunk: src
                .char_indices()
                .find(|&(_, c)| !goccy && !allowed(c))
                .map(|(i, _)| i / 512 * 512),
            error: None,
            comments: Vec::new(),
            comments_head: 0,
        }
    }

    pub(super) fn goccy(&self) -> bool {
        self.goccy_flow_maps.is_some()
    }

    // --- character classes at offset `k` from the current position ---

    fn at(&self, k: usize) -> u8 {
        self.b.get(self.pos + k).copied().unwrap_or(0)
    }
    fn is_z(&self, k: usize) -> bool {
        self.pos + k >= self.src.len() || (!self.goccy() && self.at(k) == 0)
    }
    fn is_blank(&self, k: usize) -> bool {
        matches!(self.at(k), b' ' | b'\t')
    }
    fn is_break(&self, k: usize) -> bool {
        match self.at(k) {
            b'\r' | b'\n' => true,
            0xc2 => self.at(k + 1) == 0x85,
            0xe2 => self.at(k + 1) == 0x80 && matches!(self.at(k + 2), 0xa8 | 0xa9),
            _ => false,
        }
    }
    fn is_breakz(&self, k: usize) -> bool {
        self.is_break(k) || self.is_z(k)
    }
    fn is_blankz(&self, k: usize) -> bool {
        self.is_blank(k) || self.is_breakz(k)
    }
    fn is_crlf(&self) -> bool {
        self.at(0) == b'\r' && self.at(1) == b'\n'
    }

    // --- movement ---

    fn skip(&mut self) {
        if !self.is_blank(0) {
            self.newlines = 0;
        }
        let w = width(self.at(0)).max(1);
        self.mark.index += 1;
        self.mark.column += 1;
        self.pos += w;
        self.mark.byte = self.pos;
    }

    fn skip_line(&mut self) {
        if self.is_crlf() {
            self.mark.index += 2;
            self.mark.column = 0;
            self.mark.line += 1;
            self.pos += 2;
            self.newlines += 1;
        } else if self.is_break(0) {
            self.mark.index += 1;
            self.mark.column = 0;
            self.mark.line += 1;
            self.pos += width(self.at(0)).max(1);
            self.newlines += 1;
        }
        self.mark.byte = self.pos;
    }

    fn read(&mut self, s: &mut String) {
        if !self.is_blank(0) {
            self.newlines = 0;
        }
        let w = width(self.at(0)).max(1);
        s.push_str(self.src.get(self.pos..self.pos + w).unwrap_or(""));
        self.pos += w;
        self.mark.index += 1;
        self.mark.column += 1;
        self.mark.byte = self.pos;
    }

    fn read_line(&mut self, s: &mut String) {
        if self.is_crlf() {
            s.push('\n');
            self.pos += 2;
            self.mark.index += 1;
        } else if matches!(self.at(0), b'\r' | b'\n') {
            s.push('\n');
            self.pos += 1;
        } else if self.at(0) == 0xc2 && self.at(1) == 0x85 {
            s.push('\n');
            self.pos += 2;
        } else if self.at(0) == 0xe2 && self.at(1) == 0x80 && matches!(self.at(2), 0xa8 | 0xa9) {
            s.push_str(self.src.get(self.pos..self.pos + 3).unwrap_or(""));
            self.pos += 3;
        } else {
            return;
        }
        self.mark.index += 1;
        self.mark.column = 0;
        self.mark.line += 1;
        self.newlines += 1;
        self.mark.byte = self.pos;
    }

    // --- errors ---

    fn err<T>(&mut self, context: Option<Mark>, problem: &str) -> R<T> {
        let e = YamlError {
            kind: if self.goccy() {
                ErrorKind::Goccy
            } else {
                ErrorKind::Scanner
            },
            context_mark: context,
            problem: problem.into(),
            problem_mark: if self.goccy() {
                context.unwrap_or(self.mark)
            } else {
                self.mark
            },
        };
        self.error = Some(e.clone());
        Err(e)
    }

    // --- token queue ---

    fn insert(&mut self, pos: Option<usize>, mut t: Token<'a>) {
        if let Some(cursor) = &mut self.tag_cursor
            && matches!(t.tok, Tok::Scalar(..))
            && cursor.line == t.start.line
        {
            // goccy.scanTag consumes the leading '!' without advancing its
            // column. Convert the resulting column to bytes as CUE does,
            // moving forward from the previous conversion on this line.
            while cursor.column < t.start.column {
                cursor.byte += width(self.b[cursor.byte]);
                cursor.column += 1;
            }
            t.start.byte = cursor.byte;
        }
        if self.head > 0 && self.head == self.tokens.len() {
            self.tokens.clear();
            self.head = 0;
        }
        match pos {
            None => self.tokens.push(t),
            Some(p) => {
                let i = (self.head + p).min(self.tokens.len());
                self.tokens.insert(i, t);
            }
        }
    }

    fn simple(&mut self, tok: Tok<'a>) {
        let start = self.mark;
        self.skip();
        let end = self.mark;
        self.insert(None, Token { tok, start, end });
    }

    /// The next token without consuming it.
    pub(crate) fn peek(&mut self) -> R<&Token<'a>> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        if !self.token_available {
            self.fetch_more_tokens()?;
        }
        self.tokens.get(self.head).ok_or_else(|| YamlError {
            kind: ErrorKind::Scanner,
            context_mark: None,
            problem: "no more tokens".into(),
            problem_mark: self.mark,
        })
    }

    pub(crate) fn skip_token(&mut self) {
        self.token_available = false;
        self.parsed += 1;
        self.head += 1;
    }

    /// The preview parser treats a standalone comment as a token when
    /// reporting unexpected input after a complete value.
    pub(super) fn unexpected_mark(&self, next: Mark) -> Mark {
        let Some(prev) = self.head.checked_sub(1).and_then(|i| self.tokens.get(i)) else {
            return next;
        };
        let Some(gap) = self.src.get(prev.end.byte..next.byte) else {
            return next;
        };
        gap.lines()
            .enumerate()
            .skip(1)
            .find(|(_, text)| text.trim_start().starts_with('#'))
            .map_or(next, |(offset, _)| Mark {
                line: prev.end.line + offset,
                ..next
            })
    }

    /// Moves the next token out of the queue without consuming it; put it back with
    /// [`Self::restore_peeked`] or drop it with [`Self::skip_token`].
    pub(crate) fn take_peeked(&mut self) -> R<Token<'a>> {
        self.peek()?;
        let placeholder = Token {
            tok: Tok::FlowEntry,
            start: self.tokens[self.head].start,
            end: self.tokens[self.head].end,
        };
        Ok(std::mem::replace(&mut self.tokens[self.head], placeholder))
    }

    pub(crate) fn restore_peeked(&mut self, t: Token<'a>) {
        self.tokens[self.head] = t;
    }

    fn fetch_more_tokens(&mut self) -> R<()> {
        if self.goccy() {
            while !self.tokens.last().is_some_and(|t| t.tok == Tok::StreamEnd) {
                self.fetch_next_token()?;
            }
            if let Some((at, problem)) = self.mapping_error {
                return self.err(Some(at), problem);
            }
            self.token_available = true;
            return Ok(());
        }
        loop {
            // go-yaml decodes its input in 512-byte reads and fails once it reaches a bad one.
            if self.bad_chunk.is_some_and(|c| self.pos + 4 > c) {
                let e = YamlError {
                    kind: ErrorKind::Reader,
                    context_mark: None,
                    problem: "control characters are not allowed".into(),
                    problem_mark: Mark::default(),
                };
                self.error = Some(e.clone());
                return Err(e);
            }
            // go-yaml keeps two tokens of lookahead beyond a possible simple key.
            if self.head + 2 < self.tokens.len() {
                let Some(&i) = self.simple_keys_by_tok.get(&self.parsed) else {
                    break;
                };
                if !self.simple_key_is_valid(i)? {
                    break;
                }
            }
            self.fetch_next_token()?;
        }
        self.token_available = true;
        Ok(())
    }

    fn simple_key_is_valid(&mut self, i: usize) -> R<bool> {
        let k = self.simple_keys[i];
        if !k.possible {
            return Ok(false);
        }
        if self.goccy() && (self.flow_level > 0 || self.commented_key().is_some()) {
            return Ok(true);
        }
        if k.mark.line < self.mark.line || (!self.goccy() && k.mark.index + 1024 < self.mark.index)
        {
            if k.required {
                return self.err(Some(k.mark), "could not find expected ':'");
            }
            self.simple_keys[i].possible = false;
            return Ok(false);
        }
        Ok(true)
    }

    // An inline comment ends a scalar without adding a newline to its
    // spelling. A following colon still groups with that key.
    fn commented_key(&self) -> Option<usize> {
        if !self.goccy() || self.at(0) != b':' || !self.is_blankz(1) {
            return None;
        }
        let t = self.tokens.last()?;
        (matches!(t.tok, Tok::Scalar(..))
            && t.end.line < self.mark.line
            && self.src[t.end.byte..self.pos].trim_start().starts_with('#'))
        .then_some(t.start.column)
    }

    fn fetch_next_token(&mut self) -> R<()> {
        if !self.stream_start_produced {
            self.indent = -1;
            self.simple_keys.push(SimpleKey::default());
            self.simple_key_allowed = true;
            self.stream_start_produced = true;
            let m = self.mark;
            self.insert(
                None,
                Token {
                    tok: Tok::StreamStart,
                    start: m,
                    end: m,
                },
            );
            return Ok(());
        }
        let scan_mark = self.mark;
        self.scan_to_next_token()?;
        let column = self.commented_key().unwrap_or(self.mark.column);
        self.unroll_indent(column as isize, scan_mark);
        if self.is_z(0) {
            return self.fetch_stream_end();
        }
        let c = self.at(0);
        if self.mark.column == 0 && c == b'%' {
            return self.fetch_directive();
        }
        if self.mark.column == 0 && self.is_blankz(3) {
            let three = [self.at(0), self.at(1), self.at(2)];
            if three == *b"---" {
                return self.fetch_document_indicator(Tok::DocumentStart);
            }
            if three == *b"..." {
                return self.fetch_document_indicator(Tok::DocumentEnd);
            }
        }
        // Comments after `:` (or `,` in flow) belong to the token before it.
        let comment_mark = match self.tokens.last() {
            Some(t)
                if (self.flow_level == 0 && c == b':') || (self.flow_level > 0 && c == b',') =>
            {
                t.start
            }
            _ => self.mark,
        };
        self.fetch_token(c)?;
        // go-yaml's deferred line-comment scan.
        if self.tokens.last().is_some_and(|t| t.tok == Tok::BlockEntry) {
            return Ok(());
        }
        self.scan_line_comment(comment_mark);
        Ok(())
    }

    fn fetch_token(&mut self, c: u8) -> R<()> {
        let flow = self.flow_level > 0;
        match c {
            b',' | b'}' if !flow && self.goccy() => self.fetch_plain_scalar(),
            b'[' => self.fetch_flow_collection_start(Tok::FlowSequenceStart),
            b'{' => self.fetch_flow_collection_start(Tok::FlowMappingStart),
            b']' => self.fetch_flow_collection_end(Tok::FlowSequenceEnd),
            b'}' => self.fetch_flow_collection_end(Tok::FlowMappingEnd),
            b',' => {
                self.remove_simple_key()?;
                self.simple_key_allowed = true;
                self.simple(Tok::FlowEntry);
                Ok(())
            }
            b'-' if self.is_blankz(1) => self.fetch_block_entry(),
            b'?' if flow || self.is_blankz(1) => self.fetch_key(),
            b':' if flow
                && self.goccy()
                && !self.is_blankz(1)
                && (self.goccy_flow_maps == Some(0)
                    || self.tokens.last().is_some_and(|t| t.tok == Tok::Value)) =>
            {
                self.fetch_plain_scalar()
            }
            b':' if flow || self.is_blankz(1) => self.fetch_value(),
            b'*' => self.fetch_anchor(true),
            b'&' => self.fetch_anchor(false),
            b'!' => self.fetch_tag(),
            b'|' if !flow => self.fetch_block_scalar(true),
            b'>' if !flow => self.fetch_block_scalar(false),
            b'\'' => self.fetch_flow_scalar(true),
            b'"' => self.fetch_flow_scalar(false),
            _ => {
                let indicator = self.is_blankz(0)
                    || matches!(
                        c,
                        b'-' | b'?'
                            | b':'
                            | b','
                            | b'['
                            | b']'
                            | b'{'
                            | b'}'
                            | b'#'
                            | b'&'
                            | b'*'
                            | b'!'
                            | b'|'
                            | b'>'
                            | b'\''
                            | b'"'
                            | b'%'
                            | b'@'
                            | b'`'
                    );
                if !indicator
                    || (c == b'-' && !self.is_blank(1))
                    || (!flow && (c == b'?' || c == b':') && !self.is_blankz(1))
                {
                    return self.fetch_plain_scalar();
                }
                let m = self.mark;
                if self.goccy() && c == b'\t' {
                    return self.err(Some(m), "found character '\t' that cannot start any token");
                }
                self.err(Some(m), "found character that cannot start any token")
            }
        }
    }

    fn save_simple_key(&mut self) -> R<()> {
        let required =
            !self.goccy() && self.flow_level == 0 && self.indent == self.mark.column as isize;
        if self.simple_key_allowed {
            let k = SimpleKey {
                possible: true,
                required,
                token_number: self.parsed + (self.tokens.len() - self.head),
                mark: self.mark,
            };
            self.remove_simple_key()?;
            let last = self.simple_keys.len() - 1;
            self.simple_keys[last] = k;
            self.simple_keys_by_tok.insert(k.token_number, last);
        }
        Ok(())
    }

    fn remove_simple_key(&mut self) -> R<()> {
        let i = self.simple_keys.len() - 1;
        let k = self.simple_keys[i];
        if k.possible {
            if k.required {
                return self.err(Some(k.mark), "could not find expected ':'");
            }
            self.simple_keys[i].possible = false;
            self.simple_keys_by_tok.remove(&k.token_number);
        }
        Ok(())
    }

    fn increase_flow_level(&mut self) -> R<()> {
        self.simple_keys.push(SimpleKey {
            possible: false,
            required: false,
            token_number: self.parsed + (self.tokens.len() - self.head),
            mark: self.mark,
        });
        self.flow_level += 1;
        if self.flow_level > MAX_FLOW_LEVEL {
            let m = self.simple_keys[self.simple_keys.len() - 1].mark;
            return self.err(Some(m), &format!("exceeded max depth of {MAX_FLOW_LEVEL}"));
        }
        Ok(())
    }

    fn decrease_flow_level(&mut self) {
        if self.flow_level > 0 {
            self.flow_level -= 1;
            if let Some(k) = self.simple_keys.pop() {
                self.simple_keys_by_tok.remove(&k.token_number);
            }
        }
    }

    fn roll_indent(
        &mut self,
        column: usize,
        number: Option<usize>,
        tok: Tok<'a>,
        mark: Mark,
    ) -> R<()> {
        if self.flow_level > 0 {
            return Ok(());
        }
        let column = column as isize;
        if self.indent < column {
            self.indents.push(self.indent);
            self.indent = column;
            if self.indents.len() > MAX_INDENTS {
                let m = self.simple_keys[self.simple_keys.len() - 1].mark;
                return self.err(Some(m), &format!("exceeded max depth of {MAX_INDENTS}"));
            }
            let t = Token {
                tok,
                start: mark,
                end: mark,
            };
            self.insert(number.and_then(|n| n.checked_sub(self.parsed)), t);
        }
        Ok(())
    }

    fn unroll_indent(&mut self, column: isize, scan_mark: Mark) {
        if self.flow_level > 0 {
            return;
        }
        // go-yaml positions BLOCK-END tokens at the scan mark minus one, or before the foot
        // comments of the block; spans keep the current byte offset.
        let mut block_mark = scan_mark;
        block_mark.index = block_mark.index.wrapping_sub(1);
        while self.indent > column {
            let mut stop = block_mark.index;
            for c in self.comments.iter().rev() {
                if c.end_mark.index < stop {
                    break;
                }
                if c.start_mark.column as isize == self.indent + 1 {
                    block_mark = c.start_mark;
                }
                stop = c.scan_mark.index;
            }
            let m = Mark {
                byte: self.mark.byte,
                ..block_mark
            };
            self.insert(
                None,
                Token {
                    tok: Tok::BlockEnd,
                    start: m,
                    end: m,
                },
            );
            self.indent = self.indents.pop().unwrap_or(-1);
        }
    }

    fn fetch_stream_end(&mut self) -> R<()> {
        if self.mark.column != 0 {
            self.mark.column = 0;
            self.mark.line += 1;
        }
        self.unroll_indent(-1, self.mark);
        self.remove_simple_key()?;
        self.simple_key_allowed = false;
        let m = self.mark;
        self.insert(
            None,
            Token {
                tok: Tok::StreamEnd,
                start: m,
                end: m,
            },
        );
        Ok(())
    }

    fn fetch_directive(&mut self) -> R<()> {
        self.unroll_indent(-1, self.mark);
        self.remove_simple_key()?;
        self.simple_key_allowed = false;
        let t = self.scan_directive()?;
        self.insert(None, t);
        Ok(())
    }

    fn fetch_document_indicator(&mut self, tok: Tok<'a>) -> R<()> {
        self.unroll_indent(-1, self.mark);
        self.remove_simple_key()?;
        self.simple_key_allowed = false;
        let start = self.mark;
        self.skip();
        self.skip();
        self.skip();
        let end = self.mark;
        self.insert(None, Token { tok, start, end });
        Ok(())
    }

    fn fetch_flow_collection_start(&mut self, tok: Tok<'a>) -> R<()> {
        self.save_simple_key()?;
        self.increase_flow_level()?;
        if tok == Tok::FlowMappingStart
            && let Some(n) = &mut self.goccy_flow_maps
        {
            *n += 1;
        }
        self.simple_key_allowed = true;
        self.simple(tok);
        Ok(())
    }

    fn fetch_flow_collection_end(&mut self, tok: Tok<'a>) -> R<()> {
        self.remove_simple_key()?;
        self.decrease_flow_level();
        if tok == Tok::FlowMappingEnd
            && let Some(n) = &mut self.goccy_flow_maps
        {
            *n = n.saturating_sub(1);
        }
        self.simple_key_allowed = false;
        self.simple(tok);
        Ok(())
    }

    fn fetch_block_entry(&mut self) -> R<()> {
        if self.flow_level == 0 {
            if !self.simple_key_allowed {
                let m = self.mark;
                if self.goccy() && !self.tokens.last().is_some_and(|t| t.tok == Tok::Value) {
                    return self.err(Some(m), "value is not allowed in this context");
                }
                return self.err(
                    Some(m),
                    "block sequence entries are not allowed in this context",
                );
            }
            let m = self.mark;
            self.roll_indent(m.column, None, Tok::BlockSequenceStart, m)?;
        }
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        self.last_delimiter = Some(self.mark.column);
        self.simple(Tok::BlockEntry);
        Ok(())
    }

    fn fetch_key(&mut self) -> R<()> {
        if self.flow_level == 0 {
            if !self.simple_key_allowed {
                let m = self.mark;
                return self.err(Some(m), "mapping keys are not allowed in this context");
            }
            let m = self.mark;
            self.roll_indent(m.column, None, Tok::BlockMappingStart, m)?;
        }
        self.remove_simple_key()?;
        self.simple_key_allowed = self.flow_level == 0;
        self.simple(Tok::Key);
        Ok(())
    }

    fn check_block_value(&mut self) {
        let [before @ .., value] = self.tokens.as_slice() else {
            return;
        };
        if !matches!(value.tok, Tok::Scalar(..) | Tok::Alias(_)) {
            return;
        }
        let prior = before.last().map(|t| &t.tok);
        if matches!(
            prior,
            Some(Tok::Key | Tok::FlowSequenceEnd | Tok::FlowMappingEnd)
        ) {
            return;
        }
        if self.simple_key_allowed && value.start.line == self.mark.line {
            return;
        }
        let message = if matches!(prior, Some(Tok::Value)) {
            if matches!(value.tok, Tok::Alias(_)) {
                "value is not allowed in this context. map key-value is pre-defined"
            } else {
                "mapping value is not allowed in this context"
            }
        } else if matches!(prior, Some(Tok::BlockEnd)) {
            "non-map value is specified"
        } else {
            "unexpected key name"
        };
        self.mapping_error.get_or_insert((value.start, message));
    }

    fn fetch_value(&mut self) -> R<()> {
        if self.goccy()
            && self.tokens.last().is_some_and(|t| {
                matches!(
                    t.tok,
                    Tok::FlowEntry
                        | Tok::FlowMappingEnd
                        | Tok::FlowSequenceEnd
                        | Tok::FlowMappingStart
                        | Tok::FlowSequenceStart
                        | Tok::BlockEntry
                        | Tok::DocumentStart
                        | Tok::DocumentEnd
                        | Tok::Value
                )
            })
        {
            return self.err(None, "found an invalid key for this map");
        }
        let i = self.simple_keys.len() - 1;
        if self.simple_key_is_valid(i)? {
            let k = self.simple_keys[i];
            if self.goccy() && self.src[..k.mark.byte].ends_with('\t') {
                return self.err(None, "tab character cannot use as a map key directly");
            }
            self.last_delimiter = Some(k.mark.column);
            self.insert(
                k.token_number.checked_sub(self.parsed),
                Token {
                    tok: Tok::Key,
                    start: k.mark,
                    end: k.mark,
                },
            );
            self.roll_indent(
                k.mark.column,
                Some(k.token_number),
                Tok::BlockMappingStart,
                k.mark,
            )?;
            self.simple_keys[i].possible = false;
            self.simple_keys_by_tok.remove(&k.token_number);
            self.simple_key_allowed = false;
        } else {
            if self.flow_level == 0 {
                if self.goccy() {
                    self.check_block_value();
                } else if !self.simple_key_allowed {
                    let m = self.mark;
                    return self.err(Some(m), "mapping values are not allowed in this context");
                }
                let m = self.mark;
                self.roll_indent(m.column, None, Tok::BlockMappingStart, m)?;
            }
            self.simple_key_allowed = self.flow_level == 0;
        }
        self.simple(Tok::Value);
        Ok(())
    }

    fn fetch_anchor(&mut self, alias: bool) -> R<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        if self.goccy() && alias && self.at(1) == b'*' {
            return self.err(None, "unexpected scalar value type");
        }
        if self.goccy()
            && !alias
            && let Some(previous) = self.tokens.last()
            && matches!(previous.tok, Tok::Anchor(_))
        {
            let msg = if previous.start.line == self.mark.line {
                "unexpected scalar value type"
            } else {
                "anchors cannot be used consecutively"
            };
            return self.err(None, msg);
        }
        let t = self.scan_anchor(alias)?;
        self.insert(None, t);
        Ok(())
    }

    fn fetch_tag(&mut self) -> R<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let t = if self.goccy() {
            let start = self.mark;
            self.skip();
            while !self.is_z(0) {
                match self.at(0) {
                    b' ' | b'\n' | b'\r' => break,
                    b',' if self.flow_level > 0 => break,
                    c @ (b'{' | b'}') => {
                        return self.err(
                            Some(start),
                            &format!("found invalid tag character '{}'", char::from(c)),
                        );
                    }
                    _ => self.skip(),
                }
            }
            // goccy only emits a tag when it sees a terminator.
            if self.is_z(0) {
                return Ok(());
            }
            if self
                .tag_cursor
                .is_none_or(|cursor| cursor.line != start.line)
            {
                self.tag_cursor = Some(start);
            }
            if let Some(cursor) = &mut self.tag_cursor {
                cursor.column += 1;
            }
            let raw = &self.src[start.byte..self.pos];
            let (handle, suffix) = if raw == "!" || raw.starts_with("!<") {
                // Non-specific and verbatim tags bypass handle expansion.
                ("", raw)
            } else if let Some(i) = raw[1..].find('!') {
                raw.split_at(i + 2)
            } else {
                raw.split_at(1)
            };
            Token {
                tok: Tok::Tag(handle.to_owned(), suffix.to_owned()),
                start,
                end: self.mark,
            }
        } else {
            self.scan_tag()?
        };
        self.insert(None, t);
        Ok(())
    }

    fn fetch_block_scalar(&mut self, literal: bool) -> R<()> {
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        let t = self.scan_block_scalar(literal)?;
        self.insert(None, t);
        Ok(())
    }

    fn fetch_flow_scalar(&mut self, single: bool) -> R<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let t = self.scan_flow_scalar(single)?;
        self.insert(None, t);
        Ok(())
    }

    fn fetch_plain_scalar(&mut self) -> R<()> {
        self.save_simple_key()?;
        let t = self.scan_plain_scalar()?;
        self.insert(None, t);
        Ok(())
    }

    fn scan_to_next_token(&mut self) -> R<()> {
        let scan_mark = self.mark;
        loop {
            if self.mark.column == 0
                && self.at(0) == 0xef
                && self.at(1) == 0xbb
                && self.at(2) == 0xbf
            {
                self.skip();
            }
            while self.at(0) == b' '
                || ((self.flow_level > 0
                    || !self.simple_key_allowed
                    || (self.goccy()
                        && self.tokens.last().is_some_and(|t| {
                            t.tok == Tok::BlockEntry && t.end.line == self.mark.line
                        })))
                    && self.at(0) == b'\t')
            {
                self.skip();
            }
            self.seq_entry_comment_to_head();
            if self.at(0) == b'#' {
                self.scan_comments(scan_mark);
            }
            if self.is_break(0) {
                self.skip_line();
                if self.flow_level == 0 {
                    self.simple_key_allowed = true;
                }
            } else {
                return Ok(());
            }
        }
    }

    fn scan_directive(&mut self) -> R<Token<'a>> {
        let start = self.mark;
        self.skip();
        let name = self.scan_directive_name(start)?;
        let tok = if name == "YAML" {
            let (major, minor) = self.scan_version_directive_value(start)?;
            Tok::VersionDirective(major, minor)
        } else if name == "TAG" {
            let (h, p) = self.scan_tag_directive_value(start)?;
            Tok::TagDirective(h, p)
        } else {
            if !self.goccy() {
                return self.err(Some(start), "found unknown directive name");
            }
            while !self.is_breakz(0) {
                self.skip();
            }
            Tok::ReservedDirective
        };
        let end = self.mark;
        while self.is_blank(0) {
            self.skip();
        }
        if self.at(0) == b'#' {
            while !self.is_breakz(0) {
                self.skip();
            }
        }
        if !self.is_breakz(0) {
            return self.err(Some(start), "did not find expected comment or line break");
        }
        if self.is_break(0) {
            self.skip_line();
        }
        Ok(Token { tok, start, end })
    }

    fn scan_directive_name(&mut self, start: Mark) -> R<String> {
        let mut s = String::new();
        while is_alpha(self.at(0)) {
            self.read(&mut s);
        }
        if s.is_empty() {
            return self.err(Some(start), "could not find expected directive name");
        }
        if !self.is_blankz(0) {
            return self.err(Some(start), "found unexpected non-alphabetical character");
        }
        Ok(s)
    }

    fn scan_version_directive_value(&mut self, start: Mark) -> R<(u8, u8)> {
        while self.is_blank(0) {
            self.skip();
        }
        let major = self.scan_version_directive_number(start)?;
        if self.at(0) != b'.' {
            return self.err(Some(start), "did not find expected digit or '.' character");
        }
        self.skip();
        let minor = self.scan_version_directive_number(start)?;
        Ok((major, minor))
    }

    fn scan_version_directive_number(&mut self, start: Mark) -> R<u8> {
        let mut value = 0u8;
        let mut len = 0;
        while self.at(0).is_ascii_digit() {
            len += 1;
            if len > 2 {
                return self.err(Some(start), "found extremely long version number");
            }
            value = value * 10 + (self.at(0) - b'0');
            self.skip();
        }
        if len == 0 {
            return self.err(Some(start), "did not find expected version number");
        }
        Ok(value)
    }

    fn scan_tag_directive_value(&mut self, start: Mark) -> R<(String, String)> {
        while self.is_blank(0) {
            self.skip();
        }
        let handle = if self.goccy() {
            let from = self.pos;
            while !self.is_blankz(0) {
                self.skip();
            }
            let handle = &self.src[from..self.pos];
            if !(handle == "!"
                || (handle.starts_with('!')
                    && handle.ends_with('!')
                    && handle[1..handle.len() - 1].bytes().all(is_alpha)))
            {
                return self.err(
                    Some(start),
                    &format!("invalid tag directive handle {handle:?}"),
                );
            }
            handle.to_owned()
        } else {
            self.scan_tag_handle(true, start)?
        };
        if !self.is_blank(0) {
            return self.err(Some(start), "did not find expected whitespace");
        }
        while self.is_blank(0) {
            self.skip();
        }
        let prefix = self.scan_tag_uri(true, "", start)?;
        if !self.is_blankz(0) {
            return self.err(
                Some(start),
                "did not find expected whitespace or line break",
            );
        }
        Ok((handle, prefix))
    }

    fn scan_anchor(&mut self, alias: bool) -> R<Token<'a>> {
        let start = self.mark;
        self.skip();
        if self.goccy() {
            while self.is_blank(0) {
                self.skip();
            }
        }
        let from = self.pos;
        if self.goccy() {
            // goccy reads the name as a scalar. Flow punctuation only
            // terminates names inside a flow collection.
            while !self.is_blankz(0) {
                if (self.flow_level > 0 && matches!(self.at(0), b',' | b']' | b'}'))
                    || (alias && self.at(0) == b':' && self.is_blank(1) && self.pos > from)
                {
                    break;
                }
                self.skip();
            }
            if self.pos == from || self.src[from..self.pos].starts_with('#') {
                let message = if alias {
                    "undefined alias name"
                } else {
                    "undefined anchor name"
                };
                return self.err(Some(start), message);
            }
        } else {
            while is_alpha(self.at(0)) {
                self.skip();
            }
            let c = self.at(0);
            if from == self.pos
                || !(self.is_blankz(0)
                    || matches!(c, b'?' | b':' | b',' | b']' | b'}' | b'%' | b'@' | b'`'))
            {
                return self.err(
                    Some(start),
                    "did not find expected alphabetic or numeric character",
                );
            }
        }
        let end = self.mark;
        let name = Cow::Borrowed(&self.src[from..self.pos]);
        let tok = if alias {
            Tok::Alias(name)
        } else {
            Tok::Anchor(name)
        };
        Ok(Token { tok, start, end })
    }

    fn scan_tag(&mut self) -> R<Token<'a>> {
        let start = self.mark;
        let (handle, suffix);
        if self.at(1) == b'<' {
            self.skip();
            self.skip();
            suffix = self.scan_tag_uri(false, "", start)?;
            if self.at(0) != b'>' {
                return self.err(Some(start), "did not find the expected '>'");
            }
            self.skip();
            handle = String::new();
        } else {
            let h = self.scan_tag_handle(false, start)?;
            if h.len() > 1 && h.starts_with('!') && h.ends_with('!') {
                handle = h;
                suffix = self.scan_tag_uri(false, "", start)?;
            } else {
                let s = self.scan_tag_uri(false, &h, start)?;
                if s.is_empty() {
                    handle = String::new();
                    suffix = "!".into();
                } else {
                    handle = "!".into();
                    suffix = s;
                }
            }
        }
        if !self.is_blankz(0) {
            return self.err(
                Some(start),
                "did not find expected whitespace or line break",
            );
        }
        let end = self.mark;
        Ok(Token {
            tok: Tok::Tag(handle, suffix),
            start,
            end,
        })
    }

    fn scan_tag_handle(&mut self, directive: bool, start: Mark) -> R<String> {
        if self.at(0) != b'!' {
            return self.err(Some(start), "did not find expected '!'");
        }
        let mut s = String::new();
        self.read(&mut s);
        while is_alpha(self.at(0)) {
            self.read(&mut s);
        }
        if self.at(0) == b'!' {
            self.read(&mut s);
        } else if directive && s != "!" {
            return self.err(Some(start), "did not find expected '!'");
        }
        Ok(s)
    }

    fn scan_tag_uri(&mut self, directive: bool, head: &str, start: Mark) -> R<String> {
        let mut s = String::new();
        let mut has_tag = !head.is_empty();
        if head.len() > 1 {
            s.push_str(&head[1..]);
        }
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            let c = self.at(0);
            if !(is_alpha(c) || b";/?:@&=+$,.!~*'()[]%".contains(&c)) {
                break;
            }
            if c == b'%' {
                self.scan_uri_escapes(directive, start, &mut bytes)?;
                s.push_str(&String::from_utf8_lossy(&bytes));
                bytes.clear();
            } else {
                self.read(&mut s);
            }
            has_tag = true;
        }
        if !has_tag {
            return self.err(Some(start), "did not find expected tag URI");
        }
        Ok(s)
    }

    fn scan_uri_escapes(&mut self, _directive: bool, start: Mark, s: &mut Vec<u8>) -> R<()> {
        let mut w = 1024;
        while w > 0 {
            let (a, b) = (self.at(1), self.at(2));
            if !(self.at(0) == b'%' && a.is_ascii_hexdigit() && b.is_ascii_hexdigit()) {
                return self.err(Some(start), "did not find URI escaped octet");
            }
            let hex = |c: u8| u8::try_from(char::from(c).to_digit(16).unwrap_or(0)).unwrap_or(0);
            let octet = (hex(a) << 4) + hex(b);
            if w == 1024 {
                w = width(octet);
                if w == 0 {
                    return self.err(Some(start), "found an incorrect leading UTF-8 octet");
                }
            } else if octet & 0xc0 != 0x80 {
                return self.err(Some(start), "found an incorrect trailing UTF-8 octet");
            }
            s.push(octet);
            self.skip();
            self.skip();
            self.skip();
            w -= 1;
        }
        Ok(())
    }

    fn preview_block_header(&mut self, start: Mark) -> R<(i8, usize)> {
        let rest = &self.src[self.pos..];
        // The preview lexer ends the option before the line terminator
        // or, on an unterminated header, before the final rune.
        let line = rest.find(['\r', '\n']);
        let end = line.unwrap_or_else(|| rest.char_indices().next_back().map_or(0, |(i, _)| i));
        let header = &rest[..end];
        let comment = header.find('#').filter(|&i| i > 0).unwrap_or(end);
        let option = header[..comment].trim_end_matches([' ', '\t']);
        let mut digits = option;
        for sign in ['-', '+'] {
            digits = digits.strip_prefix(sign).unwrap_or(digits);
        }
        for sign in ['-', '+'] {
            digits = digits.strip_suffix(sign).unwrap_or(digits);
        }
        let increment = if digits.is_empty() {
            0
        } else if let Ok(n) = digits.parse::<i64>()
            && digits != "0"
            && n <= 9
        {
            usize::try_from(n).unwrap_or_default()
        } else {
            return self.err(
                Some(start),
                &format!("invalid header option: {}", super::go_quote(option)),
            );
        };
        let chomping = if option.starts_with('-') || option.ends_with('-') {
            -1
        } else {
            i8::from(option.starts_with('+') || option.ends_with('+'))
        };
        let length = if line.is_none() && comment == end {
            rest.len()
        } else {
            comment
        };
        let stop = self.pos + length;
        while self.pos < stop {
            self.skip();
        }
        Ok((chomping, increment))
    }

    fn legacy_block_header(&mut self, start: Mark) -> R<(i8, usize)> {
        let mut chomping = 0i8;
        let mut increment = 0usize;
        let ctx = Some(start);
        if matches!(self.at(0), b'+' | b'-') {
            chomping = if self.at(0) == b'+' { 1 } else { -1 };
            self.skip();
            if self.at(0).is_ascii_digit() {
                if self.at(0) == b'0' {
                    return self.err(ctx, "found an indentation indicator equal to 0");
                }
                increment = usize::from(self.at(0) - b'0');
                self.skip();
            }
        } else if self.at(0).is_ascii_digit() {
            if self.at(0) == b'0' {
                return self.err(ctx, "found an indentation indicator equal to 0");
            }
            increment = usize::from(self.at(0) - b'0');
            self.skip();
            if matches!(self.at(0), b'+' | b'-') {
                chomping = if self.at(0) == b'+' { 1 } else { -1 };
                self.skip();
            }
        }
        Ok((chomping, increment))
    }

    fn scan_block_scalar(&mut self, literal: bool) -> R<Token<'a>> {
        let start = self.mark;
        self.skip();
        let (chomping, increment) = if self.goccy() {
            self.preview_block_header(start)?
        } else {
            self.legacy_block_header(start)?
        };
        while self.is_blank(0) {
            self.skip();
        }
        if self.at(0) == b'#' {
            self.scan_line_comment(start);
            while !self.is_breakz(0) {
                self.skip();
            }
        }
        if !self.is_breakz(0) {
            return self.err(Some(start), "did not find expected comment or line break");
        }
        let header_break = self.is_break(0);
        if header_break {
            self.skip_line();
        }
        let mut indent: usize = 0;
        if increment > 0 {
            indent = if self.indent >= 0 {
                self.indent as usize + increment
            } else {
                increment
            };
        }
        let (s, end) = self.block_content(start, literal, indent, chomping, header_break)?;
        let style = if literal {
            ScalarStyle::Literal
        } else {
            ScalarStyle::Folded
        };
        Ok(Token {
            tok: Tok::Scalar(Cow::Owned(s), style),
            start,
            end,
        })
    }

    fn block_content(
        &mut self,
        start: Mark,
        literal: bool,
        mut indent: usize,
        chomping: i8,
        header_break: bool,
    ) -> R<(String, Mark)> {
        let mut s = String::new();
        let mut end = self.mark;
        let mut leading_break = String::new();
        let mut trailing_breaks = String::new();
        self.block_scalar_breaks(&mut indent, &mut trailing_breaks, start, &mut end)?;
        let mut leading_blank = false;
        while self.mark.column == indent && !self.is_z(0) {
            let trailing_blank = self.is_blank(0);
            // goccy consumes the last rune at EOF before its folding step.
            let final_rune = self.goccy() && self.pos + width(self.at(0)) == self.src.len();
            if !literal
                && !final_rune
                && !leading_blank
                && !trailing_blank
                && leading_break.starts_with('\n')
            {
                if trailing_breaks.is_empty() {
                    s.push(' ');
                }
            } else {
                s.push_str(&leading_break);
            }
            leading_break.clear();
            s.push_str(&trailing_breaks);
            trailing_breaks.clear();
            leading_blank = self.is_blank(0);
            let from = self.pos;
            while !self.is_breakz(0) {
                self.skip();
            }
            s.push_str(&self.src[from..self.pos]);
            self.read_line(&mut leading_break);
            self.block_scalar_breaks(&mut indent, &mut trailing_breaks, start, &mut end)?;
        }
        if self.goccy()
            && chomping == 1
            && s.is_empty()
            && self.mark.column == 0
            && !self.is_z(0)
            && self.src[start.byte..self.pos]
                .lines()
                .skip(1)
                .all(str::is_empty)
        {
            return self.err(None, "could not find multi-line content");
        }
        if chomping != -1 {
            s.push_str(&leading_break);
        }
        if chomping == 1 {
            s.push_str(&trailing_breaks);
        }
        if self.goccy() {
            if chomping == -1 || self.is_z(0) {
                s.truncate(s.trim_end_matches(' ').len());
            }
            if header_break && chomping == 1 && s.is_empty() && self.is_z(0) {
                s.push('\n');
            }
        }
        Ok((s, end))
    }

    fn block_scalar_breaks(
        &mut self,
        indent: &mut usize,
        breaks: &mut String,
        start: Mark,
        end: &mut Mark,
    ) -> R<()> {
        *end = self.mark;
        let mut max_indent = 0;
        loop {
            while (*indent == 0 || self.mark.column < *indent) && self.at(0) == b' ' {
                self.skip();
            }
            max_indent = max_indent.max(self.mark.column);
            if (*indent == 0 || self.mark.column < *indent) && self.at(0) == b'\t' {
                return self.err(
                    Some(start),
                    "found a tab character where an indentation space is expected",
                );
            }
            if !self.is_break(0) {
                break;
            }
            self.read_line(breaks);
            *end = self.mark;
        }
        if *indent == 0 {
            *indent = max_indent;
            let min = usize::try_from(self.indent + 1).unwrap_or(0);
            if *indent < min {
                *indent = min;
            }
            if *indent < 1 {
                *indent = 1;
            }
        }
        Ok(())
    }

    fn at_document_indicator(&self) -> bool {
        self.mark.column == 0
            && ((self.at(0) == b'-' && self.at(1) == b'-' && self.at(2) == b'-')
                || (self.at(0) == b'.' && self.at(1) == b'.' && self.at(2) == b'.'))
            && self.is_blankz(3)
    }

    // goccy's hexToInt subtracts '0' for every rune outside A-F and a-f.
    // It does not reject non-hex digits in a fixed-width escape.
    fn preview_hex(&mut self, length: usize) -> i64 {
        let mut code = 0;
        for c in self.src[self.pos..].chars().take(length) {
            let digit = c
                .to_digit(16)
                .map_or(i64::from(u32::from(c)) - i64::from(b'0'), i64::from);
            code = (code << 4) + digit;
            self.skip();
        }
        code
    }

    fn preview_codepoint(&mut self, length: usize) -> R<char> {
        if self.src[self.pos..].chars().take(length).count() < length {
            return match length {
                2 => Ok('x'),
                4 => self.err(None, "not enough length for escaped UTF-16 character"),
                _ => self.err(None, "not enough length for escaped UTF-32 character"),
            };
        }
        let mut code = self.preview_hex(length);
        if length == 4 && (0xd800..=0xdbff).contains(&code) {
            if self.src[self.pos..].chars().take(6).count() < 6 {
                return self.err(None, "not enough length for escaped UTF-16 surrogate pair");
            }
            if !self.src[self.pos..].starts_with(r"\u") {
                return self.err(
                    None,
                    "found unexpected character after high surrogate for UTF-16 surrogate pair",
                );
            }
            self.skip();
            self.skip();
            let low = self.preview_hex(4);
            if !(0xdc00..=0xdfff).contains(&low) {
                return self.err(None, "found unexpected low surrogate after high surrogate");
            }
            code = 0x10000 + (code - 0xd800) * 0x400 + (low - 0xdc00);
        }
        // Go converts the accumulated integer to a 32-bit rune before
        // replacing invalid Unicode scalar values.
        Ok(u32::try_from(code.rem_euclid(1 << 32))
            .ok()
            .and_then(char::from_u32)
            .unwrap_or(char::REPLACEMENT_CHARACTER))
    }

    fn flow_escape(&mut self, start: Mark, s: &mut String) -> R<()> {
        let mut code_length = 0;
        match self.at(1) {
            b'0' => s.push('\0'),
            b'a' => s.push('\x07'),
            b'b' => s.push('\x08'),
            b't' | b'\t' => s.push('\t'),
            b'n' => s.push('\n'),
            b'v' => s.push('\x0b'),
            b'f' => s.push('\x0c'),
            b'r' => s.push('\r'),
            b'e' => s.push('\x1b'),
            b' ' => s.push(' '),
            b'"' => s.push('"'),
            b'\'' if !self.goccy() => s.push('\''),
            b'/' if self.goccy() => s.push('/'),
            b'\\' => s.push('\\'),
            b'N' => s.push('\u{85}'),
            b'_' => s.push('\u{a0}'),
            b'L' => s.push('\u{2028}'),
            b'P' => s.push('\u{2029}'),
            b'x' => code_length = 2,
            b'u' => code_length = 4,
            b'U' => code_length = 8,
            _ if self.goccy() => {
                let Some(ch) = self.src[self.pos + 1..].chars().next() else {
                    self.skip();
                    return Ok(());
                };
                let name = crate::json::scanner::quote_rune(ch);
                return self.err(None, &format!("found unknown escape character {name}"));
            }
            _ => {
                return self.err(Some(start), "found unknown escape character");
            }
        }
        self.skip();
        self.skip();
        if code_length > 0 && self.goccy() {
            s.push(self.preview_codepoint(code_length)?);
        } else if code_length > 0 {
            let mut value: u32 = 0;
            for k in 0..code_length {
                let d = char::from(self.at(k)).to_digit(16);
                let Some(d) = d else {
                    return self.err(Some(start), "did not find expected hexdecimal number");
                };
                value = (value << 4) + d;
            }
            let Some(ch) = char::from_u32(value) else {
                return self.err(Some(start), "found invalid Unicode character escape code");
            };
            s.push(ch);
            for _ in 0..code_length {
                self.skip();
            }
        }
        Ok(())
    }

    fn preview_quoted_space(
        &mut self,
        s: &mut String,
        single: bool,
        mut continuation: bool,
    ) -> R<()> {
        let whitespace_start = s.len();
        while self.is_blank(0) || matches!(self.at(0), b'\r' | b'\n') {
            if self.is_blank(0) {
                if continuation {
                    if self.at(0) == b'\t'
                        && self
                            .last_delimiter
                            .is_some_and(|col| col >= self.mark.column)
                    {
                        let kind = if single { "single" } else { "double" };
                        return self.err(
                            None,
                            &format!(
                                "tab character cannot be used for indentation in {kind}-quoted text"
                            ),
                        );
                    }
                    self.skip();
                } else {
                    self.read(s);
                }
                continue;
            }
            // Each physical break folds to a space, or a newline for a
            // blank continuation. CR and LF count separately inside quotes.
            // In double quotes only literal tabs before a break disappear.
            // A tab produced by an escape is part of the preceding text.
            if !single && !continuation {
                s.truncate(whitespace_start);
            }
            s.truncate(s.trim_end_matches(' ').len());
            s.push(if continuation { '\n' } else { ' ' });
            continuation = true;
            if self.is_crlf() {
                self.skip();
                self.mark.column = 0;
                self.mark.line += 1;
                self.newlines += 1;
            } else {
                self.skip_line();
            }
            if self.at_document_indicator() && self.at(3).is_ascii() {
                return self.err(None, "found unexpected document separator");
            }
        }
        Ok(())
    }

    fn scan_flow_scalar(&mut self, single: bool) -> R<Token<'a>> {
        let quote = if single { b'\'' } else { b'"' };
        let start = self.mark;
        self.skip();
        let body = self.pos;
        let mut s = String::new();
        let mut plain_run = true; // `s` equals src[body..pos] so far
        let mut leading_break = String::new();
        let mut trailing_breaks = String::new();
        let mut whitespaces = String::new();
        loop {
            if !self.goccy() && self.at_document_indicator() {
                return self.err(Some(start), "found unexpected document indicator");
            }
            if self.is_z(0) {
                let msg = match (self.goccy(), single) {
                    (false, _) => "found unexpected end of stream",
                    (true, true) => "could not find end character of single-quoted text",
                    (true, false) => "could not find end character of double-quoted text",
                };
                return self.err(Some(start), msg);
            }
            let mut leading_blanks = false;
            while !self.is_blankz(0) || (self.goccy() && self.at(0) >= 0x80) {
                let c = self.at(0);
                if single && c == b'\'' && self.at(1) == b'\'' {
                    self.materialize(&mut s, &mut plain_run, body);
                    s.push('\'');
                    self.skip();
                    self.skip();
                } else if c == quote {
                    break;
                } else if !single
                    && c == b'\\'
                    && self.is_break(1)
                    && (!self.goccy() || self.at(1).is_ascii())
                {
                    self.materialize(&mut s, &mut plain_run, body);
                    self.skip();
                    self.skip_line();
                    leading_blanks = true;
                    break;
                } else if !single && c == b'\\' {
                    self.materialize(&mut s, &mut plain_run, body);
                    self.flow_escape(start, &mut s)?;
                } else if plain_run {
                    self.skip();
                } else {
                    self.read(&mut s);
                }
            }
            if self.at(0) == quote {
                break;
            }
            self.materialize(&mut s, &mut plain_run, body);
            if self.goccy() {
                self.preview_quoted_space(&mut s, single, leading_blanks)?;
                continue;
            }
            while self.is_blank(0) || self.is_break(0) {
                if self.is_blank(0) {
                    if leading_blanks {
                        self.skip();
                    } else {
                        self.read(&mut whitespaces);
                    }
                } else if leading_blanks {
                    self.read_line(&mut trailing_breaks);
                } else {
                    whitespaces.clear();
                    self.read_line(&mut leading_break);
                    leading_blanks = true;
                }
            }
            if leading_blanks {
                fold(&mut s, &leading_break, &trailing_breaks);
                trailing_breaks.clear();
                leading_break.clear();
            } else {
                s.push_str(&whitespaces);
                whitespaces.clear();
            }
        }
        let value = if plain_run {
            Cow::Borrowed(&self.src[body..self.pos])
        } else {
            Cow::Owned(s)
        };
        self.skip();
        let end = self.mark;
        let style = if single {
            ScalarStyle::SingleQuoted
        } else {
            ScalarStyle::DoubleQuoted
        };
        Ok(Token {
            tok: Tok::Scalar(value, style),
            start,
            end,
        })
    }

    /// Switches from borrowing `src[body..pos]` to building `s`.
    fn materialize(&self, s: &mut String, plain_run: &mut bool, body: usize) {
        if *plain_run {
            s.push_str(&self.src[body..self.pos]);
            *plain_run = false;
        }
    }

    fn plain_delimiter(&self, key: bool) -> bool {
        let flow = self.flow_level > 0;
        match self.at(0) {
            b',' | b'[' | b']' | b'{' | b'}' => flow,
            b'?' => flow && !self.goccy(),
            // In a compact flow map, the first colon separates key and
            // value. Later colons and URL schemes remain part of the text.
            b':' if self.goccy_flow_maps.is_some_and(|n| n > 0) => key && self.at(1) != b'/',
            b':' => self.is_blankz(1),
            _ => false,
        }
    }

    fn scan_plain_scalar(&mut self) -> R<Token<'a>> {
        let mut s = String::new();
        // While the scalar is a single run of the source, it is borrowed: `run`.
        let mut run: Option<(usize, usize)> = None;
        let mut leading_break = String::new();
        let mut trailing_breaks = String::new();
        let mut whitespaces = String::new();
        let mut leading_blanks = false;
        let indent = self.indent + 1;
        let start = self.mark;
        let mut end = self.mark;
        let key = self.simple_key_allowed;
        self.simple_key_allowed = false;
        loop {
            if self.at_document_indicator() || self.at(0) == b'#' {
                break;
            }
            while !self.is_blankz(0) {
                if self.plain_delimiter(key) {
                    break;
                }
                if leading_blanks || !whitespaces.is_empty() {
                    if let Some((a, b)) = run.take() {
                        s.push_str(&self.src[a..b]);
                    }
                    if leading_blanks {
                        fold(&mut s, &leading_break, &trailing_breaks);
                        trailing_breaks.clear();
                        leading_break.clear();
                        leading_blanks = false;
                    } else {
                        s.push_str(&whitespaces);
                        whitespaces.clear();
                    }
                    run = Some((self.pos, self.pos));
                } else if run.is_none() && s.is_empty() {
                    run = Some((self.pos, self.pos));
                }
                self.skip();
                if let Some((_, b)) = run.as_mut() {
                    *b = self.pos;
                }
                end = self.mark;
            }
            if !(self.is_blank(0) || self.is_break(0)) {
                break;
            }
            while self.is_blank(0) || self.is_break(0) {
                if self.is_blank(0) {
                    if leading_blanks && (self.mark.column as isize) < indent && self.at(0) == b'\t'
                    {
                        return self.err(
                            Some(start),
                            "found a tab character that violates indentation",
                        );
                    }
                    if self.goccy() && self.at(0) == b'\t' {
                        if let Some((a, b)) = run.take() {
                            s.push_str(&self.src[a..b]);
                        }
                        self.skip();
                        run = Some((self.pos, self.pos));
                    } else if leading_blanks {
                        self.skip();
                    } else {
                        self.read(&mut whitespaces);
                    }
                } else if leading_blanks {
                    self.read_line(&mut trailing_breaks);
                } else {
                    whitespaces.clear();
                    self.read_line(&mut leading_break);
                    leading_blanks = true;
                }
            }
            if (self.flow_level == 0 && (self.mark.column as isize) < indent)
                || (leading_blanks
                    && self.goccy()
                    && self.flow_level > 0
                    && self
                        .last_delimiter
                        .is_some_and(|col| self.mark.column <= col))
            {
                break;
            }
        }
        let value = match run {
            Some((a, b)) if s.is_empty() => Cow::Borrowed(&self.src[a..b]),
            Some((a, b)) => {
                s.push_str(&self.src[a..b]);
                Cow::Owned(s)
            }
            None => Cow::Owned(s),
        };
        if leading_blanks {
            self.simple_key_allowed = true;
        }
        Ok(Token {
            tok: Tok::Scalar(value, ScalarStyle::Plain),
            start,
            end,
        })
    }
}

/// Line folding shared by quoted and plain scalars.
fn fold(s: &mut String, leading_break: &str, trailing_breaks: &str) {
    if leading_break.starts_with('\n') {
        if trailing_breaks.is_empty() {
            s.push(' ');
        } else {
            s.push_str(trailing_breaks);
        }
    } else {
        s.push_str(leading_break);
        s.push_str(trailing_breaks);
    }
}
