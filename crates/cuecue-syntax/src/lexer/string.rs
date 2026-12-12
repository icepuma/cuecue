//! String, bytes and interpolation literals.

use super::{Scanner, TokenKind, digit_val, sp};
use crate::Span;

#[derive(Clone, Copy, Debug)]
pub(super) struct QuoteInfo {
    pub(super) ch: char,
    pub(super) num_char: u32,
    pub(super) num_hash: u32,
    pub(super) start_offset: usize,
    /// Shortest whitespace prefix of any non-empty content line (`start`, `len`).
    pub(super) min_line_ws: Option<(usize, usize)>,
}

impl QuoteInfo {
    pub(super) const EMPTY: Self = Self {
        ch: '\0',
        num_char: 0,
        num_hash: 0,
        start_offset: 0,
        min_line_ws: None,
    };
}

impl Scanner<'_> {
    /// Returns (ok, interpolation).
    pub(super) fn scan_escape(&mut self, quote: &QuoteInfo) -> (bool, bool) {
        for _ in 0..quote.num_hash {
            if !self.is('#') {
                return (true, false);
            }
            self.next();
        }
        let offs = self.offset;
        if quote.num_char == 3
            && (self.is('\n') || (self.is('\r') && self.peek_byte() == Some(b'\n')))
        {
            return (true, false);
        }
        let (mut n, base, max) = match self.ch {
            Some('(') => return (true, true),
            Some('a' | 'b' | 'f' | 'n' | 'r' | 't' | 'v' | '\\' | '/') => {
                self.next();
                return (true, false);
            }
            Some(c) if c == quote.ch => {
                self.next();
                return (true, false);
            }
            Some('0'..='7') => {
                if quote.ch == '"' {
                    self.errf(offs, "octal escape not allowed in string literal");
                    return (false, false);
                }
                (3, 8, 255)
            }
            Some('x') => {
                if quote.ch == '"' {
                    self.errf(offs, "hexadecimal escape not allowed in string literal");
                    return (false, false);
                }
                self.next();
                (2, 16, 255)
            }
            Some('u') => {
                self.next();
                (4, 16, 0x0010_FFFF)
            }
            Some('U') => {
                self.next();
                (8, 16, 0x0010_FFFF)
            }
            c => {
                let msg = if c.is_none() {
                    "escape sequence not terminated"
                } else {
                    "unknown escape sequence"
                };
                self.errf(offs, msg);
                return (false, false);
            }
        };
        let mut x: u32 = 0;
        while n > 0 {
            let d = digit_val(self.ch);
            if self.is('_') || d >= base {
                match self.ch {
                    None => self.errf(self.offset, "escape sequence not terminated"),
                    Some(c) => self.errf(
                        self.offset,
                        format!(
                            "illegal character U+{:04X} '{c}' in escape sequence",
                            c as u32
                        ),
                    ),
                }
                return (false, false);
            }
            x = x.wrapping_mul(base).wrapping_add(d);
            self.next();
            n -= 1;
        }
        if x > max {
            self.errf(offs, "escape sequence is invalid Unicode code point");
            return (false, false);
        }
        (true, false)
    }

    pub(super) fn scan_string(
        &mut self,
        offs: usize,
        mut quote: QuoteInfo,
        continuation: bool,
    ) -> (TokenKind, Span) {
        let mut tok = TokenKind::String;
        let mut extra = 0;
        let mut close_allowed = false;
        if !continuation {
            quote.start_offset = offs;
            close_allowed = quote.num_char == 3;
        }
        let mut line_start = self.offset;
        loop {
            let ch = self.ch;
            let Some(ch) = ch.filter(|&c| quote.num_char == 3 || c != '\n') else {
                self.errf(offs, "string literal not terminated");
                return (tok, sp(offs, self.offset));
            };
            let ch_offset = self.offset;
            self.next();
            if (quote.num_char != 3 || close_allowed) && self.consume_string_close(ch, &quote) {
                break;
            }
            if ch == '\r' && quote.num_char == 3 {
                continue;
            }
            if close_allowed && ch != ' ' && ch != '\t' {
                let ws = (line_start, ch_offset - line_start);
                if ch != '\n' || ws.1 > 0 {
                    quote.min_line_ws = Some(match quote.min_line_ws {
                        None => ws,
                        Some((ms, ml)) => {
                            let b = self.src.as_bytes();
                            let mut i = 0;
                            while i < ml && i < ws.1 && b[ms + i] == b[ws.0 + i] {
                                i += 1;
                            }
                            (ms, i)
                        }
                    });
                }
            }
            if ch == '\n' {
                close_allowed = true;
                line_start = self.offset;
            } else if !(quote.num_char == 3 && close_allowed && (ch == ' ' || ch == '\t')) {
                close_allowed = false;
            }
            if ch == '\\' {
                let (_, interpolation) = self.scan_escape(&quote);
                if interpolation {
                    tok = TokenKind::Interpolation;
                    extra = 1;
                    self.quote_stack.push(quote);
                    break;
                }
            }
        }
        let end = (self.offset + extra).min(self.src.len());
        if tok == TokenKind::String
            && let Some((ms, ml)) = quote.min_line_ws
        {
            let close_end = self
                .offset
                .saturating_sub((quote.num_char + quote.num_hash) as usize)
                .max(line_start);
            let closing = &self.src.as_bytes()[line_start..close_end];
            let min_ws = &self.src.as_bytes()[ms..ms + ml];
            if !min_ws.starts_with(closing) {
                let msg = format!(
                    "non-matching whitespace for multiline string (expected {:?}, got {:?})",
                    String::from_utf8_lossy(closing),
                    String::from_utf8_lossy(min_ws)
                );
                self.errf(quote.start_offset, msg);
            }
        }
        (tok, sp(offs, end))
    }

    pub(super) fn consume_quotes(&mut self, quote: char, max: u32) -> u32 {
        let mut n = 0;
        while n < max {
            if !self.is(quote) {
                return n;
            }
            self.next();
            n += 1;
        }
        n
    }

    pub(super) fn consume_string_close(&mut self, ch: char, quote: &QuoteInfo) -> bool {
        if quote.ch != ch {
            return false;
        }
        let n = quote.num_char + quote.num_hash;
        let mut want = quote.ch;
        for i in 1..n {
            if i == quote.num_char {
                want = '#';
            }
            if !self.is(want) {
                return false;
            }
            self.next();
        }
        true
    }

    pub(super) fn scan_hashes(&mut self, max: u32) -> u32 {
        for i in 0..max {
            if !self.is('#') {
                return i;
            }
            self.next();
        }
        max
    }

    /// The opening quote char `q` (after any `#`s) has been consumed.
    pub(super) fn scan_string_start(&mut self, q: char, mut quote: QuoteInfo) -> (TokenKind, Span) {
        quote.ch = q;
        quote.num_char = 1;
        let offs = self.offset - 1 - quote.num_hash as usize;
        match self.consume_quotes(q, 2) {
            0 => self.scan_string(offs, quote, false),
            1 => {
                if self.scan_hashes(quote.num_hash) == quote.num_hash {
                    (TokenKind::String, sp(offs, self.offset))
                } else {
                    self.scan_string(offs, quote, false)
                }
            }
            _ => {
                if quote.num_hash > 0 && self.scan_hashes(quote.num_hash) == quote.num_hash {
                    return (TokenKind::String, sp(offs, self.offset));
                }
                quote.num_char = 3;
                if self.is('\n') {
                    self.next();
                    return self.scan_string(offs, quote, false);
                }
                if self.is('\r') {
                    self.next();
                    if self.is('\n') {
                        self.next();
                        return self.scan_string(offs, quote, false);
                    }
                }
                let lit = self.src[offs..self.offset].to_owned();
                self.errf(
                    offs,
                    format!("expected newline after multiline quote {lit}"),
                );
                (TokenKind::String, sp(offs, self.offset))
            }
        }
    }
}
