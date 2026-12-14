//! The `explicitopen` rewrite (Go's `fixExplicitOpen`, `tools/fix/fixopen.go`).
//!
//! Before v0.18.0 an embedding opened the value it embedded; with explicitopen it closes
//! the enclosing struct as the embedded value is closed. The rewrite spreads (`X...`) the
//! embeddings that may be closed and wraps the struct literal in `__closeAll`, `__reclose`
//! or `close` to restore the closedness the embedding gave it, leaving `TODO(cue-fix)` and
//! `NOTE(cue-fix)` comments where the meaning changed or a spread may be needless.

mod closed;
mod widen;

use cuecue_format::{Comment, Node, NodeId, Pos, Tree};
use cuecue_syntax::lexer::TokenKind as T;

use super::simplify::is_top;
use super::wrap_call;
use crate::SourceFile;
use crate::astutil::{
    self, Cursor, Refs, comments, copy_comments, end_pos, ident_name, is_def, is_definition_label,
    is_regular_field,
};

/// Go's `fixComment`: a doc comment `// KIND(cue-fix): msg`, wrapped near 80 columns.
fn fix_comment(t: &mut Tree<'_>, kind: &str, msg: &str) -> NodeId {
    const WIDTH: usize = 80;
    let mut list = Vec::new();
    let mut line = format!("// {kind}(cue-fix):");
    for w in msg.split_whitespace() {
        if line.len() + 1 + w.len() > WIDTH {
            let text = t.intern(&line);
            list.push(Comment {
                slash: Pos::NONE,
                text,
            });
            "//".clone_into(&mut line);
        }
        line.push(' ');
        line.push_str(w);
    }
    let text = t.intern(&line);
    list.push(Comment {
        slash: Pos::NONE,
        text,
    });
    t.push(Node::CommentGroup {
        doc: true,
        line: false,
        position: 0,
        list,
    })
}

fn todo_comment(t: &mut Tree<'_>, msg: &str) -> NodeId {
    fix_comment(t, "TODO", msg)
}

fn note_comment(t: &mut Tree<'_>, msg: &str) -> NodeId {
    fix_comment(t, "NOTE", msg)
}

/// Go's `embedFlags`: what kind of closing an embedding requires.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EmbedFlags {
    /// A definition was embedded.
    def: bool,
    /// Another embedding was modified (needs a runtime check).
    other: bool,
    /// A disjunction with a non-definition operand; needs `__reclose`.
    force_reclose: bool,
    /// `close()` was embedded and hoisted to wrapper level.
    close: bool,
}

impl EmbedFlags {
    fn or(self, b: EmbedFlags) -> EmbedFlags {
        EmbedFlags {
            def: self.def || b.def,
            other: self.other || b.other,
            force_reclose: self.force_reclose || b.force_reclose,
            close: self.close || b.close,
        }
    }

    /// Whether the expression may resolve to a closed value.
    fn may_be_closed(self) -> bool {
        self.def || self.other || self.close
    }

    /// Whether the expression is a definition, or a disjunction of them.
    fn is_definition(self) -> bool {
        self == EmbedFlags {
            def: true,
            ..EmbedFlags::default()
        }
    }
}

/// Go's `closeInfo`.
#[derive(Clone, Debug, Default)]
struct CloseInfo {
    suspend_reclose: i32,
    def_label: bool,
    in_definition: bool,
    /// The value aliases of the enclosing fields, innermost last; `None` inherits.
    aliases: Option<Vec<NodeId>>,
    in_comprehension: bool,
    whole_value: bool,
    flags: EmbedFlags,
}

impl CloseInfo {
    fn should_reclose(&self) -> bool {
        self.suspend_reclose == 0
    }

    fn whole() -> CloseInfo {
        CloseInfo {
            whole_value: true,
            ..CloseInfo::default()
        }
    }
}

const SPREAD_NOTE: &str = "the spread operator below may not be needed: it only matters if the value is a closed struct, or closes a nested struct at a path which the enclosing struct also declares.";

struct State {
    info: CloseInfo,
    reclose_stack: Vec<CloseInfo>,
    lit_stack: Vec<CloseInfo>,
    has_changes: bool,
    closed_comp_fields: std::collections::HashSet<NodeId>,
}

impl State {
    fn push_scope(&mut self, mut next: CloseInfo) {
        next.in_comprehension |= self.info.in_comprehension;
        next.in_definition |= self.info.in_definition;
        if next.aliases.is_none() {
            next.aliases.clone_from(&self.info.aliases);
        }
        let prev = std::mem::replace(&mut self.info, next);
        self.reclose_stack.push(prev);
    }

    fn pop_scope(&mut self, c: &mut Cursor<'_, '_>) {
        if let Some(i) = self.reclose_stack.pop() {
            self.info = i;
        }
        c.clear_enclosing_modified();
    }
}

fn is_close_call(t: &Tree<'_>, call: NodeId) -> bool {
    matches!(t.node(call), Node::Call { fun, .. } if ident_name(t, *fun) == Some("close"))
}

fn is_and_or(op: T) -> bool {
    op == T::And || op == T::Or
}

/// Go's `fixExplicitOpen`.
pub(super) fn fix_explicit_open(f: &mut SourceFile<'_>) -> bool {
    let st = std::cell::RefCell::new(State {
        info: CloseInfo::default(),
        reclose_stack: Vec::new(),
        lit_stack: Vec::new(),
        has_changes: false,
        closed_comp_fields: closed::old_closed_comp_fields(&f.tree, f.root),
    });
    let root = f.root;
    f.root = astutil::apply(
        &mut f.tree,
        &mut f.refs,
        root,
        Some(&mut |c: &mut Cursor<'_, '_>| {
            before(&mut st.borrow_mut(), c);
            true
        }),
        Some(&mut |c: &mut Cursor<'_, '_>| {
            after(&mut st.borrow_mut(), c);
            true
        }),
    );
    st.borrow().has_changes
}

fn before(st: &mut State, c: &mut Cursor<'_, '_>) {
    let n = c.node();
    match c.tree.node(n).clone() {
        Node::Field(fd) => {
            let mut next = CloseInfo {
                whole_value: !st.info.in_comprehension,
                ..CloseInfo::default()
            };
            if fd.label.is_some_and(|l| is_definition_label(c.tree, l)) {
                next.def_label = true;
                next.in_definition = true;
            }
            if next.def_label || st.info.in_comprehension {
                next.suspend_reclose = 1;
            }
            st.push_scope(next);
        }
        Node::Binary { op, .. } if is_and_or(op) => {
            st.push_scope(CloseInfo::whole());
            if op == T::Or {
                st.info.in_definition = false;
            }
        }
        Node::List { .. } => st.push_scope(CloseInfo::whole()),
        Node::Call { .. } => {
            if !is_close_call(c.tree, n) {
                st.push_scope(CloseInfo::whole());
                st.info.in_definition = false;
            }
        }
        Node::Let { .. } => {
            st.push_scope(CloseInfo::whole());
            st.info.in_definition = false;
        }
        Node::Alias { .. } => {
            let mut next = CloseInfo::whole();
            if st.info.def_label {
                next.suspend_reclose = 1;
            }
            let mut a = st.info.aliases.clone().unwrap_or_default();
            a.push(n);
            next.aliases = Some(a);
            st.push_scope(next);
        }
        Node::Comprehension { .. } => st.push_scope(CloseInfo {
            suspend_reclose: 1,
            in_comprehension: true,
            ..CloseInfo::default()
        }),
        Node::Embed { .. } => st.info.suspend_reclose += 1,
        Node::Struct { .. } => {
            st.lit_stack.push(st.info.clone());
            st.info.flags = EmbedFlags::default();
            if st.info.whole_value {
                st.info.whole_value = sole_embed(c.tree, c.refs, n).is_some();
            }
        }
        _ => {}
    }
}

fn after(st: &mut State, c: &mut Cursor<'_, '_>) {
    let n = c.node();
    match c.tree.node(n).clone() {
        Node::Field(_) => {
            st.pop_scope(c);
            if st.info.in_comprehension
                && !st.closed_comp_fields.contains(&n)
                && open_comp_field_value(c.tree, c.refs, n)
            {
                st.has_changes = true;
            }
        }
        Node::Binary { op, .. } if is_and_or(op) => st.pop_scope(c),
        Node::Let { .. } | Node::List { .. } | Node::Alias { .. } | Node::Comprehension { .. } => {
            st.pop_scope(c);
        }
        Node::Call { .. } => {
            if !is_close_call(c.tree, n) {
                st.pop_scope(c);
            }
        }
        Node::Embed { expr } => after_embed(st, c, n, expr),
        Node::Struct { .. } => after_struct(st, c, n),
        _ => {}
    }
}

fn after_embed(st: &mut State, c: &mut Cursor<'_, '_>, n: NodeId, expr: NodeId) {
    st.info.suspend_reclose -= 1;
    // The embedding is rewritten in the post-visit, once nested embeddings are.
    let (new_expr, expr_changed, flags) =
        open_embed_expr(c.tree, c.refs, expr, st.info.whole_value);
    st.info.flags = st.info.flags.or(flags);
    // An embedding declared directly in a comprehension value lost the old conditional
    // closing when anything in it was opened.
    let todo = in_comp_value(c) && (expr_changed || c.modified());
    let mut embed = n;
    if expr_changed {
        embed = new_embed(c.tree, n, new_expr, guessed_spread(flags) && !todo);
        c.replace(embed);
        st.has_changes = true;
    }
    if todo {
        drop_notes(c.tree, new_expr);
        let cg = todo_comment(
            c.tree,
            "under the old semantics the embedding below closed the enclosing struct when the comprehension fired; it no longer does.",
        );
        c.tree.add_comment(embed, cg);
    }
    if expr_changed && flags.def && st.reclose_stack.is_empty() {
        let cg = todo_comment(
            c.tree,
            "the top-level definition embedding below is opened; if it is intended as a schema, remove its '...'.",
        );
        c.tree.add_comment(embed, cg);
    }
}

fn after_struct(st: &mut State, c: &mut Cursor<'_, '_>, n: NodeId) {
    if widen::open_nested_closing(c.tree, c.refs, n) {
        st.has_changes = true;
    }
    let flags = st.info.flags;
    let saved = st.lit_stack.pop().unwrap_or_default();
    st.info.flags = saved.flags;
    st.info.whole_value = saved.whole_value;
    if !st.info.should_reclose() {
        // The literal cannot take a wrapper of its own, so the scope which decides the
        // wrapper needs its flags.
        st.info.flags = st.info.flags.or(flags);
        return;
    }
    if !c.modified() {
        return;
    }
    st.has_changes = true;
    let mut lit = n;
    // Single embedding: { expr } is expr.
    if let Some(embed) = single_embed(c.tree, c.refs, n) {
        if !flags.may_be_closed() {
            c.clear_enclosing_modified();
            return;
        }
        // Dropping the braces would orphan comments on the embedding.
        if let Node::Embed { expr } = *c.tree.node(embed)
            && matches!(c.tree.node(expr), Node::Struct { .. })
            && c.tree.comments(embed).is_empty()
        {
            lit = expr;
        }
    }
    // Inside a definition, a literal with a guard that reads the literal's own field through
    // an alias of an enclosing field takes no wrapper.
    if st.info.in_definition && flags.may_be_closed() {
        let aliases = st.info.aliases.clone().unwrap_or_default();
        if let Some(comp) = closed::guard_through_aliases(c.tree, c.refs, lit, &aliases) {
            let cg = todo_comment(
                c.tree,
                "the enclosing struct takes no wrapper builtin: the guard below reads the struct's own field through an alias of an enclosing field, which a wrapper's argument cannot resolve; the enclosing definition closes the struct instead, admitting the fields of every conjunct.",
            );
            c.tree.add_comment(comp, cg);
            c.clear_enclosing_modified();
            return;
        }
    }
    let pos = c.tree.pos(c.node());
    let wrapper = if flags.def && !flags.force_reclose {
        wrap_call(c.tree, "__closeAll", lit)
    } else if flags.other || flags.force_reclose {
        let mut w = wrap_call(c.tree, "__reclose", lit);
        if flags.close {
            w = wrap_call(c.tree, "close", w);
        }
        if !flags.def {
            note_reclose_wrapper(c);
        }
        w
    } else if flags.close {
        wrap_call(c.tree, "close", lit)
    } else {
        lit
    };
    if matches!(c.tree.node(wrapper), Node::Call { .. }) {
        c.tree.set_pos(wrapper, pos);
    }
    c.replace(wrapper);
    c.clear_enclosing_modified();
}

/// Go's `openCompFieldValue`: spreads the value of a field inside a comprehension when it
/// may resolve to a closed struct, as the old semantics did not close it.
fn open_comp_field_value(t: &mut Tree<'_>, refs: &Refs, field: NodeId) -> bool {
    let Node::Field(fd) = t.node(field) else {
        return false;
    };
    let Some(v) = fd.value else { return false };
    if !matches!(
        t.node(v),
        Node::Ident { .. }
            | Node::Selector { .. }
            | Node::Index { .. }
            | Node::Binary { .. }
            | Node::Paren { .. }
            | Node::Call { .. }
    ) {
        return false;
    }
    let flags = collect_embed_flags(t, refs, v);
    if !flags.may_be_closed() {
        return false;
    }
    let nv = add_ellipsis(t, v);
    if let Node::Field(fd) = t.node_mut(field) {
        fd.value = Some(nv);
    }
    if guessed_spread(flags) {
        add_decl_note(t, field, SPREAD_NOTE);
    }
    true
}

/// The builtin range types (Go's `compile.BuiltinRanges`).
const RANGES: &[&str] = &[
    "rune", "int8", "int16", "int32", "int64", "int128", "uint", "uint8", "uint16", "uint32",
    "uint64", "uint128", "float32", "float64",
];

/// Go's `isScalarPredeclared`: a predeclared identifier that never resolves to a struct.
fn is_scalar_predeclared(t: &Tree<'_>, refs: &Refs, x: NodeId) -> bool {
    if refs.node(x).is_some() || refs.scope(x).is_some() {
        return false;
    }
    let Some(name) = ident_name(t, x) else {
        return false;
    };
    let bare = name.strip_prefix("__").unwrap_or(name);
    RANGES.contains(&bare)
        || matches!(
            bare,
            "string" | "bytes" | "bool" | "int" | "float" | "number"
        )
}

/// Go's `collectEmbedFlags`.
fn collect_embed_flags(t: &Tree<'_>, refs: &Refs, expr: NodeId) -> EmbedFlags {
    embed_flags_of(t, refs, expr, &[])
}

/// Go's `viaLet`: the let clause `x` refers to, unless it is being classified already.
fn via_let(t: &Tree<'_>, refs: &Refs, x: NodeId, visiting: &[NodeId]) -> Option<(NodeId, NodeId)> {
    let l = refs.node(x)?;
    if l == astutil::PREDECLARED || visiting.contains(&l) {
        return None;
    }
    match t.node(l) {
        Node::Let { expr, .. } => Some((l, *expr)),
        _ => None,
    }
}

fn with(visiting: &[NodeId], l: NodeId) -> Vec<NodeId> {
    let mut v = visiting.to_vec();
    v.push(l);
    v
}

/// Go's `embedFlagsOf`.
fn embed_flags_of(t: &Tree<'_>, refs: &Refs, expr: NodeId, visiting: &[NodeId]) -> EmbedFlags {
    let other = EmbedFlags {
        other: true,
        ..EmbedFlags::default()
    };
    let def = EmbedFlags {
        def: true,
        ..EmbedFlags::default()
    };
    match t.node(expr) {
        Node::Postfix { x, op, .. } if *op == T::Ellipsis => embed_flags_of(t, refs, *x, visiting),
        Node::Binary { x, op, y, .. } => {
            if !is_and_or(*op) {
                return EmbedFlags::default();
            }
            let xf = embed_flags_of(t, refs, *x, visiting);
            let yf = embed_flags_of(t, refs, *y, visiting);
            let mut f = xf.or(yf);
            if *op == T::Or && f.may_be_closed() && !(xf.is_definition() && yf.is_definition()) {
                f.force_reclose = true;
            }
            f
        }
        Node::Paren { x, .. } => embed_flags_of(t, refs, *x, visiting),
        Node::Ident { .. } => {
            if is_top(t, expr) || is_scalar_predeclared(t, refs, expr) {
                return EmbedFlags::default();
            }
            if ident_name(t, expr).is_some_and(is_def) {
                return def;
            }
            if let Some((l, e)) = via_let(t, refs, expr, visiting) {
                return embed_flags_of(t, refs, e, &with(visiting, l));
            }
            other
        }
        Node::Selector { .. } => {
            if widen::definition_ref(t, refs, expr).is_some() {
                def
            } else {
                other
            }
        }
        Node::Call { fun, args, .. } => {
            let Some(name) = ident_name(t, *fun) else {
                return EmbedFlags::default();
            };
            match name {
                "close" => {
                    let mut f = EmbedFlags {
                        close: true,
                        ..EmbedFlags::default()
                    };
                    if args.len() == 1 {
                        f = f.or(embed_flags_of(t, refs, args[0], visiting));
                    }
                    f
                }
                "__closeAll" | "__reclose" => {
                    let mut f = EmbedFlags::default();
                    if name == "__closeAll" {
                        f.def = true;
                    }
                    if args.len() == 1 {
                        f = f.or(embed_flags_of(t, refs, args[0], visiting));
                    }
                    f
                }
                "and" | "or" => other,
                _ => EmbedFlags::default(),
            }
        }
        Node::Unary { op, x, .. } => {
            if *op == T::Mul {
                embed_flags_of(t, refs, *x, visiting)
            } else {
                EmbedFlags::default()
            }
        }
        Node::Struct { elts, .. } => {
            let mut f = EmbedFlags::default();
            for &d in elts {
                match t.node(d) {
                    Node::Embed { expr } => f = f.or(embed_flags_of(t, refs, *expr, visiting)),
                    Node::Field(fd)
                        if !visiting.is_empty()
                            && !fd.value.is_some_and(|v| fieldless_of(t, refs, v, visiting)) =>
                    {
                        return other;
                    }
                    _ => {}
                }
            }
            f
        }
        Node::List { .. } | Node::BasicLit { .. } | Node::Interpolation { .. } => {
            EmbedFlags::default()
        }
        _ => other,
    }
}

/// Go's `openEmbedExpr`: spreads an embedded expression that may be closed, hoisting an
/// embedded `close()` call. `whole` says the embedding is its literal's whole value.
fn open_embed_expr(
    t: &mut Tree<'_>,
    refs: &Refs,
    expr: NodeId,
    whole: bool,
) -> (NodeId, bool, EmbedFlags) {
    match t.node(expr).clone() {
        Node::Postfix { .. } | Node::Struct { .. } => {
            return (expr, false, collect_embed_flags(t, refs, expr));
        }
        Node::Binary { op, .. } => {
            if !is_and_or(op) {
                return (expr, false, EmbedFlags::default());
            }
            if !whole {
                let f = collect_embed_flags(t, refs, expr);
                return (add_ellipsis(t, expr), true, f);
            }
        }
        Node::Paren { .. } => {
            if !whole {
                let f = collect_embed_flags(t, refs, expr);
                return (add_ellipsis(t, expr), true, f);
            }
        }
        Node::Call { args, .. } if is_close_call(t, expr) => {
            if args.len() != 1 {
                return (
                    expr,
                    true,
                    EmbedFlags {
                        close: true,
                        ..EmbedFlags::default()
                    },
                );
            }
            let (new_arg, _, mut f) = open_close_arg(t, refs, args[0], whole);
            if whole && !f.may_be_closed() {
                return (expr, false, EmbedFlags::default());
            }
            f.close = true;
            let p = t.pos(expr);
            t.set_pos(new_arg, p);
            for cg in comments(t, expr) {
                t.add_comment(new_arg, cg);
            }
            return (new_arg, true, f);
        }
        _ => {}
    }
    if whole {
        return (expr, false, EmbedFlags::default());
    }
    let f = collect_embed_flags(t, refs, expr);
    if f.may_be_closed() {
        return (add_ellipsis(t, expr), true, f);
    }
    (expr, false, EmbedFlags::default())
}

/// Go's `openCloseArg`: opens the embeddings of the struct argument of an embedded
/// `close()`, or classifies any other argument like an embedding.
fn open_close_arg(
    t: &mut Tree<'_>,
    refs: &Refs,
    expr: NodeId,
    whole: bool,
) -> (NodeId, bool, EmbedFlags) {
    let Node::Struct {
        hash,
        lbrace,
        elts,
        rbrace,
    } = t.node(expr).clone()
    else {
        let (e, _, f) = open_embed_expr(t, refs, expr, whole);
        return (e, f.may_be_closed(), f);
    };
    let whole = whole && sole_embed(t, refs, expr).is_some();
    let mut f = EmbedFlags::default();
    let mut changed = false;
    let mut new_elts = elts.clone();
    for (i, &d) in elts.iter().enumerate() {
        let Node::Embed { expr: e } = *t.node(d) else {
            continue;
        };
        let (ne, ec, ef) = open_embed_expr(t, refs, e, whole);
        f = f.or(ef);
        if ec {
            changed = true;
            new_elts[i] = new_embed(t, d, ne, guessed_spread(ef));
        }
    }
    if !changed {
        return (expr, false, f);
    }
    let s = t.push(Node::Struct {
        hash,
        lbrace,
        elts: new_elts,
        rbrace,
    });
    copy_comments(t, s, expr);
    (s, true, f)
}

/// Go's `soleEmbed`: the embedding that is the only declaration of `s` closedness applies
/// to.
pub(super) fn sole_embed(t: &Tree<'_>, refs: &Refs, s: NodeId) -> Option<NodeId> {
    let Node::Struct { elts, .. } = t.node(s) else {
        return None;
    };
    let mut found = None;
    for &d in elts {
        match t.node(d) {
            Node::Attribute { .. } | Node::Let { .. } => {}
            Node::Field(fd) => {
                if is_regular_field(t, d)
                    || !fd.value.is_some_and(|v| fieldless_of(t, refs, v, &[]))
                {
                    return None;
                }
            }
            Node::Embed { .. } => {
                if found.is_some() {
                    return None;
                }
                found = Some(d);
            }
            _ => return None,
        }
    }
    found
}

/// Go's `fieldlessOf` (`fieldless` with no lets visited): whether `expr` can declare no
/// field at any path.
fn fieldless_of(t: &Tree<'_>, refs: &Refs, expr: NodeId, visiting: &[NodeId]) -> bool {
    match t.node(expr) {
        Node::BasicLit { .. } | Node::Interpolation { .. } => true,
        Node::Ident { .. } => {
            if is_top(t, expr) || is_scalar_predeclared(t, refs, expr) {
                return true;
            }
            if let Some((l, e)) = via_let(t, refs, expr, visiting) {
                return fieldless_of(t, refs, e, &with(visiting, l));
            }
            false
        }
        Node::Paren { x, .. } | Node::Unary { x, .. } => fieldless_of(t, refs, *x, visiting),
        Node::Binary { x, op, y, .. } => {
            if !is_and_or(*op) {
                return true;
            }
            fieldless_of(t, refs, *x, visiting) && fieldless_of(t, refs, *y, visiting)
        }
        _ => false,
    }
}

/// Go's `singleEmbed`: the sole element of `s` if it is a single embedding.
pub(super) fn single_embed(t: &Tree<'_>, refs: &Refs, s: NodeId) -> Option<NodeId> {
    match t.node(s) {
        Node::Struct { elts, .. } if elts.len() == 1 => sole_embed(t, refs, s),
        _ => None,
    }
}

/// Go's `addEllipsis`: `expr...`.
pub(super) fn add_ellipsis(t: &mut Tree<'_>, expr: NodeId) -> NodeId {
    let pos = end_pos(t, expr);
    t.push(Node::Postfix {
        x: expr,
        op: T::Ellipsis,
        pos,
    })
}

/// Go's `guessedSpread`: whether it is unknown whether the spread is needed.
fn guessed_spread(f: EmbedFlags) -> bool {
    !f.def && !f.close
}

/// Go's `newEmbed`.
fn new_embed(t: &mut Tree<'_>, old: NodeId, expr: NodeId, note: bool) -> NodeId {
    let e = t.push(Node::Embed { expr });
    copy_comments(t, e, old);
    if note {
        add_decl_note(t, e, SPREAD_NOTE);
    }
    e
}

/// Go's `addDeclNote`: a NOTE doc comment on `d`, unless it has it already.
fn add_decl_note(t: &mut Tree<'_>, d: NodeId, msg: &str) {
    let cg = note_comment(t, msg);
    let first = t.text(t.cg_list(cg)[0].text).to_owned();
    for have in comments(t, d) {
        if t.cg_list(have)
            .first()
            .is_some_and(|c| t.text(c.text) == first)
        {
            return;
        }
    }
    let rel = t.pos(d).rel();
    t.set_rel(cg, rel);
    t.add_comment(d, cg);
}

/// Go's `inCompValue`: whether the embedding is declared directly in a comprehension value.
fn in_comp_value(c: &Cursor<'_, '_>) -> bool {
    let (Some(lit), Some(comp)) = (c.ancestor(1), c.ancestor(2)) else {
        return false;
    };
    matches!(c.tree.node(comp), Node::Comprehension { value, .. } if *value == lit)
}

/// Go's `noteRecloseWrapper`: the NOTE of a `__reclose` wrapper, on the nearest enclosing
/// declaration.
fn note_reclose_wrapper(c: &mut Cursor<'_, '_>) {
    let mut up = 1;
    while let Some(p) = c.ancestor(up) {
        if matches!(
            c.tree.node(p),
            Node::Field(_) | Node::Embed { .. } | Node::Let { .. }
        ) {
            add_decl_note(
                c.tree,
                p,
                "the __reclose wrapper below may not be needed: it only closes the struct if one of the spread values in it is a closed struct.",
            );
            return;
        }
        up += 1;
    }
}

/// Go's `dropNotes`: removes the spread NOTEs of the embeddings inside `n`.
fn drop_notes(t: &mut Tree<'_>, n: NodeId) {
    let cg = note_comment(t, SPREAD_NOTE);
    let first = t.text(t.cg_list(cg)[0].text).to_owned();
    let mut embeds = Vec::new();
    t.walk(
        n,
        &mut |t, x| {
            if matches!(t.node(x), Node::Embed { .. }) {
                embeds.push(x);
            }
            true
        },
        &mut |_, _| {},
    );
    for e in embeds {
        let cgs = comments(t, e);
        let is_note = |t: &Tree<'_>, g: NodeId| {
            t.cg_list(g)
                .first()
                .is_some_and(|c| t.text(c.text) == first)
        };
        if cgs.iter().any(|&g| is_note(t, g)) {
            let keep: Vec<NodeId> = cgs.into_iter().filter(|&g| !is_note(t, g)).collect();
            t.set_comments(e, keep);
        }
    }
}
