use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerState {
    Running,
    Crashed,
}

#[derive(Debug, Clone)]
pub(super) struct WorkerRequest {
    pub(super) id: Value,
    #[allow(dead_code)]
    pub(super) method: String,
    pub(super) cancelled: bool,
}

#[derive(Debug, Clone)]
pub(super) struct FileWorkerSim {
    pub(super) uri: String,
    pub(super) version: Value,
    pub(super) generation: u64,
    pub(super) state: WorkerState,
    /// Mirrors Watchdog.lean `requestData` (persisted across worker restarts).
    pub(super) request_data: VecDeque<WorkerRequest>,
    /// Requests delivered to the currently running FileWorker process.
    pub(super) worker_inbox: VecDeque<WorkerRequest>,
}

#[derive(Debug, Clone)]
pub(super) struct WatchdogSim {
    pub(super) alive: bool,
    pub(super) initialized: bool,
    pub(super) shut_down: bool,
    pub(super) exited_cleanly: bool,
    pub(super) exit_code: Option<i32>,
    pub(super) workers: BTreeMap<usize, FileWorkerSim>,
    pub(super) next_gen: u64,
    pub(super) pending_server_reqs: VecDeque<Value>,
    pub(super) pending_post_shutdown_notifs: VecDeque<Value>,
    pub(super) server_req_responses: BTreeMap<String, Value>,
    pub(super) restarts: BTreeMap<usize, usize>,
    pub(super) spurious_synthetic_restarts: usize,
    pub(super) emit_initial_progress: bool,
}

impl WatchdogSim {
    pub(super) fn new(
        server_reqs: Vec<Value>,
        post_shutdown_notifs: Vec<Value>,
        emit_initial_progress: bool,
    ) -> Self {
        Self {
            alive: true,
            initialized: false,
            shut_down: false,
            exited_cleanly: false,
            exit_code: None,
            workers: BTreeMap::new(),
            next_gen: 1,
            pending_server_reqs: server_reqs.into(),
            pending_post_shutdown_notifs: post_shutdown_notifs.into(),
            server_req_responses: BTreeMap::new(),
            restarts: BTreeMap::new(),
            spurious_synthetic_restarts: 0,
            emit_initial_progress,
        }
    }
}

impl SimState {
    fn watchdog_write(&mut self, msg: &Value) {
        self.backend_stdout.extend_from_slice(&frame_bytes(msg));
    }

    fn watchdog_start_worker(&mut self, idx: usize, uri: String, version: Value, is_restart: bool) {
        let generation = self.watchdog.next_gen;
        self.watchdog.next_gen += 1;
        let pending_queue = self
            .watchdog
            .workers
            .remove(&idx)
            .map(|fw| fw.request_data)
            .unwrap_or_default();
        if is_restart {
            *self.watchdog.restarts.entry(idx).or_insert(0) += 1;
            if *self.watchdog.restarts.get(&idx).unwrap_or(&0) >= 2 {
                self.sometimes.insert("double_crash_recovered");
            }
        }
        if self.watchdog.emit_initial_progress {
            self.watchdog_write(&json!({
                "jsonrpc": "2.0",
                "method": "$/lean/fileProgress",
                "params": {
                    "textDocument": {"uri": uri, "version": version},
                    "processing": [{"range": {"start":{"line":0,"character":0},"end":{"line":0,"character":0}}, "kind": 1}]
                }
            }));
        }
        let worker_inbox = pending_queue.clone();
        self.watchdog.workers.insert(
            idx,
            FileWorkerSim {
                uri,
                version,
                generation,
                state: WorkerState::Running,
                request_data: pending_queue,
                worker_inbox,
            },
        );
    }

    fn watchdog_terminate_worker(&mut self, idx: usize) {
        if let Some(fw) = self.watchdog.workers.remove(&idx) {
            for req in fw.request_data {
                self.watchdog_write(&json!({
                    "jsonrpc": "2.0",
                    "id": req.id,
                    "error": {
                        "code": -32801,
                        "message": format!("The file worker for {} has been terminated.", fw.uri)
                    }
                }));
            }
            self.watchdog_write(&json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {"uri": fw.uri, "diagnostics": []}
            }));
        }
    }

    pub(super) fn step_watchdog(&mut self) -> StepMeta {
        let mut accesses = vec![
            Access::write(Resource::BackendStdin),
            Access::write(Resource::WatchdogState),
        ];
        let Some(body) = pop_frame(&mut self.backend_stdin) else {
            self.watchdog.alive = false;
            self.watchdog.exited_cleanly = true;
            self.watchdog.exit_code = Some(0);
            self.backend_stdout_eof = true;
            self.backend_stdin_broken = true;
            accesses.push(Access::write(Resource::BackendStdout));
            return StepMeta {
                actor: ActorId::Watchdog,
                accesses,
                global: true,
                desc: "Watchdog: stdin EOF -> exit(0)".to_string(),
            };
        };

        let msg: Value = serde_json::from_slice(&body).expect("valid JSON to watchdog");
        let method = msg["method"].as_str().unwrap_or("");

        if self.watchdog.shut_down {
            if method == "exit" && msg.get("params").is_none() {
                self.watchdog.alive = false;
                self.watchdog.exited_cleanly = true;
                self.watchdog.exit_code = Some(0);
                self.backend_stdout_eof = true;
                self.backend_stdin_broken = true;
                accesses.push(Access::write(Resource::BackendStdout));
                return StepMeta {
                    actor: ActorId::Watchdog,
                    accesses,
                    global: true,
                    desc: "Watchdog: exit after shutdown -> exit(0)".to_string(),
                };
            }
            if let Some(id) = msg.get("id")
                && !method.is_empty()
            {
                self.watchdog_write(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32600, "message": "Request received after 'shutdown' request."}
                }));
                accesses.push(Access::write(Resource::BackendStdout));
            }
            return StepMeta {
                actor: ActorId::Watchdog,
                accesses,
                global: false,
                desc: format!("Watchdog(post-shutdown): {method}"),
            };
        }

        if method.is_empty() {
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            self.watchdog
                .server_req_responses
                .insert(Self::id_key(&id), msg.clone());
            return StepMeta {
                actor: ActorId::Watchdog,
                accesses,
                global: false,
                desc: format!("Watchdog: got server-req response id={id}"),
            };
        }

        match method {
            "initialize" => {
                let id = msg["id"].clone();
                self.watchdog.initialized = true;
                self.watchdog_write(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"capabilities": {"hoverProvider": true}}
                }));
                accesses.push(Access::write(Resource::BackendStdout));
                StepMeta {
                    actor: ActorId::Watchdog,
                    accesses,
                    global: false,
                    desc: format!("Watchdog: initialize(id={id}) -> ok"),
                }
            }
            "initialized" => StepMeta {
                actor: ActorId::Watchdog,
                accesses,
                global: false,
                desc: "Watchdog: initialized".to_string(),
            },
            "shutdown" => {
                let id = msg["id"].clone();
                let keys: Vec<usize> = self.watchdog.workers.keys().copied().collect();
                for k in keys {
                    self.watchdog_terminate_worker(k);
                    accesses.push(Access::write(Resource::Worker(k)));
                }
                self.watchdog.shut_down = true;
                self.watchdog_write(&json!({"jsonrpc": "2.0", "id": id, "result": null}));
                accesses.push(Access::write(Resource::BackendStdout));
                StepMeta {
                    actor: ActorId::Watchdog,
                    accesses,
                    global: true,
                    desc: format!("Watchdog: shutdown(id={id}) -> ok"),
                }
            }
            "exit" => {
                self.watchdog.alive = false;
                self.watchdog.exited_cleanly = false;
                self.watchdog.exit_code = Some(1);
                self.backend_stdout_eof = true;
                self.backend_stdin_broken = true;
                accesses.push(Access::write(Resource::BackendStdout));
                StepMeta {
                    actor: ActorId::Watchdog,
                    accesses,
                    global: true,
                    desc: "Watchdog: exit without shutdown -> exit(1)".to_string(),
                }
            }
            "textDocument/didOpen" => {
                let uri = msg["params"]["textDocument"]["uri"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let version = msg["params"]["textDocument"]["version"].clone();
                let idx = uri_index(&uri).unwrap();
                accesses.push(Access::write(Resource::Worker(idx)));
                if self.watchdog.emit_initial_progress {
                    accesses.push(Access::write(Resource::BackendStdout));
                }
                self.watchdog_start_worker(idx, uri.clone(), version, false);
                StepMeta {
                    actor: ActorId::Watchdog,
                    accesses,
                    global: false,
                    desc: format!("Watchdog: didOpen({uri}) -> started worker"),
                }
            }
            "textDocument/didChange" => {
                let uri = msg["params"]["textDocument"]["uri"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let version = msg["params"]["textDocument"]["version"].clone();
                let changes = msg["params"]["contentChanges"].as_array();
                let idx = uri_index(&uri).unwrap();
                accesses.push(Access::write(Resource::Worker(idx)));
                if changes.is_none_or(|c| c.is_empty()) {
                    return StepMeta {
                        actor: ActorId::Watchdog,
                        accesses,
                        global: false,
                        desc: format!("Watchdog: didChange({uri}, empty) ignored"),
                    };
                }
                let is_synthetic_noop = changes.is_some_and(|c| {
                    c.len() == 1 && c[0]["text"].as_str() == Some("") && c[0].get("range").is_some()
                });
                if let Some(fw) = self.watchdog.workers.get_mut(&idx) {
                    fw.version = version.clone();
                    match fw.state {
                        WorkerState::Crashed => {
                            if self.watchdog.emit_initial_progress {
                                accesses.push(Access::write(Resource::BackendStdout));
                            }
                            self.watchdog_start_worker(idx, uri.clone(), version, true);
                            StepMeta {
                                actor: ActorId::Watchdog,
                                accesses,
                                global: false,
                                desc: format!(
                                    "Watchdog: didChange({uri}) -> restarted crashed worker"
                                ),
                            }
                        }
                        WorkerState::Running => {
                            if is_synthetic_noop {
                                self.watchdog.spurious_synthetic_restarts += 1;
                            }
                            StepMeta {
                                actor: ActorId::Watchdog,
                                accesses,
                                global: false,
                                desc: format!("Watchdog: didChange({uri}) -> running worker"),
                            }
                        }
                    }
                } else {
                    StepMeta {
                        actor: ActorId::Watchdog,
                        accesses,
                        global: false,
                        desc: format!("Watchdog: didChange({uri}) for unopened file"),
                    }
                }
            }
            "textDocument/didClose" => {
                let uri = msg["params"]["textDocument"]["uri"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let idx = uri_index(&uri).unwrap();
                accesses.push(Access::write(Resource::Worker(idx)));
                accesses.push(Access::write(Resource::BackendStdout));
                self.watchdog_terminate_worker(idx);
                StepMeta {
                    actor: ActorId::Watchdog,
                    accesses,
                    global: false,
                    desc: format!("Watchdog: didClose({uri}) -> terminated worker"),
                }
            }
            "$/cancelRequest" => {
                let id = msg["params"]["id"].clone();
                let mut found_idx = None;
                for (&idx, fw) in &mut self.watchdog.workers {
                    accesses.push(Access::read(Resource::Worker(idx)));
                    if fw.request_data.iter().any(|r| r.id == id) {
                        found_idx = Some(idx);
                        if fw.state == WorkerState::Running {
                            for req in &mut fw.worker_inbox {
                                if req.id == id {
                                    req.cancelled = true;
                                }
                            }
                        }
                        break;
                    }
                }
                if let Some(idx) = found_idx {
                    accesses.push(Access::write(Resource::Worker(idx)));
                }
                StepMeta {
                    actor: ActorId::Watchdog,
                    accesses,
                    global: false,
                    desc: format!("Watchdog: $/cancelRequest(id={id})"),
                }
            }
            _ => {
                let id = msg["id"].clone();
                let uri = extract_uri(&msg).map(str::to_owned);
                if let Some(uri) = uri
                    && let Some(idx) = uri_index(&uri)
                {
                    accesses.push(Access::write(Resource::Worker(idx)));
                    if let Some(fw) = self.watchdog.workers.get_mut(&idx) {
                        let req = WorkerRequest {
                            id: id.clone(),
                            method: method.to_owned(),
                            cancelled: false,
                        };
                        fw.request_data.push_back(req.clone());
                        match fw.state {
                            WorkerState::Running => {
                                fw.worker_inbox.push_back(req);
                                if *self.watchdog.restarts.get(&idx).unwrap_or(&0) >= 1 {
                                    self.sometimes.insert("recovery_then_second_request");
                                }
                                StepMeta {
                                    actor: ActorId::Watchdog,
                                    accesses,
                                    global: false,
                                    desc: format!(
                                        "Watchdog: forward {method}(id={id}) -> running worker {uri}"
                                    ),
                                }
                            }
                            WorkerState::Crashed => StepMeta {
                                actor: ActorId::Watchdog,
                                accesses,
                                global: false,
                                desc: format!(
                                    "Watchdog: {method}(id={id}) STALLED on crashed worker {uri}"
                                ),
                            },
                        }
                    } else {
                        accesses.push(Access::write(Resource::BackendStdout));
                        self.watchdog_write(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {"code": -32801, "message": format!("Cannot process request to closed file '{uri}'")}
                        }));
                        StepMeta {
                            actor: ActorId::Watchdog,
                            accesses,
                            global: false,
                            desc: format!("Watchdog: {method}(id={id}) closed file -> -32801"),
                        }
                    }
                } else {
                    accesses.push(Access::write(Resource::BackendStdout));
                    self.watchdog_write(&json!({"jsonrpc": "2.0", "id": id, "result": null}));
                    StepMeta {
                        actor: ActorId::Watchdog,
                        accesses,
                        global: false,
                        desc: format!("Watchdog: non-doc {method}(id={id}) -> null"),
                    }
                }
            }
        }
    }

    pub(super) fn step_file_worker(&mut self, idx: usize) -> StepMeta {
        let fw = self.watchdog.workers.get_mut(&idx).unwrap();
        let req = fw.worker_inbox.pop_front().unwrap();
        if let Some(pos) = fw.request_data.iter().position(|r| r.id == req.id) {
            fw.request_data.remove(pos);
        }
        let uri = fw.uri.clone();
        let version = fw.version.clone();
        let generation = fw.generation;
        let reply = if req.cancelled {
            json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "error": {"code": -32800, "message": "Request cancelled"}
            })
        } else {
            json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": {"uri": uri, "version": version, "gen": generation}
            })
        };
        self.watchdog_write(&reply);
        StepMeta {
            actor: ActorId::FileWorker(idx),
            accesses: vec![
                Access::write(Resource::Worker(idx)),
                Access::write(Resource::BackendStdout),
            ],
            global: false,
            desc: format!(
                "FileWorker({idx}): reply id={} ({})",
                req.id,
                if req.cancelled { "-32800" } else { "ok" }
            ),
        }
    }

    pub(super) fn step_worker_crash(&mut self, idx: usize) -> StepMeta {
        self.worker_crashes_left -= 1;
        let fw = self.watchdog.workers.get_mut(&idx).unwrap();
        let uri = fw.uri.clone();
        let version = fw.version.clone();
        let pending: Vec<WorkerRequest> = fw.request_data.drain(..).collect();
        fw.worker_inbox.clear();
        fw.state = WorkerState::Crashed;
        let errored = pending.len();
        for req in pending {
            if req.cancelled || self.editor_cancelled_ids.contains(&Self::id_key(&req.id)) {
                self.sometimes.insert("cancel_plus_worker_crash");
            }
            self.watchdog_write(&json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "error": {"code": -32902, "message": format!("Server process for {uri} crashed")}
            }));
        }
        self.watchdog_write(&json!({
            "jsonrpc": "2.0",
            "method": "$/lean/fileProgress",
            "params": {
                "textDocument": {"uri": uri, "version": version},
                "processing": [{"range": {"start":{"line":0,"character":0},"end":{"line":0,"character":0}}, "kind": 2}]
            }
        }));
        StepMeta {
            actor: ActorId::WorkerCrash(idx),
            accesses: vec![
                Access::write(Resource::Worker(idx)),
                Access::write(Resource::BackendStdout),
                Access::write(Resource::FaultBudget),
            ],
            global: false,
            desc: format!(
                "FAULT: FileWorker({idx}) crashed (errored={errored}, sent fatal v={version})"
            ),
        }
    }

    pub(super) fn step_watchdog_crash(&mut self) -> StepMeta {
        self.watchdog_crashes_left -= 1;
        self.watchdog.alive = false;
        self.watchdog.exit_code = Some(255);
        self.backend_stdout_eof = true;
        self.backend_stdin_broken = true;
        StepMeta {
            actor: ActorId::WatchdogCrash,
            accesses: vec![
                Access::write(Resource::WatchdogState),
                Access::write(Resource::BackendStdin),
                Access::write(Resource::BackendStdout),
                Access::write(Resource::FaultBudget),
            ],
            global: true,
            desc: "FAULT: Watchdog SIGKILL (EOF stdout, BrokenPipe stdin)".to_string(),
        }
    }

    pub(super) fn step_watchdog_early_exit(&mut self) -> StepMeta {
        self.early_exit_used = true;
        self.watchdog.alive = false;
        self.watchdog.exited_cleanly = true;
        self.watchdog.exit_code = Some(0);
        self.backend_stdout_eof = true;
        self.backend_stdin_broken = true;
        StepMeta {
            actor: ActorId::WatchdogEarlyExit,
            accesses: vec![
                Access::write(Resource::WatchdogState),
                Access::write(Resource::BackendStdin),
                Access::write(Resource::BackendStdout),
            ],
            global: true,
            desc: "Watchdog: exited cleanly (code 0) after shutdown".to_string(),
        }
    }

    pub(super) fn step_server_req_emitter(&mut self) -> StepMeta {
        let msg = if self.watchdog.shut_down {
            self.watchdog
                .pending_post_shutdown_notifs
                .pop_front()
                .unwrap()
        } else {
            self.watchdog.pending_server_reqs.pop_front().unwrap()
        };
        let method = msg["method"].as_str().unwrap_or("?").to_owned();
        let desc = if let Some(id) = msg.get("id") {
            format!("Watchdog -> Host: server req {method}(id={id})")
        } else {
            format!("Watchdog -> Host: late server notification {method}")
        };
        self.watchdog_write(&msg);
        StepMeta {
            actor: ActorId::ServerReqEmitter,
            accesses: vec![
                Access::read(Resource::WatchdogState),
                Access::write(Resource::WatchdogState),
                Access::write(Resource::BackendStdout),
            ],
            global: false,
            desc,
        }
    }
}
