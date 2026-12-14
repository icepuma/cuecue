//! Number literals: decimal, `0x`, `0o`, `0b`, floats, exponents and SI multipliers.

use super::{Scanner, TokenKind, digit_val};

impl Scanner<'_> {
    fn scan_mantissa(&mut self, base: u32) {
        let mut last = None;
        while digit_val(self.ch) < base {
            if last == Some('_') && self.is('_') {
                self.errf(self.offset, "illegal '_' in number");
            }
            last = self.ch;
            self.next();
        }
        if last == Some('_') {
            self.errf(self.offset - 1, "illegal '_' in number");
        }
    }

    pub(super) fn scan_number(&mut self, seen_decimal_point: bool) -> TokenKind {
        let mut tok = TokenKind::Int;
        if seen_decimal_point {
            tok = TokenKind::Float;
            self.scan_mantissa(10);
            return self.scan_exponent(tok);
        }
        if self.is('0') {
            let offs = self.offset;
            self.next();
            let base = match self.ch {
                Some('x' | 'X') => Some((16, "illegal hexadecimal number")),
                Some('b') => Some((2, "illegal binary number")),
                Some('o') => Some((8, "illegal octal number")),
                _ => None,
            };
            if let Some((base, msg)) = base {
                self.next();
                self.scan_mantissa(base);
                if self.offset - offs <= 2 {
                    self.errf(offs, msg);
                }
                return tok;
            }
            let mut seen_digits = false;
            if matches!(self.ch, Some('0'..='9')) {
                seen_digits = true;
                self.scan_mantissa(10);
            }
            if self.is('.') && self.peek_byte() == Some(b'.') {
                if seen_digits {
                    self.errf(offs, "illegal integer number");
                }
                return tok;
            }
            if matches!(self.ch, Some('.' | 'e' | 'E')) {
                return self.scan_fraction(tok);
            }
            if seen_digits {
                self.errf(offs, "illegal integer number");
            }
            return self.scan_exponent(tok);
        }
        self.scan_mantissa(10);
        self.scan_fraction(tok)
    }

    fn scan_fraction(&mut self, mut tok: TokenKind) -> TokenKind {
        if self.is('.') {
            if self.peek_byte() == Some(b'.') {
                return tok;
            }
            tok = TokenKind::Float;
            self.next();
            self.scan_mantissa(10);
        }
        self.scan_exponent(tok)
    }

    fn scan_exponent(&mut self, mut tok: TokenKind) -> TokenKind {
        if matches!(self.ch, Some('K' | 'M' | 'G' | 'T' | 'P')) {
            self.next();
            if self.is('i') {
                self.next();
            }
            return TokenKind::Int;
        }
        if matches!(self.ch, Some('e' | 'E')) {
            tok = TokenKind::Float;
            self.next();
            if matches!(self.ch, Some('-' | '+')) {
                self.next();
            }
            if digit_val(self.ch) >= 10 {
                self.errf(self.offset, "illegal exponent in number");
            }
            self.scan_mantissa(10);
        }
        tok
    }
}
