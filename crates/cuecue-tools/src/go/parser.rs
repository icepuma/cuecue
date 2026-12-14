//! Go's `go/parser`: `ParseFile` and `ParseExpr`, with Go's error messages and
//! recovery. Tracing is not ported; the bailout panic is a flag that ends the token
//! stream.

use std::fmt::Write as _;
use std::rc::Rc;

use super::ast::{
    self, BasicLit, BlockStmt, Cg, Comment, CommentGroup, Decl, Expr, Field, FieldList, FuncType,
    Ident, Spec, Stmt,
};
use super::scanner::{self, ErrorList, Scanner};
use super::token::{self, File, NO_POS, Pos, Token};

/// `parser.PackageClauseOnly`.
pub(crate) const PACKAGE_CLAUSE_ONLY: u32 = 1;
/// `parser.ImportsOnly`.
pub(crate) const IMPORTS_ONLY: u32 = 2;
/// `parser.ParseComments`.
pub(crate) const PARSE_COMMENTS: u32 = 4;
/// `parser.DeclarationErrors`.
pub(crate) const DECLARATION_ERRORS: u32 = 16;
/// `parser.AllErrors`.
pub(crate) const ALL_ERRORS: u32 = 32;
/// `parser.SkipObjectResolution`: objects are never resolved here.
pub(crate) const SKIP_OBJECT_RESOLUTION: u32 = 64;

const MAX_NEST_LEV: usize = 100_000;

/// Runs `f` on a fresh stack segment when the current one runs low, as Go's goroutine
/// stacks grow up to the parser's own nesting limit.
fn grow<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, f)
}

const STMT_START: &[Token] = &[
    Token::Break,
    Token::Const,
    Token::Continue,
    Token::Defer,
    Token::Fallthrough,
    Token::For,
    Token::Go,
    Token::Goto,
    Token::If,
    Token::Return,
    Token::Select,
    Token::Switch,
    Token::Type,
    Token::Var,
];

const DECL_START: &[Token] = &[Token::Import, Token::Const, Token::Type, Token::Var];

const EXPR_END: &[Token] = &[
    Token::Comma,
    Token::Colon,
    Token::Semicolon,
    Token::Rparen,
    Token::Rbrack,
    Token::Rbrace,
];

#[derive(Clone, Copy, PartialEq)]
enum SimpleMode {
    Basic,
    LabelOk,
    RangeOk,
}

/// A parameter of `parseParameterList`; types are shared by identity.
#[derive(Clone)]
struct Param {
    name: Option<Ident>,
    typ: Option<Rc<Expr>>,
}

struct Parser<'a> {
    scanner: Scanner<'a>,
    mode: u32,
    comments: Vec<CommentGroup>,
    lead_comment: Cg,
    line_comment: Cg,
    pos: Pos,
    tok: Token,
    lit: String,
    sync_pos: Pos,
    sync_cnt: usize,
    expr_lev: i32,
    in_rhs: bool,
    nest_lev: usize,
    bailed: bool,
}

/// `parser.ParseExpr`.
pub(crate) fn parse_expr(x: &str) -> Result<Expr, ErrorList> {
    let mut p = Parser::new(File::new("", x.len()), x.as_bytes(), 0);
    let expr = p.parse_rhs();
    if p.tok == Token::Semicolon && p.lit == "\n" {
        p.next();
    }
    p.expect(Token::Eof);
    match p.finish() {
        Some(e) => Err(e),
        None => Ok(expr),
    }
}

/// `parser.ParseFile` of `src` named `filename`: the file, its line table, and the
/// errors, if any.
pub(crate) fn parse_file(
    filename: &str,
    src: &[u8],
    mode: u32,
) -> (Option<ast::File>, File, Option<ErrorList>) {
    let mut p = Parser::new(File::new(filename, src.len()), src, mode);
    let f = p.parse_file();
    let file = p.scanner.file.clone();
    let err = p.finish();
    (f, file, err)
}

impl<'a> Parser<'a> {
    fn new(file: File, src: &'a [u8], mode: u32) -> Parser<'a> {
        let mut p = Parser {
            scanner: Scanner::new(file, src, scanner::SCAN_COMMENTS),
            mode,
            comments: Vec::new(),
            lead_comment: None,
            line_comment: None,
            pos: NO_POS,
            tok: Token::Illegal,
            lit: String::new(),
            sync_pos: NO_POS,
            sync_cnt: 0,
            expr_lev: 0,
            in_rhs: false,
            nest_lev: 0,
            bailed: false,
        };
        p.next();
        p
    }

    /// The sorted errors, as the deferred function of `ParseFile` leaves them.
    fn finish(&mut self) -> Option<ErrorList> {
        let mut errs = std::mem::take(&mut self.scanner.errors);
        errs.sort();
        errs.err()
    }

    /// Go's `panic(bailout{})`: no more tokens and no more errors.
    fn bailout(&mut self) {
        self.bailed = true;
        self.tok = Token::Eof;
        self.lit.clear();
    }

    fn inc_nest_lev(&mut self) {
        self.nest_lev += 1;
        if self.nest_lev > MAX_NEST_LEV {
            self.error(self.pos, "exceeded max nesting depth");
            self.bailout();
        }
    }

    fn end(&self) -> Pos {
        self.scanner.end()
    }

    fn next0(&mut self) {
        if self.bailed {
            self.tok = Token::Eof;
            self.lit.clear();
            return;
        }
        loop {
            (self.pos, self.tok, self.lit) = self.scanner.scan();
            if self.tok == Token::Comment && self.mode & PARSE_COMMENTS == 0 {
                continue;
            }
            break;
        }
    }

    fn line_for(&self, pos: Pos) -> usize {
        self.scanner.file.line_for(pos)
    }

    fn consume_comment(&mut self) -> (Comment, usize) {
        let mut endline = self.line_for(self.pos);
        if self.lit.as_bytes()[1] == b'*' {
            endline += self.lit.bytes().filter(|&b| b == b'\n').count();
        }
        let comment = Comment {
            slash: self.pos,
            text: self.lit.clone(),
        };
        self.next0();
        (comment, endline)
    }

    fn consume_comment_group(&mut self, n: usize) -> (usize, usize) {
        let mut list = Vec::new();
        let mut endline = self.line_for(self.pos);
        while self.tok == Token::Comment && self.line_for(self.pos) <= endline + n {
            let comment;
            (comment, endline) = self.consume_comment();
            list.push(comment);
        }
        self.comments.push(CommentGroup { list });
        (self.comments.len() - 1, endline)
    }

    fn next(&mut self) {
        self.lead_comment = None;
        self.line_comment = None;
        let prev = self.pos;
        self.next0();
        if self.tok == Token::Comment {
            let mut comment = None;
            if self.line_for(self.pos) == self.line_for(prev) {
                let (c, endline) = self.consume_comment_group(0);
                comment = Some(c);
                if self.line_for(self.pos) != endline
                    || self.tok == Token::Semicolon
                    || self.tok == Token::Eof
                {
                    self.line_comment = comment;
                }
            }
            let mut endline: isize = -1;
            while self.tok == Token::Comment {
                let (c, e) = self.consume_comment_group(1);
                comment = Some(c);
                endline = isize::try_from(e).unwrap_or(isize::MAX);
            }
            if endline + 1 == isize::try_from(self.line_for(self.pos)).unwrap_or(0) {
                self.lead_comment = comment;
            }
        }
    }

    fn error(&mut self, pos: Pos, msg: impl Into<String>) {
        if self.bailed {
            return;
        }
        let epos = self.scanner.file.position(pos);
        if self.mode & ALL_ERRORS == 0 {
            let errs = &self.scanner.errors.0;
            if errs.last().is_some_and(|e| e.pos.line == epos.line) {
                return;
            }
            if errs.len() > 10 {
                self.bailout();
                return;
            }
        }
        self.scanner.errors.add(epos, msg);
    }

    fn error_expected(&mut self, pos: Pos, msg: &str) {
        let mut msg = format!("expected {msg}");
        if pos == self.pos {
            if self.tok == Token::Semicolon && self.lit == "\n" {
                msg.push_str(", found newline");
            } else if self.tok.is_literal() {
                msg.push_str(", found ");
                msg.push_str(&self.lit);
            } else {
                let _ = write!(msg, ", found '{}'", self.tok.as_str());
            }
        }
        self.error(pos, msg);
    }

    fn expect(&mut self, tok: Token) -> Pos {
        let pos = self.pos;
        if self.tok != tok {
            self.error_expected(pos, &format!("'{}'", tok.as_str()));
        }
        self.next();
        pos
    }

    fn expect2(&mut self, tok: Token) -> Pos {
        let mut pos = NO_POS;
        if self.tok == tok {
            pos = self.pos;
        } else {
            self.error_expected(self.pos, &format!("'{}'", tok.as_str()));
        }
        self.next();
        pos
    }

    fn expect_closing(&mut self, tok: Token, context: &str) -> Pos {
        if self.tok != tok && self.tok == Token::Semicolon && self.lit == "\n" {
            self.error(self.pos, format!("missing ',' before newline in {context}"));
            self.next();
        }
        self.expect(tok)
    }

    fn expect_semi(&mut self) -> Cg {
        match self.tok {
            Token::Rparen | Token::Rbrace => None,
            Token::Comma | Token::Semicolon => {
                if self.tok == Token::Comma {
                    self.error_expected(self.pos, "';'");
                }
                let comment;
                if self.lit == ";" {
                    self.next();
                    comment = self.line_comment;
                } else {
                    comment = self.line_comment;
                    self.next();
                }
                comment
            }
            _ => {
                self.error_expected(self.pos, "';'");
                self.advance(STMT_START);
                None
            }
        }
    }

    fn at_comma(&mut self, context: &str, follow: Token) -> bool {
        if self.tok == Token::Comma {
            return true;
        }
        if self.tok != follow {
            let mut msg = "missing ','".to_owned();
            if self.tok == Token::Semicolon && self.lit == "\n" {
                msg.push_str(" before newline");
            }
            self.error(self.pos, format!("{msg} in {context}"));
            return true;
        }
        false
    }

    fn advance(&mut self, to: &[Token]) {
        while self.tok != Token::Eof {
            if to.contains(&self.tok) {
                if self.pos == self.sync_pos && self.sync_cnt < 10 {
                    self.sync_cnt += 1;
                    return;
                }
                if self.pos > self.sync_pos {
                    self.sync_pos = self.pos;
                    self.sync_cnt = 0;
                    return;
                }
            }
            self.next();
        }
    }

    fn parse_ident(&mut self) -> Ident {
        let pos = self.pos;
        let mut name = "_".to_owned();
        if self.tok == Token::Ident {
            name.clone_from(&self.lit);
            self.next();
        } else {
            self.expect(Token::Ident);
        }
        Ident {
            name_pos: pos,
            name,
        }
    }

    fn parse_ident_list(&mut self) -> Vec<Ident> {
        let mut list = vec![self.parse_ident()];
        while self.tok == Token::Comma {
            self.next();
            list.push(self.parse_ident());
        }
        list
    }

    fn parse_expr_list(&mut self) -> Vec<Expr> {
        let mut list = vec![self.parse_expr()];
        while self.tok == Token::Comma {
            self.next();
            list.push(self.parse_expr());
        }
        list
    }

    fn parse_list(&mut self, in_rhs: bool) -> Vec<Expr> {
        let old = self.in_rhs;
        self.in_rhs = in_rhs;
        let list = self.parse_expr_list();
        self.in_rhs = old;
        list
    }

    fn parse_type(&mut self) -> Expr {
        if let Some(t) = self.try_ident_or_type() {
            t
        } else {
            let pos = self.pos;
            self.error_expected(pos, "type");
            self.advance(EXPR_END);
            Expr::Bad {
                from: pos,
                to: self.pos,
            }
        }
    }

    fn parse_qualified_ident(&mut self, ident: Option<Ident>) -> Expr {
        let mut typ = self.parse_type_name(ident);
        if self.tok == Token::Lbrack {
            typ = self.parse_type_instance(typ);
        }
        typ
    }

    fn parse_type_name(&mut self, ident: Option<Ident>) -> Expr {
        let ident = match ident {
            Some(i) => i,
            None => self.parse_ident(),
        };
        if self.tok == Token::Period {
            self.next();
            let sel = self.parse_ident();
            return Expr::Selector {
                x: Box::new(Expr::Ident(ident)),
                sel,
            };
        }
        Expr::Ident(ident)
    }

    fn parse_array_type(&mut self, lbrack: Pos, len: Option<Expr>) -> Expr {
        let mut len = len;
        if len.is_none() {
            self.expr_lev += 1;
            if self.tok == Token::Ellipsis {
                len = Some(Expr::Ellipsis {
                    ellipsis: self.pos,
                    elt: None,
                });
                self.next();
            } else if self.tok != Token::Rbrack {
                len = Some(self.parse_rhs());
            }
            self.expr_lev -= 1;
        }
        if self.tok == Token::Comma {
            self.error(self.pos, "unexpected comma; expecting ]");
            self.next();
        }
        self.expect(Token::Rbrack);
        let elt = self.parse_type();
        Expr::ArrayType {
            lbrack,
            len: len.map(Box::new),
            elt: Box::new(elt),
        }
    }

    fn parse_array_field_or_type_instance(&mut self, x: Ident) -> (Option<Ident>, Expr) {
        let lbrack = self.expect(Token::Lbrack);
        let mut trailing_comma = NO_POS;
        let mut args = Vec::new();
        if self.tok != Token::Rbrack {
            self.expr_lev += 1;
            args.push(self.parse_rhs());
            while self.tok == Token::Comma {
                let comma = self.pos;
                self.next();
                if self.tok == Token::Rbrack {
                    trailing_comma = comma;
                    break;
                }
                args.push(self.parse_rhs());
            }
            self.expr_lev -= 1;
        }
        let rbrack = self.expect(Token::Rbrack);
        if args.is_empty() {
            let elt = self.parse_type();
            return (
                Some(x),
                Expr::ArrayType {
                    lbrack,
                    len: None,
                    elt: Box::new(elt),
                },
            );
        }
        if args.len() == 1
            && let Some(elt) = self.try_ident_or_type()
        {
            if trailing_comma != NO_POS {
                self.error(trailing_comma, "unexpected comma; expecting ]");
            }
            let len = args.pop().map(Box::new);
            return (
                Some(x),
                Expr::ArrayType {
                    lbrack,
                    len,
                    elt: Box::new(elt),
                },
            );
        }
        (None, pack_index_expr(Expr::Ident(x), lbrack, args, rbrack))
    }

    fn parse_field_decl(&mut self) -> Field {
        let doc = self.lead_comment;
        let mut names = Vec::new();
        let typ;
        match self.tok {
            Token::Ident => {
                let name = self.parse_ident();
                if matches!(
                    self.tok,
                    Token::Period | Token::String | Token::Semicolon | Token::Rbrace
                ) {
                    typ = if self.tok == Token::Period {
                        self.parse_qualified_ident(Some(name))
                    } else {
                        Expr::Ident(name)
                    };
                } else {
                    names.push(name);
                    while self.tok == Token::Comma {
                        self.next();
                        names.push(self.parse_ident());
                    }
                    if names.len() == 1 && self.tok == Token::Lbrack {
                        let name = names.pop().expect("one name");
                        let (n, t) = self.parse_array_field_or_type_instance(name);
                        if let Some(n) = n {
                            names.push(n);
                        }
                        typ = t;
                    } else {
                        typ = self.parse_type();
                    }
                }
            }
            Token::Mul => {
                let star = self.pos;
                self.next();
                let t = if self.tok == Token::Lparen {
                    self.error(self.pos, "cannot parenthesize embedded type");
                    self.next();
                    let t = self.parse_qualified_ident(None);
                    if self.tok == Token::Rparen {
                        self.next();
                    }
                    t
                } else {
                    self.parse_qualified_ident(None)
                };
                typ = Expr::Star {
                    star,
                    x: Box::new(t),
                };
            }
            Token::Lparen => {
                self.error(self.pos, "cannot parenthesize embedded type");
                self.next();
                if self.tok == Token::Mul {
                    let star = self.pos;
                    self.next();
                    typ = Expr::Star {
                        star,
                        x: Box::new(self.parse_qualified_ident(None)),
                    };
                } else {
                    typ = self.parse_qualified_ident(None);
                }
                if self.tok == Token::Rparen {
                    self.next();
                }
            }
            _ => {
                let pos = self.pos;
                self.error_expected(pos, "field name or embedded type");
                self.advance(EXPR_END);
                typ = Expr::Bad {
                    from: pos,
                    to: self.pos,
                };
            }
        }
        let mut tag = None;
        if self.tok == Token::String {
            tag = Some(BasicLit {
                value_pos: self.pos,
                value_end: self.end(),
                kind: self.tok,
                value: self.lit.clone(),
            });
            self.next();
        }
        let comment = self.expect_semi();
        Field {
            doc,
            names,
            typ: Some(typ),
            tag,
            comment,
        }
    }

    fn parse_struct_type(&mut self) -> Expr {
        let pos = self.expect(Token::Struct);
        let lbrace = self.expect(Token::Lbrace);
        let mut list = Vec::new();
        while matches!(self.tok, Token::Ident | Token::Mul | Token::Lparen) {
            list.push(self.parse_field_decl());
        }
        let rbrace = self.expect(Token::Rbrace);
        Expr::StructType {
            struct_pos: pos,
            fields: FieldList {
                opening: lbrace,
                list,
                closing: rbrace,
            },
            incomplete: false,
        }
    }

    fn parse_pointer_type(&mut self) -> Expr {
        let star = self.expect(Token::Mul);
        let base = self.parse_type();
        Expr::Star {
            star,
            x: Box::new(base),
        }
    }

    fn parse_dots_type(&mut self) -> Expr {
        let pos = self.expect(Token::Ellipsis);
        let elt = self.parse_type();
        Expr::Ellipsis {
            ellipsis: pos,
            elt: Some(Box::new(elt)),
        }
    }

    fn parse_param_decl(&mut self, name: Option<Ident>, type_sets_ok: bool) -> Param {
        let mut f = Param {
            name: None,
            typ: None,
        };
        let ptok = self.tok;
        let forced = name.is_some();
        if !forced && type_sets_ok && self.tok == Token::Tilde {
            return Param {
                name: None,
                typ: Some(Rc::new(self.embedded_elem(None))),
            };
        }
        let tok = if forced { Token::Ident } else { self.tok };
        match tok {
            Token::Ident => {
                f.name = Some(match name {
                    Some(n) => {
                        self.tok = ptok;
                        n
                    }
                    None => self.parse_ident(),
                });
                match self.tok {
                    Token::Ident
                    | Token::Mul
                    | Token::Arrow
                    | Token::Func
                    | Token::Chan
                    | Token::Map
                    | Token::Struct
                    | Token::Interface
                    | Token::Lparen => f.typ = Some(Rc::new(self.parse_type())),
                    Token::Lbrack => {
                        let n = f.name.take().expect("name");
                        let (n, t) = self.parse_array_field_or_type_instance(n);
                        f.name = n;
                        f.typ = Some(Rc::new(t));
                    }
                    Token::Ellipsis => {
                        f.typ = Some(Rc::new(self.parse_dots_type()));
                        return f;
                    }
                    Token::Period => {
                        let n = f.name.take();
                        f.typ = Some(Rc::new(self.parse_qualified_ident(n)));
                    }
                    Token::Tilde => {
                        if type_sets_ok {
                            f.typ = Some(Rc::new(self.embedded_elem(None)));
                            return f;
                        }
                    }
                    Token::Or if type_sets_ok => {
                        let n = f.name.take().map(Expr::Ident);
                        f.typ = Some(Rc::new(self.embedded_elem(n)));
                        return f;
                    }
                    _ => {}
                }
            }
            Token::Mul
            | Token::Arrow
            | Token::Func
            | Token::Lbrack
            | Token::Chan
            | Token::Map
            | Token::Struct
            | Token::Interface
            | Token::Lparen => f.typ = Some(Rc::new(self.parse_type())),
            Token::Ellipsis => {
                f.typ = Some(Rc::new(self.parse_dots_type()));
                return f;
            }
            _ => {
                self.error_expected(self.pos, "')'");
                self.advance(EXPR_END);
            }
        }
        if type_sets_ok
            && self.tok == Token::Or
            && let Some(t) = f.typ.take()
        {
            let t = Rc::try_unwrap(t).unwrap_or_else(|t| (*t).clone());
            f.typ = Some(Rc::new(self.embedded_elem(Some(t))));
        }
        f
    }

    fn parse_parameter_list(
        &mut self,
        name0: Option<Ident>,
        typ0: Option<Expr>,
        closing: Token,
        dddok: bool,
    ) -> Vec<Field> {
        let tparams = closing == Token::Rbrack;
        let mut pos0 = self.pos;
        if let Some(n) = &name0 {
            pos0 = n.pos();
        } else if let Some(t) = &typ0 {
            pos0 = t.pos();
        }
        let mut name0 = name0;
        let mut typ0 = typ0;
        let mut list: Vec<Param> = Vec::new();
        let mut named = 0;
        let mut typed = 0;
        while name0.is_some() || (self.tok != closing && self.tok != Token::Eof) {
            let par = if let Some(t) = typ0.take() {
                let t = if tparams {
                    self.embedded_elem(Some(t))
                } else {
                    t
                };
                Param {
                    name: name0.take(),
                    typ: Some(Rc::new(t)),
                }
            } else {
                let n = name0.take();
                self.parse_param_decl(n, tparams)
            };
            name0 = None;
            if par.name.is_some() || par.typ.is_some() {
                if par.name.is_some() && par.typ.is_some() {
                    named += 1;
                }
                if par.typ.is_some() {
                    typed += 1;
                }
                list.push(par);
            }
            if !self.at_comma("parameter list", closing) {
                break;
            }
            self.next();
        }
        if list.is_empty() {
            return Vec::new();
        }
        if named == 0 {
            for par in &mut list {
                if let Some(n) = par.name.take() {
                    par.typ = Some(Rc::new(Expr::Ident(n)));
                }
            }
            if tparams {
                let (err_pos, msg) = if named == typed {
                    (self.pos, "missing type constraint".to_owned())
                } else {
                    let mut msg = "missing type parameter name".to_owned();
                    if list.len() == 1 {
                        msg.push_str(" or invalid array length");
                    }
                    (pos0, msg)
                };
                self.error(err_pos, msg);
            }
        } else if named != list.len() {
            let mut err_pos = NO_POS;
            let mut typ: Option<Rc<Expr>> = None;
            for par in list.iter_mut().rev() {
                if let Some(t) = &par.typ {
                    typ = Some(t.clone());
                    if par.name.is_none() {
                        err_pos = t.pos();
                        par.name = Some(Ident {
                            name_pos: err_pos,
                            name: "_".to_owned(),
                        });
                    }
                } else if let Some(t) = &typ {
                    par.typ = Some(t.clone());
                } else {
                    err_pos = par.name.as_ref().map_or(NO_POS, Ident::pos);
                    par.typ = Some(Rc::new(Expr::Bad {
                        from: err_pos,
                        to: self.pos,
                    }));
                }
            }
            if err_pos != NO_POS {
                let msg;
                if named == typed {
                    err_pos = self.pos;
                    msg = if tparams {
                        "missing type constraint".to_owned()
                    } else {
                        "missing parameter type".to_owned()
                    };
                } else if tparams {
                    let mut m = "missing type parameter name".to_owned();
                    if list.len() == 1 {
                        m.push_str(" or invalid array length");
                    }
                    msg = m;
                } else {
                    msg = "missing parameter name".to_owned();
                }
                self.error(err_pos, msg);
            }
        }
        let mut first = true;
        let n = list.len();
        for (i, par) in list.iter_mut().enumerate() {
            let ell = match par.typ.as_deref() {
                Some(t @ Expr::Ellipsis { ellipsis, .. }) if !dddok || i + 1 < n => {
                    Some((*ellipsis, t.pos(), t.end()))
                }
                _ => None,
            };
            if let Some((ellipsis, from, to)) = ell {
                if first {
                    first = false;
                    if dddok {
                        self.error(ellipsis, "can only use ... with final parameter");
                    } else {
                        self.error(ellipsis, "invalid use of ...");
                    }
                }
                par.typ = Some(Rc::new(Expr::Bad { from, to }));
            }
        }
        let unwrap = |t: Rc<Expr>| Rc::try_unwrap(t).unwrap_or_else(|t| (*t).clone());
        let mut params = Vec::new();
        if named == 0 {
            for par in list {
                params.push(Field {
                    doc: None,
                    names: Vec::new(),
                    typ: par.typ.map(unwrap),
                    tag: None,
                    comment: None,
                });
            }
            return params;
        }
        let mut names: Vec<Ident> = Vec::new();
        let mut typ: Option<Rc<Expr>> = None;
        for par in list {
            let same = match (&par.typ, &typ) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if !same {
                if !names.is_empty() {
                    params.push(Field {
                        doc: None,
                        names: std::mem::take(&mut names),
                        typ: typ.clone().map(&unwrap),
                        tag: None,
                        comment: None,
                    });
                }
                typ.clone_from(&par.typ);
            }
            names.extend(par.name);
        }
        if !names.is_empty() {
            params.push(Field {
                doc: None,
                names,
                typ: typ.map(unwrap),
                tag: None,
                comment: None,
            });
        }
        params
    }

    fn parse_type_parameters(&mut self) -> Option<FieldList> {
        let lbrack = self.expect(Token::Lbrack);
        let mut list = Vec::new();
        if self.tok != Token::Rbrack {
            list = self.parse_parameter_list(None, None, Token::Rbrack, false);
        }
        let rbrack = self.expect(Token::Rbrack);
        if list.is_empty() {
            self.error(rbrack, "empty type parameter list");
            return None;
        }
        Some(FieldList {
            opening: lbrack,
            list,
            closing: rbrack,
        })
    }

    fn parse_parameters(&mut self, result: bool) -> Option<FieldList> {
        if !result || self.tok == Token::Lparen {
            let lparen = self.expect(Token::Lparen);
            let mut list = Vec::new();
            if self.tok != Token::Rparen {
                list = self.parse_parameter_list(None, None, Token::Rparen, !result);
            }
            let rparen = self.expect(Token::Rparen);
            return Some(FieldList {
                opening: lparen,
                list,
                closing: rparen,
            });
        }
        self.try_ident_or_type().map(|typ| FieldList {
            opening: NO_POS,
            list: vec![Field {
                doc: None,
                names: Vec::new(),
                typ: Some(typ),
                tag: None,
                comment: None,
            }],
            closing: NO_POS,
        })
    }

    fn parse_func_type(&mut self) -> FuncType {
        let pos = self.expect(Token::Func);
        if self.tok == Token::Lbrack
            && let Some(tparams) = self.parse_type_parameters()
        {
            self.error(
                tparams.opening,
                "function type must have no type parameters",
            );
        }
        let params = self.parse_parameters(false).unwrap_or_default();
        let results = self.parse_parameters(true);
        FuncType {
            func: pos,
            type_params: None,
            params,
            results,
        }
    }

    fn parse_method_spec(&mut self) -> Field {
        let doc = self.lead_comment;
        let mut idents = Vec::new();
        let typ;
        let x = self.parse_type_name(None);
        if let Expr::Ident(ident) = x {
            match self.tok {
                Token::Lbrack => {
                    let lbrack = self.pos;
                    self.next();
                    self.expr_lev += 1;
                    let x = self.parse_expr();
                    self.expr_lev -= 1;
                    if let Expr::Ident(name0) = &x
                        && self.tok != Token::Comma
                        && self.tok != Token::Rbrack
                    {
                        let _ = self.parse_parameter_list(
                            Some(name0.clone()),
                            None,
                            Token::Rbrack,
                            false,
                        );
                        let _ = self.expect(Token::Rbrack);
                        self.error(lbrack, "interface method must have no type parameters");
                        let params = self.parse_parameters(false).unwrap_or_default();
                        let results = self.parse_parameters(true);
                        idents = vec![ident];
                        typ = Expr::FuncType(Box::new(FuncType {
                            func: NO_POS,
                            type_params: None,
                            params,
                            results,
                        }));
                    } else {
                        let mut list = vec![x];
                        if self.at_comma("type argument list", Token::Rbrack) {
                            self.expr_lev += 1;
                            self.next();
                            while self.tok != Token::Rbrack && self.tok != Token::Eof {
                                list.push(self.parse_type());
                                if !self.at_comma("type argument list", Token::Rbrack) {
                                    break;
                                }
                                self.next();
                            }
                            self.expr_lev -= 1;
                        }
                        let rbrack = self.expect_closing(Token::Rbrack, "type argument list");
                        typ = pack_index_expr(Expr::Ident(ident), lbrack, list, rbrack);
                    }
                }
                Token::Lparen => {
                    let params = self.parse_parameters(false).unwrap_or_default();
                    let results = self.parse_parameters(true);
                    idents = vec![ident];
                    typ = Expr::FuncType(Box::new(FuncType {
                        func: NO_POS,
                        type_params: None,
                        params,
                        results,
                    }));
                }
                _ => typ = Expr::Ident(ident),
            }
        } else {
            typ = if self.tok == Token::Lbrack {
                self.parse_type_instance(x)
            } else {
                x
            };
        }
        Field {
            doc,
            names: idents,
            typ: Some(typ),
            tag: None,
            comment: None,
        }
    }

    fn embedded_elem(&mut self, x: Option<Expr>) -> Expr {
        let mut x = match x {
            Some(x) => x,
            None => self.embedded_term(),
        };
        while self.tok == Token::Or {
            let op_pos = self.pos;
            self.next();
            let y = self.embedded_term();
            x = Expr::Binary {
                x: Box::new(x),
                op_pos,
                op: Token::Or,
                y: Box::new(y),
            };
        }
        x
    }

    fn embedded_term(&mut self) -> Expr {
        if self.tok == Token::Tilde {
            let op_pos = self.pos;
            self.next();
            let x = self.parse_type();
            return Expr::Unary {
                op_pos,
                op: Token::Tilde,
                x: Box::new(x),
            };
        }
        if let Some(t) = self.try_ident_or_type() {
            t
        } else {
            let pos = self.pos;
            self.error_expected(pos, "~ term or type");
            self.advance(EXPR_END);
            Expr::Bad {
                from: pos,
                to: self.pos,
            }
        }
    }

    fn parse_interface_type(&mut self) -> Expr {
        let pos = self.expect(Token::Interface);
        let lbrace = self.expect(Token::Lbrace);
        let mut list = Vec::new();
        loop {
            if self.tok == Token::Ident {
                let mut f = self.parse_method_spec();
                if f.names.is_empty() {
                    f.typ = f.typ.take().map(|t| self.embedded_elem(Some(t)));
                }
                f.comment = self.expect_semi();
                list.push(f);
            } else if self.tok == Token::Tilde {
                let typ = self.embedded_elem(None);
                let comment = self.expect_semi();
                list.push(Field {
                    doc: None,
                    names: Vec::new(),
                    typ: Some(typ),
                    tag: None,
                    comment,
                });
            } else if let Some(t) = self.try_ident_or_type() {
                let typ = self.embedded_elem(Some(t));
                let comment = self.expect_semi();
                list.push(Field {
                    doc: None,
                    names: Vec::new(),
                    typ: Some(typ),
                    tag: None,
                    comment,
                });
            } else {
                break;
            }
        }
        let rbrace = self.expect(Token::Rbrace);
        Expr::InterfaceType {
            interface: pos,
            methods: FieldList {
                opening: lbrace,
                list,
                closing: rbrace,
            },
            incomplete: false,
        }
    }

    fn parse_map_type(&mut self) -> Expr {
        let pos = self.expect(Token::Map);
        self.expect(Token::Lbrack);
        let key = self.parse_type();
        self.expect(Token::Rbrack);
        let value = self.parse_type();
        Expr::MapType {
            map: pos,
            key: Box::new(key),
            value: Box::new(value),
        }
    }

    fn parse_chan_type(&mut self) -> Expr {
        let pos = self.pos;
        let mut dir = ast::SEND | ast::RECV;
        let mut arrow = NO_POS;
        if self.tok == Token::Chan {
            self.next();
            if self.tok == Token::Arrow {
                arrow = self.pos;
                self.next();
                dir = ast::SEND;
            }
        } else {
            arrow = self.expect(Token::Arrow);
            self.expect(Token::Chan);
            dir = ast::RECV;
        }
        let value = self.parse_type();
        Expr::ChanType {
            begin: pos,
            arrow,
            dir,
            value: Box::new(value),
        }
    }

    fn parse_type_instance(&mut self, typ: Expr) -> Expr {
        let opening = self.expect(Token::Lbrack);
        self.expr_lev += 1;
        let mut list = Vec::new();
        while self.tok != Token::Rbrack && self.tok != Token::Eof {
            list.push(self.parse_type());
            if !self.at_comma("type argument list", Token::Rbrack) {
                break;
            }
            self.next();
        }
        self.expr_lev -= 1;
        let closing = self.expect_closing(Token::Rbrack, "type argument list");
        if list.is_empty() {
            self.error_expected(closing, "type argument list");
            return Expr::Index {
                x: Box::new(typ),
                lbrack: opening,
                index: Box::new(Expr::Bad {
                    from: opening + 1,
                    to: closing,
                }),
                rbrack: closing,
            };
        }
        pack_index_expr(typ, opening, list, closing)
    }

    fn try_ident_or_type(&mut self) -> Option<Expr> {
        grow(|| {
            self.inc_nest_lev();
            let r = self.try_ident_or_type0();
            self.nest_lev -= 1;
            r
        })
    }

    fn try_ident_or_type0(&mut self) -> Option<Expr> {
        Some(match self.tok {
            Token::Ident => {
                let typ = self.parse_type_name(None);
                if self.tok == Token::Lbrack {
                    self.parse_type_instance(typ)
                } else {
                    typ
                }
            }
            Token::Lbrack => {
                let lbrack = self.expect(Token::Lbrack);
                self.parse_array_type(lbrack, None)
            }
            Token::Struct => self.parse_struct_type(),
            Token::Mul => self.parse_pointer_type(),
            Token::Func => Expr::FuncType(Box::new(self.parse_func_type())),
            Token::Interface => self.parse_interface_type(),
            Token::Map => self.parse_map_type(),
            Token::Chan | Token::Arrow => self.parse_chan_type(),
            Token::Lparen => {
                let lparen = self.pos;
                self.next();
                let typ = self.parse_type();
                let rparen = self.expect(Token::Rparen);
                Expr::Paren {
                    lparen,
                    x: Box::new(typ),
                    rparen,
                }
            }
            _ => return None,
        })
    }

    fn parse_stmt_list(&mut self) -> Vec<Stmt> {
        let mut list = Vec::new();
        while !matches!(
            self.tok,
            Token::Case | Token::Default | Token::Rbrace | Token::Eof
        ) {
            list.push(self.parse_stmt());
        }
        list
    }

    fn parse_body(&mut self) -> BlockStmt {
        let lbrace = self.expect(Token::Lbrace);
        let list = self.parse_stmt_list();
        let rbrace = self.expect2(Token::Rbrace);
        BlockStmt {
            lbrace,
            list,
            rbrace,
        }
    }

    fn parse_block_stmt(&mut self) -> BlockStmt {
        self.parse_body()
    }

    fn parse_func_type_or_lit(&mut self) -> Expr {
        let typ = self.parse_func_type();
        if self.tok != Token::Lbrace {
            return Expr::FuncType(Box::new(typ));
        }
        self.expr_lev += 1;
        let body = self.parse_body();
        self.expr_lev -= 1;
        Expr::FuncLit {
            typ: Box::new(typ),
            body: Box::new(body),
        }
    }

    fn parse_operand(&mut self) -> Expr {
        match self.tok {
            Token::Ident => return Expr::Ident(self.parse_ident()),
            Token::Int | Token::Float | Token::Imag | Token::Char | Token::String => {
                let x = BasicLit {
                    value_pos: self.pos,
                    value_end: self.end(),
                    kind: self.tok,
                    value: self.lit.clone(),
                };
                self.next();
                return Expr::BasicLit(x);
            }
            Token::Lparen => {
                let lparen = self.pos;
                self.next();
                self.expr_lev += 1;
                let x = self.parse_rhs();
                self.expr_lev -= 1;
                let rparen = self.expect(Token::Rparen);
                return Expr::Paren {
                    lparen,
                    x: Box::new(x),
                    rparen,
                };
            }
            Token::Func => return self.parse_func_type_or_lit(),
            _ => {}
        }
        if let Some(typ) = self.try_ident_or_type() {
            return typ;
        }
        let pos = self.pos;
        self.error_expected(pos, "operand");
        self.advance(STMT_START);
        Expr::Bad {
            from: pos,
            to: self.pos,
        }
    }

    fn parse_type_assertion(&mut self, x: Expr) -> Expr {
        let lparen = self.expect(Token::Lparen);
        let mut typ = None;
        if self.tok == Token::Type {
            self.next();
        } else {
            typ = Some(Box::new(self.parse_type()));
        }
        let rparen = self.expect(Token::Rparen);
        Expr::TypeAssert {
            x: Box::new(x),
            lparen,
            typ,
            rparen,
        }
    }

    fn parse_index_or_slice_or_instance(&mut self, x: Expr) -> Expr {
        let lbrack = self.expect(Token::Lbrack);
        if self.tok == Token::Rbrack {
            self.error_expected(self.pos, "operand");
            let rbrack = self.pos;
            self.next();
            return Expr::Index {
                x: Box::new(x),
                lbrack,
                index: Box::new(Expr::Bad {
                    from: rbrack,
                    to: rbrack,
                }),
                rbrack,
            };
        }
        self.expr_lev += 1;
        let mut args = Vec::new();
        let mut index: [Option<Expr>; 3] = [None, None, None];
        let mut colons = [NO_POS; 2];
        if self.tok != Token::Colon {
            index[0] = Some(self.parse_rhs());
        }
        let mut ncolons = 0;
        match self.tok {
            Token::Colon => {
                while self.tok == Token::Colon && ncolons < colons.len() {
                    colons[ncolons] = self.pos;
                    ncolons += 1;
                    self.next();
                    if !matches!(self.tok, Token::Colon | Token::Rbrack | Token::Eof) {
                        index[ncolons] = Some(self.parse_rhs());
                    }
                }
            }
            Token::Comma => {
                args.push(index[0].take().expect("first index"));
                while self.tok == Token::Comma {
                    self.next();
                    if self.tok != Token::Rbrack && self.tok != Token::Eof {
                        args.push(self.parse_type());
                    }
                }
            }
            _ => {}
        }
        self.expr_lev -= 1;
        let rbrack = self.expect(Token::Rbrack);
        if ncolons > 0 {
            let mut slice3 = false;
            if ncolons == 2 {
                slice3 = true;
                if index[1].is_none() {
                    self.error(colons[0], "middle index required in 3-index slice");
                    index[1] = Some(Expr::Bad {
                        from: colons[0] + 1,
                        to: colons[1],
                    });
                }
                if index[2].is_none() {
                    self.error(colons[1], "final index required in 3-index slice");
                    index[2] = Some(Expr::Bad {
                        from: colons[1] + 1,
                        to: rbrack,
                    });
                }
            }
            let [low, high, max] = index;
            return Expr::Slice {
                x: Box::new(x),
                lbrack,
                low: low.map(Box::new),
                high: high.map(Box::new),
                max: max.map(Box::new),
                slice3,
                rbrack,
            };
        }
        if args.is_empty() {
            return Expr::Index {
                x: Box::new(x),
                lbrack,
                index: Box::new(index[0].take().expect("index")),
                rbrack,
            };
        }
        pack_index_expr(x, lbrack, args, rbrack)
    }

    fn parse_call_or_conversion(&mut self, fun: Expr) -> Expr {
        let lparen = self.expect(Token::Lparen);
        self.expr_lev += 1;
        let mut list = Vec::new();
        let mut ellipsis = NO_POS;
        while self.tok != Token::Rparen && self.tok != Token::Eof && ellipsis == NO_POS {
            list.push(self.parse_rhs());
            if self.tok == Token::Ellipsis {
                ellipsis = self.pos;
                self.next();
            }
            if !self.at_comma("argument list", Token::Rparen) {
                break;
            }
            self.next();
        }
        self.expr_lev -= 1;
        let rparen = self.expect_closing(Token::Rparen, "argument list");
        Expr::Call {
            fun: Box::new(fun),
            lparen,
            args: list,
            ellipsis,
            rparen,
        }
    }

    fn parse_value(&mut self) -> Expr {
        if self.tok == Token::Lbrace {
            return self.parse_literal_value(None);
        }
        self.parse_expr()
    }

    fn parse_element(&mut self) -> Expr {
        let x = self.parse_value();
        if self.tok == Token::Colon {
            let colon = self.pos;
            self.next();
            let value = self.parse_value();
            return Expr::KeyValue {
                key: Box::new(x),
                colon,
                value: Box::new(value),
            };
        }
        x
    }

    fn parse_element_list(&mut self) -> Vec<Expr> {
        let mut list = Vec::new();
        while self.tok != Token::Rbrace && self.tok != Token::Eof {
            list.push(self.parse_element());
            if !self.at_comma("composite literal", Token::Rbrace) {
                break;
            }
            self.next();
        }
        list
    }

    fn parse_literal_value(&mut self, typ: Option<Expr>) -> Expr {
        grow(|| {
            self.inc_nest_lev();
            let lbrace = self.expect(Token::Lbrace);
            let mut elts = Vec::new();
            self.expr_lev += 1;
            if self.tok != Token::Rbrace {
                elts = self.parse_element_list();
            }
            self.expr_lev -= 1;
            let rbrace = self.expect_closing(Token::Rbrace, "composite literal");
            self.nest_lev -= 1;
            Expr::CompositeLit {
                typ: typ.map(Box::new),
                lbrace,
                elts,
                rbrace,
                incomplete: false,
            }
        })
    }

    fn parse_primary_expr(&mut self, x: Option<Expr>) -> Expr {
        let mut x = match x {
            Some(x) => x,
            None => self.parse_operand(),
        };
        let mut n = 0;
        let r = loop {
            n += 1;
            self.inc_nest_lev();
            match self.tok {
                Token::Period => {
                    self.next();
                    match self.tok {
                        Token::Ident => {
                            let sel = self.parse_ident();
                            x = Expr::Selector {
                                x: Box::new(x),
                                sel,
                            };
                        }
                        Token::Lparen => x = self.parse_type_assertion(x),
                        _ => {
                            let pos = self.pos;
                            self.error_expected(pos, "selector or type assertion");
                            if self.tok != Token::Rbrace {
                                self.next();
                            }
                            x = Expr::Selector {
                                x: Box::new(x),
                                sel: Ident {
                                    name_pos: pos,
                                    name: "_".to_owned(),
                                },
                            };
                        }
                    }
                }
                Token::Lbrack => x = self.parse_index_or_slice_or_instance(x),
                Token::Lparen => x = self.parse_call_or_conversion(x),
                Token::Lbrace => {
                    let t = x.unparen();
                    match t {
                        Expr::Bad { .. }
                        | Expr::Ident(_)
                        | Expr::Selector { .. }
                        | Expr::Index { .. }
                        | Expr::IndexList { .. } => {
                            if self.expr_lev < 0 {
                                break x;
                            }
                        }
                        Expr::ArrayType { .. } | Expr::StructType { .. } | Expr::MapType { .. } => {
                        }
                        _ => break x,
                    }
                    if matches!(x, Expr::Paren { .. }) {
                        let tp = t.pos();
                        self.error(tp, "cannot parenthesize type in composite literal");
                    }
                    x = self.parse_literal_value(Some(x));
                }
                _ => break x,
            }
        };
        self.nest_lev -= n;
        r
    }

    fn parse_unary_expr(&mut self) -> Expr {
        grow(|| {
            self.inc_nest_lev();
            let r = self.parse_unary_expr0();
            self.nest_lev -= 1;
            r
        })
    }

    fn parse_unary_expr0(&mut self) -> Expr {
        match self.tok {
            Token::Add | Token::Sub | Token::Not | Token::Xor | Token::And | Token::Tilde => {
                let (pos, op) = (self.pos, self.tok);
                self.next();
                let x = self.parse_unary_expr();
                Expr::Unary {
                    op_pos: pos,
                    op,
                    x: Box::new(x),
                }
            }
            Token::Arrow => {
                let mut arrow = self.pos;
                self.next();
                let mut x = self.parse_unary_expr();
                if matches!(x, Expr::ChanType { .. }) {
                    let mut dir = ast::SEND;
                    let mut cur = &mut x;
                    let mut errs = Vec::new();
                    while dir == ast::SEND {
                        let Expr::ChanType {
                            begin,
                            arrow: a,
                            dir: d,
                            value,
                        } = cur
                        else {
                            break;
                        };
                        if *d == ast::RECV {
                            errs.push(*a);
                        }
                        (arrow, *begin, *a) = (*a, arrow, arrow);
                        (dir, *d) = (*d, ast::RECV);
                        cur = value;
                    }
                    for a in errs {
                        self.error_expected(a, "'chan'");
                    }
                    if dir == ast::SEND {
                        self.error_expected(arrow, "channel type");
                    }
                    return x;
                }
                Expr::Unary {
                    op_pos: arrow,
                    op: Token::Arrow,
                    x: Box::new(x),
                }
            }
            Token::Mul => {
                let pos = self.pos;
                self.next();
                let x = self.parse_unary_expr();
                Expr::Star {
                    star: pos,
                    x: Box::new(x),
                }
            }
            _ => self.parse_primary_expr(None),
        }
    }

    fn tok_prec(&self) -> (Token, u8) {
        let mut tok = self.tok;
        if self.in_rhs && tok == Token::Assign {
            tok = Token::Eql;
        }
        (tok, tok.precedence())
    }

    fn parse_binary_expr(&mut self, x: Option<Expr>, prec1: u8) -> Expr {
        let mut x = match x {
            Some(x) => x,
            None => self.parse_unary_expr(),
        };
        let mut n = 0;
        let r = loop {
            n += 1;
            self.inc_nest_lev();
            let (op, oprec) = self.tok_prec();
            if oprec < prec1 {
                break x;
            }
            let pos = self.expect(op);
            let y = grow(|| self.parse_binary_expr(None, oprec + 1));
            x = Expr::Binary {
                x: Box::new(x),
                op_pos: pos,
                op,
                y: Box::new(y),
            };
        };
        self.nest_lev -= n;
        r
    }

    fn parse_expr(&mut self) -> Expr {
        self.parse_binary_expr(None, token::LOWEST_PREC + 1)
    }

    fn parse_rhs(&mut self) -> Expr {
        let old = self.in_rhs;
        self.in_rhs = true;
        let x = self.parse_expr();
        self.in_rhs = old;
        x
    }

    fn parse_simple_stmt(&mut self, mode: SimpleMode) -> (Stmt, bool) {
        let mut x = self.parse_list(false);
        match self.tok {
            Token::Define
            | Token::Assign
            | Token::AddAssign
            | Token::SubAssign
            | Token::MulAssign
            | Token::QuoAssign
            | Token::RemAssign
            | Token::AndAssign
            | Token::OrAssign
            | Token::XorAssign
            | Token::ShlAssign
            | Token::ShrAssign
            | Token::AndNotAssign => {
                let (pos, tok) = (self.pos, self.tok);
                self.next();
                let y;
                let mut is_range = false;
                if mode == SimpleMode::RangeOk
                    && self.tok == Token::Range
                    && (tok == Token::Define || tok == Token::Assign)
                {
                    let pos = self.pos;
                    self.next();
                    let rx = self.parse_rhs();
                    y = vec![Expr::Unary {
                        op_pos: pos,
                        op: Token::Range,
                        x: Box::new(rx),
                    }];
                    is_range = true;
                } else {
                    y = self.parse_list(true);
                }
                return (
                    Stmt::Assign {
                        lhs: x,
                        tok_pos: pos,
                        tok,
                        rhs: y,
                    },
                    is_range,
                );
            }
            _ => {}
        }
        if x.len() > 1 {
            self.error_expected(x[0].pos(), "1 expression");
        }
        match self.tok {
            Token::Colon => {
                let colon = self.pos;
                self.next();
                if mode == SimpleMode::LabelOk
                    && let Expr::Ident(label) = &x[0]
                {
                    let label = label.clone();
                    let stmt = self.parse_stmt();
                    return (
                        Stmt::Labeled {
                            label,
                            colon,
                            stmt: Box::new(stmt),
                        },
                        false,
                    );
                }
                self.error(colon, "illegal label declaration");
                (
                    Stmt::Bad {
                        from: x[0].pos(),
                        to: colon + 1,
                    },
                    false,
                )
            }
            Token::Arrow => {
                let arrow = self.pos;
                self.next();
                let y = self.parse_rhs();
                (
                    Stmt::Send {
                        chan: Box::new(x.swap_remove(0)),
                        arrow,
                        value: Box::new(y),
                    },
                    false,
                )
            }
            Token::Inc | Token::Dec => {
                let s = Stmt::IncDec {
                    x: Box::new(x.swap_remove(0)),
                    tok_pos: self.pos,
                    tok: self.tok,
                };
                self.next();
                (s, false)
            }
            _ => (Stmt::Expr(Box::new(x.swap_remove(0))), false),
        }
    }

    fn parse_call_expr(&mut self, call_type: &str) -> Option<Expr> {
        let mut x = self.parse_rhs();
        if matches!(x, Expr::Paren { .. }) {
            self.error(
                x.pos(),
                format!("expression in {call_type} must not be parenthesized"),
            );
            x = x.unparen().clone();
        }
        if matches!(x, Expr::Call { .. }) {
            return Some(x);
        }
        if !matches!(x, Expr::Bad { .. }) {
            self.error(
                x.end(),
                format!("expression in {call_type} must be function call"),
            );
        }
        None
    }

    fn parse_go_stmt(&mut self) -> Stmt {
        let pos = self.expect(Token::Go);
        let call = self.parse_call_expr("go");
        self.expect_semi();
        match call {
            None => Stmt::Bad {
                from: pos,
                to: pos + 2,
            },
            Some(c) => Stmt::Go {
                go: pos,
                call: Box::new(c),
            },
        }
    }

    fn parse_defer_stmt(&mut self) -> Stmt {
        let pos = self.expect(Token::Defer);
        let call = self.parse_call_expr("defer");
        self.expect_semi();
        match call {
            None => Stmt::Bad {
                from: pos,
                to: pos + 5,
            },
            Some(c) => Stmt::Defer {
                defer: pos,
                call: Box::new(c),
            },
        }
    }

    fn parse_return_stmt(&mut self) -> Stmt {
        let pos = self.pos;
        self.expect(Token::Return);
        let mut x = Vec::new();
        if self.tok != Token::Semicolon && self.tok != Token::Rbrace {
            x = self.parse_list(true);
        }
        self.expect_semi();
        Stmt::Return {
            ret: pos,
            results: x,
        }
    }

    fn parse_branch_stmt(&mut self, tok: Token) -> Stmt {
        let pos = self.expect(tok);
        let mut label = None;
        if tok == Token::Goto
            || ((tok == Token::Continue || tok == Token::Break) && self.tok == Token::Ident)
        {
            label = Some(self.parse_ident());
        }
        self.expect_semi();
        Stmt::Branch {
            tok_pos: pos,
            tok,
            label,
        }
    }

    fn make_expr(&mut self, s: Option<Stmt>, want: &str) -> Option<Expr> {
        let s = s?;
        if let Stmt::Expr(x) = s {
            return Some(*x);
        }
        let found = if matches!(s, Stmt::Assign { .. }) {
            "assignment"
        } else {
            "simple statement"
        };
        self.error(
            s.pos(),
            format!(
                "expected {want}, found {found} (missing parentheses around composite literal?)"
            ),
        );
        Some(Expr::Bad {
            from: s.pos(),
            to: s.end(),
        })
    }

    fn parse_if_header(&mut self) -> (Option<Stmt>, Expr) {
        if self.tok == Token::Lbrace {
            self.error(self.pos, "missing condition in if statement");
            return (
                None,
                Expr::Bad {
                    from: self.pos,
                    to: self.pos,
                },
            );
        }
        let prev_lev = self.expr_lev;
        self.expr_lev = -1;
        let mut init = None;
        if self.tok != Token::Semicolon {
            if self.tok == Token::Var {
                self.next();
                self.error(self.pos, "var declaration not allowed in if initializer");
            }
            init = Some(self.parse_simple_stmt(SimpleMode::Basic).0);
        }
        let mut cond_stmt = None;
        let mut semi: Option<(Pos, String)> = None;
        if self.tok == Token::Lbrace {
            cond_stmt = init.take();
        } else {
            if self.tok == Token::Semicolon {
                semi = Some((self.pos, self.lit.clone()));
                self.next();
            } else {
                self.expect(Token::Semicolon);
            }
            if self.tok != Token::Lbrace {
                cond_stmt = Some(self.parse_simple_stmt(SimpleMode::Basic).0);
            }
        }
        let mut cond = None;
        if cond_stmt.is_some() {
            cond = self.make_expr(cond_stmt, "boolean expression");
        } else if let Some((pos, lit)) = semi {
            if lit == "\n" {
                self.error(pos, "unexpected newline, expecting { after if clause");
            } else {
                self.error(pos, "missing condition in if statement");
            }
        }
        let cond = cond.unwrap_or(Expr::Bad {
            from: self.pos,
            to: self.pos,
        });
        self.expr_lev = prev_lev;
        (init, cond)
    }

    fn parse_if_stmt(&mut self) -> Stmt {
        grow(|| {
            self.inc_nest_lev();
            let pos = self.expect(Token::If);
            let (init, cond) = self.parse_if_header();
            let body = self.parse_block_stmt();
            let mut els = None;
            if self.tok == Token::Else {
                self.next();
                match self.tok {
                    Token::If => els = Some(Box::new(self.parse_if_stmt())),
                    Token::Lbrace => {
                        els = Some(Box::new(Stmt::Block(self.parse_block_stmt())));
                        self.expect_semi();
                    }
                    _ => {
                        self.error_expected(self.pos, "if statement or block");
                        els = Some(Box::new(Stmt::Bad {
                            from: self.pos,
                            to: self.pos,
                        }));
                    }
                }
            } else {
                self.expect_semi();
            }
            self.nest_lev -= 1;
            Stmt::If {
                if_pos: pos,
                init: init.map(Box::new),
                cond: Box::new(cond),
                body,
                els,
            }
        })
    }

    fn parse_case_clause(&mut self) -> Stmt {
        let pos = self.pos;
        let mut list = Vec::new();
        if self.tok == Token::Case {
            self.next();
            list = self.parse_list(true);
        } else {
            self.expect(Token::Default);
        }
        let colon = self.expect(Token::Colon);
        let body = self.parse_stmt_list();
        Stmt::CaseClause {
            case: pos,
            list,
            colon,
            body,
        }
    }

    fn is_type_switch_guard(&mut self, s: Option<&Stmt>) -> bool {
        let is_assert = |x: &Expr| matches!(x, Expr::TypeAssert { typ: None, .. });
        match s {
            Some(Stmt::Expr(x)) => is_assert(x),
            Some(Stmt::Assign {
                lhs,
                tok_pos,
                tok,
                rhs,
            }) if lhs.len() == 1 && rhs.len() == 1 && is_assert(&rhs[0]) => match tok {
                Token::Assign => {
                    self.error(*tok_pos, "expected ':=', found '='");
                    true
                }
                Token::Define => true,
                _ => false,
            },
            _ => false,
        }
    }

    fn parse_switch_stmt(&mut self) -> Stmt {
        let pos = self.expect(Token::Switch);
        let (mut s1, mut s2) = (None, None);
        if self.tok != Token::Lbrace {
            let prev_lev = self.expr_lev;
            self.expr_lev = -1;
            if self.tok != Token::Semicolon {
                s2 = Some(self.parse_simple_stmt(SimpleMode::Basic).0);
            }
            if self.tok == Token::Semicolon {
                self.next();
                s1 = s2.take();
                if self.tok != Token::Lbrace {
                    s2 = Some(self.parse_simple_stmt(SimpleMode::Basic).0);
                }
            }
            self.expr_lev = prev_lev;
        }
        let type_switch = self.is_type_switch_guard(s2.as_ref());
        let lbrace = self.expect(Token::Lbrace);
        let mut list = Vec::new();
        while self.tok == Token::Case || self.tok == Token::Default {
            list.push(self.parse_case_clause());
        }
        let rbrace = self.expect(Token::Rbrace);
        self.expect_semi();
        let body = BlockStmt {
            lbrace,
            list,
            rbrace,
        };
        if type_switch {
            return Stmt::TypeSwitch {
                switch: pos,
                init: s1.map(Box::new),
                assign: Box::new(s2.expect("type switch guard")),
                body,
            };
        }
        let tag = self.make_expr(s2, "switch expression");
        Stmt::Switch {
            switch: pos,
            init: s1.map(Box::new),
            tag: tag.map(Box::new),
            body,
        }
    }

    fn parse_comm_clause(&mut self) -> Stmt {
        let pos = self.pos;
        let mut comm = None;
        if self.tok == Token::Case {
            self.next();
            let mut lhs = self.parse_list(false);
            if self.tok == Token::Arrow {
                if lhs.len() > 1 {
                    self.error_expected(lhs[0].pos(), "1 expression");
                }
                let arrow = self.pos;
                self.next();
                let rhs = self.parse_rhs();
                comm = Some(Stmt::Send {
                    chan: Box::new(lhs.swap_remove(0)),
                    arrow,
                    value: Box::new(rhs),
                });
            } else if matches!(self.tok, Token::Assign | Token::Define) {
                let tok = self.tok;
                if lhs.len() > 2 {
                    self.error_expected(lhs[0].pos(), "1 or 2 expressions");
                    lhs.truncate(2);
                }
                let pos = self.pos;
                self.next();
                let rhs = self.parse_rhs();
                comm = Some(Stmt::Assign {
                    lhs,
                    tok_pos: pos,
                    tok,
                    rhs: vec![rhs],
                });
            } else {
                if lhs.len() > 1 {
                    self.error_expected(lhs[0].pos(), "1 expression");
                }
                comm = Some(Stmt::Expr(Box::new(lhs.swap_remove(0))));
            }
        } else {
            self.expect(Token::Default);
        }
        let colon = self.expect(Token::Colon);
        let body = self.parse_stmt_list();
        Stmt::CommClause {
            case: pos,
            comm: comm.map(Box::new),
            colon,
            body,
        }
    }

    fn parse_select_stmt(&mut self) -> Stmt {
        let pos = self.expect(Token::Select);
        let lbrace = self.expect(Token::Lbrace);
        let mut list = Vec::new();
        while self.tok == Token::Case || self.tok == Token::Default {
            list.push(self.parse_comm_clause());
        }
        let rbrace = self.expect(Token::Rbrace);
        self.expect_semi();
        Stmt::Select {
            select: pos,
            body: BlockStmt {
                lbrace,
                list,
                rbrace,
            },
        }
    }

    fn parse_for_stmt(&mut self) -> Stmt {
        let pos = self.expect(Token::For);
        let (mut s1, mut s2, mut s3) = (None, None, None);
        let mut is_range = false;
        if self.tok != Token::Lbrace {
            let prev_lev = self.expr_lev;
            self.expr_lev = -1;
            if self.tok != Token::Semicolon {
                if self.tok == Token::Range {
                    let pos = self.pos;
                    self.next();
                    let x = self.parse_rhs();
                    s2 = Some(Stmt::Assign {
                        lhs: Vec::new(),
                        tok_pos: NO_POS,
                        tok: Token::Illegal,
                        rhs: vec![Expr::Unary {
                            op_pos: pos,
                            op: Token::Range,
                            x: Box::new(x),
                        }],
                    });
                    is_range = true;
                } else {
                    let (s, r) = self.parse_simple_stmt(SimpleMode::RangeOk);
                    s2 = Some(s);
                    is_range = r;
                }
            }
            if !is_range && self.tok == Token::Semicolon {
                self.next();
                s1 = s2.take();
                if self.tok != Token::Semicolon {
                    s2 = Some(self.parse_simple_stmt(SimpleMode::Basic).0);
                }
                self.expect_semi();
                if self.tok != Token::Lbrace {
                    s3 = Some(self.parse_simple_stmt(SimpleMode::Basic).0);
                }
            }
            self.expr_lev = prev_lev;
        }
        let body = self.parse_block_stmt();
        self.expect_semi();
        if is_range {
            let Some(Stmt::Assign {
                mut lhs,
                tok_pos,
                tok,
                mut rhs,
            }) = s2
            else {
                unreachable!("range clause is an assignment");
            };
            let (key, value) = match lhs.len() {
                0 => (None, None),
                1 => (lhs.pop(), None),
                2 => {
                    let v = lhs.pop();
                    (lhs.pop(), v)
                }
                _ => {
                    let p = lhs[lhs.len() - 1].pos();
                    self.error_expected(p, "at most 2 expressions");
                    return Stmt::Bad {
                        from: pos,
                        to: body.end(),
                    };
                }
            };
            let r = rhs.swap_remove(0);
            let range = r.pos();
            let Expr::Unary { x, .. } = r else {
                unreachable!("range clause is a unary range expression");
            };
            return Stmt::Range {
                for_pos: pos,
                key: key.map(Box::new),
                value: value.map(Box::new),
                tok_pos,
                tok,
                range,
                x,
                body,
            };
        }
        let cond = self.make_expr(s2, "boolean or range expression");
        Stmt::For {
            for_pos: pos,
            init: s1.map(Box::new),
            cond: cond.map(Box::new),
            post: s3.map(Box::new),
            body,
        }
    }

    fn parse_stmt(&mut self) -> Stmt {
        grow(|| {
            self.inc_nest_lev();
            let s = self.parse_stmt0();
            self.nest_lev -= 1;
            s
        })
    }

    fn parse_stmt0(&mut self) -> Stmt {
        match self.tok {
            Token::Const | Token::Type | Token::Var => {
                Stmt::Decl(Box::new(self.parse_decl(STMT_START)))
            }
            Token::Ident
            | Token::Int
            | Token::Float
            | Token::Imag
            | Token::Char
            | Token::String
            | Token::Func
            | Token::Lparen
            | Token::Lbrack
            | Token::Struct
            | Token::Map
            | Token::Chan
            | Token::Interface
            | Token::Add
            | Token::Sub
            | Token::Mul
            | Token::And
            | Token::Xor
            | Token::Arrow
            | Token::Not => {
                let (s, _) = self.parse_simple_stmt(SimpleMode::LabelOk);
                if !matches!(s, Stmt::Labeled { .. }) {
                    self.expect_semi();
                }
                s
            }
            Token::Go => self.parse_go_stmt(),
            Token::Defer => self.parse_defer_stmt(),
            Token::Return => self.parse_return_stmt(),
            Token::Break | Token::Continue | Token::Goto | Token::Fallthrough => {
                self.parse_branch_stmt(self.tok)
            }
            Token::Lbrace => {
                let s = Stmt::Block(self.parse_block_stmt());
                self.expect_semi();
                s
            }
            Token::If => self.parse_if_stmt(),
            Token::Switch => self.parse_switch_stmt(),
            Token::Select => self.parse_select_stmt(),
            Token::For => self.parse_for_stmt(),
            Token::Semicolon => {
                let s = Stmt::Empty {
                    semicolon: self.pos,
                    implicit: self.lit == "\n",
                };
                self.next();
                s
            }
            Token::Rbrace => Stmt::Empty {
                semicolon: self.pos,
                implicit: true,
            },
            _ => {
                let pos = self.pos;
                self.error_expected(pos, "statement");
                self.advance(STMT_START);
                Stmt::Bad {
                    from: pos,
                    to: self.pos,
                }
            }
        }
    }

    fn parse_import_spec(&mut self, doc: Cg) -> Spec {
        let ident = match self.tok {
            Token::Ident => Some(self.parse_ident()),
            Token::Period => {
                let i = Ident {
                    name_pos: self.pos,
                    name: ".".to_owned(),
                };
                self.next();
                Some(i)
            }
            _ => None,
        };
        let pos = self.pos;
        let mut end = self.pos;
        let mut path = String::new();
        if self.tok == Token::String {
            path.clone_from(&self.lit);
            end = self.end();
            self.next();
        } else if self.tok.is_literal() {
            self.error(pos, "import path must be a string");
            self.next();
        } else {
            self.error(pos, "missing import path");
            self.advance(EXPR_END);
        }
        let comment = self.expect_semi();
        Spec::Import {
            doc,
            name: ident,
            path: BasicLit {
                value_pos: pos,
                value_end: end,
                kind: Token::String,
                value: path,
            },
            comment,
            end_pos: NO_POS,
        }
    }

    fn parse_value_spec(&mut self, doc: Cg, keyword: Token) -> Spec {
        let idents = self.parse_ident_list();
        let mut typ = None;
        let mut values = Vec::new();
        if keyword == Token::Const {
            if !matches!(self.tok, Token::Eof | Token::Semicolon | Token::Rparen) {
                typ = self.try_ident_or_type();
                if self.tok == Token::Assign {
                    self.next();
                    values = self.parse_list(true);
                }
            }
        } else {
            if self.tok != Token::Assign {
                typ = Some(self.parse_type());
            }
            if self.tok == Token::Assign {
                self.next();
                values = self.parse_list(true);
            }
        }
        let comment = self.expect_semi();
        Spec::Value {
            doc,
            names: idents,
            typ,
            values,
            comment,
        }
    }

    fn parse_type_spec(&mut self, doc: Cg) -> Spec {
        let name = self.parse_ident();
        let mut type_params = None;
        let mut assign = NO_POS;
        let typ;
        if self.tok == Token::Lbrack {
            let lbrack = self.pos;
            self.next();
            if self.tok == Token::Ident {
                let mut x = Expr::Ident(self.parse_ident());
                if self.tok != Token::Lbrack {
                    self.expr_lev += 1;
                    let lhs = self.parse_primary_expr(Some(x));
                    x = self.parse_binary_expr(Some(lhs), token::LOWEST_PREC + 1);
                    self.expr_lev -= 1;
                }
                let (pname, ptype) = extract_name(x, self.tok == Token::Comma);
                match pname {
                    Some(pname) if ptype.is_some() || self.tok != Token::Rbrack => {
                        let list =
                            self.parse_parameter_list(Some(pname), ptype, Token::Rbrack, false);
                        let close_pos = self.expect(Token::Rbrack);
                        type_params = Some(FieldList {
                            opening: lbrack,
                            list,
                            closing: close_pos,
                        });
                        if self.tok == Token::Assign {
                            assign = self.pos;
                            self.next();
                        }
                        typ = self.parse_type();
                    }
                    Some(pname) => {
                        let x = ptype.unwrap_or(Expr::Ident(pname));
                        typ = self.parse_array_type(lbrack, Some(x));
                    }
                    None => {
                        typ = self.parse_array_type(lbrack, ptype);
                    }
                }
            } else {
                typ = self.parse_array_type(lbrack, None);
            }
        } else {
            if self.tok == Token::Assign {
                assign = self.pos;
                self.next();
            }
            typ = self.parse_type();
        }
        let comment = self.expect_semi();
        Spec::Type {
            doc,
            name,
            type_params,
            assign,
            typ,
            comment,
        }
    }

    fn parse_gen_decl(&mut self, keyword: Token) -> Decl {
        let doc = self.lead_comment;
        let pos = self.expect(keyword);
        let (mut lparen, mut rparen) = (NO_POS, NO_POS);
        let mut list = Vec::new();
        if self.tok == Token::Lparen {
            lparen = self.pos;
            self.next();
            while self.tok != Token::Rparen && self.tok != Token::Eof {
                let doc = self.lead_comment;
                list.push(self.parse_spec(keyword, doc));
            }
            rparen = self.expect(Token::Rparen);
            self.expect_semi();
        } else {
            list.push(self.parse_spec(keyword, None));
        }
        Decl::Gen {
            doc,
            tok_pos: pos,
            tok: keyword,
            lparen,
            specs: list,
            rparen,
        }
    }

    fn parse_spec(&mut self, keyword: Token, doc: Cg) -> Spec {
        match keyword {
            Token::Import => self.parse_import_spec(doc),
            Token::Type => self.parse_type_spec(doc),
            _ => self.parse_value_spec(doc, keyword),
        }
    }

    fn parse_func_decl(&mut self) -> Decl {
        let doc = self.lead_comment;
        let pos = self.expect(Token::Func);
        let mut recv = None;
        if self.tok == Token::Lparen {
            recv = self.parse_parameters(false);
        }
        let ident = self.parse_ident();
        let mut tparams = None;
        if self.tok == Token::Lbrack {
            tparams = self.parse_type_parameters();
        }
        let params = self.parse_parameters(false).unwrap_or_default();
        let results = self.parse_parameters(true);
        let mut body = None;
        match self.tok {
            Token::Lbrace => {
                body = Some(self.parse_body());
                self.expect_semi();
            }
            Token::Semicolon => {
                self.next();
                if self.tok == Token::Lbrace {
                    self.error(self.pos, "unexpected semicolon or newline before {");
                    body = Some(self.parse_body());
                    self.expect_semi();
                }
            }
            _ => {
                self.expect_semi();
            }
        }
        Decl::Func {
            doc,
            recv,
            name: ident,
            typ: FuncType {
                func: pos,
                type_params: tparams,
                params,
                results,
            },
            body,
        }
    }

    fn parse_decl(&mut self, sync: &[Token]) -> Decl {
        match self.tok {
            Token::Import | Token::Const | Token::Var | Token::Type => {
                self.parse_gen_decl(self.tok)
            }
            Token::Func => self.parse_func_decl(),
            _ => {
                let pos = self.pos;
                self.error_expected(pos, "declaration");
                self.advance(sync);
                Decl::Bad {
                    from: pos,
                    to: self.pos,
                }
            }
        }
    }

    fn parse_file(&mut self) -> Option<ast::File> {
        if !self.scanner.errors.0.is_empty() {
            return None;
        }
        let doc = self.lead_comment;
        let pos = self.expect(Token::Package);
        let ident = self.parse_ident();
        if ident.name == "_" && self.mode & DECLARATION_ERRORS != 0 {
            self.error(self.pos, "invalid package name _");
        }
        self.expect_semi();
        if !self.scanner.errors.0.is_empty() {
            return None;
        }
        let mut decls = Vec::new();
        if self.mode & PACKAGE_CLAUSE_ONLY == 0 {
            while self.tok == Token::Import {
                decls.push(self.parse_gen_decl(Token::Import));
            }
            if self.mode & IMPORTS_ONLY == 0 {
                let mut prev = Token::Import;
                while self.tok != Token::Eof {
                    if self.tok == Token::Import && prev != Token::Import {
                        self.error(self.pos, "imports must appear before other declarations");
                    }
                    prev = self.tok;
                    decls.push(self.parse_decl(DECL_START));
                }
            }
        }
        if self.bailed {
            return None;
        }
        Some(ast::File {
            doc,
            package: pos,
            name: ident,
            decls,
            end: self.scanner.file.pos(usize::MAX),
            comments: std::mem::take(&mut self.comments),
        })
    }
}

fn extract_name(x: Expr, force: bool) -> (Option<Ident>, Option<Expr>) {
    match x {
        Expr::Ident(i) => (Some(i), None),
        Expr::Binary {
            x: bx,
            op_pos,
            op: Token::Mul,
            y,
        } => {
            if let Expr::Ident(name) = &*bx
                && (force || is_type_elem(&y))
            {
                return (Some(name.clone()), Some(Expr::Star { star: op_pos, x: y }));
            }
            (
                None,
                Some(Expr::Binary {
                    x: bx,
                    op_pos,
                    op: Token::Mul,
                    y,
                }),
            )
        }
        Expr::Binary {
            x: bx,
            op_pos,
            op: Token::Or,
            y,
        } => {
            let f = force || is_type_elem(&y);
            let orig = Expr::Binary {
                x: bx.clone(),
                op_pos,
                op: Token::Or,
                y: y.clone(),
            };
            if let (Some(name), Some(lhs)) = extract_name(*bx, f) {
                return (
                    Some(name),
                    Some(Expr::Binary {
                        x: Box::new(lhs),
                        op_pos,
                        op: Token::Or,
                        y,
                    }),
                );
            }
            (None, Some(orig))
        }
        Expr::Call {
            fun,
            lparen,
            mut args,
            ellipsis,
            rparen,
        } => {
            if let Expr::Ident(name) = &*fun
                && args.len() == 1
                && ellipsis == NO_POS
                && (force || is_type_elem(&args[0]))
            {
                return (
                    Some(name.clone()),
                    Some(Expr::Paren {
                        lparen,
                        x: Box::new(args.swap_remove(0)),
                        rparen,
                    }),
                );
            }
            (
                None,
                Some(Expr::Call {
                    fun,
                    lparen,
                    args,
                    ellipsis,
                    rparen,
                }),
            )
        }
        x => (None, Some(x)),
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
        Expr::Binary { x, y, .. } => is_type_elem(x) || is_type_elem(y),
        Expr::Unary { op, .. } => *op == Token::Tilde,
        Expr::Paren { x, .. } => is_type_elem(x),
        _ => false,
    }
}

fn pack_index_expr(x: Expr, lbrack: Pos, mut exprs: Vec<Expr>, rbrack: Pos) -> Expr {
    if exprs.len() == 1 {
        return Expr::Index {
            x: Box::new(x),
            lbrack,
            index: Box::new(exprs.swap_remove(0)),
            rbrack,
        };
    }
    Expr::IndexList {
        x: Box::new(x),
        lbrack,
        indices: exprs,
        rbrack,
    }
}

#[cfg(test)]
mod tests {
    fn err(src: &str) -> String {
        match super::parse_expr(src) {
            Ok(_) => "ok".to_owned(),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn parse_expr_errors_like_go() {
        assert_eq!(err("struct{Aint;Bstring}"), "ok");
        assert_eq!(err("func(aint)string"), "ok");
        assert_eq!(err("func("), "1:6: expected ')', found 'EOF'");
        assert_eq!(err("struct{a int"), "1:13: expected '}', found 'EOF'");
        assert_eq!(err("<-chan<-chanint"), "1:7: expected channel type");
        assert_eq!(err("a+"), "1:3: expected operand, found 'EOF'");
    }
}
