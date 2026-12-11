//! Go's `go/token`: tokens, positions and the line tables of a single source file.

use std::fmt::Write as _;

/// A position: the byte offset in the file plus one (`token.Pos` with base 1); 0 is
/// `token.NoPos`.
pub(crate) type Pos = usize;

/// `token.NoPos`.
pub(crate) const NO_POS: Pos = 0;

/// `token.Token`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Token {
    Illegal,
    Eof,
    Comment,
    Ident,
    Int,
    Float,
    Imag,
    Char,
    String,
    Add,
    Sub,
    Mul,
    Quo,
    Rem,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    AndNot,
    AddAssign,
    SubAssign,
    MulAssign,
    QuoAssign,
    RemAssign,
    AndAssign,
    OrAssign,
    XorAssign,
    ShlAssign,
    ShrAssign,
    AndNotAssign,
    Land,
    Lor,
    Arrow,
    Inc,
    Dec,
    Eql,
    Lss,
    Gtr,
    Assign,
    Not,
    Neq,
    Leq,
    Geq,
    Define,
    Ellipsis,
    Lparen,
    Lbrack,
    Lbrace,
    Comma,
    Period,
    Rparen,
    Rbrack,
    Rbrace,
    Semicolon,
    Colon,
    Tilde,
    Break,
    Case,
    Chan,
    Const,
    Continue,
    Default,
    Defer,
    Else,
    Fallthrough,
    For,
    Func,
    Go,
    Goto,
    If,
    Import,
    Interface,
    Map,
    Package,
    Range,
    Return,
    Select,
    Struct,
    Switch,
    Type,
    Var,
}

/// `token.LowestPrec`.
pub(crate) const LOWEST_PREC: u8 = 0;
/// `token.UnaryPrec`.
pub(crate) const UNARY_PREC: u8 = 6;

const KEYWORDS: &[(&str, Token)] = &[
    ("break", Token::Break),
    ("case", Token::Case),
    ("chan", Token::Chan),
    ("const", Token::Const),
    ("continue", Token::Continue),
    ("default", Token::Default),
    ("defer", Token::Defer),
    ("else", Token::Else),
    ("fallthrough", Token::Fallthrough),
    ("for", Token::For),
    ("func", Token::Func),
    ("go", Token::Go),
    ("goto", Token::Goto),
    ("if", Token::If),
    ("import", Token::Import),
    ("interface", Token::Interface),
    ("map", Token::Map),
    ("package", Token::Package),
    ("range", Token::Range),
    ("return", Token::Return),
    ("select", Token::Select),
    ("struct", Token::Struct),
    ("switch", Token::Switch),
    ("type", Token::Type),
    ("var", Token::Var),
];

impl Token {
    /// `Token.String`.
    pub(crate) fn as_str(self) -> &'static str {
        use Token as T;
        match self {
            T::Illegal => "ILLEGAL",
            T::Eof => "EOF",
            T::Comment => "COMMENT",
            T::Ident => "IDENT",
            T::Int => "INT",
            T::Float => "FLOAT",
            T::Imag => "IMAG",
            T::Char => "CHAR",
            T::String => "STRING",
            T::Add => "+",
            T::Sub => "-",
            T::Mul => "*",
            T::Quo => "/",
            T::Rem => "%",
            T::And => "&",
            T::Or => "|",
            T::Xor => "^",
            T::Shl => "<<",
            T::Shr => ">>",
            T::AndNot => "&^",
            T::AddAssign => "+=",
            T::SubAssign => "-=",
            T::MulAssign => "*=",
            T::QuoAssign => "/=",
            T::RemAssign => "%=",
            T::AndAssign => "&=",
            T::OrAssign => "|=",
            T::XorAssign => "^=",
            T::ShlAssign => "<<=",
            T::ShrAssign => ">>=",
            T::AndNotAssign => "&^=",
            T::Land => "&&",
            T::Lor => "||",
            T::Arrow => "<-",
            T::Inc => "++",
            T::Dec => "--",
            T::Eql => "==",
            T::Lss => "<",
            T::Gtr => ">",
            T::Assign => "=",
            T::Not => "!",
            T::Neq => "!=",
            T::Leq => "<=",
            T::Geq => ">=",
            T::Define => ":=",
            T::Ellipsis => "...",
            T::Lparen => "(",
            T::Lbrack => "[",
            T::Lbrace => "{",
            T::Comma => ",",
            T::Period => ".",
            T::Rparen => ")",
            T::Rbrack => "]",
            T::Rbrace => "}",
            T::Semicolon => ";",
            T::Colon => ":",
            T::Tilde => "~",
            _ => KEYWORDS
                .iter()
                .find(|(_, t)| *t == self)
                .map_or("", |(s, _)| s),
        }
    }

    /// `Token.Precedence`.
    pub(crate) fn precedence(self) -> u8 {
        use Token as T;
        match self {
            T::Lor => 1,
            T::Land => 2,
            T::Eql | T::Neq | T::Lss | T::Leq | T::Gtr | T::Geq => 3,
            T::Add | T::Sub | T::Or | T::Xor => 4,
            T::Mul | T::Quo | T::Rem | T::Shl | T::Shr | T::And | T::AndNot => 5,
            _ => LOWEST_PREC,
        }
    }

    /// `Token.IsLiteral`.
    pub(crate) fn is_literal(self) -> bool {
        matches!(
            self,
            Token::Ident | Token::Int | Token::Float | Token::Imag | Token::Char | Token::String
        )
    }
}

/// `token.Lookup`.
pub(crate) fn lookup(ident: &str) -> Token {
    KEYWORDS
        .iter()
        .find(|(s, _)| *s == ident)
        .map_or(Token::Ident, |(_, t)| *t)
}

/// `token.Position`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Position {
    pub filename: String,
    pub offset: usize,
    pub line: usize,
    pub column: usize,
}

impl Position {
    /// `Position.IsValid`.
    pub(crate) fn is_valid(&self) -> bool {
        self.line > 0
    }
}

impl std::fmt::Display for Position {
    /// `Position.String`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = self.filename.clone();
        if self.is_valid() {
            if !s.is_empty() {
                s.push(':');
            }
            s.push_str(&self.line.to_string());
            if self.column != 0 {
                let _ = write!(s, ":{}", self.column);
            }
        }
        if s.is_empty() {
            s.push('-');
        }
        f.write_str(&s)
    }
}

#[derive(Debug, Clone)]
struct LineInfo {
    offset: usize,
    filename: String,
    line: usize,
    column: usize,
}

/// `token.File` of a file set holding just this file, at base 1.
#[derive(Debug, Clone)]
pub(crate) struct File {
    name: String,
    size: usize,
    lines: Vec<usize>,
    infos: Vec<LineInfo>,
}

impl File {
    pub(crate) fn new(name: &str, size: usize) -> File {
        File {
            name: name.to_owned(),
            size,
            lines: vec![0],
            infos: Vec::new(),
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// `File.Pos`.
    pub(crate) fn pos(&self, offset: usize) -> Pos {
        offset.min(self.size) + 1
    }

    /// `File.Offset`.
    pub(crate) fn offset(&self, p: Pos) -> usize {
        p.saturating_sub(1).min(self.size)
    }

    /// `File.AddLine`.
    pub(crate) fn add_line(&mut self, offset: usize) {
        if self.lines.last().is_none_or(|&l| l < offset) && offset < self.size {
            self.lines.push(offset);
        }
    }

    /// `File.AddLineColumnInfo`.
    pub(crate) fn add_line_column_info(
        &mut self,
        offset: usize,
        filename: &str,
        line: usize,
        column: usize,
    ) {
        if self.infos.last().is_none_or(|l| l.offset < offset) && offset < self.size {
            self.infos.push(LineInfo {
                offset,
                filename: filename.to_owned(),
                line,
                column,
            });
        }
    }

    /// `File.PositionFor`.
    pub(crate) fn position_for(&self, p: Pos, adjusted: bool) -> Position {
        if p == NO_POS {
            return Position::default();
        }
        let offset = self.offset(p);
        let mut pos = Position {
            filename: self.name.clone(),
            offset,
            ..Position::default()
        };
        if let Some(i) = search_ints(&self.lines, offset) {
            pos.line = i + 1;
            pos.column = offset - self.lines[i] + 1;
        }
        if adjusted && !self.infos.is_empty() {
            let i = self.infos.partition_point(|l| l.offset <= offset);
            if i > 0 {
                let alt = &self.infos[i - 1];
                pos.filename.clone_from(&alt.filename);
                if let Some(j) = search_ints(&self.lines, alt.offset) {
                    let d = pos.line.wrapping_sub(j + 1);
                    pos.line = alt.line.wrapping_add(d);
                    if alt.column == 0 {
                        pos.column = 0;
                    } else if d == 0 {
                        pos.column = alt.column + (offset - alt.offset);
                    }
                }
            }
        }
        pos
    }

    /// `FileSet.PositionFor` of a file set holding just this file: the zero `Position`
    /// for a `p` outside the file.
    pub(crate) fn set_position_for(&self, p: Pos, adjusted: bool) -> Position {
        if p == NO_POS || p - 1 > self.size {
            return Position::default();
        }
        self.position_for(p, adjusted)
    }

    /// `File.LineCount`.
    pub(crate) fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// `File.LineStart`.
    pub(crate) fn line_start(&self, line: usize) -> Pos {
        assert!(
            line >= 1 && line <= self.lines.len(),
            "invalid line number {line}"
        );
        self.lines[line - 1] + 1
    }

    /// `File.MergeLine`: joins line `line` with the next one.
    pub(crate) fn merge_line(&mut self, line: usize) {
        assert!(
            line >= 1 && line < self.lines.len(),
            "invalid line number {line}"
        );
        self.lines.remove(line);
    }

    /// `File.Position`.
    pub(crate) fn position(&self, p: Pos) -> Position {
        self.position_for(p, true)
    }

    /// The unadjusted line of `p` (go/printer's `lineFor`); 0 for `NoPos`.
    pub(crate) fn line_for(&self, p: Pos) -> usize {
        self.position_for(p, false).line
    }
}

/// Go's `searchInts`: the index of the last element `<= x`.
fn search_ints(a: &[usize], x: usize) -> Option<usize> {
    a.partition_point(|&v| v <= x).checked_sub(1)
}
