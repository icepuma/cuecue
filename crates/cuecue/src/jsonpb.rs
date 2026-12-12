//! Go's `encoding/protobuf/jsonpb` decoder: data read with the protobuf JSON interpretation
//! (`pb:`, `json+pb:`, `yaml+pb:`) is rewritten against a schema before it becomes a value.
//! Strings become numbers or enum integers where the schema wants a number, base64 strings
//! become bytes, integers become enum strings, and `null` becomes the schema's default or the
//! zero value of its type.

use cuecue_encoding::{Kind as DataKind, NodeRef};
use cuecue_eval::{Kind, Literal, Op};

use crate::context::{Context, Value};
use crate::data::{Text, is_ident, quote, quote_bytes};
use crate::error::Diagnostic;

/// A decoded data node as Go's AST of the decoded file, rewritten in place.
pub(crate) struct Node<'d, 'a> {
    /// The source offset of the node in its data file.
    at: u32,
    x: X<'d, 'a>,
}

enum X<'d, 'a> {
    /// A value no rewrite applies to (bool, float, YAML's empty document), as decoded.
    Orig(NodeRef<'d, 'a>),
    Null,
    /// A double-quoted string literal.
    Str(String),
    /// A bytes literal.
    Bytes(Vec<u8>),
    /// An integer literal, as written.
    Int(String),
    /// A float literal, as written.
    Float(String),
    /// CUE syntax of a schema default.
    Raw(String),
    List(Vec<Node<'d, 'a>>),
    Map(Vec<(NodeRef<'d, 'a>, Node<'d, 'a>)>),
}

impl<'d, 'a> Node<'d, 'a> {
    pub(crate) fn new(n: NodeRef<'d, 'a>) -> Self {
        let x = match n.kind() {
            DataKind::Null => X::Null,
            DataKind::String(s) | DataKind::DateTime(s, _) => X::Str(s.to_string()),
            DataKind::Bytes(b) => X::Bytes(b.to_vec()),
            DataKind::Int(s) => X::Int(s.to_string()),
            DataKind::List(_) => X::List(n.items().map(Node::new).collect()),
            DataKind::Map(_) => X::Map(n.entries().map(|(k, v)| (k, Node::new(v))).collect()),
            _ => X::Orig(n),
        };
        Node {
            at: n.span().start,
            x,
        }
    }

    /// Appends the node as CUE text.
    pub(crate) fn render(&self, t: &mut Text) {
        let o = t.off();
        t.map.push((o, self.at));
        match &self.x {
            X::Orig(n) => t.value(*n),
            X::Null => t.text.push_str("null"),
            X::Str(s) => quote(&mut t.text, s, '"'),
            X::Bytes(b) => quote_bytes(&mut t.text, b),
            X::Int(s) | X::Float(s) | X::Raw(s) => t.text.push_str(s),
            X::List(xs) => {
                t.text.push('[');
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        t.text.push_str(", ");
                    }
                    x.render(t);
                }
                t.text.push(']');
            }
            X::Map(es) => {
                t.text.push('{');
                for (i, (k, v)) in es.iter().enumerate() {
                    if i > 0 {
                        t.text.push_str(", ");
                    }
                    let o = t.off();
                    t.map.push((o, k.span().start));
                    quote(&mut t.text, k.as_str().unwrap_or_default(), '"');
                    t.text.push_str(": ");
                    v.render(t);
                }
                t.text.push('}');
            }
        }
    }
}

/// Go's `jsonpb` rewriter; errors are collected in `errs` (data file `file`).
pub(crate) struct Rewriter<'c> {
    pub ctx: &'c mut Context,
    pub file: u32,
    pub errs: Vec<Diagnostic>,
}

impl Rewriter<'_> {
    /// Go's `Decoder.RewriteFile`: the fields of a document that is a struct.
    pub(crate) fn rewrite_file(&mut self, schema: Value, path: &str, doc: &mut Node<'_, '_>) {
        if let X::Map(es) = &mut doc.x {
            self.rewrite_decls(schema, path, es);
        }
    }

    fn rewrite_decls(
        &mut self,
        schema: Value,
        path: &str,
        es: &mut [(NodeRef<'_, '_>, Node<'_, '_>)],
    ) {
        for (k, v) in es {
            let Some(name) = k.as_str() else { continue };
            let sel = selector(name);
            let found = match regular_field(self.ctx, schema, name) {
                Some(x) => Some((x, sel)),
                // `schema.Template()(sel.String())`: the label as a selector, quoted if need be.
                None => self
                    .ctx
                    .rt
                    .template_field(schema.0, &sel)
                    .map(|x| (Value(x), selector(&sel))),
            };
            let Some((x, seg)) = found else { continue };
            let p = join(path, &seg);
            self.rewrite(x, &p, v);
        }
    }

    fn rewrite(&mut self, schema: Value, path: &str, node: &mut Node<'_, '_>) {
        match &mut node.x {
            X::Null => {
                if self.ctx.incomplete_kind(schema).bits() & Kind::NULL.bits() == 0 {
                    let d = self.ctx.default(schema).unwrap_or(schema);
                    if let Some(s) = self.concrete_syntax(d) {
                        node.x = X::Raw(s);
                        return;
                    }
                    if !self.is_concrete(d)
                        && let Some(z) = zero_value(self.ctx.incomplete_kind(schema))
                    {
                        node.x = z;
                        return;
                    }
                }
            }
            X::Map(es) => {
                self.rewrite_decls(schema, path, es);
                return;
            }
            X::List(xs) => {
                let fixed: Vec<Value> = if self.ctx.list_info(schema).is_some() {
                    self.ctx
                        .fields(schema)
                        .into_iter()
                        .map(|f| f.value)
                        .collect()
                } else {
                    Vec::new()
                };
                let elem = self.ctx.any_element(schema);
                for (i, x) in xs.iter_mut().enumerate() {
                    let (v, p) = match fixed.get(i) {
                        Some(v) => (*v, format!("{path}[{i}]")),
                        None => match elem {
                            Some(v) => (v, join(path, "[_]")),
                            None => break,
                        },
                    };
                    self.rewrite(v, &p, x);
                }
                return;
            }
            _ => {}
        }
        let k = self.ctx.incomplete_kind(schema);
        if k == Kind::INT || k == Kind::FLOAT || k == Kind::NUMBER {
            let X::Str(s) = &node.x else { return };
            let s = s.clone();
            if let Ok(n) = cuecue_num::parse_literal(&s) {
                node.x = if n.is_int() { X::Int(s) } else { X::Float(s) };
            } else if let Some(i) = match_by_symbol(self.ctx, schema, &s) {
                node.x = X::Int(i.to_string());
            }
        } else if k == Kind::BYTES {
            let src = match &node.x {
                X::Str(s) => s.as_bytes(),
                X::Bytes(b) => b.as_slice(),
                _ => return,
            };
            match decode_base64(src) {
                Ok(b) => node.x = X::Bytes(b),
                Err(at) => self.error(
                    format!(
                        "{path}: failed to decode base64: illegal base64 data at input byte {at}"
                    ),
                    node.at,
                ),
            }
        } else if k == Kind::STRING {
            self.rewrite_enum(schema, path, node);
        }
    }

    /// Go's `rewrite` of an integer where the schema wants a string: an enum index.
    fn rewrite_enum(&mut self, schema: Value, path: &str, node: &mut Node<'_, '_>) {
        let X::Int(s) = &node.x else { return };
        let Ok(n) = cuecue_num::parse_literal(s) else {
            return;
        };
        if !n.is_int() {
            return;
        }
        let Some(enum_) = n.to_int().and_then(|i| i.to_i64()) else {
            let why = if n.compare(&cuecue_num::Num::int(0)).is_lt() {
                "less than min"
            } else {
                "greater than max"
            };
            self.error(
                format!("{path}: invalid enum index: {n}: {why} int64"),
                node.at,
            );
            return;
        };
        let (op, values) = self.ctx.expr(schema);
        let values = if op == Op::Or { values } else { vec![schema] };
        for v in values {
            if self.enum_value(v) != Some(enum_) {
                continue;
            }
            match self.string(v) {
                Ok(s) => node.x = X::Str(s),
                Err(msg) => {
                    let mut ps: Vec<_> = self.ctx.rt.position(v.0).into_iter().collect();
                    ps.extend(self.ctx.rt.value_positions(v.0));
                    let positions = self.ctx.positions(&ps);
                    self.errs.push(Diagnostic {
                        path: String::new(),
                        msg: format!("{path}: invalid string enum: {msg}"),
                        positions,
                        incomplete: false,
                        primary: true,
                    });
                }
            }
            return;
        }
        self.error(
            format!("{path}: could not locate integer enum value {enum_}"),
            node.at,
        );
    }

    fn error(&mut self, msg: String, at: u32) {
        let positions = self.ctx.positions(&[cuecue_eval::Pos {
            file: self.file,
            offset: at,
        }]);
        self.errs.push(Diagnostic {
            path: String::new(),
            msg,
            positions,
            incomplete: false,
            primary: true,
        });
    }

    /// Go's `Value.IsConcrete`: a concrete value, or an error that is not incomplete.
    fn is_concrete(&mut self, v: Value) -> bool {
        self.ctx.kind(v) != Kind::BOTTOM || self.ctx.is_error(v)
    }

    /// `v.Syntax(cue.Final())` of a concrete `v`.
    fn concrete_syntax(&mut self, v: Value) -> Option<String> {
        if self.ctx.kind(v) == Kind::BOTTOM {
            return self.ctx.is_error(v).then(|| "_|_".to_owned());
        }
        Some(self.ctx.final_syntax(v))
    }

    /// `v.LookupPath(#enumValue?).Int64()`.
    fn enum_value(&mut self, v: Value) -> Option<i64> {
        let f = self
            .ctx
            .fields(v)
            .into_iter()
            .find(|f| f.selector == "#enumValue")?;
        self.int64(f.value)
    }

    fn int64(&mut self, v: Value) -> Option<i64> {
        int64(self.ctx, v)
    }

    /// Go's `Value.String`, with its error message.
    fn string(&mut self, v: Value) -> Result<String, String> {
        if let Some(Literal::String(s)) = self.ctx.literal(v) {
            return Ok(s);
        }
        if self.ctx.is_error(v) {
            return Err(self.ctx.error_message(v));
        }
        let k = self.ctx.incomplete_kind(v);
        if k.bits() & Kind::STRING.bits() == 0 {
            let s = self.ctx.final_syntax(v);
            return Err(format!(
                "cannot use value {s} (type {}) as string",
                k.name()
            ));
        }
        Err(format!("non-concrete value {}", k.name()))
    }
}

/// Go's `Value.Int64` of a concrete integer.
pub(crate) fn int64(ctx: &mut Context, v: Value) -> Option<i64> {
    match ctx.literal(v)? {
        Literal::Num(n) if n.is_int() => n.to_int()?.to_i64(),
        _ => None,
    }
}

/// Go's `pbinternal.MatchBySymbol`: the integer of the enum definition named `name` among
/// the alternatives of `v`.
pub(crate) fn match_by_symbol(ctx: &mut Context, v: Value, name: &str) -> Option<i64> {
    let (op, a) = ctx.expr(v);
    if op == Op::And {
        for x in a {
            if let Some(i) = match_by_symbol(ctx, x, name) {
                return Some(i);
            }
        }
    }
    let d = ctx.rt.dereference(v.0)?;
    match_symbol(ctx, Value(d), name)
}

fn match_symbol(ctx: &mut Context, v: Value, name: &str) -> Option<i64> {
    let (op, a) = ctx.expr(v);
    if op == Op::Or || op == Op::And {
        for x in a {
            if let Some(i) = match_symbol(ctx, x, name) {
                return Some(i);
            }
        }
        return None;
    }
    let r = ctx.reference(v)?;
    let last = r.path.last()?;
    if last.strip_prefix('#') != Some(name) {
        return None;
    }
    int64(ctx, v)
}

/// Go's `LookupPath` of a string label: a regular field, not an optional or required one.
pub(crate) fn regular_field(ctx: &mut Context, schema: Value, name: &str) -> Option<Value> {
    if ctx.list_info(schema).is_some() {
        return None;
    }
    ctx.fields(schema)
        .into_iter()
        .find(|f| {
            f.name == name && !f.optional && !f.required && !f.is_definition() && !f.is_hidden()
        })
        .map(|f| f.value)
}

/// Go's `jsonpb` `zeroValue`: the zero value of a schema of exactly one type.
fn zero_value<'d, 'a>(k: Kind) -> Option<X<'d, 'a>> {
    Some(if k == Kind::STRING {
        X::Str(String::new())
    } else if k == Kind::BYTES {
        X::Bytes(Vec::new())
    } else if k == Kind::BOOL {
        X::Raw("false".into())
    } else if k == Kind::NUMBER || k == Kind::INT || k == Kind::FLOAT {
        X::Int("0".into())
    } else if k == Kind::STRUCT {
        X::Map(Vec::new())
    } else if k == Kind::LIST {
        X::List(Vec::new())
    } else {
        return None;
    })
}

/// Go's `stringSelector.String`: a label as a path element, quoted unless an identifier.
fn selector(name: &str) -> String {
    if name.starts_with(['#', '_']) || !is_ident(name) {
        let mut s = String::new();
        quote(&mut s, name, '"');
        s
    } else {
        name.to_owned()
    }
}

/// Go's `Path.String` joining: `.` between elements, none before the first.
pub(crate) fn join(path: &str, sel: &str) -> String {
    if path.is_empty() {
        sel.to_owned()
    } else {
        format!("{path}.{sel}")
    }
}

/// Base64 in any of the encodings protobuf JSON allows (Go's `base64Encodings`: standard, URL,
/// raw standard, raw URL, tried in turn); the error is the offset of the last one's
/// `CorruptInputError`.
pub(crate) fn decode_base64(src: &[u8]) -> Result<Vec<u8>, usize> {
    let mut last = Err(0);
    for (url, padded) in [(false, true), (true, true), (false, false), (true, false)] {
        last = decode(src, url, padded);
        if last.is_ok() {
            break;
        }
    }
    last
}

/// Go's `Encoding.Decode` (not strict), a loop of `decodeQuantum`.
fn decode(src: &[u8], url: bool, padded: bool) -> Result<Vec<u8>, usize> {
    let map = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' if !url => 62,
            b'/' if !url => 63,
            b'-' if url => 62,
            b'_' if url => 63,
            _ => return None,
        })
    };
    let nl = |c: u8| c == b'\n' || c == b'\r';
    let mut out = Vec::with_capacity(src.len() / 4 * 3);
    let mut si = 0;
    while si < src.len() {
        let mut dbuf = [0u32; 4];
        let mut dlen = 4;
        let mut trailing = None;
        let mut j = 0;
        while j < 4 {
            if si == src.len() {
                if j == 0 {
                    return Ok(out);
                }
                if j == 1 || padded {
                    return Err(si - j);
                }
                dlen = j;
                break;
            }
            let c = src[si];
            si += 1;
            if let Some(d) = map(c) {
                dbuf[j] = d;
                j += 1;
                continue;
            }
            if nl(c) {
                continue;
            }
            if !padded || c != b'=' {
                return Err(si - 1);
            }
            // Padding: the end of the input.
            match j {
                0 | 1 => return Err(si - 1),
                2 => {
                    while si < src.len() && nl(src[si]) {
                        si += 1;
                    }
                    if si == src.len() {
                        return Err(src.len());
                    }
                    if src[si] != b'=' {
                        return Err(si - 1);
                    }
                    si += 1;
                }
                _ => {}
            }
            while si < src.len() && nl(src[si]) {
                si += 1;
            }
            if si < src.len() {
                trailing = Some(si);
            }
            dlen = j;
            break;
        }
        let val = dbuf[0] << 18 | dbuf[1] << 12 | dbuf[2] << 6 | dbuf[3];
        let b = val.to_be_bytes();
        out.extend_from_slice(&b[1..dlen]);
        if let Some(at) = trailing {
            return Err(at);
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Node, Rewriter, decode_base64};
    use crate::context::Context;

    /// Go's `jsonpb` decoder test: `data` (JSON, or YAML with `yaml`) rewritten against
    /// `schema`, as the exported value, or the error messages.
    fn rewrite(schema: &str, data: &str, yaml: bool) -> Result<String, Vec<String>> {
        let mut ctx = Context::new();
        let schema = ctx.compile_str("schema.cue", schema).unwrap();
        let file = cuecue_syntax::FileId(0);
        let d = if yaml {
            cuecue_encoding::yaml::decode(data, file)
        } else {
            cuecue_encoding::json::decode(data, file)
        }
        .unwrap();
        let mut node = Node::new(d.documents().next().unwrap());
        let mut r = Rewriter {
            ctx: &mut ctx,
            file: 0,
            errs: Vec::new(),
        };
        let path = r.ctx.rt.path_of(schema.0);
        r.rewrite_file(schema, &path, &mut node);
        if !r.errs.is_empty() {
            return Err(r.errs.into_iter().map(|d| d.msg).collect());
        }
        let mut t = crate::data::Text::default();
        node.render(&mut t);
        let v = ctx.compile_str("out.cue", &t.text).unwrap();
        Ok(format!("{:?}", ctx.export(v).unwrap()))
    }

    fn value(src: &str) -> String {
        let mut ctx = Context::new();
        let v = ctx.compile_str("want.cue", src).unwrap();
        format!("{:?}", ctx.export(v).unwrap())
    }

    // encoding/protobuf/jsonpb/testdata/decoder/basic.txtar
    #[test]
    fn basic() {
        let schema = "a: int\nstrings: {\n\tc: string\n\td: \"foo\" | \"bar\"\n}\n\
            lists: {\n\te: [...int]\n\tf: [int, int]\n\tg: [int, int, ...int]\n\th: [int, int]\n}\n\
            structs: [string]: {\n\ta: int\n}\n";
        let data = r#"{"a": "44", "strings": {"c": "cc", "d": "foo"},
            "lists": {"e": ["1"], "f": ["2"], "g": ["3", "4", "5"], "h": ["3", "4", "5"]},
            "structs": {"field": {"a": "1", "b": "2"}}, "tail": {}}"#;
        let want = "a: 44\nstrings: {c: \"cc\", d: \"foo\"}\n\
            lists: {e: [1], f: [2], g: [3, 4, 5], h: [3, 4, \"5\"]}\n\
            structs: field: {a: 1, b: \"2\"}\ntail: {}\n";
        assert_eq!(rewrite(schema, data, false), Ok(value(want)));
    }

    // base64.txtar and bytes_nonstring.txtar
    #[test]
    fn bytes() {
        let schema = "b: [string]: bytes\n";
        let data = r#"{"b": {"hello": "SGVsbG8sIOS4lueVjA==", "noPad": "SGVsbG8sIOS4lueVjA",
            "bar": "c29tZSBkYXRhIHdpdGggACBhbmQg77u/", "url": "c29tZSBkYXRhIHdpdGggACBhbmQg77u_",
            "field": 42}}"#;
        let want = "b: hello: 'Hello, 世界'\nb: noPad: 'Hello, 世界'\n\
            b: bar: 'some data with \\x00 and \\ufeff'\nb: url: 'some data with \\x00 and \\ufeff'\n\
            b: field: 42\n";
        assert_eq!(rewrite(schema, data, false), Ok(value(want)));
        assert_eq!(
            rewrite(schema, r#"{"b": {"x": "SGVsbG8sIOS4lue???VjA=="}}"#, false),
            Err(vec![
                "b.x: failed to decode base64: illegal base64 data at input byte 15".to_owned()
            ])
        );
    }

    const ENUMS: &str = "enum: [string]:\n\t{\"foo\", #enumValue: 1} |\n\t{\"bar\", #enumValue: 2}\n\
        defEnum: [string]: #foo | #bar\n#foo: 1\n#bar: 2\ntypeEnum: [string]: #Enum\n\
        #Enum: #foo | #bar\nsingleEnum: {\"single\", #enumValue: 1}\n\
        badEnum: {string, #enumValue: 1} | {\"two\", #enumValue: 2}\n";

    // enums.txtar
    #[test]
    fn enums() {
        let data = r#"{"enum": {"asIs": "foo", "asIsUnknown": "foobar", "numExistFoo": 1,
            "numExistBar": 2}, "defEnum": {"foo": "foo", "bar": "bar", "baz": "baz"},
            "typeEnum": {"foo": "foo", "bar": "bar", "baz": "baz"}, "singleEnum": 1}"#;
        let want = "enum: {asIs: \"foo\", asIsUnknown: \"foobar\", numExistFoo: \"foo\", \
            numExistBar: \"bar\"}\ndefEnum: {foo: 1, bar: 2, baz: \"baz\"}\n\
            typeEnum: {foo: 1, bar: 2, baz: \"baz\"}\nsingleEnum: \"single\"\n";
        assert_eq!(rewrite(ENUMS, data, false), Ok(value(want)));
        let data = r#"{"enum": {"numNotExists": 3, "tooLarge": 4111222333444555666777888999},
            "badEnum": 1}"#;
        assert_eq!(
            rewrite(ENUMS, data, false),
            Err(vec![
                "enum.numNotExists: could not locate integer enum value 3".to_owned(),
                "enum.tooLarge: invalid enum index: 4111222333444555666777888999: \
                 greater than max int64"
                    .to_owned(),
                "badEnum: invalid string enum: non-concrete value string".to_owned(),
            ])
        );
    }

    // null.txtar
    #[test]
    fn null() {
        let schema = "a0: int\na1: 1 | *2\na2: string\na3: \"a\" | *\"b\"\na4: bytes\n\
            a5: *'a' | 'b'\na6: [...int]\na7: *[0] | [...int]\na8: bool\na9: *true | false\n\
            a10: null\n";
        let data = "a0: null\na1: null\na2: null\na3: null\na4: null\na5: null\na6: null\n\
            a7: null\na8: null\na9: null\na10: null\n";
        let want = "a0: 0\na1: 2\na2: \"\"\na3: \"b\"\na4: ''\na5: 'a'\na6: []\na7: [0]\n\
            a8: false\na9: true\na10: null\n";
        assert_eq!(rewrite(schema, data, true), Ok(value(want)));
    }

    #[test]
    fn base64_like_go() {
        let d = |s: &str| decode_base64(s.as_bytes());
        assert_eq!(
            d("SGVsbG8sIOS4lueVjA=="),
            Ok("Hello, 世界".as_bytes().to_vec())
        );
        assert_eq!(
            d("SGVsbG8sIOS4lueVjA"),
            Ok("Hello, 世界".as_bytes().to_vec())
        );
        assert_eq!(
            d("c29tZSBkYXRhIHdpdGggACBhbmQg77u_"),
            Ok("some data with \0 and \u{feff}".as_bytes().to_vec())
        );
        assert_eq!(d("SGVs\nbG8="), Ok(b"Hello".to_vec()));
        assert_eq!(d(""), Ok(Vec::new()));
        // The error of the last encoding tried, unpadded URL.
        assert_eq!(d("SGVsbG8sIOS4lue???VjA=="), Err(15));
        assert_eq!(d("??"), Err(0));
        assert_eq!(d("QQ="), Err(2));
        assert_eq!(d("Q"), Err(0));
    }
}
