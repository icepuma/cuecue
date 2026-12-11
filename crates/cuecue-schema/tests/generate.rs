//! JSON Schema generation against Go CUE v0.18.0's `encoding/jsonschema/testdata/generate`
//! goldens. The evaluator does not expose value introspection yet, so each `test.cue` is
//! modelled here by hand as a [`SchemaValue`] mock (see the comment above each model).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::cell::RefCell;

use cuecue_schema::generate::{
    self, Field, FieldKind, GenerateConfig, Kind, Literal, Op, SchemaValue,
};
use cuecue_schema::jsonschema::{CuePath, Selector, Version};

#[derive(Clone, Debug)]
enum M {
    Root,
    Kind(Kind),
    Lit(Literal),
    Or(Vec<M>),
    And(Vec<M>),
    Ref(&'static str),
    Struct(Vec<(&'static str, FieldKind, M)>),
    List(Vec<M>),
    Unary(Op, Literal),
    Doc(&'static str, Box<M>),
}

thread_local! {
    static DEFS: RefCell<Vec<(&'static str, M)>> = const { RefCell::new(Vec::new()) };
}

fn def(name: &str) -> M {
    DEFS.with(|d| {
        d.borrow()
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, m)| m.clone())
            .unwrap()
    })
}

fn lit_kind(l: &Literal) -> Kind {
    match l {
        Literal::Null => Kind::NULL,
        Literal::Bool(_) => Kind::BOOL,
        Literal::Int(_) => Kind::INT,
        Literal::Float(_) => Kind::FLOAT,
        Literal::String(_) => Kind::STRING,
        Literal::List(_) => Kind::LIST,
        Literal::Struct(_) => Kind::STRUCT,
    }
}

impl SchemaValue for M {
    fn expr(&self) -> (Op, Vec<Self>) {
        match self {
            M::Or(a) => (Op::Or, a.clone()),
            M::And(a) => (Op::And, a.clone()),
            M::Unary(op, l) => (*op, vec![M::Lit(l.clone())]),
            M::Doc(_, m) => m.expr(),
            _ => (Op::None, Vec::new()),
        }
    }
    fn reference(&self) -> Option<(Self, CuePath)> {
        match self {
            M::Ref(n) => Some((M::Root, CuePath(vec![Selector::Def(format!("#{n}"))]))),
            M::Doc(_, m) => m.reference(),
            _ => None,
        }
    }
    fn lookup(&self, path: &CuePath) -> Option<Self> {
        match path.0.last() {
            Some(Selector::Def(n)) => Some(def(n.trim_start_matches('#'))),
            _ => None,
        }
    }
    fn kind(&self) -> Kind {
        match self {
            M::Lit(l) => lit_kind(l),
            M::Struct(_) => Kind::STRUCT,
            M::Ref(n) => def(n).kind(),
            M::Doc(_, m) => m.kind(),
            _ => Kind::BOTTOM,
        }
    }
    fn incomplete_kind(&self) -> Kind {
        match self {
            M::Root | M::Struct(_) => Kind::STRUCT,
            M::Kind(k) => *k,
            M::Or(a) => Kind(a.iter().fold(0, |k, m| k | m.incomplete_kind().0)),
            M::And(a) => Kind(a.iter().fold(Kind::TOP.0, |k, m| k & m.incomplete_kind().0)),
            M::Ref(n) => def(n).incomplete_kind(),
            M::List(_) => Kind::LIST,
            M::Unary(_, Literal::Int(_) | Literal::Float(_)) => Kind::NUMBER,
            M::Lit(l) | M::Unary(_, l) => lit_kind(l),
            M::Doc(_, m) => m.incomplete_kind(),
        }
    }
    fn literal(&self) -> Option<Literal> {
        match self {
            M::Lit(l) => Some(l.clone()),
            M::Doc(_, m) => m.literal(),
            _ => None,
        }
    }
    fn func_name(&self) -> Option<String> {
        None
    }
    fn fields(&self) -> Vec<Field<Self>> {
        match self {
            M::Struct(f) => f
                .iter()
                .map(|(n, k, v)| Field {
                    name: (*n).to_owned(),
                    kind: *k,
                    value: v.clone(),
                })
                .collect(),
            M::Doc(_, m) => m.fields(),
            _ => Vec::new(),
        }
    }
    fn patterns(&self) -> Vec<(Self, Self)> {
        Vec::new()
    }
    fn any_field(&self) -> Option<Self> {
        None
    }
    fn list(&self) -> (Vec<Self>, Option<Self>) {
        match self {
            M::List(e) => (e.clone(), None),
            _ => (Vec::new(), None),
        }
    }
    fn is_closed(&self) -> bool {
        false
    }
    fn is_closed_recursively(&self) -> bool {
        false
    }
    fn is_fully_concrete(&self) -> bool {
        matches!(self, M::Lit(_))
    }
    fn doc(&self) -> Vec<String> {
        match self {
            M::Doc(d, _) => vec![(*d).to_owned()],
            _ => Vec::new(),
        }
    }
}

use FieldKind::Optional as O;

fn int() -> M {
    M::Kind(Kind::INT)
}
fn string() -> M {
    M::Kind(Kind::STRING)
}
fn null() -> M {
    M::Lit(Literal::Null)
}

fn check(file: &str, defs: Vec<(&'static str, M)>, root: &M, version: Version) {
    DEFS.with(|d| *d.borrow_mut() = defs);
    let archive = common::archives("generate")
        .into_iter()
        .find(|a| a.0 == file)
        .unwrap();
    let want = common::section(&archive.2, "out/generate-v3/schema").unwrap();
    let mut cfg = GenerateConfig::default();
    cfg.version = version;
    let got = generate::generate(root, &cfg).unwrap();
    assert_eq!(got.trim_end(), want.trim_end(), "{file}");
}

/// `t1?: int`, ..., `t8?: null` in a package.
#[test]
fn basic() {
    let root = M::Struct(vec![
        ("t1", O, int()),
        ("t2", O, M::Kind(Kind::FLOAT)),
        ("t3", O, M::Kind(Kind::NUMBER)),
        ("t4", O, string()),
        ("t5", O, M::Kind(Kind::BOOL)),
        ("t6", O, M::Or(vec![string(), int()])),
        ("t7", O, M::Kind(Kind::BYTES)),
        ("t8", O, null()),
    ]);
    check("basic.txtar", Vec::new(), &root, Version::Draft2020_12);
}

/// Definitions referenced from optional fields, closed recursively.
#[test]
fn closedness() {
    let defs = vec![
        ("Disj", M::Or(vec![int(), M::Struct(vec![("a", O, int())])])),
        (
            "Simple",
            M::Struct(vec![("a", O, int()), ("b", O, string())]),
        ),
        (
            "NestedDisj",
            M::Struct(vec![(
                "x",
                O,
                M::Or(vec![string(), M::Struct(vec![("y", O, int())])]),
            )]),
        ),
        (
            "TwoStructDisj",
            M::Or(vec![
                M::Struct(vec![("a", O, int())]),
                M::Struct(vec![("b", O, string())]),
            ]),
        ),
    ];
    let root = M::Struct(vec![
        ("t01", O, M::Ref("Disj")),
        ("t02", O, M::Ref("Simple")),
        ("t03", O, M::Ref("NestedDisj")),
        ("t04", O, M::Ref("TwoStructDisj")),
    ]);
    check("closedness.txtar", defs, &root, Version::Draft2020_12);
}

/// The `OpenAPI` 3.0 dialect: `#Foo`, `#Score` and `root`.
#[test]
fn dialect_openapi() {
    let int_lit = |n: &str| Literal::Int(n.into());
    let foo = M::Struct(vec![
        ("name", O, string()),
        (
            "age",
            O,
            M::And(vec![
                int(),
                M::Unary(Op::Greater, int_lit("0")),
                M::Unary(Op::Less, int_lit("150")),
            ]),
        ),
        (
            "kind",
            O,
            M::Unary(Op::Equal, Literal::String("widget".into())),
        ),
        ("nick", O, M::Or(vec![string(), null()])),
        ("either", O, M::Or(vec![int(), string()])),
        ("maybe", O, M::Or(vec![int(), string(), null()])),
        ("pair", O, M::List(vec![string(), int()])),
        (
            "sharedNull1",
            O,
            M::Doc(
                "A bug in development was triggered by the following.\nLeft in to check for regressions.",
                Box::new(M::Or(vec![null(), string()])),
            ),
        ),
        ("sharedNull2", O, M::Or(vec![null(), string()])),
    ]);
    let defs = vec![("Foo", foo), ("Score", int())];
    let root = M::Struct(vec![
        ("foo", O, M::Ref("Foo")),
        (
            "score",
            O,
            M::And(vec![M::Ref("Score"), M::Unary(Op::Greater, int_lit("0"))]),
        ),
        ("fooOpt", O, M::Or(vec![M::Ref("Foo"), null()])),
    ]);
    check("dialect_openapi.txtar", defs, &root, Version::OpenApi);
}
