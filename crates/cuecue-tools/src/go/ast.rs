//! Go's `go/ast`: the syntax tree of Go source with the positions `go/printer` uses.
//! Comment groups are kept in the file's list and referred to by index.

use super::token::{NO_POS, Pos, Token};

/// `ast.Comment`.
#[derive(Debug, Clone)]
pub(crate) struct Comment {
    pub slash: Pos,
    pub text: String,
}

impl Comment {
    pub(crate) fn pos(&self) -> Pos {
        self.slash
    }
    pub(crate) fn end(&self) -> Pos {
        self.slash + self.text.len()
    }
}

/// `ast.CommentGroup`.
#[derive(Debug, Clone)]
pub(crate) struct CommentGroup {
    pub list: Vec<Comment>,
}

impl CommentGroup {
    pub(crate) fn pos(&self) -> Pos {
        self.list[0].pos()
    }
    pub(crate) fn end(&self) -> Pos {
        self.list[self.list.len() - 1].end()
    }
}

/// A comment group of the file, by index into `File::comments`.
pub(crate) type Cg = Option<usize>;

/// `ast.Ident`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Ident {
    pub name_pos: Pos,
    pub name: String,
}

impl Ident {
    pub(crate) fn pos(&self) -> Pos {
        self.name_pos
    }
    pub(crate) fn end(&self) -> Pos {
        self.name_pos + self.name.len()
    }
}

/// `ast.BasicLit`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BasicLit {
    pub value_pos: Pos,
    pub value_end: Pos,
    pub kind: Token,
    pub value: String,
}

impl BasicLit {
    pub(crate) fn end(&self) -> Pos {
        if self.value_end == NO_POS {
            return self.value_pos + self.value.len();
        }
        self.value_end
    }
}

/// `ast.Field`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Field {
    pub doc: Cg,
    pub names: Vec<Ident>,
    pub typ: Option<Expr>,
    pub tag: Option<BasicLit>,
    pub comment: Cg,
}

impl Field {
    pub(crate) fn pos(&self) -> Pos {
        if let Some(n) = self.names.first() {
            return n.pos();
        }
        self.typ.as_ref().map_or(NO_POS, Expr::pos)
    }
    pub(crate) fn end(&self) -> Pos {
        if let Some(t) = &self.tag {
            return t.end();
        }
        if let Some(t) = &self.typ {
            return t.end();
        }
        self.names.last().map_or(NO_POS, Ident::end)
    }
}

/// `ast.FieldList`.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct FieldList {
    pub opening: Pos,
    pub list: Vec<Field>,
    pub closing: Pos,
}

impl FieldList {
    pub(crate) fn pos(&self) -> Pos {
        if self.opening != NO_POS {
            return self.opening;
        }
        self.list.first().map_or(NO_POS, Field::pos)
    }
    pub(crate) fn end(&self) -> Pos {
        if self.closing != NO_POS {
            return self.closing + 1;
        }
        self.list.last().map_or(NO_POS, Field::end)
    }
    /// `FieldList.NumFields`.
    pub(crate) fn num_fields(&self) -> usize {
        self.list.iter().map(|f| f.names.len().max(1)).sum()
    }
}

/// `ast.FuncType`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FuncType {
    pub func: Pos,
    pub type_params: Option<FieldList>,
    pub params: FieldList,
    pub results: Option<FieldList>,
}

impl FuncType {
    pub(crate) fn pos(&self) -> Pos {
        if self.func != NO_POS {
            return self.func;
        }
        self.params.pos()
    }
    pub(crate) fn end(&self) -> Pos {
        match &self.results {
            Some(r) => r.end(),
            None => self.params.end(),
        }
    }
}

/// `ast.ChanDir`: `SEND` is 1, `RECV` is 2.
pub(crate) const SEND: u8 = 1;
/// `ast.RECV`.
pub(crate) const RECV: u8 = 2;

/// `ast.Expr`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Expr {
    Bad {
        from: Pos,
        to: Pos,
    },
    Ident(Ident),
    Ellipsis {
        ellipsis: Pos,
        elt: Option<Box<Expr>>,
    },
    BasicLit(BasicLit),
    FuncLit {
        typ: Box<FuncType>,
        body: Box<BlockStmt>,
    },
    CompositeLit {
        typ: Option<Box<Expr>>,
        lbrace: Pos,
        elts: Vec<Expr>,
        rbrace: Pos,
        incomplete: bool,
    },
    Paren {
        lparen: Pos,
        x: Box<Expr>,
        rparen: Pos,
    },
    Selector {
        x: Box<Expr>,
        sel: Ident,
    },
    Index {
        x: Box<Expr>,
        lbrack: Pos,
        index: Box<Expr>,
        rbrack: Pos,
    },
    IndexList {
        x: Box<Expr>,
        lbrack: Pos,
        indices: Vec<Expr>,
        rbrack: Pos,
    },
    Slice {
        x: Box<Expr>,
        lbrack: Pos,
        low: Option<Box<Expr>>,
        high: Option<Box<Expr>>,
        max: Option<Box<Expr>>,
        slice3: bool,
        rbrack: Pos,
    },
    TypeAssert {
        x: Box<Expr>,
        lparen: Pos,
        typ: Option<Box<Expr>>,
        rparen: Pos,
    },
    Call {
        fun: Box<Expr>,
        lparen: Pos,
        args: Vec<Expr>,
        ellipsis: Pos,
        rparen: Pos,
    },
    Star {
        star: Pos,
        x: Box<Expr>,
    },
    Unary {
        op_pos: Pos,
        op: Token,
        x: Box<Expr>,
    },
    Binary {
        x: Box<Expr>,
        op_pos: Pos,
        op: Token,
        y: Box<Expr>,
    },
    KeyValue {
        key: Box<Expr>,
        colon: Pos,
        value: Box<Expr>,
    },
    ArrayType {
        lbrack: Pos,
        len: Option<Box<Expr>>,
        elt: Box<Expr>,
    },
    StructType {
        struct_pos: Pos,
        fields: FieldList,
        incomplete: bool,
    },
    FuncType(Box<FuncType>),
    InterfaceType {
        interface: Pos,
        methods: FieldList,
        incomplete: bool,
    },
    MapType {
        map: Pos,
        key: Box<Expr>,
        value: Box<Expr>,
    },
    ChanType {
        begin: Pos,
        arrow: Pos,
        dir: u8,
        value: Box<Expr>,
    },
}

impl Expr {
    pub(crate) fn pos(&self) -> Pos {
        match self {
            Expr::Bad { from, .. } => *from,
            Expr::Ident(i) => i.pos(),
            Expr::Ellipsis { ellipsis, .. } => *ellipsis,
            Expr::BasicLit(b) => b.value_pos,
            Expr::FuncLit { typ, .. } => typ.pos(),
            Expr::CompositeLit { typ, lbrace, .. } => typ.as_ref().map_or(*lbrace, |t| t.pos()),
            Expr::Paren { lparen, .. } => *lparen,
            Expr::Selector { x, .. }
            | Expr::Index { x, .. }
            | Expr::IndexList { x, .. }
            | Expr::Slice { x, .. }
            | Expr::TypeAssert { x, .. }
            | Expr::Binary { x, .. } => x.pos(),
            Expr::Call { fun, .. } => fun.pos(),
            Expr::Star { star, .. } => *star,
            Expr::Unary { op_pos, .. } => *op_pos,
            Expr::KeyValue { key, .. } => key.pos(),
            Expr::ArrayType { lbrack, .. } => *lbrack,
            Expr::StructType { struct_pos, .. } => *struct_pos,
            Expr::FuncType(f) => f.pos(),
            Expr::InterfaceType { interface, .. } => *interface,
            Expr::MapType { map, .. } => *map,
            Expr::ChanType { begin, .. } => *begin,
        }
    }

    pub(crate) fn end(&self) -> Pos {
        match self {
            Expr::Bad { to, .. } => *to,
            Expr::Ident(i) => i.end(),
            Expr::Ellipsis { ellipsis, elt } => elt.as_ref().map_or(ellipsis + 3, |e| e.end()),
            Expr::BasicLit(b) => b.end(),
            Expr::FuncLit { body, .. } => body.end(),
            Expr::CompositeLit { rbrace, .. } => rbrace + 1,
            Expr::Selector { sel, .. } => sel.end(),
            Expr::Index { rbrack, .. }
            | Expr::IndexList { rbrack, .. }
            | Expr::Slice { rbrack, .. } => rbrack + 1,
            Expr::Paren { rparen, .. }
            | Expr::TypeAssert { rparen, .. }
            | Expr::Call { rparen, .. } => rparen + 1,
            Expr::Star { x, .. } | Expr::Unary { x, .. } => x.end(),
            Expr::Binary { y, .. } => y.end(),
            Expr::ArrayType { elt, .. } => elt.end(),
            Expr::StructType { fields, .. } => fields.end(),
            Expr::FuncType(f) => f.end(),
            Expr::InterfaceType { methods, .. } => methods.end(),
            Expr::KeyValue { value, .. }
            | Expr::MapType { value, .. }
            | Expr::ChanType { value, .. } => value.end(),
        }
    }

    /// `ast.Unparen`.
    pub(crate) fn unparen(&self) -> &Expr {
        let mut e = self;
        while let Expr::Paren { x, .. } = e {
            e = x;
        }
        e
    }
}

/// `ast.BlockStmt`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BlockStmt {
    pub lbrace: Pos,
    pub list: Vec<Stmt>,
    pub rbrace: Pos,
}

impl BlockStmt {
    pub(crate) fn end(&self) -> Pos {
        if self.rbrace != NO_POS {
            return self.rbrace + 1;
        }
        if let Some(s) = self.list.last() {
            return s.end();
        }
        self.lbrace + 1
    }
}

/// `ast.Stmt`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Stmt {
    Bad {
        from: Pos,
        to: Pos,
    },
    Decl(Box<Decl>),
    Empty {
        semicolon: Pos,
        implicit: bool,
    },
    Labeled {
        label: Ident,
        colon: Pos,
        stmt: Box<Stmt>,
    },
    Expr(Box<Expr>),
    Send {
        chan: Box<Expr>,
        arrow: Pos,
        value: Box<Expr>,
    },
    IncDec {
        x: Box<Expr>,
        tok_pos: Pos,
        tok: Token,
    },
    Assign {
        lhs: Vec<Expr>,
        tok_pos: Pos,
        tok: Token,
        rhs: Vec<Expr>,
    },
    Go {
        go: Pos,
        call: Box<Expr>,
    },
    Defer {
        defer: Pos,
        call: Box<Expr>,
    },
    Return {
        ret: Pos,
        results: Vec<Expr>,
    },
    Branch {
        tok_pos: Pos,
        tok: Token,
        label: Option<Ident>,
    },
    Block(BlockStmt),
    If {
        if_pos: Pos,
        init: Option<Box<Stmt>>,
        cond: Box<Expr>,
        body: BlockStmt,
        els: Option<Box<Stmt>>,
    },
    CaseClause {
        case: Pos,
        list: Vec<Expr>,
        colon: Pos,
        body: Vec<Stmt>,
    },
    Switch {
        switch: Pos,
        init: Option<Box<Stmt>>,
        tag: Option<Box<Expr>>,
        body: BlockStmt,
    },
    TypeSwitch {
        switch: Pos,
        init: Option<Box<Stmt>>,
        assign: Box<Stmt>,
        body: BlockStmt,
    },
    CommClause {
        case: Pos,
        comm: Option<Box<Stmt>>,
        colon: Pos,
        body: Vec<Stmt>,
    },
    Select {
        select: Pos,
        body: BlockStmt,
    },
    For {
        for_pos: Pos,
        init: Option<Box<Stmt>>,
        cond: Option<Box<Expr>>,
        post: Option<Box<Stmt>>,
        body: BlockStmt,
    },
    Range {
        for_pos: Pos,
        key: Option<Box<Expr>>,
        value: Option<Box<Expr>>,
        tok_pos: Pos,
        tok: Token,
        range: Pos,
        x: Box<Expr>,
        body: BlockStmt,
    },
}

impl Stmt {
    pub(crate) fn pos(&self) -> Pos {
        match self {
            Stmt::Bad { from, .. } => *from,
            Stmt::Decl(d) => d.pos(),
            Stmt::Empty { semicolon, .. } => *semicolon,
            Stmt::Labeled { label, .. } => label.pos(),
            Stmt::Expr(x) | Stmt::IncDec { x, .. } => x.pos(),
            Stmt::Send { chan, .. } => chan.pos(),
            Stmt::Assign { lhs, .. } => lhs.first().map_or(NO_POS, Expr::pos),
            Stmt::Go { go, .. } => *go,
            Stmt::Defer { defer, .. } => *defer,
            Stmt::Return { ret, .. } => *ret,
            Stmt::Branch { tok_pos, .. } => *tok_pos,
            Stmt::Block(b) => b.lbrace,
            Stmt::If { if_pos, .. } => *if_pos,
            Stmt::CaseClause { case, .. } | Stmt::CommClause { case, .. } => *case,
            Stmt::Switch { switch, .. } | Stmt::TypeSwitch { switch, .. } => *switch,
            Stmt::Select { select, .. } => *select,
            Stmt::For { for_pos, .. } | Stmt::Range { for_pos, .. } => *for_pos,
        }
    }

    pub(crate) fn end(&self) -> Pos {
        match self {
            Stmt::Bad { to, .. } => *to,
            Stmt::Decl(d) => d.end(),
            Stmt::Empty {
                semicolon,
                implicit,
            } => {
                if *implicit {
                    *semicolon
                } else {
                    semicolon + 1
                }
            }
            Stmt::Labeled { stmt, .. } => stmt.end(),
            Stmt::Expr(x) => x.end(),
            Stmt::Send { value, .. } => value.end(),
            Stmt::IncDec { tok_pos, .. } => tok_pos + 2,
            Stmt::Assign { rhs, .. } => rhs.last().map_or(NO_POS, Expr::end),
            Stmt::Go { call, .. } | Stmt::Defer { call, .. } => call.end(),
            Stmt::Return { ret, results } => results.last().map_or(ret + 6, Expr::end),
            Stmt::Branch {
                tok_pos,
                tok,
                label,
            } => label
                .as_ref()
                .map_or(tok_pos + tok.as_str().len(), Ident::end),
            Stmt::Block(b) => b.end(),
            Stmt::If { body, els, .. } => els.as_ref().map_or_else(|| body.end(), |e| e.end()),
            Stmt::CaseClause { colon, body, .. } | Stmt::CommClause { colon, body, .. } => {
                body.last().map_or(colon + 1, Stmt::end)
            }
            Stmt::Switch { body, .. }
            | Stmt::TypeSwitch { body, .. }
            | Stmt::Select { body, .. }
            | Stmt::For { body, .. }
            | Stmt::Range { body, .. } => body.end(),
        }
    }
}

/// `ast.Spec`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Spec {
    Import {
        doc: Cg,
        name: Option<Ident>,
        path: BasicLit,
        comment: Cg,
        end_pos: Pos,
    },
    Value {
        doc: Cg,
        names: Vec<Ident>,
        typ: Option<Expr>,
        values: Vec<Expr>,
        comment: Cg,
    },
    Type {
        doc: Cg,
        name: Ident,
        type_params: Option<FieldList>,
        assign: Pos,
        typ: Expr,
        comment: Cg,
    },
}

impl Spec {
    pub(crate) fn pos(&self) -> Pos {
        match self {
            Spec::Import { name, path, .. } => name.as_ref().map_or(path.value_pos, Ident::pos),
            Spec::Value { names, .. } => names[0].pos(),
            Spec::Type { name, .. } => name.pos(),
        }
    }

    pub(crate) fn end(&self) -> Pos {
        match self {
            Spec::Import { path, end_pos, .. } => {
                if *end_pos == NO_POS {
                    path.end()
                } else {
                    *end_pos
                }
            }
            Spec::Value {
                names, typ, values, ..
            } => {
                if let Some(v) = values.last() {
                    return v.end();
                }
                if let Some(t) = typ {
                    return t.end();
                }
                names[names.len() - 1].end()
            }
            Spec::Type { typ, .. } => typ.end(),
        }
    }
}

/// `ast.Decl`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Decl {
    Bad {
        from: Pos,
        to: Pos,
    },
    Gen {
        doc: Cg,
        tok_pos: Pos,
        tok: Token,
        lparen: Pos,
        specs: Vec<Spec>,
        rparen: Pos,
    },
    Func {
        doc: Cg,
        recv: Option<FieldList>,
        name: Ident,
        typ: FuncType,
        body: Option<BlockStmt>,
    },
}

impl Decl {
    pub(crate) fn pos(&self) -> Pos {
        match self {
            Decl::Bad { from, .. } => *from,
            Decl::Gen { tok_pos, .. } => *tok_pos,
            Decl::Func { typ, .. } => typ.pos(),
        }
    }

    pub(crate) fn end(&self) -> Pos {
        match self {
            Decl::Bad { to, .. } => *to,
            Decl::Gen { rparen, specs, .. } => {
                if *rparen == NO_POS {
                    specs[0].end()
                } else {
                    rparen + 1
                }
            }
            Decl::Func { typ, body, .. } => body.as_ref().map_or_else(|| typ.end(), BlockStmt::end),
        }
    }
}

/// `ast.File`. `go/parser` does not resolve objects here (format's
/// `SkipObjectResolution`), and `GoVersion` (from `//go:build` lines) is not kept: nothing
/// here reads it.
#[derive(Debug, Clone)]
pub(crate) struct File {
    pub doc: Cg,
    pub package: Pos,
    pub name: Ident,
    pub decls: Vec<Decl>,
    pub end: Pos,
    pub comments: Vec<CommentGroup>,
}

/// `ast.Inspect` restricted to expressions: calls `f` for `x` and, while `f` returns
/// true, for every expression below it, through statements and declarations too.
pub(crate) fn inspect_exprs<'a>(x: &'a Expr, f: &mut dyn FnMut(&'a Expr) -> bool) {
    if !f(x) {
        return;
    }
    let mut e = |x: &'a Expr| inspect_exprs(x, f);
    match x {
        Expr::Bad { .. } | Expr::Ident(_) | Expr::BasicLit(_) => {}
        Expr::Ellipsis { elt, .. } => elt.iter().for_each(|x| e(x)),
        Expr::FuncLit { typ, body } => {
            func_type_exprs(typ, &mut e);
            block_exprs(body, &mut e);
        }
        Expr::CompositeLit { typ, elts, .. } => {
            if let Some(x) = typ {
                e(x);
            }
            elts.iter().for_each(&mut e);
        }
        Expr::Paren { x, .. }
        | Expr::Selector { x, .. }
        | Expr::Star { x, .. }
        | Expr::Unary { x, .. } => e(x),
        Expr::Index { x, index, .. } => {
            e(x);
            e(index);
        }
        Expr::IndexList { x, indices, .. } => {
            e(x);
            indices.iter().for_each(&mut e);
        }
        Expr::Slice {
            x, low, high, max, ..
        } => {
            e(x);
            for y in [low, high, max].into_iter().flatten() {
                e(y);
            }
        }
        Expr::TypeAssert { x, typ, .. } => {
            e(x);
            if let Some(x) = typ {
                e(x);
            }
        }
        Expr::Call { fun, args, .. } => {
            e(fun);
            args.iter().for_each(&mut e);
        }
        Expr::Binary { x, y, .. } => {
            e(x);
            e(y);
        }
        Expr::KeyValue { key, value, .. } | Expr::MapType { key, value, .. } => {
            e(key);
            e(value);
        }
        Expr::ArrayType { len, elt, .. } => {
            if let Some(x) = len {
                e(x);
            }
            e(elt);
        }
        Expr::StructType { fields, .. } => field_list_exprs(fields, &mut e),
        Expr::FuncType(t) => func_type_exprs(t, &mut e),
        Expr::InterfaceType { methods, .. } => field_list_exprs(methods, &mut e),
        Expr::ChanType { value, .. } => e(value),
    }
}

pub(crate) fn field_list_exprs<'a>(l: &'a FieldList, e: &mut dyn FnMut(&'a Expr)) {
    for f in &l.list {
        f.typ.iter().for_each(&mut *e);
    }
}

pub(crate) fn func_type_exprs<'a>(t: &'a FuncType, e: &mut dyn FnMut(&'a Expr)) {
    let lists = t
        .type_params
        .iter()
        .chain(std::iter::once(&t.params))
        .chain(t.results.iter());
    for l in lists {
        field_list_exprs(l, e);
    }
}

fn block_exprs<'a>(b: &'a BlockStmt, e: &mut dyn FnMut(&'a Expr)) {
    for s in &b.list {
        stmt_exprs(s, e);
    }
}

fn stmts_exprs<'a>(list: &'a [Stmt], e: &mut dyn FnMut(&'a Expr)) {
    for s in list {
        stmt_exprs(s, e);
    }
}

fn opt_stmt_exprs<'a>(s: Option<&'a Stmt>, e: &mut dyn FnMut(&'a Expr)) {
    if let Some(s) = s {
        stmt_exprs(s, e);
    }
}

fn stmt_exprs<'a>(s: &'a Stmt, e: &mut dyn FnMut(&'a Expr)) {
    match s {
        Stmt::Bad { .. } | Stmt::Empty { .. } | Stmt::Branch { .. } => {}
        Stmt::Decl(d) => {
            if let Decl::Gen { specs, .. } = &**d {
                for sp in specs {
                    match sp {
                        Spec::Import { .. } => {}
                        Spec::Value { typ, values, .. } => {
                            typ.iter().for_each(&mut *e);
                            values.iter().for_each(&mut *e);
                        }
                        Spec::Type {
                            type_params, typ, ..
                        } => {
                            if let Some(tp) = type_params {
                                field_list_exprs(tp, e);
                            }
                            e(typ);
                        }
                    }
                }
            }
        }
        Stmt::Labeled { stmt, .. } => stmt_exprs(stmt, e),
        Stmt::Expr(x) | Stmt::IncDec { x, .. } => e(x),
        Stmt::Go { call, .. } | Stmt::Defer { call, .. } => e(call),
        Stmt::Send { chan, value, .. } => {
            e(chan);
            e(value);
        }
        Stmt::Assign { lhs, rhs, .. } => {
            lhs.iter().for_each(&mut *e);
            rhs.iter().for_each(&mut *e);
        }
        Stmt::Return { results, .. } => results.iter().for_each(&mut *e),
        Stmt::Block(b) | Stmt::Select { body: b, .. } => block_exprs(b, e),
        Stmt::If {
            init,
            cond,
            body,
            els,
            ..
        } => {
            opt_stmt_exprs(init.as_deref(), e);
            e(cond);
            block_exprs(body, e);
            opt_stmt_exprs(els.as_deref(), e);
        }
        Stmt::CaseClause { list, body, .. } => {
            list.iter().for_each(&mut *e);
            stmts_exprs(body, e);
        }
        Stmt::Switch {
            init, tag, body, ..
        } => {
            opt_stmt_exprs(init.as_deref(), e);
            if let Some(x) = tag {
                e(x);
            }
            block_exprs(body, e);
        }
        Stmt::TypeSwitch {
            init, assign, body, ..
        } => {
            opt_stmt_exprs(init.as_deref(), e);
            stmt_exprs(assign, e);
            block_exprs(body, e);
        }
        Stmt::CommClause { comm, body, .. } => {
            opt_stmt_exprs(comm.as_deref(), e);
            stmts_exprs(body, e);
        }
        Stmt::For {
            init,
            cond,
            post,
            body,
            ..
        } => {
            opt_stmt_exprs(init.as_deref(), e);
            if let Some(x) = cond {
                e(x);
            }
            opt_stmt_exprs(post.as_deref(), e);
            block_exprs(body, e);
        }
        Stmt::Range {
            key,
            value,
            x,
            body,
            ..
        } => {
            if let Some(x) = key {
                e(x);
            }
            if let Some(x) = value {
                e(x);
            }
            e(x);
            block_exprs(body, e);
        }
    }
}
