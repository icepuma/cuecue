//! Zero-copy CUE scanner, a port of `cuelang.org/go/cue/scanner` (v0.18.0).
//!
//! [`Scanner::scan`] returns one [`Token`] at a time; a token is a kind plus a byte span, its text
//! is `span.text(src)`. Commas are inserted automatically after a line's final token when that
//! token could end a declaration (identifier, literal, keyword, `)`, `]`, `}`, `?`, `...`, ...);
//! an inserted comma has an empty span.
//!
//! String interpolations are driven by the caller, as in Go: a string containing `\(` yields an
//! [`TokenKind::Interpolation`] token whose text ends in `(`, and the scanner then returns the
//! tokens of the embedded expression, starting with `(`. When the caller has consumed the `)`
//! closing the expression it calls [`Scanner::resume_interpolation`], which returns the next
//! string segment (starting at that `)`). [`tokenize`] does this bookkeeping for you.

mod attribute;
mod number;
mod string;
mod token;

use string::QuoteInfo;
pub use token::{Token, TokenKind};

use crate::{Diagnostic, FileId, Span};

const BOM: char = '\u{FEFF}';

// Go's %#U includes the quoted rune only when it is printable.
fn illegal_character(c: char) -> String {
    let code = u32::from(c);
    if crate::literal::is_print(c) {
        format!("illegal character U+{code:04X} '{c}'")
    } else {
        format!("illegal character U+{code:04X}")
    }
}

/// The CUE scanner. Cloning is cheap enough for the parser's rare lookaheads.
#[derive(Clone, Debug)]
pub struct Scanner<'a> {
    src: &'a str,
    file: FileId,
    /// Byte positions of U+FFFD runes inserted while decoding malformed input.
    invalid_utf8: &'a [usize],
    ch: Option<char>,
    offset: usize,
    rd_offset: usize,
    insert_eol: bool,
    functions: bool,
    quote_stack: Vec<QuoteInfo>,
    suppress_errors: bool,
    errors: Vec<Diagnostic>,
}

use crate::literal::{is_digit, is_letter};

fn is_ident_char(c: Option<char>) -> bool {
    matches!(c, Some(c) if is_letter(c) || is_digit(c) || c == '_' || c == '$')
}

fn digit_val(c: Option<char>) -> u32 {
    match c {
        Some(c @ '0'..='9') => c as u32 - '0' as u32,
        Some('_') => 0,
        Some(c @ 'a'..='f') => c as u32 - 'a' as u32 + 10,
        Some(c @ 'A'..='F') => c as u32 - 'A' as u32 + 10,
        _ => 16,
    }
}

#[allow(clippy::cast_possible_truncation)]
fn sp(a: usize, b: usize) -> Span {
    Span::new(a as u32, b as u32)
}

impl<'a> Scanner<'a> {
    /// Creates a scanner. `src` must be shorter than 4 GiB.
    pub fn new(src: &'a str, file: FileId) -> Self {
        Self::with_invalid_utf8(src, file, &[])
    }

    pub(crate) fn with_invalid_utf8(src: &'a str, file: FileId, invalid_utf8: &'a [usize]) -> Self {
        let mut s = Self {
            src,
            file,
            invalid_utf8,
            ch: Some(' '),
            offset: 0,
            rd_offset: 0,
            insert_eol: false,
            functions: false,
            quote_stack: Vec::new(),
            suppress_errors: false,
            errors: Vec::new(),
        };
        s.next();
        if s.ch == Some(BOM) {
            s.next();
        }
        s
    }

    /// Enables the `->` token (the `functions` experiment).
    pub fn set_functions(&mut self, on: bool) {
        self.functions = on;
    }

    pub(crate) fn suppress_errors(&mut self) {
        self.suppress_errors = true;
    }

    /// Takes the diagnostics reported so far.
    pub fn take_errors(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.errors)
    }

    pub(crate) fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    /// Byte offset of the current character.
    pub fn offset(&self) -> usize {
        self.offset
    }

    fn errf(&mut self, offs: usize, msg: impl Into<String>) {
        if !self.suppress_errors {
            self.errors.push(Diagnostic {
                file: self.file,
                span: sp(offs, offs),
                message: msg.into(),
            });
        }
    }

    #[inline]
    fn next(&mut self) {
        let bytes = self.src.as_bytes();
        if self.rd_offset < bytes.len() {
            self.offset = self.rd_offset;
            let b = bytes[self.rd_offset];
            if b < 0x80 {
                if b == 0 {
                    self.errf(self.offset, "illegal character NUL");
                }
                self.rd_offset += 1;
                self.ch = Some(b as char);
            } else {
                let c = self.src[self.rd_offset..].chars().next().unwrap_or(' ');
                if c == char::REPLACEMENT_CHARACTER
                    && self.invalid_utf8.binary_search(&self.offset).is_ok()
                {
                    self.errf(self.offset, "illegal UTF-8 encoding");
                } else if c == BOM && self.offset > 0 {
                    self.errf(self.offset, "illegal byte order mark");
                }
                self.rd_offset += c.len_utf8();
                self.ch = Some(c);
            }
        } else {
            self.offset = bytes.len();
            self.ch = None;
        }
    }

    fn is(&self, c: char) -> bool {
        self.ch == Some(c)
    }

    fn peek_byte(&self) -> Option<u8> {
        self.src.as_bytes().get(self.rd_offset).copied()
    }

    fn scan_comment(&mut self) {
        // initial '/' already consumed; s.ch == '/'
        self.next();
        while !matches!(self.ch, Some('\n') | None) {
            self.next();
        }
    }

    fn scan_field_identifier(&mut self) {
        if self.is('#') {
            self.next();
            if matches!(self.ch, Some(c) if is_digit(c)) {
                return;
            }
        }
        while is_ident_char(self.ch) {
            self.next();
        }
    }

    fn scan_identifier(&mut self) {
        while is_ident_char(self.ch) {
            self.next();
        }
    }

    fn skip_whitespace(&mut self) {
        loop {
            match self.ch {
                Some(' ' | '\t' | '\r') => {}
                Some('\n') => {
                    if self.insert_eol {
                        return;
                    }
                }
                _ => return,
            }
            self.next();
        }
    }

    /// Resumes a string interpolation after the `)` closing an interpolated expression; see the
    /// module docs. Returns the segment, which starts at that `)`: an
    /// [`TokenKind::Interpolation`] (ending in `(`) if another interpolated expression follows,
    /// else a [`TokenKind::String`].
    pub fn resume_interpolation(&mut self) -> Token {
        let Some(quote) = self.quote_stack.pop() else {
            // Not in an interpolation: return an empty segment so callers terminate.
            return Token {
                kind: TokenKind::String,
                span: sp(self.offset, self.offset),
            };
        };
        let start = self.offset.saturating_sub(1);
        let (kind, span) = self.scan_string(start, quote, true);
        Token { kind, span }
    }

    /// Scans the next token.
    pub fn scan(&mut self) -> Token {
        let (kind, span) = self.scan_inner();
        Token { kind, span }
    }

    #[allow(clippy::too_many_lines)]
    fn scan_inner(&mut self) -> (TokenKind, Span) {
        use TokenKind as T;
        self.skip_whitespace();
        let offset = self.offset;
        let mut insert_eol = false;
        let mut quote = QuoteInfo::EMPTY;
        let mut ch = self.ch;
        let tok: TokenKind;
        let mut end: Option<usize> = None;

        // Identifiers, numbers, and `#` that does not start a raw string.
        match ch {
            Some('0'..='9') => {
                let t = self.scan_number(false);
                self.insert_eol = true;
                return (t, sp(offset, self.offset));
            }
            Some(c) if is_letter(c) || c == '$' || c == '#' => {
                self.scan_field_identifier();
                let lit = &self.src[offset..self.offset];
                if lit.len() > 1 {
                    self.insert_eol = true;
                    return (T::keyword(lit).unwrap_or(T::Ident), sp(offset, self.offset));
                }
                if c != '#' || !matches!(self.ch, Some('\'' | '"' | '#')) {
                    self.insert_eol = true;
                    return (T::Ident, sp(offset, self.offset));
                }
                quote.num_hash = 1;
                ch = self.ch;
            }
            _ => {}
        }

        self.next(); // always make progress
        let Some(c) = ch else {
            if self.insert_eol {
                self.insert_eol = false;
                return (T::Comma, sp(offset, offset));
            }
            return (T::Eof, sp(offset, offset));
        };
        let mut string_start = None;
        match c {
            '_' => {
                if self.is('|') && self.peek_byte() == Some(b'_') {
                    self.next();
                    self.next();
                    tok = T::Bottom;
                } else {
                    self.scan_field_identifier();
                    let lit = &self.src[offset..self.offset];
                    if lit == "__" && self.is('#') {
                        self.next();
                        self.scan_identifier();
                        let lit = self.src[offset..self.offset].to_owned();
                        self.errf(offset, format!("illegal token {lit:?}"));
                        tok = T::Illegal;
                    } else {
                        tok = T::Ident;
                    }
                }
                insert_eol = true;
            }
            '\n' => {
                self.insert_eol = false;
                self.skip_whitespace();
                if self.is(',') || self.is(':') {
                    return self.scan_inner();
                }
                return (T::Comma, sp(offset, offset));
            }
            '#' => {
                quote.num_hash += 1;
                while self.is('#') {
                    self.next();
                    quote.num_hash += 1;
                }
                match self.ch {
                    Some(q @ ('\'' | '"')) => {
                        self.next();
                        string_start = Some(q);
                        tok = T::String; // overwritten below
                    }
                    _ => {
                        // Go leaves the token unset (ILLEGAL) here.
                        tok = T::Illegal;
                    }
                }
            }
            '"' | '\'' => {
                string_start = Some(c);
                tok = T::String;
            }
            '@' => {
                insert_eol = true;
                tok = T::Attribute;
                end = Some(self.scan_attribute().end as usize);
            }
            ':' => tok = T::Colon,
            ';' => {
                tok = T::Semicolon;
                insert_eol = true;
            }
            '?' => {
                tok = T::Option;
                insert_eol = true;
            }
            '~' => tok = T::Tilde,
            '.' => {
                if matches!(self.ch, Some('0'..='9')) {
                    insert_eol = true;
                    tok = self.scan_number(true);
                } else if self.is('.') {
                    self.next();
                    if self.is('.') {
                        self.next();
                        tok = T::Ellipsis;
                        insert_eol = true;
                    } else {
                        self.errf(offset, "illegal token '..'; expected '.'");
                        // Go leaves the token unset (ILLEGAL).
                        tok = T::Illegal;
                    }
                } else {
                    tok = T::Period;
                }
            }
            ',' => tok = T::Comma,
            '(' => tok = T::LParen,
            ')' => {
                insert_eol = true;
                tok = T::RParen;
            }
            '[' => tok = T::LBrack,
            ']' => {
                insert_eol = true;
                tok = T::RBrack;
            }
            '{' => tok = T::LBrace,
            '}' => {
                insert_eol = true;
                tok = T::RBrace;
            }
            '+' => tok = T::Add,
            '-' => {
                if self.is('>') && self.functions {
                    self.next();
                    tok = T::RArrow;
                } else {
                    tok = T::Sub;
                }
            }
            '*' => tok = T::Mul,
            '/' => {
                if self.is('/') {
                    if self.insert_eol {
                        // Re-scan the comment after the inserted comma.
                        self.offset = offset;
                        self.rd_offset = offset + 1;
                        self.ch = Some('/');
                        self.insert_eol = false;
                        return (T::Comma, sp(offset, offset));
                    }
                    self.scan_comment();
                    self.insert_eol = false;
                    return (T::Comment, sp(offset, self.offset));
                }
                tok = T::Quo;
            }
            '<' => {
                if self.is('-') {
                    self.next();
                    tok = T::Arrow;
                } else if self.is('=') {
                    self.next();
                    tok = T::Leq;
                } else {
                    tok = T::Lss;
                }
            }
            '>' => {
                if self.is('=') {
                    self.next();
                    tok = T::Geq;
                } else {
                    tok = T::Gtr;
                }
            }
            '=' => {
                if self.is('~') {
                    self.next();
                    tok = T::Mat;
                } else if self.is('=') {
                    self.next();
                    tok = T::Eql;
                } else {
                    tok = T::Bind;
                }
            }
            '!' => {
                if self.is('~') {
                    self.next();
                    tok = T::NMat;
                } else if self.is('=') {
                    self.next();
                    tok = T::Neq;
                } else {
                    tok = T::Not;
                }
            }
            '&' => {
                if self.is('&') {
                    self.next();
                    tok = T::LAnd;
                } else {
                    tok = T::And;
                }
            }
            '|' => {
                if self.is('|') {
                    self.next();
                    tok = T::LOr;
                } else {
                    tok = T::Or;
                }
            }
            c => {
                match c {
                    BOM => {}
                    '\u{201C}' | '\u{201D}' => self.errf(
                        offset,
                        format!("curly quotation mark '{c}' (use neutral '\"')"),
                    ),
                    '\u{2018}' | '\u{2019}' => {
                        self.errf(
                            offset,
                            format!("curly quotation mark '{c}' (use neutral '\\'')"),
                        );
                    }
                    _ => self.errf(offset, illegal_character(c)),
                }
                insert_eol = self.insert_eol;
                tok = T::Illegal;
            }
        }

        let mut tok = tok;
        if let Some(q) = string_start {
            insert_eol = true;
            let (t, s) = self.scan_string_start(q, quote);
            tok = t;
            end = Some(s.end as usize);
        }
        self.insert_eol = insert_eol;
        (tok, sp(offset, end.unwrap_or(self.offset)))
    }
}

/// Tokenizes a whole file, including comments, inserted commas and interpolation segments
/// (each segment after the first is returned as an [`TokenKind::Interpolation`] or
/// [`TokenKind::String`] token starting at its `)`). Ends with an [`TokenKind::Eof`] token.
pub fn tokenize(src: &str, file: FileId) -> (Vec<Token>, Vec<Diagnostic>) {
    let mut s = Scanner::new(src, file);
    let mut out = Vec::new();
    let mut depth = 0u32;
    let mut interp: Vec<u32> = Vec::new();
    loop {
        let mut t = s.scan();
        match t.kind {
            TokenKind::Interpolation => interp.push(depth + 1),
            TokenKind::LParen => depth += 1,
            TokenKind::RParen => {
                if interp.last() == Some(&depth) {
                    out.push(t);
                    depth -= 1;
                    t = s.resume_interpolation();
                    if t.kind != TokenKind::Interpolation {
                        interp.pop();
                    }
                } else {
                    depth = depth.saturating_sub(1);
                }
            }
            _ => {}
        }
        out.push(t);
        if t.kind == TokenKind::Eof {
            break;
        }
    }
    (out, s.take_errors())
}

#[cfg(test)]
#[allow(clippy::needless_raw_string_hashes)]
mod tests {
    use super::*;
    use TokenKind as T;

    fn kinds(src: &str) -> Vec<(TokenKind, &str)> {
        let (toks, errs) = tokenize(src, FileId(0));
        assert!(errs.is_empty(), "{src:?}: {errs:?}");
        toks.iter().map(|t| (t.kind, t.span.text(src))).collect()
    }

    fn errors(src: &str) -> Vec<String> {
        tokenize(src, FileId(0))
            .1
            .into_iter()
            .map(|d| d.message)
            .collect()
    }

    #[test]
    fn idents_and_keywords() {
        assert_eq!(
            kinds("a #b _c _#d $e if for in let true null"),
            vec![
                (T::Ident, "a"),
                (T::Ident, "#b"),
                (T::Ident, "_c"),
                (T::Ident, "_#d"),
                (T::Ident, "$e"),
                (T::If, "if"),
                (T::For, "for"),
                (T::In, "in"),
                (T::Let, "let"),
                (T::True, "true"),
                (T::Null, "null"),
                (T::Comma, ""),
                (T::Eof, ""),
            ]
        );
        assert_eq!(errors("__#a"), vec!["illegal token \"__#a\""]);
    }

    #[test]
    fn numbers() {
        for (src, kind) in [
            ("0", T::Int),
            ("123_456", T::Int),
            ("0x1F", T::Int),
            ("0o17", T::Int),
            ("0b101", T::Int),
            ("1.5", T::Float),
            ("1.", T::Float),
            (".25", T::Float),
            ("1e3", T::Float),
            ("6.67428e-11", T::Float),
            ("1K", T::Int),
            ("1.5Gi", T::Int),
            ("0M", T::Int),
            ("0.5", T::Float),
        ] {
            assert_eq!(kinds(src)[0], (kind, src), "{src}");
        }
        assert_eq!(errors("0x"), vec!["illegal hexadecimal number"]);
        assert_eq!(errors("012"), vec!["illegal integer number"]);
        assert_eq!(errors("1__2"), vec!["illegal '_' in number"]);
        assert_eq!(errors("1e"), vec!["illegal exponent in number"]);
        // a range: 1..2 is INT, illegal '..'
        assert_eq!(kinds("[1, ...]")[1], (T::Int, "1"));
    }

    #[test]
    fn strings() {
        for src in [
            r#""abc""#,
            r#""a\"b\né\U0001F604""#,
            r"'a\x00\377'",
            r##"#"raw \(x) "quoted""#"##,
            r###"##"a"#b"##"###,
            "\"\"\"\n  a\n  b\n  \"\"\"",
            "'''\n\tx\n\t'''",
            r##"#"""#"##,
            r#""""#,
        ] {
            let k = kinds(src);
            assert_eq!(k[0], (T::String, src), "{src}");
            assert_eq!(k.len(), 3, "{src}: {k:?}");
        }
        assert_eq!(
            errors(r#""\x41""#),
            vec!["hexadecimal escape not allowed in string literal"]
        );
        assert_eq!(errors(r#""\q""#), vec!["unknown escape sequence"]);
        assert_eq!(errors("\"abc\n"), vec!["string literal not terminated"]);
        assert_eq!(
            errors("\"\"\"\n  a\n x\n  \"\"\""),
            vec!["non-matching whitespace for multiline string (expected \"  \", got \" \")"]
        );
        assert_eq!(
            errors("\"\"\"a"),
            vec!["expected newline after multiline quote \"\"\""]
        );
        assert_eq!(
            errors(r#""\U00110000""#),
            vec!["escape sequence is invalid Unicode code point"]
        );
    }

    #[test]
    fn interpolation() {
        let src = r#""a\(b + "c\(d)")e""#;
        assert_eq!(
            kinds(src),
            vec![
                (T::Interpolation, r#""a\("#),
                (T::LParen, "("),
                (T::Ident, "b"),
                (T::Add, "+"),
                (T::Interpolation, r#""c\("#),
                (T::LParen, "("),
                (T::Ident, "d"),
                (T::RParen, ")"),
                (T::String, r#")""#),
                (T::RParen, ")"),
                (T::String, r#")e""#),
                (T::Comma, ""),
                (T::Eof, ""),
            ]
        );
        let raw = r##"#"x\#(y)z"#"##;
        assert_eq!(kinds(raw)[0], (T::Interpolation, r##"#"x\#("##));
    }

    #[test]
    fn attributes() {
        assert_eq!(
            kinds("a: 1 @foo(bar, (x), \"y\") @b()")[3..5],
            [
                (T::Attribute, "@foo(bar, (x), \"y\")"),
                (T::Attribute, "@b()")
            ]
        );
        assert_eq!(errors("@foo"), vec!["invalid attribute: expected '('"]);
        assert_eq!(
            errors("@foo(]"),
            vec!["unexpected ']'", "attribute missing ')'"]
        );
    }

    #[test]
    fn operators_and_commas() {
        let k: Vec<_> = kinds("a: b & c | *d\n<=1 =~ !~ != && || ... _|_ -> <-")
            .into_iter()
            .map(|t| t.0)
            .collect();
        assert_eq!(
            k,
            vec![
                T::Ident,
                T::Colon,
                T::Ident,
                T::And,
                T::Ident,
                T::Or,
                T::Mul,
                T::Ident,
                T::Comma,
                T::Leq,
                T::Int,
                T::Mat,
                T::NMat,
                T::Neq,
                T::LAnd,
                T::LOr,
                T::Ellipsis,
                T::Bottom,
                T::Sub,
                T::Gtr,
                T::Arrow,
                T::Eof
            ]
        );
        // newline before ':' or ',' inserts no comma; comments end lines.
        let k: Vec<_> = kinds("a\n: b // c\nd").into_iter().map(|t| t.0).collect();
        assert_eq!(
            k,
            vec![
                T::Ident,
                T::Colon,
                T::Ident,
                T::Comma,
                T::Comment,
                T::Ident,
                T::Comma,
                T::Eof
            ]
        );
    }

    #[test]
    fn illegal_runes_in_source_and_escapes() {
        for (c, code) in [
            ('\u{3}', "U+0003"),
            ('\u{a0}', "U+00A0"),
            ('\u{d3791}', "U+D3791"),
            ('%', "U+0025 '%'"),
            ('😀', "U+1F600 '😀'"),
        ] {
            let message = format!("illegal character {code}");
            assert_eq!(errors(&c.to_string()), [message.as_str()]);
            assert_eq!(
                errors(&format!(r#""\u0{c}""#)),
                [format!("{message} in escape sequence")]
            );
        }
    }

    #[test]
    fn illegal_chars() {
        assert_eq!(errors("%"), vec!["illegal character U+0025 '%'"]);
        assert_eq!(
            errors("a\0"),
            vec!["illegal character NUL", "illegal character U+0000"]
        );
        assert_eq!(errors("\u{FEFF}a"), Vec::<String>::new());
    }
}
