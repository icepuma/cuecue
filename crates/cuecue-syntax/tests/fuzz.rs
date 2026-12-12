//! Randomized robustness: arbitrary input must never panic, and the AST must stay well formed.
//! Set `CUECUE_FUZZ_ITERS` to run longer.

use cuecue_syntax::lexer::tokenize;
use cuecue_syntax::literal::{unquote, unquote_interpolation};
use cuecue_syntax::{ExprKind, FileId, ParseOptions, RelPos, parse_file, parse_file_with};

/// xorshift64*: deterministic, dependency free.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap_or(0)
    }
}

const VOCAB: &[&str] = &[
    "a",
    "#B",
    "_c",
    "_#d",
    "$e",
    "__f",
    "if",
    "for",
    "in",
    "let",
    "try",
    "else",
    "otherwise",
    "fallback",
    "func",
    "null",
    "true",
    "false",
    "_|_",
    "0",
    "1.5",
    "0x1F",
    "1Ki",
    ".5e3",
    "0o7",
    "0b1",
    "\"s\"",
    "'b'",
    "#\"r\"#",
    "\"\"\"\n x\n \"\"\"",
    "\"a\\(",
    "\\(",
    ")\"",
    "\"",
    "'''\n",
    "#",
    "##\"",
    "@a(",
    "@b(x)",
    "(",
    ")",
    "[",
    "]",
    "{",
    "}",
    "#{",
    "#[",
    ",",
    ":",
    "=",
    "?",
    "!",
    "~",
    "...",
    ".",
    "+",
    "-",
    "*",
    "/",
    "&",
    "|",
    "&&",
    "||",
    "==",
    "!=",
    "<",
    "<=",
    ">",
    ">=",
    "=~",
    "!~",
    "->",
    "<-",
    ";",
    "\n",
    "\n\n",
    " ",
    "\t",
    "// c\n",
    "%",
    "\u{FEFF}",
    "\0",
    "\u{201C}",
    "é",
    "@version(v0.17.0)\n",
    "@experiment(try,functions,openlists)\n",
    "package p\n",
    "import \"x\"\n",
    "import (",
    "\r\n",
];

fn check(src: &str) {
    let _ = tokenize(src, FileId(1));
    let r = parse_file(src, FileId(1));
    let ast = &r.ast;
    let len = u32::try_from(src.len()).unwrap_or(u32::MAX);
    for i in 0..ast.expr_count() {
        let e = ast[cuecue_syntax::ExprId(u32::try_from(i).unwrap_or(0))];
        assert!(
            e.span.start <= e.span.end && e.span.end <= len,
            "{src:?}: {e:?}"
        );
        let _ = RelPos::of(src, e.span.start);
        match e.kind {
            ExprKind::String => {
                let _ = unquote(e.span.text(src));
            }
            ExprKind::Interpolation { segments, .. } => {
                let _ = unquote_interpolation(src, &ast[segments]);
            }
            _ => {}
        }
    }
    for d in &r.diagnostics {
        assert!(d.span.end <= len, "{src:?}: {d:?}");
    }
    for g in ast.comments() {
        assert!(g.span.end <= len);
    }
    // Go-style node comments: same diagnostics, never a panic.
    let opts = ParseOptions::default().with_node_comments();
    let r2 = parse_file_with(src, FileId(1), &opts);
    assert_eq!(r.diagnostics, r2.diagnostics, "{src:?}");
}

fn iters(default: usize) -> usize {
    std::env::var("CUECUE_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[test]
fn token_soup() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..iters(100_000) {
        let n = rng.below(40);
        let src: String = (0..n).map(|_| VOCAB[rng.below(VOCAB.len())]).collect();
        check(&src);
    }
}

#[test]
fn random_bytes() {
    let mut rng = Rng(42);
    for _ in 0..iters(50_000) {
        let n = rng.below(64);
        let bytes: Vec<u8> = (0..n)
            .map(|_| {
                // Bias towards ASCII punctuation, where the interesting syntax is.
                if rng.below(4) == 0 {
                    u8::try_from(rng.below(256)).unwrap_or(0)
                } else {
                    let alphabet = b" \n\t\"'#\\()[]{}:,.=?!~@_|&*<>-+/aZ019";
                    alphabet[rng.below(alphabet.len())]
                }
            })
            .collect();
        check(&String::from_utf8_lossy(&bytes));
    }
}

#[test]
fn mutated_corpus() {
    let data = include_str!("data/upstream.txtar");
    let cases: Vec<&str> = data.split("\n-- ").skip(1).collect();
    let mut rng = Rng(7);
    for _ in 0..iters(20_000) {
        let mut src = cases[rng.below(cases.len())].to_owned();
        for _ in 0..=rng.below(3) {
            let mut p = rng.below(src.len() + 1);
            while !src.is_char_boundary(p) {
                p -= 1;
            }
            match rng.below(3) {
                0 => src.insert_str(p, VOCAB[rng.below(VOCAB.len())]),
                1 => {
                    let mut q = (p + 1 + rng.below(8)).min(src.len());
                    while !src.is_char_boundary(q) {
                        q -= 1;
                    }
                    src.replace_range(p..q, "");
                }
                _ => src.truncate(p),
            }
        }
        check(&src);
    }
}
