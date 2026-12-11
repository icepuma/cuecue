//! Printing values as CUE syntax, like `cue eval` and `cue export --out cue`.
//!
//! The value is written as CUE text from the introspection API (fields, defaults, literals,
//! bounds, validators) and laid out by `cuecue-format`.
// ponytail: builds text and reformats it rather than a `cuecue_format::Tree`; same output, one
// extra parse. Non-concrete expressions (`a + 1`) print as their kind: the API has no
// expression syntax for values yet.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use cuecue_eval::{Constraint, Kind, Literal};

use crate::context::{Context, Value};

/// What [`Context::print`] shows: `cue eval`'s `-H`, `-O`, `-A` flags and layout.
#[derive(Clone, Debug)]
#[non_exhaustive]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent `cue eval` flags (-H, -O, -A), set one by one by hosts"
)]
pub struct PrintOptions {
    /// Hidden fields (`_a`).
    pub hidden: bool,
    /// Optional fields (`a?`).
    pub optional: bool,
    /// Field attributes.
    pub attributes: bool,
    /// Definitions (`#A`).
    pub definitions: bool,
    /// Doc comments.
    pub docs: bool,
    /// Disjunctions keep their alternatives (default marked `*`) and open lists their
    /// `...` (`cue def`), instead of defaults and closed lists (`cue eval`).
    pub schema: bool,
    /// Erroneous values print as `_|_ // path: message` (`cue eval -i`).
    pub errors: bool,
    /// The indentation unit: four spaces for `cue eval`, a tab for `--out cue`.
    pub indent: String,
}

impl Default for PrintOptions {
    /// `cue eval`'s defaults.
    fn default() -> Self {
        PrintOptions {
            hidden: false,
            optional: false,
            attributes: false,
            definitions: true,
            docs: false,
            schema: false,
            errors: false,
            indent: "    ".into(),
        }
    }
}

struct Printer<'a> {
    ctx: &'a mut Context,
    opts: &'a PrintOptions,
    out: String,
    imports: BTreeSet<String>,
}

impl Context {
    /// Prints `v` as CUE: the fields of a struct as a file body, any other value as an
    /// expression. Defaults are applied and closed lists print without `...`, as `cue eval`
    /// does.
    pub fn print(&mut self, v: Value, opts: &PrintOptions) -> String {
        let mut p = Printer {
            ctx: self,
            opts,
            out: String::new(),
            imports: BTreeSet::new(),
        };
        let v = p.resolve(v);
        if p.is_struct(v) {
            p.fields(v, 0);
        } else {
            p.value(v, 0);
        }
        p.out.push('\n');
        let mut src = String::new();
        match p.imports.len() {
            0 => {}
            1 => {
                let _ = writeln!(
                    src,
                    "import {:?}\n",
                    p.imports.first().unwrap_or(&String::new())
                );
            }
            _ => {
                src.push_str("import (\n");
                for i in &p.imports {
                    let _ = writeln!(src, "\t{i:?}");
                }
                src.push_str(")\n\n");
            }
        }
        src.push_str(&p.out);
        let fo = cuecue_format::FormatOptions {
            indent: opts.indent.clone(),
            ..cuecue_format::FormatOptions::default()
        };
        cuecue_format::format_source(&src, &fo).unwrap_or(src)
    }
}

impl Printer<'_> {
    /// The default of a disjunction, else `v`.
    fn resolve(&mut self, v: Value) -> Value {
        if self.opts.schema {
            return v;
        }
        match self.ctx.disjunction(v) {
            Some(d) => d
                .default
                .and_then(|i| d.values.get(i).copied())
                .unwrap_or(v),
            None => v,
        }
    }

    /// With [`PrintOptions::errors`], the first error of a value that is an error itself.
    fn error(&mut self, v: Value) -> Option<String> {
        if !self.opts.errors || self.ctx.incomplete_kind(v) != Kind::BOTTOM {
            return None;
        }
        let e = self.ctx.validate(v, false).err()?;
        let d = e.diagnostics.into_iter().find(|d| !d.incomplete)?;
        Some(if d.path.is_empty() {
            d.msg
        } else {
            format!("{}: {}", d.path, d.msg)
        })
    }

    fn is_struct(&mut self, v: Value) -> bool {
        self.ctx.list_info(v).is_none() && self.ctx.incomplete_kind(v) == Kind::STRUCT
    }

    fn shown(&mut self, v: Value) -> Vec<crate::Field> {
        let o = self.opts;
        self.ctx
            .fields(v)
            .into_iter()
            .filter(|f| {
                (o.hidden || !f.is_hidden())
                    && (o.optional || !f.optional)
                    && (o.definitions || !f.is_definition())
            })
            .collect()
    }

    fn indent(&mut self, depth: usize) {
        for _ in 0..depth {
            self.out.push('\t');
        }
    }

    /// The fields of struct `v`, one per line.
    fn fields(&mut self, v: Value, depth: usize) {
        let fs = self.shown(v);
        self.field_list(&fs, depth);
    }

    fn field_list(&mut self, fs: &[crate::Field], depth: usize) {
        for (i, f) in fs.iter().enumerate() {
            if i > 0 {
                self.out.push('\n');
                self.indent(depth);
            }
            if self.opts.docs
                && let Some(d) = &f.doc
            {
                for l in d.lines() {
                    if l.is_empty() {
                        self.out.push_str("//\n");
                    } else {
                        let _ = writeln!(self.out, "// {l}");
                    }
                    self.indent(depth);
                }
            }
            self.out.push_str(&f.selector);
            if f.optional {
                self.out.push('?');
            } else if f.required {
                self.out.push('!');
            }
            self.out.push_str(": ");
            let attrs = self.opts.attributes && !f.attrs.is_empty();
            let v = self.resolve(f.value);
            if let Some(e) = self.error(v) {
                let _ = write!(self.out, "_|_ // {e}");
                continue;
            }
            if !attrs && self.is_struct(v) {
                let inner = self.shown(v);
                if let [g] = inner.as_slice()
                    && !(self.opts.docs && g.doc.is_some())
                {
                    self.field_list(&inner, depth);
                    continue;
                }
                self.strukt(&inner, depth, false);
            } else {
                self.value(v, depth);
            }
            if attrs {
                for a in &f.attrs {
                    let _ = write!(self.out, " @{}({})", a.name, a.body);
                }
            }
        }
    }

    /// A struct literal; a single field stays on one line when `inline` and it fits.
    fn strukt(&mut self, fs: &[crate::Field], depth: usize, inline: bool) {
        if fs.is_empty() {
            self.out.push_str("{}");
            return;
        }
        if fs.len() == 1 || inline {
            let mark = self.out.len();
            self.out.push('{');
            self.field_list(fs, depth + 1);
            self.out.push('}');
            if fs.len() == 1 && !self.out[mark..].contains('\n') {
                return;
            }
            self.out.truncate(mark);
        }
        self.out.push_str("{\n");
        self.indent(depth + 1);
        self.field_list(fs, depth + 1);
        self.out.push('\n');
        self.indent(depth);
        self.out.push('}');
    }

    fn value(&mut self, v: Value, depth: usize) {
        let v = self.resolve(v);
        if let Some(d) = self.ctx.disjunction(v) {
            for (i, x) in d.values.into_iter().enumerate() {
                if i > 0 {
                    self.out.push_str(" | ");
                }
                if d.default == Some(i) && self.opts.schema {
                    self.out.push('*');
                }
                self.value(x, depth);
            }
            return;
        }
        if let Some(open) = self.ctx.list_info(v) {
            let elems = self.ctx.fields(v);
            let rest = if open && self.opts.schema {
                let t = self.ctx.any_element(v).map(|t| {
                    let mut p = Printer {
                        ctx: &mut *self.ctx,
                        opts: self.opts,
                        out: String::new(),
                        imports: BTreeSet::new(),
                    };
                    p.value(t, depth);
                    self.imports.append(&mut p.imports);
                    p.out
                });
                Some(t.filter(|t| t != "_").unwrap_or_default())
            } else {
                None
            };
            let mark = self.out.len();
            self.list(&elems, rest.as_deref(), depth, false);
            // Like Go's printer: a list that does not fit in the line width breaks.
            let line = &self.out[self.out[..mark].rfind('\n').map_or(0, |i| i + 1)..];
            let width: usize = line.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum();
            if !line.contains('\n') && width > 120 && !elems.is_empty() {
                self.out.truncate(mark);
                self.list(&elems, rest.as_deref(), depth, true);
            }
            return;
        }
        if self.is_struct(v) {
            let fs = self.shown(v);
            self.strukt(&fs, depth, true);
            return;
        }
        if let Some(l) = self.ctx.literal(v) {
            self.literal(&l, depth);
            return;
        }
        let k = self.ctx.incomplete_kind(v);
        let cs = self.ctx.constraints(v);
        if cs.is_empty() {
            self.out.push_str(&kind(k));
            return;
        }
        let implied = cs.iter().fold(Kind::BOTTOM, |acc, c| match c {
            Constraint::Bound { op, value } => match (*op, value) {
                ("=~" | "!~", _) | (_, Literal::String(_)) => acc | Kind::STRING,
                ("!=" | "==", _) => acc,
                _ => acc | Kind::NUMBER,
            },
            Constraint::Validator { .. } => acc,
        });
        if implied != Kind::BOTTOM && implied != k {
            self.out.push_str(&kind(k));
            self.out.push_str(" & ");
        }
        for (i, c) in cs.iter().enumerate() {
            if i > 0 {
                self.out.push_str(" & ");
            }
            match c {
                Constraint::Bound { op, value } => {
                    self.out.push_str(op);
                    self.literal(value, depth);
                }
                Constraint::Validator { name, args } => {
                    if let Some((path, _)) = name.rsplit_once('.') {
                        let short = path.rsplit('/').next().unwrap_or(path);
                        self.imports.insert(path.to_owned());
                        let f = &name[path.len() + 1..];
                        let _ = write!(self.out, "{short}.{f}");
                    } else {
                        self.out.push_str(name);
                    }
                    self.out.push('(');
                    for (j, a) in args.iter().enumerate() {
                        if j > 0 {
                            self.out.push_str(", ");
                        }
                        self.literal(a, depth);
                    }
                    self.out.push(')');
                }
            }
        }
    }

    fn list(&mut self, elems: &[crate::Field], rest: Option<&str>, depth: usize, broken: bool) {
        // An erroneous element (`cue eval -i`) gets its own line and comment.
        if !broken && elems.iter().any(|e| self.error(e.value).is_some()) {
            return self.list(elems, rest, depth, true);
        }
        self.out.push('[');
        let d = depth + usize::from(broken);
        for (i, e) in elems.iter().enumerate() {
            if broken {
                self.out.push('\n');
                self.indent(d);
            } else if i > 0 {
                self.out.push_str(", ");
            }
            let x = self.resolve(e.value);
            if let Some(err) = self.error(x) {
                let _ = write!(self.out, "_|_, // {err}");
                continue;
            }
            if self.is_struct(x) {
                let fs = self.shown(x);
                self.strukt(&fs, d, true);
            } else {
                self.value(x, d);
            }
            if broken {
                self.out.push(',');
            }
        }
        if let Some(r) = rest {
            if broken {
                self.out.push('\n');
                self.indent(d);
            } else if !elems.is_empty() {
                self.out.push_str(", ");
            }
            self.out.push_str("...");
            self.out.push_str(r);
        }
        if broken {
            self.out.push('\n');
            self.indent(depth);
        }
        self.out.push(']');
    }

    fn literal(&mut self, l: &Literal, depth: usize) {
        match l {
            Literal::Null => self.out.push_str("null"),
            Literal::Bool(b) => self.out.push_str(if *b { "true" } else { "false" }),
            Literal::Num(n) => self.out.push_str(&n.to_cue()),
            Literal::String(s) => {
                let s = string(s, depth, &self.opts.indent);
                self.out.push_str(&s);
            }
            Literal::Bytes(b) => self.out.push_str(&bytes(b)),
        }
    }
}

/// A kind as a CUE expression (`int`, `int | string`, `_`).
fn kind(k: Kind) -> String {
    if k == Kind::BOTTOM {
        return "_".into();
    }
    k.name()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .replace('|', " | ")
}

fn escape(o: &mut String, s: &str, multiline: bool) {
    for c in s.chars() {
        match c {
            '"' if !multiline => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' if !multiline => o.push_str("\\t"),
            '\t' => o.push('\t'),
            '\r' => o.push_str("\\r"),
            '\u{7}' => o.push_str("\\a"),
            '\u{8}' => o.push_str("\\b"),
            '\u{c}' => o.push_str("\\f"),
            '\u{b}' => o.push_str("\\v"),
            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => {
                let n = c as u32;
                if n < 0x10000 {
                    let _ = write!(o, "\\u{n:04x}");
                } else {
                    let _ = write!(o, "\\U{n:08x}");
                }
            }
            c => o.push(c),
        }
    }
}

/// The `#` count that lets `s` be written raw: no `"#…` or `\#…` (`"""#…` in a block).
fn hashes(s: &str, multiline: bool) -> String {
    let mut h = String::new();
    loop {
        let q = if multiline {
            format!("\"\"\"{h}")
        } else {
            format!("\"{h}")
        };
        if !s.contains(&q) && !s.contains(&format!("\\{h}")) {
            return h;
        }
        h.push('#');
    }
}

/// A string as `cue` writes it: `"…"`, `#"…"#` when that avoids escapes, and `"""` blocks
/// (indented one level past `depth`) for multi-line text.
fn string(s: &str, depth: usize, unit: &str) -> String {
    let multiline = s.contains('\n');
    let ctrl = s
        .chars()
        .any(|c| (c.is_control() && c != '\n') || c == '\u{2028}' || c == '\u{2029}');
    if !multiline {
        let mut o = String::new();
        if ctrl || !s.contains(['"', '\\']) {
            o.push('"');
            escape(&mut o, s, false);
            o.push('"');
            return o;
        }
        let h = hashes(s, false);
        return format!("{h}\"{s}\"{h}");
    }
    if ctrl && s.contains("\"\"\"") {
        let mut o = String::from("\"");
        escape(&mut o, s, false);
        o.push('"');
        return o;
    }
    let pad = unit.repeat(depth + 1);
    let h = if ctrl { String::new() } else { hashes(s, true) };
    let mut o = format!("{h}\"\"\"\n");
    for line in s.split('\n') {
        if !line.is_empty() {
            o.push_str(&pad);
            if h.is_empty() {
                escape(&mut o, line, true);
            } else {
                o.push_str(line);
            }
        }
        o.push('\n');
    }
    if s.ends_with('\n') {
        o.pop();
        o.push('\n');
    }
    o.push_str(&pad);
    o.push_str("\"\"\"");
    o.push_str(&h);
    o
}

fn bytes(b: &[u8]) -> String {
    let mut o = String::from("'");
    for &c in b {
        match c {
            b'\'' => o.push_str("\\'"),
            b'\\' => o.push_str("\\\\"),
            b'\n' => o.push_str("\\n"),
            0x20..=0x7e => o.push(char::from(c)),
            _ => {
                let _ = write!(o, "\\x{c:02x}");
            }
        }
    }
    o.push('\'');
    o
}
