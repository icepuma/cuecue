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

fn editor(args: &[&str]) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cuecue"))
        .arg("lsp")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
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
            "formatting" => assert!(result[0]["newText"].as_str().unwrap().contains(" 1")),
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_cuecue"))
        .arg("lsp")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    send(
        &mut input,
        json!({"method":"initialize","id":"init","params":{"capabilities":{
            "workspace":{"workspaceEdit":{"documentChanges":true}},
            "textDocument":{"rename":{"prepareSupport":true}}
        }}}),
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
    let result = |id: &str| &replies.iter().find(|r| r["id"] == id).unwrap()["result"];
    for (id, line) in [("source", 1), ("guard", 2)] {
        assert_eq!(
            result(id)[0]["range"]["start"],
            json!({"line":line,"character":0})
        );
    }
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
        ],
    );
    fs::remove_dir_all(dir).unwrap();
    let result = |id: &str| &replies.iter().find(|r| r["id"] == id).unwrap()["result"];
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
