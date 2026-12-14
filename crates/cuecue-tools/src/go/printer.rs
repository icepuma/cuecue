//! Go's `go/printer` (printer.go, nodes.go, comment.go, gobuild.go). Debug output and
//! `SourcePos` line directives are not ported: nothing here uses them.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::ast::{
    self, BasicLit, BlockStmt, Comment, CommentGroup, Decl, Expr, Field, FieldList, FuncType,
    Ident, Spec, Stmt,
};
use super::tabwriter;
use super::token::{self, NO_POS, Pos, Position, Token};

/// `printer.RawFormat`.
pub(crate) const RAW_FORMAT: u32 = 1;
/// `printer.TabIndent`.
pub(crate) const TAB_INDENT: u32 = 2;
/// `printer.UseSpaces`.
pub(crate) const USE_SPACES: u32 = 4;
/// go/printer's `normalizeNumbers`, set by go/format.
pub(crate) const NORMALIZE_NUMBERS: u32 = 1 << 30;

const MAX_NEWLINES: usize = 2;
const INFINITY: usize = 1 << 30;

/// `printer.Config`.
#[derive(Clone, Copy)]
pub(crate) struct Config {
    pub mode: u32,
    pub tabwidth: usize,
    pub indent: usize,
}

/// The nodes `Fprint` prints.
#[derive(Clone, Copy)]
pub(crate) enum Node<'a> {
    Expr(&'a Expr),
    Stmt(&'a Stmt),
    File(&'a ast::File),
}

impl Node<'_> {
    /// The key of go/printer's `nodeSizes` map. Go keys it by node identity; a node of the
    /// parsed source is identified as well by its kind and source range, which stays
    /// valid for the copies (such as identifier lists turned into expression lists) that
    /// stand in for Go's shared pointers.
    fn key(&self) -> NodeKey {
        match self {
            Node::Expr(e) => (0, std::mem::discriminant(*e).hash_key(), e.pos(), e.end()),
            Node::Stmt(s) => (1, std::mem::discriminant(*s).hash_key(), s.pos(), s.end()),
            Node::File(f) => (3, 0, f.package, f.end),
        }
    }
}

type NodeKey = (u8, u64, Pos, Pos);

trait HashKey {
    fn hash_key(&self) -> u64;
}

impl<T> HashKey for std::mem::Discriminant<T> {
    fn hash_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ws {
    Ignore,
    Blank,
    Vtab,
    Newline,
    Formfeed,
    Indent,
    Unindent,
}

impl Ws {
    fn byte(self) -> u8 {
        match self {
            Ws::Ignore => 0,
            Ws::Blank => b' ',
            Ws::Vtab => 0x0b,
            Ws::Newline => b'\n',
            Ws::Formfeed => 0x0c,
            Ws::Indent => b'>',
            Ws::Unindent => b'<',
        }
    }
}

const NO_EXTRA_BLANK: u8 = 1;
const NO_EXTRA_LINEBREAK: u8 = 2;

const COMMA_TERM: u8 = 1;
const NO_INDENT: u8 = 2;

const FILTERED_MSG: &str = "contains filtered or unexported fields";

#[derive(Clone, Copy, PartialEq)]
enum ParamMode {
    Func,
    FuncT,
    TypeT,
}

/// One argument of `printer.print`.
#[derive(Clone, Copy)]
enum Arg<'s> {
    Mode(u8),
    Ws(Ws),
    Ident(&'s str),
    Lit(&'s str, Token),
    Tok(Token),
    Str(&'s str),
}

#[derive(Clone, Copy)]
struct CommentInfo {
    cindex: usize,
    comment: Option<usize>,
    comment_offset: usize,
    comment_newline: bool,
}

type NodeSizes = Rc<RefCell<HashMap<NodeKey, usize>>>;

struct Printer<'a> {
    cfg: Config,
    file: &'a token::File,
    groups: &'a [CommentGroup],
    output: Vec<u8>,
    indent: isize,
    level: isize,
    mode: u8,
    end_alignment: bool,
    implied_semi: bool,
    last_tok: Token,
    prev_open: Token,
    wsbuf: Vec<Ws>,
    go_build: Vec<usize>,
    plus_build: Vec<usize>,
    pos: Position,
    out: Position,
    last: Position,
    line_ptr: Option<Rc<Cell<usize>>>,
    comments: Option<Vec<CommentGroup>>,
    use_node_comments: bool,
    ci: CommentInfo,
    node_sizes: NodeSizes,
    cached_pos: Option<Pos>,
    cached_line: usize,
}

const WSBUF_CAP: usize = 16;

/// `Config.Fprint`: the printed bytes of `node`, whose positions are in `file` and whose
/// comment groups (`Cg`) index `groups`.
pub(crate) fn fprint(
    cfg: Config,
    file: &token::File,
    groups: &[CommentGroup],
    node: Node<'_>,
) -> Vec<u8> {
    cfg_fprint(
        cfg,
        file,
        groups,
        node,
        Rc::new(RefCell::new(HashMap::new())),
    )
}

fn cfg_fprint(
    cfg: Config,
    file: &token::File,
    groups: &[CommentGroup],
    node: Node<'_>,
    node_sizes: NodeSizes,
) -> Vec<u8> {
    let mut p = Printer {
        cfg,
        file,
        groups,
        output: Vec::new(),
        indent: 0,
        level: 0,
        mode: 0,
        end_alignment: false,
        implied_semi: false,
        last_tok: Token::Illegal,
        prev_open: Token::Illegal,
        wsbuf: Vec::with_capacity(WSBUF_CAP),
        go_build: Vec::new(),
        plus_build: Vec::new(),
        pos: Position {
            line: 1,
            column: 1,
            ..Position::default()
        },
        out: Position {
            line: 1,
            column: 1,
            ..Position::default()
        },
        last: Position::default(),
        line_ptr: None,
        comments: None,
        use_node_comments: false,
        ci: CommentInfo {
            cindex: 0,
            comment: None,
            comment_offset: 0,
            comment_newline: false,
        },
        node_sizes,
        cached_pos: None,
        cached_line: 0,
    };
    p.print_node(node);
    p.implied_semi = false;
    p.flush(
        &Position {
            offset: INFINITY,
            line: INFINITY,
            ..Position::default()
        },
        Token::Eof,
    );
    p.fix_go_build_lines();
    let trimmed = trim(&p.output);
    if cfg.mode & RAW_FORMAT != 0 {
        return trimmed;
    }
    let mut minwidth = cfg.tabwidth;
    let padchar = if cfg.mode & USE_SPACES != 0 {
        b' '
    } else {
        b'\t'
    };
    let mut twmode = tabwriter::DISCARD_EMPTY_COLUMNS;
    if cfg.mode & TAB_INDENT != 0 {
        minwidth = 0;
        twmode |= tabwriter::TAB_INDENT;
    }
    // The trimmer sits after the tabwriter in Go; it only strips escapes and trailing
    // white space per line, so applying it to the tabwriter's output is the same.
    let mut tw = tabwriter::Writer::new(minwidth, cfg.tabwidth, 1, padchar, twmode);
    tw.write(&p.output);
    trim(&tw.flush())
}

/// go/printer's `trimmer`: drops the white space before line breaks and the tabwriter
/// escapes, and turns vertical tabs into tabs and form feeds into newlines.
fn trim(data: &[u8]) -> Vec<u8> {
    #[derive(PartialEq)]
    enum State {
        Space,
        Escape,
        Text,
    }
    let mut out = Vec::with_capacity(data.len());
    let mut state = State::Space;
    let mut space: Vec<u8> = Vec::new();
    let mut m = 0;
    for (n, &b0) in data.iter().enumerate() {
        let b = if b0 == 0x0b { b'\t' } else { b0 };
        match state {
            State::Space => match b {
                b'\t' | b' ' => space.push(b),
                b'\n' | 0x0c => {
                    space.clear();
                    out.push(b'\n');
                }
                tabwriter::ESCAPE => {
                    out.extend_from_slice(&space);
                    state = State::Escape;
                    m = n + 1;
                }
                _ => {
                    out.extend_from_slice(&space);
                    state = State::Text;
                    m = n;
                }
            },
            State::Escape => {
                if b == tabwriter::ESCAPE {
                    out.extend_from_slice(&data[m..n]);
                    state = State::Space;
                    space.clear();
                }
            }
            State::Text => match b {
                b'\t' | b' ' => {
                    out.extend_from_slice(&data[m..n]);
                    state = State::Space;
                    space.clear();
                    space.push(b);
                }
                b'\n' | 0x0c => {
                    out.extend_from_slice(&data[m..n]);
                    state = State::Space;
                    space.clear();
                    out.push(b'\n');
                }
                tabwriter::ESCAPE => {
                    out.extend_from_slice(&data[m..n]);
                    state = State::Escape;
                    m = n + 1;
                }
                _ => {}
            },
        }
    }
    if state != State::Space {
        out.extend_from_slice(&data[m..]);
    }
    out
}

fn nlimit(n: usize) -> usize {
    n.min(MAX_NEWLINES)
}

fn may_combine(prev: Token, next: u8) -> bool {
    match prev {
        Token::Int => next == b'.',
        Token::Add => next == b'+',
        Token::Sub => next == b'-',
        Token::Quo => next == b'*',
        Token::Lss => next == b'-' || next == b'<',
        Token::And => next == b'&' || next == b'^',
        _ => false,
    }
}

fn is_blank(s: &str) -> bool {
    s.bytes().all(|b| b <= b' ')
}

fn common_prefix<'s>(a: &'s str, b: &str) -> &'s str {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let mut i = 0;
    while i < ab.len() && i < bb.len() && ab[i] == bb[i] && (ab[i] <= b' ' || ab[i] == b'*') {
        i += 1;
    }
    &a[..i]
}

/// `strings.TrimRightFunc(s, unicode.IsSpace)`.
fn trim_right(s: &str) -> &str {
    s.trim_end_matches(|c: char| {
        matches!(
            c,
            '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' ' | '\u{85}' | '\u{A0}'
        ) || (u32::from(c) > 0xff && c.is_whitespace())
    })
}

fn strip_common_prefix(lines: &mut [String]) {
    if lines.len() <= 1 {
        return;
    }
    let mut prefix = String::new();
    let mut prefix_set = false;
    if lines.len() > 2 {
        let n = lines.len();
        for line in &mut lines[1..n - 1] {
            if is_blank(line) {
                line.clear();
            } else {
                if !prefix_set {
                    prefix.clone_from(line);
                    prefix_set = true;
                }
                prefix = common_prefix(&prefix, line).to_owned();
            }
        }
    }
    if !prefix_set {
        let line = &lines[lines.len() - 1];
        common_prefix(line, line).clone_into(&mut prefix);
    }
    let mut line_of_stars = false;
    if let Some((p, _)) = prefix.split_once('*') {
        prefix = p.strip_suffix(' ').unwrap_or(p).to_owned();
        line_of_stars = true;
    } else {
        let first = lines[0].as_bytes();
        if is_blank(&lines[0][2..]) {
            let pb = prefix.as_bytes();
            let mut i = pb.len();
            let mut n = 0;
            while n < 3 && i > 0 && pb[i - 1] == b' ' {
                i -= 1;
                n += 1;
            }
            if i == pb.len() && i > 0 && pb[i - 1] == b'\t' {
                i -= 1;
            }
            prefix.truncate(i);
        } else {
            let mut suffix = vec![0u8; first.len()];
            let mut n = 2;
            while n < first.len() && first[n] <= b' ' {
                suffix[n] = first[n];
                n += 1;
            }
            let suffix: Vec<u8> = if n > 2 && suffix[2] == b'\t' {
                suffix[2..n].to_vec()
            } else {
                suffix[0] = b' ';
                suffix[1] = b' ';
                suffix[..n].to_vec()
            };
            let suffix = String::from_utf8_lossy(&suffix).into_owned();
            if let Some(p) = prefix.strip_suffix(&suffix) {
                prefix = p.to_owned();
            }
        }
    }
    let last_i = lines.len() - 1;
    let mut closing = "*/";
    let before = lines[last_i]
        .split_once(closing)
        .map_or(lines[last_i].as_str(), |(b, _)| b)
        .to_owned();
    if is_blank(&before) {
        if line_of_stars {
            closing = " */";
        }
        lines[last_i] = format!("{prefix}{closing}");
    } else {
        prefix = common_prefix(&prefix, &lines[last_i]).to_owned();
    }
    for line in lines.iter_mut().skip(1) {
        if !line.is_empty() {
            *line = line[prefix.len()..].to_owned();
        }
    }
}

/// go/printer's `formatDocComment`.
fn format_doc_comment(list: &[Comment]) -> Vec<Comment> {
    let kind;
    let mut text;
    let mut directives = Vec::new();
    if list.len() == 1 && list[0].text.starts_with("/*") {
        kind = "/*";
        text = list[0].text.clone();
        if !text.contains('\n') || all_stars(&text) {
            return list.to_vec();
        }
        text = text[2..text.len() - 2].to_owned();
    } else if list[0].text.starts_with("//") {
        kind = "//";
        text = String::new();
        for c in list {
            let Some(after) = c.text.strip_prefix("//") else {
                return list.to_vec();
            };
            if super::doc_comment::is_directive(after) {
                directives.push(c.clone());
                continue;
            }
            text.push_str(after.strip_prefix(' ').unwrap_or(after));
            text.push('\n');
        }
    } else {
        return list.to_vec();
    }
    if text.is_empty() {
        return list.to_vec();
    }
    let text = super::doc_comment::comment(&text);
    let slash = list[0].slash;
    if kind == "/*" {
        return vec![Comment {
            slash,
            text: format!("/*\n{text}*/"),
        }];
    }
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let (line, r) = rest.split_once('\n').unwrap_or((rest, ""));
        rest = r;
        let line = if line.is_empty() {
            "//".to_owned()
        } else if line.starts_with('\t') {
            format!("//{line}")
        } else {
            format!("// {line}")
        };
        out.push(Comment { slash, text: line });
    }
    if !directives.is_empty() {
        out.push(Comment {
            slash,
            text: "//".to_owned(),
        });
        out.extend(directives.into_iter().map(|c| Comment {
            slash,
            text: c.text,
        }));
    }
    out
}

fn all_stars(text: &str) -> bool {
    let b = text.as_bytes();
    for i in 0..b.len() {
        if b[i] == b'\n' {
            let mut j = i + 1;
            while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
                j += 1;
            }
            if j < b.len() && b[j] != b'*' {
                return false;
            }
        }
    }
    true
}

fn is_nl(b: u8) -> bool {
    b == b'\n' || b == 0x0c
}

fn walk_binary(op: Token, x: &Expr, y: &Expr) -> (bool, bool, usize) {
    let (mut has4, mut has5, mut max_problem) = (false, false, 0);
    match op.precedence() {
        4 => has4 = true,
        5 => has5 = true,
        _ => {}
    }
    if let Expr::Binary {
        x: lx,
        op: lop,
        y: ly,
        ..
    } = x
        && lop.precedence() >= op.precedence()
    {
        let (h4, h5, mp) = walk_binary(*lop, lx, ly);
        has4 |= h4;
        has5 |= h5;
        max_problem = max_problem.max(mp);
    }
    match y {
        Expr::Binary {
            x: rx,
            op: rop,
            y: ry,
            ..
        } => {
            if rop.precedence() > op.precedence() {
                let (h4, h5, mp) = walk_binary(*rop, rx, ry);
                has4 |= h4;
                has5 |= h5;
                max_problem = max_problem.max(mp);
            }
        }
        Expr::Star { .. } => {
            if op == Token::Quo {
                max_problem = 5;
            }
        }
        Expr::Unary { op: rop, .. } => match format!("{}{}", op.as_str(), rop.as_str()).as_str() {
            "/*" | "&&" | "&^" => max_problem = 5,
            "++" | "--" => max_problem = max_problem.max(4),
            _ => {}
        },
        _ => {}
    }
    (has4, has5, max_problem)
}

fn cutoff(op: Token, x: &Expr, y: &Expr, depth: usize) -> u8 {
    let (has4, has5, max_problem) = walk_binary(op, x, y);
    if max_problem > 0 {
        return u8::try_from(max_problem + 1).unwrap_or(u8::MAX);
    }
    if has4 && has5 {
        if depth == 1 {
            return 5;
        }
        return 4;
    }
    if depth == 1 {
        return 6;
    }
    4
}

fn diff_prec(expr: &Expr, prec: u8) -> usize {
    match expr {
        Expr::Binary { op, .. } if op.precedence() == prec => 0,
        _ => 1,
    }
}

fn reduce_depth(depth: usize) -> usize {
    depth.saturating_sub(1).max(1)
}

fn combines_with_name(x: &Expr) -> bool {
    match x {
        Expr::Star { x, .. } | Expr::Paren { x, .. } => !is_type_elem(x),
        Expr::Binary { x, y, .. } => combines_with_name(x) && !is_type_elem(y),
        _ => false,
    }
}

fn is_type_elem(x: &Expr) -> bool {
    match x {
        Expr::ArrayType { .. }
        | Expr::StructType { .. }
        | Expr::FuncType(_)
        | Expr::InterfaceType { .. }
        | Expr::MapType { .. }
        | Expr::ChanType { .. } => true,
        Expr::Unary { op, .. } => *op == Token::Tilde,
        Expr::Binary { x, y, .. } => is_type_elem(x) || is_type_elem(y),
        Expr::Paren { x, .. } => is_type_elem(x),
        _ => false,
    }
}

fn is_type_name(x: &Expr) -> bool {
    match x {
        Expr::Ident(_) => true,
        Expr::Selector { x, .. } => is_type_name(x),
        _ => false,
    }
}

/// go/printer's `stripParens`: parentheses around `x` that `ast.Inspect` finds no
/// composite literal of a type name in.
fn strip_parens(x: &Expr) -> &Expr {
    if let Expr::Paren { x: inner, .. } = x {
        let mut strip = true;
        ast::inspect_exprs(inner, &mut |n| match n {
            Expr::Paren { .. } => false,
            Expr::CompositeLit { typ, .. } => {
                if typ.as_deref().is_some_and(is_type_name) {
                    strip = false;
                }
                false
            }
            _ => true,
        });
        if strip {
            return strip_parens(inner);
        }
    }
    x
}

fn strip_parens_always(x: &Expr) -> &Expr {
    if let Expr::Paren { x, .. } = x {
        return strip_parens_always(x);
    }
    x
}

fn is_composite_lit_like(x: &Expr) -> bool {
    match strip_parens_always(x) {
        Expr::CompositeLit { .. } => true,
        Expr::Unary { op, x, .. } => {
            *op == Token::And && matches!(strip_parens_always(x), Expr::CompositeLit { .. })
        }
        _ => false,
    }
}

fn ident_list_size(list: &[Ident], max_size: usize) -> usize {
    let mut size = 0;
    for (i, x) in list.iter().enumerate() {
        if i > 0 {
            size += 2;
        }
        size += x.name.chars().count();
        if size >= max_size {
            break;
        }
    }
    size
}

fn normalized_number(lit: &BasicLit) -> Option<String> {
    if !matches!(lit.kind, Token::Int | Token::Float | Token::Imag) {
        return None;
    }
    if lit.value.len() < 2 {
        return None;
    }
    let mut x = lit.value.clone();
    match &x[..2] {
        "0X" => {
            x = format!("0x{}", &x[2..]);
            if let Some(i) = x.rfind('P') {
                x.replace_range(i..=i, "p");
            }
        }
        "0x" => {
            let i = x.rfind('P')?;
            x.replace_range(i..=i, "p");
        }
        "0O" => x = format!("0o{}", &x[2..]),
        "0o" | "0b" => return None,
        "0B" => x = format!("0b{}", &x[2..]),
        _ => {
            if let Some(i) = x.rfind('E') {
                x.replace_range(i..=i, "e");
            } else if x.ends_with('i') && !x.contains(['.', 'e']) {
                x = x.trim_start_matches(['0', '_']).to_owned();
                if x == "i" {
                    "0i".clone_into(&mut x);
                }
            }
        }
    }
    Some(x)
}

/// go/printer's `sanitizeImportPath`.
fn sanitize_import_path(lit: &BasicLit) -> Option<String> {
    const ILLEGAL: &str = "!\"#$%&'()*,:;<=>?[\\]^{|}`\u{FFFD}";
    if lit.kind != Token::String {
        return None;
    }
    let s = super::strconv::unquote(lit.value.as_bytes())?;
    let s = String::from_utf8(s).ok()?;
    if s.is_empty() {
        return None;
    }
    for r in s.chars() {
        if !super::unicode::is_graphic(r) || super::unicode::is_space(r) || ILLEGAL.contains(r) {
            return None;
        }
    }
    let q = super::strconv::quote(&s);
    if q == lit.value {
        return None;
    }
    Some(q)
}

fn keep_type_column(specs: &[Spec]) -> Vec<bool> {
    let mut m = vec![false; specs.len()];
    let populate = |m: &mut Vec<bool>, i: usize, j: usize, keep: bool| {
        if keep {
            for x in &mut m[i..j] {
                *x = true;
            }
        }
    };
    let mut i0: Option<usize> = None;
    let mut keep_type = false;
    for (i, s) in specs.iter().enumerate() {
        let Spec::Value { typ, values, .. } = s else {
            continue;
        };
        if values.is_empty() {
            if let Some(start) = i0.take() {
                populate(&mut m, start, i, keep_type);
            }
        } else if i0.is_none() {
            i0 = Some(i);
            keep_type = false;
        }
        if typ.is_some() {
            keep_type = true;
        }
    }
    if let Some(start) = i0 {
        populate(&mut m, start, specs.len(), keep_type);
    }
    m
}

fn log2ish(x: f64) -> f64 {
    let (f, e) = frexp(x);
    f64::from(e) + 2.0 * (f - 1.0)
}

fn exp2ish(x: f64) -> f64 {
    let n = x.floor();
    let f = x - n;
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Go's int(n) of a small exponent"
    )]
    ldexp(1.0 + f, n as i32)
}

/// Go's `math.Frexp` for positive finite `x`.
fn frexp(x: f64) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let bits = x.to_bits();
    let exp = i32::try_from((bits >> 52) & 0x7ff).unwrap_or(0);
    if exp == 0 {
        let (f, e) = frexp(x * f64::from(1u32 << 31) * f64::from(1u32 << 23));
        return (f, e - 54);
    }
    let e = exp - 1022;
    let f = f64::from_bits((bits & !(0x7ff << 52)) | (1022 << 52));
    (f, e)
}

/// Go's `math.Ldexp`.
fn ldexp(frac: f64, exp: i32) -> f64 {
    frac * 2f64.powi(exp)
}

impl<'a> Printer<'a> {
    fn group(&self, cg: ast::Cg) -> Option<&'a CommentGroup> {
        cg.map(|i| &self.groups[i])
    }

    fn comments_have_newline(&mut self, list: &[Comment]) -> bool {
        let line = self.line_for(list[0].pos());
        for (i, c) in list.iter().enumerate() {
            if i > 0 && self.line_for(c.pos()) != line {
                return true;
            }
            let t = c.text.as_bytes();
            if t.len() >= 2 && (t[1] == b'/' || c.text.contains('\n')) {
                return true;
            }
        }
        false
    }

    fn cur_comment(&self) -> &CommentGroup {
        let comments = self.comments.as_ref().expect("comments");
        &comments[self.ci.comment.expect("a comment")]
    }

    fn next_comment(&mut self) {
        let n = self.comments.as_ref().map_or(0, Vec::len);
        while self.ci.cindex < n {
            let i = self.ci.cindex;
            self.ci.cindex += 1;
            let list = self.comments.as_ref().expect("comments")[i].list.clone();
            if !list.is_empty() {
                self.ci.comment = Some(i);
                self.ci.comment_offset = self.pos_for(list[0].pos()).offset;
                self.ci.comment_newline = self.comments_have_newline(&list);
                return;
            }
        }
        self.ci.comment_offset = INFINITY;
    }

    fn comment_before(&self, next: &Position) -> bool {
        self.ci.comment_offset < next.offset && (!self.implied_semi || !self.ci.comment_newline)
    }

    fn comment_size_before(&mut self, next: &Position) -> usize {
        let saved = self.ci;
        let mut size = 0;
        while self.comment_before(next) {
            size += self
                .cur_comment()
                .list
                .iter()
                .map(|c| c.text.len())
                .sum::<usize>();
            self.next_comment();
        }
        self.ci = saved;
        size
    }

    fn record_line(&mut self, line: &Rc<Cell<usize>>) {
        self.line_ptr = Some(line.clone());
    }

    fn lines_from(&self, line: usize) -> isize {
        isize::try_from(self.out.line).unwrap_or(0) - isize::try_from(line).unwrap_or(0)
    }

    fn pos_for(&self, pos: Pos) -> Position {
        self.file.set_position_for(pos, false)
    }

    fn line_for(&mut self, pos: Pos) -> usize {
        if self.cached_pos != Some(pos) {
            self.cached_pos = Some(pos);
            self.cached_line = self.file.set_position_for(pos, false).line;
        }
        self.cached_line
    }

    fn write_indent(&mut self) {
        let n = usize::try_from(isize::try_from(self.cfg.indent).unwrap_or(0) + self.indent)
            .unwrap_or(0);
        self.output.extend(std::iter::repeat_n(b'\t', n));
        self.pos.offset += n;
        self.pos.column += n;
        self.out.column += n;
    }

    fn write_byte(&mut self, ch: u8, n: usize) {
        let mut ch = ch;
        if self.end_alignment {
            match ch {
                b'\t' | 0x0b => ch = b' ',
                b'\n' | 0x0c => {
                    ch = 0x0c;
                    self.end_alignment = false;
                }
                _ => {}
            }
        }
        if self.out.column == 1 {
            self.write_indent();
        }
        self.output.extend(std::iter::repeat_n(ch, n));
        self.pos.offset += n;
        if ch == b'\n' || ch == 0x0c {
            self.pos.line += n;
            self.out.line += n;
            self.pos.column = 1;
            self.out.column = 1;
            return;
        }
        self.pos.column += n;
        self.out.column += n;
    }

    fn write_string(&mut self, pos: &Position, s: &str, is_lit: bool) {
        if self.out.column == 1 {
            self.write_indent();
        }
        if pos.is_valid() {
            self.pos = pos.clone();
        }
        if is_lit {
            self.output.push(tabwriter::ESCAPE);
        }
        self.output.extend_from_slice(s.as_bytes());
        let b = s.as_bytes();
        let mut nlines = 0;
        let mut li = 0;
        for (i, &ch) in b.iter().enumerate() {
            if ch == b'\n' || ch == 0x0c {
                nlines += 1;
                li = i;
                self.end_alignment = true;
            }
        }
        self.pos.offset += b.len();
        if nlines > 0 {
            self.pos.line += nlines;
            self.out.line += nlines;
            let c = b.len() - li;
            self.pos.column = c;
            self.out.column = c;
        } else {
            self.pos.column += b.len();
            self.out.column += b.len();
        }
        if is_lit {
            self.output.push(tabwriter::ESCAPE);
        }
        self.last = self.pos.clone();
    }

    fn write_comment_prefix(
        &mut self,
        pos: &Position,
        next: &Position,
        prev: Option<&Comment>,
        tok: Token,
    ) {
        if self.output.is_empty() {
            return;
        }
        if pos.is_valid() && pos.filename != self.last.filename {
            self.write_byte(0x0c, MAX_NEWLINES);
            return;
        }
        if pos.line == self.last.line && prev.is_none_or(|c| c.text.as_bytes()[1] != b'/') {
            let mut has_sep = false;
            if prev.is_none() {
                let mut j = 0;
                for (i, w) in self.wsbuf.iter_mut().enumerate() {
                    match *w {
                        Ws::Blank => {
                            *w = Ws::Ignore;
                            continue;
                        }
                        Ws::Vtab => {
                            has_sep = true;
                            continue;
                        }
                        Ws::Indent => continue,
                        _ => {}
                    }
                    j = i;
                    break;
                }
                self.write_whitespace(j);
            }
            if !has_sep {
                let sep = if pos.line == next.line { b' ' } else { b'\t' };
                self.write_byte(sep, 1);
            }
        } else {
            let mut dropped_linebreak = false;
            let mut j = 0;
            let n = self.wsbuf.len();
            for i in 0..n {
                match self.wsbuf[i] {
                    Ws::Blank | Ws::Vtab => {
                        self.wsbuf[i] = Ws::Ignore;
                        continue;
                    }
                    Ws::Indent => continue,
                    Ws::Unindent => {
                        if i + 1 < n && self.wsbuf[i + 1] == Ws::Unindent {
                            continue;
                        }
                        if tok != Token::Rbrace && pos.column == next.column {
                            continue;
                        }
                    }
                    Ws::Newline | Ws::Formfeed => {
                        self.wsbuf[i] = Ws::Ignore;
                        dropped_linebreak = prev.is_none();
                    }
                    Ws::Ignore => {}
                }
                j = i;
                break;
            }
            self.write_whitespace(j);
            let mut n = 0;
            if pos.is_valid() && self.last.is_valid() {
                n = pos.line.saturating_sub(self.last.line);
            }
            if self.indent == 0 && dropped_linebreak {
                n += 1;
            }
            if n == 0 && prev.is_some_and(|c| c.text.as_bytes()[1] == b'/') {
                n = 1;
            }
            if n > 0 {
                self.write_byte(0x0c, nlimit(n));
            }
        }
    }

    fn write_comment(&mut self, comment: &Comment) {
        let text = &comment.text;
        let mut pos = self.pos_for(comment.pos());
        let saved_indent = self.indent;
        let restore = text.starts_with("//line ") && (!pos.is_valid() || pos.column == 1);
        if restore {
            self.indent = 0;
        }
        if text.as_bytes()[1] == b'/' {
            if super::constraint::is_go_build(text) {
                self.go_build.push(self.output.len());
            } else if super::constraint::is_plus_build(text) {
                self.plus_build.push(self.output.len());
            }
            self.write_string(&pos, trim_right(text), true);
        } else {
            let mut lines: Vec<String> = text.split('\n').map(ToOwned::to_owned).collect();
            if pos.is_valid() && pos.column == 1 && self.indent > 0 {
                for line in lines.iter_mut().skip(1) {
                    *line = format!("   {line}");
                }
            }
            strip_common_prefix(&mut lines);
            for (i, line) in lines.iter().enumerate() {
                if i > 0 {
                    self.write_byte(0x0c, 1);
                    pos = self.pos.clone();
                }
                if !line.is_empty() {
                    self.write_string(&pos, trim_right(line), true);
                }
            }
        }
        if restore {
            self.indent = saved_indent;
        }
    }

    fn write_comment_suffix(&mut self, needs_linebreak: bool) -> (bool, bool) {
        let mut needs_linebreak = needs_linebreak;
        let (mut wrote_newline, mut dropped_ff) = (false, false);
        for i in 0..self.wsbuf.len() {
            match self.wsbuf[i] {
                Ws::Blank | Ws::Vtab => self.wsbuf[i] = Ws::Ignore,
                Ws::Newline | Ws::Formfeed => {
                    if needs_linebreak {
                        needs_linebreak = false;
                        wrote_newline = true;
                    } else {
                        if self.wsbuf[i] == Ws::Formfeed {
                            dropped_ff = true;
                        }
                        self.wsbuf[i] = Ws::Ignore;
                    }
                }
                _ => {}
            }
        }
        self.write_whitespace(self.wsbuf.len());
        if needs_linebreak {
            self.write_byte(b'\n', 1);
            wrote_newline = true;
        }
        (wrote_newline, dropped_ff)
    }

    fn contains_linebreak(&self) -> bool {
        self.wsbuf
            .iter()
            .any(|&w| w == Ws::Newline || w == Ws::Formfeed)
    }

    fn intersperse_comments(&mut self, next: &Position, tok: Token) -> (bool, bool) {
        let mut last: Option<Comment> = None;
        while self.comment_before(next) {
            let group = self.cur_comment().clone();
            let mut list = group.list.clone();
            let mut changed = false;
            if tok != Token::Ident
                && self.last_tok != Token::Import
                && self.pos_for(group.pos()).column == 1
                && self.pos_for(group.end() + 1) == *next
            {
                list = format_doc_comment(&list);
                changed = true;
                if !group.list.is_empty() && list.is_empty() {
                    let gp = self.pos_for(group.pos());
                    self.write_comment_prefix(&gp, next, last.as_ref(), tok);
                    self.pos = next.clone();
                    self.last = next.clone();
                    self.next_comment();
                    return self.write_comment_suffix(false);
                }
            }
            for c in &list {
                let cp = self.pos_for(c.pos());
                self.write_comment_prefix(&cp, next, last.as_ref(), tok);
                self.write_comment(c);
                last = Some(c.clone());
            }
            if changed && let Some(l) = group.list.last() {
                last = Some(l.clone());
                self.pos = self.pos_for(l.end());
                self.last = self.pos.clone();
            }
            self.next_comment();
        }
        if let Some(last) = last {
            let mut needs_linebreak = false;
            let lt = last.text.as_bytes();
            if self.mode & NO_EXTRA_BLANK == 0
                && lt[1] == b'*'
                && self.line_for(last.pos()) == next.line
                && tok != Token::Comma
                && (tok != Token::Rparen || self.prev_open == Token::Lparen)
                && (tok != Token::Rbrack || self.prev_open == Token::Lbrack)
            {
                if self.contains_linebreak()
                    && self.mode & NO_EXTRA_LINEBREAK == 0
                    && self.level == 0
                {
                    needs_linebreak = true;
                } else {
                    self.write_byte(b' ', 1);
                }
            }
            if lt[1] == b'/'
                || tok == Token::Eof
                || (tok == Token::Rbrace && self.mode & NO_EXTRA_LINEBREAK == 0)
            {
                needs_linebreak = true;
            }
            return self.write_comment_suffix(needs_linebreak);
        }
        (false, false)
    }

    fn write_whitespace(&mut self, n: usize) {
        let mut i = 0;
        while i < n {
            match self.wsbuf[i] {
                Ws::Ignore => {}
                Ws::Indent => self.indent += 1,
                Ws::Unindent => {
                    self.indent -= 1;
                    if self.indent < 0 {
                        self.indent = 0;
                    }
                }
                ch @ (Ws::Newline | Ws::Formfeed) => {
                    if i + 1 < n && self.wsbuf[i + 1] == Ws::Unindent {
                        self.wsbuf[i] = Ws::Unindent;
                        self.wsbuf[i + 1] = Ws::Formfeed;
                        continue;
                    }
                    self.write_byte(ch.byte(), 1);
                }
                ch => self.write_byte(ch.byte(), 1),
            }
            i += 1;
        }
        self.wsbuf.drain(..n);
    }

    fn set_pos(&mut self, pos: Pos) {
        if pos != NO_POS {
            self.pos = self.pos_for(pos);
        }
    }

    fn print(&mut self, arg: &Arg<'_>) {
        let data: String;
        let mut is_lit = false;
        let mut implied_semi = false;
        match self.last_tok {
            Token::Illegal => {}
            Token::Lparen | Token::Lbrack => self.prev_open = self.last_tok,
            _ => self.prev_open = Token::Illegal,
        }
        match *arg {
            Arg::Mode(m) => {
                self.mode ^= m;
                return;
            }
            Arg::Ws(x) => {
                if x == Ws::Ignore {
                    return;
                }
                let i = self.wsbuf.len();
                if i == WSBUF_CAP {
                    self.write_whitespace(i);
                }
                self.wsbuf.push(x);
                if x == Ws::Newline || x == Ws::Formfeed {
                    self.implied_semi = false;
                }
                self.last_tok = Token::Illegal;
                return;
            }
            Arg::Ident(name) => {
                data = name.to_owned();
                implied_semi = true;
                self.last_tok = Token::Ident;
            }
            Arg::Lit(value, kind) => {
                data = value.to_owned();
                is_lit = true;
                implied_semi = true;
                self.last_tok = kind;
            }
            Arg::Tok(x) => {
                let s = x.as_str();
                if may_combine(self.last_tok, s.as_bytes()[0]) {
                    self.wsbuf.clear();
                    self.wsbuf.push(Ws::Blank);
                }
                data = s.to_owned();
                if matches!(
                    x,
                    Token::Break
                        | Token::Continue
                        | Token::Fallthrough
                        | Token::Return
                        | Token::Inc
                        | Token::Dec
                        | Token::Rparen
                        | Token::Rbrack
                        | Token::Rbrace
                ) {
                    implied_semi = true;
                }
                self.last_tok = x;
            }
            Arg::Str(s) => {
                data = s.to_owned();
                is_lit = true;
                implied_semi = true;
                self.last_tok = Token::String;
            }
        }
        let next = self.pos.clone();
        let (wrote_newline, dropped_ff) = self.flush(&next, self.last_tok);
        if !self.implied_semi {
            let mut n = nlimit(next.line.saturating_sub(self.pos.line));
            if wrote_newline && n == MAX_NEWLINES {
                n = MAX_NEWLINES - 1;
            }
            if n > 0 {
                let ch = if dropped_ff { 0x0c } else { b'\n' };
                self.write_byte(ch, n);
                implied_semi = false;
            }
        }
        if let Some(lp) = self.line_ptr.take() {
            lp.set(self.out.line);
        }
        self.write_string(&next, &data, is_lit);
        self.implied_semi = implied_semi;
    }

    fn tok(&mut self, t: Token) {
        self.print(&Arg::Tok(t));
    }

    fn ws(&mut self, w: Ws) {
        self.print(&Arg::Ws(w));
    }

    fn pmode(&mut self, m: u8) {
        self.print(&Arg::Mode(m));
    }

    fn flush(&mut self, next: &Position, tok: Token) -> (bool, bool) {
        if self.comment_before(next) {
            return self.intersperse_comments(next, tok);
        }
        self.write_whitespace(self.wsbuf.len());
        (false, false)
    }

    fn print_node(&mut self, node: Node<'_>) {
        if let Node::File(f) = node {
            self.comments = Some(f.comments.clone());
        }
        self.use_node_comments = self.comments.is_none();
        self.next_comment();
        self.pmode(0);
        match node {
            Node::Expr(e) => self.expr(e),
            Node::Stmt(s) => {
                if matches!(s, Stmt::Labeled { .. }) {
                    self.indent = 1;
                }
                self.stmt(s, false);
            }
            Node::File(f) => self.file_node(f),
        }
    }

    // nodes.go

    fn linebreak(&mut self, line: usize, min: usize, ws: Ws, new_section: bool) -> usize {
        let mut n = nlimit(line.saturating_sub(self.pos.line)).max(min);
        let mut nbreaks = 0;
        if n > 0 {
            self.ws(ws);
            if new_section {
                self.ws(Ws::Formfeed);
                n -= 1;
                nbreaks = 2;
            }
            nbreaks += n;
            for _ in 0..n {
                self.ws(Ws::Newline);
            }
        }
        nbreaks
    }

    fn set_comment(&mut self, g: Option<&CommentGroup>) {
        let Some(g) = g else {
            return;
        };
        if !self.use_node_comments {
            return;
        }
        if self
            .comments
            .as_ref()
            .is_some_and(|c| self.ci.cindex < c.len())
        {
            let gp = self.pos_for(g.list[0].pos());
            self.flush(&gp, Token::Illegal);
        }
        self.comments = Some(vec![g.clone()]);
        self.ci.cindex = 0;
        if self.ci.comment_offset == INFINITY {
            self.next_comment();
        }
    }

    fn set_cg(&mut self, cg: ast::Cg) {
        let g = self.group(cg);
        self.set_comment(g);
    }

    fn ident_list(&mut self, list: &[Ident], indent: bool) {
        let xlist: Vec<Expr> = list.iter().cloned().map(Expr::Ident).collect();
        let mode = if indent { 0 } else { NO_INDENT };
        self.expr_list(NO_POS, &xlist, 1, mode, NO_POS, false);
    }

    #[allow(clippy::too_many_lines, reason = "a port of go/printer's exprList")]
    fn expr_list(
        &mut self,
        prev0: Pos,
        list: &[Expr],
        depth: usize,
        mode: u8,
        next0: Pos,
        is_incomplete: bool,
    ) {
        const INF: usize = 1_000_000;
        if list.is_empty() {
            if is_incomplete {
                let prev = self.pos_for(prev0);
                let next = self.pos_for(next0);
                if prev.is_valid() && prev.line == next.line {
                    self.print(&Arg::Str(&format!("/* {FILTERED_MSG} */")));
                } else {
                    self.ws(Ws::Newline);
                    self.ws(Ws::Indent);
                    self.print(&Arg::Str(&format!("// {FILTERED_MSG}")));
                    self.ws(Ws::Unindent);
                    self.ws(Ws::Newline);
                }
            }
            return;
        }
        let prev = self.pos_for(prev0);
        let next = self.pos_for(next0);
        let mut line = self.line_for(list[0].pos());
        let end_line = self.line_for(list[list.len() - 1].end());
        if prev.is_valid() && prev.line == line && line == end_line {
            for (i, x) in list.iter().enumerate() {
                if i > 0 {
                    self.set_pos(x.pos());
                    self.tok(Token::Comma);
                    self.ws(Ws::Blank);
                }
                self.expr0(x, depth);
            }
            if is_incomplete {
                self.tok(Token::Comma);
                self.ws(Ws::Blank);
                self.print(&Arg::Str(&format!("/* {FILTERED_MSG} */")));
            }
            return;
        }
        let mut ws = if mode & NO_INDENT == 0 {
            Ws::Indent
        } else {
            Ws::Ignore
        };
        let mut prev_break: isize = -1;
        if prev.is_valid() && prev.line < line && self.linebreak(line, 0, ws, true) > 0 {
            ws = Ws::Ignore;
            prev_break = 0;
        }
        let mut size = 0;
        let mut log2sum = 0.0;
        let mut count = 0usize;
        let mut prev_line = prev.line;
        for (i, x) in list.iter().enumerate() {
            line = self.line_for(x.pos());
            let mut use_ff = true;
            let prev_size = size;
            size = self.node_size(Node::Expr(x), INF);
            let pair = match x {
                Expr::KeyValue { key, colon, value } => Some((key, *colon, value)),
                _ => None,
            };
            if size <= INF && prev.is_valid() && next.is_valid() {
                if let Some((key, _, _)) = pair {
                    size = self.node_size(Node::Expr(key), INF);
                }
            } else {
                size = 0;
            }
            if prev_size > 0 && size > 0 {
                const SMALL_SIZE: usize = 40;
                if count == 0 || (prev_size <= SMALL_SIZE && size <= SMALL_SIZE) {
                    use_ff = false;
                } else {
                    const R: f64 = 2.5;
                    #[allow(clippy::cast_precision_loss, reason = "Go's float64 of small sizes")]
                    let geomean = exp2ish(log2sum / count as f64);
                    #[allow(clippy::cast_precision_loss, reason = "Go's float64 of small sizes")]
                    let ratio = size as f64 / geomean;
                    use_ff = R * ratio <= 1.0 || R <= ratio;
                }
            }
            let needs_linebreak = 0 < prev_line && prev_line < line;
            if i > 0 {
                if !needs_linebreak {
                    self.set_pos(x.pos());
                }
                self.tok(Token::Comma);
                let mut needs_blank = true;
                if needs_linebreak {
                    let ii = isize::try_from(i).unwrap_or(isize::MAX);
                    let nbreaks = self.linebreak(line, 0, ws, use_ff || prev_break + 1 < ii);
                    if nbreaks > 0 {
                        ws = Ws::Ignore;
                        prev_break = ii;
                        needs_blank = false;
                    }
                    if nbreaks > 1 {
                        log2sum = 0.0;
                        count = 0;
                    }
                }
                if needs_blank {
                    self.ws(Ws::Blank);
                }
            }
            if list.len() > 1
                && let Some((key, colon, value)) = pair
                && size > 0
                && needs_linebreak
            {
                self.expr(key);
                self.set_pos(colon);
                self.tok(Token::Colon);
                self.ws(Ws::Vtab);
                self.expr(value);
            } else {
                self.expr0(x, depth);
            }
            if size > 0 {
                #[allow(clippy::cast_precision_loss, reason = "Go's float64 of small sizes")]
                {
                    log2sum += log2ish(size as f64);
                }
                count += 1;
            }
            prev_line = line;
        }
        if mode & COMMA_TERM != 0 && next.is_valid() && self.pos.line < next.line {
            self.tok(Token::Comma);
            if is_incomplete {
                self.ws(Ws::Newline);
                self.print(&Arg::Str(&format!("// {FILTERED_MSG}")));
            }
            if ws == Ws::Ignore && mode & NO_INDENT == 0 {
                self.ws(Ws::Unindent);
            }
            self.ws(Ws::Formfeed);
            return;
        }
        if is_incomplete {
            self.tok(Token::Comma);
            self.ws(Ws::Newline);
            self.print(&Arg::Str(&format!("// {FILTERED_MSG}")));
            self.ws(Ws::Newline);
        }
        if ws == Ws::Ignore && mode & NO_INDENT == 0 {
            self.ws(Ws::Unindent);
        }
    }

    fn parameters(&mut self, fields: &FieldList, mode: ParamMode) {
        let (open_tok, close_tok) = if mode == ParamMode::Func {
            (Token::Lparen, Token::Rparen)
        } else {
            (Token::Lbrack, Token::Rbrack)
        };
        self.set_pos(fields.opening);
        self.tok(open_tok);
        if !fields.list.is_empty() {
            let mut prev_line = self.line_for(fields.opening);
            let mut ws = Ws::Indent;
            for (i, par) in fields.list.iter().enumerate() {
                let par_line_beg = self.line_for(par.pos());
                let par_line_end = self.line_for(par.end());
                let needs_linebreak = 0 < prev_line && prev_line < par_line_beg;
                if i > 0 {
                    if !needs_linebreak {
                        self.set_pos(par.pos());
                    }
                    self.tok(Token::Comma);
                }
                if needs_linebreak && self.linebreak(par_line_beg, 0, ws, true) > 0 {
                    ws = Ws::Ignore;
                } else if i > 0 {
                    self.ws(Ws::Blank);
                }
                if !par.names.is_empty() {
                    self.ident_list(&par.names, ws == Ws::Indent);
                    self.ws(Ws::Blank);
                }
                if let Some(t) = &par.typ {
                    self.expr(strip_parens_always(t));
                }
                prev_line = par_line_end;
            }
            let closing = self.line_for(fields.closing);
            if 0 < prev_line && prev_line < closing {
                self.tok(Token::Comma);
                self.linebreak(closing, 0, Ws::Ignore, true);
            } else if mode == ParamMode::TypeT
                && fields.num_fields() == 1
                && fields.list[0]
                    .typ
                    .as_ref()
                    .is_some_and(|t| combines_with_name(strip_parens_always(t)))
            {
                self.tok(Token::Comma);
            }
            if ws == Ws::Ignore {
                self.ws(Ws::Unindent);
            }
        }
        self.set_pos(fields.closing);
        self.tok(close_tok);
    }

    fn signature(&mut self, sig: &FuncType) {
        if let Some(tp) = &sig.type_params {
            self.parameters(tp, ParamMode::FuncT);
        }
        self.parameters(&sig.params, ParamMode::Func);
        let Some(res) = &sig.results else {
            return;
        };
        let n = res.num_fields();
        if n > 0 {
            self.ws(Ws::Blank);
            if n == 1 && res.list[0].names.is_empty() {
                if let Some(t) = &res.list[0].typ {
                    self.expr(strip_parens_always(t));
                }
                return;
            }
            self.parameters(res, ParamMode::Func);
        }
    }

    fn is_one_line_field_list(&mut self, list: &[Field]) -> bool {
        const MAX_SIZE: usize = 30;
        if list.len() != 1 {
            return false;
        }
        let f = &list[0];
        if f.tag.is_some() || f.comment.is_some() {
            return false;
        }
        let mut names_size = ident_list_size(&f.names, MAX_SIZE);
        if names_size > 0 {
            names_size = 1;
        }
        let type_size = f
            .typ
            .as_ref()
            .map_or(0, |t| self.node_size(Node::Expr(t), MAX_SIZE));
        names_size + type_size <= MAX_SIZE
    }

    fn set_line_comment(&mut self, text: &str) {
        let g = CommentGroup {
            list: vec![Comment {
                slash: NO_POS,
                text: text.to_owned(),
            }],
        };
        self.set_comment(Some(&g));
    }

    #[allow(clippy::too_many_lines, reason = "a port of go/printer's fieldList")]
    fn field_list(&mut self, fields: &FieldList, is_struct: bool, is_incomplete: bool) {
        let lbrace = fields.opening;
        let list = &fields.list;
        let rbrace = fields.closing;
        let rp = self.pos_for(rbrace);
        let has_comments = is_incomplete || self.comment_before(&rp);
        let src_is_one_line =
            lbrace != NO_POS && rbrace != NO_POS && self.line_for(lbrace) == self.line_for(rbrace);
        if !has_comments && src_is_one_line {
            if list.is_empty() {
                self.set_pos(lbrace);
                self.tok(Token::Lbrace);
                self.set_pos(rbrace);
                self.tok(Token::Rbrace);
                return;
            } else if self.is_one_line_field_list(list) {
                self.set_pos(lbrace);
                self.tok(Token::Lbrace);
                self.ws(Ws::Blank);
                let f = &list[0];
                if is_struct {
                    for (i, x) in f.names.iter().enumerate() {
                        if i > 0 {
                            self.tok(Token::Comma);
                            self.ws(Ws::Blank);
                        }
                        self.ident(x);
                    }
                    if !f.names.is_empty() {
                        self.ws(Ws::Blank);
                    }
                    if let Some(t) = &f.typ {
                        self.expr(t);
                    }
                } else if let Some(name) = f.names.first() {
                    self.ident(name);
                    if let Some(Expr::FuncType(ft)) = &f.typ {
                        self.signature(ft);
                    }
                } else if let Some(t) = &f.typ {
                    self.expr(t);
                }
                self.ws(Ws::Blank);
                self.set_pos(rbrace);
                self.tok(Token::Rbrace);
                return;
            }
        }
        self.ws(Ws::Blank);
        self.set_pos(lbrace);
        self.tok(Token::Lbrace);
        self.ws(Ws::Indent);
        if has_comments || !list.is_empty() {
            self.ws(Ws::Formfeed);
        }
        if is_struct {
            let sep = if list.len() == 1 { Ws::Blank } else { Ws::Vtab };
            let line = Rc::new(Cell::new(0));
            for (i, f) in list.iter().enumerate() {
                if i > 0 {
                    let l = self.line_for(f.pos());
                    let ns = self.lines_from(line.get()) > 0;
                    self.linebreak(l, 1, Ws::Ignore, ns);
                }
                let mut extra_tabs;
                self.set_cg(f.doc);
                self.record_line(&line);
                if f.names.is_empty() {
                    if let Some(t) = &f.typ {
                        self.expr(t);
                    }
                    extra_tabs = 2;
                } else {
                    self.ident_list(&f.names, false);
                    self.ws(sep);
                    if let Some(t) = &f.typ {
                        self.expr(t);
                    }
                    extra_tabs = 1;
                }
                if let Some(tag) = &f.tag {
                    if !f.names.is_empty() && sep == Ws::Vtab {
                        self.ws(sep);
                    }
                    self.ws(sep);
                    self.basic_lit(tag);
                    extra_tabs = 0;
                }
                if f.comment.is_some() {
                    while extra_tabs > 0 {
                        self.ws(sep);
                        extra_tabs -= 1;
                    }
                    self.set_cg(f.comment);
                }
            }
            if is_incomplete {
                if !list.is_empty() {
                    self.ws(Ws::Formfeed);
                }
                let rp = self.pos_for(rbrace);
                self.flush(&rp, Token::Rbrace);
                self.set_line_comment(&format!("// {FILTERED_MSG}"));
            }
        } else {
            let line = Rc::new(Cell::new(0));
            for (i, f) in list.iter().enumerate() {
                if i > 0 {
                    let l = self.line_for(f.pos());
                    let ns = self.lines_from(line.get()) > 0;
                    self.linebreak(l, 1, Ws::Ignore, ns);
                }
                self.set_cg(f.doc);
                self.record_line(&line);
                if let Some(name) = f.names.first() {
                    self.ident(name);
                    if let Some(Expr::FuncType(ft)) = &f.typ {
                        self.signature(ft);
                    }
                } else if let Some(t) = &f.typ {
                    self.expr(t);
                }
                self.set_cg(f.comment);
            }
            if is_incomplete {
                if !list.is_empty() {
                    self.ws(Ws::Formfeed);
                }
                let rp = self.pos_for(rbrace);
                self.flush(&rp, Token::Rbrace);
                self.set_line_comment("// contains filtered or unexported methods");
            }
        }
        self.ws(Ws::Unindent);
        self.ws(Ws::Formfeed);
        self.set_pos(rbrace);
        self.tok(Token::Rbrace);
    }

    fn binary_expr(&mut self, x: &Expr, prec1: u8, cutoff: u8, depth: usize) {
        let Expr::Binary {
            x: bx,
            op_pos,
            op,
            y,
        } = x
        else {
            return;
        };
        let prec = op.precedence();
        if prec < prec1 {
            self.tok(Token::Lparen);
            self.expr0(x, reduce_depth(depth));
            self.tok(Token::Rparen);
            return;
        }
        let mut print_blank = prec < cutoff;
        let mut ws = Ws::Indent;
        self.expr1(bx, prec, depth + diff_prec(bx, prec));
        if print_blank {
            self.ws(Ws::Blank);
        }
        let xline = self.pos.line;
        let yline = self.line_for(y.pos());
        self.set_pos(*op_pos);
        self.tok(*op);
        if xline != yline && xline > 0 && yline > 0 && self.linebreak(yline, 1, ws, true) > 0 {
            ws = Ws::Ignore;
            print_blank = false;
        }
        if print_blank {
            self.ws(Ws::Blank);
        }
        self.expr1(y, prec + 1, depth + 1);
        if ws == Ws::Ignore {
            self.ws(Ws::Unindent);
        }
    }

    fn ident(&mut self, x: &Ident) {
        self.set_pos(x.pos());
        self.print(&Arg::Ident(&x.name));
    }

    fn basic_lit(&mut self, x: &BasicLit) {
        self.set_pos(x.value_pos);
        if self.cfg.mode & NORMALIZE_NUMBERS != 0
            && let Some(v) = normalized_number(x)
        {
            self.print(&Arg::Lit(&v, x.kind));
            return;
        }
        self.print(&Arg::Lit(&x.value, x.kind));
    }

    #[allow(clippy::too_many_lines, reason = "a port of go/printer's expr1")]
    fn expr1(&mut self, expr: &Expr, prec1: u8, depth: usize) {
        grow(|| self.expr1_0(expr, prec1, depth));
    }

    #[allow(clippy::too_many_lines, reason = "a port of go/printer's expr1")]
    fn expr1_0(&mut self, expr: &Expr, prec1: u8, depth: usize) {
        self.set_pos(expr.pos());
        match expr {
            Expr::Bad { .. } => self.print(&Arg::Str("BadExpr")),
            Expr::Ident(x) => self.print(&Arg::Ident(&x.name)),
            Expr::Binary { op, x, y, .. } => {
                let depth = depth.max(1);
                let c = cutoff(*op, x, y, depth);
                self.binary_expr(expr, prec1, c, depth);
            }
            Expr::KeyValue { key, colon, value } => {
                self.expr(key);
                self.set_pos(*colon);
                self.tok(Token::Colon);
                self.ws(Ws::Blank);
                self.expr(value);
            }
            Expr::Star { x, .. } => {
                if token::UNARY_PREC < prec1 {
                    self.tok(Token::Lparen);
                    self.tok(Token::Mul);
                    self.expr(x);
                    self.tok(Token::Rparen);
                } else {
                    self.tok(Token::Mul);
                    self.expr(x);
                }
            }
            Expr::Unary { op, x, .. } => {
                if token::UNARY_PREC < prec1 {
                    self.tok(Token::Lparen);
                    self.expr(expr);
                    self.tok(Token::Rparen);
                } else {
                    self.tok(*op);
                    if *op == Token::Range {
                        self.ws(Ws::Blank);
                    }
                    self.expr1(x, token::UNARY_PREC, depth);
                }
            }
            Expr::BasicLit(x) => self.basic_lit(x),
            Expr::FuncLit { typ, body } => {
                self.set_pos(typ.pos());
                self.tok(Token::Func);
                let start_col = self.out.column.saturating_sub(4);
                self.signature(typ);
                let d = self.distance_from(typ.pos(), start_col);
                self.func_body(d, Ws::Blank, Some(body));
            }
            Expr::Paren { x, rparen, .. } => {
                if matches!(**x, Expr::Paren { .. }) {
                    self.expr0(x, depth);
                } else {
                    self.tok(Token::Lparen);
                    self.expr0(x, reduce_depth(depth));
                    self.set_pos(*rparen);
                    self.tok(Token::Rparen);
                }
            }
            Expr::Selector { x, sel } => {
                self.selector_expr(x, sel, depth, false);
            }
            Expr::TypeAssert {
                x,
                lparen,
                typ,
                rparen,
            } => {
                self.expr1(x, HIGHEST_PREC, depth);
                self.tok(Token::Period);
                self.set_pos(*lparen);
                self.tok(Token::Lparen);
                match typ {
                    Some(t) => self.expr(t),
                    None => self.tok(Token::Type),
                }
                self.set_pos(*rparen);
                self.tok(Token::Rparen);
            }
            Expr::Index {
                x,
                lbrack,
                index,
                rbrack,
            } => {
                self.expr1(x, HIGHEST_PREC, 1);
                self.set_pos(*lbrack);
                self.tok(Token::Lbrack);
                self.expr0(index, depth + 1);
                self.set_pos(*rbrack);
                self.tok(Token::Rbrack);
            }
            Expr::IndexList {
                x,
                lbrack,
                indices,
                rbrack,
            } => {
                self.expr1(x, HIGHEST_PREC, 1);
                self.set_pos(*lbrack);
                self.tok(Token::Lbrack);
                self.expr_list(*lbrack, indices, depth + 1, COMMA_TERM, *rbrack, false);
                self.set_pos(*rbrack);
                self.tok(Token::Rbrack);
            }
            Expr::Slice {
                x,
                lbrack,
                low,
                high,
                max,
                rbrack,
                ..
            } => {
                self.expr1(x, HIGHEST_PREC, 1);
                self.set_pos(*lbrack);
                self.tok(Token::Lbrack);
                let mut indices: Vec<Option<&Expr>> = vec![low.as_deref(), high.as_deref()];
                if let Some(m) = max {
                    indices.push(Some(m));
                }
                let mut needs_blanks = false;
                if depth <= 1 {
                    let index_count = indices.iter().flatten().count();
                    let has_binaries = indices
                        .iter()
                        .flatten()
                        .any(|x| matches!(x, Expr::Binary { .. }));
                    if index_count > 1 && has_binaries {
                        needs_blanks = true;
                    }
                }
                for (i, x) in indices.iter().enumerate() {
                    if i > 0 {
                        if indices[i - 1].is_some() && needs_blanks {
                            self.ws(Ws::Blank);
                        }
                        self.tok(Token::Colon);
                        if x.is_some() && needs_blanks {
                            self.ws(Ws::Blank);
                        }
                    }
                    if let Some(x) = x {
                        self.expr0(x, depth + 1);
                    }
                }
                self.set_pos(*rbrack);
                self.tok(Token::Rbrack);
            }
            Expr::Call {
                fun,
                lparen,
                args,
                ellipsis,
                rparen,
            } => {
                let mut depth = depth;
                if args.len() > 1 {
                    depth += 1;
                }
                let paren = match &**fun {
                    Expr::FuncType(_) => true,
                    Expr::ChanType { dir, .. } => *dir == ast::RECV,
                    _ => false,
                };
                if paren {
                    self.tok(Token::Lparen);
                }
                let was_indented = self.possible_selector_expr(fun, HIGHEST_PREC, depth);
                if paren {
                    self.tok(Token::Rparen);
                }
                self.set_pos(*lparen);
                self.tok(Token::Lparen);
                if *ellipsis == NO_POS {
                    self.expr_list(*lparen, args, depth, COMMA_TERM, *rparen, false);
                } else {
                    self.expr_list(*lparen, args, depth, 0, *ellipsis, false);
                    self.set_pos(*ellipsis);
                    self.tok(Token::Ellipsis);
                    if *rparen != NO_POS && self.line_for(*ellipsis) < self.line_for(*rparen) {
                        self.tok(Token::Comma);
                        self.ws(Ws::Formfeed);
                    }
                }
                self.set_pos(*rparen);
                self.tok(Token::Rparen);
                if was_indented {
                    self.ws(Ws::Unindent);
                }
            }
            Expr::CompositeLit {
                typ,
                lbrace,
                elts,
                rbrace,
                incomplete,
            } => {
                if let Some(t) = typ {
                    self.expr1(t, HIGHEST_PREC, depth);
                }
                self.level += 1;
                self.set_pos(*lbrace);
                self.tok(Token::Lbrace);
                self.expr_list(*lbrace, elts, 1, COMMA_TERM, *rbrace, *incomplete);
                let mut mode = NO_EXTRA_LINEBREAK;
                if !elts.is_empty() {
                    mode |= NO_EXTRA_BLANK;
                }
                self.ws(Ws::Indent);
                self.ws(Ws::Unindent);
                self.pmode(mode);
                self.set_pos(*rbrace);
                self.tok(Token::Rbrace);
                self.pmode(mode);
                self.level -= 1;
            }
            Expr::Ellipsis { elt, .. } => {
                self.tok(Token::Ellipsis);
                if let Some(e) = elt {
                    self.expr(e);
                }
            }
            Expr::ArrayType { len, elt, .. } => {
                self.tok(Token::Lbrack);
                if let Some(l) = len {
                    self.expr(l);
                }
                self.tok(Token::Rbrack);
                self.expr(elt);
            }
            Expr::StructType {
                fields, incomplete, ..
            } => {
                self.tok(Token::Struct);
                self.field_list(fields, true, *incomplete);
            }
            Expr::FuncType(f) => {
                self.tok(Token::Func);
                self.signature(f);
            }
            Expr::InterfaceType {
                methods,
                incomplete,
                ..
            } => {
                self.tok(Token::Interface);
                self.field_list(methods, false, *incomplete);
            }
            Expr::MapType { key, value, .. } => {
                self.tok(Token::Map);
                self.tok(Token::Lbrack);
                self.expr(key);
                self.tok(Token::Rbrack);
                self.expr(value);
            }
            Expr::ChanType {
                arrow, dir, value, ..
            } => {
                match *dir {
                    ast::RECV => {
                        self.tok(Token::Arrow);
                        self.tok(Token::Chan);
                    }
                    ast::SEND => {
                        self.tok(Token::Chan);
                        self.set_pos(*arrow);
                        self.tok(Token::Arrow);
                    }
                    _ => self.tok(Token::Chan),
                }
                self.ws(Ws::Blank);
                self.expr(value);
            }
        }
    }

    fn possible_selector_expr(&mut self, expr: &Expr, prec1: u8, depth: usize) -> bool {
        if let Expr::Selector { x, sel } = expr {
            return self.selector_expr(x, sel, depth, true);
        }
        self.expr1(expr, prec1, depth);
        false
    }

    fn selector_expr(&mut self, x: &Expr, sel: &Ident, depth: usize, is_method: bool) -> bool {
        self.expr1(x, HIGHEST_PREC, depth);
        self.tok(Token::Period);
        let line = self.line_for(sel.pos());
        if self.pos.is_valid() && self.pos.line < line {
            self.ws(Ws::Indent);
            self.ws(Ws::Newline);
            self.set_pos(sel.pos());
            self.print(&Arg::Ident(&sel.name));
            if !is_method {
                self.ws(Ws::Unindent);
            }
            return true;
        }
        self.set_pos(sel.pos());
        self.print(&Arg::Ident(&sel.name));
        false
    }

    fn expr0(&mut self, x: &Expr, depth: usize) {
        self.expr1(x, token::LOWEST_PREC, depth);
    }

    fn expr(&mut self, x: &Expr) {
        self.expr1(x, token::LOWEST_PREC, 1);
    }

    fn stmt_list(&mut self, list: &[Stmt], nindent: usize, next_is_rbrace: bool) {
        if nindent > 0 {
            self.ws(Ws::Indent);
        }
        let line = Rc::new(Cell::new(0));
        let mut i = 0;
        for s in list {
            if !matches!(s, Stmt::Empty { .. }) {
                if !self.output.is_empty() {
                    let l = self.line_for(s.pos());
                    let ns = i == 0 || nindent == 0 || self.lines_from(line.get()) > 0;
                    self.linebreak(l, 1, Ws::Ignore, ns);
                }
                self.record_line(&line);
                self.stmt(s, next_is_rbrace && i == list.len() - 1);
                let mut t = s;
                while let Stmt::Labeled { stmt, .. } = t {
                    line.set(line.get() + 1);
                    t = stmt;
                }
                i += 1;
            }
        }
        if nindent > 0 {
            self.ws(Ws::Unindent);
        }
    }

    fn block(&mut self, b: &BlockStmt, nindent: usize) {
        self.set_pos(b.lbrace);
        self.tok(Token::Lbrace);
        self.stmt_list(&b.list, nindent, true);
        let l = self.line_for(b.rbrace);
        self.linebreak(l, 1, Ws::Ignore, true);
        self.set_pos(b.rbrace);
        self.tok(Token::Rbrace);
    }

    fn control_clause(
        &mut self,
        is_for_stmt: bool,
        init: Option<&Stmt>,
        expr: Option<&Expr>,
        post: Option<&Stmt>,
    ) {
        self.ws(Ws::Blank);
        let mut needs_blank = false;
        if init.is_none() && post.is_none() {
            if let Some(e) = expr {
                self.expr(strip_parens(e));
                needs_blank = true;
            }
        } else {
            if let Some(i) = init {
                self.stmt(i, false);
            }
            self.tok(Token::Semicolon);
            self.ws(Ws::Blank);
            if let Some(e) = expr {
                self.expr(strip_parens(e));
                needs_blank = true;
            }
            if is_for_stmt {
                self.tok(Token::Semicolon);
                self.ws(Ws::Blank);
                needs_blank = false;
                if let Some(p) = post {
                    self.stmt(p, false);
                    needs_blank = true;
                }
            }
        }
        if needs_blank {
            self.ws(Ws::Blank);
        }
    }

    fn indent_list(&mut self, list: &[Expr]) -> bool {
        if list.len() >= 2 {
            let b = self.line_for(list[0].pos());
            let e = self.line_for(list[list.len() - 1].end());
            if 0 < b && b < e {
                let mut n = 0;
                let mut line = b;
                for x in list {
                    let xb = self.line_for(x.pos());
                    let xe = self.line_for(x.end());
                    if line < xb {
                        return true;
                    }
                    if xb < xe && !is_composite_lit_like(x) {
                        n += 1;
                    }
                    line = xe;
                }
                return n > 1;
            }
        }
        false
    }

    fn stmt(&mut self, stmt: &Stmt, next_is_rbrace: bool) {
        grow(|| self.stmt0(stmt, next_is_rbrace));
    }

    #[allow(clippy::too_many_lines, reason = "a port of go/printer's stmt")]
    fn stmt0(&mut self, stmt: &Stmt, next_is_rbrace: bool) {
        self.set_pos(stmt.pos());
        match stmt {
            Stmt::Bad { .. } => self.print(&Arg::Str("BadStmt")),
            Stmt::Decl(d) => self.decl(d),
            Stmt::Empty { .. } => {}
            Stmt::Labeled { label, colon, stmt } => {
                self.ws(Ws::Unindent);
                self.ident(label);
                self.set_pos(*colon);
                self.tok(Token::Colon);
                self.ws(Ws::Indent);
                if let Stmt::Empty { semicolon, .. } = **stmt {
                    if !next_is_rbrace {
                        self.ws(Ws::Newline);
                        self.set_pos(semicolon);
                        self.tok(Token::Semicolon);
                        return;
                    }
                } else {
                    let l = self.line_for(stmt.pos());
                    self.linebreak(l, 1, Ws::Ignore, true);
                }
                self.stmt(stmt, next_is_rbrace);
            }
            Stmt::Expr(x) => self.expr0(x, 1),
            Stmt::Send { chan, arrow, value } => {
                self.expr0(chan, 1);
                self.ws(Ws::Blank);
                self.set_pos(*arrow);
                self.tok(Token::Arrow);
                self.ws(Ws::Blank);
                self.expr0(value, 1);
            }
            Stmt::IncDec { x, tok_pos, tok } => {
                self.expr0(x, 2);
                self.set_pos(*tok_pos);
                self.tok(*tok);
            }
            Stmt::Assign {
                lhs,
                tok_pos,
                tok,
                rhs,
            } => {
                let mut depth = 1;
                if lhs.len() > 1 && rhs.len() > 1 {
                    depth += 1;
                }
                self.expr_list(stmt.pos(), lhs, depth, 0, *tok_pos, false);
                self.ws(Ws::Blank);
                self.set_pos(*tok_pos);
                self.tok(*tok);
                self.ws(Ws::Blank);
                self.expr_list(*tok_pos, rhs, depth, 0, NO_POS, false);
            }
            Stmt::Go { call, .. } => {
                self.tok(Token::Go);
                self.ws(Ws::Blank);
                self.expr(call);
            }
            Stmt::Defer { call, .. } => {
                self.tok(Token::Defer);
                self.ws(Ws::Blank);
                self.expr(call);
            }
            Stmt::Return { results, .. } => {
                self.tok(Token::Return);
                if !results.is_empty() {
                    self.ws(Ws::Blank);
                    if self.indent_list(results) {
                        self.ws(Ws::Indent);
                        self.expr_list(NO_POS, results, 1, NO_INDENT, NO_POS, false);
                        self.ws(Ws::Unindent);
                    } else {
                        self.expr_list(NO_POS, results, 1, 0, NO_POS, false);
                    }
                }
            }
            Stmt::Branch { tok, label, .. } => {
                self.tok(*tok);
                if let Some(l) = label {
                    self.ws(Ws::Blank);
                    self.ident(l);
                }
            }
            Stmt::Block(b) => self.block(b, 1),
            Stmt::If {
                init,
                cond,
                body,
                els,
                ..
            } => {
                self.tok(Token::If);
                self.control_clause(false, init.as_deref(), Some(cond), None);
                self.block(body, 1);
                if let Some(e) = els {
                    self.ws(Ws::Blank);
                    self.tok(Token::Else);
                    self.ws(Ws::Blank);
                    match **e {
                        Stmt::Block(_) | Stmt::If { .. } => self.stmt(e, next_is_rbrace),
                        _ => {
                            self.tok(Token::Lbrace);
                            self.ws(Ws::Indent);
                            self.ws(Ws::Formfeed);
                            self.stmt(e, true);
                            self.ws(Ws::Unindent);
                            self.ws(Ws::Formfeed);
                            self.tok(Token::Rbrace);
                        }
                    }
                }
            }
            Stmt::CaseClause {
                list, colon, body, ..
            } => {
                if list.is_empty() {
                    self.tok(Token::Default);
                } else {
                    self.tok(Token::Case);
                    self.ws(Ws::Blank);
                    self.expr_list(stmt.pos(), list, 1, 0, *colon, false);
                }
                self.set_pos(*colon);
                self.tok(Token::Colon);
                self.stmt_list(body, 1, next_is_rbrace);
            }
            Stmt::Switch {
                init, tag, body, ..
            } => {
                self.tok(Token::Switch);
                self.control_clause(false, init.as_deref(), tag.as_deref(), None);
                self.block(body, 0);
            }
            Stmt::TypeSwitch {
                init, assign, body, ..
            } => {
                self.tok(Token::Switch);
                if let Some(i) = init {
                    self.ws(Ws::Blank);
                    self.stmt(i, false);
                    self.tok(Token::Semicolon);
                }
                self.ws(Ws::Blank);
                self.stmt(assign, false);
                self.ws(Ws::Blank);
                self.block(body, 0);
            }
            Stmt::CommClause {
                comm, colon, body, ..
            } => {
                match comm {
                    Some(c) => {
                        self.tok(Token::Case);
                        self.ws(Ws::Blank);
                        self.stmt(c, false);
                    }
                    None => self.tok(Token::Default),
                }
                self.set_pos(*colon);
                self.tok(Token::Colon);
                self.stmt_list(body, 1, next_is_rbrace);
            }
            Stmt::Select { body, .. } => {
                self.tok(Token::Select);
                self.ws(Ws::Blank);
                let rp = self.pos_for(body.rbrace);
                if body.list.is_empty() && !self.comment_before(&rp) {
                    self.set_pos(body.lbrace);
                    self.tok(Token::Lbrace);
                    self.set_pos(body.rbrace);
                    self.tok(Token::Rbrace);
                } else {
                    self.block(body, 0);
                }
            }
            Stmt::For {
                init,
                cond,
                post,
                body,
                ..
            } => {
                self.tok(Token::For);
                self.control_clause(true, init.as_deref(), cond.as_deref(), post.as_deref());
                self.block(body, 1);
            }
            Stmt::Range {
                key,
                value,
                tok_pos,
                tok,
                x,
                body,
                ..
            } => {
                self.tok(Token::For);
                self.ws(Ws::Blank);
                if let Some(k) = key {
                    self.expr(k);
                    if let Some(v) = value {
                        self.set_pos(v.pos());
                        self.tok(Token::Comma);
                        self.ws(Ws::Blank);
                        self.expr(v);
                    }
                    self.ws(Ws::Blank);
                    self.set_pos(*tok_pos);
                    self.tok(*tok);
                    self.ws(Ws::Blank);
                }
                self.tok(Token::Range);
                self.ws(Ws::Blank);
                self.expr(strip_parens(x));
                self.ws(Ws::Blank);
                self.block(body, 1);
            }
        }
    }

    fn value_spec(&mut self, s: &Spec, keep_type: bool) {
        let Spec::Value {
            doc,
            names,
            typ,
            values,
            comment,
        } = s
        else {
            return;
        };
        self.set_cg(*doc);
        self.ident_list(names, false);
        let mut extra_tabs = 3;
        if typ.is_some() || keep_type {
            self.ws(Ws::Vtab);
            extra_tabs -= 1;
        }
        if let Some(t) = typ {
            self.expr(t);
        }
        if !values.is_empty() {
            self.ws(Ws::Vtab);
            self.tok(Token::Assign);
            self.ws(Ws::Blank);
            self.expr_list(NO_POS, values, 1, 0, NO_POS, false);
            extra_tabs -= 1;
        }
        if comment.is_some() {
            for _ in 0..extra_tabs {
                self.ws(Ws::Vtab);
            }
            self.set_cg(*comment);
        }
    }

    fn spec(&mut self, spec: &Spec, n: usize, do_indent: bool) {
        match spec {
            Spec::Import {
                doc,
                name,
                path,
                comment,
                end_pos,
            } => {
                self.set_cg(*doc);
                if let Some(n) = name {
                    self.ident(n);
                    self.ws(Ws::Blank);
                }
                self.set_pos(path.value_pos);
                match sanitize_import_path(path) {
                    Some(v) => self.print(&Arg::Lit(&v, Token::String)),
                    None => self.basic_lit(path),
                }
                self.set_cg(*comment);
                self.set_pos(*end_pos);
            }
            Spec::Value {
                doc,
                names,
                typ,
                values,
                comment,
            } => {
                self.set_cg(*doc);
                self.ident_list(names, do_indent);
                if let Some(t) = typ {
                    self.ws(Ws::Blank);
                    self.expr(t);
                }
                if !values.is_empty() {
                    self.ws(Ws::Blank);
                    self.tok(Token::Assign);
                    self.ws(Ws::Blank);
                    self.expr_list(NO_POS, values, 1, 0, NO_POS, false);
                }
                self.set_cg(*comment);
            }
            Spec::Type {
                doc,
                name,
                type_params,
                assign,
                typ,
                comment,
            } => {
                self.set_cg(*doc);
                self.ident(name);
                if let Some(tp) = type_params {
                    self.parameters(tp, ParamMode::TypeT);
                }
                if n == 1 {
                    self.ws(Ws::Blank);
                } else {
                    self.ws(Ws::Vtab);
                }
                if *assign != NO_POS {
                    self.tok(Token::Assign);
                    self.ws(Ws::Blank);
                }
                self.expr(typ);
                self.set_cg(*comment);
            }
        }
    }

    fn gen_decl(&mut self, d: &Decl) {
        let Decl::Gen {
            doc,
            tok,
            lparen,
            specs,
            rparen,
            ..
        } = d
        else {
            return;
        };
        self.set_cg(*doc);
        self.set_pos(d.pos());
        self.tok(*tok);
        self.ws(Ws::Blank);
        if *lparen != NO_POS || specs.len() != 1 {
            self.set_pos(*lparen);
            self.tok(Token::Lparen);
            let n = specs.len();
            if n > 0 {
                self.ws(Ws::Indent);
                self.ws(Ws::Formfeed);
                let line = Rc::new(Cell::new(0));
                if n > 1 && (*tok == Token::Const || *tok == Token::Var) {
                    let keep_type = keep_type_column(specs);
                    for (i, s) in specs.iter().enumerate() {
                        if i > 0 {
                            let l = self.line_for(s.pos());
                            let ns = self.lines_from(line.get()) > 0;
                            self.linebreak(l, 1, Ws::Ignore, ns);
                        }
                        self.record_line(&line);
                        self.value_spec(s, keep_type[i]);
                    }
                } else {
                    for (i, s) in specs.iter().enumerate() {
                        if i > 0 {
                            let l = self.line_for(s.pos());
                            let ns = self.lines_from(line.get()) > 0;
                            self.linebreak(l, 1, Ws::Ignore, ns);
                        }
                        self.record_line(&line);
                        self.spec(s, n, false);
                    }
                }
                self.ws(Ws::Unindent);
                self.ws(Ws::Formfeed);
            }
            self.set_pos(*rparen);
            self.tok(Token::Rparen);
        } else if let Some(s) = specs.first() {
            self.spec(s, 1, true);
        }
    }

    fn node_size(&mut self, n: Node<'_>, max_size: usize) -> usize {
        let key = n.key();
        if let Some(&size) = self.node_sizes.borrow().get(&key) {
            return size;
        }
        let mut size = max_size + 1;
        self.node_sizes.borrow_mut().insert(key, size);
        let cfg = Config {
            mode: RAW_FORMAT,
            tabwidth: 0,
            indent: 0,
        };
        let out = cfg_fprint(cfg, self.file, self.groups, n, self.node_sizes.clone());
        let has_newline = out.iter().any(|&b| b == b'\n' || b == 0x0c);
        if out.len() <= max_size && !has_newline {
            size = out.len();
            self.node_sizes.borrow_mut().insert(key, size);
        }
        size
    }

    fn num_lines(&mut self, d: &Decl) -> usize {
        let from = d.pos();
        if from != NO_POS {
            let to = d.end();
            if to != NO_POS {
                return self.line_for(to) - self.line_for(from) + 1;
            }
        }
        INFINITY
    }

    fn body_size(&mut self, b: &BlockStmt, max_size: usize) -> usize {
        let pos1 = b.lbrace;
        let pos2 = b.rbrace;
        if pos1 != NO_POS && pos2 != NO_POS && self.line_for(pos1) != self.line_for(pos2) {
            return max_size + 1;
        }
        if b.list.len() > 5 {
            return max_size + 1;
        }
        let p2 = self.pos_for(pos2);
        let mut body_size = self.comment_size_before(&p2);
        for (i, s) in b.list.iter().enumerate() {
            if body_size > max_size {
                break;
            }
            if i > 0 {
                body_size += 2;
            }
            body_size += self.node_size(Node::Stmt(s), max_size);
        }
        body_size
    }

    fn func_body(&mut self, header_size: usize, sep: Ws, b: Option<&BlockStmt>) {
        const MAX_SIZE: usize = 100;
        let Some(b) = b else {
            return;
        };
        let saved_level = self.level;
        self.level = 0;
        if header_size.saturating_add(self.body_size(b, MAX_SIZE)) <= MAX_SIZE {
            self.ws(sep);
            self.set_pos(b.lbrace);
            self.tok(Token::Lbrace);
            if !b.list.is_empty() {
                self.ws(Ws::Blank);
                for (i, s) in b.list.iter().enumerate() {
                    if i > 0 {
                        self.tok(Token::Semicolon);
                        self.ws(Ws::Blank);
                    }
                    self.stmt(s, i == b.list.len() - 1);
                }
                self.ws(Ws::Blank);
            }
            self.pmode(NO_EXTRA_LINEBREAK);
            self.set_pos(b.rbrace);
            self.tok(Token::Rbrace);
            self.pmode(NO_EXTRA_LINEBREAK);
            self.level = saved_level;
            return;
        }
        if sep != Ws::Ignore {
            self.ws(Ws::Blank);
        }
        self.block(b, 1);
        self.level = saved_level;
    }

    fn distance_from(&mut self, start_pos: Pos, start_out_col: usize) -> usize {
        if start_pos != NO_POS
            && self.pos.is_valid()
            && self.pos_for(start_pos).line == self.pos.line
        {
            return self.out.column - start_out_col;
        }
        INFINITY
    }

    fn func_decl(&mut self, d: &Decl) {
        let Decl::Func {
            doc,
            recv,
            name,
            typ,
            body,
        } = d
        else {
            return;
        };
        self.set_cg(*doc);
        self.set_pos(d.pos());
        self.tok(Token::Func);
        self.ws(Ws::Blank);
        let start_col = self.out.column.saturating_sub(5);
        if let Some(r) = recv {
            self.parameters(r, ParamMode::Func);
            self.ws(Ws::Blank);
        }
        self.ident(name);
        self.signature(typ);
        let dist = self.distance_from(d.pos(), start_col);
        self.func_body(dist, Ws::Vtab, body.as_ref());
    }

    fn decl(&mut self, decl: &Decl) {
        match decl {
            Decl::Bad { from, .. } => {
                self.set_pos(*from);
                self.print(&Arg::Str("BadDecl"));
            }
            Decl::Gen { .. } => self.gen_decl(decl),
            Decl::Func { .. } => self.func_decl(decl),
        }
    }

    fn decl_list(&mut self, list: &[Decl]) {
        let mut tok = Token::Illegal;
        for d in list {
            let prev = tok;
            tok = match d {
                Decl::Gen { tok, .. } => *tok,
                Decl::Func { .. } => Token::Func,
                Decl::Bad { .. } => Token::Illegal,
            };
            if !self.output.is_empty() {
                let has_doc = match d {
                    Decl::Gen { doc, .. } | Decl::Func { doc, .. } => doc.is_some(),
                    Decl::Bad { .. } => false,
                };
                let min = if prev != tok || has_doc { 2 } else { 1 };
                let l = self.line_for(d.pos());
                let ns = tok == Token::Func && self.num_lines(d) > 1;
                self.linebreak(l, min, Ws::Ignore, ns);
            }
            self.decl(d);
        }
    }

    fn file_node(&mut self, src: &ast::File) {
        self.set_cg(src.doc);
        self.set_pos(src.package);
        self.tok(Token::Package);
        self.ws(Ws::Blank);
        self.ident(&src.name);
        self.decl_list(&src.decls);
        self.ws(Ws::Newline);
    }

    // gobuild.go

    fn fix_go_build_lines(&mut self) {
        if self.go_build.len() + self.plus_build.len() == 0 {
            return;
        }
        let out = &self.output;
        let mut insert = 0;
        let mut pos = 0;
        loop {
            let mut blank = true;
            while pos < out.len() && (out[pos] == b' ' || out[pos] == b'\t') {
                pos += 1;
            }
            if pos + 3 < out.len()
                && out[pos] == tabwriter::ESCAPE
                && out[pos + 1] == b'/'
                && out[pos + 2] == b'/'
            {
                blank = false;
                while pos < out.len() && !is_nl(out[pos]) {
                    pos += 1;
                }
            }
            if pos >= out.len() || !is_nl(out[pos]) {
                break;
            }
            pos += 1;
            if blank {
                insert = pos;
            }
        }
        if let Some(&g) = self.go_build.first()
            && g < insert
        {
            insert = g;
        } else if let Some(&pb) = self.plus_build.first()
            && pb < insert
        {
            insert = pb;
        }
        let x = match self.go_build.len() {
            0 => {
                let mut x: Option<super::constraint::Expr> = None;
                for &pos in &self.plus_build {
                    if let Ok(y) = super::constraint::parse(&self.comment_text_at(pos)) {
                        x = Some(match x {
                            None => y,
                            Some(x) => super::constraint::Expr::And(Box::new(x), Box::new(y)),
                        });
                    } else {
                        x = None;
                        break;
                    }
                }
                x
            }
            1 => super::constraint::parse(&self.comment_text_at(self.go_build[0])).ok(),
            _ => None,
        };
        let mut block: Vec<u8> = Vec::new();
        match &x {
            None => {
                for &pos in &self.go_build {
                    block.extend_from_slice(self.line_at(pos));
                }
                for &pos in &self.plus_build {
                    block.extend_from_slice(self.line_at(pos));
                }
            }
            Some(x) => {
                block.push(tabwriter::ESCAPE);
                block.extend_from_slice(b"//go:build ");
                block.extend_from_slice(x.to_string().as_bytes());
                block.push(tabwriter::ESCAPE);
                block.push(b'\n');
                if !self.plus_build.is_empty() {
                    let lines = super::constraint::plus_build_lines(x)
                        .unwrap_or_else(|e| vec![format!("// +build error: {e}")]);
                    for line in lines {
                        block.push(tabwriter::ESCAPE);
                        block.extend_from_slice(line.as_bytes());
                        block.push(tabwriter::ESCAPE);
                        block.push(b'\n');
                    }
                }
            }
        }
        block.push(b'\n');
        let mut to_delete: Vec<usize> = self.go_build.clone();
        to_delete.extend_from_slice(&self.plus_build);
        to_delete.sort_unstable();
        let mut after: Vec<u8> = Vec::new();
        let mut start = insert;
        for &end in &to_delete {
            if end < start {
                continue;
            }
            append_lines(&mut after, &self.output[start..end]);
            start = end + self.line_at(end).len();
        }
        append_lines(&mut after, &self.output[start..]);
        let n = after.len();
        if n >= 2 && is_nl(after[n - 1]) && is_nl(after[n - 2]) {
            after.truncate(n - 1);
        }
        self.output.truncate(insert);
        self.output.extend_from_slice(&block);
        self.output.extend_from_slice(&after);
    }

    fn line_at(&self, start: usize) -> &[u8] {
        let mut pos = start;
        while pos < self.output.len() && !is_nl(self.output[pos]) {
            pos += 1;
        }
        if pos < self.output.len() {
            pos += 1;
        }
        &self.output[start..pos]
    }

    fn comment_text_at(&self, start: usize) -> String {
        let mut start = start;
        if start < self.output.len() && self.output[start] == tabwriter::ESCAPE {
            start += 1;
        }
        let mut pos = start;
        while pos < self.output.len()
            && self.output[pos] != tabwriter::ESCAPE
            && !is_nl(self.output[pos])
        {
            pos += 1;
        }
        String::from_utf8_lossy(&self.output[start..pos]).into_owned()
    }
}

fn append_lines(x: &mut Vec<u8>, y: &[u8]) {
    let mut y = y;
    if !y.is_empty()
        && is_nl(y[0])
        && (x.is_empty() || (x.len() >= 2 && is_nl(x[x.len() - 1]) && is_nl(x[x.len() - 2])))
    {
        y = &y[1..];
    }
    x.extend_from_slice(y);
}

/// `token.HighestPrec`.
const HIGHEST_PREC: u8 = 7;

/// Runs `f` on a fresh stack segment when the current one runs low.
fn grow<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, f)
}
