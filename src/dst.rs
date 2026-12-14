use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Cursor;
use std::time::Instant;

use serde_json::{Value, json};

use crate::framing;
use crate::host::{BackendSink, Event, Flow, Session};

const URI_A: &str = "file:///a.lean";
const URI_B: &str = "file:///b.lean";

// ---------------------------------------------------------------------------
// Resources & DPOR Dependence
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Resource {
    ClientToHost,
    HostToClient,
    EventsQueue,
    WriterQueue,
    BackendStdin,
    BackendStdout,
    EditorState,
    HostState,
    WatchdogState,
    Worker(usize),
    FaultBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Access {
    res: Resource,
    write: bool,
}

impl Access {
    const fn read(res: Resource) -> Self {
        Self { res, write: false }
    }

    const fn write(res: Resource) -> Self {
        Self { res, write: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum ActorId {
    EditorSend,
    EditorRecv,
    ClientPump,
    ServerPump,
    HostLoop,
    Writer,
    Watchdog,
    FileWorker(usize),
    WorkerCrash(usize),
    WatchdogCrash,
    WatchdogEarlyExit,
    ServerReqEmitter,
}

#[derive(Debug, Clone)]
struct StepMeta {
    actor: ActorId,
    accesses: Vec<Access>,
    global: bool,
    has_data_choice: bool,
    desc: String,
}

fn conflicts(a: &StepMeta, b: &StepMeta) -> bool {
    if a.actor == b.actor || a.global || b.global {
        return true;
    }
    for x in &a.accesses {
        for y in &b.accesses {
            if x.res == y.res && (x.write || y.write) {
                return true;
            }
        }
    }
    false
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerState {
    Running,
    Crashed,
}

#[derive(Debug, Clone)]
struct WorkerRequest {
    id: Value,
    #[allow(dead_code)]
    method: String,
    cancelled: bool,
}

#[derive(Debug, Clone)]
struct FileWorkerSim {
    uri: String,
    version: Value,
    generation: u64,
    state: WorkerState,
    /// Mirrors Watchdog.lean `requestData` (persisted across worker restarts).
    request_data: VecDeque<WorkerRequest>,
    /// Requests delivered to the currently running FileWorker process.
    worker_inbox: VecDeque<WorkerRequest>,
}

#[derive(Debug, Clone)]
struct WatchdogSim {
    alive: bool,
    initialized: bool,
    shut_down: bool,
    exited_cleanly: bool,
    exit_code: Option<i32>,
    workers: BTreeMap<usize, FileWorkerSim>,
    next_gen: u64,
    pending_server_reqs: VecDeque<Value>,
    server_req_responses: BTreeMap<String, Value>,
    restarts: BTreeMap<usize, usize>,
    spurious_synthetic_restarts: usize,
    emit_initial_progress: bool,
}

impl WatchdogSim {
    fn new(server_reqs: Vec<Value>, emit_initial_progress: bool) -> Self {
        Self {
            alive: true,
            initialized: false,
            shut_down: false,
            exited_cleanly: false,
            exit_code: None,
            workers: BTreeMap::new(),
            next_gen: 1,
            pending_server_reqs: server_reqs.into(),
            server_req_responses: BTreeMap::new(),
            restarts: BTreeMap::new(),
            spurious_synthetic_restarts: 0,
            emit_initial_progress,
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
    max_worker_crashes: usize,
    worker_crash_uris: Vec<usize>,
    max_watchdog_crashes: usize,
    allow_watchdog_early_exit: bool,
    emit_initial_progress: bool,
    /// Control experiment P1: inject an intentional bug in the pure decision path.
    enable_pure_core_bug: bool,
    /// Control experiment P2: inject an untracked hidden shared mutable state outside DPOR access sets.
    enable_impure_hidden_bug: bool,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            setup: Vec::new(),
            script: Vec::new(),
            client_supports_refresh: false,
            client_supports_registration: false,
            server_reqs: Vec::new(),
            max_worker_crashes: 0,
            worker_crash_uris: vec![0],
            max_watchdog_crashes: 0,
            allow_watchdog_early_exit: false,
            emit_initial_progress: false,
            enable_pure_core_bug: false,
            enable_impure_hidden_bug: false,
        }
    }
}

#[derive(Clone)]
struct SimState {
    cfg: SimConfig,
    script: Vec<ClientAction>,
    script_pc: usize,
    editor_stdin_closed: bool,
    editor_sent_requests: BTreeMap<String, (Option<String>, u64)>,
    editor_responses: BTreeMap<String, Vec<Value>>,
    editor_notifications: Vec<Value>,
    editor_server_requests: Vec<Value>,
    editor_fatal_seen: BTreeSet<String>,
    editor_doc_revisions: BTreeMap<String, u64>,
    editor_cancelled_ids: BTreeSet<String>,

    client_to_host: Vec<u8>,
    host_to_client: Vec<u8>,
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

    // Untracked hidden global state (ONLY used by Control Experiment P2 to prove why
    // impure hidden state breaks DPOR soundness!).
    hidden_untracked_flag: bool,

    // Write-only observational flags (never read by actors, so zero impact on DPOR)
    sometimes: BTreeSet<&'static str>,
    host_doc_opens: BTreeMap<String, usize>,
    host_saw_edit_after_req: BTreeSet<String>,
    host_saw_cancel_after_req: BTreeSet<String>,
    host_forwarded_stale_result: Option<String>,
    host_forwarded_cancelled_result: Option<String>,
    host_forwarded_unsupported_server_req: Option<String>,
    impure_bug_triggered: Option<String>,
}

impl SimState {
    fn new(cfg: SimConfig) -> Self {
        let setup = cfg.setup.clone();
        let script = cfg.script.clone();
        let watchdog = WatchdogSim::new(cfg.server_reqs.clone(), cfg.emit_initial_progress);
        let worker_crashes_left = cfg.max_worker_crashes;
        let watchdog_crashes_left = cfg.max_watchdog_crashes;
        let mut s = Self {
            cfg,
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
            host_to_client: Vec::new(),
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
            session: Session::new(),
            watchdog,
            worker_crashes_left,
            watchdog_crashes_left,
            early_exit_used: false,
            in_setup: true,
            hidden_untracked_flag: false,
            sometimes: BTreeSet::new(),
            host_doc_opens: BTreeMap::new(),
            host_saw_edit_after_req: BTreeSet::new(),
            host_saw_cancel_after_req: BTreeSet::new(),
            host_forwarded_stale_result: None,
            host_forwarded_cancelled_result: None,
            host_forwarded_unsupported_server_req: None,
            impure_bug_triggered: None,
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
            ClientAction::Send(_) | ClientAction::CloseStdin => true,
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
        if !self.host_to_client.is_empty() {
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
        if !self.in_setup
            && self.watchdog.alive
            && self.watchdog.initialized
            && !self.watchdog.shut_down
            && !self.watchdog.pending_server_reqs.is_empty()
        {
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
                has_data_choice: false,
                desc: format!("Editor: wait response {id} satisfied"),
            },
            ClientAction::WaitAllResponses(ids) => StepMeta {
                actor: ActorId::EditorSend,
                accesses: vec![Access::write(Resource::EditorState)],
                global: false,
                has_data_choice: false,
                desc: format!("Editor: wait all responses {ids:?} satisfied"),
            },
            ClientAction::WaitServerRequest(method) => StepMeta {
                actor: ActorId::EditorSend,
                accesses: vec![Access::write(Resource::EditorState)],
                global: false,
                has_data_choice: false,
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
                    has_data_choice: false,
                    desc: "Editor: close stdin".to_string(),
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
                if self.cfg.enable_impure_hidden_bug && method == "textDocument/didChange" {
                    // Untracked hidden side effect outside DPOR's access sets!
                    self.hidden_untracked_flag = true;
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
                    has_data_choice: false,
                    desc,
                }
            }
        }
    }

    fn step_editor_recv(&mut self) -> StepMeta {
        let body = pop_frame(&mut self.host_to_client).unwrap();
        let msg: Value = serde_json::from_slice(&body).expect("valid JSON from host");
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
                let reply = json!({"jsonrpc": "2.0", "id": id, "result": null});
                self.client_to_host.extend_from_slice(&frame_bytes(&reply));
                accesses.push(Access::write(Resource::ClientToHost));
                desc = format!("Editor <- Host: server req {method}(id={id}), replied null");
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
            has_data_choice: false,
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
            has_data_choice: false,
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
            has_data_choice: false,
            desc,
        }
    }

    fn step_host_loop(&mut self) -> StepMeta {
        let ev = self.events_queue.pop_front().unwrap();
        let before_client_len = self.host_to_client.len();
        self.sink.touched = false;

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
                    } else if let Some(idx) = uri_index(uri)
                        && self
                            .watchdog
                            .workers
                            .get(&idx)
                            .is_some_and(|fw| fw.state == WorkerState::Crashed)
                    {
                        self.sometimes.insert("hover_crossed_fatal_in_flight");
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
                    if self.cfg.enable_pure_core_bug && self.host_saw_edit_after_req.contains(&key)
                    {
                        self.host_forwarded_stale_result = Some(format!(
                            "intentional pure-core bug: stale response forwarded for id={id}"
                        ));
                    }
                }
                if msg.get("method").is_some() && msg.get("id").is_some() {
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
            &mut |_| Ok(()),
        );
        match res {
            Ok(Flow::Continue) => {}
            Ok(Flow::Stop) => {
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
        if self.host_to_client.len() != before_client_len {
            accesses.push(Access::write(Resource::HostToClient));
        }
        if self.sink.touched {
            accesses.push(Access::write(Resource::WriterQueue));
        }
        StepMeta {
            actor: ActorId::HostLoop,
            accesses,
            global: false,
            has_data_choice: false,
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
            has_data_choice: false,
            desc,
        }
    }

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

    fn step_watchdog(&mut self) -> StepMeta {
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
                has_data_choice: false,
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
                    has_data_choice: false,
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
                has_data_choice: false,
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
                has_data_choice: false,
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
                    has_data_choice: false,
                    desc: format!("Watchdog: initialize(id={id}) -> ok"),
                }
            }
            "initialized" => StepMeta {
                actor: ActorId::Watchdog,
                accesses,
                global: false,
                has_data_choice: false,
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
                    has_data_choice: false,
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
                    has_data_choice: false,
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
                    has_data_choice: false,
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
                        has_data_choice: false,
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
                                has_data_choice: false,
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
                                has_data_choice: false,
                                desc: format!("Watchdog: didChange({uri}) -> running worker"),
                            }
                        }
                    }
                } else {
                    StepMeta {
                        actor: ActorId::Watchdog,
                        accesses,
                        global: false,
                        has_data_choice: false,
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
                    has_data_choice: false,
                    desc: format!("Watchdog: didClose({uri}) -> terminated worker"),
                }
            }
            "$/cancelRequest" => {
                let id = msg["params"]["id"].clone();
                let mut found_idx = None;
                for (&idx, fw) in &mut self.watchdog.workers {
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
                    has_data_choice: false,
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
                                    has_data_choice: false,
                                    desc: format!(
                                        "Watchdog: forward {method}(id={id}) -> running worker {uri}"
                                    ),
                                }
                            }
                            WorkerState::Crashed => StepMeta {
                                actor: ActorId::Watchdog,
                                accesses,
                                global: false,
                                has_data_choice: false,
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
                            has_data_choice: false,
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
                        has_data_choice: false,
                        desc: format!("Watchdog: non-doc {method}(id={id}) -> null"),
                    }
                }
            }
        }
    }

    fn step_file_worker(&mut self, idx: usize) -> StepMeta {
        let fw = self.watchdog.workers.get_mut(&idx).unwrap();
        let req = fw.worker_inbox.pop_front().unwrap();
        if let Some(pos) = fw.request_data.iter().position(|r| r.id == req.id) {
            fw.request_data.remove(pos);
        }
        let uri = fw.uri.clone();
        let version = fw.version.clone();
        let generation = fw.generation;
        if self.cfg.enable_impure_hidden_bug && self.hidden_untracked_flag {
            // Control Experiment P2: reads untracked global flag written by EditorSend!
            self.impure_bug_triggered = Some(format!(
                "impure core read untracked global flag while answering id={}",
                req.id
            ));
        }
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
            has_data_choice: false,
            desc: format!(
                "FileWorker({idx}): reply id={} ({})",
                req.id,
                if req.cancelled { "-32800" } else { "ok" }
            ),
        }
    }

    fn step_worker_crash(&mut self, idx: usize) -> StepMeta {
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
            has_data_choice: false,
            desc: format!(
                "FAULT: FileWorker({idx}) crashed (errored={errored}, sent fatal v={version})"
            ),
        }
    }

    fn step_watchdog_crash(&mut self) -> StepMeta {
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
            has_data_choice: false,
            desc: "FAULT: Watchdog SIGKILL (EOF stdout, BrokenPipe stdin)".to_string(),
        }
    }

    fn step_watchdog_early_exit(&mut self) -> StepMeta {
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
            has_data_choice: false,
            desc: "Watchdog: exited cleanly (code 0) after shutdown".to_string(),
        }
    }

    fn step_server_req_emitter(&mut self) -> StepMeta {
        let req = self.watchdog.pending_server_reqs.pop_front().unwrap();
        let method = req["method"].as_str().unwrap_or("?").to_owned();
        let id = req["id"].clone();
        self.watchdog_write(&req);
        StepMeta {
            actor: ActorId::ServerReqEmitter,
            accesses: vec![
                Access::read(Resource::WatchdogState),
                Access::write(Resource::WatchdogState),
                Access::write(Resource::BackendStdout),
            ],
            global: false,
            has_data_choice: false,
            desc: format!("Watchdog -> Host: server req {method}(id={id})"),
        }
    }
}

// ---------------------------------------------------------------------------
// Bounded & Unbounded DPOR + Sleep Sets (Thread 1's 3 Rules) & Full Explorer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchMode {
    Full,
    Dpor,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TerminalSummary {
    host_exit_code: Option<i32>,
    host_disconnected: bool,
    pending_count: usize,
    response_summary: Vec<(String, Vec<Option<i64>>)>,
    show_message_count: usize,
    spurious_restarts: usize,
}

impl TerminalSummary {
    fn from_state(s: &SimState) -> Self {
        let response_summary = s
            .editor_responses
            .iter()
            .map(|(k, vals)| {
                let codes = vals
                    .iter()
                    .map(|v| v.pointer("/error/code").and_then(Value::as_i64))
                    .collect();
                (k.clone(), codes)
            })
            .collect();
        let show_message_count = s
            .editor_notifications
            .iter()
            .filter(|n| n["method"] == "window/showMessage")
            .count();
        Self {
            host_exit_code: s.host_exit_code,
            host_disconnected: s.host_disconnected_error,
            pending_count: s.session.pending_ids().len(),
            response_summary,
            show_message_count,
            spurious_restarts: s.watchdog.spurious_synthetic_restarts,
        }
    }
}

#[derive(Debug, Clone)]
struct Violation {
    reason: String,
    schedule: Vec<usize>,
    #[allow(dead_code)]
    trace: Vec<String>,
}

#[derive(Debug)]
struct ExploreReport {
    runs: usize,
    quiescent_runs: usize,
    sleep_pruned: usize,
    max_depth: usize,
    complete: bool,
    elapsed_ms: f64,
    sometimes_hits: BTreeMap<&'static str, usize>,
    outcomes: BTreeSet<TerminalSummary>,
    violation: Option<Violation>,
}

type Invariant = Box<dyn Fn(&SimState) -> Result<(), String>>;

struct Spec {
    cfg: SimConfig,
    always: Invariant,
    at_quiescence: Invariant,
    required_sometimes: Vec<&'static str>,
    max_preemptions: Option<usize>,
    max_runs: usize,
    stop_on_first_violation: bool,
}

fn explore(spec: &Spec, mode: SearchMode) -> ExploreReport {
    let started = Instant::now();
    let mut report = ExploreReport {
        runs: 0,
        quiescent_runs: 0,
        sleep_pruned: 0,
        max_depth: 0,
        complete: true,
        elapsed_ms: 0.0,
        sometimes_hits: BTreeMap::new(),
        outcomes: BTreeSet::new(),
        violation: None,
    };
    let init = SimState::new(spec.cfg.clone());
    let mut schedule = Vec::new();
    let mut trace = Vec::new();
    dfs(
        spec,
        mode,
        init,
        None,
        0,
        Vec::new(),
        &mut schedule,
        &mut trace,
        &mut report,
    );
    report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    report
}

#[allow(clippy::too_many_arguments)]
fn dfs(
    spec: &Spec,
    mode: SearchMode,
    state: SimState,
    cur: Option<ActorId>,
    preemptions: usize,
    mut sleep: Vec<StepMeta>,
    schedule: &mut Vec<usize>,
    trace: &mut Vec<String>,
    report: &mut ExploreReport,
) {
    if !report.complete || (spec.stop_on_first_violation && report.violation.is_some()) {
        return;
    }
    if schedule.len() > report.max_depth {
        report.max_depth = schedule.len();
    }

    if let Err(reason) = (spec.always)(&state) {
        report.runs += 1;
        if report.violation.is_none() {
            report.violation = Some(Violation {
                reason,
                schedule: schedule.clone(),
                trace: trace.clone(),
            });
        }
        return;
    }

    let mut enabled = state.enabled_actors();
    if enabled.is_empty() {
        report.runs += 1;
        report.quiescent_runs += 1;
        for &tag in &state.sometimes {
            *report.sometimes_hits.entry(tag).or_insert(0) += 1;
        }
        report.outcomes.insert(TerminalSummary::from_state(&state));
        if let Err(reason) = (spec.at_quiescence)(&state)
            && report.violation.is_none()
        {
            report.violation = Some(Violation {
                reason,
                schedule: schedule.clone(),
                trace: trace.clone(),
            });
        }
        if report.runs >= spec.max_runs {
            report.complete = false;
        }
        return;
    }

    // Rule 1 (cur first): put continuing actor `cur` first if enabled.
    let cur_enabled = cur.is_some_and(|c| enabled.contains(&c));
    if cur_enabled {
        let c = cur.unwrap();
        if let Some(pos) = enabled.iter().position(|&a| a == c) {
            enabled.swap(0, pos);
        }
    }

    let mut any_explored = false;
    for (choice_idx, &actor) in enabled.iter().enumerate() {
        if !report.complete || (spec.stop_on_first_violation && report.violation.is_some()) {
            return;
        }
        let is_free = !cur_enabled;
        let is_preempt = cur_enabled && cur != Some(actor);
        if is_preempt && spec.max_preemptions.is_some_and(|max| preemptions >= max) {
            continue;
        }
        if mode == SearchMode::Dpor && sleep.iter().any(|s| s.actor == actor) {
            report.sleep_pruned += 1;
            continue;
        }

        any_explored = true;
        let mut next_state = state.clone();
        let meta = next_state.step(actor);

        let next_sleep = if mode == SearchMode::Dpor {
            sleep
                .iter()
                .filter(|s| !conflicts(s, &meta))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        schedule.push(choice_idx);
        trace.push(meta.desc.clone());
        dfs(
            spec,
            mode,
            next_state,
            Some(actor),
            preemptions + usize::from(is_preempt),
            next_sleep,
            schedule,
            trace,
            report,
        );
        trace.pop();
        schedule.pop();

        // Thread 1 Lean-proved Sleep Set 3 Rules:
        // - Rule 2: never sleep `free` steps under preemption bounding
        // - Rule 3: never sleep `preempt` steps under preemption bounding
        // - Data-choice rule: never sleep steps with internal data choices
        if mode == SearchMode::Dpor && !meta.has_data_choice {
            let allow_sleep = match spec.max_preemptions {
                Some(_) => !is_free && !is_preempt,
                None => true,
            };
            if allow_sleep {
                sleep.push(meta);
            }
        }
    }

    if !any_explored {
        report.runs += 1;
        if report.runs >= spec.max_runs {
            report.complete = false;
        }
    }
}

fn replay_schedule(spec: &Spec, schedule: &[usize]) -> Result<Vec<String>, (String, Vec<String>)> {
    let mut state = SimState::new(spec.cfg.clone());
    let mut cur: Option<ActorId> = None;
    let mut trace = Vec::new();
    for &choice in schedule {
        if let Err(reason) = (spec.always)(&state) {
            return Err((reason, trace));
        }
        let mut enabled = state.enabled_actors();
        if enabled.is_empty() {
            break;
        }
        if let Some(c) = cur
            && let Some(pos) = enabled.iter().position(|&a| a == c)
        {
            enabled.swap(0, pos);
        }
        let actor = enabled.get(choice).copied().unwrap_or_else(|| enabled[0]);
        let meta = state.step(actor);
        trace.push(meta.desc);
        cur = Some(actor);
    }
    while !state.enabled_actors().is_empty() {
        if let Err(reason) = (spec.always)(&state) {
            return Err((reason, trace));
        }
        let mut enabled = state.enabled_actors();
        if let Some(c) = cur
            && let Some(pos) = enabled.iter().position(|&a| a == c)
        {
            enabled.swap(0, pos);
        }
        let actor = enabled[0];
        let meta = state.step(actor);
        trace.push(meta.desc);
        cur = Some(actor);
    }
    if let Err(reason) = (spec.at_quiescence)(&state) {
        return Err((reason, trace));
    }
    Ok(trace)
}

// ---------------------------------------------------------------------------
// Standard Invariants & Scenario Builders
// ---------------------------------------------------------------------------

fn standard_always(s: &SimState) -> Result<(), String> {
    if let Some(err) = &s.host_forwarded_stale_result {
        return Err(err.clone());
    }
    if let Some(err) = &s.host_forwarded_cancelled_result {
        return Err(err.clone());
    }
    if let Some(err) = &s.host_forwarded_unsupported_server_req {
        return Err(err.clone());
    }
    if let Some(err) = &s.impure_bug_triggered {
        return Err(err.clone());
    }
    for (id, resps) in &s.editor_responses {
        if resps.len() > 1 {
            return Err(format!("duplicate responses for id={id}: {resps:?}"));
        }
    }
    Ok(())
}

/// Verifies that all expected requests completed with zero stuck pending requests,
/// and that driving clean shutdown+exit from this quiescent state succeeds with exit code 0.
fn active_phase_quiescence(expected_req_ids: Vec<Value>) -> Invariant {
    Box::new(move |s: &SimState| {
        if !s.session.pending_ids().is_empty() {
            return Err(format!(
                "quiescence reached with stuck pending requests: {:?}",
                s.session.pending_ids()
            ));
        }
        for id in &expected_req_ids {
            let key = SimState::id_key(id);
            if !s.editor_responses.contains_key(&key) {
                return Err(format!("request id={id} never received a response"));
            }
        }
        // Verify clean teardown from this quiescent state!
        let mut teardown = s.clone();
        teardown.in_setup = true; // disable further faults during teardown check
        teardown.script = vec![
            ClientAction::Send(msg_shutdown(99)),
            ClientAction::WaitResponse(json!(99)),
            ClientAction::Send(msg_exit()),
            ClientAction::CloseStdin,
        ];
        teardown.script_pc = 0;
        teardown.run_to_quiescence_deterministic();
        if teardown.host_alive || teardown.host_exit_code != Some(0) {
            return Err(format!(
                "clean teardown failed from quiescent state: alive={} exit={:?}",
                teardown.host_alive, teardown.host_exit_code
            ));
        }
        Ok(())
    })
}

fn msg_init(id: i64, refresh: bool, registration: bool) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "capabilities": {
                "workspace": {
                    "semanticTokens": {"refreshSupport": refresh},
                    "didChangeWatchedFiles": {"dynamicRegistration": registration}
                }
            }
        }
    })
}

fn msg_initialized() -> Value {
    json!({"jsonrpc": "2.0", "method": "initialized", "params": {}})
}

fn msg_did_open(uri: &str, version: i64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {"uri": uri, "languageId": "lean4", "version": version, "text": "def a := 1"}}
    })
}

fn msg_did_change(uri: &str, version: i64, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didChange",
        "params": {
            "textDocument": {"uri": uri, "version": version},
            "contentChanges": [{"text": text}]
        }
    })
}

fn msg_did_close(uri: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didClose",
        "params": {"textDocument": {"uri": uri}}
    })
}

fn msg_hover(id: Value, uri: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "textDocument/hover",
        "params": {"textDocument": {"uri": uri}, "position": {"line": 0, "character": 4}}
    })
}

fn msg_cancel(id: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "$/cancelRequest",
        "params": {"id": id}
    })
}

fn msg_shutdown(id: i64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "shutdown", "params": null})
}

fn msg_exit() -> Value {
    json!({"jsonrpc": "2.0", "method": "exit"})
}

fn setup_open_a(refresh: bool, reg: bool) -> Vec<ClientAction> {
    vec![
        ClientAction::Send(msg_init(1, refresh, reg)),
        ClientAction::WaitResponse(json!(1)),
        ClientAction::Send(msg_initialized()),
        ClientAction::Send(msg_did_open(URI_A, 1)),
    ]
}

fn assert_full_matches_dpor(name: &str, spec: &Spec) -> (ExploreReport, ExploreReport) {
    let full = explore(spec, SearchMode::Full);
    let dpor = explore(spec, SearchMode::Dpor);
    let reduction = if full.runs > 0 {
        (1.0 - (dpor.runs as f64 / full.runs as f64)) * 100.0
    } else {
        0.0
    };
    eprintln!(
        "[{name}] Full: runs={} (q={}) depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
        full.runs,
        full.quiescent_runs,
        full.max_depth,
        full.complete,
        full.violation.is_some(),
        full.elapsed_ms,
        full.sometimes_hits
    );
    eprintln!(
        "[{name}] DPOR: runs={} (q={}, pruned={}) reduction={:.1}% depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
        dpor.runs,
        dpor.quiescent_runs,
        dpor.sleep_pruned,
        reduction,
        dpor.max_depth,
        dpor.complete,
        dpor.violation.is_some(),
        dpor.elapsed_ms,
        dpor.sometimes_hits
    );
    assert!(full.complete, "[{name}] Full hit max_runs (incomplete!)");
    assert!(dpor.complete, "[{name}] DPOR hit max_runs (incomplete!)");
    assert_eq!(
        full.violation.is_some(),
        dpor.violation.is_some(),
        "[{name}] Full vs DPOR violation mismatch!"
    );
    if full.violation.is_none() {
        assert_eq!(
            full.outcomes, dpor.outcomes,
            "[{name}] Full vs DPOR terminal outcome set mismatch!"
        );
        for req in &spec.required_sometimes {
            assert!(
                full.sometimes_hits.get(req).copied().unwrap_or(0) > 0,
                "[{name}] Full missed required Sometimes: {req}"
            );
            assert!(
                dpor.sometimes_hits.get(req).copied().unwrap_or(0) > 0,
                "[{name}] DPOR missed required Sometimes: {req}"
            );
        }
    }
    (full, dpor)
}

fn assert_dpor_complete(name: &str, spec: &Spec) -> ExploreReport {
    let dpor = explore(spec, SearchMode::Dpor);
    eprintln!(
        "[{name}] DPOR-only: runs={} (q={}, pruned={}) depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
        dpor.runs,
        dpor.quiescent_runs,
        dpor.sleep_pruned,
        dpor.max_depth,
        dpor.complete,
        dpor.violation.is_some(),
        dpor.elapsed_ms,
        dpor.sometimes_hits
    );
    assert!(dpor.complete, "[{name}] DPOR hit max_runs (incomplete!)");
    assert!(
        dpor.violation.is_none(),
        "[{name}] DPOR violation: {:?}",
        dpor.violation
    );
    for req in &spec.required_sometimes {
        assert!(
            dpor.sometimes_hits.get(req).copied().unwrap_or(0) > 0,
            "[{name}] DPOR missed required Sometimes: {req}"
        );
    }
    dpor
}

// ---------------------------------------------------------------------------
// Scenarios S1 - S8
// ---------------------------------------------------------------------------

fn spec_s1_edit_race(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_did_change(URI_A, 2, "def a := 2")),
            ],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2)]),
        required_sometimes: vec!["stale_response_suppressed", "fresh_response_before_edit"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s2_cancel_and_crash(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_cancel(json!(2))),
            ],
            max_worker_crashes: 1,
            worker_crash_uris: vec![0],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2)]),
        required_sometimes: vec![
            "cancel_rewrote_response_to_32800",
            "response_beat_cancel",
            "cancel_plus_worker_crash",
        ],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s3_fatal_inflight_race(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![ClientAction::Send(msg_hover(json!(2), URI_A))],
            max_worker_crashes: 1,
            worker_crash_uris: vec![0],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2)]),
        required_sometimes: vec![
            "hover_hit_before_crash_32902",
            "hover_after_fatal_restarted",
            "hover_crossed_fatal_in_flight",
        ],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s4_fatal_followup_and_double_crash(max_preemptions: Option<usize>) -> Spec {
    // Setup runs crash #1 deterministically? Actually we trigger crash #1 via a
    // single hover after fatal, and explore crash #2 concurrently with hover(2) & hover(3).
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitResponse(json!(2)),
                ClientAction::Send(msg_hover(json!(3), URI_A)),
            ],
            max_worker_crashes: 2,
            worker_crash_uris: vec![0],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2), json!(3)]),
        required_sometimes: vec![
            "hover_after_fatal_restarted",
            "hover_crossed_fatal_in_flight",
            "recovery_then_second_request",
            "double_crash_recovered",
        ],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s6a_unsupported_server_reqs(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitResponse(json!(2)),
            ],
            client_supports_refresh: false,
            client_supports_registration: false,
            server_reqs: vec![
                json!({"jsonrpc": "2.0", "id": 0, "method": "client/registerCapability", "params": {
                    "registrations": [{"id": "w", "method": "workspace/didChangeWatchedFiles"}]
                }}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "workspace/semanticTokens/refresh"}),
            ],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            active_phase_quiescence(vec![json!(1), json!(2)])(s)?;
            let reg = s
                .watchdog
                .server_req_responses
                .get("0")
                .ok_or_else(|| "missing response to registerCapability".to_string())?;
            if reg.pointer("/error/code").and_then(Value::as_i64) != Some(-32601) {
                return Err(format!("expected -32601 for registerCapability, got {reg}"));
            }
            let refr = s
                .watchdog
                .server_req_responses
                .get("2")
                .ok_or_else(|| "missing response to refresh".to_string())?;
            if refr.get("error").is_some() || refr["result"] != Value::Null {
                return Err(format!("expected null ack for refresh, got {refr}"));
            }
            Ok(())
        }),
        required_sometimes: vec!["colliding_id_handled"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s6a_single_unsupported_reg(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitResponse(json!(2)),
            ],
            client_supports_refresh: false,
            client_supports_registration: false,
            server_reqs: vec![json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "client/registerCapability",
                "params": {"registrations": [{"id": "w", "method": "workspace/didChangeWatchedFiles"}]}
            })],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            active_phase_quiescence(vec![json!(1), json!(2)])(s)?;
            let reg = s
                .watchdog
                .server_req_responses
                .get("2")
                .ok_or_else(|| "missing response to registerCapability".to_string())?;
            if reg.pointer("/error/code").and_then(Value::as_i64) != Some(-32601) {
                return Err(format!("expected -32601 for registerCapability, got {reg}"));
            }
            Ok(())
        }),
        required_sometimes: vec!["colliding_id_handled"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s6b_supported_server_reqs(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(true, true),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitAllResponses(vec![json!(2)]),
                ClientAction::WaitServerRequest("workspace/semanticTokens/refresh"),
            ],
            client_supports_refresh: true,
            client_supports_registration: true,
            server_reqs: vec![json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "workspace/semanticTokens/refresh"
            })],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2)]),
        required_sometimes: vec!["colliding_id_handled"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s7a_watchdog_crash_pending(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_did_change(URI_A, 2, "def a := 2")),
            ],
            max_watchdog_crashes: 1,
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            if !s.watchdog.alive {
                if s.host_alive {
                    return Err("host did not terminate after watchdog crash".to_string());
                }
                if s.host_exit_code != Some(255) {
                    return Err(format!(
                        "expected exit code 255 on watchdog crash, got {:?}",
                        s.host_exit_code
                    ));
                }
                let has_notice = s
                    .editor_notifications
                    .iter()
                    .any(|n| n["method"] == "window/showMessage" && n["params"]["type"] == 1);
                if !has_notice {
                    return Err(
                        "missing window/showMessage error notification on watchdog crash"
                            .to_string(),
                    );
                }
                if !s.session.pending_ids().is_empty() {
                    return Err(format!(
                        "host left unfailed pending requests on watchdog crash: {:?}",
                        s.session.pending_ids()
                    ));
                }
            } else if !s.session.pending_ids().is_empty() {
                return Err(format!("stuck pending: {:?}", s.session.pending_ids()));
            }
            Ok(())
        }),
        required_sometimes: vec![
            "crash_detected_via_server_closed",
            "crash_detected_via_write_failed",
        ],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s7b_exit_vs_watchdog_early_exit(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: vec![
                ClientAction::Send(msg_init(1, false, false)),
                ClientAction::WaitResponse(json!(1)),
                ClientAction::Send(msg_initialized()),
                ClientAction::Send(msg_shutdown(2)),
                ClientAction::WaitResponse(json!(2)),
            ],
            // Client sends a late response to a server notification/request right before exit
            // while Watchdog exits cleanly after shutdown, so Writer can observe BrokenPipe
            // before HostLoop processes Client(exit).
            script: vec![
                ClientAction::Send(json!({"jsonrpc": "2.0", "id": 0, "result": null})),
                ClientAction::Send(msg_exit()),
                ClientAction::CloseStdin,
            ],
            allow_watchdog_early_exit: true,
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            if s.host_alive {
                return Err("host did not terminate".to_string());
            }
            if s.session.exited() && s.watchdog.exit_code == Some(0) {
                if s.host_exit_code != Some(0) {
                    return Err(format!(
                        "exit raced with clean backend stop: got exit {:?} instead of 0",
                        s.host_exit_code
                    ));
                }
                if s.editor_notifications
                    .iter()
                    .any(|n| n["method"] == "window/showMessage")
                {
                    return Err(
                        "bogus window/showMessage emitted after client sent exit".to_string()
                    );
                }
            }
            Ok(())
        }),
        required_sometimes: vec![],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

#[cfg(not(debug_assertions))]
fn spec_s8_multifile_scaling(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: vec![
                ClientAction::Send(msg_init(1, false, false)),
                ClientAction::WaitResponse(json!(1)),
                ClientAction::Send(msg_initialized()),
                ClientAction::Send(msg_did_open(URI_A, 1)),
                ClientAction::Send(msg_did_open(URI_B, 1)),
            ],
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_hover(json!(3), URI_B)),
                ClientAction::Send(msg_did_change(URI_A, 2, "def a := 2")),
            ],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2), json!(3)]),
        required_sometimes: vec!["stale_response_suppressed", "fresh_response_before_edit"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s8_multifile_independent(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: vec![
                ClientAction::Send(msg_init(1, false, false)),
                ClientAction::WaitResponse(json!(1)),
                ClientAction::Send(msg_initialized()),
                ClientAction::Send(msg_did_open(URI_A, 1)),
                ClientAction::Send(msg_did_open(URI_B, 1)),
            ],
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_hover(json!(3), URI_B)),
            ],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2), json!(3)]),
        required_sometimes: vec!["fresh_response_before_edit"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn dst_s1_edit_race() {
    let spec_unbounded = spec_s1_edit_race(None);
    let (full, dpor) = assert_full_matches_dpor("S1_edit_race(unbounded)", &spec_unbounded);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    let spec_b2 = spec_s1_edit_race(Some(2));
    let (full2, dpor2) = assert_full_matches_dpor("S1_edit_race(bound=2)", &spec_b2);
    assert!(full2.violation.is_none(), "{:?}", full2.violation);
    assert!(dpor2.violation.is_none(), "{:?}", dpor2.violation);
}

#[test]
fn dst_s2_cancel_and_crash() {
    let spec_unb = spec_s2_cancel_and_crash(None);
    assert_dpor_complete("S2_cancel_and_crash(unbounded)", &spec_unb);
}

#[test]
fn dst_s3_fatal_inflight_race() {
    let spec = spec_s3_fatal_inflight_race(None);
    let (full, dpor) = assert_full_matches_dpor("S3_fatal_inflight_race(unbounded)", &spec);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    // Verify Thread 2's lesson: replaying the Stage 1 S3 counterexample schedule
    // [0, 0, 0, 0, 1, 0, 0, 0, 0] on the fixed host shifts step count (9 -> 15 steps)
    // because HostLoop emits a synthetic didChange on Server(fileProgress fatal).
    let old_schedule = [0, 0, 0, 0, 1, 0, 0, 0, 0];
    let replayed = replay_schedule(&spec, &old_schedule)
        .expect("fixed host should recover from Stage 1 S3 counterexample schedule");
    eprintln!(
        "[S3_old_replay] old 9-step schedule shifted to {} steps and recovered cleanly",
        replayed.len()
    );
    assert!(replayed.len() > old_schedule.len());
}

#[test]
fn dst_s4_fatal_followup_and_double_crash() {
    let spec_unb = spec_s4_fatal_followup_and_double_crash(None);
    assert_dpor_complete("S4_fatal_double_crash(unbounded)", &spec_unb);
}

#[test]
fn dst_s5_reopen_same_version_vs_stale_fatal() {
    // Open a.lean (v1), crash Worker 1 so stale fatal(v1) is sitting in backend_stdout,
    // and race stale fatal(v1) against didClose -> didOpen(v1) in every interleaving;
    // at quiescence, verify a follow-up hover(2) on the reopened document succeeds cleanly
    // and measure whether stale fatal(v1) causes a harmless no-op synthetic didChange.
    let mut init = SimState::new(SimConfig {
        setup: setup_open_a(false, false),
        script: vec![],
        max_worker_crashes: 1,
        worker_crash_uris: vec![0],
        ..Default::default()
    });
    init.step(ActorId::WorkerCrash(0));
    init.script = vec![
        ClientAction::Send(msg_did_close(URI_A)),
        ClientAction::Send(msg_did_open(URI_A, 1)),
    ];
    init.script_pc = 0;
    for _ in 0..2 {
        init.step(ActorId::EditorSend);
    }

    let spec = Spec {
        cfg: init.cfg.clone(),
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            let mut followup = s.clone();
            followup.in_setup = true;
            followup.script = vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitResponse(json!(2)),
                ClientAction::Send(msg_shutdown(99)),
                ClientAction::WaitResponse(json!(99)),
                ClientAction::Send(msg_exit()),
                ClientAction::CloseStdin,
            ];
            followup.script_pc = 0;
            followup.run_to_quiescence_deterministic();
            if !followup.session.pending_ids().is_empty() {
                return Err(format!(
                    "stuck pending on follow-up hover after reopen: {:?}",
                    followup.session.pending_ids()
                ));
            }
            if !followup.editor_responses.contains_key("2") {
                return Err("follow-up hover(2) after reopen got no response".to_string());
            }
            if followup.host_alive || followup.host_exit_code != Some(0) {
                return Err(format!(
                    "teardown failed after reopen: alive={} exit={:?}",
                    followup.host_alive, followup.host_exit_code
                ));
            }
            Ok(())
        }),
        required_sometimes: vec!["stale_fatal_arrived_after_reopen"],
        max_preemptions: None,
        max_runs: 100_000,
        stop_on_first_violation: true,
    };

    let run_from = |mode: SearchMode| {
        let started = Instant::now();
        let mut report = ExploreReport {
            runs: 0,
            quiescent_runs: 0,
            sleep_pruned: 0,
            max_depth: 0,
            complete: true,
            elapsed_ms: 0.0,
            sometimes_hits: BTreeMap::new(),
            outcomes: BTreeSet::new(),
            violation: None,
        };
        let mut schedule = Vec::new();
        let mut trace = Vec::new();
        dfs(
            &spec,
            mode,
            init.clone(),
            None,
            0,
            Vec::new(),
            &mut schedule,
            &mut trace,
            &mut report,
        );
        report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        report
    };

    let full = run_from(SearchMode::Full);
    let dpor = run_from(SearchMode::Dpor);
    let reduction = (1.0 - (dpor.runs as f64 / full.runs as f64)) * 100.0;
    eprintln!(
        "[S5_reopen_stale_fatal(unbounded)] Full: runs={} (q={}) depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
        full.runs,
        full.quiescent_runs,
        full.max_depth,
        full.complete,
        full.violation.is_some(),
        full.elapsed_ms,
        full.sometimes_hits
    );
    eprintln!(
        "[S5_reopen_stale_fatal(unbounded)] DPOR: runs={} (q={}, pruned={}) reduction={:.1}% depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
        dpor.runs,
        dpor.quiescent_runs,
        dpor.sleep_pruned,
        reduction,
        dpor.max_depth,
        dpor.complete,
        dpor.violation.is_some(),
        dpor.elapsed_ms,
        dpor.sometimes_hits
    );
    assert!(full.complete && dpor.complete);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);
    assert_eq!(full.outcomes, dpor.outcomes);
    assert!(
        full.sometimes_hits
            .get("stale_fatal_arrived_after_reopen")
            .copied()
            .unwrap_or(0)
            > 0
    );
    assert!(
        dpor.sometimes_hits
            .get("stale_fatal_arrived_after_reopen")
            .copied()
            .unwrap_or(0)
            > 0
    );
}

#[test]
fn dst_s6a_unsupported_server_reqs() {
    let spec_single = spec_s6a_single_unsupported_reg(None);
    let (full, dpor) = assert_full_matches_dpor("S6a_unsupported_reg(unbounded)", &spec_single);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    let spec_both = spec_s6a_unsupported_server_reqs(None);
    assert_dpor_complete("S6a_unsupported_both(unbounded)", &spec_both);
}

#[test]
fn dst_s6b_supported_server_reqs() {
    let spec = spec_s6b_supported_server_reqs(None);
    let (full, dpor) = assert_full_matches_dpor("S6b_supported_server_reqs(unbounded)", &spec);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);
}

#[test]
fn dst_s7a_watchdog_crash_pending() {
    let spec_b1 = spec_s7a_watchdog_crash_pending(Some(1));
    let (full, dpor) = assert_full_matches_dpor("S7a_watchdog_crash_pending(bound=1)", &spec_b1);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    let spec_unb = spec_s7a_watchdog_crash_pending(None);
    assert_dpor_complete("S7a_watchdog_crash_pending(unbounded)", &spec_unb);
}

#[test]
fn dst_s7b_exit_vs_watchdog_early_exit() {
    let spec_b1 = spec_s7b_exit_vs_watchdog_early_exit(Some(1));
    let (full, dpor) = assert_full_matches_dpor("S7b_exit_vs_early_exit(bound=1)", &spec_b1);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    let spec_unb = spec_s7b_exit_vs_watchdog_early_exit(None);
    assert_dpor_complete("S7b_exit_vs_early_exit(unbounded)", &spec_unb);
}

#[test]
fn dst_s8_multifile_scaling() {
    let spec_indep = spec_s8_multifile_independent(None);
    let (full, dpor) = assert_full_matches_dpor("S8a_multifile_indep(unbounded)", &spec_indep);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    // Keep S8b (77k runs) fast in debug builds; run full S8b under release benchmarks.
    #[cfg(not(debug_assertions))]
    {
        let spec_edit = spec_s8_multifile_scaling(None);
        assert_dpor_complete("S8b_multifile_with_edit(unbounded)", &spec_edit);
    }
}

#[test]
fn dst_control_p1_pure_core_bug_caught_by_both() {
    let mut spec = spec_s1_edit_race(None);
    spec.cfg.enable_pure_core_bug = true;
    let (full, dpor) = assert_full_matches_dpor("P1_pure_core_bug(unbounded)", &spec);
    assert!(full.violation.is_some());
    assert!(dpor.violation.is_some());
    assert!(replay_schedule(&spec, &dpor.violation.unwrap().schedule).is_err());
}

#[test]
fn dst_control_p2_impure_hidden_state_breaks_dpor() {
    // Setup opens BOTH a.lean and b.lean, and delivers hover(id=2) to FileWorker(0)
    // WITHOUT answering it yet. Then concurrently:
    // - FileWorker(0) (on a.lean) answers hover(id=2) — reads untracked hidden global flag!
    // - EditorSend sends didChange(b.lean, v2) — sets untracked hidden global flag!
    // Because a.lean (Worker(0)) and b.lean (EditorState/ClientToHost -> Worker(1)) have
    // completely disjoint declared DPOR resource sets, if FileWorker(0) runs first and is
    // slept, DPOR NEVER explores didChange(b.lean) before FileWorker(0) and returns
    // violated=false, complete=true (FALSE NEGATIVE), while Full catches the violation!
    let mut init = SimState::new(SimConfig {
        setup: vec![
            ClientAction::Send(msg_init(1, false, false)),
            ClientAction::WaitResponse(json!(1)),
            ClientAction::Send(msg_initialized()),
            ClientAction::Send(msg_did_open(URI_A, 1)),
            ClientAction::Send(msg_did_open(URI_B, 1)),
        ],
        script: vec![ClientAction::Send(msg_did_change(URI_B, 2, "def b := 2"))],
        enable_impure_hidden_bug: true,
        ..Default::default()
    });
    // Deliver hover(id=2, a.lean) right into FileWorker(0)'s inbox before branching
    init.script = vec![ClientAction::Send(msg_hover(json!(2), URI_A))];
    init.script_pc = 0;
    for actor in [
        ActorId::EditorSend,
        ActorId::ClientPump,
        ActorId::HostLoop,
        ActorId::Writer,
        ActorId::Watchdog,
    ] {
        init.step(actor);
    }
    // Now FileWorker(0) is enabled AND EditorSend (didChange b.lean) is enabled!
    init.script = vec![ClientAction::Send(msg_did_change(URI_B, 2, "def b := 2"))];
    init.script_pc = 0;

    let spec = Spec {
        cfg: init.cfg.clone(),
        always: Box::new(standard_always),
        at_quiescence: Box::new(|_| Ok(())),
        required_sometimes: vec![],
        max_preemptions: None,
        max_runs: 10_000,
        stop_on_first_violation: true,
    };

    // Start DFS with FileWorker(0) as the continuing actor (or explored first) so
    // the clean ordering FileWorker(0) -> EditorSend is explored first and FileWorker(0)
    // is added to the sleep set!
    let run_from = |mode: SearchMode| {
        let started = Instant::now();
        let mut report = ExploreReport {
            runs: 0,
            quiescent_runs: 0,
            sleep_pruned: 0,
            max_depth: 0,
            complete: true,
            elapsed_ms: 0.0,
            sometimes_hits: BTreeMap::new(),
            outcomes: BTreeSet::new(),
            violation: None,
        };
        let mut schedule = Vec::new();
        let mut trace = Vec::new();
        dfs(
            &spec,
            mode,
            init.clone(),
            Some(ActorId::FileWorker(0)),
            0,
            Vec::new(),
            &mut schedule,
            &mut trace,
            &mut report,
        );
        report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        report
    };

    let full = run_from(SearchMode::Full);
    let dpor = run_from(SearchMode::Dpor);
    eprintln!(
        "[P2_impure_hidden_state] Full: runs={} complete={} violated={:?}",
        full.runs,
        full.complete,
        full.violation.as_ref().map(|v| &v.reason)
    );
    eprintln!(
        "[P2_impure_hidden_state] DPOR: runs={} (pruned={}) complete={} violated={:?}",
        dpor.runs,
        dpor.sleep_pruned,
        dpor.complete,
        dpor.violation.as_ref().map(|v| &v.reason)
    );
    assert!(
        full.violation.is_some(),
        "Full MUST catch impure hidden-state bug"
    );
    assert!(dpor.complete, "DPOR MUST finish completely");
    assert!(
        dpor.violation.is_none(),
        "DPOR MUST miss the untracked hidden global mutation (demonstrating false negative)"
    );
}
