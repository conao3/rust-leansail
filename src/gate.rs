use std::collections::HashSet;

use serde_json::{Value, json};

use crate::capabilities::Capabilities;
use crate::lifecycle::model::{self, Event, Phase};

pub enum Action {
    Forward,
    Drop,
    Reply(Value),
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ServerRequestKey {
    Int(i128),
    Str(String),
}

fn server_request_key(id: &Value) -> Option<ServerRequestKey> {
    if let Some(n) = id.as_i64() {
        Some(ServerRequestKey::Int(i128::from(n)))
    } else if let Some(n) = id.as_u64() {
        Some(ServerRequestKey::Int(i128::from(n)))
    } else {
        id.as_str().map(|s| ServerRequestKey::Str(s.to_owned()))
    }
}

#[derive(Clone)]
pub struct Gate {
    phase: Phase,
    initialize: Option<Value>,
    shutdown: Option<Value>,
    capabilities: Capabilities,
    server_requests: HashSet<ServerRequestKey>,
}

impl Gate {
    pub fn new() -> Self {
        Self {
            phase: Phase::Fresh,
            initialize: None,
            shutdown: None,
            capabilities: Capabilities::new(Value::Null),
            server_requests: HashSet::new(),
        }
    }

    fn advance(&mut self, event: Event) -> bool {
        if let Some(phase) = model::transition(self.phase, event) {
            self.phase = phase;
            true
        } else {
            false
        }
    }

    pub fn client(&mut self, message: &Value) -> Action {
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            if !matches!(
                self.phase,
                Phase::Running | Phase::Stopping | Phase::Stopped
            ) {
                return Action::Drop;
            }
            let Some(key) = message.get("id").and_then(server_request_key) else {
                return Action::Drop;
            };
            return if self.server_requests.remove(&key) {
                Action::Forward
            } else {
                Action::Drop
            };
        };
        if let Some(id) = message.get("id") {
            let event = match method {
                "initialize" => Event::Initialize,
                "shutdown" => Event::Shutdown,
                _ => Event::Request,
            };
            if !self.advance(event) {
                let code = if matches!(
                    self.phase,
                    Phase::Fresh | Phase::Initializing | Phase::Ready
                ) {
                    -32002
                } else {
                    -32600
                };
                return Action::Reply(json!({"jsonrpc":"2.0", "id":id,
                    "error":{"code":code, "message":"Request is not valid in the current lifecycle phase"}}));
            }
            match method {
                "initialize" => {
                    self.initialize = Some(id.clone());
                    self.capabilities =
                        Capabilities::new(message["params"]["capabilities"].clone());
                }
                "shutdown" => self.shutdown = Some(id.clone()),
                _ => {}
            }
            return Action::Forward;
        }
        let accepted = match method {
            "initialized" => self.advance(Event::Initialized),
            "exit" => self.advance(Event::Exit),
            _ => matches!(self.phase, Phase::Running),
        };
        if accepted {
            Action::Forward
        } else {
            Action::Drop
        }
    }

    pub fn server(&mut self, message: &Value) -> Action {
        if message.get("method").is_some() {
            let action = self.capabilities.server(message);
            if matches!(action, Action::Forward)
                && let Some(key) = message.get("id").and_then(server_request_key)
            {
                self.server_requests.insert(key);
            }
            return action;
        }
        let Some(id) = message.get("id") else {
            return Action::Forward;
        };
        let success = message.get("error").is_none();
        if self.initialize.as_ref() == Some(id) {
            self.advance(if success {
                Event::InitializeOk
            } else {
                Event::InitializeError
            });
            self.initialize = None;
        } else if self.shutdown.as_ref() == Some(id) {
            self.advance(if success {
                Event::ShutdownOk
            } else {
                Event::ShutdownError
            });
            self.shutdown = None;
        }
        Action::Forward
    }

    pub fn exited(&self) -> bool {
        matches!(self.phase, Phase::Exited)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_matches_string_ids_and_rejects_requests_after_shutdown() {
        let mut gate = Gate::new();
        assert!(matches!(
            gate.client(&json!({"id":1,"method":"textDocument/hover"})),
            Action::Reply(_)
        ));
        assert!(matches!(
            gate.client(&json!({"id":"init","method":"initialize"})),
            Action::Forward
        ));
        gate.server(&json!({"id":"unrelated","result":null}));
        assert!(matches!(
            gate.client(&json!({"method":"initialized"})),
            Action::Drop
        ));
        gate.server(&json!({"id":"init","result":{"capabilities":{}}}));
        assert!(matches!(
            gate.client(&json!({"method":"initialized"})),
            Action::Forward
        ));
        assert!(matches!(
            gate.client(&json!({"id":2,"method":"textDocument/hover"})),
            Action::Forward
        ));
        assert!(matches!(
            gate.client(&json!({"id":3,"method":"shutdown"})),
            Action::Forward
        ));
        gate.server(&json!({"id":3,"result":null}));
        assert!(matches!(
            gate.client(&json!({"id":4,"method":"textDocument/hover"})),
            Action::Reply(_)
        ));
        assert!(matches!(
            gate.client(&json!({"method":"exit"})),
            Action::Forward
        ));
    }

    #[test]
    fn client_responses_require_active_phase_and_forwarded_server_request() {
        let mut gate = Gate::new();
        // Fresh phase drops unsolicited responses.
        assert!(matches!(
            gate.client(&json!({"id": 0, "result": null})),
            Action::Drop
        ));
        assert!(matches!(
            gate.client(&json!({"id": 1, "method": "initialize"})),
            Action::Forward
        ));
        // Initializing phase drops unsolicited responses.
        assert!(matches!(
            gate.client(&json!({"id": 0, "result": null})),
            Action::Drop
        ));
        gate.server(&json!({"id": 1, "result": {"capabilities": {}}}));
        // Ready phase drops unsolicited responses before initialized.
        assert!(matches!(
            gate.client(&json!({"id": 0, "result": null})),
            Action::Drop
        ));
        assert!(matches!(
            gate.client(&json!({"method": "initialized"})),
            Action::Forward
        ));
        // Running phase drops unknown or locally-handled server request IDs.
        assert!(matches!(
            gate.client(&json!({"id": 99, "result": null})),
            Action::Drop
        ));
        assert!(matches!(
            gate.server(&json!({"id": 7, "method": "workspace/semanticTokens/refresh"})),
            Action::Reply(_)
        ));
        assert!(matches!(
            gate.client(&json!({"id": 7, "result": null})),
            Action::Drop
        ));
        // Forwarded server requests allow exactly one matching response, including in Stopped.
        assert!(matches!(
            gate.server(&json!({"id": 7, "method": "$/lean/extension"})),
            Action::Forward
        ));
        assert!(matches!(
            gate.server(&json!({"id": "late", "method": "$/lean/extension"})),
            Action::Forward
        ));
        assert!(matches!(
            gate.client(&json!({"id": "7", "result": null})),
            Action::Drop
        ));
        assert!(matches!(
            gate.client(&json!({"id": 7, "result": null})),
            Action::Forward
        ));
        assert!(matches!(
            gate.client(&json!({"id": 7, "result": null})),
            Action::Drop
        ));
        assert!(matches!(
            gate.client(&json!({"id": 2, "method": "shutdown"})),
            Action::Forward
        ));
        gate.server(&json!({"id": 2, "result": null}));
        assert!(matches!(
            gate.client(&json!({"id": "late", "result": null})),
            Action::Forward
        ));
        assert!(matches!(
            gate.client(&json!({"method": "exit"})),
            Action::Forward
        ));
        assert!(matches!(
            gate.client(&json!({"id": "late", "result": null})),
            Action::Drop
        ));
    }
}
