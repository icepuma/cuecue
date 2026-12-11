//! XML in the koala convention (`xml+koala:`), as CUE's `encoding/xml/koala` reads it.
//!
//! An element is a struct: its attributes are fields named `$name`, its text is the field
//! `$$`, and its child elements are fields named after them; repeated children become a list
//! at the place of the first. Text beside child elements must be whitespace. Names keep the
//! prefix they are written with (`p:b`), as koala maps Go's namespaces back to prefixes.
//!
//! The tokenizer covers what Go's `encoding/xml` reads in strict mode: elements, attributes,
//! character and entity references, CDATA, comments, processing instructions and `<!DOCTYPE>`.
//! Decoding stops at the end of the root element. Known gap: syntax errors are reported for
//! the common cases only, with Go's wording.

use cuecue_syntax::{FileId, Span};

use crate::data::{Builder, Data, NodeId};
use crate::error::{Error, Location};

/// Decodes an XML document into a single-field map holding its root element.
///
/// # Errors
///
/// XML syntax errors (`XML syntax error on line N: ...`) and koala's restrictions.
pub fn decode_koala(src: &str, file: FileId) -> Result<Data<'_>, Error> {
    let mut d = Dec {
        src: crate::strip_bom(src),
        pos: 0,
        file,
        elems: Vec::new(),
        stack: Vec::new(),
        text: None,
        root: None,
    };
    d.run()?;
    let Some(root) = d.root else {
        return Err(d.plain("XML document has no root element"));
    };
    let mut b = Builder::new(file);
    let name = b.string(d.elems[root].name.clone(), d.elems[root].span);
    let value = d.build(&mut b, root);
    let map = b.map(&[name, value], span(0, 0));
    b.document(map);
    Ok(b.finish())
}

fn span(start: usize, end: usize) -> Span {
    Span::new(
        u32::try_from(start).unwrap_or(u32::MAX),
        u32::try_from(end).unwrap_or(u32::MAX),
    )
}

enum Child {
    /// A `$name` attribute or the `$$` text.
    Value(String, String, Span),
    /// Elements of one name: one, or a list once repeated.
    Elems(String, Vec<usize>),
}

struct Elem {
    name: String,
    span: Span,
    fields: Vec<Child>,
    has_children: bool,
}

struct Dec<'s> {
    src: &'s str,
    pos: usize,
    file: FileId,
    elems: Vec<Elem>,
    /// Open elements: index and raw name.
    stack: Vec<(usize, &'s str)>,
    /// Pending text of the current element: start offset and content.
    text: Option<(usize, String)>,
    root: Option<usize>,
}

fn is_name_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == ':'
}

fn is_name(c: char) -> bool {
    is_name_start(c) || c.is_numeric() || matches!(c, '-' | '.' | '\u{b7}')
}

impl<'s> Dec<'s> {
    fn plain(&self, msg: &str) -> Error {
        Error {
            file: self.file,
            span: None,
            message: msg.into(),
            location: Location::Span,
            context: None,
        }
    }

    fn syntax(&self, msg: &str) -> Error {
        let line = self.src[..self.pos.min(self.src.len())]
            .bytes()
            .filter(|&b| b == b'\n')
            .count()
            + 1;
        self.plain(&format!("XML syntax error on line {line}: {msg}"))
    }

    fn rest(&self) -> &'s str {
        &self.src[self.pos..]
    }

    fn eat(&mut self, s: &str) -> bool {
        if self.rest().starts_with(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }

    /// Skips to after `end`, or fails with an unexpected EOF.
    fn skip_past(&mut self, end: &str) -> Result<&'s str, Error> {
        let Some(i) = self.rest().find(end) else {
            self.pos = self.src.len();
            return Err(self.syntax("unexpected EOF"));
        };
        let body = &self.rest()[..i];
        self.pos += i + end.len();
        Ok(body)
    }

    fn space(&mut self) {
        let n = self.rest().len()
            - self
                .rest()
                .trim_start_matches([' ', '\t', '\r', '\n'])
                .len();
        self.pos += n;
    }

    fn name(&mut self) -> Option<&'s str> {
        let r = self.rest();
        let mut cs = r.char_indices();
        match cs.next() {
            Some((_, c)) if is_name_start(c) => {}
            _ => return None,
        }
        let end = cs.find(|&(_, c)| !is_name(c)).map_or(r.len(), |(i, _)| i);
        self.pos += end;
        Some(&r[..end])
    }

    fn run(&mut self) -> Result<(), Error> {
        loop {
            if self.root.is_some() && self.stack.is_empty() {
                return Ok(());
            }
            if self.pos >= self.src.len() {
                if self.stack.is_empty() {
                    return Ok(());
                }
                return Err(self.syntax("unexpected EOF"));
            }
            let start = self.pos;
            if self.eat("<!--") {
                self.skip_past("-->")?;
            } else if self.eat("<![CDATA[") {
                let body = self.skip_past("]]>")?;
                self.char_data(start, body.replace("\r\n", "\n").replace('\r', "\n"))?;
            } else if self.eat("<?") {
                self.skip_past("?>")?;
            } else if self.eat("<!") {
                self.doctype()?;
            } else if self.eat("</") {
                self.end_element()?;
            } else if self.eat("<") {
                self.start_element(start)?;
            } else {
                let i = self.rest().find('<').unwrap_or(self.rest().len());
                let raw = &self.rest()[..i];
                let text = self.unescape(raw)?;
                self.pos += i;
                self.char_data(start, text)?;
            }
        }
    }

    fn doctype(&mut self) -> Result<(), Error> {
        let mut depth = 1;
        let mut quote = None;
        for (i, c) in self.rest().char_indices() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (None, '"' | '\'') => quote = Some(c),
                (None, '<') => depth += 1,
                (None, '>') => {
                    depth -= 1;
                    if depth == 0 {
                        self.pos += i + 1;
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        self.pos = self.src.len();
        Err(self.syntax("unexpected EOF"))
    }

    fn unescape(&self, raw: &str) -> Result<String, Error> {
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(i) = rest.find(['&', '\r']) {
            out.push_str(&rest[..i]);
            if rest[i..].starts_with('\r') {
                out.push('\n');
                rest = rest[i + 1..].strip_prefix('\n').unwrap_or(&rest[i + 1..]);
                continue;
            }
            let after = &rest[i + 1..];
            let Some(semi) = after.find(';') else {
                return Err(self.syntax("invalid character entity & (no semicolon)"));
            };
            let ent = &after[..semi];
            let c = match ent {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "apos" => Some('\''),
                "quot" => Some('"'),
                _ => ent.strip_prefix('#').and_then(|n| {
                    let v = match n.strip_prefix('x') {
                        Some(h) => u32::from_str_radix(h, 16).ok(),
                        None => n.parse().ok(),
                    };
                    v.and_then(char::from_u32)
                }),
            };
            let Some(c) = c else {
                return Err(self.syntax(&format!("invalid character entity &{ent};")));
            };
            out.push(c);
            rest = &after[semi + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn start_element(&mut self, start: usize) -> Result<(), Error> {
        let Some(name) = self.name() else {
            return Err(self.syntax("expected element name after <"));
        };
        let span = span(start, start);
        let mut fields = Vec::new();
        let empty = loop {
            self.space();
            if self.eat("/>") {
                break true;
            }
            if self.eat(">") {
                break false;
            }
            if self.pos >= self.src.len() {
                return Err(self.syntax("unexpected EOF"));
            }
            let Some(attr) = self.name() else {
                return Err(self.syntax("expected attribute name in element"));
            };
            self.space();
            if !self.eat("=") {
                return Err(self.syntax("attribute name without = in element"));
            }
            self.space();
            let Some(q @ ('"' | '\'')) = self.rest().chars().next() else {
                return Err(self.syntax("unquoted or missing attribute value in element"));
            };
            self.pos += 1;
            let Some(i) = self.rest().find(q) else {
                self.pos = self.src.len();
                return Err(self.syntax("unexpected EOF"));
            };
            let raw = &self.rest()[..i];
            if raw.contains('<') {
                return Err(self.syntax("unescaped < inside quoted string"));
            }
            let value = self.unescape(raw)?;
            self.pos += i + 1;
            fields.push(Child::Value(format!("${attr}"), value, span));
        };
        if let Some(&(parent, _)) = self.stack.last() {
            self.end_text(true)?;
            self.elems[parent].has_children = true;
        }
        let id = self.elems.len();
        self.elems.push(Elem {
            name: name.to_owned(),
            span,
            fields,
            has_children: false,
        });
        match self.stack.last() {
            None => self.root = Some(id),
            Some(&(parent, _)) => {
                let p = &mut self.elems[parent];
                let same = p.fields.iter_mut().find_map(|f| match f {
                    Child::Elems(n, ids) if *n == name => Some(ids),
                    _ => None,
                });
                match same {
                    Some(ids) => ids.push(id),
                    None => p.fields.push(Child::Elems(name.to_owned(), vec![id])),
                }
            }
        }
        self.stack.push((id, name));
        if empty {
            self.close()?;
        }
        Ok(())
    }

    fn end_element(&mut self) -> Result<(), Error> {
        let Some(name) = self.name() else {
            return Err(self.syntax("expected element name after </"));
        };
        self.space();
        if !self.eat(">") {
            return Err(self.syntax(&format!("invalid characters between </{name} and >")));
        }
        match self.stack.last() {
            None => Err(self.syntax(&format!("unexpected end element </{name}>"))),
            Some(&(_, open)) if open != name => {
                Err(self.syntax(&format!("element <{open}> closed by </{name}>")))
            }
            Some(_) => self.close(),
        }
    }

    fn close(&mut self) -> Result<(), Error> {
        let has_children = self
            .stack
            .last()
            .is_some_and(|&(id, _)| self.elems[id].has_children);
        self.end_text(has_children)?;
        self.stack.pop();
        Ok(())
    }

    fn char_data(&mut self, start: usize, text: String) -> Result<(), Error> {
        if self.stack.is_empty() {
            if text.trim().is_empty() {
                return Ok(());
            }
            return Err(self.plain("text content outside of an XML element is not supported"));
        }
        match &mut self.text {
            Some((_, t)) => t.push_str(&text),
            None => self.text = Some((start, text)),
        }
        Ok(())
    }

    /// koala's `endInnerText`.
    fn end_text(&mut self, has_children: bool) -> Result<(), Error> {
        let Some((start, text)) = self.text.take() else {
            return Ok(());
        };
        if has_children {
            if text.trim().is_empty() {
                return Ok(());
            }
            return Err(self.plain(
                "text content within an XML element that has sub-elements is not supported",
            ));
        }
        if let Some(&(id, _)) = self.stack.last() {
            let sp = span(start, start);
            self.elems[id]
                .fields
                .push(Child::Value("$$".into(), text.replace('\r', ""), sp));
        }
        Ok(())
    }

    fn build(&self, b: &mut Builder<'_>, id: usize) -> NodeId {
        let e = &self.elems[id];
        let mut entries = Vec::with_capacity(e.fields.len() * 2);
        for f in &e.fields {
            match f {
                Child::Value(k, v, sp) => {
                    entries.push(b.string(k.clone(), *sp));
                    entries.push(b.string(v.replace('\r', ""), *sp));
                }
                Child::Elems(k, ids) => {
                    let first = &self.elems[ids[0]];
                    entries.push(b.string(k.clone(), first.span));
                    let vals: Vec<NodeId> = ids.iter().map(|&c| self.build(b, c)).collect();
                    entries.push(if vals.len() == 1 {
                        vals[0]
                    } else {
                        b.list(&vals, first.span)
                    });
                }
            }
        }
        b.map(&entries, e.span)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn koala(s: &str) -> String {
        match decode_koala(s, FileId(0)) {
            Ok(d) => crate::json::encode(d.root().unwrap(), "", false),
            Err(e) => e.message,
        }
    }

    #[test]
    fn decodes_like_koala() {
        assert_eq!(
            koala(r#"<?xml version="1.0"?><a x="1" y="&lt;q"><b>1</b><c/><b>2</b></a> junk"#),
            r#"{"a":{"$x":"1","$y":"<q","b":[{"$$":"1"},{"$$":"2"}],"c":{}}}"#
        );
        assert_eq!(
            koala("<a>t<!-- c -->u<![CDATA[<v>]]></a>"),
            r#"{"a":{"$$":"tu<v>"}}"#
        );
        assert_eq!(koala("<a>  </a>"), r#"{"a":{"$$":"  "}}"#);
        assert_eq!(
            koala("<a>x<b/></a>"),
            "text content within an XML element that has sub-elements is not supported"
        );
        assert_eq!(koala(""), "XML document has no root element");
        assert_eq!(
            koala("<a>\n</b>"),
            "XML syntax error on line 2: element <a> closed by </b>"
        );
        assert_eq!(koala("<a>"), "XML syntax error on line 1: unexpected EOF");
    }
}
