//! `@tag` injection (`cue -t key=value`, `-T`), after Go's `cue/load/tags.go`.
//!
//! Go replaces a tagged field's value `v` by `v & injected` in the AST. cuecue's AST is
//! immutable, so the loader rewrites the source instead: `a: v @tag(a)` becomes
//! `a:(v) & "x" @tag(a)`, taking the `(` from the blank before `v` where there is one so that
//! every original token keeps its line and column. The inserted ranges are recorded in
//! [`File::injected`](crate::File) (`cue` gives injected values no position).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use cuecue_syntax::{Ast, Attribute, Field, Span};

use crate::attr::{is_ident, lookup, parse_body};
use crate::config::TagVar;
use crate::error::LoadError;
use crate::instance::{File, Instance};
use crate::loader::Loader;
use crate::walk::{self, Ctx, Visitor};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TagKind {
    String,
    Int,
    Number,
    Bool,
}

/// A `@tag(...)` on a field.
#[derive(Clone, Debug)]
pub(crate) struct Tag {
    pub(crate) key: String,
    pub(crate) kind: TagKind,
    pub(crate) shorthands: Vec<String>,
    pub(crate) var: Option<String>,
    /// The tagged field's value.
    pub(crate) value: Span,
}

/// A misplaced or malformed `@tag`, with the attribute's offset.
pub(crate) type TagError = (String, u32);

struct Finder<'a> {
    src: &'a str,
    tags: Vec<Tag>,
    errs: Vec<TagError>,
}

impl Finder<'_> {
    fn attr(&mut self, a: Attribute, ctx: Ctx) {
        if a.name(self.src) != "tag" {
            return;
        }
        if let Some(why) = ctx.invalid {
            self.errs.push((why.to_owned(), a.span.start));
            return;
        }
        let fields = parse_body(a.body(self.src));
        let key = fields
            .first()
            .filter(|f| f.key.is_none())
            .map_or("", |f| f.value.as_str());
        if !is_ident(key) {
            self.errs
                .push((format!("invalid identifier {key:?}"), a.span.start));
            return;
        }
        let kind = match lookup(&fields, 1, "type") {
            None | Some("string") => TagKind::String,
            Some("int") => TagKind::Int,
            Some("number") => TagKind::Number,
            Some("bool") => TagKind::Bool,
            Some(t) => {
                self.errs
                    .push((format!("invalid type {t:?}"), a.span.start));
                return;
            }
        };
        let mut shorthands = Vec::new();
        if let Some(s) = lookup(&fields, 1, "short") {
            for s in s.split('|') {
                if s.is_empty() || s.contains('=') {
                    self.errs
                        .push((format!("invalid shorthand {s:?}"), a.span.start));
                    return;
                }
                shorthands.push(s.to_owned());
            }
        }
        self.tags.push(Tag {
            key: key.to_owned(),
            kind,
            shorthands,
            var: lookup(&fields, 1, "var").map(str::to_owned),
            value: Span::new(0, 0),
        });
    }
}

struct FieldFinder<'a, 'b> {
    ast: &'b Ast,
    inner: Finder<'a>,
}

impl Visitor for FieldFinder<'_, '_> {
    fn field(&mut self, f: &Field, ctx: Ctx) {
        for &a in &self.ast[f.attrs] {
            let n = self.inner.tags.len();
            self.inner.attr(a, ctx);
            if let Some(t) = self.inner.tags.get_mut(n) {
                t.value = self.ast[f.value].span;
            }
        }
    }
}

/// The `@tag`s of a file and the errors for misplaced ones.
pub(crate) fn find_tags(ast: &Ast, src: &str) -> (Vec<Tag>, Vec<TagError>) {
    let mut v = FieldFinder {
        ast,
        inner: Finder {
            src,
            tags: Vec::new(),
            errs: Vec::new(),
        },
    };
    walk::decls(ast, &ast[ast.file.decls], Ctx::default(), &mut v);
    (v.inner.tags, v.inner.errs)
}

/// A CUE string literal for `s`.
pub(crate) fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Whether `s` is a CUE number literal, and whether an integer (Go's `literal.ParseNum`).
fn number(s: &str) -> Result<bool, String> {
    let text = format!("_x: {s}\n");
    let p = cuecue_syntax::parse_file(&text, cuecue_syntax::FileId(0));
    let ast = &p.ast;
    let ok_kind = |e: cuecue_syntax::ExprId| match ast[e].kind {
        cuecue_syntax::ExprKind::Int => Some(true),
        cuecue_syntax::ExprKind::Float => Some(false),
        _ => None,
    };
    if p.diagnostics.is_empty()
        && let [cuecue_syntax::Decl::Field(f)] = &ast[ast.file.decls]
    {
        let e = match ast[f.value].kind {
            cuecue_syntax::ExprKind::Unary {
                op: cuecue_syntax::UnaryOp::Neg | cuecue_syntax::UnaryOp::Pos,
                x,
            } => x,
            _ => f.value,
        };
        if ast[f.value].span.text(&text) == s
            && let Some(int) = ok_kind(e)
        {
            return Ok(int);
        }
    }
    Err(
        if s.starts_with(|c: char| c.is_ascii_digit() || c == '.' || c == '-' || c == '+') {
            format!("invalid number {s:?}")
        } else {
            format!("illegal number start {s:?}")
        },
    )
}

/// The CUE expression text injected for `-t key=value` (Go's `cli.ParseValue`).
pub(crate) fn value_expr(name: &str, value: &str, kind: TagKind) -> Result<String, String> {
    match kind {
        TagKind::String => Ok(quote(value)),
        TagKind::Int | TagKind::Number => match number(value) {
            Ok(true) => Ok(value.to_owned()),
            Ok(false) if kind == TagKind::Number => Ok(value.to_owned()),
            Ok(false) => Err(format!("invalid int {value:?} for injection tag {name:?}")),
            Err(e) => Err(format!("invalid number for injection tag {name:?}: {e}")),
        },
        TagKind::Bool => match value.trim() {
            "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok("true".into()),
            "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok("false".into()),
            v => Err(format!("invalid boolean {v:?} for injection tag {name:?}")),
        },
    }
}

/// The CUE expression text for a tag variable.
pub(crate) fn var_expr(v: &TagVar) -> String {
    match v {
        TagVar::String(s) => quote(s),
        TagVar::Int(s) => s.clone(),
    }
}

/// Applies injections (`value span`, expression text), in order, to `src`. Returns the new
/// source and the inserted ranges.
pub(crate) fn rewrite(src: &str, injections: &[(Span, String)]) -> (String, Vec<Span>) {
    // (offset, is_close, order, text)
    let mut events: Vec<(u32, bool, usize, String)> = Vec::new();
    for (i, (span, x)) in injections.iter().enumerate() {
        // An empty span inserts a declaration (an `@embed` declaration attribute).
        if span.start == span.end {
            events.push((span.start, true, i, format!("{x}, ")));
            continue;
        }
        events.push((span.start, false, i, "(".into()));
        events.push((span.end, true, i, format!(") & {x}")));
    }
    // At one offset, closes come before opens; opens of later injections go outside earlier
    // ones (so they nest), closes in injection order.
    events.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(b.1.cmp(&a.1))
            .then(if a.1 { a.2.cmp(&b.2) } else { b.2.cmp(&a.2) })
    });
    let mut out = String::with_capacity(src.len() + injections.len() * 8);
    let mut injected = Vec::new();
    let mut pos = 0usize;
    for (off, close, _, text) in events {
        let off = off as usize;
        let mut upto = off;
        // Reuse a blank before an opening paren to keep columns.
        if !close && upto > pos && src.as_bytes()[upto - 1] == b' ' {
            upto -= 1;
        }
        out.push_str(&src[pos..upto]);
        let start = u32::try_from(out.len()).unwrap_or(u32::MAX);
        out.push_str(&text);
        injected.push(Span::new(
            start,
            u32::try_from(out.len()).unwrap_or(u32::MAX),
        ));
        pos = off;
    }
    out.push_str(&src[pos..]);
    (out, injected)
}

impl Loader<'_> {
    pub(crate) fn inject_tags(&self, out: &mut [Instance]) -> Result<(), LoadError> {
        if self.cfg.tags.is_empty() && self.cfg.tag_vars.is_none() {
            return Ok(());
        }
        let loc = self.main_loc();
        // (file path, tag), each file once.
        let mut found: Vec<(File, Tag)> = Vec::new();
        let mut seen = BTreeSet::new();
        let mut find_errs: Vec<LoadError> = Vec::new();
        for inst in out.iter() {
            for f in &inst.files {
                if !seen.insert(f.path.clone()) {
                    continue;
                }
                let (ts, errs) = find_tags(&f.parsed.ast, &f.src);
                find_errs.extend(
                    errs.into_iter()
                        .map(|(m, off)| LoadError::at(m, self.pos(&loc, f, off))),
                );
                found.extend(ts.into_iter().map(|t| (f.clone(), t)));
            }
        }
        // Like `cue`, report injection errors before misplaced tags.
        let inj = match self.injections(&found) {
            Err(e) => {
                find_errs.insert(0, e);
                return Err(LoadError::join(find_errs).unwrap_or_else(|| LoadError::new("")));
            }
            Ok(inj) => inj,
        };
        if let Some(e) = LoadError::join(find_errs) {
            return Err(e);
        }
        if inj.is_empty() {
            return Ok(());
        }
        let mut new_files: HashMap<String, File> = HashMap::new();
        for (path, list) in inj {
            let Some((f, _)) = found.iter().find(|(f, _)| f.path == path) else {
                continue;
            };
            let (src, spans) = rewrite(&f.src, &list);
            let nf = self.parse_src(path.clone(), src, f.language_version.clone(), spans);
            new_files.insert(path, (*nf).clone());
        }
        for inst in out.iter_mut() {
            for f in &mut inst.files {
                if let Some(nf) = new_files.get(&f.path) {
                    f.clone_from(nf);
                }
            }
        }
        Ok(())
    }

    /// The source edits for `-t` and tag variables, by file path.
    #[allow(clippy::type_complexity)]
    fn injections(
        &self,
        found: &[(File, Tag)],
    ) -> Result<BTreeMap<String, Vec<(cuecue_syntax::Span, String)>>, LoadError> {
        let mut inj: BTreeMap<String, Vec<(cuecue_syntax::Span, String)>> = BTreeMap::new();
        let mut replaced = vec![false; found.len()];
        for s in &self.cfg.tags {
            let mut any = false;
            if let Some((name, val)) = s.split_once('=') {
                for (i, (f, t)) in found.iter().enumerate() {
                    if t.key == name {
                        any = true;
                        let x = value_expr(name, val, t.kind).map_err(LoadError::new)?;
                        inj.entry(f.path.clone()).or_default().push((t.value, x));
                        replaced[i] = true;
                    }
                }
                if !any {
                    return Err(LoadError::new(format!("no tag for {name:?}")));
                }
            } else {
                any = self.used_tags.borrow().contains(s);
                for (i, (f, t)) in found.iter().enumerate() {
                    if t.shorthands.iter().any(|x| x == s) {
                        any = true;
                        let x = value_expr(&t.key, s, t.kind).map_err(LoadError::new)?;
                        inj.entry(f.path.clone()).or_default().push((t.value, x));
                        replaced[i] = true;
                    }
                }
                if !any {
                    return Err(LoadError::new(format!("tag {s:?} not used in any file")));
                }
            }
        }
        if let Some(vars) = &self.cfg.tag_vars {
            for (i, (f, t)) in found.iter().enumerate() {
                let Some(var) = t.var.as_ref().filter(|_| !replaced[i]) else {
                    continue;
                };
                let v = vars
                    .get(var)
                    .ok_or_else(|| LoadError::new(format!("tag variable '{var}' not found")))?;
                inj.entry(f.path.clone())
                    .or_default()
                    .push((t.value, var_expr(v)));
            }
        }
        Ok(inj)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuecue_syntax::parse_file;

    fn tags(src: &str) -> (Vec<Tag>, Vec<TagError>) {
        let p = parse_file(src, cuecue_syntax::FileId(0));
        find_tags(&p.ast, src)
    }

    #[test]
    fn finds_tags() {
        let src = "a: string @tag(a)\nb: {c: int @tag(c, type=int, short=x|y)}\nl: [{d: 1 @tag(d)}]\ne?: 1 @tag(e)\n";
        let (t, e) = tags(src);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].value.text(src), "string");
        assert_eq!(t[1].kind, TagKind::Int);
        assert_eq!(t[1].shorthands, ["x", "y"]);
        let msgs: Vec<_> = e.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(
            msgs,
            [
                "@tag not allowed within lists",
                "@tag not allowed within field constraint"
            ]
        );
    }

    #[test]
    fn values() {
        assert_eq!(
            value_expr("a", "x\"y", TagKind::String).unwrap(),
            r#""x\"y""#
        );
        assert_eq!(value_expr("b", "0x10", TagKind::Int).unwrap(), "0x10");
        assert_eq!(value_expr("b", "-3", TagKind::Int).unwrap(), "-3");
        assert_eq!(
            value_expr("b", "1.5", TagKind::Int).unwrap_err(),
            "invalid int \"1.5\" for injection tag \"b\""
        );
        assert_eq!(
            value_expr("b", "abc", TagKind::Int).unwrap_err(),
            "invalid number for injection tag \"b\": illegal number start \"abc\""
        );
        assert_eq!(value_expr("d", "T", TagKind::Bool).unwrap(), "true");
    }

    #[test]
    fn rewrites_keep_columns() {
        let src = "a: *\"x\" | \"y\" @tag(a)\nb:1 @tag(b)\n";
        let p = parse_file(src, cuecue_syntax::FileId(0));
        let (t, _) = find_tags(&p.ast, src);
        let inj: Vec<_> = t
            .iter()
            .map(|t| (t.value, quote(&t.key)))
            .chain([(t[0].value, "\"z\"".to_owned())])
            .collect();
        let (out, spans) = rewrite(src, &inj);
        assert_eq!(
            out,
            "a:((*\"x\" | \"y\") & \"a\") & \"z\" @tag(a)\nb:(1) & \"b\" @tag(b)\n"
        );
        assert_eq!(spans.len(), 6);
        assert_eq!(
            parse_file(&out, cuecue_syntax::FileId(0)).diagnostics,
            [] as [cuecue_syntax::Diagnostic; 0]
        );
    }
}
