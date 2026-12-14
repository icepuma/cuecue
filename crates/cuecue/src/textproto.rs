//! Go's `encoding/protobuf/textproto`: protocol buffers text format decoded against a CUE
//! schema (which fields are messages, lists, maps, strings, enums), and encoded from a value.

use cuecue_encoding::textproto::{self as tp, Node};
use cuecue_eval::{Kind, Literal, Op, Pos};

use crate::context::{Context, Value};
use crate::data::{quote, quote_bytes};
use crate::error::Diagnostic;
use crate::jsonpb::{int64, match_by_symbol};

/// `pbinternal.CompositeType`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Composite {
    Normal,
    List,
    Map,
}

/// `pbinternal.ValueType`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ValueType {
    Unknown,
    Message,
    Int,
    Float,
    String,
    Bytes,
    Bool,
}

/// `pbinternal.Info`: how a schema field maps to protobuf.
struct Info {
    /// The protobuf name (`@protobuf(n, name=...)`, else the CUE name).
    name: String,
    cue_name: String,
    composite: Composite,
    value_type: ValueType,
    is_enum: bool,
    /// String or bytes map keys (as opposed to numbers and bools).
    string_key: bool,
    /// The value (the element or map value for lists and maps).
    value: Value,
}

/// `pbinternal.FromValue`.
fn info(
    ctx: &mut Context,
    name: &str,
    attrs: &[cuecue_eval::Attr],
    v: Value,
) -> Result<Info, String> {
    let mut info = Info {
        name: name.to_owned(),
        cue_name: name.to_owned(),
        composite: Composite::Normal,
        value_type: ValueType::Unknown,
        is_enum: false,
        string_key: false,
        value: v,
    };
    let mut typ = String::new();
    if let Some(a) = attrs.iter().find(|a| a.name == "protobuf") {
        let a = cuecue_load::parse_attr(&a.body);
        if let Some(n) = a.lookup(1, "name")? {
            n.trim().clone_into(&mut info.name);
        }
        // Go's `Attribute.String(1)`.
        typ.clone_from(&a.fields.get(1).ok_or("field does not exist")?.text);
    }
    let mut v = v;
    let k = ctx.incomplete_kind(v);
    if k == Kind::LIST {
        info.composite = Composite::List;
        if let Some(e) = ctx.any_element(v) {
            v = e;
        } else if let Some(f) = ctx.fields(v).into_iter().next() {
            v = f.value;
        }
    } else if k == Kind::STRUCT
        && let Some(rest) = typ.strip_prefix("map[")
    {
        let key = rest.split(']').next().unwrap_or_default().trim();
        info.string_key = matches!(key, "string" | "bytes");
        info.composite = Composite::Map;
        // `LookupPath(AnyString)`: a value that does not exist has no kind.
        let Some(x) = ctx.any_field(v) else {
            return Ok(info);
        };
        v = x;
    }
    info.value = v;
    let k = ctx.incomplete_kind(v);
    info.value_type = if k == Kind::STRUCT {
        ValueType::Message
    } else if k == Kind::STRING {
        ValueType::String
    } else if k == Kind::BYTES {
        ValueType::Bytes
    } else if k == Kind::BOOL {
        ValueType::Bool
    } else if k == Kind::INT {
        info.is_enum = typ.chars().next().is_some_and(char::is_uppercase);
        ValueType::Int
    } else if k == Kind::FLOAT || k == Kind::NUMBER {
        ValueType::Float
    } else {
        ValueType::Unknown
    };
    Ok(info)
}

/// A field of a message schema and the schema of its messages.
struct Field {
    info: Info,
    msg: Option<Mapping>,
}

/// A message schema (Go's `mapping`): fields by protobuf name, a later one replacing an
/// earlier one of the same name.
#[derive(Default)]
struct Mapping {
    children: Vec<Field>,
}

impl Mapping {
    fn get(&self, name: &str) -> Option<&Field> {
        self.children.iter().rev().find(|f| f.info.name == name)
    }
}

/// A decoded struct: fields in order; repeated fields gather in one list.
#[derive(Default)]
struct Struct {
    elts: Vec<Elt>,
}

struct Elt {
    doc: Vec<String>,
    label: String,
    value: Val,
}

enum Val {
    Text(String),
    List(String, Vec<String>),
}

impl Struct {
    fn render(&self) -> String {
        let mut out = String::from("{");
        for e in &self.elts {
            out.push('\n');
            for d in &e.doc {
                out.push_str(d);
                out.push('\n');
            }
            quote(&mut out, &e.label);
            out.push_str(": ");
            match &e.value {
                Val::Text(s) => out.push_str(s),
                Val::List(_, xs) => {
                    out.push('[');
                    out.push_str(&xs.join(", "));
                    out.push(']');
                }
            }
        }
        if !self.elts.is_empty() {
            out.push('\n');
        }
        out.push('}');
        out
    }
}

/// Go's `textproto.Decoder`; errors are collected in `errs` (data file `file`).
pub(crate) struct Decoder<'c> {
    pub ctx: &'c mut Context,
    pub file: u32,
    pub errs: Vec<Diagnostic>,
}

impl Decoder<'_> {
    /// Go's `Decoder.Parse`: the textproto `src` as CUE text of a struct.
    /// Without a schema only the comments are kept (Go's zero `cue.Value`).
    pub(crate) fn parse(&mut self, schema: Option<Value>, src: &str) -> Option<String> {
        let nodes = match tp::parse(src.as_bytes()) {
            Ok(n) => n,
            Err(e) => {
                self.err(None, format!("textproto: {e}"));
                return None;
            }
        };
        let m = schema.and_then(|s| self.parse_schema(s));
        if !self.errs.is_empty() {
            return None;
        }
        let s = self.decode_msg(m.as_ref(), &nodes);
        self.errs.is_empty().then_some(s)
    }

    fn err(&mut self, at: Option<u32>, msg: String) {
        let positions = at.map_or_else(Vec::new, |offset| {
            self.ctx.positions(&[Pos {
                file: self.file,
                offset,
            }])
        });
        self.errs.push(Diagnostic {
            path: String::new(),
            msg,
            primary: !positions.is_empty(),
            positions,
            help: None,
            incomplete: false,
        });
    }

    fn errf(&mut self, n: &Node, msg: &str) {
        self.err(Some(n.start.byte), format!("textproto: {msg}"));
    }

    /// Go's `parseSchema`: the fields of struct `schema`, optional and required ones
    /// included.
    fn parse_schema(&mut self, schema: Value) -> Option<Mapping> {
        if let Some(e) = not_struct(self.ctx, schema) {
            self.errs.push(e);
            return None;
        }
        let mut m = Mapping::default();
        for f in self.ctx.fields(schema) {
            if f.is_definition() || f.is_hidden() {
                continue;
            }
            let info = match info(self.ctx, &f.name, &f.attrs, f.value) {
                Ok(i) => i,
                Err(e) => {
                    self.err(None, format!("textproto: {e}"));
                    continue;
                }
            };
            let msg = match info.composite {
                Composite::Normal if info.value_type == ValueType::Message => {
                    self.parse_schema(info.value)
                }
                Composite::Normal => None,
                // `LookupPath(AnyIndex)` and `LookupPath(AnyString)`.
                c => {
                    let e = if c == Composite::List {
                        self.ctx.any_element(f.value)
                    } else {
                        self.ctx.any_field(f.value)
                    };
                    match e {
                        Some(e) if self.ctx.incomplete_kind(e) == Kind::STRUCT => {
                            self.parse_schema(e)
                        }
                        _ => None,
                    }
                }
            };
            m.children.push(Field { info, msg });
        }
        Some(m)
    }

    fn decode_msg(&mut self, m: Option<&Mapping>, nodes: &[Node]) -> String {
        let mut st = Struct::default();
        for x in nodes {
            if x.values.is_empty() && x.children.is_none() && x.name.is_empty() {
                // Comment-only nodes: a floating comment group, which values do not keep.
                continue;
            }
            let Some(m) = m else { continue };
            let Some(f) = m.get(&x.name) else {
                continue; // ignore unknown fields
            };
            match f.info.composite {
                Composite::Normal => {
                    if let Some(v) = self.decode_value(f, x) {
                        st.elts.push(Elt {
                            doc: comments(&x.pre_comments),
                            label: f.info.cue_name.clone(),
                            value: Val::Text(v),
                        });
                    }
                }
                Composite::List => self.decode_list(&mut st, f, x),
                Composite::Map => {
                    if let Some(v) = self.decode_map(f, x) {
                        st.elts.push(Elt {
                            doc: comments(&x.pre_comments),
                            label: f.info.cue_name.clone(),
                            value: Val::Text(v),
                        });
                    }
                }
            }
        }
        st.render()
    }

    fn decode_list(&mut self, st: &mut Struct, f: &Field, x: &Node) {
        let name = &f.info.cue_name;
        let i = if let Some(i) = st
            .elts
            .iter()
            .position(|e| matches!(&e.value, Val::List(n, _) if n == name))
        {
            i
        } else {
            st.elts.push(Elt {
                doc: comments(&x.pre_comments),
                label: name.clone(),
                value: Val::List(name.clone(), Vec::new()),
            });
            st.elts.len() - 1
        };
        let mut out = Vec::new();
        if x.values.len() == 1 || f.info.value_type == ValueType::Message {
            out.extend(self.decode_value(f, x));
        } else {
            // `[1, 2, 3]`
            for v in &x.values {
                if v.value.is_empty() {
                    continue;
                }
                let y = Node {
                    values: vec![v.clone()],
                    ..x.clone()
                };
                out.extend(self.decode_value(f, &y));
            }
        }
        if let Val::List(_, xs) = &mut st.elts[i].value {
            xs.extend(out);
        }
    }

    /// `mapValue: {key: k value: v}` as `{k: v}`.
    fn decode_map(&mut self, f: &Field, x: &Node) -> Option<String> {
        if !x.values.is_empty() {
            self.errf(
                x,
                &format!(
                    "values not allowed for Message type; found {}",
                    x.values.len()
                ),
            );
        }
        let (mut key, mut val) = (None, None);
        for c in x.children.as_deref().unwrap_or_default() {
            if c.values.len() != 1 {
                self.errf(x, &format!("expected 1 value, found {}", c.values.len()));
                continue;
            }
            let s = &c.values[0].value;
            match c.name.as_str() {
                "key" => {
                    key = Some(if s.starts_with('"') {
                        s.clone()
                    } else {
                        let mut q = String::new();
                        quote(&mut q, s);
                        q
                    });
                }
                "value" => val = self.decode_value(f, c),
                _ => {
                    let msg = format!("unsupported key name {} in map", go_q(&c.name));
                    self.err(Some(c.start.byte), format!("textproto: {msg}"));
                }
            }
        }
        Some(format!("{{{}: {}}}", key?, val?))
    }

    fn decode_value(&mut self, f: &Field, n: &Node) -> Option<String> {
        if f.info.value_type == ValueType::Message {
            if !n.values.is_empty() {
                self.errf(
                    n,
                    &format!(
                        "values not allowed for Message type; found {}",
                        n.values.len()
                    ),
                );
            }
            return Some(
                self.decode_msg(f.msg.as_ref(), n.children.as_deref().unwrap_or_default()),
            );
        }
        if n.values.len() != 1 {
            self.errf(n, &format!("expected 1 value, found {}", n.values.len()));
            return None;
        }
        let v = &n.values[0].value;
        Some(match f.info.value_type {
            ValueType::String | ValueType::Bytes => {
                let s = match tp::unquote(n) {
                    Ok((s, _)) => s,
                    Err(e) => {
                        self.errf(n, &format!("invalid string or bytes: {e}"));
                        Vec::new()
                    }
                };
                let mut out = String::new();
                if f.info.value_type == ValueType::String {
                    quote(&mut out, &String::from_utf8_lossy(&s));
                } else {
                    quote_bytes(&mut out, &s);
                }
                out
            }
            ValueType::Bool => match v.as_str() {
                "true" => "true".to_owned(),
                "false" => "false".to_owned(),
                _ => {
                    self.errf(n, &format!("invalid bool {v}"));
                    "false".to_owned()
                }
            },
            ValueType::Int | ValueType::Float => {
                if v == "inf" || v == "nan" {
                    return Some("_|_".to_owned());
                }
                match cuecue_num::parse_literal(v) {
                    Ok(num) if num.is_int() => num.value().to_string(),
                    Ok(_) => v.clone(),
                    Err(_) => {
                        if let Some(i) = match_by_symbol(self.ctx, f.info.value, v) {
                            return Some(i.to_string());
                        }
                        self.errf(n, &format!("invalid number {}", go_q(v)));
                        "_|_".to_owned()
                    }
                }
            }
            _ => {
                self.errf(n, &format!("unsupported type for field {}", f.info.name));
                "_|_".to_owned()
            }
        })
    }
}

/// Go's `addComments`: `#` comment lines as `//` comments.
fn comments(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|c| c.strip_prefix('#').map(|r| format!("//{r}")))
        .collect()
}

/// Go's `textproto.Encoder.Encode` of `v` placed at `labels` (`-l`): the regular concrete
/// fields of struct `v` as textproto.
///
/// # Errors
///
/// The values that have no textproto form (`textproto: unknown type null`).
pub(crate) fn encode(
    ctx: &mut Context,
    v: Value,
    labels: &[String],
) -> Result<String, Vec<Diagnostic>> {
    let mut errs = Vec::new();
    let nodes = match labels.split_last() {
        None => encode_msg(ctx, v, &mut errs),
        Some((last, outer)) => {
            let mut nodes = Vec::new();
            encode_field(ctx, last, &[], None, v, &mut errs, &mut nodes);
            // The enclosing labels are messages of one field each.
            for l in outer.iter().rev() {
                nodes = vec![Node {
                    name: l.clone(),
                    children: Some(nodes),
                    ..Node::default()
                }];
            }
            nodes
        }
    };
    if errs.is_empty() {
        Ok(tp::pretty(&nodes, 0))
    } else {
        Err(errs)
    }
}

/// The error of Go's `Value.Fields` for a value that is not a struct: Go's `checkKind`
/// error at the value, which `errors.Promote` keeps as is.
fn not_struct(ctx: &mut Context, v: Value) -> Option<Diagnostic> {
    if ctx.is_error(v) {
        return Some(promoted(ctx.error_message(v)));
    }
    let k = ctx.incomplete_kind(v);
    if k.bits() & Kind::STRUCT.bits() != 0 {
        return None;
    }
    // Go's error is at the evaluated value: a reference (`-d x`) is the field it names.
    let v = ctx.dereference(v).unwrap_or(v);
    let id = v.vertex(ctx.id);
    let s = ctx.rt.message_str(id);
    let positions = match ctx.rt.position(id) {
        Some(p) => ctx.positions(&[p]),
        None => Vec::new(),
    };
    Some(Diagnostic {
        path: ctx.path_string(v),
        msg: format!("cannot use value {s} (type {}) as struct", k.name()),
        primary: !positions.is_empty(),
        positions,
        help: None,
        incomplete: false,
    })
}

/// An error without a position (Go's `errors.Promote`).
fn promoted(msg: String) -> Diagnostic {
    Diagnostic {
        path: String::new(),
        msg,
        positions: Vec::new(),
        primary: false,
        help: None,
        incomplete: false,
    }
}

/// Go's `copyMeta`: the doc comments of `v` as `#` comment lines.
fn meta(doc: Option<&str>) -> Vec<String> {
    doc.map_or_else(Vec::new, |d| {
        d.trim_end_matches('\n')
            .split('\n')
            .map(|l| format!("# {l}"))
            .collect()
    })
}

fn encode_msg(ctx: &mut Context, v: Value, errs: &mut Vec<Diagnostic>) -> Vec<Node> {
    let mut out = Vec::new();
    if let Some(e) = not_struct(ctx, v) {
        errs.push(e);
        return out;
    }
    for f in ctx.fields(v) {
        // `Value.Fields()`: regular fields only.
        if f.optional || f.required || f.is_definition() || f.is_hidden() {
            continue;
        }
        // Go's copyMeta: each of `Value.Doc()`'s groups, one comment per line.
        let doc = ctx.doc(f.value);
        encode_field(
            ctx,
            &f.name,
            &f.attrs,
            doc.as_deref(),
            f.value,
            errs,
            &mut out,
        );
    }
    out
}

/// The nodes of field `name` with value `x` (one per element of a list or entry of a map).
fn encode_field(
    ctx: &mut Context,
    name: &str,
    attrs: &[cuecue_eval::Attr],
    doc: Option<&str>,
    x: Value,
    errs: &mut Vec<Diagnostic>,
    out: &mut Vec<Node>,
) {
    if ctx.kind(x) == Kind::BOTTOM {
        return; // not concrete
    }
    let info = match info(ctx, name, attrs, x) {
        Ok(i) => i,
        Err(e) => {
            errs.push(promoted(format!("textproto: {e}")));
            return;
        }
    };
    let doc = meta(doc);
    match info.composite {
        Composite::List => {
            for (i, e) in ctx.fields(x).into_iter().enumerate() {
                let mut n = Node {
                    name: info.name.clone(),
                    ..Node::default()
                };
                if i == 0 {
                    n.pre_comments.clone_from(&doc);
                }
                n.pre_comments.extend(meta(e.doc.as_deref()));
                encode_value(ctx, &mut n, e.value, false, errs);
                out.push(n);
            }
        }
        Composite::Map => {
            let entries = ctx
                .fields(x)
                .into_iter()
                .filter(|e| !(e.optional || e.required || e.is_definition() || e.is_hidden()));
            for (i, e) in entries.enumerate() {
                let key = if info.string_key {
                    tp::string_node("key", &e.name)
                } else {
                    Node {
                        name: "key".into(),
                        values: vec![tp::Value {
                            value: e.name.clone(),
                            ..tp::Value::default()
                        }],
                        ..Node::default()
                    }
                };
                let mut val = Node {
                    name: "value".into(),
                    ..Node::default()
                };
                encode_value(ctx, &mut val, e.value, false, errs);
                out.push(Node {
                    name: info.name.clone(),
                    pre_comments: if i == 0 { doc.clone() } else { Vec::new() },
                    children: Some(vec![key, val]),
                    ..Node::default()
                });
            }
        }
        Composite::Normal => {
            let mut n = Node {
                name: info.name.clone(),
                pre_comments: doc,
                ..Node::default()
            };
            encode_value(ctx, &mut n, x, info.is_enum, errs);
            out.push(n);
        }
    }
}

/// Go's `encodeValue`; `is_enum` is what `pbinternal.FromValue` says of `val` itself.
fn encode_value(
    ctx: &mut Context,
    node: &mut Node,
    val: Value,
    is_enum: bool,
    errs: &mut Vec<Diagnostic>,
) {
    let kind = ctx.kind(val);
    let text = if kind == Kind::STRUCT {
        node.children = Some(encode_msg(ctx, val, errs));
        return;
    } else if kind == Kind::STRING || kind == Kind::BYTES {
        let str = match ctx.literal(val) {
            Some(Literal::String(s)) => s,
            Some(Literal::Bytes(b)) => String::from_utf8_lossy(&b).into_owned(),
            _ => String::new(),
        };
        tp::string_node("foo", &str).values.remove(0).value
    } else if kind == Kind::BOOL {
        matches!(ctx.literal(val), Some(Literal::Bool(true))).to_string()
    } else if kind.bits() & Kind::NUMBER.bits() != 0 {
        let num = match ctx.literal(val) {
            Some(Literal::Num(x)) => x.value().to_string(),
            _ => String::new(),
        };
        match int64(ctx, val) {
            Some(i) if is_enum => match_by_int(ctx, val, i).unwrap_or(num),
            _ => num,
        }
    } else {
        // Go's `errors.Newf(v.Pos(), ...)`.
        let positions = match ctx.rt.label_position(val.vertex(ctx.id)) {
            Some(p) => ctx.positions(&[p]),
            None => Vec::new(),
        };
        errs.push(Diagnostic {
            path: String::new(),
            msg: format!("textproto: unknown type {}", kind.name()),
            primary: !positions.is_empty(),
            positions,
            help: None,
            incomplete: false,
        });
        return;
    };
    node.values.push(tp::Value {
        value: text,
        ..tp::Value::default()
    });
}

/// Go's `pbinternal.MatchByInt`: the name of the enum definition among the alternatives of
/// `v` whose value is `val`.
fn match_by_int(ctx: &mut Context, v: Value, val: i64) -> Option<String> {
    let (op, a) = ctx.expr(v);
    if op == Op::And {
        for x in a {
            if let Some(s) = match_by_int(ctx, x, val) {
                return Some(s);
            }
        }
    }
    let d = ctx.dereference(v).unwrap_or(v);
    match_int(ctx, d, val)
}

fn match_int(ctx: &mut Context, v: Value, val: i64) -> Option<String> {
    let (op, a) = ctx.expr(v);
    if op == Op::Or || op == Op::And {
        for x in a {
            if let Some(s) = match_int(ctx, x, val) {
                return Some(s);
            }
        }
        return None;
    }
    if int64(ctx, v) != Some(val) {
        return None;
    }
    let r = ctx.reference(v)?;
    let last = r.path.last()?;
    last.strip_prefix('#').map(str::to_owned)
}

/// Go's `%q`.
fn go_q(s: &str) -> String {
    cuecue_encoding::json::go_quote(s)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use crate::Context;

    /// The files of a txtar archive.
    fn txtar(src: &str) -> Vec<(String, String)> {
        let mut files: Vec<(String, String)> = Vec::new();
        for line in src.split_inclusive('\n') {
            let l = line.trim_end();
            if let Some(name) = l.strip_prefix("-- ").and_then(|r| r.strip_suffix(" --")) {
                files.push((name.to_owned(), String::new()));
            } else if let Some((_, body)) = files.last_mut() {
                body.push_str(line);
            }
        }
        files
    }

    fn cases(dir: &str) -> Vec<(String, Vec<(String, String)>)> {
        let dir = format!("{}/testdata/textproto/{dir}", env!("CARGO_MANIFEST_DIR"));
        let mut out: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let p = e.unwrap().path();
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                (name, txtar(&std::fs::read_to_string(&p).unwrap()))
            })
            .collect();
        out.sort();
        out
    }

    /// Go's decoder testdata: the decoded file unified with its schema exports like the
    /// expected output does, or fails with the expected error.
    #[test]
    fn decoder_testdata() {
        for (name, files) in cases("decoder") {
            let get = |n: &str| files.iter().find(|(f, _)| f.ends_with(n)).cloned().unwrap();
            let schema = get(".cue");
            let want = get("out/decode").1;
            let mut ctx = Context::new();
            let fs: cuecue_load::MemFs = files.iter().cloned().collect();
            let got = ctx
                .load(&fs, "", &[schema.0.clone(), "input.textproto".into()])
                .and_then(|v| ctx.export_json(v[0]));
            if want.starts_with("textproto:") {
                let err = got
                    .expect_err(&name)
                    .to_string()
                    .replace("./input", "input");
                assert_eq!(err.trim_end(), want.trim_end(), "{name}");
                continue;
            }
            let mut ctx2 = Context::new();
            // Go's formatter writes the decoded float literal `1.` as `1.0`, which exports
            // differently (`1.0` stays `1.0`, `1.` is `1`).
            let want = want.replace("1.0,", "1.,");
            let exp = [schema.clone(), ("out.cue".to_owned(), want)];
            let fs2: cuecue_load::MemFs = exp.into_iter().collect();
            let want = ctx2
                .load(&fs2, "", &[schema.0.clone(), "out.cue".into()])
                .and_then(|v| ctx2.export_json(v[0]));
            match (got, want) {
                (Ok(g), Ok(w)) => assert_eq!(g, w, "{name}"),
                (Err(_), Err(_)) => {}
                (g, w) => panic!("{name}: got {g:?}, want {w:?}"),
            }
        }
    }

    /// Go's encoder testdata: `schema.cue` unified with `value.cue`, encoded.
    #[test]
    fn encoder_testdata() {
        for (name, files) in cases("encoder") {
            let want = files
                .iter()
                .find(|(f, _)| f == "out/encode")
                .unwrap()
                .1
                .clone();
            let args: Vec<&str> = ["schema.cue", "value.cue"]
                .into_iter()
                .filter(|n| files.iter().any(|(f, _)| f == n))
                .collect();
            let fs: cuecue_load::MemFs = files.iter().cloned().collect();
            let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            let mut ctx = Context::new();
            let v = ctx.load(&fs, "", &args).unwrap();
            let got = ctx.textproto(v[0], &[]).unwrap();
            assert_eq!(got, want, "{name}");
        }
    }
}
