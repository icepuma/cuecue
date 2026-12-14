//! Exercise the wire protocol with the CLI binary, including forwarded sessions.
#![allow(clippy::unwrap_used)]
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn send(mut out: impl Write, mut msg: Value) {
    msg["jsonrpc"] = json!("2.0");
    let body = msg.to_string();
    write!(out, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
}

fn receive(input: &mut impl BufRead) -> Value {
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    let n = line
        .trim()
        .strip_prefix("Content-Length: ")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    line.clear();
    input.read_line(&mut line).unwrap();
    assert_eq!(line, "\r\n");
    let mut body = vec![0; n];
    input.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn edit(line: u32, start: u32, end: u32, text: &str) -> Value {
    json!({"range":{"start":{"line":line,"character":start},
        "end":{"line":line,"character":end}},"newText":text})
}

fn server() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cuecue"));
    command
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    command
}

fn editor(args: &[&str]) {
    let mut child = server().args(args).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    send(
        &mut input,
        json!({"method":"initialize","params":{},"id":"init"}),
    );
    let init = receive(&mut output);
    assert_eq!(init["id"], "init");
    assert_eq!(
        init["result"]["capabilities"]["textDocumentSync"]["change"],
        2
    );
    send(&mut input, json!({"method":"initialized","params":{}}));
    let uri = "file:///example.cue";
    let doc = json!({"uri":uri,"version":1,"text":"a:1\nb:a\ns:\"🌍\"\n"});
    send(
        &mut input,
        json!({"method":"textDocument/didOpen","params":{"textDocument":doc}}),
    );
    assert_eq!(receive(&mut output)["params"]["diagnostics"], json!([]));
    let pos = json!({"line":1,"character":2});
    for method in [
        "definition",
        "references",
        "rename",
        "hover",
        "documentSymbol",
        "formatting",
        "completion",
    ] {
        send(
            &mut input,
            json!({"method":format!("textDocument/{method}"),"id":method,"params":{"textDocument":{"uri":uri},"position":pos,"newName":"x"}}),
        );
        let reply = receive(&mut output);
        let result = &reply["result"];
        match method {
            "definition" => {
                assert_eq!(result[0]["range"]["start"], json!({"line":0,"character":0}));
            }
            "references" => assert_eq!(result[0]["range"]["start"], pos),
            "rename" => assert_eq!(result["changes"][uri].as_array().unwrap().len(), 2),
            "hover" => assert_eq!(result["contents"]["value"], "Unified with: `1`"),
            "completion" => {
                assert_eq!(result["isIncomplete"], false);
                assert_eq!(result["items"].as_array().unwrap().len(), 3);
            }
            "formatting" => assert_eq!(
                result,
                &json!([edit(0, 2, 2, " "), edit(1, 2, 2, " "), edit(2, 2, 2, " ")])
            ),
            _ => assert_eq!(result.as_array().unwrap().len(), 3),
        }
    }
    send(
        &mut input,
        json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"range":{"start":{"line":2,"character":5},"end":{"line":2,"character":6}},"text":""}]}}),
    );
    let changed = receive(&mut output);
    assert_eq!(changed["params"]["version"], 2);
    assert_eq!(
        changed["params"]["diagnostics"][0]["range"]["start"]["line"],
        2
    );
    send(&mut input, json!({"method":"shutdown","id":9}));
    assert_eq!(
        receive(&mut output),
        json!({"jsonrpc":"2.0","id":9,"result":null})
    );
    send(input, json!({"method":"exit"}));
    assert!(child.wait().unwrap().success());
}

#[test]
fn stdio() {
    editor(&[]);
}

#[cfg(unix)]
#[test]
fn automatic_daemon() {
    editor(&[
        "serve",
        "--remote",
        &format!("auto;test-{}", std::process::id()),
        "--remote-listen-timeout=200ms",
    ]);
}

fn module_session(dir: &std::path::Path, messages: &[Value]) -> Vec<Value> {
    session(dir, messages, &json!({}))
}

fn session(dir: &std::path::Path, messages: &[Value], action_support: &Value) -> Vec<Value> {
    exchange(
        dir,
        messages,
        &json!({"capabilities":{
            "workspace":{"workspaceEdit":{"documentChanges":true}},
            "textDocument":{"rename":{"prepareSupport":true},"codeAction":action_support}
        }}),
    )
}

fn exchange(dir: &std::path::Path, messages: &[Value], initialize: &Value) -> Vec<Value> {
    let mut child = server().current_dir(dir).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    send(
        &mut input,
        json!({"method":"initialize","id":"init","params":initialize}),
    );
    send(&mut input, json!({"method":"initialized","params":{}}));
    for message in messages {
        send(&mut input, message.clone());
    }
    send(&mut input, json!({"method":"shutdown","id":"stop"}));
    send(input, json!({"method":"exit"}));
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let mut bytes = output.stdout.as_slice();
    let mut replies = Vec::new();
    while !bytes.is_empty() {
        let reply = receive(&mut bytes);
        assert!(reply.get("error").is_none(), "{reply}");
        if reply["method"] == "textDocument/publishDiagnostics" {
            assert_eq!(reply["params"]["diagnostics"], json!([]), "{reply}");
        } else {
            replies.push(reply);
        }
    }
    replies
}

fn open(uri: &str, text: &str, version: i32) -> Value {
    json!({"method":"textDocument/didOpen",
        "params":{"textDocument":{"uri":uri,"languageId":"cue","version":version,"text":text}}})
}

fn request(id: &str, method: &str, uri: &str, line: u32, character: u32) -> Value {
    json!({
        "id":id,"method":format!("textDocument/{method}"),"params":{"textDocument":{"uri":uri},
        "position":{"line":line,"character":character},"context":{"includeDeclaration":true},"newName":"socket"}})
}

#[test]
fn completion_during_edits() {
    let dir = std::env::temp_dir().join(format!("cuecue-completion-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let uri = &format!("file://{}/a.cue", dir.display());
    let mut child = server().current_dir(&dir).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    send(
        &mut input,
        json!({"method":"initialize","params":{"capabilities":{}},"id":"init"}),
    );
    assert_eq!(receive(&mut output)["id"], "init");
    send(&mut input, json!({"method":"initialized","params":{}}));
    send(&mut input, open(uri, "x: 1\n", 1));

    // The marker is the cursor. A field and a variable can have the same label
    // but different edits when the identifier could also start a declaration.
    let var = |name| (name, 6, name);
    let field = |name| (name, 5, name);
    let outer = vec![var("x"), var("y")];
    let nested = vec![var("a"), var("x"), var("y"), var("z")];
    let cases = [
        ("y: |", 3, outer.clone()),
        ("y: f|", 3, outer.clone()),
        ("y: x + |", 7, outer),
        ("y: [x, |", 7, vec![field("x"), field("y")]),
        ("y: (|)", 4, vec![field("x"), field("y")]),
        (
            "y: {foo:1} & {f|}",
            14,
            vec![("foo", 5, "foo: "), var("x"), var("y")],
        ),
        ("y: {foo:1} & {f|: 2}", 14, vec![field("f"), field("foo")]),
        (
            "y: [for k,v in [x] {v|}]",
            20,
            vec![var("k"), var("v"), var("x"), var("y")],
        ),
        ("y: [{z:1}][0].|", 14, vec![var("z")]),
        ("y: {foo:1, self.|}", 16, vec![var("foo")]),
        ("y: x @foo(|)", 10, vec![]),
        ("y: {z:2, a: |", 12, nested.clone()),
        ("y: {z:2, a: | }", 12, nested.clone()),
        ("y: {z:2, a: foo|bar}", 12, nested),
        ("y: {z:2, a: |}", 12, vec![]),
        ("y: {z:2, |}", 9, vec![var("x"), var("y"), field("z")]),
        (
            "y: {z:2, f|}",
            9,
            vec![var("x"), var("y"), ("z", 5, "z: "), var("z")],
        ),
        ("|", 0, vec![field("x")]),
        ("// com|ment", 6, vec![field("x")]),
        ("y: \"he|llo\"", 6, vec![]),
        ("y: tr|ue", 5, vec![]),
        ("y: 1|2", 4, vec![]),
    ];
    for (i, (source, start, expected)) in cases.into_iter().enumerate() {
        let at = u32::try_from(source.find('|').unwrap()).unwrap();
        let text = format!("x: 1\n{}", source.replace('|', ""));
        send(
            &mut input,
            json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri":uri,"version":i+2},"contentChanges":[{"text":text}]}}),
        );
        send(&mut input, request(source, "completion", uri, 1, at));
        let reply = loop {
            let msg = receive(&mut output);
            if msg["method"] != "textDocument/publishDiagnostics" {
                break msg;
            }
        };
        assert_eq!(reply["id"], source);
        let items: Vec<_> = expected.into_iter().map(|(label, kind, text)| {
            json!({"label":label,"kind":kind,"textEdit":edit(1,start,at,text)})
        }).collect();
        assert_eq!(
            reply["result"],
            json!({"isIncomplete":false,"items":items}),
            "{source}"
        );
    }
    send(&mut input, json!({"method":"shutdown","id":"stop"}));
    send(input, json!({"method":"exit"}));
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir(dir).unwrap();
}

fn marked_text(marked: &str) -> (String, u32, u32) {
    let (before, after) = marked.split_once('‸').unwrap();
    let line = u32::try_from(before.matches('\n').count()).unwrap();
    let column = u32::try_from(before.rsplit('\n').next().unwrap().encode_utf16().count()).unwrap();
    (format!("{before}{after}"), line, column)
}

#[test]
fn data_file_completion() {
    // Replace from the specified column to the cursor. In JSON this includes
    // the opening quote. No variable suggestions are valid in data files.
    let cases: &[(&str, &str, u32, &[&str])] = &[
        (
            "json",
            r#"{"alpha":1, "b‸eta":2}"#,
            12,
            &["\"alpha\"", "\"beta\""],
        ),
        ("json", r#"{"alpha":1, ‸}"#, 12, &["\"alpha\""]),
        ("json", r#"{"a":1, "b":{"c":3, ‸}}"#, 20, &["\"c\""]),
        (
            "json",
            r#"{"a":1, "b":{"d": 3,"c‸ount":3},"other":4}"#,
            20,
            &["\"count\"", "\"d\""],
        ),
        (
            "json",
            r#"{"x": [{ "first": 1, "la‸st": 2}]}"#,
            21,
            &["\"first\"", "\"last\""],
        ),
        ("json", r#"{"🌍":1,"na‸me":2}"#, 8, &["\"name\"", "\"🌍\""]),
        ("json", r#"{"alpha":1,"beta":‸2}"#, 18, &[]),
        ("json", r#"{"a":"ab‸cd","b":1}"#, 8, &[]),
        ("yaml", "one: 1\n‸", 0, &["one"]),
        ("yaml", "[\n---\n‸b: 2", 0, &["b"]),
        ("yaml", "a: 1\n---\n# another\n‸", 0, &["a"]),
        ("yaml", "a: 1\nb: ‸", 3, &[]),
        ("yaml", "a: 1\n‸b: [", 0, &["a", "b"]),
        ("yaml", "a: 1\nb:‸\nc: 3\n", 2, &[]),
        ("yaml", "a: 1\nb: 2\npa‸", 2, &["a", "b"]),
        ("yaml", "one: 1\n\"tw‸o\": 2\n", 0, &["one", "two"]),
        (
            "yaml",
            "one: 1\n\"second-key\": 2\n‸",
            0,
            &["\"second-key\"", "one"],
        ),
        (
            "yaml",
            "one: 1\nnested:\n  a: 2\n  b‸eta: 3\nlast: 4\n",
            2,
            &["a", "beta"],
        ),
        ("yaml", "one: 1\nnested:\n  a: 2\n  ‸\nlast: 4\n", 2, &["a"]),
        (
            "yaml",
            "one: 1\nnested:\n  a: 2\n  beta: 3\nl‸ast: 4\n",
            0,
            &["last", "nested", "one"],
        ),
        (
            "yaml",
            "one: 1\nnested:\n  a: 2\n  b: ‸3\nlast: 4\n",
            5,
            &[],
        ),
        ("yaml", "one: 1\nb: hel‸lo\n", 6, &[]),
    ];
    let dir = editor_workspace("data", "v0.18.0");
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let mut messages = Vec::new();
    let mut expected = Vec::new();
    for (i, &(ext, marked, start, names)) in cases.iter().enumerate() {
        let (text, line, column) = marked_text(marked);
        let id = format!("case{i}.{ext}");
        let uri = format!("{root}/{id}");
        let mut doc = open(&uri, &text, 1);
        doc["params"]["textDocument"]["languageId"] = json!(ext);
        messages.push(doc);
        messages.push(request(&id, "completion", &uri, line, column));
        let items: Vec<_> = names
            .iter()
            .map(|name| json!({"label":name,"kind":5,"textEdit":edit(line,start,column,name)}))
            .collect();
        expected.push((id, marked, json!({"isIncomplete":false,"items":items})));
    }
    for (i, marked) in ["a: 1\n---\n‸b: 2", "a: [\n---\n‸b: 2", "---\n---\n‸b: 2"]
        .iter()
        .copied()
        .enumerate()
    {
        let id = format!("stream{i}.yaml");
        let uri = format!("{root}/{id}");
        let (text, line, column) = marked_text(marked);
        messages.push(open(&uri, &text, 1));
        messages.push(request(&id, "completion", &uri, line, column));
        expected.push((id, marked, Value::Null));
    }
    let replies = exchange(
        &dir,
        &messages,
        &json!({"capabilities":{},"initializationOptions":{"diagnosticsDelay":"1m"}}),
    );
    std::fs::remove_dir_all(dir).unwrap();
    for (id, marked, want) in expected {
        let reply = replies.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(reply["result"], want, "{marked}");
    }
}

// Each edit replaces the document. The marker gives the cursor in the new text.
// Some buffers are intentionally incomplete, so ask for hover before diagnostics.
fn check_hovers(dir: &std::path::Path, uri: &str, cases: &[(&str, &str)]) {
    let mut messages = vec![open(uri, "package p\n", 1)];
    for (i, (marked, _)) in cases.iter().enumerate() {
        let (text, line, column) = marked_text(marked);
        messages.push(json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri":uri,"version":i+2},"contentChanges":[{"text":text}]}}));
        messages.push(request(&i.to_string(), "hover", uri, line, column));
    }
    let replies = exchange(
        dir,
        &messages,
        &json!({"capabilities":{},"initializationOptions":{"diagnosticsDelay":"1m"}}),
    );
    std::fs::remove_dir_all(dir).unwrap();
    let zero = json!({"line":0,"character":0});
    for (i, (marked, markdown)) in cases.iter().enumerate() {
        let id = i.to_string();
        let reply = replies.iter().find(|r| r["id"] == id).unwrap();
        let want = if markdown.is_empty() {
            Value::Null
        } else {
            json!({"contents":{"kind":"markdown","value":markdown},"range":{"start":zero,"end":zero}})
        };
        assert_eq!(reply.get("result"), Some(&want), "{marked}");
    }
}

fn editor_workspace(name: &str, version: &str) -> std::path::PathBuf {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("cue {name} {version} {}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir(dir.join("cue.mod")).unwrap();
    fs::write(
        dir.join("cue.mod/module.cue"),
        format!("module: \"example.org/test@v0\"\nlanguage:version:\"{version}\"\n"),
    )
    .unwrap();
    fs::write(dir.join("a.cue"), "package p\n").unwrap();
    dir
}

#[test]
fn hover_legacy_list_aliases() {
    // Prefix aliases were valid through CUE v0.17.
    let dir = editor_workspace("hover", "v0.17.0");
    let uri = format!("file://{}/a.cue", dir.display()).replace(' ', "%20");
    check_hovers(
        &dir,
        &uri,
        &[
            ("l: [A=‸ 5, A]\nl: [6, 7]\n", "Unified with: `6`"),
            (
                "package p\nl: [A=5, A]\nl: [‸6, 7]\n",
                "Unified with: `A=5`",
            ),
        ],
    );
}

#[test]
fn hover_during_edits() {
    use std::fs;
    let dir = editor_workspace("hover", "v0.18.0");
    fs::create_dir(dir.join("lib")).unwrap();
    fs::write(
        dir.join("lib/service.cue"),
        "package lib\n// Service port.\nport: 5\nport: int\n#S: n: int\n",
    )
    .unwrap();

    // Go resolves the relative filenames of standard library definitions
    // against the server's working directory. Project files retain their URI.
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let cwd = format!("file://{}", dir.canonicalize().unwrap().display()).replace(' ', "%20");
    let uri = format!("{root}/a.cue");
    let cases: &[(&str, &str)] = &[
        ("package p\nx: 5\nx: int\nx: ‸\n", "Unified with: `5 & int`"),
        ("package p\nx: 5‸\nx: int\n", "Unified with: `int`"),
        (
            "package p\nx: 5\nx: int\ny: ‸x\n",
            "Unified with: `5 & int`",
        ),
        (
            "package p\nx: y\ny: {a: z, b: 4, c: x}\nz: 3\nx: ‸\n",
            "Unified with: `{a: 3, b: 4, c: x}`",
        ),
        (
            "package p\nx: 3\ny: 7‸ & (x + 4)\n",
            "Unified with: `(3 + 4)`",
        ),
        (
            "package p\na: b: x: int\nc: a & {b: x: ‸4}\n",
            "Unified with: `int`",
        ),
        ("package p\nl: [7]\nl: [‸8, 9]\n", "Unified with: `7`"),
        ("package p\nx: int\nx: len(1 + ‸2)\n", ""),
        (
            "package p\n// one\nx: int\n// two\nx: 4\ny: ‸x\n",
            &format!(
                "one\n([a.cue line 3]({uri}#L3))\n\ntwo\n([a.cue line 5]({uri}#L5))\n\nUnified with: `int & 4`"
            ),
        ),
        ("package p\n// one\nx: ‸4\n", ""),
        (
            "package p\nimport \"example.org/test/lib\"\nx: lib.‸port\n",
            &format!(
                "Service port.\n([service.cue line 3]({root}/lib/service.cue#L3))\n\nUnified with: `5 & int`"
            ),
        ),
        (
            "package p\nimport \"example.org/test/lib\"\nx: lib.#S & {n: ‸4}\n",
            "Unified with: `int`",
        ),
        (
            "package p\nimport \"strings\"\nx: strings.‸ToUpper(\"hi\")\n",
            &format!(
                "```cue\nfunc(s: string) -> string\n```\n\nToUpper returns s with all Unicode letters mapped to their upper case.\n([strings.cue line 167]({cwd}/cue-stdlib/strings.cue#L167))"
            ),
        ),
        (
            "@experiment(functions)\npackage p\nf: func(x: int) -> int: ‸x + 1\n",
            "Unified with: `int`",
        ),
        (
            "@experiment(functions)\npackage p\n#F: func(a: int) -> int\nf: #F & func(a: int) -> int: a + 1\nr: f(‸a: 1)\n",
            "Unified with: `int & int`",
        ),
        (
            "@experiment(functions)\npackage p\n#F: func(a: int) -> int\nf: #F & func(a: int) -> int: ‸a + 1\nr: f(a: 1)\n",
            "Unified with: `int & int`",
        ),
        (
            "@experiment(functions)\npackage p\nimport \"strings\"\nn: strings.ByteAt(‸b: \"abc\", i: 0)\n",
            "Unified with: `bytes | string`",
        ),
        (
            "package p\nx: y\n// comment 1\ny: z: 3\n// comment 2\ny: {\n    // comment 3\n    a: int\n}\nx: ‸\n",
            "Unified with:\n```cue\n{\n  // comment 1\n  z: 3\n} & {\n  // comment 3\n  a: int\n}\n```",
        ),
        (
            "package p\nn: 7\ns: {title: \"🌍\", num: ‸n}\n",
            "Unified with: `7`",
        ),
        (
            "package p\nx: 1 | 2\nx: int\nx: ‸\n",
            "Unified with: `(1 | 2) & int`",
        ),
    ];
    check_hovers(&dir, &uri, cases);
}

#[test]
fn empty_list_comprehension_references() {
    let dir = std::env::temp_dir().join(format!("cuecue-list-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let uri = &format!("file://{}/list.cue", dir.display());
    let replies = module_session(
        &dir,
        &[
            open(
                uri,
                "package p\nxs: []\ngate: true\nys: [for x in xs if gate { x }]\n",
                1,
            ),
            request("source", "definition", uri, 3, 15),
            request("guard", "definition", uri, 3, 21),
        ],
    );
    std::fs::remove_dir(dir).unwrap();
    let result = |id: &str| response(&replies, id);
    for (id, line) in [("source", 1), ("guard", 2)] {
        assert_eq!(
            result(id)[0]["range"]["start"],
            json!({"line":line,"character":0})
        );
    }
}

fn response<'a>(replies: &'a [Value], id: &str) -> &'a Value {
    replies
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()
        .get("result")
        .unwrap()
}

fn location(uri: &str, line: u32, start: u32, end: u32) -> Value {
    json!({"uri":uri,"range":{"start":{"line":line,"character":start},"end":{"line":line,"character":end}}})
}

const NAVIGATION_METHODS: [&str; 4] = ["definition", "references", "prepareRename", "rename"];

fn navigation_requests(
    dir: &std::path::Path,
    client: &str,
    text: &str,
    sites: &[(&str, u32, u32)],
) -> Vec<Value> {
    let mut messages = vec![open(client, text, 7)];
    for &(name, line, col) in sites {
        for method in NAVIGATION_METHODS {
            messages.push(request(
                &format!("{name}-{method}"),
                method,
                client,
                line,
                col,
            ));
        }
    }
    let (_, line, col) = sites[0];
    let mut uses = request("uses", "references", client, line, col);
    uses["params"]["context"]["includeDeclaration"] = json!(false);
    messages.push(uses);
    exchange(
        dir,
        &messages,
        &json!({
            "capabilities":{"workspace":{"workspaceEdit":{"documentChanges":true}},
            "textDocument":{"rename":{"prepareSupport":true}}},
            "initializationOptions":{"diagnosticsDelay":"1m"}
        }),
    )
}

#[test]
fn navigation_at_selector_boundaries_and_aliases() {
    let quote = "\"key\": 1\nb: key\nx: {\"a-b\": 2}\ny: x[\"a-b\"]\nz: x.\"a-b\"\n";
    let function = "@experiment(functions)\nf: func(x: int, by: int = 2) -> int: x * by\nr: f(x: ";
    let spaced = "a: b: c: 1\nx: a . b . c\n";
    let index = "arr: [7, {a:1}]\ny: arr[1].a\nz: arr[0]\n";
    let pattern = "x: {[K=string]: {name: K}}\n";
    let list = "arr: [A=1, A]\ny: arr[0]\n";
    let param = [(1, 8, 9), (1, 37, 38)];
    let alias = [(0, 5, 6), (0, 23, 24)];
    let key = [(0, 0, 5)];
    // Each list of spans starts with the declaration, followed by its uses.
    let cases = [
        (spaced, 1, 5, &[(0, 0, 1), (1, 3, 4)][..], None),
        (spaced, 1, 6, &[(0, 3, 4), (1, 7, 8)], None),
        (index, 1, 7, &[(0, 9, 12), (1, 7, 8)], Some("")),
        (index, 1, 9, &[(0, 9, 12), (1, 7, 8)], None),
        (index, 2, 7, &[(0, 6, 9), (2, 7, 8)], Some("")),
        (quote, 0, 0, &key, Some("key")),
        (quote, 0, 3, &key, Some("key")),
        (quote, 0, 5, &key, Some("key")),
        (quote, 1, 3, &[], None),
        (pattern, 0, 5, &alias, Some("K")),
        (pattern, 0, 23, &alias, Some("K")),
        (list, 0, 6, &[(0, 6, 7)], Some("A")),
        (function, 1, 8, &param, Some("x")),
        (function, 1, 37, &param, Some("x")),
        (function, 2, 3, &[], None),
        (function, 2, 5, &[], None),
    ];
    for (text, line, col, spans, name) in cases {
        let version = if text == pattern || text == list {
            "v0.17.0"
        } else {
            "v0.18.0"
        };
        let dir = editor_workspace("boundaries", version);
        let uri = format!("file://{}/a.cue", dir.display()).replace(' ', "%20");
        let replies = navigation_requests(&dir, &uri, text, &[("site", line, col)]);
        std::fs::remove_dir_all(dir).unwrap();
        let check = |id: &str, want: Value| {
            let reply = replies.iter().find(|r| r["id"] == id).unwrap();
            assert_eq!(reply.get("result"), Some(&want), "{id} {line}:{col} {text}");
        };
        let replacement = if text == quote {
            "\"socket\""
        } else {
            "socket"
        };
        let edits: Vec<_> = spans
            .iter()
            .map(|&(row, start, end)| edit(row, start, end, replacement))
            .collect();
        let refs: Vec<_> = edits
            .iter()
            .map(|e| json!({"uri":uri,"range":e["range"]}))
            .collect();
        check("site-definition", json!(refs.first().map(|r| [r])));
        check(
            "site-references",
            json!((!refs.is_empty()).then_some(&refs)),
        );
        check("uses", json!((refs.len() > 1).then(|| &refs[1..])));
        check(
            "site-prepareRename",
            name.map_or(Value::Null, |n| {
                let pos = spans
                    .iter()
                    .position(|&(l, s, e)| l == line && (s..=e).contains(&col))
                    .unwrap();
                json!({"range":edits[pos]["range"],"placeholder":n})
            }),
        );
        check(
            "site-rename",
            if name.is_some_and(|n| !n.is_empty()) {
                json!({"documentChanges":[{"textDocument":{"uri":uri,"version":7},"edits":edits}]})
            } else {
                Value::Null
            },
        );
    }
}

#[test]
fn builtin_definitions_are_empty_arrays() {
    let dir = editor_workspace("builtin", "v0.18.0");
    let uri = format!("file://{}/a.cue", dir.display()).replace(' ', "%20");
    for (text, points) in [
        (
            "import \"strings\"\ny: strings.ToUpper(\"x\")\nz: strings.ToUpper(\"z\")\n",
            &[(0, 7), (0, 11), (1, 11), (2, 11)][..],
        ),
        (
            "import s \"strings\"\ny: s.ToUpper(\"x\")\n",
            &[(0, 7), (1, 5)],
        ),
    ] {
        let mut messages = vec![open(&uri, text, 7)];
        for &(line, col) in points {
            messages.push(request(
                &format!("{line}-{col}"),
                "definition",
                &uri,
                line,
                col,
            ));
        }
        let replies = module_session(&dir, &messages);
        for &(line, col) in points {
            let id = format!("{line}-{col}");
            let reply = replies.iter().find(|r| r["id"] == id).unwrap();
            assert_eq!(reply.get("result"), Some(&json!([])), "{id} {text}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn navigation_in_unfinished_files() {
    use std::fs;
    let dir = editor_workspace("navigation", "v0.18.0");
    fs::create_dir(dir.join("lib")).unwrap();
    // Both closed files have usable declarations before their missing values.
    fs::write(
        dir.join("b.cue"),
        "package p\nbase: 10\nuse: local\nmissing: ",
    )
    .unwrap();
    fs::write(
        dir.join("lib/service.cue"),
        "package lib\nservice: port: 42\nunfinished: ",
    )
    .unwrap();
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let client = format!("{root}/a.cue");
    let sibling = format!("{root}/b.cue");
    let library = format!("{root}/lib/service.cue");
    let text = "package p\nimport \"example.org/test/lib\"\nlocal: 7\nfirst: local\nsecond: base\nthird: lib.service.port\npending: lib.service.";
    let replies = navigation_requests(
        &dir,
        &client,
        text,
        &[
            ("local", 3, 9),
            ("base", 4, 9),
            ("port", 5, 20),
            ("service", 6, 16),
            ("empty", 6, 21),
        ],
    );
    fs::remove_dir_all(dir).unwrap();
    let result = |id: &str| response(&replies, id);
    for method in NAVIGATION_METHODS {
        assert_eq!(result(&format!("empty-{method}")), &Value::Null);
    }

    let local = location(&client, 3, 7, 12);
    let remote = location(&sibling, 2, 5, 10);
    assert_eq!(result("uses"), &json!([local, remote]));
    // References are sorted with the current document first. Rename edits
    // are unordered, but must cover exactly those ranges and file versions.
    let cases = [
        (
            "local",
            0usize,
            1usize,
            vec![location(&client, 2, 0, 5), local, remote],
        ),
        (
            "base",
            1,
            0,
            vec![location(&client, 4, 8, 12), location(&sibling, 1, 0, 4)],
        ),
        (
            "port",
            1,
            0,
            vec![location(&client, 5, 19, 23), location(&library, 1, 9, 13)],
        ),
        (
            "service",
            2,
            1,
            vec![
                location(&client, 5, 11, 18),
                location(&client, 6, 13, 20),
                location(&library, 1, 0, 7),
            ],
        ),
    ];
    for (name, decl, usage, locations) in cases {
        assert_eq!(
            result(&format!("{name}-definition")),
            &json!([locations[decl]])
        );
        assert_eq!(result(&format!("{name}-references")), &json!(locations));
        assert_eq!(
            result(&format!("{name}-prepareRename")),
            &json!({"placeholder":name,"range":locations[usage]["range"]})
        );
        let changes = result(&format!("{name}-rename"))["documentChanges"]
            .as_array()
            .unwrap();
        assert_eq!(changes.len(), 2, "{name}");
        let mut remaining = locations;
        for change in changes {
            let doc = &change["textDocument"];
            assert_eq!(doc["version"], if doc["uri"] == client { 7 } else { 0 });
            for edit in change["edits"].as_array().unwrap() {
                assert_eq!(edit["newText"], "socket");
                let target = json!({"uri":doc["uri"],"range":edit["range"]});
                let index = remaining.iter().position(|v| v == &target).unwrap();
                remaining.swap_remove(index);
            }
        }
        assert!(remaining.is_empty(), "{name}: {remaining:?}");
    }
}

fn open_json(uri: &str, text: &str) -> Value {
    let mut doc = open(uri, text, 1);
    doc["params"]["textDocument"]["languageId"] = json!("json");
    doc
}

fn embedded_session(dir: &std::path::Path, root: &str, messages: &[Value]) -> Vec<Value> {
    let replies = exchange(
        dir,
        messages,
        &json!({
            "rootUri":root, "workspaceFolders":[{"uri":root,"name":"m"}],
            "capabilities":{}, "initializationOptions":{"diagnosticsDelay":"1m"}
        }),
    );
    std::fs::remove_dir_all(dir).unwrap();
    replies
}

#[test]
fn shared_embed_tracks_unsaved_source_and_data() {
    use std::fs;
    let dir = editor_workspace("shared embed", "v0.16.0");
    let source =
        "@extern(embed)\npackage a\n\nout: _ @embed(file=data/data.json)\n\nax: out.field\n";
    let other = source
        .replace("package a", "package b")
        .replace("ax:", "bx:");
    let data = "{\"field\": true}\n";
    fs::create_dir(dir.join("data")).unwrap();
    fs::write(dir.join("a.cue"), source).unwrap();
    fs::write(dir.join("b.cue"), &other).unwrap();
    fs::write(dir.join("data/data.json"), data).unwrap();
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let a = format!("{root}/a.cue");
    let b = format!("{root}/b.cue");
    let file = format!("{root}/data/data.json");
    let replies = embedded_session(
        &dir,
        &root,
        &[
            open(&a, source, 1),
            open(&b, &other, 1),
            open_json(&file, data),
            request("from-b", "references", &b, 5, 8),
            // Moving the use in package a must preserve references in package b.
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":a,"version":2},
            "contentChanges":[{"text":source.replace("ax:", "new: 1\nay:")}]}}),
            request("source-edit", "references", &file, 0, 3),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":file,"version":2},
            "contentChanges":[{"text":"{\n    \"field\": false\n}\n"}]}}),
            request("moved", "definition", &b, 5, 8),
            request("unsaved", "hover", &b, 5, 8),
            request("data-edit", "references", &file, 1, 5),
            json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":file}}}),
            request("restored", "definition", &b, 5, 8),
            request("saved", "hover", &b, 5, 8),
        ],
    );
    let result = |id: &str| response(&replies, id);
    let saved = location(&file, 0, 2, 7);
    let moved = location(&file, 1, 5, 10);
    let from_b = location(&b, 5, 8, 13);
    let from_a = location(&a, 6, 8, 13);
    assert_eq!(
        result("from-b"),
        &json!([from_b, location(&a, 5, 8, 13), saved])
    );
    assert_eq!(result("source-edit"), &json!([saved, from_a, from_b]));
    assert_eq!(result("data-edit"), &json!([moved, from_a, from_b]));
    assert_eq!(result("moved"), &json!([moved]));
    assert_eq!(result("restored"), &json!([saved]));
    assert_eq!(
        result("unsaved")["contents"]["value"],
        "Unified with: `false`"
    );
    assert_eq!(result("saved")["contents"]["value"], "Unified with: `true`");
}

#[test]
fn overlapping_yaml_globs_share_source_locations() {
    use std::fs;
    let dir = editor_workspace("yaml glob", "v0.16.0");
    let source = r#"@extern(embed)
package a

files: _ @embed(glob=data/*.yaml)
all: _ @embed(glob=data/d*.yaml)
files: "data/d1.yaml": {
    // Bird count.
    birds: int
    cows: int
}
n: files."data/d1.yaml".birds
"#;
    fs::create_dir(dir.join("data")).unwrap();
    fs::write(dir.join("a.cue"), source).unwrap();
    fs::write(dir.join("data/d1.yaml"), "birds: 3\n").unwrap();
    fs::write(dir.join("data/d2.yaml"), "cats: 4\n").unwrap();
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let a = format!("{root}/a.cue");
    let first = format!("{root}/data/d1.yaml");
    let second = format!("{root}/data/d2.yaml");
    let replies = embedded_session(
        &dir,
        &root,
        &[
            open(&a, source, 1),
            request("glob", "references", &a, 3, 9),
            request("names", "hover", &a, 4, 7),
            request("value", "definition", &a, 10, 24),
        ],
    );
    assert_eq!(
        response(&replies, "glob"),
        &json!([
            location(&a, 3, 9, 33),
            location(&a, 4, 7, 32),
            location(&first, 0, 0, 0),
            location(&second, 0, 0, 0)
        ])
    );
    assert_eq!(
        response(&replies, "names")["contents"]["value"],
        "Unified with: `data/d1.yaml & data/d2.yaml`"
    );
    assert_eq!(
        response(&replies, "value"),
        &json!([location(&a, 7, 4, 9), location(&first, 0, 0, 5)])
    );
}

fn json_key_completion(line: u32, start: u32, end: u32, labels: &[&str]) -> Value {
    let items: Vec<_> = labels
        .iter()
        .map(|name| {
            let label = format!("\"{name}\"");
            json!({"label":label,"kind":5,"textEdit":edit(line,start,end,&label)})
        })
        .collect();
    json!({"isIncomplete":false,"items":items})
}

#[test]
fn embedded_json_uses_file_and_glob_schemas() {
    use std::fs;
    let dir = editor_workspace("schema embed", "v0.16.0");
    let source = r#"@extern(embed)
package a

out: s @embed(file=data/file.json)

out: field: {
  // does the field contain cows?
  cows: bool
}

glob: {"data/d1.json": s, "data/d3.json": s} @embed(glob=data/d*.json)
"#;
    let schema = "package a\n\ns: {\n  // how many fields do we have?\n  fieldCount: int\n}\n\ns: field: {\n  // does the field contain sheep?\n  sheep: bool\n  horses: bool\n}\n";
    let data = "{\n  \"field\": {\n    \"sheep\": true,\n    \"cows\": false\n  },\n  \"fieldCount\": \"wrong\"\n}\n";
    let batch = data.replace("\"wrong\"", "6");
    let empty = "{\n}\n";
    fs::create_dir(dir.join("data")).unwrap();
    fs::write(dir.join("a.cue"), source).unwrap();
    fs::write(dir.join("b.cue"), schema).unwrap();
    fs::write(dir.join("data/file.json"), data).unwrap();
    fs::write(dir.join("data/d1.json"), &batch).unwrap();
    fs::write(dir.join("data/d3.json"), empty).unwrap();
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let file = format!("{root}/data/file.json");
    let glob = format!("{root}/data/d1.json");
    let blank = format!("{root}/data/d3.json");
    let b = format!("{root}/b.cue");
    let updated = schema
        .replace("does the field contain sheep?", "Animals in the field.")
        .replace("horses", "pigs");
    let replies = embedded_session(
        &dir,
        &root,
        &[
            open_json(&file, data),
            open_json(&glob, &batch),
            open_json(&blank, empty),
            request("direct", "hover", &file, 3, 5),
            request("refs", "references", &file, 3, 5),
            request("quote", "definition", &file, 3, 4),
            request("glob", "hover", &glob, 2, 5),
            request("nested", "completion", &glob, 2, 5),
            request("insert", "completion", &blank, 1, 0),
            open(&b, schema, 1),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":b,"version":2},
            "contentChanges":[{"text":updated}]}}),
            request("doc-edit", "hover", &glob, 2, 5),
            request("schema-edit", "completion", &file, 2, 5),
        ],
    );
    let result = |id: &str| response(&replies, id);
    assert_eq!(result("quote"), &Value::Null);
    assert_eq!(
        result("refs"),
        &json!([
            location(&file, 3, 5, 9),
            location(&format!("{root}/a.cue"), 7, 2, 6)
        ])
    );
    for (id, value) in [
        (
            "direct",
            format!("does the field contain cows?\n([a.cue line 8]({root}/a.cue#L8))"),
        ),
        (
            "glob",
            format!("does the field contain sheep?\n([b.cue line 10]({root}/b.cue#L10))"),
        ),
        (
            "doc-edit",
            format!("Animals in the field.\n([b.cue line 10]({root}/b.cue#L10))"),
        ),
    ] {
        assert_eq!(
            result(id)["contents"],
            json!({"kind":"markdown","value":value})
        );
    }
    for (id, line, start, end, labels) in [
        ("nested", 2, 4, 5, &["cows", "horses", "sheep"][..]),
        ("insert", 1, 0, 0, &["field", "fieldCount"]),
        ("schema-edit", 2, 4, 5, &["cows", "pigs", "sheep"]),
    ] {
        assert_eq!(
            result(id),
            &json_key_completion(line, start, end, labels),
            "{id}"
        );
    }
}

#[test]
fn imported_schema_completion_and_package_uses() {
    use std::fs;
    let dir = editor_workspace("schema imports", "v0.18.0");
    let schema = "package lib\n#S: {one: int, two?: string}\n#List: [...#S]\n";
    let client =
        "package p\nimport \"example.org/test/lib\"\nx: lib.#S & {}\ny: lib.#List & [{}, {}]\n";
    fs::create_dir(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/schema.cue"), schema).unwrap();
    fs::write(dir.join("a.cue"), client).unwrap();
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let a = format!("{root}/a.cue");
    let b = format!("{root}/lib/schema.cue");
    let replies = module_session(
        &dir,
        &[
            open(&b, schema, 1),
            request("imports", "references", &b, 0, 9),
            open(&a, client, 1),
            request("start", "completion", &a, 2, 3),
            request("right", "completion", &a, 2, 12),
            request("second", "completion", &a, 3, 21),
            request("list", "hover", &a, 3, 21),
        ],
    );
    fs::remove_dir_all(dir).unwrap();
    let result = |id: &str| response(&replies, id);
    assert_eq!(
        result("imports"),
        &json!([location(&b, 0, 8, 11), location(&a, 1, 7, 29)])
    );
    for (id, suffix) in [("start", ": "), ("right", ""), ("second", "")] {
        let items = result(id)["items"].as_array().unwrap();
        let fields = items
            .iter()
            .filter(|item| item["kind"] == 5)
            .map(|item| item["textEdit"]["newText"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            fields,
            [format!("one{suffix}"), format!("two{suffix}")],
            "{id}"
        );
    }
    assert_eq!(
        result("list")["contents"]["value"],
        "Unified with: `[...{one: int, two?: string}]`"
    );
}

#[test]
fn imported_field_navigation_and_overlays() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("cuecue lsp {}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir(dir.join("cue.mod")).unwrap();
    fs::create_dir(dir.join("lib")).unwrap();
    fs::write(
        dir.join("cue.mod/module.cue"),
        "module: \"ex.test/p@v0\"\nlanguage:version:\"v0.18.0\"\n",
    )
    .unwrap();
    let library = "package lib\nservice:port:42\nother: {port:43,val:port}\n";
    let client = "package p\nimport \"ex.test/p/lib\"\nvalue:lib.service.port\n";
    fs::write(dir.join("lib/a.cue"), library).unwrap();
    fs::write(dir.join("b.cue"), client).unwrap();
    fs::write(dir.join("q.cue"), "package q\nservice:port:9000\n").unwrap();
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let a = format!("{root}/lib/a.cue");
    let b = format!("{root}/b.cue");
    let replies = module_session(
        &dir,
        &[
            open(&a, library, 4),
            // The importer is still closed. A search from the declaration must find it.
            request("refs", "references", &a, 1, 9),
            open(&b, client, 7),
            request("complete", "completion", &b, 2, 20),
            request("def", "definition", &b, 2, 19),
            request("prepare", "prepareRename", &a, 1, 9),
            request("rename", "rename", &a, 1, 9),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":a,"version":5},
            "contentChanges":[{"range":{"start":{"line":1,"character":13},"end":{"line":1,"character":15}},"text":"81"}]}}),
            request("changed", "hover", &b, 2, 19),
            json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":a}}}),
            request("closed", "hover", &b, 2, 19),
            open(
                &format!("{root}/lib/use_test.cue"),
                "package lib\nuse:service.port\n",
                1,
            ),
            open(&a, library, 6),
            request("withtest", "references", &a, 1, 9),
            request("literal", "hover", &a, 1, 9),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":b,"version":8},
            "contentChanges":[{"text":client.trim_end_matches("port\n")}]}}),
            request("unfinished", "completion", &b, 2, 18),
        ],
    );
    fs::remove_dir_all(dir).unwrap();
    let result = |id: &str| response(&replies, id);
    let decl = json!({"start":{"line":1,"character":8},"end":{"line":1,"character":12}});
    let usage = json!({"start":{"line":2,"character":18},"end":{"line":2,"character":22}});
    assert_eq!(
        result("init")["capabilities"]["renameProvider"]["prepareProvider"],
        true
    );
    assert_eq!(
        result("refs"),
        &json!([{"uri":a,"range":decl},{"uri":b,"range":usage}])
    );
    assert_eq!(result("def"), &json!([{"uri":a,"range":decl}]));
    assert_eq!(
        result("prepare"),
        &json!({"placeholder":"port","range":decl})
    );
    assert_eq!(
        result("complete"),
        &json!({"isIncomplete":false,"items":[{"kind":6,"label":"port","textEdit":{"range":{"start":{"line":2,"character":18},"end":{"line":2,"character":20}},"newText":"port"}}]})
    );
    assert_eq!(
        result("unfinished"),
        &json!({"isIncomplete":false,"items":[{"kind":6,"label":"port","textEdit":edit(2,18,18,"port")}]})
    );
    assert_eq!(result("literal"), &Value::Null);
    let with_test = result("withtest").as_array().unwrap();
    assert_eq!(with_test.len(), 3, "{with_test:?}");
    assert!(
        with_test
            .iter()
            .any(|r| r["uri"] == format!("{root}/lib/use_test.cue"))
    );
    let changes = result("rename")["documentChanges"].as_array().unwrap();
    assert_eq!(changes.len(), 2);
    for (uri, version, range) in [(&a, 4, decl), (&b, 7, usage)] {
        assert!(
            changes.contains(&json!({"textDocument":{"uri":uri,"version":version},
            "edits":[{"range":range,"newText":"socket"}]})),
            "{changes:?}"
        );
    }
    for (id, value) in [("changed", 81), ("closed", 42)] {
        assert_eq!(
            result(id)["contents"],
            json!({"kind":"markdown","value":format!("Unified with: `{value}`")})
        );
    }
}

#[test]
fn code_actions_and_versioned_resolution() {
    let dir = std::env::temp_dir().join(format!("cuecue-actions-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let uri = format!("file://{}/a.cue", dir.display());
    let src = "package p\nimport \"math\"\nimport \"encoding/json\"\nroot: child: json.Marshal(math.Pi)\n";
    let pos = json!({"line":3,"character":7});
    let params = json!({"textDocument":{"uri":uri},"range":{"start":pos,"end":pos},
        "context":{"diagnostics":[]}});
    let mut messages = vec![
        open(&uri, src, 4),
        json!({"method":"textDocument/codeAction","id":"actions","params":params}),
    ];
    let replies = module_session(&dir, &messages);
    assert_eq!(
        replies[0]["result"]["capabilities"]["codeActionProvider"],
        true
    );
    let actions = replies[1]["result"].as_array().unwrap();
    let workspace_edit = |version: i32, edits: Vec<Value>| json!({"documentChanges":[{"textDocument":{"uri":uri,"version":version},"edits":edits}]});
    let add = workspace_edit(4, vec![edit(3, 6, 6, "{\n\t"), edit(3, 34, 34, "\n}")]);
    let organize = workspace_edit(
        4,
        vec![
            edit(1, 7, 13, "("),
            edit(2, 0, 7, "\t"),
            edit(2, 21, 21, "\"\n\t\"math"),
            edit(2, 22, 22, "\n)"),
        ],
    );
    assert_eq!(actions.len(), 3);
    assert_eq!(
        actions[0],
        json!({"title":"Add surrounding struct braces",
        "kind":"refactor.rewrite.convertToStruct","edit":add})
    );
    assert_eq!(
        actions[1],
        json!({"title":"Toggle surrounding struct braces",
        "kind":"refactor.rewrite.convertToFromStruct","edit":add,"isPreferred":true})
    );
    assert_eq!(
        actions[2],
        json!({"title":"Organize Imports",
        "kind":"source.organizeImports","edit":organize})
    );

    // The edit must use the current buffer, even if the preferred action changed.
    let mut toggle = actions[1].clone();
    toggle.as_object_mut().unwrap().remove("edit");
    toggle["data"] = params.clone();
    let changed = src.replace(
        "root: child: json.Marshal(math.Pi)",
        "root: {child: json.Marshal(math.Pi)}",
    );
    messages.push(json!({"method":"textDocument/didChange","params":{
        "textDocument":{"uri":uri,"version":5},"contentChanges":[{"text":changed}]}}));
    messages.push(json!({"method":"codeAction/resolve","id":"resolved","params":toggle}));
    let replies = session(
        &dir,
        &messages,
        &json!({
        "codeActionLiteralSupport":{"codeActionKind":{"valueSet":["refactor"]}},
        "dataSupport":true,"resolveSupport":{"properties":["edit"]}}),
    );
    std::fs::remove_dir(dir).unwrap();
    assert_eq!(
        replies[0]["result"]["capabilities"]["codeActionProvider"],
        json!({"codeActionKinds":["refactor.rewrite.convertFromStruct",
            "refactor.rewrite.convertToFromStruct","refactor.rewrite.convertToStruct"],
            "resolveProvider":true})
    );
    let pending = replies[1]["result"].as_array().unwrap();
    assert_eq!(pending.len(), 3);
    for action in pending {
        assert!(action.get("edit").is_none());
        assert_eq!(action["data"], params);
    }
    assert_eq!(pending[1], toggle);
    toggle["edit"] = workspace_edit(5, vec![edit(3, 6, 7, ""), edit(3, 35, 36, "")]);
    assert_eq!(replies[2]["id"], "resolved");
    assert_eq!(replies[2]["result"], toggle);
}

#[test]
fn workspace_folder_watch_registration() {
    let dir = std::env::temp_dir().join(format!("cuecue workspace {}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let uri = format!("file://{}", dir.display()).replace(' ', "%20");
    let folder = json!({"name":"workspace","uri":uri});
    let virtual_folder = json!({"name":"virtual","uri":"untitled:project"});
    let change = |added: &[Value], removed: &[Value]| {
        json!({
            "method":"workspace/didChangeWorkspaceFolders",
            "params":{"event":{"added":added,"removed":removed}}
        })
    };
    let real = std::slice::from_ref(&folder);
    let add = change(real, &[]);
    let remove = change(&[], real);
    let ack = |id: i32| json!({"id":id,"result":null});
    let replies = exchange(
        &dir,
        &[
            ack(1),
            add.clone(),
            change(&[virtual_folder], &[]),
            remove.clone(),
            ack(2),
            ack(3),
            remove,
            add,
            ack(4),
            ack(5),
        ],
        &json!({"rootUri":uri,"capabilities":{"workspace":{
        "didChangeWatchedFiles":{"dynamicRegistration":true}}}}),
    );
    let passive = exchange(
        &dir,
        &[],
        &json!({"workspaceFolders":[folder],"capabilities":{}}),
    );
    std::fs::remove_dir(dir).unwrap();
    assert_eq!(
        replies[0]["result"]["capabilities"]["workspace"]["workspaceFolders"],
        json!({"supported":true,"changeNotifications":"workspace/didChangeWorkspaceFolders"})
    );
    assert!(replies.iter().any(|m| m["method"] == "window/logMessage"
        && m["params"]
            == json!({
        "type":2,"message":"skip adding virtual folder \"untitled:project\""})));

    let requests = |messages: &[Value]| {
        messages
            .iter()
            .filter(|m| m.get("id").is_some() && m.get("method").is_some())
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(requests(&passive), Vec::<Value>::new());
    let method = "workspace/didChangeWatchedFiles";
    let watch = json!([{"globPattern":"**/*.{cue,json,yaml,yml}","kind":7}]);
    let register = |id: i32, generation: i32, watchers: &Value| {
        json!({
            "jsonrpc":"2.0","id":id,"method":"client/registerCapability",
            "params":{"registrations":[{"id":format!("{method}-{generation}"),"method":method,
                "registerOptions":{"watchers":watchers}}]}
        })
    };
    let unregister = |id: i32, generation: i32| {
        json!({
            "jsonrpc":"2.0","id":id,"method":"client/unregisterCapability",
            "params":{"unregisterations":[{"id":format!("{method}-{generation}"),"method":method}]}
        })
    };
    // The replacement is active before the old registration is dropped.
    // Repeated additions and removals must not alter the current generation.
    assert_eq!(
        requests(&replies),
        vec![
            register(1, 1, &watch),
            register(2, 2, &json!([])),
            unregister(3, 1),
            register(4, 3, &watch),
            unregister(5, 2)
        ]
    );
}

#[test]
fn embed_watches_follow_open_documents() {
    use std::fs;
    let dir = editor_workspace("embed watches", "v0.18.0");
    fs::create_dir(dir.join("data")).unwrap();
    fs::write(dir.join("data/value.txt"), "ok").unwrap();
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let uri = format!("{root}/a.cue");
    let src = r#"@extern(embed)
package p
v: _ @embed(file="data/value.txt")
v: "ok"
more: _ @embed(glob="data/extra*.txt", allowEmptyGlob)
"#;
    let replies = exchange(
        &dir,
        &[
            open(&uri, src, 1),
            json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":uri}}}),
        ],
        &json!({"rootUri":root, "capabilities":{"workspace":{
            "didChangeWatchedFiles":{"dynamicRegistration":true}}}}),
    );
    fs::remove_dir_all(&dir).unwrap();
    let sets: Vec<_> = replies
        .iter()
        .filter(|r| r["method"] == "client/registerCapability")
        .map(|r| &r["params"]["registrations"][0]["registerOptions"]["watchers"])
        .collect();
    let base = json!({"globPattern":"**/*.{cue,json,yaml,yml}","kind":7});
    assert_eq!(sets.len(), 3);
    assert_eq!(sets[0], &json!([base]));
    assert_eq!(
        sets[1],
        &json!([base,
            {"globPattern":dir.join("data/extra*.txt"),"kind":7},
            {"globPattern":dir.join("data/value.txt"),"kind":7}
        ])
    );
    assert_eq!(sets[2], sets[0]);
}

#[test]
fn configured_watches_follow_module_dependencies() {
    use std::collections::BTreeSet;
    use std::fs;
    let dir = std::env::temp_dir().join(format!("cuecue watches {}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for sub in ["cue.mod", "app/x", "lib/q"] {
        fs::create_dir_all(dir.join(sub)).unwrap();
    }
    fs::write(
        dir.join("cue.mod/module.cue"),
        "module: \"ex.test/p@v0\"\nlanguage:version:\"v0.18.0\"\n",
    )
    .unwrap();
    fs::write(dir.join("lib/q/a.cue"), "package q\nport:42\n").unwrap();
    let source = "package x\nimport \"ex.test/p/lib/q\"\nvalue:q.port\n";
    fs::write(dir.join("app/x/a.cue"), source).unwrap();
    let root = format!("file://{}", dir.display()).replace(' ', "%20");
    let file = format!("{root}/app/x/a.cue");
    let caps = json!({"workspaceFolders":[{"name":"m","uri":root}],
        "capabilities":{"workspace":{"configuration":true,
        "didChangeConfiguration":{"dynamicRegistration":true},
        "didChangeWatchedFiles":{"dynamicRegistration":true}}}});
    let replies = exchange(
        &dir,
        &[
            json!({"id":1,"result":null}),
            json!({"id":2,"result":[{"subdirWatchPatterns":"on"}]}),
            open(&file, source, 1),
            json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":file}}}),
            json!({"method":"workspace/didChangeWatchedFiles","params":{"changes":[{"uri":format!("{root}/app"),"type":3}]}}),
            json!({"method":"workspace/didChangeConfiguration","params":{"settings":{}}}),
            json!({"id":8,"result":[{"subdirWatchPatterns":"off"}]}),
            json!({"id":9,"result":[{}]}),
        ],
        &caps,
    );
    fs::remove_dir_all(&dir).unwrap();
    let request = |id: u64| replies.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(
        request(1)["params"]["registrations"][0]["method"],
        "workspace/didChangeConfiguration"
    );
    let scoped = json!({"items":[{"section":"cuelsp","scopeUri":root}]});
    assert_eq!(request(2)["params"], scoped);
    assert_eq!(
        request(8)["params"],
        json!({"items":[{"section":"cuelsp"}]})
    );
    assert_eq!(request(9)["params"], scoped);
    let patterns = |id| {
        request(id)["params"]["registrations"][0]["registerOptions"]["watchers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["globPattern"].as_str().unwrap().to_owned())
            .collect::<BTreeSet<_>>()
    };
    let mut expected = BTreeSet::from(["**/*.{cue,json,yaml,yml}".to_owned()]);
    assert_eq!(patterns(3), expected);
    assert_eq!(patterns(10), expected);
    expected.insert(dir.display().to_string());
    for name in ["cue.mod", "lib", "lib/q"] {
        expected.insert(dir.join(name).display().to_string());
    }
    assert_eq!(patterns(6), expected);
    for name in ["app", "app/x"] {
        expected.insert(dir.join(name).display().to_string());
    }
    assert_eq!(patterns(4), expected);
}

#[test]
fn edit_cancels_pending_errors() {
    let dir = std::env::temp_dir();
    let uri = "untitled:changes";
    let replies = exchange(
        &dir,
        &[
            open(uri, "invalid: {", 1),
            json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":"valid: 1"}]}}),
            request("check", "hover", uri, 0, 1),
        ],
        &json!({"initializationOptions":{"diagnosticsDelay":"1s"}}),
    );
    assert_eq!(replies[1]["id"], "check");
}

#[test]
fn workspace_progress_and_invalid_settings() {
    let dir = std::env::temp_dir();
    let replies = exchange(
        &dir,
        &[
            json!({"id":1,"result":null}),
            json!({"method":"workspace/didChangeConfiguration","params":{}}),
            json!({"id":2,"error":{"code":-32601,"message":"progress unavailable"}}),
        ],
        &json!({"initializationOptions":{"verboseWorkDoneProgress":true,"subdirWatchPatterns":"bad","foo":true},
        "capabilities":{"window":{"workDoneProgress":true}}}),
    );
    assert_eq!(
        replies[1]["params"],
        json!({"type":1,"message":"Invalid settings: parsing setting \"subdirWatchPatterns\": invalid option \"bad\" for enum; unexpected setting \"foo\""})
    );
    assert_eq!(replies[2]["method"], "window/workDoneProgress/create");
    let token = &replies[2]["params"]["token"];
    assert_eq!(
        replies[3]["params"],
        json!({"token":token,"value":{"kind":"begin","title":"diagnosing initial workspace load","message":"Calculating diagnostics for initial workspace load..."}})
    );
    assert_eq!(
        replies[4]["params"],
        json!({"token":token,"value":{"kind":"end","message":"Done."}})
    );
    assert_eq!(replies[5]["method"], "window/workDoneProgress/create");
    assert_eq!(replies[6]["id"], "stop");
}

#[test]
fn watched_changes_invalidate_siblings_and_keep_unsaved_values() {
    let dir = std::env::temp_dir().join(format!("cuecue-refresh-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let disk = dir.join("a.cue");
    std::fs::write(&disk, "package p\nx:1\n").unwrap();
    let a = format!("file://{}", disk.display());
    let b = format!("file://{}/b.cue", dir.display());
    let mut child = server().current_dir(&dir).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    send(
        &mut input,
        json!({"method":"initialize","params":{"initializationOptions":{"diagnosticsDelay":"0s"}},"id":"init"}),
    );
    assert_eq!(receive(&mut output)["id"], "init");
    send(&mut input, json!({"method":"initialized","params":{}}));
    send(&mut input, open(&b, "package p\ny:x\n", 7));
    assert_eq!(receive(&mut output)["params"]["diagnostics"], json!([]));
    let change = json!({"method":"workspace/didChangeWatchedFiles","params":{"changes":[{"uri":a,"type":2}]}});
    std::fs::write(&disk, "package p\nz:3\n").unwrap();
    send(&mut input, change.clone());
    send(&mut input, request("missing", "hover", &b, 1, 2));
    let diagnostic = receive(&mut output);
    assert_eq!(diagnostic["params"]["uri"], b);
    assert_eq!(diagnostic["params"]["version"], 7);
    assert!(
        diagnostic["params"]["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains("not found")
    );
    assert_eq!(receive(&mut output)["id"], "missing");
    send(&mut input, open(&a, "package p\nx:2\n", 1));
    for _ in 0..2 {
        assert_eq!(receive(&mut output)["params"]["diagnostics"], json!([]));
    }
    std::fs::write(&disk, "package p\nx:4\n").unwrap();
    send(&mut input, change);
    send(&mut input, request("overlay", "hover", &b, 1, 2));
    assert_eq!(
        receive(&mut output)["result"]["contents"]["value"],
        "Unified with: `2`"
    );
    send(
        &mut input,
        json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":a}}}),
    );
    assert_eq!(receive(&mut output)["params"]["uri"], a);
    send(&mut input, request("disk", "hover", &b, 1, 2));
    assert_eq!(
        receive(&mut output)["result"]["contents"]["value"],
        "Unified with: `4`"
    );
    send(&mut input, json!({"method":"shutdown","id":9}));
    send(input, json!({"method":"exit"}));
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(dir).unwrap();
}

mod external {
    use super::{open, receive, send, server};
    use serde_json::{Value, json};
    use std::fs;
    use std::io::{BufRead, BufReader, Cursor, Read};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::process::{ChildStdin, Command};
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};
    use tungstenite::{
        Message, WebSocket,
        handshake::server::{Callback, ErrorResponse, Request, Response},
    };

    const TIMEOUT: Duration = Duration::from_secs(10);
    const SOURCE: &str = "text: \"🌍\", value: 42\n";
    const REPO: &str = "file:///test/fixture";

    fn repository(dir: &Path) -> String {
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(dir)
                .env_clear()
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", dir)
                .args([
                    "-c",
                    "user.name=Tester",
                    "-c",
                    "user.email=test@example.test",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", REPO]);
        fs::write(dir.join("a.cue"), "value: 1\n").unwrap();
        fs::write(dir.join("b.txt"), "tracked").unwrap();
        git(&["add", "a.cue", "b.txt"]);
        git(&["commit", "-qm", "fixture"]);
        git(&["rev-parse", "HEAD"])
    }

    struct CheckHeaders;

    impl Callback for CheckHeaders {
        fn on_request(self, req: &Request, res: Response) -> Result<Response, ErrorResponse> {
            assert_eq!(req.uri().path(), "/ws/lsp");
            assert_eq!(req.headers()["authorization"], "Bearer local-fixture");
            Ok(res)
        }
    }

    fn accept(listener: &TcpListener) -> WebSocket<TcpStream> {
        listener.set_nonblocking(true).unwrap();
        let until = Instant::now() + TIMEOUT;
        let stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(err) => {
                    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
                    assert!(Instant::now() < until, "validator did not connect");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        tungstenite::accept_hdr(stream, CheckHeaders).unwrap()
    }

    fn field<'a>(input: &mut &'a [u8]) -> &'a [u8] {
        let len = u32::from_be_bytes(input.split_off(..4).unwrap().try_into().unwrap());
        input.split_off(..len as usize).unwrap()
    }

    fn check_snapshot(payload: &[u8], commit: &str) {
        assert_eq!(payload[0], 2);
        let mut bytes = &payload[1..];
        assert_eq!(field(&mut bytes), b"1");
        assert_eq!(field(&mut bytes), REPO.as_bytes());
        assert_eq!(field(&mut bytes), commit.as_bytes());
        let mut archive = zip::ZipArchive::new(Cursor::new(field(&mut bytes))).unwrap();
        assert_eq!(bytes, b"");
        // Only tracked files are included. The profile with its token is untracked.
        assert_eq!(archive.len(), 2);
        for (name, expected) in [("a.cue", SOURCE), ("b.txt", "tracked")] {
            let mut file = archive.by_name(name).unwrap();
            assert_eq!(file.compression(), zip::CompressionMethod::Deflated);
            let mut content = String::new();
            file.read_to_string(&mut content).unwrap();
            assert_eq!(content, expected);
        }
    }

    fn result(id: u8, message: &str) -> Message {
        let mut buf = vec![3, 0, 0, 0, 1, id, 0, 0, 0, 1];
        buf.extend(u32::try_from(message.len()).unwrap().to_be_bytes());
        buf.extend(message.as_bytes());
        buf.extend(1u32.to_be_bytes());
        buf.extend(5u32.to_be_bytes());
        buf.extend(b"a.cue");
        buf.extend(
            u32::try_from(SOURCE.find("42").unwrap())
                .unwrap()
                .to_be_bytes(),
        );
        Message::binary(buf)
    }

    fn wait(input: &mut ChildStdin, replies: &Receiver<Value>, id: &str) -> Value {
        let until = Instant::now() + TIMEOUT;
        loop {
            let msg = replies
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .unwrap();
            assert!(msg.get("error").is_none(), "{msg}");
            if msg["method"] == "workspace/codeLens/refresh" {
                send(&mut *input, json!({"id":msg["id"],"result":null}));
                if id == "refresh" {
                    return Value::Null;
                }
            } else if msg["method"] == "textDocument/publishDiagnostics" {
                if msg["params"]["diagnostics"] != json!([]) {
                    assert_eq!(id, "errors", "{msg}");
                    return msg["params"].clone();
                }
            } else if msg["id"] == id {
                return msg["result"].clone();
            }
        }
    }

    #[test]
    fn validate_tracked_overlay() {
        let dir = std::env::temp_dir().join(format!("cuecue-validator-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let commit = repository(&dir);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        fs::write(dir.join("settings.cue"),format!("activeProfile: \"local\"\nprofiles: local: {{serverURL: \"ws://{address}/\", token: \"local-fixture\"}}\n")).unwrap();
        let uri = format!("file://{}/a.cue", dir.display()).replace(' ', "%20");
        let mut child = server()
            .current_dir(&dir)
            .args(["--extconfig", "settings.cue"])
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (sender, replies) = mpsc::sync_channel(8);
        let reader = std::thread::spawn(move || {
            while !output.fill_buf().unwrap().is_empty() {
                if sender.send(receive(&mut output)).is_err() {
                    break;
                }
            }
        });
        send(
            &mut input,
            json!({"method":"initialize","params":{"capabilities":{"workspace":{"codeLens":{"refreshSupport":true}}}},"id":"init"}),
        );
        let init = wait(&mut input, &replies, "init");
        assert_eq!(
            init["capabilities"]["executeCommandProvider"]["commands"],
            json!(["cuelsp.externalvalidate"])
        );
        send(&mut input, json!({"method":"initialized","params":{}}));
        send(&mut input, open(&uri, SOURCE, 7));
        let mut ws = accept(&listener);
        let lens = |id: &str| json!({"method":"textDocument/codeLens","id":id,"params":{"textDocument":{"uri":uri}}});
        send(&mut input, lens("lens"));
        let actions = wait(&mut input, &replies, "lens");
        let command = json!({"title":"Run external validators","command":"cuelsp.externalvalidate","arguments":[uri]});
        assert_eq!(actions[0]["command"], command);
        send(
            &mut input,
            json!({"method":"workspace/executeCommand","id":"run","params":command}),
        );
        assert_eq!(wait(&mut input, &replies, "run"), Value::Null);
        let msg = ws.read().unwrap();
        assert!(msg.is_binary());
        check_snapshot(&msg.into_data(), &commit);
        ws.send(result(b'0', "stale")).unwrap();
        ws.send(result(b'1', "bad value")).unwrap();
        ws.send(Message::binary(vec![4, 0, 0, 0, 1, b'1'])).unwrap();
        let diagnostics = wait(&mut input, &replies, "errors");
        assert_eq!(diagnostics["uri"], uri);
        assert_eq!(diagnostics["version"], 7);
        let errors = diagnostics["diagnostics"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["message"], "bad value");
        assert_eq!(
            errors[0]["range"]["start"],
            json!({"line":0,"character":SOURCE[..SOURCE.find("42").unwrap()].encode_utf16().count()})
        );
        send(&mut input, lens("clean"));
        assert_eq!(wait(&mut input, &replies, "clean"), Value::Null);
        ws.send(Message::binary(vec![1])).unwrap();
        wait(&mut input, &replies, "refresh");
        send(&mut input, lens("dirty"));
        assert_eq!(wait(&mut input, &replies, "dirty"), actions);
        send(&mut input, json!({"method":"shutdown","id":"stop"}));
        wait(&mut input, &replies, "stop");
        send(input, json!({"method":"exit"}));
        drop(ws);
        assert!(child.wait().unwrap().success());
        reader.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
