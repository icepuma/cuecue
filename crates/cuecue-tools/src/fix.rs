//! A port of Go's `tools/fix`: rewrites CUE files written for older language versions or
//! without an experiment so that they mean the same with it.

mod aliasv2;
mod open;
mod openlists;
mod simplify;

use cuecue_format::{Node, NodeId, Pos, RelPos};
use cuecue_syntax::lexer::TokenKind as T;
use cuecue_syntax::version::{self, FileExperiments};

use crate::astutil::{
    self, Cursor, attr_split, comments, end_pos, ident_name, new_call, new_ident, new_import,
    new_list, new_sel, version_attr,
};
use crate::{Error, SourceFile};

/// The rewrites to apply (Go's `fix.Option`s).
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// `fix.Simplify`.
    pub simplify: bool,
    /// `fix.Experiments`: the experiments to port files to, deduplicated.
    pub exps: Vec<String>,
    /// `fix.UpgradeVersion`.
    pub upgrade_version: Option<String>,
    /// `fix.RemoveListCommas`.
    pub remove_list_commas: bool,
}

impl Options {
    /// Adds experiments, skipping those already named (Go's `fix.Experiments`).
    pub fn add_experiments<S: AsRef<str>>(&mut self, exps: &[S]) {
        for e in exps {
            let e = e.as_ref();
            if !self.exps.iter().any(|x| x == e) {
                self.exps.push(e.to_owned());
            }
        }
    }

    /// Go's `options.resolveExperiments`: the experiments to apply to a file at `version` and
    /// the version to rewrite it for.
    fn resolve_experiments(&self, version: &str) -> Result<(Vec<String>, String), Error> {
        let mut target = version.to_owned();
        let mut exps = self.exps.clone();
        if let Some(up) = &self.upgrade_version {
            target.clone_from(up);
            for e in version::upgradable(version, &target) {
                if !exps.contains(&e) {
                    exps.push(e);
                }
            }
        }
        if exps == ["all"] {
            exps = version::active(version, &target);
        }
        for e in &exps {
            version::can_apply_fix(e, version, &target)
                .map_err(|err| Error::new(format!("fix: {err}")))?;
        }
        Ok((exps, target))
    }
}

/// One file of an instance, for [`instance`].
#[derive(Clone, Copy, Debug, Default)]
pub struct FileInfo {
    /// The file was rewritten already, as part of an earlier instance; it is only sanitized.
    pub done: bool,
    /// The file belongs to no module (Go's `outsideModule`).
    pub outside_module: bool,
}

/// Go's `fix.Instances` for one instance: rewrites `files`, the files of one package at
/// language `version` (`""` if unknown), then sanitizes them together.
///
/// # Errors
/// `Err` for a failure that concerns the whole instance, such as an experiment that cannot
/// apply at `version`, which stops the run; otherwise the errors of single files, which do
/// not stop the others.
pub fn instance(
    files: &mut [&mut SourceFile<'_>],
    info: &[FileInfo],
    version: &str,
    opts: &Options,
) -> Result<Vec<Error>, Error> {
    let own_version = |f: &SourceFile<'_>| version_attr(&f.tree, f.root).is_some();
    if !version.is_empty() && !files.iter().any(|f| own_version(f)) {
        opts.resolve_experiments(version)?;
    }
    let mut errs = Vec::new();
    for (i, f) in files.iter_mut().enumerate() {
        let fi = info.get(i).copied().unwrap_or_default();
        if fi.done {
            continue;
        }
        let file_version = if own_version(f) {
            f.experiments.language_version().to_owned()
        } else {
            version.to_owned()
        };
        if let Err(mut e) = file(f, &file_version, fi.outside_module, opts) {
            e.file = Some(i);
            errs.push(e);
        }
    }
    if let Err(es) = astutil::sanitize_files(files) {
        errs.extend(es);
    }
    Ok(errs)
}

/// Go's unexported `file`: applies the fixes to `f`, judged at `version`. A file outside any
/// module records the version at which an experiment was added to it with `@version`.
fn file(
    f: &mut SourceFile<'_>,
    version: &str,
    outside_module: bool,
    opts: &Options,
) -> Result<(), Error> {
    let existing = f.experiments.clone();
    let version = if version.is_empty() {
        existing.language_version().to_owned()
    } else {
        version.to_owned()
    };
    let (exps, target) = opts.resolve_experiments(&version)?;
    let mut keep = exps.clone();
    for e in existing.experiments() {
        if !version::is_stable(e, &target) && !keep.contains(e) {
            keep.push(e.clone());
        }
    }
    let lists: Vec<&str> = keep.iter().map(String::as_str).collect();
    let want = FileExperiments::new(&target, &lists)
        .map_err(|e| Error::new(format!("fix: invalid experiment: {e}")))?;

    let mut added = None;
    if want.explicit_open && !existing.explicit_open {
        let a = fix_experiment(f, open::fix_explicit_open, "explicitopen", &target);
        added = added.or(a);
    }
    if want.alias_v2 && !existing.alias_v2 {
        let a = fix_experiment(f, aliasv2::fix_alias_v2, "aliasv2", &target);
        added = added.or(a);
    }
    if want.open_lists && !existing.open_lists {
        let a = fix_experiment(f, openlists::fix_open_lists, "openlists", &target);
        added = added.or(a);
    }
    if outside_module
        && let Some(added) = added
        && version_attr(&f.tree, f.root).is_none()
    {
        let text = f.tree.intern(&format!("@version({target})"));
        let attr = f.tree.push(Node::Attribute {
            pos: Pos::NONE,
            text,
        });
        if let Node::File { decls } = f.tree.node_mut(f.root) {
            let at = decls.iter().position(|&d| d == added).unwrap_or(0);
            decls.insert(at, attr);
        }
    }

    remove_stable_experiments(f, &target);

    let root = f.root;
    f.root = astutil::apply(
        &mut f.tree,
        &mut f.refs,
        root,
        None,
        Some(&mut |c: &mut Cursor<'_, '_>| {
            list_ops(c);
            true
        }),
    );

    if opts.remove_list_commas
        && (version.is_empty() || version::compare(&version, "v0.17.0").is_ge())
    {
        fix_list_commas(f);
    }
    if opts.simplify {
        simplify::simplify(f);
    }
    f.experiments = want;
    Ok(())
}

/// Rewrites list addition and multiplication with a list literal operand to `list.Concat`
/// and `list.Repeat`.
fn list_ops(c: &mut Cursor<'_, '_>) {
    let n = c.node();
    let Node::Binary { x, op, y, .. } = *c.tree.node(n) else {
        return;
    };
    if op != T::Add && op != T::Mul {
        return;
    }
    let (mut x, mut y) = (x, y);
    let is_list = |c: &Cursor<'_, '_>, e: NodeId| matches!(c.tree.node(e), Node::List { .. });
    let (x_list, y_list) = (is_list(c, x), is_list(c, y));
    let list_ident = |c: &mut Cursor<'_, '_>| {
        let id = new_ident(c.tree, "list");
        let spec = new_import(c.tree, None, "list");
        c.refs.set_node(id, Some(spec));
        id
    };
    if op == T::Add {
        let (x_concat, y_concat) = (
            concat_call_args(c, x).is_some(),
            concat_call_args(c, y).is_some(),
        );
        if !(x_list || x_concat || y_list || y_concat) {
            return;
        }
        let mut exprs = Vec::new();
        expand_concats(c, &[x, y], &mut exprs);
        c.tree.set_rel(x, RelPos::NoSpace);
        let id = list_ident(c);
        let fun = new_sel(c.tree, id, "Concat");
        let l = new_list(c.tree, exprs);
        let call = new_call(c.tree, fun, vec![l]);
        c.replace(call);
    } else {
        if !(x_list || y_list) {
            return;
        }
        if !x_list {
            std::mem::swap(&mut x, &mut y);
        }
        c.tree.set_rel(x, RelPos::NoSpace);
        let id = list_ident(c);
        let fun = new_sel(c.tree, id, "Repeat");
        let call = new_call(c.tree, fun, vec![x, y]);
        c.replace(call);
    }
}

fn expand_concats(c: &Cursor<'_, '_>, exprs: &[NodeId], out: &mut Vec<NodeId>) {
    for &e in exprs {
        match concat_call_args(c, e) {
            Some(elts) => expand_concats(c, &elts, out),
            None => out.push(e),
        }
    }
}

/// The elements of the list argument of a `list.Concat([...])` call.
fn concat_call_args(c: &Cursor<'_, '_>, e: NodeId) -> Option<Vec<NodeId>> {
    let t = &*c.tree;
    let Node::Call { fun, args, .. } = t.node(e) else {
        return None;
    };
    let Node::Selector { x, sel } = t.node(*fun) else {
        return None;
    };
    if ident_name(t, *x) != Some("list") || ident_name(t, *sel) != Some("Concat") {
        return None;
    }
    if args.len() != 1 {
        return None;
    }
    match t.node(args[0]) {
        Node::List { elts, .. } => Some(elts.clone()),
        _ => None,
    }
}

/// Go's `fixListCommas`: clears the comma bits of list elements so that multi-line lists
/// print without commas.
fn fix_list_commas(f: &mut SourceFile<'_>) {
    let mut lists = Vec::new();
    f.tree.walk(f.root, &mut |_, _| true, &mut |t, n| {
        if matches!(t.node(n), Node::List { .. }) {
            lists.push(n);
        }
    });
    for l in lists {
        let Node::List { elts, .. } = f.tree.node(l).clone() else {
            continue;
        };
        for e in elts {
            let p = f.tree.pos(e);
            if p.has_comma() {
                f.tree.set_pos(e, p.with_comma(false));
            }
        }
        if let Node::List { rbrack, .. } = f.tree.node_mut(l)
            && rbrack.has_comma()
        {
            *rbrack = rbrack.with_comma(false);
        }
    }
}

/// Go's `removeStableExperiments`: drops the experiments `version` makes stable from the
/// preamble's `@experiment` attributes, and attributes left naming none.
fn remove_stable_experiments(f: &mut SourceFile<'_>, version: &str) {
    let decls = f.decls().to_vec();
    let mut dropped = Vec::new();
    for &d in &decls {
        match f.tree.node(d) {
            Node::Attribute { .. } => {}
            Node::CommentGroup { .. } => continue,
            _ => break,
        }
        let (name, body) = attr_split(&f.tree, d);
        if name != "experiment" {
            continue;
        }
        let mut keep = Vec::new();
        let mut n = 0;
        for exp in body.split(',') {
            n += 1;
            let exp = exp.trim();
            if !version::is_stable(exp, version) {
                keep.push(exp.to_owned());
            }
        }
        if keep.len() == n {
            continue;
        }
        if keep.is_empty() {
            dropped.push(d);
        } else {
            let text = f.tree.intern(&format!("@experiment({})", keep.join(",")));
            if let Node::Attribute { text: t, .. } = f.tree.node_mut(d) {
                *t = text;
            }
        }
    }
    if dropped.is_empty() {
        return;
    }
    let first = decls[0];
    let rest: Vec<NodeId> = decls.into_iter().filter(|d| !dropped.contains(d)).collect();
    if let Node::File { decls } = f.tree.node_mut(f.root) {
        decls.clone_from(&rest);
    }
    let Some(&d) = rest.first() else { return };
    if d != first && f.tree.pos(d).rel() == RelPos::NewSection {
        f.tree.set_rel(d, RelPos::None);
    }
    for x in dropped {
        for cg in comments(&f.tree, x) {
            f.tree.add_comment(d, cg);
        }
    }
}

/// Go's `fixExperiment`: applies `fix`, the fix for `exp`, and if it changed anything adds
/// an `@experiment` attribute unless `exp` is stable at `version`. Returns that attribute.
fn fix_experiment(
    f: &mut SourceFile<'_>,
    fix: fn(&mut SourceFile<'_>) -> bool,
    exp: &str,
    version: &str,
) -> Option<NodeId> {
    if !fix(f) {
        return None;
    }
    let at = version_attr(&f.tree, f.root)
        .and_then(|a| f.decls().iter().position(|&d| d == a))
        .map_or(0, |i| i + 1);
    if let Some(&d) = f.decls().get(at) {
        f.tree.set_rel(d, RelPos::NewSection);
    }
    if version::is_stable(exp, version) {
        return None;
    }
    let text = f.tree.intern(&format!("@experiment({exp})"));
    let attr = f.tree.push(Node::Attribute {
        pos: Pos::NONE,
        text,
    });
    if let Node::File { decls } = f.tree.node_mut(f.root) {
        decls.insert(at, attr);
    }
    Some(attr)
}

/// Go's `wrapCall`: a call to the builtin `name` with `x` as its only argument, taking the
/// place of `x` and spanning its positions.
pub(crate) fn wrap_call(f: &mut cuecue_format::Tree<'_>, name: &str, x: NodeId) -> NodeId {
    let pos = f.pos(x);
    f.set_rel(x, RelPos::NoSpace);
    let fun = new_ident(f, name);
    let call = new_call(f, fun, vec![x]);
    f.set_pos(call, pos);
    let end = end_pos(f, x);
    if let Node::Call { rparen, .. } = f.node_mut(call) {
        *rparen = end;
    }
    call
}
