//! `encoding/csv`: Go's `csv.Reader` (defaults: `,`, no comments, strict quotes, all records the
//! length of the first) and `csv.Writer` (`,`, `\n` line endings).

use crate::StdError;
use std::borrow::Cow;

/// `Decode(r)`: all records of `input`.
pub fn decode(input: &[u8]) -> Result<Vec<Vec<String>>, StdError> {
    let mut r = Reader {
        rest: input,
        num_line: 0,
        fields_per_record: None,
    };
    let mut records = Vec::new();
    while let Some(rec) = r.read_record()? {
        records.push(rec);
    }
    Ok(records)
}

/// `Encode(x)`: `rows` are the cells already turned into text (strings as-is, other values as
/// their JSON encoding).
pub fn encode<R, F>(rows: R) -> String
where
    R: IntoIterator,
    R::Item: IntoIterator<Item = F>,
    F: AsRef<str>,
{
    let mut out = String::new();
    for row in rows {
        for (n, field) in row.into_iter().enumerate() {
            let field = field.as_ref();
            if n > 0 {
                out.push(',');
            }
            if !needs_quotes(field) {
                out.push_str(field);
                continue;
            }
            out.push('"');
            for c in field.chars() {
                if c == '"' {
                    out.push('"');
                }
                out.push(c);
            }
            out.push('"');
        }
        out.push('\n');
    }
    out
}

fn needs_quotes(field: &str) -> bool {
    field == r"\."
        || field
            .bytes()
            .any(|c| matches!(c, b'\n' | b'\r' | b'"' | b','))
        || field.chars().next().is_some_and(char::is_whitespace)
}

struct Reader<'a> {
    rest: &'a [u8],
    num_line: usize,
    fields_per_record: Option<usize>,
}

#[derive(Clone, Copy)]
enum Kind {
    BareQuote,
    Quote,
}

fn parse_error(start: usize, line: usize, col: usize, kind: Kind) -> StdError {
    let msg = match kind {
        Kind::BareQuote => "bare \" in non-quoted-field",
        Kind::Quote => "extraneous or missing \" in quoted-field",
    };
    if start == line {
        StdError::new(format!("parse error on line {line}, column {col}: {msg}"))
    } else {
        StdError::new(format!(
            "record on line {start}; parse error on line {line}, column {col}: {msg}"
        ))
    }
}

fn len_nl(b: &[u8]) -> usize {
    usize::from(b.last() == Some(&b'\n'))
}

impl<'a> Reader<'a> {
    /// Go's `readLine`: the next line incl. its `\n` (with `\r\n` folded to `\n` and a final `\r`
    /// dropped), or `None` at EOF.
    fn read_line(&mut self) -> Option<Cow<'a, [u8]>> {
        if self.rest.is_empty() {
            return None;
        }
        let end = self
            .rest
            .iter()
            .position(|&c| c == b'\n')
            .map_or(self.rest.len(), |i| i + 1);
        let (mut line, rest) = self.rest.split_at(end);
        self.rest = rest;
        self.num_line += 1;
        if rest.is_empty() && line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        let n = line.len();
        if n >= 2 && line[n - 2] == b'\r' && line[n - 1] == b'\n' {
            let mut v = line[..n - 2].to_vec();
            v.push(b'\n');
            return Some(v.into());
        }
        Some(line.into())
    }

    fn read_record(&mut self) -> Result<Option<Vec<String>>, StdError> {
        let line = loop {
            match self.read_line() {
                None => return Ok(None),
                Some(l) if l.len() == len_nl(&l) => {}
                Some(l) => break l,
            }
        };
        let mut cur = Cursor {
            rec_line: self.num_line,
            line,
            pos: 0,
            line_no: self.num_line,
            col: 1,
        };
        let mut fields = Vec::new();
        loop {
            let more = if cur.rest().first() == Some(&b'"') {
                self.quoted_field(&mut cur, &mut fields)?
            } else {
                self.bare_field(&mut cur, &mut fields)?
            };
            if !more {
                break;
            }
        }
        match self.fields_per_record {
            None => self.fields_per_record = Some(fields.len()),
            Some(n) if n != fields.len() => {
                return Err(StdError::new(format!(
                    "record on line {}: wrong number of fields",
                    cur.rec_line
                )));
            }
            Some(_) => {}
        }
        Ok(Some(fields))
    }

    /// An unquoted field; returns whether another field follows.
    fn bare_field(&self, cur: &mut Cursor<'a>, fields: &mut Vec<String>) -> Result<bool, StdError> {
        let rest = cur.rest();
        let comma = rest.iter().position(|&c| c == b',');
        let field = match comma {
            Some(i) => &rest[..i],
            None => &rest[..rest.len() - len_nl(rest)],
        };
        if let Some(j) = field.iter().position(|&c| c == b'"') {
            return Err(parse_error(
                cur.rec_line,
                self.num_line,
                cur.col + j,
                Kind::BareQuote,
            ));
        }
        fields.push(String::from_utf8_lossy(field).into_owned());
        let Some(i) = comma else { return Ok(false) };
        cur.pos += i + 1;
        cur.col += i + 1;
        Ok(true)
    }

    /// A quoted field, possibly spanning lines; returns whether another field follows.
    fn quoted_field(
        &mut self,
        cur: &mut Cursor<'a>,
        fields: &mut Vec<String>,
    ) -> Result<bool, StdError> {
        cur.pos += 1;
        cur.col += 1;
        let mut buf = Vec::new();
        loop {
            let rest = cur.rest();
            if let Some(i) = rest.iter().position(|&c| c == b'"') {
                buf.extend_from_slice(&rest[..i]);
                cur.pos += i + 1;
                cur.col += i + 1;
                let after = cur.rest();
                let more = match after.first() {
                    Some(b'"') => {
                        buf.push(b'"');
                        cur.pos += 1;
                        cur.col += 1;
                        continue;
                    }
                    Some(b',') => true,
                    _ if len_nl(after) == after.len() => false,
                    _ => {
                        return Err(parse_error(
                            cur.rec_line,
                            self.num_line,
                            cur.col - 1,
                            Kind::Quote,
                        ));
                    }
                };
                if more {
                    cur.pos += 1;
                    cur.col += 1;
                }
                fields.push(String::from_utf8_lossy(&buf).into_owned());
                return Ok(more);
            }
            if rest.is_empty() {
                return Err(parse_error(cur.rec_line, cur.line_no, cur.col, Kind::Quote));
            }
            buf.extend_from_slice(rest);
            cur.col += rest.len();
            cur.line = self.read_line().unwrap_or_default();
            cur.pos = 0;
            if !cur.line.is_empty() {
                cur.line_no += 1;
                cur.col = 1;
            }
        }
    }
}

/// The parse position within a record.
struct Cursor<'a> {
    rec_line: usize,
    line: Cow<'a, [u8]>,
    pos: usize,
    line_no: usize,
    col: usize,
}

impl Cursor<'_> {
    fn rest(&self) -> &[u8] {
        &self.line[self.pos..]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let rows = decode(b"a,\"b\"\"c\",d\r\n\n1,\"x\ny\",3\n").expect("ok");
        assert_eq!(rows, [["a", "b\"c", "d"], ["1", "x\ny", "3"]]);
        assert_eq!(encode(&rows), "a,\"b\"\"c\",d\n1,\"x\ny\",3\n");
        assert_eq!(
            decode(b"a,b\nc\n").expect_err("error").message(),
            "record on line 2: wrong number of fields"
        );
    }
}
