//! Go's `go/scanner`: the lexical scanner of Go source, and its `ErrorList`.

use super::token::{self, File, Pos, Position, Token};
use super::unicode;

/// `scanner.Error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Error {
    pub pos: Position,
    pub msg: String,
}

impl std::fmt::Display for Error {
    /// `Error.Error`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.pos.filename.is_empty() || self.pos.is_valid() {
            write!(f, "{}: {}", self.pos, self.msg)
        } else {
            f.write_str(&self.msg)
        }
    }
}

/// `scanner.ErrorList`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ErrorList(pub Vec<Error>);

impl ErrorList {
    /// `ErrorList.Add`.
    pub(crate) fn add(&mut self, pos: Position, msg: impl Into<String>) {
        self.0.push(Error {
            pos,
            msg: msg.into(),
        });
    }

    /// `ErrorList.Sort`.
    pub(crate) fn sort(&mut self) {
        self.0.sort_by(|e, f| {
            (&e.pos.filename, e.pos.line, e.pos.column, &e.msg).cmp(&(
                &f.pos.filename,
                f.pos.line,
                f.pos.column,
                &f.msg,
            ))
        });
    }

    /// `ErrorList.Err`: `None` for no errors.
    pub(crate) fn err(self) -> Option<ErrorList> {
        (!self.0.is_empty()).then_some(self)
    }
}

impl std::fmt::Display for ErrorList {
    /// `ErrorList.Error`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.len() {
            0 => f.write_str("no errors"),
            1 => write!(f, "{}", self.0[0]),
            n => write!(f, "{} (and {} more errors)", self.0[0], n - 1),
        }
    }
}

const BOM: i32 = 0xFEFF;
const EOF: i32 = -1;
const RUNE_SELF: i32 = 0x80;

/// `scanner.Mode`: `ScanComments`.
pub(crate) const SCAN_COMMENTS: u32 = 1;

/// `scanner.Scanner`. Errors are collected in `errors`, as go/parser's error handler
/// does.
pub(crate) struct Scanner<'a> {
    pub file: File,
    dir: String,
    src: &'a [u8],
    mode: u32,
    pub errors: ErrorList,

    ch: i32,
    offset: usize,
    rd_offset: usize,
    line_offset: usize,
    insert_semi: bool,
    nl_pos: Pos,
    end_pos_valid: bool,
    end_pos: Pos,

    pub error_count: usize,
}

fn lower(ch: i32) -> i32 {
    (i32::from(b'a') - i32::from(b'A')) | ch
}

fn is_decimal(ch: i32) -> bool {
    (i32::from(b'0')..=i32::from(b'9')).contains(&ch)
}

fn is_hex(ch: i32) -> bool {
    is_decimal(ch) || (i32::from(b'a')..=i32::from(b'f')).contains(&lower(ch))
}

fn as_char(ch: i32) -> Option<char> {
    u32::try_from(ch).ok().and_then(char::from_u32)
}

fn is_letter(ch: i32) -> bool {
    (i32::from(b'a')..=i32::from(b'z')).contains(&lower(ch))
        || ch == i32::from(b'_')
        || (ch >= RUNE_SELF && as_char(ch).is_some_and(unicode::is_letter))
}

fn is_digit(ch: i32) -> bool {
    is_decimal(ch) || (ch >= RUNE_SELF && as_char(ch).is_some_and(unicode::is_digit))
}

fn digit_val(ch: i32) -> u32 {
    if is_decimal(ch) {
        return u32::try_from(ch - i32::from(b'0')).unwrap_or(16);
    }
    let l = lower(ch);
    if (i32::from(b'a')..=i32::from(b'f')).contains(&l) {
        return u32::try_from(l - i32::from(b'a') + 10).unwrap_or(16);
    }
    16
}

/// Go's `%q` of a rune.
fn quote_rune(ch: i32) -> String {
    match as_char(ch) {
        Some(c) => super::strconv::quote_rune(c),
        None => "'�'".to_owned(),
    }
}

/// Go's `%#U` of a rune.
fn format_u(ch: i32) -> String {
    let u = u32::try_from(ch).unwrap_or(0xFFFD);
    match as_char(ch) {
        Some(c) if super::strconv::is_print(c) => format!("U+{u:04X} '{c}'"),
        _ => format!("U+{u:04X}"),
    }
}

/// Go's `utf8.DecodeRune`: (U+FFFD, 1) for invalid input.
pub(crate) fn decode_rune(s: &[u8]) -> (i32, usize) {
    let n = match s.first() {
        None => return (0xFFFD, 0),
        Some(b) if *b < 0x80 => return (i32::from(*b), 1),
        Some(b) if *b >= 0xF8 || (0x80..0xC2).contains(b) => return (0xFFFD, 1),
        Some(b) if *b >= 0xF0 => 4,
        Some(b) if *b >= 0xE0 => 3,
        Some(_) => 2,
    };
    for len in (2..=n).rev() {
        if let Some(p) = s.get(..len)
            && let Ok(p) = std::str::from_utf8(p)
            && len == n
        {
            return (p.chars().next().map_or(0xFFFD, |c| c as i32), n);
        }
    }
    (0xFFFD, 1)
}

impl<'a> Scanner<'a> {
    /// `Scanner.Init`.
    pub(crate) fn new(file: File, src: &'a [u8], mode: u32) -> Scanner<'a> {
        let dir = match file.name().rfind('/') {
            Some(i) => file.name()[..=i].to_owned(),
            None => String::new(),
        };
        let mut s = Scanner {
            file,
            dir,
            src,
            mode,
            errors: ErrorList::default(),
            ch: i32::from(b' '),
            offset: 0,
            rd_offset: 0,
            line_offset: 0,
            insert_semi: false,
            nl_pos: token::NO_POS,
            end_pos_valid: true,
            end_pos: token::NO_POS,
            error_count: 0,
        };
        s.next();
        if s.ch == BOM {
            s.next();
        }
        s
    }

    fn next(&mut self) {
        if self.rd_offset < self.src.len() {
            self.offset = self.rd_offset;
            if self.ch == i32::from(b'\n') {
                self.line_offset = self.offset;
                self.file.add_line(self.offset);
            }
            let (mut r, mut w) = (i32::from(self.src[self.rd_offset]), 1);
            if r == 0 {
                self.error(self.offset, "illegal character NUL");
            } else if r >= RUNE_SELF {
                (r, w) = decode_rune(&self.src[self.rd_offset..]);
                if r == 0xFFFD && w == 1 {
                    let inn = &self.src[self.rd_offset..];
                    if self.offset == 0
                        && inn.len() >= 2
                        && ((inn[0] == 0xFF && inn[1] == 0xFE)
                            || (inn[0] == 0xFE && inn[1] == 0xFF))
                    {
                        self.error(self.offset, "illegal UTF-8 encoding (got UTF-16)");
                        self.rd_offset += inn.len();
                    } else {
                        self.error(self.offset, "illegal UTF-8 encoding");
                    }
                } else if r == BOM && self.offset > 0 {
                    self.error(self.offset, "illegal byte order mark");
                }
            }
            self.rd_offset += w;
            self.ch = r;
        } else {
            self.offset = self.src.len();
            if self.ch == i32::from(b'\n') {
                self.line_offset = self.offset;
                self.file.add_line(self.offset);
            }
            self.ch = EOF;
        }
    }

    fn peek(&self) -> u8 {
        self.src.get(self.rd_offset).copied().unwrap_or(0)
    }

    fn error(&mut self, offs: usize, msg: impl Into<String>) {
        let pos = self.file.position(self.file.pos(offs));
        self.errors.add(pos, msg);
        self.error_count += 1;
    }

    fn scan_comment(&mut self) -> (String, usize) {
        let offs = self.offset - 1;
        let mut next: Option<usize> = None;
        let mut num_cr = 0;
        let mut nl_offset = 0;
        'exit: {
            if self.ch == i32::from(b'/') {
                // -style comment
                self.next();
                while self.ch != i32::from(b'\n') && self.ch >= 0 {
                    if self.ch == i32::from(b'\r') {
                        num_cr += 1;
                    }
                    self.next();
                }
                let mut n = self.offset;
                if self.ch == i32::from(b'\n') {
                    n += 1;
                }
                next = Some(n);
                break 'exit;
            }
            /*-style comment */
            self.next();
            while self.ch >= 0 {
                let ch = self.ch;
                if ch == i32::from(b'\r') {
                    num_cr += 1;
                } else if ch == i32::from(b'\n') && nl_offset == 0 {
                    nl_offset = self.offset;
                }
                self.next();
                if ch == i32::from(b'*') && self.ch == i32::from(b'/') {
                    self.next();
                    next = Some(self.offset);
                    break 'exit;
                }
            }
            self.error(offs, "comment not terminated");
        }
        let mut lit: Vec<u8> = self.src[offs..self.offset].to_vec();
        if num_cr > 0 && lit.len() >= 2 && lit[1] == b'/' && lit.last() == Some(&b'\r') {
            lit.pop();
            num_cr -= 1;
        }
        if let Some(next) = next
            && (lit[1] == b'*' || offs == self.line_offset)
            && lit[2..].starts_with(b"line ")
        {
            self.update_line_info(next, offs, &lit);
        }
        if num_cr > 0 {
            lit = strip_cr(&lit, lit[1] == b'*');
        }
        (String::from_utf8_lossy(&lit).into_owned(), nl_offset)
    }

    fn update_line_info(&mut self, next: usize, offs: usize, text: &[u8]) {
        const MAX_LINE_COL: u64 = 1 << 30;
        let mut text = text;
        if text[1] == b'*' {
            text = &text[..text.len() - 2];
        }
        text = &text[7..];
        let offs = offs + 7;
        let (mut i, n, ok) = trailing_digits(text);
        if i == 0 {
            return;
        }
        if !ok {
            let msg = format!(
                "invalid line number: {}",
                String::from_utf8_lossy(&text[i..])
            );
            self.error(offs + i, msg);
            return;
        }
        let (line, col);
        let (i2, n2, ok2) = trailing_digits(&text[..i - 1]);
        if ok2 {
            let i2b;
            (i, i2b) = (i2, i);
            (line, col) = (n2, n);
            if col == 0 || col > MAX_LINE_COL {
                let msg = format!(
                    "invalid column number: {}",
                    String::from_utf8_lossy(&text[i2b..])
                );
                self.error(offs + i2b, msg);
                return;
            }
            text = &text[..i2b - 1];
        } else {
            line = n;
            col = 0;
        }
        if line == 0 || line > MAX_LINE_COL {
            let msg = format!(
                "invalid line number: {}",
                String::from_utf8_lossy(&text[i..])
            );
            self.error(offs + i, msg);
            return;
        }
        let mut filename = String::from_utf8_lossy(&text[..i - 1]).into_owned();
        if filename.is_empty() && ok2 {
            filename = self.file.position(self.file.pos(offs)).filename;
        } else if !filename.is_empty() {
            filename = super::path::clean(&filename);
            if !filename.starts_with('/') {
                filename = super::path::join(&self.dir, &filename);
            }
        }
        let (line, col) = (
            usize::try_from(line).unwrap_or(0),
            usize::try_from(col).unwrap_or(0),
        );
        self.file.add_line_column_info(next, &filename, line, col);
    }

    fn scan_identifier(&mut self) -> String {
        let offs = self.offset;
        let mut i = self.rd_offset;
        loop {
            let Some(&b) = self.src.get(i) else {
                self.offset = self.src.len();
                self.rd_offset = self.src.len();
                self.ch = EOF;
                break;
            };
            if b.is_ascii_alphanumeric() || b == b'_' {
                i += 1;
                continue;
            }
            self.rd_offset = i;
            if 0 < b && b < 0x80 {
                self.ch = i32::from(b);
                self.offset = self.rd_offset;
                self.rd_offset += 1;
                break;
            }
            self.next();
            while is_letter(self.ch) || is_digit(self.ch) {
                self.next();
            }
            break;
        }
        String::from_utf8_lossy(&self.src[offs..self.offset]).into_owned()
    }

    fn digits(&mut self, base: u32, invalid: &mut Option<usize>) -> u8 {
        let mut digsep = 0;
        if base <= 10 {
            let max = i32::from(b'0') + i32::try_from(base).unwrap_or(10);
            while is_decimal(self.ch) || self.ch == i32::from(b'_') {
                let mut ds = 1;
                if self.ch == i32::from(b'_') {
                    ds = 2;
                } else if self.ch >= max && invalid.is_none() {
                    *invalid = Some(self.offset);
                }
                digsep |= ds;
                self.next();
            }
        } else {
            while is_hex(self.ch) || self.ch == i32::from(b'_') {
                digsep |= if self.ch == i32::from(b'_') { 2 } else { 1 };
                self.next();
            }
        }
        digsep
    }

    fn scan_number(&mut self) -> (Token, String) {
        let offs = self.offset;
        let mut tok = Token::Illegal;
        let mut base = 10;
        let mut prefix = 0u8;
        let mut digsep = 0;
        let mut invalid = None;
        if self.ch != i32::from(b'.') {
            tok = Token::Int;
            if self.ch == i32::from(b'0') {
                self.next();
                match u8::try_from(lower(self.ch)).unwrap_or(0) {
                    b'x' => {
                        self.next();
                        (base, prefix) = (16, b'x');
                    }
                    b'o' => {
                        self.next();
                        (base, prefix) = (8, b'o');
                    }
                    b'b' => {
                        self.next();
                        (base, prefix) = (2, b'b');
                    }
                    _ => {
                        (base, prefix) = (8, b'0');
                        digsep = 1;
                    }
                }
            }
            digsep |= self.digits(base, &mut invalid);
        }
        if self.ch == i32::from(b'.') {
            tok = Token::Float;
            if prefix == b'o' || prefix == b'b' {
                self.error(
                    self.offset,
                    format!("invalid radix point in {}", litname(prefix)),
                );
            }
            self.next();
            digsep |= self.digits(base, &mut invalid);
        }
        if digsep & 1 == 0 {
            self.error(self.offset, format!("{} has no digits", litname(prefix)));
        }
        let e = lower(self.ch);
        if e == i32::from(b'e') || e == i32::from(b'p') {
            if e == i32::from(b'e') && prefix != 0 && prefix != b'0' {
                let msg = format!("{} exponent requires decimal mantissa", quote_rune(self.ch));
                self.error(self.offset, msg);
            } else if e == i32::from(b'p') && prefix != b'x' {
                let msg = format!(
                    "{} exponent requires hexadecimal mantissa",
                    quote_rune(self.ch)
                );
                self.error(self.offset, msg);
            }
            self.next();
            tok = Token::Float;
            if self.ch == i32::from(b'+') || self.ch == i32::from(b'-') {
                self.next();
            }
            let mut none = None;
            let ds = self.digits(10, &mut none);
            digsep |= ds;
            if ds & 1 == 0 {
                self.error(self.offset, "exponent has no digits");
            }
        } else if prefix == b'x' && tok == Token::Float {
            self.error(self.offset, "hexadecimal mantissa requires a 'p' exponent");
        }
        if self.ch == i32::from(b'i') {
            tok = Token::Imag;
            self.next();
        }
        let lit = String::from_utf8_lossy(&self.src[offs..self.offset]).into_owned();
        if tok == Token::Int
            && let Some(inv) = invalid
        {
            let msg = format!(
                "invalid digit {} in {}",
                quote_rune(i32::from(lit.as_bytes()[inv - offs])),
                litname(prefix)
            );
            self.error(inv, msg);
        }
        if digsep & 2 != 0
            && let Some(i) = invalid_sep(lit.as_bytes())
        {
            self.error(offs + i, "'_' must separate successive digits");
        }
        (tok, lit)
    }

    fn scan_escape(&mut self, quote: u8) -> bool {
        let offs = self.offset;
        let (mut n, base, max): (u32, u32, u32);
        let c = u8::try_from(self.ch).unwrap_or(0);
        match c {
            b'a' | b'b' | b'f' | b'n' | b'r' | b't' | b'v' | b'\\' => {
                self.next();
                return true;
            }
            _ if c == quote && self.ch >= 0 => {
                self.next();
                return true;
            }
            b'0'..=b'7' => (n, base, max) = (3, 8, 255),
            b'x' => {
                self.next();
                (n, base, max) = (2, 16, 255);
            }
            b'u' => {
                self.next();
                (n, base, max) = (4, 16, 0x0010_FFFF);
            }
            b'U' => {
                self.next();
                (n, base, max) = (8, 16, 0x0010_FFFF);
            }
            _ => {
                let msg = if self.ch < 0 {
                    "escape sequence not terminated"
                } else {
                    "unknown escape sequence"
                };
                self.error(offs, msg);
                return false;
            }
        }
        let mut x: u32 = 0;
        while n > 0 {
            let d = digit_val(self.ch);
            if d >= base {
                let msg = if self.ch < 0 {
                    "escape sequence not terminated".to_owned()
                } else {
                    format!("illegal character {} in escape sequence", format_u(self.ch))
                };
                self.error(self.offset, msg);
                return false;
            }
            x = x.wrapping_mul(base).wrapping_add(d);
            self.next();
            n -= 1;
        }
        if x > max || (0xD800..0xE000).contains(&x) {
            self.error(offs, "escape sequence is invalid Unicode code point");
            return false;
        }
        true
    }

    fn scan_rune(&mut self) -> String {
        let offs = self.offset - 1;
        let mut valid = true;
        let mut n = 0;
        loop {
            let ch = self.ch;
            if ch == i32::from(b'\n') || ch < 0 {
                if valid {
                    self.error(offs, "rune literal not terminated");
                    valid = false;
                }
                break;
            }
            self.next();
            if ch == i32::from(b'\'') {
                break;
            }
            n += 1;
            if ch == i32::from(b'\\') && !self.scan_escape(b'\'') {
                valid = false;
            }
        }
        if valid && n != 1 {
            self.error(offs, "illegal rune literal");
        }
        String::from_utf8_lossy(&self.src[offs..self.offset]).into_owned()
    }

    fn scan_string(&mut self) -> String {
        let offs = self.offset - 1;
        loop {
            let ch = self.ch;
            if ch == i32::from(b'\n') || ch < 0 {
                self.error(offs, "string literal not terminated");
                break;
            }
            self.next();
            if ch == i32::from(b'"') {
                break;
            }
            if ch == i32::from(b'\\') {
                self.scan_escape(b'"');
            }
        }
        String::from_utf8_lossy(&self.src[offs..self.offset]).into_owned()
    }

    fn scan_raw_string(&mut self) -> String {
        let offs = self.offset - 1;
        let mut has_cr = false;
        loop {
            let ch = self.ch;
            if ch < 0 {
                self.error(offs, "raw string literal not terminated");
                break;
            }
            self.next();
            if ch == i32::from(b'`') {
                break;
            }
            if ch == i32::from(b'\r') {
                has_cr = true;
            }
        }
        let mut lit = self.src[offs..self.offset].to_vec();
        if has_cr {
            lit = strip_cr(&lit, false);
        }
        String::from_utf8_lossy(&lit).into_owned()
    }

    fn skip_whitespace(&mut self) {
        while self.ch == i32::from(b' ')
            || self.ch == i32::from(b'\t')
            || (self.ch == i32::from(b'\n') && !self.insert_semi)
            || self.ch == i32::from(b'\r')
        {
            self.next();
        }
    }

    fn switch2(&mut self, tok0: Token, tok1: Token) -> Token {
        if self.ch == i32::from(b'=') {
            self.next();
            return tok1;
        }
        tok0
    }

    fn switch3(&mut self, tok0: Token, tok1: Token, ch2: u8, tok2: Token) -> Token {
        if self.ch == i32::from(b'=') {
            self.next();
            return tok1;
        }
        if self.ch == i32::from(ch2) {
            self.next();
            return tok2;
        }
        tok0
    }

    fn switch4(&mut self, tok0: Token, tok1: Token, ch2: u8, tok2: Token, tok3: Token) -> Token {
        if self.ch == i32::from(b'=') {
            self.next();
            return tok1;
        }
        if self.ch == i32::from(ch2) {
            self.next();
            if self.ch == i32::from(b'=') {
                self.next();
                return tok3;
            }
            return tok2;
        }
        tok0
    }

    /// `Scanner.End`: the position right after the last scanned token.
    pub(crate) fn end(&self) -> Pos {
        if self.end_pos_valid {
            return self.end_pos;
        }
        self.file.pos(self.offset)
    }

    /// `Scanner.Scan`.
    pub(crate) fn scan(&mut self) -> (Pos, Token, String) {
        loop {
            self.end_pos_valid = false;
            if self.nl_pos != token::NO_POS {
                let pos = self.nl_pos;
                self.end_pos = pos + 1;
                self.end_pos_valid = true;
                self.nl_pos = token::NO_POS;
                return (pos, Token::Semicolon, "\n".to_owned());
            }
            self.skip_whitespace();
            let pos = self.file.pos(self.offset);
            let mut insert_semi = false;
            let ch = self.ch;
            let tok;
            let mut lit = String::new();
            if is_letter(ch) {
                lit = self.scan_identifier();
                if lit.len() > 1 {
                    tok = token::lookup(&lit);
                    if matches!(
                        tok,
                        Token::Ident
                            | Token::Break
                            | Token::Continue
                            | Token::Fallthrough
                            | Token::Return
                    ) {
                        insert_semi = true;
                    }
                } else {
                    insert_semi = true;
                    tok = Token::Ident;
                }
            } else if is_decimal(ch)
                || (ch == i32::from(b'.') && is_decimal(i32::from(self.peek())))
            {
                insert_semi = true;
                (tok, lit) = self.scan_number();
            } else {
                self.next();
                let c = u8::try_from(ch).ok().filter(u8::is_ascii);
                tok = match c {
                    _ if ch == EOF => {
                        if self.insert_semi {
                            self.insert_semi = false;
                            return (pos, Token::Semicolon, "\n".to_owned());
                        }
                        Token::Eof
                    }
                    Some(b'\n') => {
                        self.insert_semi = false;
                        return (pos, Token::Semicolon, "\n".to_owned());
                    }
                    Some(b'"') => {
                        insert_semi = true;
                        lit = self.scan_string();
                        Token::String
                    }
                    Some(b'\'') => {
                        insert_semi = true;
                        lit = self.scan_rune();
                        Token::Char
                    }
                    Some(b'`') => {
                        insert_semi = true;
                        lit = self.scan_raw_string();
                        Token::String
                    }
                    Some(b':') => self.switch2(Token::Colon, Token::Define),
                    Some(b'.') => {
                        if self.ch == i32::from(b'.') && self.peek() == b'.' {
                            self.next();
                            self.next();
                            Token::Ellipsis
                        } else {
                            Token::Period
                        }
                    }
                    Some(b',') => Token::Comma,
                    Some(b';') => {
                        ";".clone_into(&mut lit);
                        Token::Semicolon
                    }
                    Some(b'(') => Token::Lparen,
                    Some(b')') => {
                        insert_semi = true;
                        Token::Rparen
                    }
                    Some(b'[') => Token::Lbrack,
                    Some(b']') => {
                        insert_semi = true;
                        Token::Rbrack
                    }
                    Some(b'{') => Token::Lbrace,
                    Some(b'}') => {
                        insert_semi = true;
                        Token::Rbrace
                    }
                    Some(b'+') => {
                        let t = self.switch3(Token::Add, Token::AddAssign, b'+', Token::Inc);
                        insert_semi = t == Token::Inc;
                        t
                    }
                    Some(b'-') => {
                        let t = self.switch3(Token::Sub, Token::SubAssign, b'-', Token::Dec);
                        insert_semi = t == Token::Dec;
                        t
                    }
                    Some(b'*') => self.switch2(Token::Mul, Token::MulAssign),
                    Some(b'/') => {
                        if self.ch == i32::from(b'/') || self.ch == i32::from(b'*') {
                            let (comment, nl_offset) = self.scan_comment();
                            if self.insert_semi && nl_offset != 0 {
                                self.nl_pos = self.file.pos(nl_offset);
                                self.insert_semi = false;
                            } else {
                                insert_semi = self.insert_semi;
                            }
                            if self.mode & SCAN_COMMENTS == 0 {
                                self.insert_semi = insert_semi;
                                continue;
                            }
                            lit = comment;
                            Token::Comment
                        } else {
                            self.switch2(Token::Quo, Token::QuoAssign)
                        }
                    }
                    Some(b'%') => self.switch2(Token::Rem, Token::RemAssign),
                    Some(b'^') => self.switch2(Token::Xor, Token::XorAssign),
                    Some(b'<') => {
                        if self.ch == i32::from(b'-') {
                            self.next();
                            Token::Arrow
                        } else {
                            self.switch4(Token::Lss, Token::Leq, b'<', Token::Shl, Token::ShlAssign)
                        }
                    }
                    Some(b'>') => {
                        self.switch4(Token::Gtr, Token::Geq, b'>', Token::Shr, Token::ShrAssign)
                    }
                    Some(b'=') => self.switch2(Token::Assign, Token::Eql),
                    Some(b'!') => self.switch2(Token::Not, Token::Neq),
                    Some(b'&') => {
                        if self.ch == i32::from(b'^') {
                            self.next();
                            self.switch2(Token::AndNot, Token::AndNotAssign)
                        } else {
                            self.switch3(Token::And, Token::AndAssign, b'&', Token::Land)
                        }
                    }
                    Some(b'|') => self.switch3(Token::Or, Token::OrAssign, b'|', Token::Lor),
                    Some(b'~') => Token::Tilde,
                    _ => {
                        if ch != BOM {
                            let offs = self.file.offset(pos);
                            if ch == 0x201C || ch == 0x201D {
                                let msg = format!(
                                    "curly quotation mark {} (use neutral '\"')",
                                    quote_rune(ch)
                                );
                                self.error(offs, msg);
                            } else {
                                self.error(offs, format!("illegal character {}", format_u(ch)));
                            }
                        }
                        insert_semi = self.insert_semi;
                        lit = as_char(ch).map_or_else(|| "\u{FFFD}".to_owned(), String::from);
                        Token::Illegal
                    }
                };
            }
            self.insert_semi = insert_semi;
            return (pos, tok, lit);
        }
    }
}

fn litname(prefix: u8) -> &'static str {
    match prefix {
        b'x' => "hexadecimal literal",
        b'o' | b'0' => "octal literal",
        b'b' => "binary literal",
        _ => "decimal literal",
    }
}

fn invalid_sep(x: &[u8]) -> Option<usize> {
    let mut x1 = b' ';
    let mut d = b'.';
    let mut i = 0;
    if x.len() >= 2 && x[0] == b'0' {
        x1 = x[1] | 0x20;
        if matches!(x1, b'x' | b'o' | b'b') {
            d = b'0';
            i = 2;
        }
    }
    while i < x.len() {
        let p = d;
        d = x[i];
        if d == b'_' {
            if p != b'0' {
                return Some(i);
            }
        } else if d.is_ascii_digit() || (x1 == b'x' && d.is_ascii_hexdigit()) {
            d = b'0';
        } else {
            if p == b'_' {
                return Some(i - 1);
            }
            d = b'.';
        }
        i += 1;
    }
    if d == b'_' {
        return Some(x.len() - 1);
    }
    None
}

fn strip_cr(b: &[u8], comment: bool) -> Vec<u8> {
    let mut c: Vec<u8> = Vec::with_capacity(b.len());
    for (j, &ch) in b.iter().enumerate() {
        if ch != b'\r'
            || (comment
                && c.len() > 2
                && c.last() == Some(&b'*')
                && j + 1 < b.len()
                && b[j + 1] == b'/')
        {
            c.push(ch);
        }
    }
    c
}

fn trailing_digits(text: &[u8]) -> (usize, u64, bool) {
    let Some(i) = text.iter().rposition(|&b| b == b':') else {
        return (0, 0, false);
    };
    let digits = &text[i + 1..];
    let n = std::str::from_utf8(digits).ok().and_then(parse_uint);
    (i + 1, n.unwrap_or(0), n.is_some())
}

/// `strconv.ParseUint(s, 10, 0)`: digits only, no sign, within 64 bits.
fn parse_uint(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{Scanner, Token};
    use crate::go::token::File;

    fn toks(src: &str) -> Vec<(Token, String)> {
        let mut s = Scanner::new(File::new("", src.len()), src.as_bytes(), 0);
        let mut out = Vec::new();
        loop {
            let (_, t, lit) = s.scan();
            if t == Token::Eof {
                return out;
            }
            out.push((t, lit));
        }
    }

    #[test]
    fn scans_like_go() {
        let t = toks("a.b<-chan 0x1p-2i\n'x' `r` /* c */ \"s\"");
        let kinds: Vec<Token> = t.iter().map(|t| t.0).collect();
        assert_eq!(
            kinds,
            [
                Token::Ident,
                Token::Period,
                Token::Ident,
                Token::Arrow,
                Token::Chan,
                Token::Imag,
                Token::Semicolon,
                Token::Char,
                Token::String,
                Token::String,
                Token::Semicolon,
            ]
        );
        assert_eq!(t[5].1, "0x1p-2i");
    }
}
