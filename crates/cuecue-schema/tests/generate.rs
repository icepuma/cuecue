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
    Call(&'static str, Vec<M>),
    /// An open list with fixed elements and index patterns (`{[x, ...], [0]: T}`).
    PList(Vec<M>, Vec<(M, M)>),
    Func(&'static str),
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
        Literal::Bytes(_) => Kind::BYTES,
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
            M::Call(n, a) => {
                let mut v = vec![M::Func(n)];
                v.extend(a.iter().cloned());
                (Op::Call, v)
            }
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
            M::List(_) | M::PList(..) => Kind::LIST,
            M::Unary(_, Literal::Int(_) | Literal::Float(_)) => Kind::NUMBER,
            M::Lit(l) | M::Unary(_, l) => lit_kind(l),
            M::Doc(_, m) => m.incomplete_kind(),
            M::Call(..) | M::Func(_) => Kind::TOP,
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
        match self {
            M::Func(n) => Some((*n).to_owned()),
            _ => None,
        }
    }
    fn fields(&self) -> Vec<Field<Self>> {
        match self {
            M::Struct(f) => f
                .iter()
                .filter(|(n, ..)| *n != "...")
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
        match self {
            M::PList(_, p) => p.clone(),
            _ => Vec::new(),
        }
    }
    /// A `"..."` field in a mock struct stands for `...`.
    fn any_field(&self) -> Option<Self> {
        match self {
            M::Struct(f) if f.iter().any(|(n, ..)| *n == "...") => Some(M::Kind(Kind::TOP)),
            _ => None,
        }
    }
    fn list(&self) -> (Vec<Self>, Option<Self>) {
        match self {
            M::List(e) => (e.clone(), None),
            M::PList(e, _) => (e.clone(), Some(M::Kind(Kind::TOP))),
            _ => (Vec::new(), None),
        }
    }
    fn subsumes_int(&self) -> bool {
        matches!(self, M::Kind(Kind::INT | Kind::TOP))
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

fn match_n(n: M, schemas: Vec<M>) -> M {
    M::Call("matchN", vec![n, M::List(schemas)])
}

fn int_lit(n: &str) -> Literal {
    Literal::Int(n.to_owned())
}

/// `matchN` as written by Extract: oneOf, not, anyOf and allOf.
#[test]
fn matchn() {
    let one = || M::Lit(int_lit("1"));
    let at_least_one = || M::Unary(Op::GreaterEqual, int_lit("1"));
    let boolean = || M::Kind(Kind::BOOL);
    let doc = |d, m| M::Doc(d, Box::new(m));
    let root = doc(
        "matchN patterns generated by Extract\nThese test the reverse transformation in Generate",
        M::Struct(vec![
            (
                "oneOfTest",
                O,
                doc(
                    "matchN(1, [...]) -> oneOf",
                    match_n(
                        one(),
                        vec![int(), string(), M::Unary(Op::Greater, int_lit("5"))],
                    ),
                ),
            ),
            (
                "notTest",
                O,
                doc(
                    "matchN(0, [x]) -> not",
                    match_n(M::Lit(int_lit("0")), vec![int()]),
                ),
            ),
            (
                "anyOfTest",
                O,
                doc(
                    "matchN(>=1, [...]) -> anyOf",
                    match_n(at_least_one(), vec![int(), string(), boolean()]),
                ),
            ),
            (
                "allOfTest",
                O,
                doc(
                    "matchN(N, [...]) where N == len -> allOf",
                    match_n(
                        M::Lit(int_lit("3")),
                        vec![
                            int(),
                            M::Unary(Op::Greater, int_lit("5")),
                            M::Unary(Op::Less, int_lit("100")),
                        ],
                    ),
                ),
            ),
            (
                "singleOneOf",
                O,
                doc("Edge cases", match_n(one(), vec![string()])),
            ),
            (
                "singleNot",
                O,
                match_n(M::Lit(int_lit("0")), vec![boolean()]),
            ),
            ("singleAnyOf", O, match_n(at_least_one(), vec![int()])),
            ("singleAllOf", O, match_n(one(), vec![int()])),
            (
                "complexOneOf",
                O,
                doc(
                    "Combined with other constraints",
                    M::And(vec![
                        match_n(
                            one(),
                            vec![
                                M::And(vec![int(), M::Unary(Op::Greater, int_lit("0"))]),
                                M::And(vec![
                                    string(),
                                    M::Unary(Op::RegexMatch, Literal::String("^[a-z]+$".into())),
                                ]),
                                boolean(),
                            ],
                        ),
                        M::Unary(Op::NotEqual, Literal::Null),
                    ]),
                ),
            ),
            (
                "complexAnyOf",
                O,
                M::And(vec![
                    match_n(at_least_one(), vec![int(), string()]),
                    M::Unary(Op::NotEqual, int_lit("5")),
                ]),
            ),
        ]),
    );
    check("matchn.txtar", Vec::new(), &root, Version::Draft2020_12);
}

/// `matchIf` as written by Extract: if/then/else with `_` branches left out.
#[test]
fn matchif() {
    let req = |name: &'static str, m: M| {
        M::Struct(vec![
            (name, FieldKind::Required, m),
            ("...", O, M::Kind(Kind::TOP)),
        ])
    };
    let num = || M::Kind(Kind::NUMBER);
    let top = || M::Kind(Kind::TOP);
    let doc = |d, m| M::Doc(d, Box::new(m));
    let match_if = |c, t, e| M::Call("matchIf", vec![c, t, e]);
    let root = doc(
        "matchIf patterns generated by Extract\nThese test the reverse transformation in Generate",
        M::Struct(vec![
            (
                "basicIfThenElse",
                O,
                doc(
                    "Basic if/then/else",
                    match_if(req("a", num()), req("b", num()), req("c", string())),
                ),
            ),
            (
                "ifThenOnly",
                O,
                doc(
                    "If/then only (else is _)",
                    match_if(req("x", int()), req("y", int()), top()),
                ),
            ),
            (
                "ifOnly",
                O,
                doc(
                    "If only (both then and else are _)",
                    match_if(req("foo", string()), top(), top()),
                ),
            ),
        ]),
    );
    check("matchif.txtar", Vec::new(), &root, Version::Draft2020_12);
}

/// Index patterns of open lists become `prefixItems` and `items`.
#[test]
fn list_index_patterns() {
    let idx = |n: &str| M::Lit(int_lit(n));
    let from = |op, n: &str| M::Unary(op, int_lit(n));
    let root = M::Struct(vec![
        (
            "gappy",
            O,
            M::PList(vec![], vec![(from(Op::Greater, "1"), int())]),
        ),
        ("intIndexed", O, M::PList(vec![], vec![(int(), int())])),
        (
            "partialTuple",
            O,
            M::PList(vec![], vec![(idx("0"), string()), (idx("1"), int())]),
        ),
        (
            "partialTupleTail",
            O,
            M::PList(
                vec![],
                vec![(idx("0"), string()), (from(Op::GreaterEqual, "1"), int())],
            ),
        ),
        (
            "requiredPrefix",
            O,
            M::PList(
                vec![string()],
                vec![
                    (idx("1"), int()),
                    (from(Op::GreaterEqual, "2"), M::Kind(Kind::BOOL)),
                ],
            ),
        ),
    ]);
    let got = generate::generate(&root, &GenerateConfig::default()).unwrap();
    let want = r#"{
	$schema: "https://json-schema.org/draft/2020-12/schema"
	type:    "object"
	properties: {
		gappy: {
			type: "array"
			items: type: "integer"
			prefixItems: [true, true]
		}
		intIndexed: {
			type: "array"
			items: type: "integer"
		}
		partialTuple: {
			type:        "array"
			prefixItems: [{type: "string"}, {type: "integer"}]
		}
		partialTupleTail: {
			type: "array"
			items: type: "integer"
			prefixItems: [{type: "string"}]
		}
		requiredPrefix: {
			type: "array"
			items: type: "boolean"
			prefixItems: [{type: "string"}, {type: "integer"}]
			minItems:    1
		}
	}
}"#;
    assert_eq!(got.trim_end(), want);
}
