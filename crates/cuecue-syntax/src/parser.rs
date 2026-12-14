//! Recursive-descent parser, a port of `cuelang.org/go/cue/parser` (v0.18.0).
//!
//! Function names follow the Go parser so the two can be compared side by side. Differences:
//! comments are attached afterwards (see `comments`); like Go, parsing stops after 11 errors. Nesting
//! limits are Go's ([`MAX_NEST`], [`MAX_CHAIN`]); deep recursion runs on a grown stack, as Go's
//! goroutine stacks grow.

use crate::ast::{
    Arg, Ast, Clause, Decl, Expr, ExprId, ExprKind, Ident, NodeKey, NodeKind, Param, Symbol,
};
use crate::lexer::{Scanner, Token, TokenKind as T};
use crate::version::{self, Experiments};
use crate::{Diagnostic, FileId, SourceMap, Span};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Go's `maxNestLevel`: the deepest expression nesting the parser accepts.
pub(crate) const MAX_NEST: u32 = 10_000;
/// Go's `maxChainLevel`: the deepest nesting of syntax built iteratively (chained fields,
/// binary expressions, selectors, indexes and calls).
pub(crate) const MAX_CHAIN: u32 = 100_000;
/// Like Go: give up at the next error once this many (deduplicated) errors are recorded.
const MAX_ERRORS: usize = 11;
/// Hard cap on error reports, deduplicated or not, as a termination guarantee.
const MAX_ERROR_CALLS: u32 = 10_000;

/// Source of a diagnostic, including position details that the byte span cannot express.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiagnosticOrigin {
    /// The scanner reported an absolute byte offset before producing a token.
    Scanner,
    /// A newline comma can have the same offset as the following EOF token.
    InsertedComma,
    /// A scanned token, possibly preceded by an explicit comma.
    Token { has_comma: bool },
    /// Experiment selection failed. The parser wraps the joined errors.
    Experiments(String),
}

/// The result of [`parse_file`].
#[derive(Debug)]
#[non_exhaustive]
pub struct ParseResult {
    /// The (best-effort, if there are diagnostics) syntax tree.
    pub ast: Ast,
    /// Syntax errors, in source order of detection. Empty iff the file is valid CUE.
    pub diagnostics: Vec<Diagnostic>,
    /// One entry for each item in [`Self::diagnostics`], in the same order.
    pub diagnostic_origins: Vec<DiagnosticOrigin>,
    /// Whether the parse was given up (Go's parser panics out: too many errors, or nesting
    /// too deep), after which Go's `ParseFile` returns an empty file.
    pub aborted: bool,
}

impl ParseResult {
    pub fn is_ok(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Options for [`parse_file_with`].
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
#[allow(clippy::struct_excessive_bools)] // independent switches, as Go's parser modes
pub struct ParseOptions {
    /// The language version (e.g. `"v0.17.0"`) applying to files without a `@version`
    /// attribute; `None` means the latest, v0.18.0.
    pub version: Option<String>,
    /// Also record Go's comment attachment to every node, for [`crate::Ast::node_comments`]
    /// (what a formatter needs). Off by default: it costs time on files with comments.
    pub node_comments: bool,
    /// Print a trace of the parsed productions and tokens to stdout, like Go's `parser.Trace`
    /// mode (what `CUE_DEBUG=parsertrace=1` turns on in `cue`).
    pub trace: bool,
    /// Where to stop parsing; the result has nothing after it, and only errors up to there.
    pub stop: Stop,
    /// Accept the function syntax whatever the file's experiments: for CUE text a program
    /// generated, whose tree Go builds directly, with no experiment to gate it.
    pub functions: bool,
}

/// How much of a file to parse (Go's `parser.PackageClauseOnly` and `parser.ImportsOnly`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stop {
    /// The whole file.
    #[default]
    End,
    /// Up to the import declarations (`ImportsOnly`).
    AfterImports,
    /// Up to the package clause (`PackageClauseOnly`).
    AfterPackageClause,
}

impl ParseOptions {
    #[must_use]
    pub fn with_version(mut self, v: impl Into<String>) -> Self {
        self.version = Some(v.into());
        self
    }

    /// Sets [`ParseOptions::node_comments`].
    #[must_use]
    pub fn with_node_comments(mut self) -> Self {
        self.node_comments = true;
        self
    }

    /// Sets [`ParseOptions::trace`].
    #[must_use]
    pub fn with_trace(mut self) -> Self {
        self.trace = true;
        self
    }

    /// Stops after the package clause, like Go's `parser.PackageClauseOnly`.
    #[must_use]
    pub fn with_package_clause_only(mut self) -> Self {
        self.stop = Stop::AfterPackageClause;
        self
    }

    /// Stops after the import declarations, like Go's `parser.ImportsOnly`.
    #[must_use]
    pub fn with_imports_only(mut self) -> Self {
        self.stop = Stop::AfterImports;
        self
    }

    /// Sets [`ParseOptions::functions`].
    #[must_use]
    pub fn with_functions(mut self) -> Self {
        self.functions = true;
        self
    }
}

/// Parses a CUE file with default options.
pub fn parse_file(src: &str, file: FileId) -> ParseResult {
    parse_file_with(src, file, &ParseOptions::default())
}

/// Parses a CUE file.
pub fn parse_file_with(src: &str, file: FileId, opts: &ParseOptions) -> ParseResult {
    parse(src, file, opts, &[], Parser::parse_file)
}

/// Parse source bytes. Valid UTF-8 returns the source text and the same tree and diagnostics as
/// [`parse_file_with`], including when the file contains syntax errors.
///
/// # Errors
/// Malformed UTF-8 returns diagnostics with offsets in the original byte stream.
/// A tree for the decoded text would have spans that do not index the input.
pub fn parse_file_bytes_with<'a>(
    src: &'a [u8],
    file: FileId,
    opts: &ParseOptions,
) -> Result<(&'a str, ParseResult), Vec<Diagnostic>> {
    let invalid_start = match std::str::from_utf8(src) {
        Ok(text) => return Ok((text, parse_file_with(text, file, opts))),
        Err(err) => err.valid_up_to(),
    };
    if matches!(src, [0xff, 0xfe, ..] | [0xfe, 0xff, ..]) {
        return Err(vec![Diagnostic {
            file,
            span: Span::default(),
            message: "illegal UTF-8 encoding (got UTF-16)".into(),
        }]);
    }
    // Like Go's utf8.DecodeRune, advance one byte on error. Report each
    // invalid byte when the scanner reads it so syntax errors on the same
    // line and errors in strings or comments retain their usual priority.
    let mut text = String::with_capacity(src.len());
    let mut invalid = Vec::new();
    for chunk in src.utf8_chunks() {
        text.push_str(chunk.valid());
        for _ in chunk.invalid() {
            invalid.push(text.len());
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }
    let mut errors = parse(&text, file, opts, &invalid, Parser::parse_file).diagnostics;
    if errors.is_empty() {
        // A partial parse may stop before the first malformed byte.
        let pos = u32::try_from(invalid_start).unwrap_or(u32::MAX);
        errors.push(Diagnostic {
            file,
            span: Span::new(pos, pos),
            message: "illegal UTF-8 encoding".into(),
        });
    }
    let original = |offset: u32| {
        let count = invalid.partition_point(|&i| i + 3 <= offset as usize);
        // Each replacement encodes one byte in three bytes.
        offset - u32::try_from(2 * count).unwrap_or(u32::MAX)
    };
    for d in &mut errors {
        d.span = Span::new(original(d.span.start), original(d.span.end));
    }
    Err(errors)
}

/// Parse one expression, as in Go's `parser.ParseExpr`. The file contains
/// a single [`Decl::Embed`] on success. Explicit trailing commas are errors.
pub fn parse_expr(src: &str, file: FileId) -> ParseResult {
    parse(src, file, &ParseOptions::default(), &[], |p| {
        if !p.set_experiments() {
            return;
        }
        let expr = p.parse_rhs();
        if p.tok.is_inserted_comma() {
            p.next();
        }
        p.expect(T::Eof);
        p.ast.file.decls = p.single_decl(Decl::Embed(expr));
    })
}

fn parse<'a>(
    src: &'a str,
    file: FileId,
    opts: &ParseOptions,
    invalid_utf8: &'a [usize],
    run: impl FnOnce(&mut Parser<'a>),
) -> ParseResult {
    if u32::try_from(src.len()).is_err() {
        return ParseResult {
            ast: Ast::default(),
            diagnostics: vec![Diagnostic {
                file,
                span: Span::default(),
                message: "file too large (max 4 GiB)".into(),
            }],
            diagnostic_origins: vec![DiagnosticOrigin::Scanner],
            aborted: false,
        };
    }
    let mut p = Parser::new(src, file, opts, invalid_utf8);
    if p.tok.kind != T::Eof && p.diags.is_empty() {
        p.ast.file_start = p.pos();
    }
    run(&mut p);
    if let Some(t) = p.cmt.take() {
        t.finish(&mut p.ast);
    }
    // Go's `ParseFile` resolves the identifiers of what it parsed, reporting through the
    // parser's error function; giving up there keeps the file.
    let aborted = p.bail;
    if !aborted {
        for (pos, msg) in crate::scope::resolve_errors(&p.ast, src) {
            p.errf(pos, msg);
        }
    }
    comments::attach(&mut p.ast, src, &p.comments);
    ParseResult {
        ast: p.ast,
        diagnostics: p.diags,
        diagnostic_origins: p.origins,
        aborted,
    }
}

#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut buf = [0u8; 8];
            buf[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(buf));
        }
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(u64::from(i));
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

fn is_def(name: &str) -> bool {
    name.starts_with('#') || name.starts_with("_#")
}

#[allow(clippy::struct_excessive_bools)]
struct Parser<'a> {
    src: &'a str,
    file: FileId,
    scanner: Scanner<'a>,
    tok: Token,
    peeked: Option<Token>,
    prev_end: u32,

    ast: Ast,
    interner: FxMap<&'a str, Symbol>,
    diags: Vec<Diagnostic>,
    origins: Vec<DiagnosticOrigin>,
    comments: Vec<Span>,
    /// Go-style comment attachment, if requested and the file may have comments.
    cmt: Option<Box<comments::Tracker>>,
    line_map: Option<SourceMap>,
    last_err_line: Option<u32>,
    err_calls: u32,
    bail: bool,

    closers: Vec<T>,
    nest: u32,
    chain: u32,
    no_func_syntax_before: u32,

    exp: Experiments,
    /// Effective language version; empty means latest.
    version: String,
    cfg_version: String,
    /// [`ParseOptions::functions`].
    cfg_functions: bool,
    exp_list: Vec<&'a str>,
    file_version: Option<String>,
    version_attr: Option<Span>,
    file_attrs: u32,

    scratch_decls: Vec<Decl>,
    scratch_ids: Vec<ExprId>,
    scratch_clauses: Vec<Clause>,
    scratch_args: Vec<Arg>,
    scratch_params: Vec<Param>,
    scratch_spans: Vec<Span>,

    /// Go's `trace` and `indent`: see [`ParseOptions::trace`].
    trace: bool,
    stop: Stop,
    indent: usize,
    /// While tracing, the token to print in place of `tok` at the next `next0` (Go prints the
    /// `)` that ends an interpolated expression, not the resumed string segment).
    trace_as: Option<Token>,
    /// The position and depth at [`Parser::stop`].
    trace_stop: (u32, usize),
}

/// Go's `defer un(trace(p, name))` around a parse function's body.
macro_rules! traced {
    ($self:ident, $name:literal, $body:expr) => {{
        let trace = $self.trace;
        if trace {
            $self.trace_open($name);
        }
        let r = $body;
        if trace {
            $self.trace_close();
        }
        r
    }};
}

macro_rules! commit {
    ($self:ident, $scratch:ident, $arena:ident, $base:expr) => {{
        let start = $self.ast.$arena.len();
        $self.ast.$arena.extend($self.$scratch.drain($base..));
        #[allow(clippy::cast_possible_truncation)]
        Slice::new(start as u32, ($self.ast.$arena.len() - start) as u32)
    }};
}

mod comments;
mod decl;
mod expr;
pub(crate) use expr::grow;
mod file;
mod func;
#[cfg(test)]
mod tests;

impl<'a> Parser<'a> {
    fn new(src: &'a str, file: FileId, opts: &ParseOptions, invalid_utf8: &'a [usize]) -> Self {
        let cfg_version = opts.version.clone().unwrap_or_default();
        let mut p = Self {
            src,
            file,
            scanner: Scanner::with_invalid_utf8(src, file, invalid_utf8),
            tok: Token {
                kind: T::Illegal,
                span: Span::default(),
            },
            peeked: None,
            prev_end: 0,
            ast: Ast::default(),
            interner: FxMap::default(),
            diags: Vec::new(),
            origins: Vec::new(),
            comments: Vec::new(),
            cmt: (opts.node_comments && src.contains("//"))
                .then(|| Box::new(comments::Tracker::new(src))),
            line_map: None,
            last_err_line: None,
            err_calls: 0,
            bail: false,
            closers: Vec::new(),
            nest: 0,
            chain: 0,
            no_func_syntax_before: 0,
            exp: Experiments::new(&cfg_version, &[]).unwrap_or_default(),
            version: cfg_version.clone(),
            cfg_version,
            cfg_functions: opts.functions,
            exp_list: Vec::new(),
            file_version: None,
            version_attr: None,
            file_attrs: 0,
            scratch_decls: Vec::new(),
            scratch_ids: Vec::new(),
            scratch_clauses: Vec::new(),
            scratch_args: Vec::new(),
            scratch_params: Vec::new(),
            scratch_spans: Vec::new(),
            trace: opts.trace,
            stop: opts.stop,
            indent: 0,
            trace_as: None,
            trace_stop: (0, 0),
        };
        p.ast.exprs.reserve(src.len() / 8);
        p.next();
        p
    }

    // ------------------------------------------------------------------
    // Errors

    fn errf(&mut self, pos: u32, msg: impl Into<String>) {
        let origin = if pos == self.pos() && self.tok.is_inserted_comma() {
            DiagnosticOrigin::InsertedComma
        } else {
            // next() skips comments but preserves the previous token's end.
            let has_comma = pos == self.pos()
                && self.prev_end > 0
                && self.src.as_bytes().get(self.prev_end as usize - 1) == Some(&b',');
            DiagnosticOrigin::Token { has_comma }
        };
        self.report(pos, msg, origin);
    }

    fn report(&mut self, pos: u32, msg: impl Into<String>, origin: DiagnosticOrigin) {
        if self.bail {
            return;
        }
        self.err_calls += 1;
        if self.err_calls > MAX_ERROR_CALLS {
            self.stop();
            return;
        }
        let map = self
            .line_map
            .get_or_insert_with(|| SourceMap::new(self.src));
        let line = map.line_col(pos).line;
        if self.last_err_line == Some(line) {
            return; // discard - likely a spurious error
        }
        if self.diags.len() >= MAX_ERRORS {
            self.stop(); // Go panics out of the parse: "too many errors"
            return;
        }
        self.last_err_line = Some(line);
        self.origins.push(origin);
        self.diags.push(Diagnostic {
            file: self.file,
            span: Span::new(pos, pos),
            message: msg.into(),
        });
    }

    /// Go's panic out of the parse: from here on every token reads as EOF. A trace ends as Go's
    /// deferred `un` calls end it: closing what is open, at the current position.
    fn stop(&mut self) {
        if !self.bail {
            self.bail = true;
            self.trace_stop = (self.pos(), self.indent);
        }
    }

    fn pos(&self) -> u32 {
        self.tok.span.start
    }

    fn lit(&self) -> &'a str {
        self.tok.span.text(self.src)
    }

    fn error_expected(&mut self, pos: u32, obj: &str) {
        if pos != self.pos() {
            self.errf(pos, format!("expected {obj}"));
            return;
        }
        let msg = if self.tok.is_inserted_comma() {
            format!("expected {obj}, found newline")
        } else if self.tok.kind.is_literal() {
            format!("expected {obj}, found '{}' {}", self.tok.kind, self.lit())
        } else {
            format!("expected {obj}, found '{}'", self.tok.kind)
        };
        self.errf(pos, msg);
    }

    // ------------------------------------------------------------------
    // Tokens

    fn scan(&mut self) -> Token {
        let t = self.scanner.scan();
        if self.scanner.has_errors() {
            for d in self.scanner.take_errors() {
                self.report(d.span.start, d.message, DiagnosticOrigin::Scanner);
            }
        }
        t
    }

    fn eof_token(&self) -> Token {
        #[allow(clippy::cast_possible_truncation)]
        let n = self.src.len() as u32;
        Token {
            kind: T::Eof,
            span: Span::new(n, n),
        }
    }

    /// Go's `printTrace`: the current position, indentation dots, then `msg`.
    #[cold]
    #[inline(never)]
    fn print_trace(&mut self, msg: &str) {
        use std::io::Write;
        const DOTS: &str = ". . . . . . . . . . . . . . . . . . . . . . . . . . . . . . . . ";
        let pos = if self.bail {
            self.trace_stop.0
        } else {
            self.pos()
        };
        let map = self
            .line_map
            .get_or_insert_with(|| SourceMap::new(self.src));
        let lc = map.line_col(pos);
        let mut out = format!("{:5}:{:3}: ", lc.line, lc.col);
        let mut i = 2 * self.indent;
        while i > DOTS.len() {
            out.push_str(DOTS);
            i -= DOTS.len();
        }
        out.push_str(&DOTS[..i]);
        out.push_str(msg);
        out.push('\n');
        let _ = std::io::stdout().lock().write_all(out.as_bytes());
    }

    /// Go's `trace`.
    #[cold]
    #[inline(never)]
    fn trace_open(&mut self, name: &str) {
        if !self.bail {
            self.print_trace(&format!("{name} ("));
        }
        self.indent += 1;
    }

    /// Go's `un`.
    #[cold]
    #[inline(never)]
    fn trace_close(&mut self) {
        self.indent -= 1;
        if !self.bail || self.indent < self.trace_stop.1 {
            self.print_trace(")");
        }
    }

    /// The token printing at the start of Go's `next0`.
    #[cold]
    #[inline(never)]
    fn trace_token(&mut self) {
        if self.tok.kind == T::Illegal && self.tok.span == Span::default() {
            return; // like Go, not the initial (unset) token
        }
        if self.bail {
            return;
        }
        let tok = self.trace_as.take().unwrap_or(self.tok);
        let k = tok.kind;
        let msg = if k.is_literal() {
            format!("{k} {}", tok.span.text(self.src))
        } else if k.is_operator() || k.is_keyword() {
            format!("\"{k}\"")
        } else {
            k.to_string()
        };
        let saved = std::mem::replace(&mut self.tok, tok);
        self.print_trace(&msg);
        self.tok = saved;
    }

    fn next0(&mut self) {
        if self.trace {
            self.trace_token();
        }
        if self.bail {
            self.tok = self.eof_token();
            return;
        }
        self.tok = match self.peeked.take() {
            Some(t) => t,
            None => self.scan(),
        };
        if self.bail {
            self.tok = self.eof_token();
        }
    }

    fn next(&mut self) {
        if self.tok.kind != T::Comma || !self.tok.span.is_empty() {
            self.prev_end = self.tok.span.end;
        }
        if let Some(t) = self.cmt.take() {
            self.next_tracked(t);
            return;
        }
        self.next0();
        while self.tok.kind == T::Comment {
            self.comments.push(self.tok.span);
            self.next0();
        }
    }

    /// Scans one token of lookahead (comments included, like Go).
    fn peek(&mut self) -> Token {
        if let Some(t) = self.peeked {
            return t;
        }
        let t = if self.bail {
            self.eof_token()
        } else {
            self.scan()
        };
        self.peeked = Some(t);
        t
    }

    fn expect(&mut self, tok: T) -> Option<u32> {
        let pos = self.pos();
        let ok = self.tok.kind == tok;
        if !ok {
            self.error_expected(pos, &format!("'{tok}'"));
        }
        self.next();
        ok.then_some(pos)
    }

    fn expect_closing(&mut self, tok: T, context: &str) -> Option<u32> {
        if self.tok.kind != tok && self.tok.is_inserted_comma() {
            self.errf(
                self.pos(),
                format!("missing ',' before newline in {context}"),
            );
            self.next();
        }
        self.expect(tok)
    }

    fn expect_comma(&mut self) {
        match self.tok.kind {
            T::Comma => self.next(),
            T::RParen | T::RBrace | T::Eof => {}
            _ => {
                self.error_expected(self.pos(), "','");
                self.sync_expr();
            }
        }
    }

    fn at_comma(&mut self, context: &str, follow: &[T]) -> bool {
        if self.tok.kind == T::Comma {
            return true;
        }
        if follow.contains(&self.tok.kind) {
            return false;
        }
        self.errf(self.pos(), format!("missing ',' in {context}"));
        true
    }

    /// Go's `syncExpr`. Its progress check at a comma compares against `syncPos`, which starts
    /// as `token.NoPos`; `NoPos` sorts after every valid position, so the check never passes,
    /// `syncPos` is never set, and Go skips to the end of the file. So do we.
    fn sync_expr(&mut self) {
        while self.tok.kind != T::Eof {
            self.next();
        }
    }

    fn at_closer(&self) -> bool {
        self.closers.last() == Some(&self.tok.kind)
    }

    // ------------------------------------------------------------------
    // Arena helpers

    fn alloc(&mut self, kind: ExprKind, span: Span) -> ExprId {
        #[allow(clippy::cast_possible_truncation)]
        let id = ExprId(self.ast.exprs.len() as u32);
        self.ast.exprs.push(Expr { kind, span });
        id
    }

    /// Allocates a node spanning from `start` to the end of the last consumed token.
    fn node(&mut self, kind: ExprKind, start: u32) -> ExprId {
        let end = self.prev_end.max(start);
        self.alloc(kind, Span::new(start, end))
    }

    fn kind(&self, id: ExprId) -> ExprKind {
        self.ast[id].kind
    }

    fn span_of(&self, id: ExprId) -> Span {
        self.ast[id].span
    }

    fn intern(&mut self, s: &'a str) -> Symbol {
        if let Some(&sym) = self.interner.get(s) {
            return sym;
        }
        #[allow(clippy::cast_possible_truncation)]
        let sym = Symbol(self.ast.symbols.len() as u32);
        self.ast.symbols.push(s.into());
        self.interner.insert(s, sym);
        sym
    }

    fn ident_expr(&mut self, id: Ident) -> ExprId {
        self.alloc(ExprKind::Ident(id.name), id.span)
    }

    fn name(&self, sym: Symbol) -> &str {
        self.ast.name(sym)
    }

    // ------------------------------------------------------------------
    // Identifiers

    fn parse_ident(&mut self) -> Ident {
        let c = self.c_open();
        let span = self.tok.span;
        let lit = self.lit();
        let id = if self.expect(T::Ident).is_some() {
            Ident {
                name: self.intern(lit),
                span,
            }
        } else {
            Ident {
                name: self.intern("_"),
                span: Span::new(span.start, span.start),
            }
        };
        self.c_close(c, Some(NodeKey::new(NodeKind::Expr, id.span)));
        id
    }

    fn check_decl_ident(&mut self, id: Ident) {
        if self.name(id.name).starts_with("__") {
            self.errf(id.span.start, "identifiers starting with '__' are reserved");
        }
    }

    fn parse_ident_decl(&mut self) -> Ident {
        let id = self.parse_ident();
        self.check_decl_ident(id);
        id
    }

    fn parse_key_ident(&mut self) -> Ident {
        let c = self.c_open();
        let span = self.tok.span;
        let name = self.intern(self.tok.kind.as_str());
        self.next();
        self.c_close(c, Some(NodeKey::new(NodeKind::Expr, span)));
        Ident { name, span }
    }

    /// An identifier named after keyword `tok` at `pos` (already consumed).
    fn keyword_ident(&mut self, tok: T, pos: u32) -> ExprId {
        let name = self.intern(tok.as_str());
        #[allow(clippy::cast_possible_truncation)]
        let span = Span::new(pos, pos + tok.as_str().len() as u32);
        self.alloc(ExprKind::Ident(name), span)
    }

    // ------------------------------------------------------------------
    // Expressions

    fn version_at_least(&self, v: &str) -> bool {
        self.version.is_empty() || version::compare(&self.version, v).is_ge()
    }

    // ------------------------------------------------------------------
    // Declarations
}
