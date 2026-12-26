use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[test]
fn stdio_session_uses_one_host_and_rolls_back_rejected_edits() {
    let root = std::env::temp_dir().join(format!("leansail-mcp-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = "Test File.lean";
    let source = root.join(path);
    fs::write(&source, "original").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_leansail"))
        .args([
            "mcp",
            "--backend",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/mock_mcp_backend.py"),
        ])
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "invalid").unwrap();
    let position = json!({"path":path,"line":1,"character":2});
    let edit = |version: u64, text: &str| json!({"path":path,"version":version,"text":text});
    let call = |name: &str, args: Value| json!({"method":"tools/call","params":{"name":name,"arguments":args}});
    let requests = [
        json!({"method":"initialize","params":{
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"test","version":"1"}
        }}),
        json!({"method":"notifications/initialized"}),
        json!({"method":"tools/list"}),
        call("diagnostics", json!({"path":path})),
        call("hover", position.clone()),
        call("goal_state", position.clone()),
        call("apply_checked_edit", edit(1, "bad")),
        call("hover", position.clone()),
        call("apply_checked_edit", edit(1, "stale")),
        call("apply_checked_edit", edit(3, "good")),
        call("status", json!({})),
        call("apply_checked_edit", edit(4, "missing")),
        call("hover", position),
        call("apply_checked_edit", edit(6, "race")),
        call("diagnostics", json!({"path":source})),
    ];
    for (id, mut request) in requests.into_iter().enumerate() {
        request["jsonrpc"] = json!("2.0");
        if id != 1 {
            request["id"] = json!(id);
        }
        writeln!(input, "{request}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    let saved = fs::read_to_string(source).unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(output.status.success());
    let replies: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(replies.len(), 15, "{replies:?}");
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[1]["result"]["serverInfo"]["name"], "leansail");
    assert_eq!(replies[2]["result"]["tools"].as_array().unwrap().len(), 5);
    for (id, r) in replies.iter().enumerate().skip(3) {
        assert_eq!(r["id"], id);
        assert_eq!(
            r["result"]["isError"],
            matches!(id, 6 | 8 | 11 | 13 | 14),
            "{r}"
        );
    }
    let content = |id: usize| {
        serde_json::from_str::<Value>(
            replies[id]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    };
    assert_eq!(content(3), json!({"version":1,"diagnostics":[]}));
    assert_eq!(content(4)["contents"], "original");
    assert_eq!(content(5)["goals"], json!(["original"]));
    assert_eq!(content(6)["applied"], false);
    assert_eq!(content(7)["contents"], "original");
    assert_eq!(content(9)["applied"], true);
    assert_eq!(
        content(10)["versions"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap(),
        4
    );
    assert_eq!(content(12)["contents"], "good");
    assert_eq!(saved, "external");
}

#[cfg(target_os = "linux")]
#[test]
fn status_reports_a_root_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;

    let mut name = format!("leansail-mcp-root-{}-", std::process::id()).into_bytes();
    name.push(0xff);
    let root = std::env::temp_dir().join(std::ffi::OsStr::from_bytes(&name));
    fs::create_dir(&root).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_leansail"))
        .args([
            "mcp",
            "--backend",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/mock_mcp_backend.py"),
        ])
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for request in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18", "capabilities":{},
            "clientInfo":{"name":"test","version":"1"}
        }}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"status","arguments":{}}}),
    ] {
        writeln!(input, "{request}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let reply: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(reply["id"], 2);
    assert_eq!(reply["result"]["isError"], false, "{reply}");
}
