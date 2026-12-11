//! [`SchemaValue`] over the syntax tree of one file: a stand-in until evaluated values have
//! introspection. It understands what schemas are usually written with (definitions, struct and
//! list literals, disjunctions, defaults, bounds, predeclared types, references to top-level
//! definitions) and reports anything else as `Shape::Top`.

use std::collections::HashMap;

use cuecue_syntax::{Ast, BinaryOp, Constraint, Decl, ExprId, ExprKind, Label, UnaryOp};

use super::value::{FieldInfo, SchemaValue, Shape, StructShape};

/// A parsed file and its top-level definitions.
pub(crate) struct File<'a> {
    ast: &'a Ast,
    src: &'a str,
    defs: HashMap<&'a str, ExprId>,
}

/// An expression of a [`File`].
#[derive(Clone, Copy)]
pub(crate) struct Syn<'a> {
    f: &'a File<'a>,
    e: ExprId,
}

/// A top-level definition.
pub(crate) struct Def<'a> {
    /// Without the `#`.
    pub(crate) name: String,
    pub(crate) value: Syn<'a>,
    pub(crate) doc: Option<String>,
    pub(crate) rust_attr: Option<String>,
}

impl<'a> File<'a> {
    /// Indexes the top-level definitions; `Err(name)` if one is declared twice.
    pub(crate) fn new(ast: &'a Ast, src: &'a str) -> Result<File<'a>, String> {
        let mut defs = HashMap::new();
        for d in &ast[ast.file.decls] {
            if let Decl::Field(fl) = d
                && let Some(n) = ident_label(ast, fl.label)
                && let Some(n) = n.strip_prefix('#')
                && defs.insert(n, fl.value).is_some()
            {
                return Err(n.to_owned());
            }
        }
        Ok(File { ast, src, defs })
    }

    pub(crate) fn definitions(&'a self) -> Vec<Def<'a>> {
        let mut out = Vec::new();
        for id in self.ast.file.decls.ids() {
            if let Decl::Field(fl) = self.ast.decl(id)
                && let Some(n) = ident_label(self.ast, fl.label)
                && let Some(n) = n.strip_prefix('#')
            {
                out.push(Def {
                    name: n.to_owned(),
                    value: Syn {
                        f: self,
                        e: fl.value,
                    },
                    doc: self.doc(id),
                    rust_attr: self.rust_attr(fl.attrs),
                });
            }
        }
        out
    }

    fn doc(&self, id: cuecue_syntax::DeclId) -> Option<String> {
        let g = self.ast.doc_comment(id)?;
        let lines: Vec<&str> = self.ast[g.comments]
            .iter()
            .map(|s| {
                let t = s.text(self.src).trim_start_matches("//");
                t.strip_prefix(' ').unwrap_or(t)
            })
            .collect();
        Some(lines.join("\n"))
    }

    fn rust_attr(&self, attrs: cuecue_syntax::Slice<cuecue_syntax::Attribute>) -> Option<String> {
        self.ast[attrs]
            .iter()
            .find(|a| a.name(self.src) == "rust")
            .map(|a| a.body(self.src).to_owned())
    }

    fn at(&'a self, e: ExprId) -> Syn<'a> {
        Syn { f: self, e }
    }

    fn string(&self, e: ExprId) -> Option<String> {
        let t = self.ast[e].span.text(self.src);
        cuecue_syntax::literal::unquote(t).ok()?.into_string().ok()
    }

    fn int(&self, e: ExprId) -> Option<i128> {
        match self.ast[e].kind {
            ExprKind::Int => parse_int(self.ast[e].span.text(self.src)),
            ExprKind::Unary {
                op: UnaryOp::Neg,
                x,
            } => self.int(x).map(|n| -n),
            ExprKind::Paren(x) => self.int(x),
            _ => None,
        }
    }
}

fn ident_label(ast: &Ast, l: Label) -> Option<&str> {
    match l {
        Label::Ident(i) => Some(ast.name(i.name)),
        _ => None,
    }
}

fn parse_int(t: &str) -> Option<i128> {
    let t = t.replace('_', "");
    let (radix, digits) = match t.get(..2) {
        Some("0x" | "0X") => (16, &t[2..]),
        Some("0o" | "0O") => (8, &t[2..]),
        Some("0b" | "0B") => (2, &t[2..]),
        _ => (10, t.as_str()),
    };
    i128::from_str_radix(digits, radix).ok()
}

fn predeclared<V>(name: &str) -> Option<Shape<V>> {
    let int = |lo: i128, hi: i128| Shape::Int {
        min: Some(lo),
        max: Some(hi),
    };
    Some(match name {
        "bool" => Shape::Bool,
        "string" => Shape::String,
        "bytes" => Shape::Bytes,
        "number" => Shape::Number,
        "float" | "float64" => Shape::Float { bits32: false },
        "float32" => Shape::Float { bits32: true },
        "int" => Shape::Int {
            min: None,
            max: None,
        },
        "uint" => Shape::Int {
            min: Some(0),
            max: None,
        },
        "int8" => int(i8::MIN.into(), i8::MAX.into()),
        "int16" => int(i16::MIN.into(), i16::MAX.into()),
        "int32" => int(i32::MIN.into(), i32::MAX.into()),
        "int64" => int(i64::MIN.into(), i64::MAX.into()),
        "int128" => int(i128::MIN, i128::MAX),
        "uint8" | "byte" => int(0, u8::MAX.into()),
        "uint16" => int(0, u16::MAX.into()),
        "uint32" => int(0, u32::MAX.into()),
        "uint64" => int(0, u64::MAX.into()),
        "uint128" => int(0, i128::MAX),
        "rune" => int(0, 0x0010_FFFF),
        "_" => Shape::Top(None),
        _ => return None,
    })
}

impl Syn<'_> {
    fn top(&self) -> Shape<Self> {
        Shape::Top(Some(self.f.ast[self.e].span.text(self.f.src).to_owned()))
    }

    fn strukt(&self, decls: cuecue_syntax::Slice<Decl>) -> Shape<Self> {
        let (ast, f) = (self.f.ast, self.f);
        let mut fields = Vec::new();
        let mut embeds = Vec::new();
        let mut open = false;
        let mut pattern = None;
        for id in decls.ids() {
            match *ast.decl(id) {
                Decl::Field(fl) => {
                    let label = match fl.label {
                        Label::Ident(i) => ast.name(i.name).to_owned(),
                        Label::String(e) => match f.string(e) {
                            Some(s) => s,
                            None => return self.top(),
                        },
                        Label::Pattern(_) => {
                            pattern = Some(fl.value);
                            continue;
                        }
                        _ => return self.top(),
                    };
                    // Definitions and hidden fields are not data.
                    if label.starts_with('#') || label.starts_with('_') {
                        continue;
                    }
                    fields.push(FieldInfo {
                        label,
                        optional: fl.constraint == Constraint::Optional,
                        value: f.at(fl.value),
                        doc: f.doc(id),
                        rust_attr: f.rust_attr(fl.attrs),
                    });
                }
                Decl::Embed(e) => embeds.push(f.at(e)),
                Decl::Ellipsis(_) => open = true,
                Decl::Let { .. } | Decl::Attribute(_) => {}
                _ => return self.top(),
            }
        }
        match pattern {
            Some(p) if fields.is_empty() && embeds.is_empty() => Shape::Map(f.at(p)),
            pattern => Shape::Struct(StructShape {
                fields,
                embeds,
                pattern: pattern.map(|p| f.at(p)),
                open,
            }),
        }
    }

    /// A conjunction: bounds narrow an int, other constraints are dropped, and several
    /// structs/references become embeddings.
    fn conjunction(&self) -> Shape<Self> {
        let mut terms = Vec::new();
        flatten(self.f.ast, self.e, BinaryOp::And, &mut terms);
        let (mut min, mut max): (Option<i128>, Option<i128>) = (None, None);
        let mut bases: Vec<Shape<Self>> = Vec::new();
        let mut structs = Vec::new();
        for &t in &terms {
            let mut t = t;
            while let ExprKind::Paren(x) = self.f.ast[t].kind {
                t = x;
            }
            match self.f.ast[t].kind {
                ExprKind::Unary { op, x } => {
                    let n = self.f.int(x);
                    match (op, n) {
                        (UnaryOp::Geq, Some(n)) => min = Some(min.map_or(n, |m| m.max(n))),
                        (UnaryOp::Gtr, Some(n)) => min = Some(min.map_or(n + 1, |m| m.max(n + 1))),
                        (UnaryOp::Leq, Some(n)) => max = Some(max.map_or(n, |m| m.min(n))),
                        (UnaryOp::Lss, Some(n)) => max = Some(max.map_or(n - 1, |m| m.min(n - 1))),
                        (UnaryOp::Mat | UnaryOp::NMat, _) => bases.push(Shape::String),
                        _ => {}
                    }
                }
                // Validators such as `strings.MinRunes(1)` constrain without changing the type.
                ExprKind::Call { .. } => {}
                _ => {
                    let s = self.f.at(t);
                    match s.shape() {
                        Shape::Ref(_) | Shape::Struct(_) => structs.push(s),
                        // `_ & x` is `x`; unknown terms are taken as constraints.
                        Shape::Top(_) => {}
                        sh => bases.push(sh),
                    }
                }
            }
        }
        if structs.len() == 1 && bases.is_empty() {
            return structs[0].shape();
        }
        if !structs.is_empty() {
            return Shape::Struct(StructShape {
                fields: Vec::new(),
                embeds: structs,
                pattern: None,
                open: false,
            });
        }
        let bounded = min.is_some() || max.is_some();
        // The most specific base wins (`string & =~"x"` → string, `int8 & >=0` → int8 ∩ >=0).
        let base = bases
            .into_iter()
            .reduce(|a, b| if matches!(a, Shape::String) { b } else { a });
        match base {
            Some(Shape::Int { min: lo, max: hi }) => Shape::Int {
                min: max_opt(lo, min),
                max: min_opt(hi, max),
            },
            Some(b) => b,
            None if bounded => Shape::Number,
            None => self.top(),
        }
    }
}

fn max_opt(a: Option<i128>, b: Option<i128>) -> Option<i128> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

fn min_opt(a: Option<i128>, b: Option<i128>) -> Option<i128> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn flatten(ast: &Ast, e: ExprId, op: BinaryOp, out: &mut Vec<ExprId>) {
    match ast[e].kind {
        ExprKind::Binary { op: o, x, y } if o == op => {
            flatten(ast, x, op, out);
            flatten(ast, y, op, out);
        }
        ExprKind::Paren(x) if matches!(ast[x].kind, ExprKind::Binary { op: o, .. } if o == op) => {
            flatten(ast, x, op, out);
        }
        _ => out.push(e),
    }
}

impl SchemaValue for Syn<'_> {
    fn shape(&self) -> Shape<Self> {
        let f = self.f;
        let ast = f.ast;
        match ast[self.e].kind {
            ExprKind::Paren(x) => f.at(x).shape(),
            ExprKind::Null => Shape::Null,
            ExprKind::Bool(b) => Shape::BoolLit(b),
            ExprKind::Int | ExprKind::Float => Shape::NumLit {
                text: ast[self.e].span.text(f.src).to_owned(),
                float: matches!(ast[self.e].kind, ExprKind::Float),
            },
            ExprKind::Unary {
                op: UnaryOp::Neg,
                x,
            } if matches!(ast[x].kind, ExprKind::Int | ExprKind::Float) => Shape::NumLit {
                text: ast[self.e].span.text(f.src).to_owned(),
                float: matches!(ast[x].kind, ExprKind::Float),
            },
            ExprKind::String => match f.string(self.e) {
                Some(s) => Shape::StringLit(s),
                None => Shape::Bytes,
            },
            ExprKind::Ident(sym) => {
                let n = ast.name(sym);
                if let Some(d) = n.strip_prefix('#')
                    && f.defs.contains_key(d)
                {
                    return Shape::Ref(d.to_owned());
                }
                predeclared(n).unwrap_or_else(|| self.top())
            }
            ExprKind::Struct { decls, .. } => self.strukt(decls),
            ExprKind::List { elems, .. } => {
                let es = &ast[elems];
                match es {
                    [e] if let ExprKind::Ellipsis(t) = ast[*e].kind => match t {
                        Some(t) => Shape::List(f.at(t)),
                        None => Shape::List(Syn { f, e: *e }),
                    },
                    _ if es.iter().all(|e| {
                        !matches!(
                            ast[*e].kind,
                            ExprKind::Ellipsis(_) | ExprKind::Comprehension(_)
                        )
                    }) =>
                    {
                        Shape::Tuple(es.iter().map(|e| f.at(*e)).collect())
                    }
                    _ => self.top(),
                }
            }
            // A bare `...` (used above as the element of `[...]`) is top.
            ExprKind::Ellipsis(None) => Shape::Top(None),
            ExprKind::Binary {
                op: BinaryOp::Or, ..
            } => {
                let mut terms = Vec::new();
                flatten(ast, self.e, BinaryOp::Or, &mut terms);
                let mut default = None;
                let disjuncts = terms
                    .iter()
                    .enumerate()
                    .map(|(i, &t)| match ast[t].kind {
                        ExprKind::Unary {
                            op: UnaryOp::Default,
                            x,
                        } => {
                            default = Some(i);
                            f.at(x)
                        }
                        _ => f.at(t),
                    })
                    .collect();
                Shape::Disjunction { disjuncts, default }
            }
            ExprKind::Binary {
                op: BinaryOp::And, ..
            }
            | ExprKind::Unary {
                op: UnaryOp::Geq | UnaryOp::Gtr | UnaryOp::Leq | UnaryOp::Lss,
                ..
            } => self.conjunction(),
            ExprKind::Unary {
                op: UnaryOp::Mat | UnaryOp::NMat,
                ..
            } => Shape::String,
            _ => self.top(),
        }
    }
}
