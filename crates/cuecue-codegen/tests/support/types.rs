//! Rust types deriving `CueSchema`, shared by the derive and round-trip tests.

#![allow(
    clippy::unwrap_used,
    clippy::struct_field_names,
    clippy::too_many_lines,
    unreachable_pub,
    dead_code
)]

use std::collections::{BTreeMap, HashMap};

use cuecue_codegen::{CueSchema, Definitions};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// A user account.
#[derive(Clone, Serialize, Deserialize, CueSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct User {
    /// Login name,
    /// lower case.
    #[cue(regex = "^[a-z]+$")]
    pub user_name: String,
    #[cue(min = 13, max = 150)]
    pub age: u8,
    pub email: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    pub role: Role,
    #[serde(skip)]
    pub secret: String,
    pub scores: BTreeMap<String, f64>,
    #[serde(rename = "type")]
    pub kind: char,
    #[serde(default = "default_level")]
    pub level: i32,
    #[cue(default = r#""en""#, expr = r#"!="""#)]
    pub lang: String,
}

fn default_level() -> i32 {
    3
}

#[derive(Clone, Serialize, Deserialize, CueSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Admin,
    PowerUser,
    Guest,
}

/// Externally tagged.
#[derive(Serialize, Deserialize, CueSchema)]
pub enum Shape {
    Empty,
    Circle { radius: f64 },
    Rect(f64, f64),
    Named(String),
}

#[derive(Serialize, Deserialize, CueSchema)]
#[serde(tag = "type")]
pub enum Event {
    Start,
    Click { x: i32, y: i32 },
    Key(KeyData),
}

#[derive(Serialize, Deserialize, CueSchema)]
#[serde(deny_unknown_fields)]
pub struct KeyData {
    pub code: u16,
}

#[derive(Serialize, Deserialize, CueSchema)]
#[serde(tag = "t", content = "c", deny_unknown_fields)]
pub enum Msg {
    Ping,
    Text(String),
    Move { dx: i8 },
}

#[derive(Serialize, Deserialize, CueSchema)]
#[serde(untagged)]
pub enum Num {
    Nothing,
    Int(i64),
    Pair(i32, i32),
    Obj { v: bool },
}

#[derive(Serialize, Deserialize, CueSchema)]
pub struct Id(pub u64);

#[derive(Serialize, Deserialize, CueSchema)]
pub struct Point(pub i32, pub i32);

#[derive(Serialize, Deserialize, CueSchema)]
pub struct Marker;

#[derive(Serialize, Deserialize, CueSchema)]
#[serde(transparent)]
pub struct Meters(pub f32);

/// A recursive generic tree.
#[derive(Serialize, Deserialize, CueSchema)]
pub struct Tree<T> {
    pub value: T,
    pub children: Vec<Tree<T>>,
    pub next: Option<Box<Tree<T>>>,
}

#[derive(Serialize, Deserialize, CueSchema)]
pub struct Page<T: Clone> {
    pub items: Vec<T>,
    pub total: usize,
}

#[derive(Serialize, Deserialize, CueSchema)]
#[serde(deny_unknown_fields)]
pub struct Base {
    pub id: Id,
    pub created: String,
}

#[derive(Serialize, Deserialize, CueSchema)]
pub struct Doc {
    #[serde(flatten)]
    pub base: Base,
    pub title: String,
}

#[derive(Serialize, Deserialize, CueSchema)]
pub struct Labels {
    pub name: String,
    #[serde(flatten)]
    pub rest: HashMap<String, u32>,
}

#[derive(Serialize, Deserialize, CueSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub port: u16,
    pub host: String,
    pub debug: Option<bool>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            port: 8080,
            host: "localhost".into(),
            debug: None,
        }
    }
}

#[derive(Serialize, Deserialize, CueSchema)]
#[serde(tag = "kind", rename = "widget")]
pub struct Widget {
    pub r#type: (u8, String),
    pub grid: [[i16; 2]; 2],
    pub big: i128,
    pub small: Box<isize>,
    #[cue(type = "number")]
    pub any_number: serde_json::Value,
    pub anything: serde_json::Value,
    pub unit: (),
}

/// Every definition the test types need, in one file.
pub fn all_schemas() -> String {
    let mut d = Definitions::default();
    User::cue_type(&mut d);
    Shape::cue_type(&mut d);
    Event::cue_type(&mut d);
    Msg::cue_type(&mut d);
    Num::cue_type(&mut d);
    Point::cue_type(&mut d);
    Marker::cue_type(&mut d);
    Tree::<i32>::cue_type(&mut d);
    Page::<User>::cue_type(&mut d);
    Doc::cue_type(&mut d);
    Labels::cue_type(&mut d);
    Config::cue_type(&mut d);
    Widget::cue_type(&mut d);
    cuecue_format::format_source(&d.to_cue(), &cuecue_format::FormatOptions::default()).unwrap()
}

fn user() -> User {
    User {
        user_name: "ada".into(),
        age: 36,
        email: None,
        tags: vec!["x".into()],
        nickname: None,
        role: Role::PowerUser,
        secret: "s".into(),
        scores: [("math".to_owned(), 1.5)].into(),
        kind: 'é',
        level: 1,
        lang: "de".into(),
    }
}

/// (definition, value, valid?)
pub fn samples() -> Vec<(&'static str, serde_json::Value, bool)> {
    let tree = Tree {
        value: 1,
        children: vec![Tree {
            value: 2,
            children: vec![],
            next: None,
        }],
        next: Some(Box::new(Tree {
            value: 3,
            children: vec![],
            next: None,
        })),
    };
    let j = |v: &dyn erased::Ser| v.json();
    vec![
        ("#User", j(&user()), true),
        (
            "#User",
            json!({"userName": "ada", "age": 36, "role": "guest", "scores": {}, "type": "x", "lang": "x"}),
            true,
        ),
        (
            "#User",
            json!({"userName": "Ada", "age": 36, "role": "guest", "scores": {}, "type": "x", "lang": "x"}),
            false,
        ),
        (
            "#User",
            json!({"userName": "ada", "age": 200, "role": "guest", "scores": {}, "type": "x", "lang": "x"}),
            false,
        ),
        (
            "#User",
            json!({"userName": "ada", "age": 36, "role": "guest", "scores": {}, "type": "xy", "lang": "x"}),
            false,
        ),
        (
            "#User",
            json!({"userName": "ada", "age": 36, "role": "guest", "scores": {}, "type": "x", "lang": "x", "extra": 1}),
            false,
        ),
        (
            "#User",
            json!({"userName": "ada", "age": 36, "role": "root", "scores": {}, "type": "x", "lang": "x"}),
            false,
        ),
        ("#Shape", j(&Shape::Empty), true),
        ("#Shape", j(&Shape::Circle { radius: 1.5 }), true),
        ("#Shape", j(&Shape::Rect(1.0, 2.0)), true),
        ("#Shape", j(&Shape::Named("n".into())), true),
        ("#Shape", json!({"Circle": {"radius": "big"}}), false),
        ("#Event", j(&Event::Start), true),
        ("#Event", j(&Event::Click { x: 1, y: -2 }), true),
        ("#Event", j(&Event::Key(KeyData { code: 13 })), true),
        ("#Event", json!({"type": "Key", "code": 13, "x": 1}), false),
        ("#Msg", j(&Msg::Ping), true),
        ("#Msg", j(&Msg::Text("hi".into())), true),
        ("#Msg", j(&Msg::Move { dx: -3 }), true),
        ("#Msg", json!({"t": "Move", "c": {"dx": 300}}), false),
        ("#Num", j(&Num::Nothing), true),
        ("#Num", j(&Num::Int(7)), true),
        ("#Num", j(&Num::Pair(1, 2)), true),
        ("#Num", j(&Num::Obj { v: true }), true),
        ("#Num", json!("str"), false),
        ("#Point", j(&Point(1, 2)), true),
        ("#Marker", j(&Marker), true),
        ("#Tree_int32", j(&tree), true),
        (
            "#Page_User",
            j(&Page {
                items: vec![user()],
                total: 1,
            }),
            true,
        ),
        (
            "#Doc",
            j(&Doc {
                base: Base {
                    id: Id(1),
                    created: "now".into(),
                },
                title: "t".into(),
            }),
            true,
        ),
        (
            "#Doc",
            json!({"id": 1, "created": "now", "title": "t", "other": 1}),
            true,
        ),
        (
            "#Labels",
            j(&Labels {
                name: "n".into(),
                rest: [("a".to_owned(), 1)].into(),
            }),
            true,
        ),
        ("#Labels", json!({"name": "n", "a": "x"}), false),
        ("#Config", j(&Config::default()), true),
        ("#Config", json!({}), true),
        ("#Config", json!({"port": 70000}), false),
        (
            "#widget",
            j(&Widget {
                r#type: (1, "a".into()),
                grid: [[1, 2], [3, 4]],
                big: i128::MAX,
                small: Box::new(-1),
                any_number: json!(1.5),
                anything: json!({"x": [1]}),
                unit: (),
            }),
            true,
        ),
    ]
}

/// Object-safe `Serialize` for the sample table.
mod erased {
    pub trait Ser {
        fn json(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Ser for T {
        fn json(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap()
        }
    }
}
