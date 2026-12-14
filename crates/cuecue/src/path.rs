//! Typed and textual paths, following Go CUE's cue/path.go.
use crate::{Context, Error, Selector, Value};
use cuecue_syntax::{Decl, ExprId, ExprKind, FileId, literal::unquote, parse_expr};

impl Context {
    /// The selectors from the root to this value. Field names are unquoted.
    pub fn path(&self, v: Value) -> Vec<Selector<'_>> {
        self.path_labels(v)
            .into_iter()
            .map(|l| self.rt.path_selector(l))
            .collect()
    }

    /// Look up a path of typed selectors. Optional and required selectors
    /// also match field constraints. An absent path returns `None`.
    pub fn lookup_path(&mut self, v: Value, path: &[Selector<'_>]) -> Option<Value> {
        self.follow_path(v, path).ok()
    }

    fn follow_path<'a>(
        &mut self,
        mut v: Value,
        path: &[Selector<'a>],
    ) -> Result<Value, (Value, Selector<'a>)> {
        let mut id = v.vertex(self.id);
        for &sel in path {
            id = self.rt.select(id, sel).ok_or((v, sel))?;
            v = self.child(v, id);
        }
        Ok(v)
    }

    /// Go's `Value.LookupPath`. Preserve the error at the last successful
    /// step. Use [`Self::exists`] to distinguish absence from an invalid value.
    pub fn lookup_path_value(&mut self, v: Value, path: &[Selector<'_>]) -> Value {
        self.follow_path(v, path).unwrap_or_else(|(parent, sel)| {
            let err =
                self.rt
                    .selection_error(parent.vertex(self.id), sel, self.path_labels(parent));
            parent.with_vertex(err)
        })
    }

    /// Whether a lookup found a value, even if the value has an error.
    pub fn exists(&mut self, v: Value) -> bool {
        self.rt.exists(v.vertex(self.id))
    }

    /// Look up a CUE path such as `a.b.#c` or `items[1]."a.b"`.
    /// Hidden identifiers use the package scope of the root.
    pub fn lookup(&mut self, v: Value, path: &str) -> Option<Value> {
        let scope = self.rt.package_scope(self.root_of(v).vertex(self.id));
        let path = parse(path, Some(&scope)).ok()?;
        self.lookup_path(v, &path.selectors())
    }
}

/// An owned path to a field or list element, independent of the context.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Path(Vec<(Step, Presence)>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Plain,
    Optional,
    Required,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Invalid(Vec<String>),
    Field(String),
    Definition(String),
    Hidden(String, String),
    Index(u32),
    AnyString,
    AnyIndex,
    Filter(cuecue_eval::PatternLabel),
}

impl Path {
    pub(crate) fn invalid(errors: Vec<String>) -> Self {
        Self(vec![(Step::Invalid(errors), Presence::Plain)])
    }

    /// Return all errors from evaluating a reference's indices.
    pub fn error(&self) -> Option<Error> {
        match self.0.as_slice() {
            [(Step::Invalid(errors), _)] => Some(Error::messages(errors.iter().cloned())),
            _ => None,
        }
    }

    /// Own the selectors, rejecting out-of-range indices and unnamed patterns.
    pub fn from_selectors<'a>(selectors: impl IntoIterator<Item = Selector<'a>>) -> Option<Self> {
        Self::default().append(selectors)
    }

    /// Return a new path with the given selectors appended.
    pub fn append<'a>(&self, selectors: impl IntoIterator<Item = Selector<'a>>) -> Option<Self> {
        let mut path = self.clone();
        for s in selectors {
            if let [(Step::Invalid(existing), _)] = path.0.as_mut_slice() {
                if let Selector::Invalid(errors) = s {
                    existing.extend_from_slice(errors);
                }
                continue;
            }
            if let Selector::Invalid(errors) = s {
                path = Self::invalid(errors.to_vec());
                continue;
            }
            let plain = s.unconstrained();
            let step = match plain {
                Selector::Field(name) => Step::Field(name.into()),
                Selector::Definition(name) => Step::Definition(name.into()),
                Selector::Hidden(name, pkg) => Step::Hidden(name.into(), pkg.into()),
                Selector::Index(i) if i <= Selector::MAX_INDEX => Step::Index(i),
                Selector::AnyString => Step::AnyString,
                Selector::AnyIndex => Step::AnyIndex,
                Selector::Filter(p) => Step::Filter(p.clone()),
                _ => return None,
            };
            let presence = if s == plain {
                Presence::Plain
            } else if s == plain.optional() {
                Presence::Optional
            } else {
                Presence::Required
            };
            path.0.push((step, presence));
        }
        Some(path)
    }

    /// Make every selector optional, replacing any required constraints.
    #[must_use]
    pub fn optional(&self) -> Self {
        let mut path = self.clone();
        for (step, presence) in &mut path.0 {
            if !matches!(step, Step::Invalid(_)) {
                *presence = Presence::Optional;
            }
        }
        path
    }

    /// Compare paths in CUE selector order.
    pub fn compare(&self, other: &Self) -> std::cmp::Ordering {
        Selector::compare_paths(&self.selectors(), &other.selectors())
    }

    /// The selectors in lookup order, for [`Context::lookup_path`].
    pub fn selectors(&self) -> Vec<Selector<'_>> {
        self.0
            .iter()
            .map(|(step, presence)| {
                let s = match step {
                    Step::Invalid(errors) => Selector::Invalid(errors),
                    Step::Field(name) => Selector::Field(name),
                    Step::Definition(name) => Selector::Definition(name),
                    Step::Hidden(name, pkg) => Selector::Hidden(name, pkg),
                    Step::Index(i) => Selector::Index(*i),
                    Step::AnyString => Selector::AnyString,
                    Step::AnyIndex => Selector::AnyIndex,
                    Step::Filter(p) => Selector::Filter(p),
                };
                match presence {
                    Presence::Plain => s,
                    Presence::Optional => s.optional(),
                    Presence::Required => s.required(),
                }
            })
            .collect()
    }
}

impl std::fmt::Display for Path {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&Selector::format_path(&self.selectors()).ok_or(std::fmt::Error)?)
    }
}

/// Parse a CUE path without performing a lookup. Like Go's `cue.ParsePath`,
/// reject unquoted hidden fields, which require an explicit package scope.
pub fn parse_path(path: &str) -> Result<Path, Error> {
    parse(path, None)
}

fn parse(path: &str, scope: Option<&str>) -> Result<Path, Error> {
    if path.is_empty() {
        return Ok(Path::default());
    }
    let parsed = parse_expr(path, FileId(0));
    if !parsed.diagnostics.is_empty() {
        return Err(Error::messages(
            parsed.diagnostics.into_iter().map(|d| d.message),
        ));
    }
    let ast = &parsed.ast;
    let [Decl::Embed(mut id)] = ast[ast.file.decls] else {
        unreachable!("parse_expr returns a single embedding");
    };
    let ident = |name: &str| {
        if name.starts_with('_') {
            let pkg = scope.ok_or_else(|| format!("invalid path: hidden label {name} not allowed; use Hid to construct a selector for hidden fields"))?;
            Ok(Step::Hidden(name.into(), pkg.into()))
        } else if name.starts_with('#') {
            Ok(Step::Definition(name.into()))
        } else {
            Ok(Step::Field(name.into()))
        }
    };
    let quoted = |s: &str| {
        if !s.trim_start_matches('#').starts_with('"') {
            return Err(format!("invalid string index {s}"));
        }
        // basicLitSelector checks the quote kind, then uses Unquote's
        // string result even on a decoding error (e.g. a lone surrogate).
        let name = unquote(s)
            .ok()
            .and_then(|u| u.into_string().ok())
            .unwrap_or_default();
        Ok(Step::Field(name))
    };
    let literal = |id: ExprId| {
        let text = ast[id].span.text(path);
        Some(match ast[id].kind {
            ExprKind::Int => index(text),
            ExprKind::String => quoted(text),
            ExprKind::Bool(_) | ExprKind::Null | ExprKind::Float => {
                Err(format!("invalid literal {text}"))
            }
            _ => return None,
        })
    };
    let debug = |id| cuecue_format::debug_expr(ast, path, id);
    // Walk the chain iteratively. Go's appendSelector collects all invalid
    // selectors in source order, even after the first invalid index.
    let mut steps = Vec::new();
    let mut errors = Vec::new();
    loop {
        let (next, step) = match ast[id].kind {
            ExprKind::Selector {
                x,
                sel,
                quoted: is_string,
            } => {
                let name = ast.name(sel.name);
                (Some(x), if is_string { quoted(name) } else { ident(name) })
            }
            ExprKind::Index { x, index } => (
                Some(x),
                literal(index)
                    .unwrap_or_else(|| Err(format!("non-constant expression {}", debug(index)))),
            ),
            ExprKind::Ident(name) => (None, ident(ast.name(name))),
            kind => {
                let step = match kind {
                    ExprKind::List { elems, .. } => match ast[elems] {
                        [index] => literal(index),
                        _ => None,
                    },
                    _ => literal(id),
                };
                (
                    None,
                    step.unwrap_or_else(|| Err(format!("invalid label {} ", debug(id)))),
                )
            }
        };
        match step {
            Ok(s) => steps.push((s, Presence::Plain)),
            Err(msg) => errors.push(msg),
        }
        let Some(x) = next else { break };
        id = x;
    }
    if !errors.is_empty() {
        return Err(Error::messages(errors.into_iter().rev()));
    }
    steps.reverse();
    Ok(Path(steps))
}

fn index(text: &str) -> Result<Step, String> {
    let n = cuecue_num::parse_literal(text).map_err(|_| format!("invalid string index {text}"))?;
    let i = n
        .to_int()
        .and_then(|n| n.to_i64())
        .ok_or_else(|| format!("integer {text} out of range"))?;
    Selector::checked_index(i).map(Step::Index)
}
