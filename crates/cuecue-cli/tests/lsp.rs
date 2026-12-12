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
            "hover" => assert!(
                result["contents"]["value"]
                    .as_str()
                    .unwrap()
                    .contains("a: 1")
            ),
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
