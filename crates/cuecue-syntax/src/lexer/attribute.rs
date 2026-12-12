//! Attributes `@name(tokens)`, scanned as one token with balanced brackets.

use super::{Scanner, TokenKind, sp};
use crate::Span;

impl Scanner<'_> {
    pub(super) fn scan_attribute(&mut self) -> Span {
        let offs = self.offset - 1;
        self.scan_identifier();
        if self.scan().kind == TokenKind::LParen {
            self.scan_attribute_tokens(TokenKind::RParen, 0);
        } else {
            self.errf(self.offset, "invalid attribute: expected '('");
        }
        sp(offs, self.offset)
    }

    pub(super) fn scan_attribute_tokens(&mut self, close: TokenKind, depth: u32) {
        loop {
            let tok = self.scan().kind;
            match tok {
                t if t == close => return,
                TokenKind::Eof => {
                    self.errf(self.offset, format!("attribute missing '{close}'"));
                    return;
                }
                TokenKind::Interpolation => {
                    self.errf(self.offset, "interpolation not allowed in attribute");
                    self.quote_stack.pop();
                    self.recover_paren(1);
                }
                TokenKind::LParen | TokenKind::LBrace | TokenKind::LBrack if depth > 1000 => {
                    self.errf(self.offset, "attribute nested too deeply");
                    self.rd_offset = self.src.len();
                    self.next();
                    return;
                }
                TokenKind::LParen => self.scan_attribute_tokens(TokenKind::RParen, depth + 1),
                TokenKind::LBrace => self.scan_attribute_tokens(TokenKind::RBrace, depth + 1),
                TokenKind::LBrack => self.scan_attribute_tokens(TokenKind::RBrack, depth + 1),
                TokenKind::RParen | TokenKind::RBrack | TokenKind::RBrace => {
                    self.errf(self.offset, format!("unexpected '{tok}'"));
                }
                _ => {}
            }
        }
    }

    pub(super) fn recover_paren(&mut self, mut open: u32) {
        loop {
            match self.ch {
                Some('\n') | None => return,
                Some('(') => open += 1,
                Some(')') => {
                    open -= 1;
                    if open == 0 {
                        return;
                    }
                }
                _ => {}
            }
            self.next();
        }
    }
}
