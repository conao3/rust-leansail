use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

leanfran::lean! {
    pub mod model;
    r#"
    def restartWorker (crashed opened request : Bool) : Bool :=
      crashed && opened && request

    inductive ResponseDecision where
      | forward | cancelled | modified
      deriving DecidableEq, Repr

    def responseDecision (cancelled sameVersion : Bool) : ResponseDecision :=
      if cancelled then .cancelled else if sameVersion then .forward else .modified

    inductive FatalDecision where
      | ignore | markCrashed | restartNow
      deriving DecidableEq, Repr

    def fatalDecision (matchesVersion hasPending : Bool) : FatalDecision :=
      if !matchesVersion then .ignore
      else if hasPending then .restartNow
      else .markCrashed

    theorem cancelled_response_is_rejected (sameVersion : Bool) :
        responseDecision true sameVersion = .cancelled := by
      rfl

    theorem stale_response_is_rejected : responseDecision false false = .modified := by
      rfl

    theorem forwarded_response_is_current (cancelled sameVersion : Bool)
        (h : responseDecision cancelled sameVersion = .forward) :
        cancelled = false ∧ sameVersion = true := by
      cases cancelled <;> cases sameVersion <;> simp_all [responseDecision]

    theorem restart_requires_crash (opened request : Bool) :
        restartWorker false opened request = false := by
      simp [restartWorker]

    theorem restart_requires_open_request (crashed opened request : Bool)
        (h : restartWorker crashed opened request = true) :
        opened = true ∧ request = true := by
      cases crashed <;> cases opened <;> cases request <;> simp_all [restartWorker]

    theorem crashed_open_request_restarts : restartWorker true true true = true := by
      rfl

    theorem stale_fatal_is_ignored (hasPending : Bool) :
        fatalDecision false hasPending = .ignore := by
      rfl

    theorem idle_fatal_marks_crashed :
        fatalDecision true false = .markCrashed := by
      rfl

    theorem pending_fatal_restarts_now :
        fatalDecision true true = .restartNow := by
      rfl

    theorem restart_now_requires_match_and_pending (matchesVersion hasPending : Bool)
        (h : fatalDecision matchesVersion hasPending = .restartNow) :
        matchesVersion = true ∧ hasPending = true := by
      cases matchesVersion <;> cases hasPending <;> simp_all [fatalDecision]
    "#
}

#[derive(Debug, PartialEq, Eq)]
pub enum ServerAction {
    None,
    Rewrite(Value),
    Restart(Value),
}

#[derive(Clone, Default)]
pub struct Recovery {
    versions: HashMap<String, (Value, u64)>,
    crashed: HashSet<String>,
    revision: u64,
    pending: Vec<Pending>,
}

#[derive(Clone)]
struct Pending {
    id: Value,
    document: Option<(String, u64)>,
    cancellable: bool,
    cancelled: bool,
}

fn document_uri(message: &Value) -> Option<&str> {
    [
        "/params/textDocument/uri",
        "/params/uri",
        "/params/data/uri",
        "/params/data/params/textDocument/uri",
        "/params/item/uri",
        "/params/module/uri",
    ]
    .iter()
    .find_map(|path| message.pointer(path).and_then(Value::as_str))
}

fn synthetic_restart(uri: &str, version: &Value) -> Value {
    json!({"jsonrpc":"2.0", "method":"textDocument/didChange",
        "params":{"textDocument":{"uri":uri,"version":version},
            "contentChanges":[{"range":{"start":{"line":0,"character":0},
                "end":{"line":0,"character":0}},"text":""}]}})
}

impl Recovery {
    pub fn server(&mut self, message: &Value) -> ServerAction {
        if message.get("method").is_none() {
            let Some(index) = self
                .pending
                .iter()
                .position(|p| Some(&p.id) == message.get("id"))
            else {
                return ServerAction::None;
            };
            let pending = self.pending.remove(index);
            let same_version = pending.document.as_ref().is_none_or(|(uri, revision)| {
                self.versions
                    .get(uri)
                    .is_some_and(|(_, current)| current == revision)
            });
            let code = match model::response_decision(pending.cancelled, same_version) {
                model::ResponseDecision::Forward => return ServerAction::None,
                model::ResponseDecision::Cancelled => -32800,
                model::ResponseDecision::Modified => -32801,
            };
            return ServerAction::Rewrite(json!({"jsonrpc":"2.0", "id":pending.id,
                "error":{"code":code,"message":"Request was cancelled or the document changed"}}));
        }
        if message["method"] != "$/lean/fileProgress" {
            return ServerAction::None;
        }
        if let (Some(uri), Some(processing)) = (
            message["params"]["textDocument"]["uri"].as_str(),
            message["params"]["processing"].as_array(),
        ) && processing.iter().any(|entry| entry["kind"] == 2)
        {
            let current = self.versions.get(uri);
            let matches_version = current.is_some_and(|(version, _)| {
                Some(version) == message["params"]["textDocument"].get("version")
            });
            let has_pending = current.is_some_and(|(_, current_rev)| {
                self.pending.iter().any(|pending| {
                    pending
                        .document
                        .as_ref()
                        .is_some_and(|(doc_uri, rev)| doc_uri == uri && rev == current_rev)
                })
            });
            match model::fatal_decision(matches_version, has_pending) {
                model::FatalDecision::Ignore => {}
                model::FatalDecision::MarkCrashed => {
                    self.crashed.insert(uri.to_owned());
                }
                model::FatalDecision::RestartNow => {
                    self.crashed.remove(uri);
                    return ServerAction::Restart(synthetic_restart(uri, &self.versions[uri].0));
                }
            }
        }
        ServerAction::None
    }

    pub fn has_pending(&self, id: &Value) -> bool {
        self.pending.iter().any(|pending| &pending.id == id)
    }

    pub fn fail_pending(&mut self) -> impl Iterator<Item = Value> + '_ {
        self.pending.drain(..).map(|pending| pending.id)
    }

    #[cfg(test)]
    pub(crate) fn pending_ids(&self) -> Vec<Value> {
        self.pending.iter().map(|p| p.id.clone()).collect()
    }

    #[cfg(test)]
    pub(crate) fn is_crashed(&self, uri: &str) -> bool {
        self.crashed.contains(uri)
    }

    pub fn observe_cancellation(&mut self, message: &Value) {
        if message["method"] == "$/cancelRequest"
            && message.get("id").is_none()
            && let Some(id) = message.pointer("/params/id")
            && let Some(pending) = self.pending.iter_mut().find(|pending| &pending.id == id)
            && pending.cancellable
        {
            pending.cancelled = true;
        }
    }

    pub fn client(&mut self, message: &Value) -> Option<Value> {
        let method = message["method"].as_str()?;
        let params = &message["params"];
        if let Some(id) = message.get("id") {
            // Lifecycle replies must reflect what the backend actually did.
            let cancellable = !matches!(method, "initialize" | "shutdown");
            let document = if cancellable {
                document_uri(message).and_then(|uri| {
                    self.versions
                        .get(uri)
                        .map(|(_, revision)| (uri.to_owned(), *revision))
                })
            } else {
                None
            };
            self.pending.push(Pending {
                id: id.clone(),
                document,
                cancellable,
                cancelled: false,
            });
        }
        let uri = document_uri(message)?;
        match method {
            "textDocument/didOpen" | "textDocument/didChange" => {
                let version = &params["textDocument"]["version"];
                let valid_version = version.is_i64() || version.is_u64();
                let has_changes = method == "textDocument/didOpen"
                    || params["contentChanges"]
                        .as_array()
                        .is_some_and(|changes| !changes.is_empty());
                if valid_version && has_changes {
                    self.revision += 1;
                    self.versions
                        .insert(uri.to_owned(), (version.clone(), self.revision));
                    self.crashed.remove(uri);
                }
                None
            }
            "textDocument/didClose" => {
                self.versions.remove(uri);
                self.crashed.remove(uri);
                None
            }
            _ if model::restart_worker(
                self.crashed.contains(uri),
                self.versions.contains_key(uri),
                message.get("id").is_some(),
            ) =>
            {
                self.crashed.remove(uri);
                Some(synthetic_restart(uri, &self.versions[uri].0))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(recovery: &mut Recovery, uri: &str) {
        recovery.client(&json!({"method":"textDocument/didOpen",
            "params":{"textDocument":{"uri":uri,"version":1}}}));
    }

    #[test]
    fn cancellation_distinguishes_string_ids_and_server_requests() {
        let mut recovery = Recovery::default();
        open(&mut recovery, "file:///a.lean");
        for id in [json!(7), json!("7")] {
            recovery.client(&json!({"method":"textDocument/hover","id":id,
                "params":{"textDocument":{"uri":"file:///a.lean"}}}));
        }
        assert_eq!(
            recovery.server(&json!({"method":"workspace/inlayHint/refresh","id":"7"})),
            ServerAction::None
        );
        recovery.observe_cancellation(&json!({"method":"$/cancelRequest","params":{"id":"7"}}));
        assert_eq!(
            recovery.server(&json!({"id":7,"result":"current"})),
            ServerAction::None
        );
        let ServerAction::Rewrite(cancelled) =
            recovery.server(&json!({"id":"7","result":"obsolete"}))
        else {
            panic!("expected cancelled rewrite")
        };
        assert_eq!(cancelled["error"]["code"], -32800);
        assert_eq!(
            cancelled["error"]["message"],
            "Request was cancelled or the document changed"
        );
        assert_eq!(recovery.fail_pending().count(), 0);
    }

    #[test]
    fn editing_and_reopening_invalidate_only_their_own_requests() {
        let mut recovery = Recovery::default();
        for uri in ["file:///a.lean", "file:///b.lean"] {
            open(&mut recovery, uri);
            recovery.client(&json!({"method":"textDocument/hover","id":uri,
                "params":{"textDocument":{"uri":uri}}}));
        }
        recovery.client(&json!({"method":"textDocument/didChange",
            "params":{"textDocument":{"uri":"file:///a.lean","version":2},
                "contentChanges":[{"text":"def changed := 1"}]}}));
        let ServerAction::Rewrite(modified) =
            recovery.server(&json!({"id":"file:///a.lean","result":"obsolete"}))
        else {
            panic!("expected modified rewrite")
        };
        assert_eq!(modified["error"]["code"], -32801);
        assert_eq!(
            recovery.server(&json!({"id":"file:///b.lean","result":"current"})),
            ServerAction::None
        );
        recovery.client(&json!({"method":"completionItem/resolve","id":3,
            "params":{"data":{"uri":"file:///a.lean"}}}));
        recovery.client(&json!({"method":"textDocument/didClose",
            "params":{"textDocument":{"uri":"file:///a.lean"}}}));
        open(&mut recovery, "file:///a.lean");
        let ServerAction::Rewrite(reopened) = recovery.server(&json!({"id":3,"result":"obsolete"}))
        else {
            panic!("expected reopened rewrite")
        };
        assert_eq!(reopened["error"]["code"], -32801);
    }

    #[test]
    fn fatal_progress_restarts_once_for_a_current_open_document() {
        let mut recovery = Recovery::default();
        open(&mut recovery, "file:///a.lean");
        let request = json!({"method":"textDocument/hover","id":1,
            "params":{"textDocument":{"uri":"file:///a.lean"}}});
        assert_eq!(
            recovery.server(&json!({"method":"$/lean/fileProgress",
                "params":{"textDocument":{"uri":"file:///a.lean","version":0},
                    "processing":[{"kind":2}]}})),
            ServerAction::None
        );
        assert!(recovery.client(&request).is_none());
        // Complete the in-flight request before the idle crash check.
        assert_eq!(
            recovery.server(&json!({"id":1,"result":"ok"})),
            ServerAction::None
        );
        assert_eq!(
            recovery.server(&json!({"method":"$/lean/fileProgress",
                "params":{"textDocument":{"uri":"file:///a.lean","version":1},
                    "processing":[{"kind":2}]}})),
            ServerAction::None
        );
        recovery.client(&json!({"method":"textDocument/didChange",
            "params":{"textDocument":{"uri":"file:///a.lean","version":2},"contentChanges":[]}}));
        let restart = recovery.client(&request).unwrap();
        assert_eq!(restart["params"]["textDocument"]["version"], 1);
        assert_eq!(restart["params"]["contentChanges"][0]["text"], "");
        assert!(recovery.client(&request).is_none());
    }

    #[test]
    fn fatal_progress_with_in_flight_request_restarts_immediately() {
        let mut recovery = Recovery::default();
        open(&mut recovery, "file:///a.lean");
        let request = json!({"method":"textDocument/hover","id":1,
            "params":{"textDocument":{"uri":"file:///a.lean"}}});
        assert!(recovery.client(&request).is_none());
        let ServerAction::Restart(restart) = recovery.server(&json!({
            "method":"$/lean/fileProgress",
            "params":{"textDocument":{"uri":"file:///a.lean","version":1},
                "processing":[{"kind":2}]}
        })) else {
            panic!("expected immediate restart when a request is already in flight")
        };
        assert_eq!(restart["params"]["textDocument"]["version"], 1);
        assert_eq!(restart["params"]["contentChanges"][0]["text"], "");
        assert!(!recovery.is_crashed("file:///a.lean"));
    }

    #[test]
    fn non_integer_versions_do_not_corrupt_document_or_crash_state() {
        let mut recovery = Recovery::default();
        open(&mut recovery, "file:///a.lean");
        assert_eq!(
            recovery.server(&json!({
                "method": "$/lean/fileProgress",
                "params": {
                    "textDocument": {"uri": "file:///a.lean", "version": 1},
                    "processing": [{"kind": 2}]
                }
            })),
            ServerAction::None
        );
        assert!(recovery.is_crashed("file:///a.lean"));

        for bad_version in [json!(null), json!("2"), json!(1.5), json!({})] {
            assert!(
                recovery
                    .client(&json!({
                        "method": "textDocument/didChange",
                        "params": {
                            "textDocument": {"uri": "file:///a.lean", "version": bad_version},
                            "contentChanges": [{"text": "def a := 2"}]
                        }
                    }))
                    .is_none()
            );
            assert!(
                recovery
                    .client(&json!({
                        "method": "textDocument/didOpen",
                        "params": {
                            "textDocument": {"uri": "file:///a.lean", "version": bad_version, "text": "def a := 2"}
                        }
                    }))
                    .is_none()
            );
        }
        assert!(recovery.is_crashed("file:///a.lean"));
        let restart = recovery
            .client(&json!({
                "method": "textDocument/hover",
                "id": 9,
                "params": {"textDocument": {"uri": "file:///a.lean"}}
            }))
            .expect("valid hover must still restart from version 1");
        assert_eq!(restart["params"]["textDocument"]["version"], 1);
    }
}
