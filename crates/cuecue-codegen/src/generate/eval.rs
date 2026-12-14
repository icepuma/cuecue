//! [`SchemaValue`] over evaluated values of a [`cuecue::Context`].

use std::cell::RefCell;
use std::collections::HashSet;

use cuecue::{Constraint, Context, Kind, Literal, Reference, Selector, Value};

use super::value::{FieldInfo, SchemaValue, Shape, StructShape};

/// The context plus what generation learns while walking it.
pub(crate) struct Eval {
    cx: Context,
    /// Package of the root instance, as references name it.
    pkg: Option<String>,
    /// Generated names of the root's definitions (`#A.#B` → `A_B`).
    local: HashSet<String>,
    /// Definitions of other packages met through references: (name, value).
    pub(crate) external: Vec<(String, Value)>,
}

/// A value of an [`Eval`], with the reference it was declared by if a disjunction told us.
#[derive(Clone)]
pub(crate) struct Ev<'c> {
    e: &'c RefCell<Eval>,
    v: Value,
    r: Option<Reference>,
    /// The definition a reference points to: generate it rather than refer to it.
    target: bool,
}

/// A definition to generate.
pub(crate) struct Def<'c> {
    pub(crate) name: String,
    pub(crate) value: Ev<'c>,
    pub(crate) doc: Option<String>,
    pub(crate) rust_attr: Option<String>,
}

impl Eval {
    pub(crate) fn new(cx: Context) -> Eval {
        Eval {
            cx,
            pkg: None,
            local: HashSet::new(),
            external: Vec::new(),
        }
    }

    /// The definitions of `v` and, depth first, the definitions nested in them.
    pub(crate) fn definitions<'c>(
        e: &'c RefCell<Eval>,
        v: Value,
        prefix: &str,
        out: &mut Vec<Def<'c>>,
    ) {
        let fields = e.borrow_mut().cx.fields(v);
        for f in fields
            .into_iter()
            .filter(|f| f.is_definition() && !f.is_hidden())
        {
            let name = format!("{prefix}{}", f.name.trim_start_matches('#'));
            e.borrow_mut().local.insert(name.clone());
            let rust_attr = rust_attr(&f.attrs);
            out.push(Def {
                name: name.clone(),
                value: Ev::new(e, f.value),
                doc: f.doc,
                rust_attr,
            });
            Eval::definitions(e, f.value, &format!("{name}_"), out);
        }
    }

    /// The generated name of a reference to a definition; `None` for other references.
    fn ref_name(&mut self, r: &Reference, v: Value) -> Option<String> {
        if r.path.is_empty() || !r.path.iter().all(|p| p.starts_with('#')) {
            return None;
        }
        let name = r
            .path
            .iter()
            .map(|p| p.trim_start_matches('#'))
            .collect::<Vec<_>>()
            .join("_");
        // ponytail: the root package is whichever package the first local-looking reference
        // names; give `Eval` the root's import path if a dependency ever shadows a local name.
        let pkg = self.pkg.get_or_insert_with(|| r.package.clone());
        if self.local.contains(&name) && *pkg == r.package {
            return Some(name);
        }
        let last = r.package.rsplit(['/', ':']).next().unwrap_or_default();
        let last = last.split('@').next().unwrap_or_default();
        let name = format!("{last}_{name}");
        if !self.external.iter().any(|(n, _)| *n == name) {
            self.external.push((name.clone(), v));
        }
        Some(name)
    }
}

impl<'c> Ev<'c> {
    pub(crate) fn new(e: &'c RefCell<Eval>, v: Value) -> Ev<'c> {
        Ev {
            e,
            v,
            r: None,
            target: false,
        }
    }

    /// `v`, declared by a reference, as the definition it points to.
    pub(crate) fn target(e: &'c RefCell<Eval>, v: Value) -> Ev<'c> {
        Ev {
            target: true,
            ..Ev::new(e, v)
        }
    }

    fn at(&self, v: Value) -> Ev<'c> {
        Ev::new(self.e, v)
    }
}

fn rust_attr(attrs: &[cuecue::Attr]) -> Option<String> {
    attrs
        .iter()
        .find(|a| a.name == "rust")
        .map(|a| a.body.clone())
}

fn num_text(n: &cuecue::Num) -> String {
    let mut s = String::new();
    let _ = n.write_json(&mut s);
    s
}

impl SchemaValue for Ev<'_> {
    fn shape(&self) -> Shape<Self> {
        let mut e = self.e.borrow_mut();
        let v = self.v;
        if !self.target {
            let r = self.r.clone().or_else(|| e.cx.reference(v));
            if let Some(name) = r.and_then(|r| e.ref_name(&r, v)) {
                return Shape::Ref(name);
            }
        }
        let cx = &mut e.cx;
        if let Some(d) = cx.disjunction(v) {
            let refs = d.references.into_iter().chain(std::iter::repeat(None));
            return Shape::Disjunction {
                disjuncts: d
                    .values
                    .into_iter()
                    .zip(refs)
                    .map(|(v, r)| Ev { r, ..self.at(v) })
                    .collect(),
                default: d.default,
            };
        }
        let kind = cx.incomplete_kind(v);
        if kind.is_single()
            && let Some(lit) = cx.literal(v)
        {
            return match lit {
                Literal::Null => Shape::Null,
                Literal::Bool(b) => Shape::BoolLit(b),
                Literal::String(s) => Shape::StringLit(s),
                Literal::Bytes(_) => Shape::Bytes,
                Literal::Num(n) => Shape::NumLit {
                    text: num_text(&n),
                    float: kind != Kind::INT,
                },
            };
        }
        match kind {
            Kind::NULL => Shape::Null,
            Kind::BOOL => Shape::Bool,
            Kind::STRING => Shape::String,
            Kind::BYTES => Shape::Bytes,
            Kind::INT => int_shape(cx, v),
            Kind::FLOAT => Shape::Float { bits32: false },
            Kind::NUMBER => {
                // `float32`/`float64` are `number` bounded by the format's range.
                let bits32 = cx.constraints(v).iter().any(|c| {
                    matches!(c, Constraint::Bound { op: "<=", value: Literal::Num(n) }
                        if num_text(n).starts_with("3.4028"))
                });
                let bounded = !cx.constraints(v).is_empty();
                match (bits32, bounded) {
                    (true, _) => Shape::Float { bits32: true },
                    (false, true) => Shape::Float { bits32: false },
                    (false, false) => Shape::Number,
                }
            }
            Kind::STRUCT => self.strukt(cx, v),
            Kind::LIST => {
                let elems = cx.fields(v);
                match (cx.list_info(v), elems.is_empty()) {
                    (Some(true), true) => match cx.any_element(v) {
                        Some(t) => Shape::List(self.at(t)),
                        None => Shape::Top(Some("[...]".into())),
                    },
                    (Some(false), _) => {
                        Shape::Tuple(elems.into_iter().map(|f| self.at(f.value)).collect())
                    }
                    _ => Shape::Top(Some(kind.name())),
                }
            }
            Kind::TOP => Shape::Top(None),
            _ => Shape::Top(Some(kind.name())),
        }
    }
}

impl Ev<'_> {
    fn strukt(&self, cx: &mut Context, v: Value) -> Shape<Self> {
        let fields: Vec<FieldInfo<Self>> = cx
            .fields(v)
            .into_iter()
            .filter(|f| !f.is_definition() && !f.is_hidden())
            .map(|f| FieldInfo {
                label: f.name,
                optional: f.optional,
                value: self.at(f.value),
                doc: f.doc,
                rust_attr: rust_attr(&f.attrs),
            })
            .collect();
        // `[string]: T`, or else a single pattern over strings (`[!~"^(a)$"]: T`).
        let pattern = cx
            .string_pattern(v)
            .or_else(|| match cx.patterns(v).as_slice() {
                [(filter, value)] if cx.incomplete_kind(*filter).leq(Kind::STRING) => Some(*value),
                _ => None,
            });
        match pattern {
            Some(p) if fields.is_empty() => Shape::Map(self.at(p)),
            p => Shape::Struct(StructShape {
                fields,
                pattern: p.map(|p| self.at(p)),
                // A definition with an ellipsis still permits new fields.
                open: cx.allows(v, Selector::AnyString),
            }),
        }
    }
}

/// `int` narrowed by its bounds (`int32` is `int & >=-2147483648 & <=2147483647`).
fn int_shape<V>(cx: &mut Context, v: Value) -> Shape<V> {
    let (mut min, mut max) = (None, None);
    for c in cx.constraints(v) {
        let Constraint::Bound {
            op,
            value: Literal::Num(n),
        } = c
        else {
            continue;
        };
        let Ok(n) = num_text(&n).parse::<i128>() else {
            continue;
        };
        match op {
            ">=" => min = Some(n),
            ">" => min = Some(n + 1),
            "<=" => max = Some(n),
            "<" => max = Some(n - 1),
            _ => {}
        }
    }
    Shape::Int { min, max }
}
