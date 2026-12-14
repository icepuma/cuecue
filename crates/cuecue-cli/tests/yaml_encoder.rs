//! Exact CLI output for both YAML encoders.
#[path = "support/stdin.rs"]
mod stdin;
use std::io;
use std::process::Output;
use stdin::run_with_experiment;

fn encode(bin: &str, input: &str, experiment: &str) -> io::Result<Output> {
    run_with_experiment(bin, &["export", "--out", "yaml", "-"], input, experiment)
}

fn compare(input: &str, valid: bool) -> io::Result<()> {
    compare_with(input, valid, "yamlgoccy")
}

fn compare_with(input: &str, valid: bool, experiment: &str) -> io::Result<()> {
    let go = encode("cue", input, experiment)?;
    assert_eq!(go.status.success(), valid, "{input}: {go:?}");
    assert_eq!(
        encode(env!("CARGO_BIN_EXE_cuecue"), input, experiment)?,
        go,
        "{experiment} {input}"
    );
    Ok(())
}

#[test]
fn preview_yaml_scalar_styles_and_tags() -> io::Result<()> {
    for input in [
        r#"items: ["", "a#b", "a- b", "a:b", ":abc", "?", "? value", "<<", "a\\b", "...tail", "---text", "😀", "😀\t", "\uFEFFdata", "\u0000", "\u001b", "\u0085", "\u2029"]"#,
        r#"items: ["0o+1", "0b-1", "0X1F", "1e9999", "1.0", "yaml", "123_45", "2020-01-01", "1Gi"]"#,
        r#"items: ["true ", "null ", "~ ", "yes ", " false ", ".Inf ", "+.Inf ", ".nan ", "1 ", "08 ", "1e2 ", "1.0e2 ", "1_000 ", "0xFF ", "++1.2"]"#,
        r#"items: ["0XFFFFFFFFFFFFFFFFF", "0xfffffffffffffffff", "0X1F", "0xffffffffffffffff ", "0x10000000000000000 ", "-9223372036854775808 ", "-9223372036854775809 "]"#,
        r#""true ": 1, "1 ": 2, "0XFFFFFFFFFFFFFFFFF": 3"#,
        r#"a: "\n"
b: "\n\n"
c: "\nfirst\nsecond\n"
d: " leading\nline"
e: "line \nbreak"
f: "hello\nworld\n\n"
g: "😀\ntext"
h: "text\r\ntext"
i: "x\n\ty""#,
        r"a: 'abc'
b: 'a\nb'
c: ''
d: '\xff\n'
e: ['x']",
        r#"a: 1 @yaml(,tag="!!str")
b: "true" @yaml(,tag="!!str")
c: [1,2] @yaml(,tag="!!seq")
d: {} @yaml(,tag="!!map")
e: "abc" @yaml(,tag="tag:yaml.org,2002:bool")
foo: "bar" @yaml(,tag="!a b!c")
bar: "baz" @yaml(,tag="tag:example.org,2022:foo [a] %20")
baz: "v" @yaml(,tag="!<tag:yaml.org,2002:str>")"#,
        r##"{"a\nb":3,"#a":"foo","abc#":"bar","é":"𦀙"}"##,
        r#"items: [1,[2,3],{a:1,b:[3,{}]},{"a":"\nb"}]"#,
    ] {
        compare(input, true)?;
    }
    Ok(())
}

#[test]
fn preview_yaml_implicit_keys_count_rendered_characters() -> io::Result<()> {
    for key in ["é".repeat(1024), "é".repeat(1025), "#".repeat(1023)] {
        compare(&format!(r#""{key}": "a\nb""#), true)?;
    }
    Ok(())
}

#[test]
fn preview_yaml_tag_validation() -> io::Result<()> {
    for tag in ["abc", "!!", "!<broken", "!<>", "!<!>", "1http:bad"] {
        compare(&format!(r#"a: 1 @yaml(,tag="{tag}")"#), false)?;
    }
    for tag in ["https://example.test/a%40b", "!", "!<tag:yaml.org,2002:>"] {
        compare(&format!(r#"a: 1 @yaml(,tag="{tag}")"#), true)?;
    }
    Ok(())
}

#[test]
fn yaml_list_literal_sources() -> io::Result<()> {
    for input in [
        "a:[1e_2, 1.2e_2, 1e+_2, 1.e_2, 1E-_2, 1E_2, 1._0, 1_0.0_2E+0_1, 1._2e1, .5e_2]",
        "a:[0x_1e, 0o_17, 0b_11, 0X11]",
        "a:[0x1f, 0o23, 0b11, 1_000, 1e3, 1.00, 1K, 1Mi, 1.5000, .5, -0xFF, -1.00, +3, 1.]",
        "a:0x1f\nb:1e3\nc:1.00\nd:1K\ne:1Mi",
        "a: [\"a\\nb\", \"\"\"\nhello\n\"\"\", 'abc', '\\xff', \"a\\n\" + \"b\"]",
        "x:'abc'\na:[x, 'abc', 'a'+'bc', '\\x41', 'é', '\\xff']",
        "x:0x10\na:[x, 0x10+0, (0x10), *0x10|int, 0x10 & int]",
        "x:[0x10, .5]\na:x\nb: x[0]\nc: [x[0],x[1]]",
        "a: [0x10] & [int]",
        "a:[for i in [1,2] {0x10}]",
        "a:[-1e3,+1e3, -.5, +.5, (1e3), -(1e3), -0., -0xFF, 0xA_B, 1_0e1,1.5K]",
        "a:[0x10] & [16]\nb:[16] & [0x10]",
        "a: *[0x1f] | [int]\nb:[\"a\\nb\"] & [string]",
        "a: [0x1f, 0x20]\nb: [for x in a {x}]",
        "a: [0x1f, 0x20]\nb: a[1:]",
        "import \"math\"\na: math.Sqrt(4)\nb: [math.Sqrt(4), 1.0+1, 1.0/1,1./1, 2/1,2.0E1,1e3]",
        "a:[1_0.0,1_0E1,1_0.,.5_0,1.2K,0xF_F,1K]",
        "a:[\"a\\nb\", \"\"\"\nhello\n\"\"\", #\"raw\"#, #\"\"\"\nraw\n\"\"\"#, #\"a\\#nb\"#]",
        "a: [0x10, .5, \"a\\nb\"]\nb:a[2]\nc:[a[2]]\nd: [a[0], a[1], a[2]]",
        "a:[0x10, .5]\nb:[a[0]+0, a[1]*1, a[0],a[1]]",
        "a: [0x10, .5]\nb: a & [int,float]\nc: a & [int,0.50]",
        "a: [1.50, 0x10, .5] & [1.5, 16, 0.50]",
        "a: [0x10, .5]\nb:a[0]\nc:b\nd:c\ne:[c,d]",
        "a:[-1.0, -0.5e2, -0., -0.0, -1.0e1, -1E3, -0e3, -1_0e1]",
        "a:[*0xFF|int]",
        "a: *{b:[0x10] @yaml(,tag=\"!first\")} | {b:[int]}",
        "a: [{v:1 @yaml(,tag=\"!T\")}, {f:[\"a\\nb\"]}]",
    ] {
        for experiment in ["yamlgoccy", "yamlgoccy=false"] {
            compare_with(input, true, experiment)?;
        }
    }
    Ok(())
}
