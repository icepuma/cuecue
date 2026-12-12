//! A `.proto` parser for the subset CUE converts, after `github.com/emicklei/proto`, including
//! how it attaches comments: consecutive `//` lines merge into one comment, a declaration takes
//! the comment ending on the line before it as its doc, and a comment after `;` on the same line
//! is the inline comment of the element before it.

use std::fmt::Write as _;

/// A comment: its first line number and its text lines without the comment markers.
#[derive(Clone, Debug, Default)]
pub(super) struct Comment {
    pub(super) line: usize,
    pub(super) lines: Vec<String>,
    cstyle: bool,
}

impl Comment {
    fn has_text_on_line(&self, line: usize) -> bool {
        !self.lines.is_empty() && self.line <= line && line < self.line + self.lines.len()
    }
}

/// A constant: `Source` and quote of emicklei's `Literal`.
#[derive(Clone, Debug, Default)]
pub(super) struct Lit {
    pub(super) source: String,
    pub(super) quote: Option<char>,
}

impl Lit {
    /// `SourceRepresentation`.
    pub(super) fn repr(&self) -> String {
        match self.quote {
            Some(q) => format!("{q}{}{q}", self.source),
            None => self.source.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Opt {
    pub(super) name: String,
    pub(super) value: Lit,
    pub(super) doc: Option<Comment>,
    pub(super) inline: Option<Comment>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Field {
    pub(super) line: usize,
    pub(super) name: String,
    pub(super) typ: String,
    /// The key type of a map field.
    pub(super) key: Option<String>,
    pub(super) seq: i64,
    pub(super) repeated: bool,
    pub(super) options: Vec<Opt>,
    pub(super) doc: Option<Comment>,
    pub(super) inline: Option<Comment>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct EnumValue {
    pub(super) name: String,
    pub(super) value: i64,
    pub(super) doc: Option<Comment>,
    pub(super) inline: Option<Comment>,
}

#[derive(Clone, Debug)]
pub(super) enum Elem {
    Comment(Comment),
    Syntax,
    Package(String, Option<Comment>),
    Import(String),
    Option(Opt),
    Message(Message),
    Enum(Message),
    Value(EnumValue),
    Field(Field),
    Map(Field),
    Oneof(Message),
    /// `reserved`, `extensions`, `service`, `extend` and other ignored declarations.
    Other,
}

/// A message, enum or oneof: a name, its doc comment and its elements.
#[derive(Clone, Debug, Default)]
pub(super) struct Message {
    pub(super) name: String,
    pub(super) doc: Option<Comment>,
    pub(super) elems: Vec<Elem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Str(String, char),
    Num(String),
    Punct(char),
    Comment(String),
    Eof,
}

struct Token {
    tok: Tok,
    line: usize,
}

fn lex(src: &str) -> Result<Vec<Token>, String> {
    let b = src.as_bytes();
    let (mut i, mut line) = (0, 1);
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        let start_line = line;
        let start = i;
        if c == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let tok = if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            Tok::Comment(src[start..i].to_owned())
        } else if b[i..].starts_with(b"/*") {
            let Some(end) = src[i + 2..].find("*/") else {
                return Err(format!("{line}: comment not terminated"));
            };
            i += end + 4;
            line += src[start..i].matches('\n').count();
            Tok::Comment(src[start..i].to_owned())
        } else if c == b'"' || c == b'\'' {
            i += 1;
            while i < b.len() && b[i] != c {
                if b[i] == b'\\' {
                    i += 1;
                }
                if b.get(i) == Some(&b'\n') {
                    return Err(format!("{line}: literal not terminated"));
                }
                i += 1;
            }
            i += 1;
            Tok::Str(
                src[start + 1..(i - 1).max(start + 1)].to_owned(),
                char::from(c),
            )
        } else if c.is_ascii_alphabetic()
            || c == b'_'
            || c == b'.' && b.get(i + 1).is_some_and(|n| !n.is_ascii_digit())
        {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'.') {
                i += 1;
            }
            Tok::Ident(src[start..i].to_owned())
        } else if c.is_ascii_digit() || c == b'.' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                i += 1;
            }
            Tok::Num(src[start..i].to_owned())
        } else {
            i += src[i..].chars().next().map_or(1, char::len_utf8);
            Tok::Punct(src[start..i].chars().next().unwrap_or(' '))
        };
        out.push(Token {
            tok,
            line: start_line,
        });
    }
    out.push(Token {
        tok: Tok::Eof,
        line,
    });
    Ok(out)
}

fn new_comment(text: &str, line: usize) -> Comment {
    let cstyle = text.starts_with("/*");
    let lines = if cstyle {
        let t = text
            .trim_start_matches(['/', '*'])
            .trim_end_matches(['*', '/']);
        t.split('\n').map(str::to_owned).collect()
    } else {
        vec![text.trim_start_matches('/').to_owned()]
    };
    Comment {
        line,
        lines,
        cstyle,
    }
}

/// `mergeOrReturnComment` and the addition of an unmerged comment.
fn add_comment(elems: &mut Vec<Elem>, c: Comment) {
    if let Some(Elem::Comment(last)) = elems.last_mut()
        && !last.cstyle
        && last.has_text_on_line(c.line.wrapping_sub(1))
    {
        last.lines.extend(c.lines);
        last.cstyle |= c.cstyle;
        return;
    }
    elems.push(Elem::Comment(c));
}

/// `takeLastCommentIfEndsOnLine`.
fn take_doc(elems: &mut Vec<Elem>, line: usize) -> Option<Comment> {
    if let Some(Elem::Comment(c)) = elems.last()
        && c.has_text_on_line(line)
    {
        let Some(Elem::Comment(c)) = elems.pop() else {
            return None;
        };
        return Some(c);
    }
    None
}

struct P {
    toks: Vec<Token>,
    pos: usize,
}

type R<T> = Result<T, String>;

impl P {
    fn peek(&self) -> &Token {
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }

    fn next(&mut self) -> &Token {
        let i = self.pos.min(self.toks.len() - 1);
        self.pos += 1;
        &self.toks[i]
    }

    fn line(&self) -> usize {
        self.peek().line
    }

    fn unexpected<T>(&self, what: &str) -> R<T> {
        let t = self.peek();
        let found = match &t.tok {
            Tok::Ident(s) | Tok::Num(s) | Tok::Comment(s) => s.clone(),
            Tok::Str(s, q) => format!("{q}{s}{q}"),
            Tok::Punct(c) => c.to_string(),
            Tok::Eof => String::new(),
        };
        Err(format!("{}: found {found:?} but expected [{what}]", t.line))
    }

    fn is_punct(&self, c: char) -> bool {
        self.peek().tok == Tok::Punct(c)
    }

    fn expect(&mut self, c: char, what: &str) -> R<()> {
        if !self.is_punct(c) {
            return self.unexpected(what);
        }
        self.pos += 1;
        Ok(())
    }

    fn ident(&mut self, what: &str) -> R<String> {
        match &self.peek().tok {
            Tok::Ident(s) => {
                let s = s.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => self.unexpected(what),
        }
    }

    /// Comments before the next token, as one inline comment (`consumeFieldComments`).
    fn comments(&mut self, into: &mut Option<Comment>) {
        while let Tok::Comment(text) = &self.peek().tok {
            let c = new_comment(text, self.peek().line);
            self.pos += 1;
            match into {
                Some(x) => x.lines.extend(c.lines),
                None => *into = Some(c),
            }
        }
    }

    /// `maybeScanInlineComment` after a `;` on `line`.
    fn inline(&mut self, elems: &mut [Elem], line: usize) {
        let t = self.peek();
        if let Tok::Comment(text) = &t.tok
            && t.line == line
            && let Some(last) = elems.last_mut()
        {
            let c = new_comment(text, t.line);
            let slot = match last {
                Elem::Field(f) | Elem::Map(f) => &mut f.inline,
                Elem::Value(v) => &mut v.inline,
                Elem::Option(o) => &mut o.inline,
                _ => return,
            };
            *slot = Some(c);
            self.pos += 1;
        }
    }

    fn literal(&mut self) -> R<Lit> {
        let mut neg = false;
        if self.is_punct('-') {
            self.pos += 1;
            neg = true;
        }
        let mut lit = match self.next().tok.clone() {
            Tok::Str(s, q) => {
                let mut source = s;
                while let Tok::Str(more, _) = &self.peek().tok {
                    source.push_str(more);
                    self.pos += 1;
                }
                Lit {
                    source,
                    quote: Some(q),
                }
            }
            Tok::Ident(s) | Tok::Num(s) => Lit {
                source: s,
                quote: None,
            },
            Tok::Punct('{') => {
                self.skip_block('{', '}')?;
                Lit::default()
            }
            Tok::Punct('[') => {
                self.skip_block('[', ']')?;
                Lit::default()
            }
            _ => {
                self.pos -= 1;
                return self.unexpected("constant");
            }
        };
        if neg {
            lit.source.insert(0, '-');
        }
        Ok(lit)
    }

    /// Skips to after the `close` matching an already consumed `open`.
    fn skip_block(&mut self, open: char, close: char) -> R<()> {
        let mut depth = 1;
        while depth > 0 {
            match self.next().tok {
                Tok::Punct(c) if c == open => depth += 1,
                Tok::Punct(c) if c == close => depth -= 1,
                Tok::Eof => return self.unexpected(&close.to_string()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Skips a declaration up to its `;` or its `{ ... }` block.
    fn skip_decl(&mut self) -> R<()> {
        loop {
            match self.next().tok {
                Tok::Punct(';') => return Ok(()),
                Tok::Punct('{') => return self.skip_block('{', '}'),
                Tok::Eof => return self.unexpected(";"),
                _ => {}
            }
        }
    }

    fn option(&mut self, doc: Option<Comment>) -> R<Opt> {
        let mut o = Opt {
            doc,
            ..Opt::default()
        };
        self.comments(&mut o.doc);
        loop {
            match &self.peek().tok {
                Tok::Ident(s) => {
                    o.name.push_str(s);
                    self.pos += 1;
                }
                Tok::Punct('(') => {
                    self.pos += 1;
                    let id = self.ident("option name")?;
                    self.expect(')', "option full identifier closing )")?;
                    let _ = write!(o.name, "({id})");
                }
                _ => break,
            }
        }
        self.expect('=', "option value assignment =")?;
        o.value = self.literal()?;
        self.comments(&mut o.doc);
        Ok(o)
    }

    /// `parseFieldAfterType`: `name = number [ "[" options "]" ]`.
    fn field_rest(&mut self, f: &mut Field) -> R<()> {
        self.comments(&mut f.inline);
        f.name = self.ident("field identifier")?;
        self.comments(&mut f.inline);
        self.expect('=', "field =")?;
        self.comments(&mut f.inline);
        let n = self.literal()?;
        f.seq = parse_int(&n.source)
            .ok_or_else(|| format!("{}: invalid field sequence number", f.line))?;
        self.comments(&mut f.inline);
        if self.is_punct('[') {
            self.pos += 1;
            loop {
                f.options.push(self.option(None)?);
                match self.next().tok {
                    Tok::Punct(']') => break,
                    Tok::Punct(',') => {}
                    _ => {
                        self.pos -= 1;
                        return self.unexpected("option ,");
                    }
                }
            }
        }
        Ok(())
    }

    fn field(&mut self, doc: Option<Comment>) -> R<Field> {
        let mut f = Field {
            line: self.line(),
            doc,
            ..Field::default()
        };
        loop {
            let t = self.ident("field type")?;
            match t.as_str() {
                "repeated" => f.repeated = true,
                "optional" | "required" => {}
                _ => {
                    f.typ = t;
                    break;
                }
            }
        }
        self.field_rest(&mut f)?;
        Ok(f)
    }

    fn map_field(&mut self, doc: Option<Comment>) -> R<Field> {
        let mut f = Field {
            line: self.line(),
            doc,
            ..Field::default()
        };
        self.pos += 1; // map
        self.expect('<', "map keyType <")?;
        f.key = Some(self.ident("map identifier")?);
        self.expect(',', "map type separator ,")?;
        f.typ = self.ident("map valueType identifier")?;
        self.expect('>', "map valueType >")?;
        self.field_rest(&mut f)?;
        Ok(f)
    }

    /// The name and `{` of a message, enum or oneof.
    fn head(&mut self, doc: Option<Comment>, what: &str) -> R<Message> {
        self.pos += 1; // keyword
        let name = self.ident(&format!("{what} identifier"))?;
        let mut m = Message {
            name,
            doc,
            elems: Vec::new(),
        };
        while let Tok::Comment(text) = &self.peek().tok {
            add_comment(&mut m.elems, new_comment(text, self.peek().line));
            self.pos += 1;
        }
        self.expect('{', &format!("{what} opening {{"))?;
        Ok(m)
    }

    /// The elements of a message, oneof or file (`file`: top level), up to `}` or EOF.
    fn body(&mut self, elems: &mut Vec<Elem>, kind: &str) -> R<()> {
        loop {
            let line = self.line();
            let word = match &self.peek().tok {
                Tok::Comment(text) => {
                    add_comment(elems, new_comment(text, line));
                    self.pos += 1;
                    continue;
                }
                Tok::Punct('}') if kind != "file" => {
                    self.pos += 1;
                    return Ok(());
                }
                Tok::Eof => {
                    if kind == "file" {
                        return Ok(());
                    }
                    return self.unexpected(&format!("{kind} closing }}"));
                }
                Tok::Punct(';') => {
                    self.pos += 1;
                    self.inline(elems, line);
                    continue;
                }
                Tok::Ident(w) => w.clone(),
                _ => return self.unexpected(&format!("{kind} element")),
            };
            let doc = take_doc(elems, line.wrapping_sub(1));
            let e = match (kind, word.as_str()) {
                (_, "option") => {
                    self.pos += 1;
                    Elem::Option(self.option(doc)?)
                }
                (_, "message") => {
                    let mut m = self.head(doc, "message")?;
                    self.body(&mut m.elems, "message")?;
                    Elem::Message(m)
                }
                (_, "enum") if kind != "oneof" => {
                    let mut m = self.head(doc, "enum")?;
                    self.enum_body(&mut m.elems)?;
                    Elem::Enum(m)
                }
                ("file", "syntax" | "edition") => {
                    self.pos += 1;
                    self.expect('=', "=")?;
                    self.literal()?;
                    Elem::Syntax
                }
                ("file", "package") => {
                    self.pos += 1;
                    Elem::Package(self.ident("package identifier")?, doc)
                }
                ("file", "import") => {
                    self.pos += 1;
                    if let Tok::Ident(w) = &self.peek().tok
                        && (w == "public" || w == "weak")
                    {
                        self.pos += 1;
                    }
                    Elem::Import(self.literal()?.source)
                }
                ("file", "service" | "extend")
                | ("message", "reserved" | "extensions" | "extend") => {
                    self.skip_decl()?;
                    Elem::Other
                }
                ("message", "oneof") => {
                    let mut m = self.head(doc, "oneof")?;
                    self.body(&mut m.elems, "oneof")?;
                    Elem::Oneof(m)
                }
                ("message", "map")
                    if self
                        .toks
                        .get(self.pos + 1)
                        .is_some_and(|t| t.tok == Tok::Punct('<')) =>
                {
                    Elem::Map(self.map_field(doc)?)
                }
                ("message" | "oneof", _) => Elem::Field(self.field(doc)?),
                _ => return self.unexpected(&format!("{kind} element")),
            };
            elems.push(e);
        }
    }

    fn enum_body(&mut self, elems: &mut Vec<Elem>) -> R<()> {
        loop {
            let line = self.line();
            match &self.peek().tok {
                Tok::Comment(text) => {
                    add_comment(elems, new_comment(text, line));
                    self.pos += 1;
                }
                Tok::Punct('}') => {
                    self.pos += 1;
                    return Ok(());
                }
                Tok::Punct(';') => {
                    self.pos += 1;
                    self.inline(elems, line);
                }
                Tok::Ident(w) if w == "option" => {
                    let doc = take_doc(elems, line);
                    self.pos += 1;
                    let o = self.option(doc)?;
                    elems.push(Elem::Option(o));
                }
                Tok::Ident(w) if w == "reserved" => {
                    take_doc(elems, line.wrapping_sub(1));
                    self.skip_decl()?;
                    elems.push(Elem::Other);
                }
                Tok::Ident(_) => {
                    let doc = take_doc(elems, line.wrapping_sub(1));
                    let name = self.ident("enum field")?;
                    let mut v = EnumValue {
                        name,
                        doc,
                        ..EnumValue::default()
                    };
                    self.expect('=', "enum field =")?;
                    let n = self.literal()?;
                    v.value = parse_int(&n.source)
                        .ok_or_else(|| format!("{line}: invalid enum value"))?;
                    if self.is_punct('[') {
                        self.pos += 1;
                        self.skip_block('[', ']')?;
                    }
                    elems.push(Elem::Value(v));
                }
                _ => return self.unexpected("enum closing }"),
            }
        }
    }
}

fn parse_int(s: &str) -> Option<i64> {
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let v = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i64::from_str_radix(h, 16).ok()?
    } else if s.len() > 1 && s.starts_with('0') {
        i64::from_str_radix(&s[1..], 8).ok()?
    } else {
        s.parse().ok()?
    };
    Some(if neg { -v } else { v })
}

/// Parses a `.proto` file into its top-level elements.
pub(super) fn parse(src: &str) -> Result<Vec<Elem>, String> {
    let mut p = P {
        toks: lex(src)?,
        pos: 0,
    };
    let mut elems = Vec::new();
    p.body(&mut elems, "file")?;
    Ok(elems)
}

#[cfg(test)]
mod tests {
    use super::{Elem, parse};

    #[test]
    fn comments_attach() {
        let src =
            "// a\n// b\nmessage M {\n  int32 x = 1; // x\n\n  // c\n  map<string, M> m = 2;\n}\n";
        let elems = parse(src).unwrap();
        let [Elem::Message(m)] = elems.as_slice() else {
            panic!("{elems:?}")
        };
        assert_eq!(m.doc.as_ref().unwrap().lines, [" a", " b"]);
        let [Elem::Field(x), Elem::Map(mf)] = m.elems.as_slice() else {
            panic!("{:?}", m.elems)
        };
        assert_eq!(x.inline.as_ref().unwrap().lines, [" x"]);
        assert_eq!(mf.doc.as_ref().unwrap().lines, [" c"]);
        assert_eq!(mf.key.as_deref(), Some("string"));
    }
}
