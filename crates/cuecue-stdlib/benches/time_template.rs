//! Hot paths of `time` and `text/template`: layout formatting/parsing and template execution.

use std::collections::BTreeMap;

use cuecue_stdlib::template::{self, Data};
use cuecue_stdlib::time;
use divan::black_box;

fn main() {
    divan::main();
}

const VALUE: &str = "2021-07-04T09:08:07.000600+05:45";

#[divan::bench(args = [time::RFC3339_NANO, time::RUBY_DATE, "Monday, January _2 2006 3:04:05.000 PM"])]
fn format(layout: &str) -> String {
    time::format_string(black_box(layout), black_box(VALUE)).unwrap_or_default()
}

#[divan::bench]
fn parse_rfc3339() -> String {
    time::parse(time::RFC3339_NANO, black_box(VALUE)).unwrap_or_default()
}

fn data() -> Data {
    let items = (0..20)
        .map(|i| {
            let mut m = BTreeMap::new();
            m.insert("name".to_string(), Data::String(format!("item{i}")));
            m.insert("n".to_string(), Data::Int(i));
            Data::Map(m)
        })
        .collect();
    let mut root = BTreeMap::new();
    root.insert("title".to_string(), Data::String("Report".into()));
    root.insert("items".to_string(), Data::List(items));
    Data::Map(root)
}

#[divan::bench]
fn execute(b: divan::Bencher) {
    let d = data();
    let t = "# {{.title}}\n{{range $i, $e := .items}}{{if gt $e.n 10}}{{printf \"%3d %-8s|\" $i $e.name}}{{else}}{{$e.name | html}}{{end}}\n{{end}}";
    b.bench(|| template::execute(black_box(t), black_box(&d)));
}
