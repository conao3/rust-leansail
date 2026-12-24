use std::collections::HashSet;

use serde_json::{Value, json};

use crate::capabilities::Capabilities;
use crate::lifecycle::model::{self, Event, Phase, RequestError};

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
            if !model::client_response_accepted(self.phase) {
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
                let code = match model::request_error(self.phase, event) {
                    RequestError::NotInitialized => -32002,
                    RequestError::Invalid => -32600,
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
            _ => model::notification_accepted(self.phase),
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
        let initialize = self.initialize.as_ref() == Some(id);
        if initialize {
            self.initialize = None;
        } else if self.shutdown.as_ref() == Some(id) {
            self.shutdown = None;
        } else {
            return Action::Forward;
        }
        let success = message.get("error").is_none();
        // The client must not see a lifecycle reply that the model rejects.
        if self.advance(model::response_event(initialize, success)) {
            Action::Forward
        } else {
            Action::Drop
        }
    }

    pub fn ready(&self) -> bool {
        matches!(self.phase, Phase::Ready)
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
    fn only_early_requests_other_than_initialize_report_not_initialized() {
        fn code(gate: &mut Gate, method: &str) -> Value {
            let Action::Reply(reply) = gate.client(&json!({"id":9,"method":method})) else {
                panic!("expected {method} to be rejected")
            };
            reply["error"]["code"].clone()
        }

        let mut gate = Gate::new();
        assert_eq!(code(&mut gate, "shutdown"), -32002);
        gate.client(&json!({"id":1,"method":"initialize"}));
        assert_eq!(code(&mut gate, "initialize"), -32600);
        assert_eq!(code(&mut gate, "textDocument/hover"), -32002);
        gate.server(&json!({"id":1,"result":{}}));
        assert_eq!(code(&mut gate, "initialize"), -32600);
        assert_eq!(code(&mut gate, "textDocument/hover"), -32002);
        gate.client(&json!({"method":"initialized"}));
        assert_eq!(code(&mut gate, "initialize"), -32600);
        gate.client(&json!({"id":2,"method":"shutdown"}));
        assert_eq!(code(&mut gate, "textDocument/hover"), -32600);
    }

    #[test]
    fn lifecycle_replies_rejected_by_the_model_are_dropped() {
        let mut gate = Gate::new();
        gate.client(&json!({"id":1,"method":"initialize"}));
        gate.client(&json!({"method":"exit"}));
        assert!(matches!(
            gate.server(&json!({"id":1,"result":{}})),
            Action::Drop
        ));
        assert!(gate.exited());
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
