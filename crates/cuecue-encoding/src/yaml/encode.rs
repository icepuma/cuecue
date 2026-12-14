//! YAML output as `cue export --out yaml` writes it: CUE's `internal/encoding/yaml` node rules
//! fed through a port of the block-style parts of go-yaml v3's emitter (indent 2, unlimited
//! width, sequences indented under keys unless `indent_sequences` is off).

use crate::data::{Kind, NodeRef};
use crate::yaml::resolve::{STR, resolve};

/// CUE's `yamlbase.IsYAML11NonString`: strings that YAML 1.1 readers would not read as strings.
pub(crate) fn is_yaml11_non_string(s: &str) -> bool {
    const LEGACY: &[&str] = &[
        "y", "Y", "yes", "Yes", "YES", "n", "N", "t", "T", "f", "F", "no", "No", "NO", "true",
        "True", "TRUE", "false", "False", "FALSE", "on", "On", "ON", "off", "Off", "OFF", "=",
        ".Nan",
    ];
    if LEGACY.contains(&s) {
        return true;
    }
    match s.as_bytes().first() {
        Some(c) if b"-+0123456789:. \t".contains(c) => use_quote(s) || yaml11_number(s),
        _ => false,
    }
}

/// `^[\-+0-9:\. \t]+([-:]|[tT])[\-+0-9:\. \t]+[zZ]?$`
fn use_quote(s: &str) -> bool {
    let s = s.strip_suffix(['z', 'Z']).unwrap_or(s);
    let b = s.as_bytes();
    let class = |c: u8| b"-+0123456789:. \t".contains(&c);
    // Some separator position splits the string into two non-empty runs of the class.
    (1..b.len().saturating_sub(1)).any(|i| {
        matches!(b[i], b'-' | b':' | b't' | b'T')
            && b[..i].iter().all(|&c| class(c))
            && b[i + 1..].iter().all(|&c| class(c))
    })
}

fn all(t: &str, f: fn(u8) -> bool) -> bool {
    !t.is_empty() && t.bytes().all(f)
}

fn digit_(c: u8) -> bool {
    c.is_ascii_digit() || c == b'_'
}

/// CUE's `rxYAML11Number`.
fn yaml11_number(s: &str) -> bool {
    let unsigned = s.strip_prefix(['-', '+']).unwrap_or(s);
    // Integers.
    if let Some(r) = unsigned.strip_prefix("0b")
        && all(r, |c| matches!(c, b'0' | b'1' | b'_'))
    {
        return true;
    }
    if let Some(r) = unsigned.strip_prefix("0x")
        && all(r, |c| c.is_ascii_hexdigit() || c == b'_')
    {
        return true;
    }
    if let Some(r) = unsigned.strip_prefix('0')
        && all(r, |c| matches!(c, b'0'..=b'7' | b'_'))
    {
        return true;
    }
    if unsigned == "0" {
        return true;
    }
    let dec = |t: &str| {
        t.as_bytes()
            .first()
            .is_some_and(|c| (b'1'..=b'9').contains(c))
            && all(t, digit_)
    };
    if dec(unsigned) {
        return true;
    }
    // Sexagesimal: [1-9][0-9_]*(:[0-5]?[0-9])+, optionally followed by a fraction.
    let sexagesimal = |t: &str, first: fn(&str) -> bool| {
        let mut parts = t.split(':');
        parts.next().is_some_and(first)
            && t.contains(':')
            && parts.all(|p| {
                matches!(p.len(), 1 | 2)
                    && p.bytes().all(|c| c.is_ascii_digit())
                    && (p.len() == 1 || p.as_bytes()[0] <= b'5')
            })
    };
    if sexagesimal(unsigned, |p| {
        p.as_bytes()
            .first()
            .is_some_and(|c| (b'1'..=b'9').contains(c))
            && all(p, digit_)
    }) {
        return true;
    }
    if let Some((int, frac)) = unsigned.split_once('.') {
        let frac_ok = |f: &str| {
            let (m, e) = match f.find(['e', 'E']) {
                Some(i) => (&f[..i], Some(&f[i + 1..])),
                None => (f, None),
            };
            m.bytes().all(digit_)
                && e.is_none_or(|e| {
                    e.strip_prefix(['-', '+'])
                        .is_some_and(|d| all(d, |c| c.is_ascii_digit()))
                })
        };
        // [0-9][0-9_]*\.[0-9_]*([eE][-+][0-9]+)?
        if int.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && all(int, digit_)
            && frac_ok(frac)
        {
            return true;
        }
        // \.[0-9_]+([eE][-+][0-9]+)? (unsigned only)
        if int.is_empty()
            && s == unsigned
            && frac.as_bytes().first().is_some_and(|&c| digit_(c))
            && frac_ok(frac)
        {
            return true;
        }
        // [0-9][0-9_]*(:[0-5]?[0-9])+\.[0-9_]*
        if sexagesimal(int, |p| {
            p.as_bytes().first().is_some_and(u8::is_ascii_digit) && all(p, digit_)
        }) && frac.bytes().all(digit_)
        {
            return true;
        }
    }
    // [-+]?\.(inf|Inf|INF) and \.(nan|NaN|NAN)
    matches!(unsigned, ".inf" | ".Inf" | ".INF") || matches!(s, ".nan" | ".NaN" | ".NAN")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Plain,
    Single,
    Double,
    Literal,
}

/// Where a node is emitted: decides indentation and key restrictions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Root,
    SeqItem,
    SimpleKey,
    ComplexKey,
    Value,
    ExplicitValue,
}

struct Emitter {
    out: String,
    column: usize,
    whitespace: bool,
    indention: bool,
    indent: isize,
    indents: Vec<isize>,
    compact_seq: bool,
}

const BEST_INDENT: isize = 2;

impl Emitter {
    fn put_break(&mut self) {
        self.out.push('\n');
        self.column = 0;
        self.indention = true;
    }

    fn write(&mut self, s: &str) {
        self.out.push_str(s);
        self.column += s.chars().count();
    }

    fn put(&mut self, c: char) {
        self.out.push(c);
        self.column += 1;
    }

    fn write_indent(&mut self) {
        let indent = usize::try_from(self.indent).unwrap_or(0);
        if !self.indention || self.column > indent || (self.column == indent && !self.whitespace) {
            self.put_break();
        }
        while self.column < indent {
            self.put(' ');
        }
        self.whitespace = true;
    }

    fn write_indicator(&mut self, s: &str, need_ws: bool, is_ws: bool, is_indention: bool) {
        if need_ws && !self.whitespace {
            self.put(' ');
        }
        self.write(s);
        self.whitespace = is_ws;
        self.indention = self.indention && is_indention;
    }

    /// go-yaml's `yaml_emitter_increase_indent_compact` (block, not indentless).
    fn increase_indent(&mut self, ctx: Ctx, flow: bool, compact_seq: bool) {
        self.indents.push(self.indent);
        if self.indent < 0 {
            self.indent = if flow { BEST_INDENT } else { 0 };
        } else if ctx == Ctx::SeqItem {
            self.indent += 2;
        } else {
            self.indent = BEST_INDENT * ((self.indent + BEST_INDENT) / BEST_INDENT);
            if compact_seq {
                self.indent -= 2;
            }
        }
    }

    fn pop_indent(&mut self) {
        self.indent = self.indents.pop().unwrap_or(-1);
    }
}

/// What go-yaml's `yaml_emitter_analyze_scalar` finds out about a value.
#[allow(clippy::struct_excessive_bools)] // mirrors go-yaml's scalar_data
struct Analysis {
    multiline: bool,
    block_plain: bool,
    single: bool,
    block: bool,
}

fn is_break(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// go-yaml's `is_printable`, which rejects everything outside the BMP.
fn is_printable(c: char) -> bool {
    matches!(c, '\n' | ' '..='~' | '\u{a0}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}')
        && c != '\u{feff}'
}

fn analyze(value: &str) -> Analysis {
    if value.is_empty() {
        return Analysis {
            multiline: false,
            block_plain: true,
            single: true,
            block: false,
        };
    }
    let mut block_indicators = value.starts_with("---") || value.starts_with("...");
    let (mut line_breaks, mut special, mut tabs) = (false, false, false);
    let (mut leading_space, mut leading_break, mut trailing_space, mut trailing_break) =
        (false, false, false, false);
    let (mut break_space, mut space_break) = (false, false);
    let (mut previous_space, mut previous_break) = (false, false);
    let mut preceded_by_whitespace = true;
    let mut chars = value.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next = chars.peek().map(|&(_, n)| n);
        let followed_by_whitespace = next.is_none_or(|n| n == ' ' || n == '\t');
        let last = next.is_none();
        if i == 0 {
            match c {
                '#' | ',' | '[' | ']' | '{' | '}' | '&' | '*' | '!' | '|' | '>' | '\'' | '"'
                | '%' | '@' | '`' => block_indicators = true,
                '?' | ':' | '-' if followed_by_whitespace => block_indicators = true,
                _ => {}
            }
        } else if (c == ':' && followed_by_whitespace) || (c == '#' && preceded_by_whitespace) {
            block_indicators = true;
        }
        if c == '\t' {
            tabs = true;
        } else if !is_printable(c) {
            special = true;
        }
        if c == ' ' {
            leading_space |= i == 0;
            trailing_space |= last;
            break_space |= previous_break;
            previous_space = true;
            previous_break = false;
        } else if is_break(c) {
            line_breaks = true;
            leading_break |= i == 0;
            trailing_break |= last;
            space_break |= previous_space;
            previous_space = false;
            previous_break = true;
        } else {
            previous_space = false;
            previous_break = false;
        }
        preceded_by_whitespace = matches!(c, ' ' | '\t' | '\0') || is_break(c);
    }
    let mut a = Analysis {
        multiline: line_breaks,
        block_plain: true,
        single: true,
        block: true,
    };
    if leading_space || leading_break || trailing_space || trailing_break {
        a.block_plain = false;
    }
    if trailing_space {
        a.block = false;
    }
    if break_space {
        a.block_plain = false;
        a.single = false;
    }
    if space_break || tabs || special {
        a.block_plain = false;
        a.single = false;
    }
    if space_break || special {
        a.block = false;
    }
    if line_breaks || block_indicators {
        a.block_plain = false;
    }
    a
}

/// A scalar ready for the emitter: CUE's node plus go-yaml's tag elision.
struct Scalar<'s> {
    value: &'s str,
    tag: &'s str,
    style: Style,
}

/// Render a CUE tag for the preview YAML codec. Invalid tags have no rendering.
pub fn goccy_tag(tag: &str) -> Option<String> {
    use std::fmt::Write as _;
    let (prefix, body) = if let Some(s) = tag.strip_prefix("!!") {
        ("!!", (!s.is_empty()).then_some(s)?)
    } else if let Some(s) = tag.strip_prefix('!').filter(|s| !s.starts_with('<')) {
        ("!", s)
    } else {
        let uri = match tag.strip_prefix("!<") {
            Some(s) => s.strip_suffix('>')?,
            None => tag,
        };
        // Verbatim tags require a URI scheme or a named local tag.
        if let Some(local) = uri.strip_prefix('!') {
            if local.is_empty() {
                return None;
            }
        } else {
            let (scheme, _) = uri.split_once(':')?;
            if !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                || !scheme
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c))
            {
                return None;
            }
        }
        match uri.strip_prefix("tag:yaml.org,2002:") {
            Some(s) if !s.is_empty() => ("!!", s),
            _ => ("!<", uri),
        }
    };
    let mut out = prefix.to_owned();
    for (i, c) in body.bytes().enumerate() {
        if c.is_ascii_alphanumeric()
            || b"#;/?:@&=+$_.~*'()-".contains(&c)
            || (prefix == "!<" && b",![]".contains(&c))
            || (c == b'%'
                && body
                    .as_bytes()
                    .get(i + 1..i + 3)
                    .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit)))
        {
            out.push(char::from(c));
        } else {
            let _ = write!(out, "%{c:02X}");
        }
    }
    if prefix == "!<" {
        out.push('>');
    }
    Some(out)
}

fn yaml_unprintable(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\t'))
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
        )
}

// The goccy lexer removes trailing spaces before it recognizes a scalar.
// If that changes the text, only a typed token can trigger double quotes.
// The decoder's extra number rules apply only to unchanged plain strings.
fn goccy_non_string(s: &str) -> bool {
    if !s.starts_with(|c: char| c.is_ascii_digit() || "+-.~tTfFnN".contains(c)) {
        return false;
    }
    let token = s.trim_end_matches(' ');
    if super::resolve::goccy_token(token) != STR {
        return true;
    }
    if token != s {
        return false;
    }
    // go-yaml additionally accepts signs after 0b and 0o.
    let plain = s.replace('_', "");
    super::resolve::goccy_string(s) != STR
        || plain
            .strip_prefix("0b")
            .is_some_and(|v| i64::from_str_radix(v, 2).is_ok())
        || plain
            .strip_prefix("0o")
            .is_some_and(|v| i64::from_str_radix(v, 8).is_ok())
}

// CUE's goccy.quoteScalar. Quote indicators with single quotes, except
// values that need escapes or can be read as non-strings by other codecs.
fn goccy_quote(s: &str) -> std::borrow::Cow<'_, str> {
    if s != "<<"
        && (s.contains(['\n', '\t'])
            || s.contains(yaml_unprintable)
            || s.starts_with("---")
            || s.starts_with("...")
            || is_yaml11_non_string(s)
            || resolve(s) != STR
            || goccy_non_string(s))
    {
        return super::go_quote(s).into();
    }
    if matches!(s, "?" | "<<" | "-")
        || s.starts_with("? ")
        || s.starts_with(|c: char| "*&[{}],!|>%'\"@ `:".contains(c))
        || s.ends_with([':', ' '])
        || s.contains(['#', '\\'])
        || s.contains(": ")
        || s.contains("- ")
    {
        return format!("'{}'", s.replace('\'', "''")).into();
    }
    s.into()
}

fn block_safe(s: &str) -> bool {
    let first = s.trim_start_matches('\n');
    !first.is_empty()
        && !first.starts_with([' ', '\t'])
        && !s.ends_with(' ')
        && !s.contains(" \n")
        && !s.contains(yaml_unprintable)
}

/// go-yaml's tag output: `tag:yaml.org,2002:x` as `!!x`, local tags as written, other URIs
/// verbatim.
fn tag_text(tag: &str) -> String {
    if let Some(rest) = tag.strip_prefix("tag:yaml.org,2002:") {
        format!("!!{rest}")
    } else if tag.starts_with('!') {
        tag.to_owned()
    } else {
        format!("!<{tag}>")
    }
}

/// go-yaml's `encoder.node` tag elision for a scalar of `style`: the tag to write (empty when
/// it is the one the value resolves to) and whether the value must be quoted instead.
fn scalar_tag(tag: &str, value: &str, style: Style) -> (String, bool) {
    let short = tag_text(tag);
    if short == STR && style != Style::Plain {
        return (String::new(), false);
    }
    if short == resolve(value) {
        return (String::new(), false);
    }
    if short == STR {
        return (String::new(), true);
    }
    (short, false)
}

impl Emitter {
    fn scalar(&mut self, s: &Scalar<'_>, ctx: Ctx) {
        let simple_key = ctx == Ctx::SimpleKey;
        let a = analyze(s.value);
        let mut style = s.style;
        if simple_key && a.multiline {
            style = Style::Double;
        }
        if style == Style::Plain && (!a.block_plain || (s.value.is_empty() && simple_key)) {
            style = Style::Single;
        }
        if style == Style::Single && !a.single {
            style = Style::Double;
        }
        if style == Style::Literal && (!a.block || simple_key) {
            style = Style::Double;
        }
        self.write_tag(s.tag);
        self.increase_indent(ctx, true, false);
        match style {
            Style::Plain => {
                if !s.value.is_empty() && !self.whitespace {
                    self.put(' ');
                }
                self.write(s.value);
                if !s.value.is_empty() {
                    self.whitespace = false;
                }
                self.indention = false;
            }
            Style::Single => self.single_quoted(s.value),
            Style::Double => self.double_quoted(s.value),
            Style::Literal => self.literal(s.value, true),
        }
        self.pop_indent();
    }

    fn write_tag(&mut self, tag: &str) {
        if !tag.is_empty() {
            if !self.whitespace {
                self.put(' ');
            }
            self.write(tag);
            self.whitespace = false;
            self.indention = false;
        }
    }

    fn single_quoted(&mut self, value: &str) {
        self.write_indicator("'", true, false, false);
        let mut breaks = false;
        for c in value.chars() {
            if is_break(c) {
                if !breaks && c == '\n' {
                    self.put_break();
                }
                self.write_break(c);
                breaks = true;
            } else {
                if breaks {
                    self.write_indent();
                }
                if c == '\'' {
                    self.put('\'');
                }
                self.put(c);
                if c != ' ' {
                    self.indention = false;
                }
                breaks = false;
            }
        }
        self.write_indicator("'", false, false, false);
        self.whitespace = false;
        self.indention = false;
    }

    fn write_break(&mut self, c: char) {
        if c == '\n' {
            self.put_break();
        } else {
            self.out.push(c);
            self.column = 0;
            self.indention = true;
        }
    }

    fn double_quoted(&mut self, value: &str) {
        use std::fmt::Write;
        self.write_indicator("\"", true, false, false);
        // go-yaml checks for a BOM at the start of the value, whatever the position.
        let bom = value.starts_with('\u{feff}');
        for c in value.chars() {
            if !is_printable(c) || bom || is_break(c) || c == '"' || c == '\\' {
                self.put('\\');
                let esc = match c {
                    '\0' => Some('0'),
                    '\x07' => Some('a'),
                    '\x08' => Some('b'),
                    '\t' => Some('t'),
                    '\n' => Some('n'),
                    '\x0b' => Some('v'),
                    '\x0c' => Some('f'),
                    '\r' => Some('r'),
                    '\x1b' => Some('e'),
                    '"' => Some('"'),
                    '\\' => Some('\\'),
                    '\u{85}' => Some('N'),
                    '\u{a0}' => Some('_'),
                    '\u{2028}' => Some('L'),
                    '\u{2029}' => Some('P'),
                    _ => None,
                };
                if let Some(e) = esc {
                    self.put(e);
                } else {
                    let v = u32::from(c);
                    let _ = match v {
                        0..=0xff => write!(self.out, "x{v:02X}"),
                        0x100..=0xffff => write!(self.out, "u{v:04X}"),
                        _ => write!(self.out, "U{v:08X}"),
                    };
                    self.column += if v <= 0xff {
                        3
                    } else if v <= 0xffff {
                        5
                    } else {
                        9
                    };
                }
            } else {
                self.put(c);
            }
        }
        self.write_indicator("\"", false, false, false);
        self.whitespace = false;
        self.indention = false;
    }

    fn literal(&mut self, value: &str, indicate_indent: bool) {
        self.write_indicator("|", true, false, false);
        if indicate_indent && (value.starts_with(' ') || value.starts_with(is_break)) {
            self.write_indicator("2", false, false, false);
        }
        let mut rev = value.chars().rev();
        let chomp = match (rev.next(), rev.next()) {
            (None, _) => Some("-"),
            (Some(l), _) if !is_break(l) => Some("-"),
            (Some(_), None) => Some("+"),
            (Some(_), Some(p)) if is_break(p) => Some("+"),
            _ => None,
        };
        if let Some(h) = chomp {
            self.write_indicator(h, false, false, false);
        }
        self.put_break();
        self.whitespace = true;
        let mut breaks = true;
        for c in value.chars() {
            if is_break(c) {
                self.write_break(c);
                breaks = true;
            } else {
                if breaks {
                    self.write_indent();
                }
                self.put(c);
                self.indention = false;
                breaks = false;
            }
        }
    }
}

/// The scalar CUE's encoder builds for a data node, or `None` for containers.
fn to_scalar<'s>(node: NodeRef<'s, '_>) -> Option<Scalar<'s>> {
    let plain = |value| Scalar {
        value,
        tag: "",
        style: Style::Plain,
    };
    Some(match node.kind() {
        Kind::Null | Kind::Empty => plain("null"),
        Kind::Bool(true) => plain("true"),
        Kind::Bool(false) => plain("false"),
        Kind::Int(s) | Kind::Float(s) => plain(s),
        Kind::String(s) | Kind::DateTime(s, _) => string_scalar(s, node.multiline() == Some(true)),
        Kind::Bytes(_) | Kind::List(_) | Kind::Map(_) => return None,
    })
}

fn string_scalar(s: &str, literal: bool) -> Scalar<'_> {
    let style = if literal || s.contains('\n') {
        Style::Literal
    } else if is_yaml11_non_string(s) || resolve(s) != STR {
        Style::Double
    } else {
        Style::Plain
    };
    Scalar {
        value: s,
        tag: "",
        style,
    }
}

enum Frame<'d, 'a> {
    Seq(NodeRef<'d, 'a>, usize),
    Map(NodeRef<'d, 'a>, usize),
}

/// Encodes one document as `cue export --out yaml` does, ending in a newline.
/// `indent_sequences` is `cue`'s default; off, sequences under keys start at the key's column.
pub(crate) fn encode(node: NodeRef<'_, '_>, indent_sequences: bool) -> String {
    let goccy = super::goccy();
    let mut e = Emitter {
        out: String::new(),
        column: 0,
        whitespace: true,
        indention: true,
        indent: -1,
        indents: Vec::new(),
        compact_seq: !indent_sequences,
    };
    let mut stack: Vec<Frame<'_, '_>> = Vec::new();
    e.node(node, Ctx::Root, &mut stack, goccy);
    while let Some(top) = stack.last_mut() {
        match top {
            Frame::Seq(n, i) => {
                let Some(item) = n.items().nth(*i) else {
                    e.pop_indent();
                    stack.pop();
                    continue;
                };
                *i += 1;
                e.write_indent();
                e.write_indicator("-", true, false, true);
                e.node(item, Ctx::SeqItem, &mut stack, goccy);
            }
            Frame::Map(map, i) => {
                let Some((key_node, value)) = map.entries().nth(*i) else {
                    e.pop_indent();
                    stack.pop();
                    continue;
                };
                *i += 1;
                e.write_indent();
                if goccy {
                    let key = goccy_quote(key_node.as_str().unwrap_or_default());
                    let explicit = key.len() > 1024 && key.chars().count() > 1024;
                    if explicit {
                        e.write_indicator("?", true, false, true);
                    }
                    e.write_indicator(&key, true, false, false);
                    if explicit {
                        e.write_indent();
                    }
                    e.write_indicator(":", false, false, false);
                    let ctx = if explicit {
                        Ctx::ExplicitValue
                    } else {
                        Ctx::Value
                    };
                    e.node(value, ctx, &mut stack, goccy);
                    continue;
                }
                let key = to_scalar(key_node).unwrap_or(Scalar {
                    value: "",
                    tag: "",
                    style: Style::Plain,
                });
                let simple = !analyze(key.value).multiline && key.value.len() <= 128;
                if simple {
                    e.scalar(&key, Ctx::SimpleKey);
                    e.write_indicator(":", false, false, false);
                } else {
                    e.write_indicator("?", true, false, true);
                    e.scalar(&key, Ctx::ComplexKey);
                    e.write_indent();
                    e.write_indicator(":", true, false, true);
                }
                e.node(value, Ctx::Value, &mut stack, goccy);
            }
        }
    }
    e.write_indent();
    e.out
}

impl Emitter {
    /// Emits a scalar or empty collection, or opens a block collection on `stack`.
    fn node<'d, 'a>(
        &mut self,
        node: NodeRef<'d, 'a>,
        ctx: Ctx,
        stack: &mut Vec<Frame<'d, 'a>>,
        goccy: bool,
    ) {
        let mut user_tag = node.tag();
        if goccy {
            if let Some(tag) = user_tag.take().and_then(goccy_tag) {
                self.write_tag(&tag);
            } else if matches!(node.kind(), Kind::Bytes(_)) {
                self.write_tag("!!binary");
            }
            if let Some(s) = node.as_str() {
                if ctx != Ctx::ExplicitValue
                    && node.multiline().unwrap_or_else(|| s.contains('\n'))
                    && block_safe(s)
                {
                    self.increase_indent(ctx, true, false);
                    self.literal(s, false);
                    self.pop_indent();
                } else {
                    self.write_indicator(&goccy_quote(s), true, false, false);
                }
                return;
            }
        }
        // A collection's own tag is implied; any other is written before it.
        if let (Some(t), Kind::List(_) | Kind::Map(_)) = (user_tag, node.kind()) {
            let short = tag_text(t);
            let own = if matches!(node.kind(), Kind::List(_)) {
                "!!seq"
            } else {
                "!!map"
            };
            if short != own {
                self.write_tag(&short);
            }
        }
        match node.kind() {
            Kind::List(_) | Kind::Map(_) if node.child_ids().is_empty() => {
                let (open, close) = if matches!(node.kind(), Kind::List(_)) {
                    ("[", "]")
                } else {
                    ("{", "}")
                };
                self.write_indicator(open, true, true, false);
                self.write_indicator(close, false, false, false);
            }
            Kind::List(_) => {
                let mapping = matches!(ctx, Ctx::Value | Ctx::ExplicitValue);
                let compact = mapping && (self.column == 0 || !self.indention) && self.compact_seq;
                self.increase_indent(ctx, false, compact);
                stack.push(Frame::Seq(node, 0));
            }
            Kind::Map(_) => {
                self.increase_indent(ctx, false, false);
                stack.push(Frame::Map(node, 0));
            }
            Kind::Bytes(b) => {
                let mut value = String::new();
                crate::base64::encode_into(b, &mut value);
                if goccy {
                    self.write_indicator(
                        if value.is_empty() { "\"\"" } else { &value },
                        true,
                        false,
                        false,
                    );
                    return;
                }
                let literal = std::str::from_utf8(b).is_ok_and(|s| s.contains('\n'));
                let style = if literal {
                    Style::Literal
                } else {
                    Style::Plain
                };
                let (tag, quote) = scalar_tag(user_tag.unwrap_or("!!binary"), &value, style);
                let style = if quote { Style::Double } else { style };
                let s = Scalar {
                    value: &value,
                    tag: &tag,
                    style,
                };
                self.scalar(&s, ctx);
            }
            _ => {
                if let Some(mut s) = to_scalar(node) {
                    let tag;
                    if let Some(t) = user_tag {
                        let quote;
                        (tag, quote) = scalar_tag(t, s.value, s.style);
                        s.tag = &tag;
                        if quote {
                            s.style = Style::Double;
                        }
                    }
                    self.scalar(&s, ctx);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_like_cue() {
        use crate::data::Builder;
        use cuecue_syntax::{FileId, Span};
        let sp = Span::new(0, 0);
        let mut bld = Builder::new(FileId(0));
        let mut entries = Vec::new();
        let one = bld.scalar(Kind::Int("1".into()), sp);
        let bk = bld.string("b", sp);
        let tagged_map = bld.map(&[bk, one], sp);
        bld.tag(tagged_map, "!T");
        let str_x = bld.string("x", sp);
        bld.tag(str_x, "!S");
        let five = bld.scalar(Kind::Int("5".into()), sp);
        bld.tag(five, "!!str");
        let empty = bld.map(&[], sp);
        bld.tag(empty, "!E");
        let foo = bld.string("a b", sp);
        bld.tag(foo, "tag:yaml.org,2002:foo");
        let multi = bld.string("multi\nline", sp);
        bld.tag(multi, "!M");
        let c1 = bld.scalar(Kind::Int("1".into()), sp);
        let ck = bld.string("c", sp);
        let item = bld.map(&[ck, c1], sp);
        bld.tag(item, "!X");
        let seq = bld.list(&[item], sp);
        bld.tag(seq, "!!seq");
        for (k, v) in [
            ("a", tagged_map),
            ("s", str_x),
            ("n", five),
            ("e", empty),
            ("q", foo),
            ("m", multi),
            ("x", seq),
        ] {
            entries.push(bld.string(k, sp));
            entries.push(v);
        }
        let root = bld.map(&entries, sp);
        bld.document(root);
        let d = bld.finish();
        assert_eq!(
            encode(d.root().unwrap(), true),
            "a: !T\n  b: 1\ns: !S x\n\"n\": \"5\"\ne: !E {}\nq: !!foo a b\nm: !M |-\n  multi\n  line\n\
             x:\n  - !X\n    c: 1\n"
        );
    }

    #[test]
    fn bytes_like_cue() {
        use crate::data::Builder;
        use cuecue_syntax::{FileId, Span};
        let sp = Span::new(0, 0);
        let mut b = Builder::new(FileId(0));
        let mut entries = Vec::new();
        for (k, v) in [
            ("a", &b"hi"[..]),
            ("b", b"a\nb"),
            ("c", b""),
            ("d", b"\xff\n"),
        ] {
            entries.push(b.string(k, sp));
            entries.push(b.scalar(Kind::Bytes(v.into()), sp));
        }
        let x = b.scalar(Kind::Bytes(b"x"[..].into()), sp);
        let list = b.list(&[x], sp);
        entries.push(b.string("e", sp));
        entries.push(list);
        let root = b.map(&entries, sp);
        b.document(root);
        let d = b.finish();
        // `cue export --out yaml` of a: 'hi', b: 'a\nb', c: '', d: '\xff\n', e: ['x']
        assert_eq!(
            encode(d.root().unwrap(), true),
            "a: !!binary aGk=\nb: !!binary |-\n  YQpi\nc: !!binary\nd: !!binary /wo=\ne:\n  - !!binary eA==\n"
        );
    }

    #[test]
    fn yaml11() {
        for s in [
            "yes",
            "1:30",
            "0777",
            "1_000",
            "2001-12-14",
            "1.5",
            ".5",
            "1.",
            "+.inf",
            ".nan",
        ] {
            assert!(is_yaml11_non_string(s), "{s}");
        }
        for s in ["", "a", "1a", "-", ".", "--", "1e3", "08", "0x"] {
            assert!(!is_yaml11_non_string(s), "{s}");
        }
    }
}
