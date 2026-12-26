use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

use crate::{ServeOptions, framing};

fn uri(path: &Path) -> String {
    use std::fmt::Write;
    let mut result = "file://".to_owned();
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            result.push(byte as char);
        } else {
            write!(result, "%{byte:02X}").unwrap();
        }
    }
    result
}

struct Document {
    text: String,
    version: u64,
    diagnostics: Option<Value>,
}

pub(super) struct Workspace {
    root: PathBuf,
    child: Child,
    reader: BufReader<ChildStdout>,
    next_id: u64,
    documents: BTreeMap<String, Document>,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // Closing the host's input starts its bounded backend drain.
        self.child.stdin.take();
        let _ = io::copy(&mut self.reader, &mut io::sink());
        let _ = self.child.wait();
    }
}

impl Workspace {
    pub(super) fn start(options: &ServeOptions) -> io::Result<Self> {
        let root = std::env::current_dir()?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("serve")
            .arg("--shutdown-timeout-ms")
            .arg(options.shutdown_timeout_ms.to_string());
        if let Some(path) = &options.backend.backend {
            command.arg("--backend").arg(path);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut workspace = Self {
            reader: BufReader::new(child.stdout.take().unwrap()),
            child,
            root,
            next_id: 0,
            documents: BTreeMap::new(),
        };
        workspace.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": uri(&workspace.root),
                "capabilities": {}
            }),
        )?;
        workspace.send(json!({"method":"initialized","params":{}}))?;
        Ok(workspace)
    }

    fn send(&mut self, mut message: Value) -> io::Result<()> {
        message["jsonrpc"] = json!("2.0");
        framing::write(
            self.child.stdin.as_mut().unwrap(),
            &serde_json::to_vec(&message)?,
        )
    }

    fn request(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.next_id += 1;
        self.send(json!({"id":self.next_id,"method":method,"params":params}))?;
        loop {
            let frame = framing::read(&mut self.reader)?
                .ok_or_else(|| io::Error::other("Lean host closed stdout"))?;
            let message: Value = serde_json::from_slice(&frame)?;
            if let Some(method) = message["method"].as_str() {
                let p = &message["params"];
                if let Some(id) = message.get("id") {
                    let reply = match method {
                        "workspace/configuration" => {
                            json!({"id":id,"result":vec![Value::Null;p["items"].as_array().map_or(0,Vec::len)]})
                        }
                        _ => {
                            json!({"id":id,"error":{"code":-32601,"message":"Method not supported"}})
                        }
                    };
                    self.send(reply)?;
                } else if method == "textDocument/publishDiagnostics"
                    && let Some(doc) = p["uri"].as_str().and_then(|u| self.documents.get_mut(u))
                    && p["version"] == doc.version
                    && p["diagnostics"].is_array()
                {
                    doc.diagnostics = Some(p["diagnostics"].clone());
                }
            } else if message["id"] == self.next_id {
                if let Some(error) = message.get("error") {
                    return Err(io::Error::other(error.to_string()));
                }
                return message
                    .get("result")
                    .cloned()
                    .ok_or_else(|| io::Error::other("Missing LSP result"));
            }
        }
    }

    fn update(&mut self, uri: &str, text: String) -> io::Result<()> {
        let version = self.documents.get(uri).map_or(1, |doc| doc.version + 1);
        let notification = if version == 1 {
            json!({"method":"textDocument/didOpen","params":{
                "textDocument":{"uri":uri,"languageId":"lean4","text":text,"version":version}
            }})
        } else {
            json!({"method":"textDocument/didChange","params":{
                "textDocument":{"uri":uri,"version":version},
                "contentChanges":[{"text":text}]
            }})
        };
        self.send(notification)?;
        self.documents.insert(
            uri.into(),
            Document {
                text,
                version,
                diagnostics: None,
            },
        );
        Ok(())
    }

    fn diagnostics(&mut self, uri: &str) -> io::Result<Value> {
        let doc = &self.documents[uri];
        self.request(
            "textDocument/waitForDiagnostics",
            json!({"uri":uri,"version":doc.version}),
        )?;
        self.documents[uri]
            .diagnostics
            .clone()
            .ok_or_else(|| io::Error::other("Missing diagnostics for the requested version"))
    }

    pub(super) fn call(&mut self, name: &str, args: &Value) -> io::Result<Value> {
        if self.child.try_wait()?.is_some() {
            return Err(io::Error::other("Lean host exited"));
        }
        if name == "status" {
            let versions: BTreeMap<_, _> = self
                .documents
                .iter()
                .map(|(uri, doc)| (uri, doc.version))
                .collect();
            return Ok(json!({"root":self.root.to_string_lossy(),"versions":versions}));
        }
        let relative = Path::new(args["path"].as_str().unwrap());
        if relative.is_absolute() {
            return Err(io::Error::other("Expected a relative path"));
        }
        let path = self.root.join(relative).canonicalize()?;
        if !path.starts_with(&self.root)
            || path.extension().is_none_or(|ext| ext != "lean")
            || !path.is_file()
        {
            return Err(io::Error::other("Expected a workspace-relative Lean file"));
        }
        let uri = uri(&path);
        let text = fs::read_to_string(&path)?;
        if name == "apply_checked_edit" && !self.documents.contains_key(&uri) {
            return Err(io::Error::other(
                "Request diagnostics before editing this file",
            ));
        }
        if self.documents.get(&uri).is_none_or(|doc| doc.text != text) {
            self.update(&uri, text.clone())?;
        }
        let version = self.documents[&uri].version;
        match name {
            "diagnostics" => Ok(json!({"version":version,"diagnostics":self.diagnostics(&uri)?})),
            "hover" | "goal_state" => {
                let method = if name == "hover" {
                    "textDocument/hover"
                } else {
                    "$/lean/plainGoal"
                };
                self.request(
                    method,
                    json!({
                        "textDocument":{"uri":uri},
                        "position":{"line":args["line"],"character":args["character"]}
                    }),
                )
            }
            "apply_checked_edit" => {
                if args["version"] != version {
                    return Err(io::Error::other(format!(
                        "Stale edit, current version is {version}"
                    )));
                }
                let replacement = args["text"].as_str().unwrap();
                self.update(&uri, replacement.to_owned())?;
                let checked = self.diagnostics(&uri).and_then(|diagnostics| {
                    let applied = !diagnostics
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|d| d["severity"].as_u64().is_none_or(|s| s == 1));
                    if applied {
                        save(&path, &text, replacement)?;
                    }
                    Ok((applied, diagnostics))
                });
                if !matches!(checked, Ok((true, _))) {
                    self.update(&uri, text)?;
                }
                let (applied, diagnostics) = checked?;
                Ok(
                    json!({"applied":applied,"version":self.documents[&uri].version,"diagnostics":diagnostics}),
                )
            }
            _ => unreachable!(),
        }
    }
}

fn save(path: &Path, original: &str, replacement: &str) -> io::Result<()> {
    let temp = path.with_extension(format!("lean.{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&temp)?;
    let result = (|| {
        file.set_permissions(path.metadata()?.permissions())?;
        file.write_all(replacement.as_bytes())?;
        if path.canonicalize()? != path || fs::read_to_string(path)? != original {
            return Err(io::Error::other("File changed during Lean check"));
        }
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
