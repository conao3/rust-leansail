mod workspace;

use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use workspace::Workspace;

use crate::ServeOptions;

const VERSION: &str = "2025-06-18";

fn tools() -> Value {
    let path =
        json!({"type":"string","description":"Existing .lean file relative to the workspace"});
    let offset = json!({"type":"integer","minimum":0,"maximum":2147483647});
    let position = json!({"path":path,"line":offset,"character":offset});
    let mut tools = Vec::new();
    for (name, description, properties) in [
        (
            "status",
            "Report workspace root and open document versions",
            json!({}),
        ),
        (
            "diagnostics",
            "Wait for Lean diagnostics and return the current version",
            json!({"path":path}),
        ),
        (
            "hover",
            "Hover at a zero-based line and UTF-16 character",
            position.clone(),
        ),
        (
            "goal_state",
            "Show Lean goals at a zero-based line and UTF-16 character",
            position,
        ),
        (
            "apply_checked_edit",
            "Replace the full file at the diagnostics version and save only if Lean reports no errors",
            json!({"path":path,"version":{"type":"integer","minimum":1},"text":{"type":"string"}}),
        ),
    ] {
        let required: Vec<_> = properties.as_object().unwrap().keys().collect();
        tools.push(json!({"name":name,"description":description,"inputSchema":{
            "type":"object","properties":properties,"required":required,"additionalProperties":false
        }}));
    }
    json!({"tools":tools})
}

fn valid_arguments(schema: &Value, args: &Value) -> bool {
    let Some(args) = args.as_object() else {
        return false;
    };
    let fields = schema["properties"].as_object().unwrap();
    args.len() == fields.len()
        && fields.iter().all(|(key, field)| {
            args.get(key).is_some_and(|v| match field["type"].as_str() {
                Some("integer") => v.as_u64().is_some_and(|n| {
                    n >= field["minimum"].as_u64().unwrap()
                        && n <= field["maximum"].as_u64().unwrap_or(u64::MAX)
                }),
                _ => v.is_string(),
            })
        })
}

#[derive(Default)]
enum Phase {
    #[default]
    Fresh,
    Initializing,
    Ready,
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn dispatch(
    phase: &mut Phase,
    msg: Value,
    call: impl FnOnce(&str, &Value) -> io::Result<Value>,
) -> Option<Value> {
    let id = &msg["id"];
    let method = msg["method"].as_str();
    if msg["jsonrpc"] != "2.0"
        || method.is_none()
        || !(id.is_null() || id.is_string() || id.is_i64() || id.is_u64())
    {
        return Some(error(&Value::Null, -32600, "Invalid Request"));
    }
    let method = method.unwrap();
    if msg.get("id").is_none() {
        if method == "notifications/initialized" && matches!(phase, Phase::Initializing) {
            *phase = Phase::Ready;
        }
        return None;
    }
    let invalid = || Some(error(id, -32602, "Invalid params"));
    if msg.get("params").is_some_and(|p| !p.is_object()) {
        return invalid();
    }
    let params = &msg["params"];
    let result = match method {
        "ping" => json!({}),
        "initialize" if matches!(phase, Phase::Fresh) => {
            let Some(requested) = params["protocolVersion"].as_str() else {
                return invalid();
            };
            let version = match requested {
                "2024-11-05" | "2025-03-26" | VERSION | "2025-11-25" => requested,
                _ => VERSION,
            };
            *phase = Phase::Initializing;
            json!({
                "protocolVersion":version,
                "capabilities":{"tools":{}},
                "serverInfo":{"name":"leansail","version":env!("CARGO_PKG_VERSION")}
            })
        }
        "initialize" => return Some(error(id, -32600, "Already initialized")),
        _ if !matches!(phase, Phase::Ready) => {
            return Some(error(id, -32002, "Server not initialized"));
        }
        "tools/list" => tools(),
        "tools/call" => {
            let list = tools();
            let Some(tool) = list["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == params["name"])
            else {
                return invalid();
            };
            let empty = json!({});
            let args = params.get("arguments").unwrap_or(&empty);
            if !valid_arguments(&tool["inputSchema"], args) {
                return invalid();
            }
            let (text, failed) = match call(tool["name"].as_str().unwrap(), args) {
                Ok(value) => (value.to_string(), value["applied"] == false),
                Err(e) => (e.to_string(), true),
            };
            json!({"content":[{"type":"text","text":text}],"isError":failed})
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub(super) fn run(options: ServeOptions) -> io::Result<i32> {
    let mut phase = Phase::default();
    let mut workspace = None;
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().split(b'\n') {
        let reply = match serde_json::from_slice(&line?) {
            Ok(msg) => dispatch(&mut phase, msg, |name, args| {
                if workspace.is_none() {
                    workspace = Some(Workspace::start(&options)?);
                }
                workspace.as_mut().unwrap().call(name, args)
            }),
            Err(_) => Some(error(&Value::Null, -32700, "Parse error")),
        };
        if let Some(reply) = reply {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_preserves_string_ids_and_tool_errors() {
        let request = json!({
            "jsonrpc":"2.0", "id":"007", "method":"tools/call",
            "params":{"name":"status"}
        });
        let reply = dispatch(&mut Phase::Ready, request, |name, args| {
            assert_eq!(name, "status");
            assert_eq!(args, &json!({}));
            Err(io::Error::other("backend unavailable"))
        })
        .unwrap();
        assert_eq!(reply["id"], "007");
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(reply["result"]["content"][0]["text"], "backend unavailable");
    }

    #[test]
    fn dispatch_validates_before_calling_workspace() {
        let send = |phase: &mut Phase, name: &str, args: Value| {
            let request = json!({
                "jsonrpc":"2.0", "id":"a", "method":"tools/call",
                "params":{"name":name, "arguments":args}
            });
            dispatch(phase, request, |_, _| panic!("unexpected call")).unwrap()
        };
        let early = send(&mut Phase::Fresh, "status", json!({}));
        assert_eq!(early["error"]["code"], -32002);
        let mut phase = Phase::Ready;
        for (name, args) in [
            ("unknown", json!({})),
            ("hover", json!({"path":"a","line":1,"character":-1})),
            ("apply_checked_edit", json!({"path":"a","text":""})),
            ("status", json!({"extra":1})),
        ] {
            let reply = send(&mut phase, name, args);
            assert_eq!(reply["error"]["code"], -32602);
        }
    }
}
