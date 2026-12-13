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
    pub fn lookup_path(&mut self, mut v: Value, path: &[Selector<'_>]) -> Option<Value> {
        for &sel in path {
            let id = self.rt.select(v.0, sel)?;
            v = self.child(v, id);
        }
        Some(v)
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
                    let step @ Step::Index(_) = literal(index)? else {
                        return None;
                    };
                    steps.push(step);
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
