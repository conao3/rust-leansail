mod engine;
mod scenarios;
mod watchdog;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Cursor;
use std::rc::Rc;
use std::time::Instant;

use serde_json::{Value, json};

use self::engine::*;
use self::watchdog::*;
use crate::framing;
use crate::host::{BackendSink, Event, Flow, Session};

const URI_A: &str = "file:///a.lean";
const URI_B: &str = "file:///b.lean";

// ---------------------------------------------------------------------------
// Simulated LSP / Host / Watchdog / FileWorker State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum ClientAction {
    Send(Value),
    WaitResponse(Value),
    WaitAllResponses(Vec<Value>),
    WaitServerRequest(&'static str),
    CloseStdin,
    ClosePipes,
}

#[derive(Debug, Clone)]
enum SimEventKind {
    Client(Vec<u8>),
    Server(Vec<u8>),
    ClientClosed,
    ServerClosed,
    WriteFailed,
}

impl SimEventKind {
    fn into_host_event(self) -> Event {
        match self {
            SimEventKind::Client(b) => Event::Client(b),
            SimEventKind::Server(b) => Event::Server(b),
            SimEventKind::ClientClosed => Event::ClientClosed,
            SimEventKind::ServerClosed => Event::ServerClosed,
            SimEventKind::WriteFailed => Event::WriteFailed,
        }
    }
}

fn uri_index(uri: &str) -> Option<usize> {
    match uri {
        URI_A => Some(0),
        URI_B => Some(1),
        _ => None,
    }
}

fn extract_uri(msg: &Value) -> Option<&str> {
    [
        "/params/textDocument/uri",
        "/params/uri",
        "/params/data/uri",
        "/params/data/params/textDocument/uri",
        "/params/item/uri",
        "/params/module/uri",
    ]
    .iter()
    .find_map(|p| msg.pointer(p).and_then(Value::as_str))
}

fn frame_bytes(val: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    let body = serde_json::to_vec(val).unwrap();
    framing::write(&mut out, &body).unwrap();
    out
}

fn pop_frame(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    if buf.is_empty() {
        return None;
    }
    let mut cursor = Cursor::new(buf.as_slice());
    let body = framing::read(&mut cursor)
        .expect("valid LSP frame in sim pipe")
        .expect("non-empty sim pipe");
    let pos = cursor.position() as usize;
    buf.drain(..pos);
    Some(body)
}

#[derive(Debug, Clone, Default)]
struct ClientPipe {
    buf: Vec<u8>,
    broken: bool,
    touched: bool,
}

impl std::io::Write for ClientPipe {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.touched = true;
        if self.broken {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "simulated client pipe closed",
            ));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.touched = true;
        if self.broken {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "simulated client pipe closed",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct SimBackendSink {
    writer_queue: VecDeque<Vec<u8>>,
    writer_closed: bool,
    input_closed: bool,
    touched: bool,
}

impl BackendSink for SimBackendSink {
    fn is_open(&self) -> bool {
        !self.input_closed
    }

    fn send(&mut self, frame: Vec<u8>) -> bool {
        self.touched = true;
        if self.input_closed || self.writer_closed {
            return false;
        }
        self.writer_queue.push_back(frame);
        true
    }

    fn close(&mut self) {
        self.touched = true;
        self.input_closed = true;
    }
}

#[derive(Debug, Clone)]
struct SimConfig {
    /// Deterministic prefix run to quiescence before DST branching begins.
    setup: Vec<ClientAction>,
    /// Concurrent scenario actions explored under all interleavings.
    script: Vec<ClientAction>,
    client_supports_refresh: bool,
    client_supports_registration: bool,
    server_reqs: Vec<Value>,
    post_shutdown_notifs: Vec<Value>,
    max_worker_crashes: usize,
    worker_crash_uris: Vec<usize>,
    max_watchdog_crashes: usize,
    allow_watchdog_early_exit: bool,
    emit_initial_progress: bool,
    manual_server_req_reply: bool,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            setup: Vec::new(),
            script: Vec::new(),
            client_supports_refresh: false,
            client_supports_registration: false,
            server_reqs: Vec::new(),
            post_shutdown_notifs: Vec::new(),
            max_worker_crashes: 0,
            worker_crash_uris: vec![0],
            max_watchdog_crashes: 0,
            allow_watchdog_early_exit: false,
            emit_initial_progress: false,
            manual_server_req_reply: false,
        }
    }
}

#[derive(Clone)]
struct SimState {
    // Exploration clones the state at every branch, so immutable data is shared.
    cfg: Rc<SimConfig>,
    script: Rc<[ClientAction]>,
    script_pc: usize,
    editor_stdin_closed: bool,
    editor_sent_requests: BTreeMap<String, (Option<String>, u64)>,
    editor_responses: BTreeMap<String, Vec<Rc<Value>>>,
    editor_notifications: Vec<Rc<Value>>,
    editor_server_requests: Vec<Rc<Value>>,
    editor_fatal_seen: BTreeSet<String>,
    editor_doc_revisions: BTreeMap<String, u64>,
    editor_cancelled_ids: BTreeSet<String>,

    client_to_host: Vec<u8>,
    host_to_client: ClientPipe,
    events_queue: VecDeque<SimEventKind>,
    sink: SimBackendSink,
    backend_stdin: Vec<u8>,
    backend_stdin_eof: bool,
    backend_stdin_broken: bool,
    backend_stdout: Vec<u8>,
    backend_stdout_eof: bool,

    client_pump_done: bool,
    server_pump_done: bool,
    host_alive: bool,
    host_exit_code: Option<i32>,
    host_disconnected_error: bool,

    // Real production Host Session (Gate + Recovery + Capabilities + leanfran models!)
    session: Session,

    watchdog: WatchdogSim,

    worker_crashes_left: usize,
    watchdog_crashes_left: usize,
    early_exit_used: bool,
    in_setup: bool,

    // Write-only observational flags (never read by actors)
    sometimes: BTreeSet<&'static str>,
    host_doc_opens: BTreeMap<String, usize>,
    host_saw_edit_after_req: BTreeSet<String>,
    host_saw_cancel_after_req: BTreeSet<String>,
    host_forwarded_stale_result: Option<String>,
    host_forwarded_cancelled_result: Option<String>,
    host_forwarded_unsupported_server_req: Option<String>,
}

impl SimState {
    fn new(cfg: SimConfig) -> Self {
        let setup = cfg.setup.clone().into();
        let script = cfg.script.clone().into();
        let watchdog = WatchdogSim::new(
            cfg.server_reqs.clone(),
            cfg.post_shutdown_notifs.clone(),
            cfg.emit_initial_progress,
        );
        let worker_crashes_left = cfg.max_worker_crashes;
        let watchdog_crashes_left = cfg.max_watchdog_crashes;
        let mut s = Self {
            cfg: Rc::new(cfg),
            script: setup,
            script_pc: 0,
            editor_stdin_closed: false,
            editor_sent_requests: BTreeMap::new(),
            editor_responses: BTreeMap::new(),
            editor_notifications: Vec::new(),
            editor_server_requests: Vec::new(),
            editor_fatal_seen: BTreeSet::new(),
            editor_doc_revisions: BTreeMap::new(),
            editor_cancelled_ids: BTreeSet::new(),
            client_to_host: Vec::new(),
            host_to_client: ClientPipe::default(),
            events_queue: VecDeque::new(),
            sink: SimBackendSink {
                writer_queue: VecDeque::new(),
                writer_closed: false,
                input_closed: false,
                touched: false,
            },
            backend_stdin: Vec::new(),
            backend_stdin_eof: false,
            backend_stdin_broken: false,
            backend_stdout: Vec::new(),
            backend_stdout_eof: false,
            client_pump_done: false,
            server_pump_done: false,
            host_alive: true,
            host_exit_code: None,
            host_disconnected_error: false,
            session: Session::new(|_| None),
            watchdog,
            worker_crashes_left,
            watchdog_crashes_left,
            early_exit_used: false,
            in_setup: true,
            sometimes: BTreeSet::new(),
            host_doc_opens: BTreeMap::new(),
            host_saw_edit_after_req: BTreeSet::new(),
            host_saw_cancel_after_req: BTreeSet::new(),
            host_forwarded_stale_result: None,
            host_forwarded_cancelled_result: None,
            host_forwarded_unsupported_server_req: None,
        };
        // Fast-forward deterministic setup prefix to quiescence without faults
        s.run_to_quiescence_deterministic();
        s.in_setup = false;
        s.script = script;
        s.script_pc = 0;
        s.sometimes.clear();
        s
    }

    fn run_to_quiescence_deterministic(&mut self) {
        let mut steps = 0;
        loop {
            let enabled = self.enabled_actors();
            if enabled.is_empty() {
                break;
            }
            self.step(enabled[0]);
            steps += 1;
            assert!(steps < 500, "deterministic fast-forward did not converge");
        }
    }

    fn id_key(id: &Value) -> String {
        serde_json::to_string(id).unwrap()
    }

    fn editor_send_enabled(&self) -> bool {
        if self.editor_stdin_closed || self.script_pc >= self.script.len() {
            return false;
        }
        match &self.script[self.script_pc] {
            ClientAction::Send(_) | ClientAction::CloseStdin | ClientAction::ClosePipes => true,
            ClientAction::WaitResponse(id) => self.editor_responses.contains_key(&Self::id_key(id)),
            ClientAction::WaitAllResponses(ids) => ids
                .iter()
                .all(|id| self.editor_responses.contains_key(&Self::id_key(id))),
            ClientAction::WaitServerRequest(method) => self
                .editor_server_requests
                .iter()
                .any(|m| m["method"].as_str() == Some(*method)),
        }
    }

    fn enabled_actors(&self) -> Vec<ActorId> {
        let mut out = Vec::new();
        if self.editor_send_enabled() {
            out.push(ActorId::EditorSend);
        }
        if !self.host_to_client.broken && !self.host_to_client.buf.is_empty() {
            out.push(ActorId::EditorRecv);
        }
        if !self.client_pump_done
            && self.events_queue.len() < 64
            && (!self.client_to_host.is_empty() || self.editor_stdin_closed)
        {
            out.push(ActorId::ClientPump);
        }
        if !self.server_pump_done
            && self.events_queue.len() < 64
            && (!self.backend_stdout.is_empty() || self.backend_stdout_eof)
        {
            out.push(ActorId::ServerPump);
        }
        if self.host_alive && !self.events_queue.is_empty() {
            out.push(ActorId::HostLoop);
        }
        if !self.sink.writer_closed
            && (!self.sink.writer_queue.is_empty()
                || (self.sink.input_closed && !self.backend_stdin_eof))
        {
            out.push(ActorId::Writer);
        }
        if self.watchdog.alive && (!self.backend_stdin.is_empty() || self.backend_stdin_eof) {
            out.push(ActorId::Watchdog);
        }
        let active_server_req = (!self.in_setup || self.cfg.manual_server_req_reply)
            && self.watchdog.alive
            && self.watchdog.initialized
            && !self.watchdog.shut_down
            && !self.watchdog.pending_server_reqs.is_empty();
        let late_post_shutdown_notif = !self.in_setup
            && self.watchdog.alive
            && self.watchdog.shut_down
            && !self.watchdog.pending_post_shutdown_notifs.is_empty();
        if active_server_req || late_post_shutdown_notif {
            out.push(ActorId::ServerReqEmitter);
        }
        if self.watchdog.alive && !self.watchdog.shut_down {
            for (&idx, fw) in &self.watchdog.workers {
                if fw.state == WorkerState::Running && !fw.worker_inbox.is_empty() {
                    out.push(ActorId::FileWorker(idx));
                }
            }
            if !self.in_setup && self.worker_crashes_left > 0 {
                for &idx in &self.cfg.worker_crash_uris {
                    if self
                        .watchdog
                        .workers
                        .get(&idx)
                        .is_some_and(|fw| fw.state == WorkerState::Running)
                    {
                        out.push(ActorId::WorkerCrash(idx));
                    }
                }
            }
        }
        if !self.in_setup && self.watchdog.alive && self.watchdog_crashes_left > 0 {
            out.push(ActorId::WatchdogCrash);
        }
        if !self.in_setup
            && self.cfg.allow_watchdog_early_exit
            && !self.early_exit_used
            && self.watchdog.alive
            && self.watchdog.shut_down
        {
            out.push(ActorId::WatchdogEarlyExit);
        }
        out
    }

    fn step(&mut self, actor: ActorId) -> StepMeta {
        match actor {
            ActorId::EditorSend => self.step_editor_send(),
            ActorId::EditorRecv => self.step_editor_recv(),
            ActorId::ClientPump => self.step_client_pump(),
            ActorId::ServerPump => self.step_server_pump(),
            ActorId::HostLoop => self.step_host_loop(),
            ActorId::Writer => self.step_writer(),
            ActorId::Watchdog => self.step_watchdog(),
            ActorId::FileWorker(idx) => self.step_file_worker(idx),
            ActorId::WorkerCrash(idx) => self.step_worker_crash(idx),
            ActorId::WatchdogCrash => self.step_watchdog_crash(),
            ActorId::WatchdogEarlyExit => self.step_watchdog_early_exit(),
            ActorId::ServerReqEmitter => self.step_server_req_emitter(),
        }
    }

    fn step_editor_send(&mut self) -> StepMeta {
        let action = self.script[self.script_pc].clone();
        self.script_pc += 1;
        match action {
            ClientAction::WaitResponse(id) => StepMeta {
                actor: ActorId::EditorSend,
                accesses: vec![Access::write(Resource::EditorState)],
                global: false,
                desc: format!("Editor: wait response {id} satisfied"),
            },
            ClientAction::WaitAllResponses(ids) => StepMeta {
                actor: ActorId::EditorSend,
                accesses: vec![Access::write(Resource::EditorState)],
                global: false,
                desc: format!("Editor: wait all responses {ids:?} satisfied"),
            },
            ClientAction::WaitServerRequest(method) => StepMeta {
                actor: ActorId::EditorSend,
                accesses: vec![Access::write(Resource::EditorState)],
                global: false,
                desc: format!("Editor: wait server req {method} satisfied"),
            },
            ClientAction::CloseStdin => {
                self.editor_stdin_closed = true;
                StepMeta {
                    actor: ActorId::EditorSend,
                    accesses: vec![
                        Access::write(Resource::EditorState),
                        Access::write(Resource::ClientToHost),
                    ],
                    global: false,
                    desc: "Editor: close stdin".to_string(),
                }
            }
            ClientAction::ClosePipes => {
                self.editor_stdin_closed = true;
                self.host_to_client.broken = true;
                self.host_to_client.buf.clear();
                StepMeta {
                    actor: ActorId::EditorSend,
                    accesses: vec![
                        Access::write(Resource::EditorState),
                        Access::write(Resource::ClientToHost),
                        Access::write(Resource::HostToClient),
                    ],
                    global: false,
                    desc: "Editor: close stdin and stdout pipes".to_string(),
                }
            }
            ClientAction::Send(msg) => {
                let method = msg["method"].as_str().unwrap_or("<resp>");
                if let Some(id) = msg.get("id")
                    && msg.get("method").is_some()
                {
                    let uri = extract_uri(&msg).map(str::to_owned);
                    let rev = uri
                        .as_deref()
                        .and_then(|u| self.editor_doc_revisions.get(u).copied())
                        .unwrap_or(0);
                    self.editor_sent_requests
                        .insert(Self::id_key(id), (uri, rev));
                }
                if matches!(method, "textDocument/didOpen" | "textDocument/didChange")
                    && let Some(uri) = extract_uri(&msg)
                {
                    let has_changes = method == "textDocument/didOpen"
                        || msg["params"]["contentChanges"]
                            .as_array()
                            .is_some_and(|c| !c.is_empty());
                    if has_changes {
                        let e = self.editor_doc_revisions.entry(uri.to_owned()).or_insert(0);
                        *e += 1;
                    }
                } else if method == "textDocument/didClose"
                    && let Some(uri) = extract_uri(&msg)
                {
                    self.editor_doc_revisions.remove(uri);
                } else if method == "$/cancelRequest"
                    && let Some(id) = msg.pointer("/params/id")
                {
                    self.editor_cancelled_ids.insert(Self::id_key(id));
                }
                self.client_to_host.extend_from_slice(&frame_bytes(&msg));
                let desc = format!(
                    "Editor -> Host: {method}{}",
                    msg.get("id")
                        .map(|id| format!("(id={id})"))
                        .unwrap_or_default()
                );
                StepMeta {
                    actor: ActorId::EditorSend,
                    accesses: vec![
                        Access::write(Resource::EditorState),
                        Access::write(Resource::ClientToHost),
                    ],
                    global: false,
                    desc,
                }
            }
        }
    }

    fn step_editor_recv(&mut self) -> StepMeta {
        let body = pop_frame(&mut self.host_to_client.buf).unwrap();
        let msg: Rc<Value> = Rc::new(serde_json::from_slice(&body).expect("valid JSON from host"));
        let mut accesses = vec![
            Access::write(Resource::HostToClient),
            Access::write(Resource::EditorState),
        ];
        let desc;
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            if let Some(id) = msg.get("id") {
                self.editor_server_requests.push(msg.clone());
                if (method == "workspace/semanticTokens/refresh"
                    && !self.cfg.client_supports_refresh)
                    || (method == "client/registerCapability"
                        && !self.cfg.client_supports_registration)
                {
                    self.host_forwarded_unsupported_server_req =
                        Some(format!("unsupported server request {method} forwarded"));
                }
                if self.cfg.manual_server_req_reply {
                    desc = format!("Editor <- Host: server req {method}(id={id}), deferred reply");
                } else {
                    let reply = json!({"jsonrpc": "2.0", "id": id, "result": null});
                    self.client_to_host.extend_from_slice(&frame_bytes(&reply));
                    accesses.push(Access::write(Resource::ClientToHost));
                    desc = format!("Editor <- Host: server req {method}(id={id}), replied null");
                }
            } else {
                if method == "$/lean/fileProgress"
                    && msg["params"]["processing"]
                        .as_array()
                        .is_some_and(|p| p.iter().any(|e| e["kind"] == 2))
                    && let Some(uri) = msg
                        .pointer("/params/textDocument/uri")
                        .and_then(Value::as_str)
                {
                    self.editor_fatal_seen.insert(uri.to_owned());
                }
                self.editor_notifications.push(msg.clone());
                desc = format!("Editor <- Host: notification {method}");
            }
        } else {
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            let key = Self::id_key(&id);
            if msg.get("error").is_none() {
                if self.host_saw_edit_after_req.contains(&key) {
                    self.host_forwarded_stale_result = Some(format!(
                        "stale result forwarded for id={id} after host processed edit"
                    ));
                }
                if self.host_saw_cancel_after_req.contains(&key) {
                    self.host_forwarded_cancelled_result = Some(format!(
                        "cancelled result forwarded for id={id} after host processed cancel"
                    ));
                }
            }
            if msg.pointer("/error/code").and_then(Value::as_i64) == Some(-32801) {
                self.sometimes.insert("stale_response_suppressed");
            }
            if msg.pointer("/error/code").and_then(Value::as_i64) == Some(-32800) {
                self.sometimes.insert("cancel_rewrote_response_to_32800");
            }
            if msg.pointer("/error/code").and_then(Value::as_i64) == Some(-32902) {
                self.sometimes.insert("hover_hit_before_crash_32902");
            }
            self.editor_responses
                .entry(key)
                .or_default()
                .push(msg.clone());
            let tag = if let Some(code) = msg.pointer("/error/code") {
                format!("error({code})")
            } else {
                "result".to_string()
            };
            desc = format!("Editor <- Host: response id={id} {tag}");
        }
        StepMeta {
            actor: ActorId::EditorRecv,
            accesses,
            global: false,
            desc,
        }
    }

    fn step_client_pump(&mut self) -> StepMeta {
        let desc = if let Some(body) = pop_frame(&mut self.client_to_host) {
            let method = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v["method"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "<resp>".to_string());
            self.events_queue.push_back(SimEventKind::Client(body));
            format!("ClientPump -> Events: Client({method})")
        } else {
            self.client_pump_done = true;
            self.events_queue.push_back(SimEventKind::ClientClosed);
            "ClientPump -> Events: ClientClosed".to_string()
        };
        StepMeta {
            actor: ActorId::ClientPump,
            accesses: vec![
                Access::write(Resource::ClientToHost),
                Access::write(Resource::EventsQueue),
            ],
            global: false,
            desc,
        }
    }

    fn step_server_pump(&mut self) -> StepMeta {
        let desc = if let Some(body) = pop_frame(&mut self.backend_stdout) {
            let label = serde_json::from_slice::<Value>(&body)
                .ok()
                .map(|v| {
                    if let Some(m) = v["method"].as_str() {
                        m.to_string()
                    } else {
                        format!("resp({})", v["id"])
                    }
                })
                .unwrap_or_else(|| "<raw>".to_string());
            self.events_queue.push_back(SimEventKind::Server(body));
            format!("ServerPump -> Events: Server({label})")
        } else {
            self.server_pump_done = true;
            self.events_queue.push_back(SimEventKind::ServerClosed);
            "ServerPump -> Events: ServerClosed".to_string()
        };
        StepMeta {
            actor: ActorId::ServerPump,
            accesses: vec![
                Access::write(Resource::BackendStdout),
                Access::write(Resource::EventsQueue),
            ],
            global: false,
            desc,
        }
    }

    fn step_host_loop(&mut self) -> StepMeta {
        let ev = self.events_queue.pop_front().unwrap();
        self.host_to_client.touched = false;
        self.sink.touched = false;
        let mut read_watchdog = false;
        let mut read_workers = Vec::new();

        let desc = match &ev {
            SimEventKind::Client(body) => {
                let msg = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
                let method = msg["method"].as_str().unwrap_or("<resp>");
                if method == "textDocument/didOpen"
                    && let Some(uri) = extract_uri(&msg)
                {
                    *self.host_doc_opens.entry(uri.to_owned()).or_insert(0) += 1;
                }
                if method == "textDocument/hover"
                    && let Some(uri) = extract_uri(&msg)
                {
                    if self.session.is_crashed(uri) {
                        self.sometimes.insert("hover_after_fatal_restarted");
                    } else if let Some(idx) = uri_index(uri) {
                        read_watchdog = true;
                        read_workers.push(idx);
                        if self
                            .watchdog
                            .workers
                            .get(&idx)
                            .is_some_and(|fw| fw.state == WorkerState::Crashed)
                        {
                            self.sometimes.insert("hover_crossed_fatal_in_flight");
                        }
                    }
                }
                if method == "$/cancelRequest"
                    && let Some(id) = msg.pointer("/params/id")
                {
                    let key = Self::id_key(id);
                    if self
                        .session
                        .pending_ids()
                        .iter()
                        .any(|p| Self::id_key(p) == key)
                    {
                        self.host_saw_cancel_after_req.insert(key);
                    } else {
                        self.sometimes.insert("response_beat_cancel");
                    }
                }
                if matches!(method, "textDocument/didChange" | "textDocument/didClose")
                    && (method == "textDocument/didClose"
                        || msg["params"]["contentChanges"]
                            .as_array()
                            .is_some_and(|c| !c.is_empty()))
                {
                    for pid in self.session.pending_ids() {
                        let key = Self::id_key(&pid);
                        if let Some((Some(u), _)) = self.editor_sent_requests.get(&key)
                            && Some(u.as_str()) == extract_uri(&msg)
                        {
                            self.host_saw_edit_after_req.insert(key);
                        }
                    }
                }
                format!(
                    "HostLoop: handle Client({method}{})",
                    msg.get("id")
                        .map(|id| format!(", id={id}"))
                        .unwrap_or_default()
                )
            }
            SimEventKind::Server(body) => {
                let msg = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
                if msg["method"] == "$/lean/fileProgress"
                    && msg["params"]["processing"]
                        .as_array()
                        .is_some_and(|p| p.iter().any(|e| e["kind"] == 2))
                    && let Some(uri) = msg
                        .pointer("/params/textDocument/uri")
                        .and_then(Value::as_str)
                    && self.host_doc_opens.get(uri).copied().unwrap_or(0) >= 2
                {
                    self.sometimes.insert("stale_fatal_arrived_after_reopen");
                }
                if msg.get("method").is_none()
                    && let Some(id) = msg.get("id")
                {
                    let key = Self::id_key(id);
                    if !self.host_saw_edit_after_req.contains(&key)
                        && msg.get("error").is_none()
                        && self
                            .editor_sent_requests
                            .get(&key)
                            .is_some_and(|(u, _)| u.is_some())
                    {
                        self.sometimes.insert("fresh_response_before_edit");
                    }
                }
                if msg.get("method").is_some() && msg.get("id").is_some() {
                    read_watchdog = true;
                    if self.session.exited() || self.watchdog.shut_down {
                        self.sometimes.insert("server_req_raced_with_shutdown");
                    }
                    if self
                        .session
                        .pending_ids()
                        .iter()
                        .any(|p| Some(p) == msg.get("id"))
                    {
                        self.sometimes.insert("colliding_id_handled");
                    }
                }
                format!(
                    "HostLoop: handle Server({})",
                    msg["method"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("resp({})", msg["id"]))
                )
            }
            SimEventKind::ClientClosed => "HostLoop: handle ClientClosed".to_string(),
            SimEventKind::ServerClosed => {
                if !self.session.exited() && !self.sink.input_closed {
                    self.sometimes.insert("crash_detected_via_server_closed");
                }
                "HostLoop: handle ServerClosed".to_string()
            }
            SimEventKind::WriteFailed => {
                if !self.session.exited() && !self.sink.input_closed {
                    self.sometimes.insert("crash_detected_via_write_failed");
                }
                "HostLoop: handle WriteFailed".to_string()
            }
        };

        let is_closed_or_write_fail = matches!(
            ev,
            SimEventKind::ServerClosed | SimEventKind::WriteFailed | SimEventKind::ClientClosed
        );
        let res = self.session.handle(
            ev.into_host_event(),
            &mut self.host_to_client,
            &mut self.sink,
            &mut |_| {},
        );
        match res {
            Ok(Flow::Continue) => {}
            Ok(Flow::Stop) => {
                read_watchdog = true;
                self.host_alive = false;
                self.host_exit_code = Some(self.watchdog.exit_code.unwrap_or(255));
            }
            Err(_) => {
                self.host_alive = false;
                self.host_disconnected_error = true;
                self.host_exit_code = Some(255);
                if !is_closed_or_write_fail {
                    self.sometimes.insert("crash_detected_via_write_failed");
                }
            }
        }

        let mut accesses = vec![
            Access::write(Resource::EventsQueue),
            Access::write(Resource::HostState),
        ];
        if read_watchdog {
            accesses.push(Access::read(Resource::WatchdogState));
        }
        for idx in read_workers {
            accesses.push(Access::read(Resource::Worker(idx)));
        }
        if self.host_to_client.touched {
            accesses.push(Access::write(Resource::HostToClient));
        }
        if self.sink.touched {
            accesses.push(Access::write(Resource::WriterQueue));
        }
        StepMeta {
            actor: ActorId::HostLoop,
            accesses,
            global: false,
            desc,
        }
    }

    fn step_writer(&mut self) -> StepMeta {
        let mut accesses = vec![
            Access::write(Resource::WriterQueue),
            Access::write(Resource::BackendStdin),
        ];
        let desc = if let Some(body) = self.sink.writer_queue.pop_front() {
            if self.backend_stdin_broken || !self.watchdog.alive {
                self.sink.writer_closed = true;
                self.events_queue.push_back(SimEventKind::WriteFailed);
                accesses.push(Access::write(Resource::EventsQueue));
                "Writer: BrokenPipe -> Events::WriteFailed".to_string()
            } else {
                framing::write(&mut self.backend_stdin, &body).unwrap();
                let method = serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|v| v["method"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| "<resp>".to_string());
                format!("Writer -> Watchdog: {method}")
            }
        } else {
            self.backend_stdin_eof = true;
            self.sink.writer_closed = true;
            "Writer -> Watchdog: close stdin (EOF)".to_string()
        };
        StepMeta {
            actor: ActorId::Writer,
            accesses,
            global: false,
            desc,
        }
    }
}
