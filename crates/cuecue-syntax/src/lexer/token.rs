//! Token kinds.

use crate::Span;
use std::fmt;

/// The kind of a [`Token`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TokenKind {
    Illegal,
    Eof,
    Comment,
    Attribute,

    Ident,
    Int,
    Float,
    String,
    Interpolation,
    Bottom,

    Add,
    Sub,
    Mul,
    Quo,
    And,
    Or,
    LAnd,
    LOr,
    Bind,
    Eql,
    Lss,
    Gtr,
    Not,
    Arrow,
    RArrow,
    Neq,
    Leq,
    Geq,
    Mat,
    NMat,
    LParen,
    LBrack,
    LBrace,
    Comma,
    Period,
    Ellipsis,
    RParen,
    RBrack,
    RBrace,
    Semicolon,
    Colon,
    Option,
    Tilde,

    If,
    Else,
    For,
    In,
    Let,
    Try,
    Fallback,
    Otherwise,
    Func,
    True,
    False,
    Null,
}

impl TokenKind {
    /// The token's spelling, as used in `cue` error messages.
    pub fn as_str(self) -> &'static str {
        use TokenKind as T;
        match self {
            T::Illegal => "ILLEGAL",
            T::Eof => "EOF",
            T::Comment => "COMMENT",
            T::Attribute => "ATTRIBUTE",
            T::Ident => "IDENT",
            T::Int => "INT",
            T::Float => "FLOAT",
            T::String => "STRING",
            T::Interpolation => "INTERPOLATION",
            T::Bottom => "_|_",
            T::Add => "+",
            T::Sub => "-",
            T::Mul => "*",
            T::Quo => "/",
            T::And => "&",
            T::Or => "|",
            T::LAnd => "&&",
            T::LOr => "||",
            T::Bind => "=",
            T::Eql => "==",
            T::Lss => "<",
            T::Gtr => ">",
            T::Not => "!",
            T::Arrow => "<-",
            T::RArrow => "->",
            T::Neq => "!=",
            T::Leq => "<=",
            T::Geq => ">=",
            T::Mat => "=~",
            T::NMat => "!~",
            T::LParen => "(",
            T::LBrack => "[",
            T::LBrace => "{",
            T::Comma => ",",
            T::Period => ".",
            T::Ellipsis => "...",
            T::RParen => ")",
            T::RBrack => "]",
            T::RBrace => "}",
            T::Semicolon => ";",
            T::Colon => ":",
            T::Option => "?",
            T::Tilde => "~",
            T::If => "if",
            T::Else => "else",
            T::For => "for",
            T::In => "in",
            T::Let => "let",
            T::Try => "try",
            T::Fallback => "fallback",
            T::Otherwise => "otherwise",
            T::Func => "func",
            T::True => "true",
            T::False => "false",
            T::Null => "null",
        }
    }

    pub fn is_keyword(self) -> bool {
        matches!(
            self,
            Self::If
                | Self::Else
                | Self::For
                | Self::In
                | Self::Let
                | Self::Try
                | Self::Fallback
                | Self::Otherwise
                | Self::Func
                | Self::True
                | Self::False
                | Self::Null
        )
    }

    pub fn is_literal(self) -> bool {
        matches!(
            self,
            Self::Ident
                | Self::Int
                | Self::Float
                | Self::String
                | Self::Interpolation
                | Self::Bottom
        )
    }

    /// Whether this is an operator or delimiter (Go's `IsOperator`).
    pub fn is_operator(self) -> bool {
        (Self::Add as u8..=Self::Tilde as u8).contains(&(self as u8))
    }

    /// Binary operator precedence; 0 for non-operators.
    pub fn precedence(self) -> u8 {
        use TokenKind as T;
        match self {
            T::Or => 1,
            T::And => 2,
            T::LOr => 3,
            T::LAnd => 4,
            T::Eql | T::Neq | T::Lss | T::Leq | T::Gtr | T::Geq | T::Mat | T::NMat => 5,
            T::Add | T::Sub => 6,
            T::Mul | T::Quo => 7,
            _ => 0,
        }
    }

    pub(super) fn keyword(s: &str) -> Option<Self> {
        Some(match s {
            "if" => Self::If,
            "else" => Self::Else,
            "for" => Self::For,
            "in" => Self::In,
            "let" => Self::Let,
            "try" => Self::Try,
            "fallback" => Self::Fallback,
            "otherwise" => Self::Otherwise,
            "func" => Self::Func,
            "true" => Self::True,
            "false" => Self::False,
            "null" => Self::Null,
            _ => return None,
        })
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A token: kind plus byte span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    /// Whether this is a comma inserted at a newline or EOF (as opposed to a literal `,`).
    pub fn is_inserted_comma(self) -> bool {
        self.kind == TokenKind::Comma && self.span.is_empty()
    }
}
