//! Typed and textual paths, following Go CUE's cue/path.go.
use crate::{Context, Selector, Value};
use cuecue_syntax::{Decl, ExprKind, FileId, literal::unquote, parse_file};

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
        for &sel in path {
            let id = self.rt.select(v.0, sel).ok_or((v, sel))?;
            v = self.child(v, id);
        }
        Ok(v)
    }

    /// Go's `Value.LookupPath`. Preserve the error at the last successful
    /// step. Use [`Self::exists`] to distinguish absence from an invalid value.
    pub fn lookup_path_value(&mut self, v: Value, path: &[Selector<'_>]) -> Value {
        self.follow_path(v, path).unwrap_or_else(|(parent, sel)| {
            let err = self
                .rt
                .selection_error(parent.0, sel, self.path_labels(parent));
            Value(err, parent.1)
        })
    }

    /// Whether a lookup found a value, even if the value has an error.
    pub fn exists(&mut self, v: Value) -> bool {
        !self.rt.bottom(v.0).is_some_and(|b| b.not_exists)
    }

    /// Look up a CUE path such as `a.b.#c` or `items[1]."a.b"`.
    /// Hidden identifiers use the package scope of the root.
    pub fn lookup(&mut self, mut v: Value, path: &str) -> Option<Value> {
        enum Step<'a> {
            Ident(&'a str),
            Field(String),
            Index(u32),
        }
        if path.is_empty() {
            return Some(v);
        }
        let parsed = parse_file(path, FileId(0));
        let ast = &parsed.ast;
        let [Decl::Embed(mut id)] = ast[ast.file.decls] else {
            return None;
        };
        if !parsed.diagnostics.is_empty()
            || !ast[ast.file.imports].is_empty()
            || ast.file.package.is_some()
        {
            return None;
        }
        let quoted = |s: &str| Some(Step::Field(unquote(s).ok()?.into_string().ok()?));
        let literal = |id: cuecue_syntax::ExprId| {
            let text = ast[id].span.text(path);
            match ast[id].kind {
                ExprKind::Int => {
                    let n = cuecue_num::parse_literal(text).ok()?.to_int()?.to_i64()?;
                    Some(Step::Index(u32::try_from(n).ok()?))
                }
                ExprKind::String => quoted(text),
                _ => None,
            }
        };
        // Go's toSelectors walks outward from the root. Collect the steps
        // in reverse so a long chain does not consume the call stack.
        let mut steps = Vec::new();
        loop {
            match ast[id].kind {
                ExprKind::Selector {
                    x,
                    sel,
                    quoted: is_string,
                } => {
                    let name = ast.name(sel.name);
                    steps.push(if is_string {
                        quoted(name)?
                    } else {
                        Step::Ident(name)
                    });
                    id = x;
                }
                ExprKind::Index { x, index } => {
                    steps.push(literal(index)?);
                    id = x;
                }
                ExprKind::List {
                    elems,
                    closed: false,
                } => {
                    let &[index] = &ast[elems] else { return None };
                    steps.push(literal(index)?);
                    break;
                }
                ExprKind::Ident(name) => {
                    steps.push(Step::Ident(ast.name(name)));
                    break;
                }
                _ => {
                    steps.push(literal(id)?);
                    break;
                }
            }
        }
        let scope = self.rt.package_scope(self.root_of(v).0);
        for step in steps.into_iter().rev() {
            let sel = match step {
                Step::Index(i) => Selector::Index(i),
                Step::Field(ref name) => Selector::Field(name),
                Step::Ident(name) if name.starts_with('#') => Selector::Definition(name),
                Step::Ident(name) if name.starts_with('_') => Selector::Hidden(name, &scope),
                Step::Ident(name) => Selector::Field(name),
            };
            v = self.lookup_path(v, &[sel])?;
        }
        Some(v)
    }
}
