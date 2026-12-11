//! Free helper predicates of Go's `internal/pretty/ast.go`.

use super::{
    POS_IMPORT_BEFORE_RPAREN, POS_INDEX_AFTER_LBRACK, POS_INDEX_BEFORE_RBRACK, POS_PREFIX,
    POS_SUFFIX, Slots,
};
use crate::doc::{
    BREAK_OR_SPACE, DocId, HARD, HASH_LBRACE, HASH_LBRACKET, LBRACE, LBRACKET, SPACE,
};
use crate::style::{POS_DOC, first_comment_at, has_comment_at, leading_rel_pos};
use crate::tree::{Node, NodeId, Pos, RelPos, Tree};
use cuecue_syntax::lexer::TokenKind as T;

pub(crate) const UNARY_PREC: i32 = 8;
pub(crate) const HIGHEST_PREC: i32 = 9;

pub(crate) fn wrap_eligibility(t: &Tree<'_>, n: NodeId) -> (bool, bool) {
    match t.node(n) {
        Node::Struct { lbrace, .. } => (true, lbrace.is_valid()),
        Node::List { lbrack, .. } => (true, lbrack.is_valid()),
        Node::File { .. }
        | Node::Func { .. }
        | Node::Call { .. }
        | Node::Binary { .. }
        | Node::Index { .. } => (true, true),
        _ => (false, false),
    }
}

pub(crate) fn has_trailing_comment_line(t: &Tree<'_>, s: &Slots) -> bool {
    s.trailing
        .iter()
        .any(|&cg| !t.cg_line(cg) && t.pos(cg).rel() >= RelPos::Newline)
}

pub(crate) fn node_ends_with_line_comment(t: &Tree<'_>, n: NodeId, s: &Slots) -> bool {
    !s.trailing.is_empty() || (!node_manages_interior_comments(t, n) && s.has_interior())
}

pub(crate) fn is_bracketed(t: &Tree<'_>, n: NodeId) -> bool {
    match t.node(n) {
        Node::Struct { .. } => braced(t, n),
        Node::ImportDecl { lparen, .. } => lparen.is_valid(),
        Node::List { .. }
        | Node::Call { .. }
        | Node::Index { .. }
        | Node::Slice { .. }
        | Node::Paren { .. } => true,
        _ => false,
    }
}

pub(crate) fn node_manages_interior_comments(t: &Tree<'_>, n: NodeId) -> bool {
    matches!(
        t.node(n),
        Node::Struct { .. } | Node::List { .. } | Node::Binary { .. } | Node::Selector { .. }
    )
}

pub(crate) fn braced(t: &Tree<'_>, n: NodeId) -> bool {
    match t.node(n) {
        Node::Struct { hash, lbrace, .. } => lbrace.is_valid() || hash.is_valid(),
        _ => false,
    }
}

pub(crate) fn list_opener(t: &Tree<'_>, n: NodeId) -> DocId {
    match t.node(n) {
        Node::List { hash, .. } if hash.is_valid() => HASH_LBRACKET,
        _ => LBRACKET,
    }
}

pub(crate) fn struct_opener(t: &Tree<'_>, n: NodeId) -> DocId {
    match t.node(n) {
        Node::Struct { hash, .. } if hash.is_valid() => HASH_LBRACE,
        _ => LBRACE,
    }
}

pub(crate) fn is_line_comment(t: &Tree<'_>, cg: NodeId) -> bool {
    t.cg_line(cg) || t.pos(cg).rel() == RelPos::Blank
}

/// Go's `unaryInteriorComments`.
pub(crate) fn unary_interior_comments(t: &Tree<'_>, x: NodeId) -> Vec<NodeId> {
    let Node::Unary { x: operand, .. } = t.node(x) else {
        return Vec::new();
    };
    let xp = t.pos(*operand);
    t.comments(x)
        .iter()
        .copied()
        .filter(|&cg| {
            let p = t.pos(cg);
            t.cg_position(cg) == POS_PREFIX
                && p.has_abs()
                && xp.has_abs()
                && p.offset() < xp.offset()
        })
        .collect()
}

/// Go's `fieldComments`.
pub(crate) fn field_comments(t: &Tree<'_>, f: NodeId) -> Vec<NodeId> {
    let cgs = t.comments(f);
    let Node::Field(fd) = t.node(f) else {
        return cgs.to_vec();
    };
    let Some(l) = fd.label else {
        return cgs.to_vec();
    };
    let mut out = classify_comments(t, l).doc;
    out.extend_from_slice(cgs);
    out
}

/// Go's `classifyComments`.
pub(crate) fn classify_comments(t: &Tree<'_>, n: NodeId) -> Slots {
    let mut s = Slots::default();
    // Fast path: only a field also draws on its label's comments.
    if t.comments(n).is_empty()
        && !matches!(t.node(n), Node::Field(fd) if fd.label.is_some_and(|l| !t.comments(l).is_empty()))
    {
        return s;
    }
    let owned;
    let cgs: &[NodeId] = match t.node(n) {
        Node::Comprehension { .. } => {
            let mut own = Vec::new();
            for cg in comprehension_comments(t, n) {
                if t.cg_position(cg) == POS_DOC {
                    s.doc.push(cg);
                } else if t.cg_line(cg) {
                    s.trailing.push(cg);
                } else {
                    own.push(cg);
                }
            }
            s.trailing.extend(own);
            return s;
        }
        Node::Field(_) => {
            owned = field_comments(t, n);
            &owned
        }
        _ => t.comments(n),
    };
    let interior = if matches!(t.node(n), Node::Unary { .. }) {
        unary_interior_comments(t, n)
    } else {
        Vec::new()
    };
    let is_index = matches!(t.node(n), Node::Index { .. });
    for &cg in cgs {
        let p = t.cg_position(cg);
        if is_index && (p == POS_INDEX_AFTER_LBRACK || p == POS_INDEX_BEFORE_RBRACK) {
            continue;
        }
        if interior.contains(&cg) {
            continue;
        }
        match p {
            POS_DOC => s.doc.push(cg),
            POS_PREFIX => s.prefix.push(cg),
            POS_SUFFIX => s.suffix.push(cg),
            _ => s.trailing.push(cg),
        }
    }
    s
}

/// Go's `comprehensionClauseComments`: per clause, the groups after its line's comma.
pub(crate) fn comprehension_clause_comments(t: &Tree<'_>, x: NodeId) -> Option<Vec<Vec<NodeId>>> {
    let Node::Comprehension { clauses, .. } = t.node(x) else {
        return None;
    };
    let cgs = t.comments(x);
    if cgs.is_empty() {
        return None;
    }
    let mut after: Option<Vec<Vec<NodeId>>> = None;
    let mut pos: i32 = 0;
    for i in 0..clauses.len() {
        pos += 1;
        if i + 1 < clauses.len() && leading_rel_pos(t, clauses[i + 1]) < RelPos::Newline {
            continue;
        }
        pos += 1;
        for &cg in cgs {
            if i32::from(t.cg_position(cg)) == pos {
                after.get_or_insert_with(|| vec![Vec::new(); clauses.len()])[i].push(cg);
            }
        }
    }
    after
}

pub(crate) fn comprehension_comments(t: &Tree<'_>, x: NodeId) -> Vec<NodeId> {
    let cgs = t.comments(x);
    let after: Vec<NodeId> = comprehension_clause_comments(t, x).map_or_default(|v| v.concat());
    cgs.iter()
        .copied()
        .filter(|cg| !after.contains(cg))
        .collect()
}

pub(crate) fn partition_line_comments(t: &Tree<'_>, s: &Slots) -> (Slots, Slots) {
    let split = |src: &[NodeId]| -> (Vec<NodeId>, Vec<NodeId>) {
        src.iter().partition(|&&cg| t.cg_line(cg))
    };
    let (ld, od) = split(&s.doc);
    let (lp, op) = split(&s.prefix);
    let (ls, os) = split(&s.suffix);
    let (lt, ot) = split(&s.trailing);
    (
        Slots {
            doc: ld,
            prefix: lp,
            suffix: ls,
            trailing: lt,
        },
        Slots {
            doc: od,
            prefix: op,
            suffix: os,
            trailing: ot,
        },
    )
}

/// Go's `importCommentSlots`.
#[derive(Default)]
pub(crate) struct ImportSlots {
    pub(crate) doc: Vec<NodeId>,
    pub(crate) lparen_line: Vec<NodeId>,
    pub(crate) after_lparen: Vec<NodeId>,
    pub(crate) before_rparen: Vec<NodeId>,
    pub(crate) trailing: Vec<NodeId>,
}

pub(crate) fn import_decl_parenthesised(t: &Tree<'_>, x: NodeId) -> bool {
    let Node::ImportDecl { lparen, specs, .. } = t.node(x) else {
        return false;
    };
    !specs.is_empty()
        && (lparen.is_valid() || specs.len() > 1 || has_comment_at(t, specs[0], POS_DOC))
}

pub(crate) fn partition_import_comments(t: &Tree<'_>, x: NodeId) -> ImportSlots {
    let mut s = ImportSlots::default();
    let parens = import_decl_parenthesised(t, x);
    for &cg in t.comments(x) {
        let p = t.cg_position(cg);
        let line = t.cg_line(cg);
        if p == POS_DOC {
            s.doc.push(cg);
        } else if !parens {
            s.trailing.push(cg);
        } else if p == POS_SUFFIX && line {
            s.lparen_line.push(cg);
        } else if p == POS_SUFFIX {
            s.after_lparen.push(cg);
        } else if p == POS_IMPORT_BEFORE_RPAREN && !line {
            s.before_rparen.push(cg);
        } else {
            s.trailing.push(cg);
        }
    }
    s
}

/// Go's `unchainField`.
///
/// The chain is appended to `out`; earlier entries of `out` are left alone.
pub(crate) fn unchain_field(t: &Tree<'_>, f: NodeId, out: &mut Vec<NodeId>) {
    let base = out.len();
    out.push(f);
    let mut cur = f;
    while let Node::Field(fd) = t.node(cur) {
        let Some(v) = fd.value else { break };
        let Node::Struct { elts, .. } = t.node(v) else {
            break;
        };
        if braced(t, v) || elts.len() != 1 || !t.comments(v).is_empty() {
            break;
        }
        let inner = elts[0];
        if !matches!(t.node(inner), Node::Field(_)) {
            break;
        }
        out.push(inner);
        cur = inner;
    }
    if has_comment_at(t, f, POS_PREFIX) || has_comment_at(t, f, POS_SUFFIX) {
        out.truncate(base + 1);
        return;
    }
    let last = out.len() - base - 1;
    for i in 0..=last {
        let cf = out[base + i];
        if i > 0 && (!field_comments(t, cf).is_empty() || t.pos(cf).is_newline()) {
            out.truncate(base + i);
            return;
        }
        if i < last
            && let Node::Field(fd) = t.node(cf)
            && !fd.attrs.is_empty()
        {
            out.truncate(base + i + 1);
            return;
        }
    }
}

pub(crate) fn is_contiguous_opener(t: &Tree<'_>, e: NodeId) -> bool {
    matches!(
        t.node(e),
        Node::Struct { .. }
            | Node::List { .. }
            | Node::Paren { .. }
            | Node::Call { .. }
            | Node::Index { .. }
    )
}

pub(crate) fn node_is_contiguous_opener(t: &Tree<'_>, n: NodeId) -> bool {
    match t.node(n) {
        Node::Embed { expr } => is_contiguous_opener(t, *expr),
        _ => is_contiguous_opener(t, n),
    }
}

pub(crate) fn no_elem_has_newline(t: &Tree<'_>, elems: &[NodeId]) -> bool {
    elems
        .iter()
        .all(|&e| leading_rel_pos(t, e) < RelPos::Newline)
}

pub(crate) fn has_line_leading_comment(
    t: &Tree<'_>,
    prefix: &[NodeId],
    first: Option<NodeId>,
) -> bool {
    if let Some(&cg) = prefix.first()
        && is_line_comment(t, cg)
    {
        return true;
    }
    first
        .and_then(|f| first_comment_at(t, f, POS_DOC))
        .is_some_and(|cg| is_line_comment(t, cg))
}

pub(crate) fn open_break_doc(
    line_header: bool,
    has_interior: bool,
    force_open: bool,
    lead: RelPos,
) -> Option<DocId> {
    if line_header {
        Some(SPACE)
    } else if has_interior {
        Some(HARD)
    } else if force_open {
        super::rel_break_or(lead, Some(HARD))
    } else {
        super::rel_break(lead)
    }
}

pub(crate) fn close_break_doc(closer: RelPos, force_close: bool) -> Option<DocId> {
    if force_close {
        super::rel_break_or(closer, Some(HARD))
    } else {
        super::rel_break(closer)
    }
}

pub(crate) fn any_has_doc_comment(t: &Tree<'_>, nodes: &[NodeId]) -> bool {
    nodes.iter().any(|&n| has_comment_at(t, n, POS_DOC))
}

pub(crate) fn any_has_post_comment(t: &Tree<'_>, nodes: &[NodeId]) -> bool {
    nodes.iter().any(|&n| has_post_comment(t, n))
}

fn has_post_comment(t: &Tree<'_>, n: NodeId) -> bool {
    if !t
        .comments(n)
        .iter()
        .any(|&cg| t.cg_position(cg) != POS_DOC && !is_line_comment(t, cg))
    {
        return false;
    }
    let manages = node_manages_interior_comments(t, n);
    let lifted = if manages {
        trailing_prefix_comments(t, n)
    } else {
        Vec::new()
    };
    classify_comments(t, n).non_doc().into_iter().any(|cg| {
        if is_line_comment(t, cg) {
            return false;
        }
        let p = t.cg_position(cg);
        !(manages && (p == POS_PREFIX || p == POS_SUFFIX) && !lifted.contains(&cg))
    })
}

pub(crate) fn elem_break(t: &Tree<'_>, e: NodeId) -> Option<DocId> {
    super::rel_break_or(leading_rel_pos(t, e), Some(BREAK_OR_SPACE))
}

pub(crate) fn brackets_lack_rel_pos(t: &Tree<'_>, e: NodeId) -> bool {
    let none = |a: Pos, b: Pos| a.rel() == RelPos::None && b.rel() == RelPos::None;
    match t.node(e) {
        Node::Struct { lbrace, rbrace, .. } => none(*lbrace, *rbrace),
        Node::List { lbrack, rbrack, .. } | Node::Index { lbrack, rbrack, .. } => {
            none(*lbrack, *rbrack)
        }
        Node::Paren { lparen, rparen, .. } | Node::Call { lparen, rparen, .. } => {
            none(*lparen, *rparen)
        }
        _ => false,
    }
}

pub(crate) fn all_brackets_lack_rel_pos(t: &Tree<'_>, elems: &[NodeId]) -> bool {
    !elems.is_empty() && elems.iter().all(|&e| brackets_lack_rel_pos(t, e))
}

pub(crate) fn list_omits_commas(t: &Tree<'_>, elems: &[NodeId], lbrack: Pos, rbrack: Pos) -> bool {
    if elems.is_empty() || !lbrack.is_scanned() {
        return false;
    }
    for &e in &elems[1..] {
        if !t.pos(e).has_comma() && leading_rel_pos(t, e) >= RelPos::Newline {
            return true;
        }
    }
    elems.len() == 1 && !rbrack.has_comma()
}

pub(crate) fn unary_op_merges_with_operand(t: &Tree<'_>, op: T, operand: NodeId) -> bool {
    let Node::Unary { op: inner, .. } = t.node(operand) else {
        return false;
    };
    let lead = inner.as_str().as_bytes().first().copied().unwrap_or(0);
    match op {
        T::Lss => lead == b'-' || lead == b'=',
        T::Gtr | T::Not => lead == b'=',
        _ => false,
    }
}

fn leading_unary_op(t: &Tree<'_>, mut e: NodeId) -> Option<T> {
    loop {
        match t.node(e) {
            Node::Binary { x, .. } => e = *x,
            Node::Unary { op, .. } => return Some(*op),
            _ => return None,
        }
    }
}

pub(crate) fn alias_equals_merges_with_expr(t: &Tree<'_>, e: NodeId) -> bool {
    matches!(leading_unary_op(t, e), Some(T::Eql | T::Mat))
}

pub(crate) fn operators_would_merge(t: &Tree<'_>, op: T, rhs: NodeId) -> bool {
    let lead = leading_unary_op(t, rhs);
    match op {
        T::Add => lead == Some(T::Add),
        T::Sub => lead == Some(T::Sub),
        T::Quo => lead == Some(T::Mul),
        _ => false,
    }
}

pub(crate) fn is_bracketed_injection_target(t: &Tree<'_>, e: NodeId) -> bool {
    match t.node(e) {
        Node::Struct { .. } => braced(t, e),
        Node::List { lbrack, hash, .. } => lbrack.is_valid() || hash.is_valid(),
        _ => false,
    }
}

fn bracket_close(t: &Tree<'_>, e: NodeId) -> (Pos, bool, bool) {
    match t.node(e) {
        Node::Struct { rbrace, elts, .. } if braced(t, e) => (*rbrace, elts.is_empty(), true),
        Node::List {
            rbrack,
            elts,
            lbrack,
            hash,
        } if lbrack.is_valid() || hash.is_valid() => (*rbrack, elts.is_empty(), true),
        _ => (Pos::NONE, false, false),
    }
}

fn comment_trails_bracket(
    t: &Tree<'_>,
    cg: NodeId,
    close: Pos,
    empty: bool,
    bracketed: bool,
) -> bool {
    if !bracketed {
        return true;
    }
    let slash = t.pos(cg);
    if t.cg_list(cg).is_empty() || !close.has_abs() || !slash.has_abs() {
        return t.cg_line(cg);
    }
    !empty || slash.offset() > close.offset()
}

/// Go's `trailingPrefixComments`.
pub(crate) fn trailing_prefix_comments(t: &Tree<'_>, n: NodeId) -> Vec<NodeId> {
    let (close, empty, bracketed) = match t.node(n) {
        Node::Binary { y, .. } => bracket_close(t, *y),
        Node::Struct { rbrace, elts, .. } => (*rbrace, elts.is_empty(), true),
        Node::List { rbrack, elts, .. } => (*rbrack, elts.is_empty(), true),
        _ => return Vec::new(),
    };
    t.comments(n)
        .iter()
        .copied()
        .filter(|&cg| {
            t.cg_position(cg) == POS_PREFIX
                && comment_trails_bracket(t, cg, close, empty, bracketed)
        })
        .collect()
}

pub(crate) fn non_trailing_prefix(t: &Tree<'_>, n: NodeId, prefix: Vec<NodeId>) -> Vec<NodeId> {
    let lifted = trailing_prefix_comments(t, n);
    if lifted.is_empty() {
        return prefix;
    }
    prefix
        .into_iter()
        .filter(|cg| !lifted.contains(cg))
        .collect()
}

pub(crate) fn is_leaf_lit_value(t: &Tree<'_>, v: Option<NodeId>) -> bool {
    v.is_some_and(|v| {
        matches!(
            t.node(v),
            Node::Ident { .. } | Node::BasicLit { .. } | Node::Bottom { .. } | Node::BadExpr { .. }
        )
    })
}

/// Whether [`wrap_for_precedence`] parenthesises `e`.
pub(crate) fn needs_parens(t: &Tree<'_>, e: NodeId, prec: i32) -> bool {
    match t.node(e) {
        Node::Binary { op, .. } => precedence(*op) < prec,
        Node::Func { ret, body, .. } => ret.is_some() || body.is_some(),
        _ => false,
    }
}

pub(crate) fn binary_walk(t: &Tree<'_>, e: NodeId) -> (bool, bool) {
    crate::grow(|| binary_walk_inner(t, e))
}

fn binary_walk_inner(t: &Tree<'_>, e: NodeId) -> (bool, bool) {
    let Node::Binary { x, op, y, .. } = t.node(e) else {
        return (false, false);
    };
    let p = precedence(*op);
    let (mut h6, mut h7) = (p == 6, p == 7);
    if let Node::Binary { op: lop, .. } = t.node(*x)
        && precedence(*lop) >= p
    {
        let (a, b) = binary_walk(t, *x);
        h6 |= a;
        h7 |= b;
    }
    if let Node::Binary { op: rop, .. } = t.node(*y)
        && precedence(*rop) > p
    {
        let (a, b) = binary_walk(t, *y);
        h6 |= a;
        h7 |= b;
    }
    (h6, h7)
}

/// Go's `operandDepth`.
pub(crate) fn operand_depth(t: &Tree<'_>, parent: NodeId, depth: i32, child: NodeId) -> i32 {
    let paren = |e: NodeId, prec: i32, depth: i32| match t.node(e) {
        Node::Binary { op, .. } if precedence(*op) < prec => (depth - 1).max(1),
        _ => depth,
    };
    match t.node(parent) {
        Node::Binary { x, op, .. } => {
            let prec = precedence(*op);
            if child != *x {
                return paren(child, prec + 1, depth + 1);
            }
            if let Node::Binary { op: cop, .. } = t.node(child)
                && precedence(*cop) == prec
            {
                return depth;
            }
            paren(child, prec, depth + 1)
        }
        Node::Unary { .. } => paren(child, UNARY_PREC, depth),
        Node::Postfix { .. } | Node::Selector { .. } => paren(child, HIGHEST_PREC, depth),
        Node::Paren { .. } => {
            if matches!(t.node(child), Node::Paren { .. }) && t.comments(child).is_empty() {
                depth
            } else {
                (depth - 1).max(1)
            }
        }
        Node::Index { x, .. } | Node::Slice { x, .. } => {
            if child == *x {
                1
            } else {
                depth + 1
            }
        }
        Node::Interpolation { .. } => depth + 1,
        Node::Call { fun, args, .. } => {
            let depth = if args.len() > 1 { depth + 1 } else { depth };
            if child == *fun {
                paren(child, HIGHEST_PREC, depth)
            } else {
                depth
            }
        }
        Node::Func { ret, body, .. } => {
            if Some(child) == *ret || Some(child) == *body {
                1
            } else {
                depth
            }
        }
        Node::FuncParam(_) => depth,
        _ => 1,
    }
}

/// Go's `bracelessChainCollapsible`.
pub(crate) fn braceless_chain_collapsible(t: &Tree<'_>, v: Option<NodeId>) -> bool {
    let Some(v) = v else { return false };
    let Node::Struct { elts, .. } = t.node(v) else {
        return false;
    };
    if braced(t, v) || elts.len() != 1 {
        return false;
    }
    let inner = elts[0];
    let Node::Field(fd) = t.node(inner) else {
        return false;
    };
    fd.attrs.is_empty() && field_comments(t, inner).is_empty() && t.comments(v).is_empty()
}

pub(crate) fn val_needs_leading_break(t: &Tree<'_>, v: Option<NodeId>) -> bool {
    let Some(v) = v else { return false };
    if let Node::Struct { elts, .. } = t.node(v)
        && !braced(t, v)
    {
        if !braceless_chain_collapsible(t, Some(v)) {
            return false;
        }
        return t.pos(elts[0]).is_newline();
    }
    t.pos(v).is_newline()
}

pub(crate) fn flattens_right(t: &Tree<'_>, y: NodeId) -> bool {
    match t.node(y) {
        Node::Binary { op: T::And, .. } => true,
        Node::Binary { op: T::Or, .. } => !has_marked_disjunct(t, y),
        _ => false,
    }
}

fn has_marked_disjunct(t: &Tree<'_>, e: NodeId) -> bool {
    match t.node(e) {
        Node::Unary { op, .. } => *op == T::Mul,
        Node::Binary {
            op: T::Or, x, y, ..
        } => has_marked_disjunct(t, *x) || has_marked_disjunct(t, *y),
        _ => false,
    }
}

/// Go's binary operator precedence; 0 for other tokens.
pub(crate) fn precedence(t: T) -> i32 {
    i32::from(t.precedence())
}
