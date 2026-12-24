use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::framing;
use crate::gate::{Action, Gate};
use crate::recovery::{Recovery, ServerAction};
use crate::toolchain;

struct Trace(Option<std::fs::File>);

impl Trace {
    fn from_path(prefix: Option<std::ffi::OsString>) -> Self {
        let Some(mut path) = prefix.filter(|value| !value.is_empty()) else {
            return Self(None);
        };
        path.push(format!(".{}.jsonl", std::process::id()));
        match std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
        {
            Ok(file) => Self(Some(file)),
            Err(error) => {
                eprintln!(
                    "leansail: disabling trace {}: {error}",
                    Path::new(&path).display()
                );
                Self(None)
            }
        }
    }

    fn new() -> Self {
        Self::from_path(std::env::var_os("LEANSAIL_TRACE"))
    }

    fn event(&mut self, event: &str) {
        use std::io::Write;

        let Some(file) = self.0.as_mut() else {
            return;
        };
        let result = (|| -> io::Result<()> {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let ns = ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
            writeln!(
                file,
                "{}",
                json!({"event":event, "ns":ns, "pid":std::process::id()})
            )?;
            file.flush()
        })();
        if let Err(error) = result {
            eprintln!("leansail: disabling trace after write failure: {error}");
            self.0 = None;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DisconnectReason {
    BodyTooLarge,
    InvalidFrame(String),
    InvalidJson(&'static str),
    Eof,
    WriteFailed,
    QueueOverflow,
}

impl DisconnectReason {
    fn from_read_error(error: &io::Error) -> Self {
        let detail = error.to_string();
        if detail.contains("exceeds 64 MiB") {
            Self::BodyTooLarge
        } else {
            Self::InvalidFrame(detail)
        }
    }

    fn from_sink(overflowed: bool) -> Self {
        if overflowed {
            Self::QueueOverflow
        } else {
            Self::WriteFailed
        }
    }

    fn summary(&self) -> String {
        match self {
            Self::BodyTooLarge => "backend frame exceeded 64 MiB limit".to_owned(),
            Self::InvalidFrame(detail) => format!("invalid backend LSP frame: {detail}"),
            Self::InvalidJson(detail) => format!("invalid backend message: {detail}"),
            Self::Eof => "backend stdout closed unexpectedly".to_owned(),
            Self::WriteFailed => "failed to write to backend stdin".to_owned(),
            Self::QueueOverflow => "backend write queue exceeded 256 MiB limit".to_owned(),
        }
    }
}

pub(crate) enum Event {
    Client(Vec<u8>),
    Server(Vec<u8>),
    ClientClosed,
    ServerClosed,
    WriteFailed,
    Failed(io::Error, bool),
}

const WRITE_QUEUE_LIMIT: usize = 256 * 1024 * 1024;

pub(crate) trait BackendSink {
    fn is_open(&self) -> bool;
    fn overflowed(&self) -> bool {
        false
    }
    fn send(&mut self, frame: Vec<u8>) -> bool;
    fn close(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    Continue,
    Stop,
}

struct WriteQueueState {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
    closed: bool,
    failed: bool,
}

struct WriteQueue {
    state: Mutex<WriteQueueState>,
    ready: Condvar,
    limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnqueueError {
    Closed,
    Overflow,
}

impl WriteQueue {
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(WriteQueueState {
                frames: VecDeque::new(),
                bytes: 0,
                closed: false,
                failed: false,
            }),
            ready: Condvar::new(),
            limit,
        })
    }

    fn push(&self, frame: Vec<u8>) -> Result<(), EnqueueError> {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.failed {
            return Err(EnqueueError::Closed);
        }
        if state.bytes.saturating_add(frame.len()) > self.limit {
            state.failed = true;
            state.frames.clear();
            state.bytes = 0;
            self.ready.notify_all();
            return Err(EnqueueError::Overflow);
        }
        state.bytes += frame.len();
        state.frames.push_back(frame);
        self.ready.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<Vec<u8>> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.failed {
                return None;
            }
            if let Some(frame) = state.frames.pop_front() {
                state.bytes -= frame.len();
                return Some(frame);
            }
            if state.closed {
                return None;
            }
            state = self.ready.wait(state).unwrap();
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.ready.notify_all();
    }

    fn fail(&self) {
        let mut state = self.state.lock().unwrap();
        state.failed = true;
        state.frames.clear();
        state.bytes = 0;
        self.ready.notify_all();
    }
}

struct ChannelSink {
    queue: Option<Arc<WriteQueue>>,
    closed: Option<Instant>,
    overflowed: bool,
}

impl ChannelSink {
    fn new(queue: Arc<WriteQueue>) -> Self {
        Self {
            queue: Some(queue),
            closed: None,
            overflowed: false,
        }
    }
}

impl BackendSink for ChannelSink {
    fn is_open(&self) -> bool {
        self.queue.is_some()
    }

    fn overflowed(&self) -> bool {
        self.overflowed
    }

    fn send(&mut self, frame: Vec<u8>) -> bool {
        let Some(queue) = self.queue.as_ref() else {
            return false;
        };
        match queue.push(frame) {
            Ok(()) => true,
            Err(EnqueueError::Overflow) => {
                self.overflowed = true;
                self.close();
                false
            }
            Err(EnqueueError::Closed) => false,
        }
    }

    fn close(&mut self) {
        if let Some(queue) = self.queue.take() {
            queue.close();
            self.closed = Some(Instant::now());
        }
    }
}

fn request_id(value: &Value) -> bool {
    value.is_string() || value.is_i64() || value.is_u64()
}

fn response_error(error: &Value) -> bool {
    (error["code"].is_i64() || error["code"].is_u64()) && error["message"].is_string()
}

fn parse_message(body: &[u8]) -> Result<Value, (Value, i32, &'static str)> {
    let message: Value =
        serde_json::from_slice(body).map_err(|_| (Value::Null, -32700, "Invalid JSON syntax"))?;
    // LSP uses individual JSON-RPC messages, not batches. Validate the envelope
    // before looking up IDs, but leave the contents of parameters and results to Lean.
    let has_result = message.get("result").is_some();
    let has_error = message.get("error").is_some();
    // Clients may send null instead of omitting params.
    let structured_params = message
        .get("params")
        .is_none_or(|params| params.is_object() || params.is_array() || params.is_null());
    let id = message.as_object().and_then(|obj| obj.get("id"));
    let valid = message["jsonrpc"] == "2.0"
        && match message.as_object().and_then(|obj| obj.get("method")) {
            Some(method) => {
                method.is_string()
                    && !has_result
                    && !has_error
                    && id.is_none_or(request_id)
                    && structured_params
            }
            None => {
                id.is_some_and(|id| id.is_null() || request_id(id))
                    && (has_result ^ has_error)
                    && (!has_error || response_error(&message["error"]))
            }
        };
    if !valid {
        let extracted_id = id
            .filter(|value| request_id(value))
            .cloned()
            .unwrap_or(Value::Null);
        return Err((extracted_id, -32600, "Invalid LSP message"));
    }
    Ok(message)
}

/// Returns a warning about the project named by an initialize request, if any.
pub(crate) type ProjectCheck = fn(&Value) -> Option<String>;

#[derive(Clone)]
pub(crate) struct Session {
    project_check: ProjectCheck,
    warning: Option<String>,
    gate: Gate,
    recovery: Recovery,
    closed: bool,
    stdout_closed: bool,
}

impl Session {
    pub(crate) fn new(project_check: ProjectCheck) -> Self {
        Self {
            project_check,
            warning: None,
            gate: Gate::new(),
            recovery: Recovery::default(),
            closed: false,
            stdout_closed: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_ids(&self) -> Vec<Value> {
        self.recovery.pending_ids()
    }

    #[cfg(test)]
    pub(crate) fn is_crashed(&self, uri: &str) -> bool {
        self.recovery.is_crashed(uri)
    }

    #[cfg(test)]
    pub(crate) fn exited(&self) -> bool {
        self.gate.exited()
    }

    fn write_client(&mut self, stdout: &mut impl io::Write, body: &[u8]) -> io::Result<()> {
        if self.gate.exited() || self.closed || self.stdout_closed {
            return Ok(());
        }
        match framing::write(stdout, body) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                self.stdout_closed = true;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn invalid_request(
        &mut self,
        stdout: &mut impl io::Write,
        id: Value,
        code: i32,
        message: &str,
    ) -> io::Result<Flow> {
        let reply_id = if !id.is_null() && self.recovery.has_pending(&id) {
            Value::Null
        } else {
            id
        };
        let reply = json!({"jsonrpc":"2.0","id":reply_id,"error":{"code":code,"message":message}});
        self.write_client(stdout, &serde_json::to_vec(&reply)?)?;
        Ok(Flow::Continue)
    }

    fn disconnect_backend(
        &mut self,
        stdout: &mut impl io::Write,
        reason: DisconnectReason,
    ) -> io::Result<Flow> {
        let summary = reason.summary();
        let pending: Vec<Value> = self.recovery.fail_pending().collect();
        let detail = format!("Connection to the native Lean backend closed ({summary})");
        let notice = format!(
            "Connection to the native Lean backend closed ({summary}). Restart the language server."
        );
        for id in pending {
            let reply = json!({"jsonrpc":"2.0", "id":id,
                "error":{"code":-32603,"message":detail}});
            self.write_client(stdout, &serde_json::to_vec(&reply)?)?;
        }
        let notification = json!({"jsonrpc":"2.0", "method":"window/showMessage",
            "params":{"type":1,"message":notice}});
        self.write_client(stdout, &serde_json::to_vec(&notification)?)?;
        Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("connection to the native Lean backend closed before exit ({summary})"),
        ))
    }

    pub(crate) fn handle(
        &mut self,
        event: Event,
        stdout: &mut impl io::Write,
        backend: &mut impl BackendSink,
        trace: &mut impl FnMut(&str),
    ) -> io::Result<Flow> {
        match event {
            Event::Client(_) | Event::ClientClosed | Event::Failed(_, true) if self.closed => {}
            Event::Client(body) => {
                let message = match parse_message(&body) {
                    Ok(message) => message,
                    Err((id, code, message)) => {
                        return self.invalid_request(stdout, id, code, message);
                    }
                };
                if message.get("method").is_some()
                    && message
                        .get("id")
                        .is_some_and(|id| self.recovery.has_pending(id))
                {
                    return self.invalid_request(
                        stdout,
                        Value::Null,
                        -32600,
                        "Request ID is already in use",
                    );
                }
                // The gate still owns forwarding. A cancellation can suppress a
                // pending ordinary reply even when the gate is already stopping.
                self.recovery.observe_cancellation(&message);
                match self.gate.client(&message) {
                    Action::Forward => {
                        if message["method"] == "initialize" {
                            self.warning = (self.project_check)(&message);
                        }
                        if backend.is_open()
                            && !forward(backend, self.recovery.client(&message), body)?
                            && !self.gate.exited()
                            && !self.closed
                        {
                            return self.disconnect_backend(
                                stdout,
                                DisconnectReason::from_sink(backend.overflowed()),
                            );
                        }
                        if message.get("method").and_then(Value::as_str)
                            == Some("textDocument/didOpen")
                        {
                            trace("did_open_forwarded");
                        }
                    }
                    Action::Drop => {}
                    Action::Reply(reply) => {
                        self.write_client(stdout, &serde_json::to_vec(&reply)?)?;
                    }
                }
                if self.gate.exited() {
                    backend.close();
                    self.closed = true;
                }
            }
            Event::Server(body) => {
                if self.gate.exited() || self.closed {
                    return Ok(Flow::Continue);
                }
                let message = match parse_message(&body) {
                    Ok(message) => message,
                    Err((_, _, detail)) => {
                        return self
                            .disconnect_backend(stdout, DisconnectReason::InvalidJson(detail));
                    }
                };
                if message.pointer("/result/capabilities").is_some() {
                    trace("initialize_response");
                }
                if message.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
                {
                    trace("publish_diagnostics");
                }
                let (reply, restart) = match self.recovery.server(&message) {
                    ServerAction::None => (None, None),
                    ServerAction::Rewrite(reply) => (Some(reply), None),
                    ServerAction::Restart(restart) => (None, Some(restart)),
                };
                if let Some(restart) = restart
                    && backend.is_open()
                    && !self.gate.exited()
                    && !self.closed
                    && !backend.send(serde_json::to_vec(&restart)?)
                {
                    return self.disconnect_backend(
                        stdout,
                        DisconnectReason::from_sink(backend.overflowed()),
                    );
                }
                let body = if let Some(reply) = &reply {
                    serde_json::to_vec(reply)?
                } else {
                    body
                };
                match self.gate.server(&message) {
                    Action::Forward => {
                        self.write_client(stdout, &body)?;
                        if self.gate.ready()
                            && let Some(warning) = self.warning.take()
                        {
                            let notification = json!({"jsonrpc":"2.0",
                                "method":"window/showMessage",
                                "params":{"type":2,"message":warning}});
                            self.write_client(stdout, &serde_json::to_vec(&notification)?)?;
                        }
                    }
                    Action::Drop => {}
                    Action::Reply(reply) => {
                        if backend.is_open()
                            && !backend.send(serde_json::to_vec(&reply)?)
                            && !self.gate.exited()
                            && !self.closed
                        {
                            return self.disconnect_backend(
                                stdout,
                                DisconnectReason::from_sink(backend.overflowed()),
                            );
                        }
                    }
                }
            }
            Event::ClientClosed => {
                backend.close();
                self.closed = true;
            }
            Event::ServerClosed => {
                if !self.gate.exited() && !self.closed {
                    return self.disconnect_backend(stdout, DisconnectReason::Eof);
                }
                return Ok(Flow::Stop);
            }
            Event::WriteFailed => {
                if !self.gate.exited() && !self.closed {
                    return self.disconnect_backend(
                        stdout,
                        DisconnectReason::from_sink(backend.overflowed()),
                    );
                }
            }
            Event::Failed(error, false) => {
                if !self.gate.exited() && !self.closed {
                    return self
                        .disconnect_backend(stdout, DisconnectReason::from_read_error(&error));
                }
                return Ok(Flow::Stop);
            }
            Event::Failed(error, true) => return Err(error),
        }
        Ok(Flow::Continue)
    }
}

#[cfg(target_os = "linux")]
unsafe fn siginfo_pid(info: &libc::siginfo_t) -> libc::pid_t {
    unsafe { info.si_pid() }
}

#[cfg(not(target_os = "linux"))]
unsafe fn siginfo_pid(info: &libc::siginfo_t) -> libc::pid_t {
    info.si_pid
}

struct Backend {
    child: Child,
    reaped: bool,
}

impl Backend {
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        if self.reaped {
            return Ok(None);
        }
        let id = self.child.id();
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    id as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if rc != 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if unsafe { siginfo_pid(&info) } == 0 {
                return Ok(None);
            }
            break;
        }
        // Keep the leader unreaped via WNOWAIT until its process group receives
        // SIGKILL so any surviving FileWorker processes cannot outlive the group.
        unsafe { libc::kill(-(id as libc::pid_t), libc::SIGKILL) };
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(Some(status.code().unwrap_or(255)))
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        if !self.reaped {
            // The unreaped leader's PID cannot be reused. Kill its process group
            // before reaping it so a forced stop also reaches Watchdog workers.
            unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

fn pump(mut reader: impl BufRead, events: SyncSender<Event>, client: bool) {
    loop {
        let event = match framing::read(&mut reader) {
            Ok(Some(body)) => {
                if client {
                    Event::Client(body)
                } else {
                    Event::Server(body)
                }
            }
            Ok(None) => {
                if client {
                    Event::ClientClosed
                } else {
                    Event::ServerClosed
                }
            }
            Err(error) => Event::Failed(error, client),
        };
        let finished = matches!(
            event,
            Event::ClientClosed | Event::ServerClosed | Event::Failed(..)
        );
        if events.send(event).is_err() || finished {
            return;
        }
    }
}

fn writer(mut input: impl io::Write, queue: Arc<WriteQueue>, events: SyncSender<Event>) {
    while let Some(body) = queue.pop() {
        if framing::write(&mut input, &body).is_err() {
            queue.fail();
            let _ = events.send(Event::WriteFailed);
            return;
        }
    }
}

fn forward(
    backend: &mut impl BackendSink,
    restart: Option<Value>,
    body: Vec<u8>,
) -> io::Result<bool> {
    if let Some(restart) = restart
        && !backend.send(serde_json::to_vec(&restart)?)
    {
        return Ok(false);
    }
    Ok(backend.send(body))
}

fn shutdown_timed_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "native Lean backend did not stop before the shutdown timeout",
    )
}

pub fn run(path: &Path, shutdown_timeout: Duration) -> io::Result<i32> {
    let mut trace = Trace::new();
    trace.event("host_main");
    let mut command = Command::new(path);
    command
        .process_group(0)
        .arg("--server")
        .env("LEAN_WORKER_PATH", path)
        .env("LEANSAIL_INDEX_HELPER", std::env::current_exe()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id() as libc::pid_t;
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    let child = command.spawn().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "failed to spawn native Lean backend '{}': {error} (verify --backend or LEANSAIL_BACKEND)",
                path.display()
            ),
        )
    })?;
    let mut backend = Backend {
        child,
        reaped: false,
    };
    trace.event("backend_spawned");
    let backend_stdin = backend.child.stdin.take().unwrap();
    let output = backend.child.stdout.take().unwrap();
    let (events, receive) = mpsc::sync_channel(64);
    let write_queue = WriteQueue::new(WRITE_QUEUE_LIMIT);
    let mut sink = ChannelSink::new(Arc::clone(&write_queue));
    let client_events = events.clone();
    let writer_events = events.clone();
    thread::spawn(move || {
        writer(
            io::BufWriter::new(backend_stdin),
            write_queue,
            writer_events,
        )
    });
    thread::spawn(move || pump(io::stdin().lock(), client_events, true));
    thread::spawn(move || pump(BufReader::new(output), events, false));
    let mut session = Session::new(toolchain::project_warning);
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    loop {
        let wait = if let Some(closed) = sink.closed {
            let remaining = shutdown_timeout.saturating_sub(closed.elapsed());
            if remaining.is_zero() {
                return Err(shutdown_timed_out());
            }
            remaining.min(Duration::from_millis(100))
        } else {
            Duration::from_millis(100)
        };
        let event = match receive.recv_timeout(wait) {
            Ok(event) => event,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if session.handle(event, &mut stdout, &mut sink, &mut |name| trace.event(name))?
            == Flow::Stop
        {
            break;
        }
    }
    let start = sink.closed.unwrap_or_else(Instant::now);
    loop {
        if let Some(code) = backend.try_wait()? {
            return Ok(code);
        }
        let remaining = shutdown_timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Err(shutdown_timed_out());
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Sink {
        frames: Vec<Value>,
        closed: bool,
    }

    impl BackendSink for Sink {
        fn is_open(&self) -> bool {
            !self.closed
        }

        fn send(&mut self, frame: Vec<u8>) -> bool {
            self.frames.push(serde_json::from_slice(&frame).unwrap());
            true
        }

        fn close(&mut self) {
            self.closed = true;
        }
    }

    #[derive(Default)]
    struct Output {
        bytes: Vec<u8>,
        sink: Sink,
    }

    impl Output {
        fn send(&mut self, session: &mut Session, message: Value, client: bool) {
            let body = serde_json::to_vec(&message).unwrap();
            let event = if client {
                Event::Client(body)
            } else {
                Event::Server(body)
            };
            assert_eq!(
                session
                    .handle(event, &mut self.bytes, &mut self.sink, &mut |_| {})
                    .unwrap(),
                Flow::Continue,
            );
        }

        fn replies(&self) -> Vec<Value> {
            let mut cursor = io::Cursor::new(&self.bytes);
            let mut messages = Vec::new();
            while let Some(body) = framing::read(&mut cursor).unwrap() {
                messages.push(serde_json::from_slice(&body).unwrap());
            }
            messages
        }
    }

    fn running() -> (Session, Output) {
        let mut session = Session::new(|_| None);
        let mut output = Output::default();
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            true,
        );
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}),
            false,
        );
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","method":"initialized"}),
            true,
        );
        (session, output)
    }

    #[test]
    fn pending_id_collision_does_not_replace_the_original() {
        let (mut session, mut output) = running();
        for feature in ["hover", "definition"] {
            output.send(
                &mut session,
                json!({"jsonrpc":"2.0","id":"shared","method":format!("textDocument/{feature}")}),
                true,
            );
        }
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","id":"shared","method":"$/lean/extension"}),
            false,
        );
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","id":"shared","result":"original"}),
            false,
        );
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","id":"shared","method":"textDocument/definition"}),
            true,
        );
        let replies = output.replies();
        assert_eq!(replies[1]["error"]["code"], -32600);
        assert_eq!(replies[1]["id"], Value::Null);
        assert_eq!(replies[2]["method"], "$/lean/extension");
        assert_eq!(replies[3]["result"], "original");
        assert_eq!(
            output
                .sink
                .frames
                .iter()
                .filter_map(|message| message["method"].as_str())
                .collect::<Vec<_>>(),
            [
                "initialize",
                "initialized",
                "textDocument/hover",
                "textDocument/definition"
            ]
        );
    }

    #[test]
    fn cancellation_during_shutdown_suppresses_only_the_ordinary_reply() {
        let (mut session, mut output) = running();
        for (id, method) in [(2, "textDocument/hover"), (3, "shutdown")] {
            output.send(
                &mut session,
                json!({"jsonrpc":"2.0","id":id,"method":method}),
                true,
            );
        }
        for id in [2, 3] {
            output.send(
                &mut session,
                json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":id}}),
                true,
            );
            output.send(
                &mut session,
                json!({"jsonrpc":"2.0","id":id,"result":null}),
                false,
            );
        }
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","id":4,"method":"textDocument/hover"}),
            true,
        );
        let replies = output.replies();
        assert_eq!(replies[1]["error"]["code"], -32800);
        assert_eq!(replies[2], json!({"jsonrpc":"2.0","id":3,"result":null}));
        assert_eq!(replies[3]["error"]["code"], -32600);
        assert_eq!(output.sink.frames.len(), 4);
    }

    #[test]
    fn invalid_envelopes_do_not_enter_the_lifecycle_or_pending_table() {
        let mut session = Session::new(|_| None);
        let mut output = Output::default();
        for bad in [
            json!(null),
            json!([{"jsonrpc":"2.0","id":1,"method":"initialize"}]),
            json!({"id":1,"method":"initialize"}),
            json!({"jsonrpc":"2.0","id":null,"method":"initialize"}),
            json!({"jsonrpc":"2.0","id":1.2,"method":"initialize"}),
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","result":null}),
            json!({"jsonrpc":"2.0","id":1,"method":null}),
            json!({"jsonrpc":"2.0","id":1}),
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":"text"}),
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":7}),
            json!({"jsonrpc":"2.0","id":1,"error":{"message":"no code"}}),
            json!({"jsonrpc":"2.0","id":1,"error":{"code":"1","message":"text code"}}),
            json!({"jsonrpc":"2.0","id":1,"error":{"code":1.5,"message":"fraction"}}),
            json!({"jsonrpc":"2.0","id":1,"error":{"code":1}}),
        ] {
            output.send(&mut session, bad, true);
        }
        assert!(session.pending_ids().is_empty());
        assert!(output.sink.frames.is_empty());
        let replies = output.replies();
        assert_eq!(replies.len(), 14);
        assert!(replies.iter().all(|reply| reply["error"]["code"] == -32600));
        assert_eq!(
            replies[..8]
                .iter()
                .map(|reply| &reply["id"])
                .collect::<Vec<_>>(),
            [
                &Value::Null,
                &Value::Null,
                &json!(1),
                &Value::Null,
                &Value::Null,
                &json!(1),
                &json!(1),
                &json!(1),
            ]
        );
        assert!(replies[8..].iter().all(|reply| reply["id"] == 1));
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":null}),
            true,
        );
        assert_eq!(session.pending_ids(), [json!(1)]);
        // A malformed envelope whose ID collides with an in-flight request falls back to null.
        output.send(&mut session, json!({"jsonrpc":"2.0","id":1}), true);
        assert_eq!(output.replies()[14]["id"], Value::Null);
    }

    #[test]
    fn project_warning_follows_the_successful_initialize_response_once() {
        let mut session = Session::new(|message| {
            message["params"]["rootUri"]
                .as_str()
                .map(|uri| format!("check {uri}"))
        });
        let mut output = Output::default();
        for reply in [
            json!({"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"retry"}}),
            json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}),
        ] {
            output.send(
                &mut session,
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":"file:///a"}}),
                true,
            );
            output.send(&mut session, reply, false);
        }
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","method":"$/lean/extension"}),
            false,
        );
        let replies = output.replies();
        assert_eq!(replies.len(), 4);
        assert!(replies[0].get("error").is_some());
        assert!(replies[1].get("result").is_some());
        assert_eq!(
            replies[2],
            json!({"jsonrpc":"2.0","method":"window/showMessage",
                "params":{"type":2,"message":"check file:///a"}})
        );
        assert_eq!(replies[3]["method"], "$/lean/extension");
    }

    struct BrokenPipeWriter;

    impl io::Write for BrokenPipeWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "client pipe closed",
            ))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "client pipe closed",
            ))
        }
    }

    #[test]
    fn late_server_frames_and_broken_pipe_after_exit_or_close_do_not_fail() {
        let (mut session, mut output) = running();
        let mut broken = BrokenPipeWriter;
        let notif = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {"uri": "file:///a.lean", "diagnostics": []}
        }))
        .unwrap();

        // BrokenPipe arriving right before Client(exit) transitions stdout to suppressed
        // without failing the session.
        assert_eq!(
            session
                .handle(
                    Event::Server(notif.clone()),
                    &mut broken,
                    &mut output.sink,
                    &mut |_| {}
                )
                .unwrap(),
            Flow::Continue
        );
        let exit_body = serde_json::to_vec(&json!({"jsonrpc": "2.0", "method": "exit"})).unwrap();
        assert_eq!(
            session
                .handle(
                    Event::Client(exit_body),
                    &mut broken,
                    &mut output.sink,
                    &mut |_| {}
                )
                .unwrap(),
            Flow::Continue
        );
        // Late server frames after exit are drained without writing to stdout.
        assert_eq!(
            session
                .handle(
                    Event::Server(notif),
                    &mut broken,
                    &mut output.sink,
                    &mut |_| {}
                )
                .unwrap(),
            Flow::Continue
        );
        assert_eq!(
            session
                .handle(
                    Event::ServerClosed,
                    &mut broken,
                    &mut output.sink,
                    &mut |_| {}
                )
                .unwrap(),
            Flow::Stop
        );
    }

    #[test]
    fn bounded_write_queue_disconnects_cleanly_on_overflow() {
        let (mut session, mut output) = running();
        output.bytes.clear();
        let queue = WriteQueue::new(128);
        let mut sink = ChannelSink::new(Arc::clone(&queue));

        let hover = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "textDocument/hover",
            "params": {"textDocument": {"uri": "file:///a.lean"}}
        }))
        .unwrap();
        assert_eq!(
            session
                .handle(
                    Event::Client(hover),
                    &mut output.bytes,
                    &mut sink,
                    &mut |_| {}
                )
                .unwrap(),
            Flow::Continue
        );

        let oversized = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "$/noop",
            "params": {"pad": "x".repeat(256)}
        }))
        .unwrap();
        let err = session
            .handle(
                Event::Client(oversized),
                &mut output.bytes,
                &mut sink,
                &mut |_| {},
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("write queue"),
            "unexpected error: {err}"
        );
        assert!(sink.overflowed());
        assert_eq!(queue.state.lock().unwrap().bytes, 0);

        let replies = output.replies();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["id"], 42);
        assert_eq!(replies[0]["error"]["code"], -32603);
        assert_eq!(replies[1]["method"], "window/showMessage");
    }

    #[test]
    fn trace_ignores_empty_prefix_preserves_non_utf8_and_disables_on_write_error() {
        use std::os::unix::ffi::OsStringExt;

        let mut disabled = Trace::from_path(Some(std::ffi::OsString::new()));
        assert!(disabled.0.is_none());
        disabled.event("ignored");

        let mut unwritable = Trace::from_path(Some("/nonexistent-leansail-dir/trace".into()));
        assert!(unwritable.0.is_none());
        unwritable.event("ignored");

        if Path::new("/dev/full").exists() {
            let mut full = Trace(
                std::fs::OpenOptions::new()
                    .write(true)
                    .open("/dev/full")
                    .ok(),
            );
            assert!(full.0.is_some());
            full.event("write_fails_once");
            assert!(full.0.is_none());
            full.event("subsequent_events_are_noops");
        }

        let dir = std::env::temp_dir().join(format!("leansail-trace-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut raw = dir.as_os_str().to_os_string();
        raw.push("/");
        let mut prefix_bytes = b"trace-".to_vec();
        // macOS file systems reject names that are not UTF-8.
        if cfg!(target_os = "linux") {
            prefix_bytes.push(0xff);
        }
        raw.push(std::ffi::OsString::from_vec(prefix_bytes));
        let mut trace = Trace::from_path(Some(raw));
        assert!(trace.0.is_some());
        trace.event("non_utf8_ok");
        drop(trace);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn property_parse_message_uniquely_classifies_accepted_envelopes() {
        let mut seed = 0x4A53_4F4E_5250_4332u64;
        let mut next = || {
            seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };

        let jsonrpc_choices = [None, Some(json!("2.0")), Some(json!("1.0")), Some(json!(2))];
        let id_choices = [
            None,
            Some(Value::Null),
            Some(json!(0)),
            Some(json!(-42)),
            Some(json!(u64::MAX)),
            Some(json!(1.5)),
            Some(json!("req-1")),
            Some(json!(true)),
            Some(json!([1])),
            Some(json!({"id": 1})),
        ];
        let method_choices = [
            None,
            Some(Value::Null),
            Some(json!("textDocument/hover")),
            Some(json!("")),
            Some(json!(123)),
            Some(json!(["hover"])),
        ];
        let result_choices = [
            None,
            Some(Value::Null),
            Some(json!({"ok": true})),
            Some(json!(7)),
        ];
        let error_choices = [
            None,
            Some(Value::Null),
            Some(json!("boom")),
            Some(json!([])),
            Some(json!({"code": -32601, "message": "not found"})),
            Some(json!({"code": "-32601", "message": "not found"})),
            Some(json!({"code": -32601})),
        ];
        let params_choices = [
            None,
            Some(Value::Null),
            Some(json!({"x": 1})),
            Some(json!([1])),
            Some(json!("x")),
            Some(json!(1)),
            Some(json!(false)),
        ];

        for i in 0..2000 {
            let candidate = if i % 10 == 0 {
                let mut raw = Vec::new();
                for _ in 0..((next() as usize) % 48) {
                    raw.push(next() as u8);
                }
                raw
            } else if i % 10 == 1 {
                serde_json::to_vec(&match (next() as usize) % 4 {
                    0 => Value::Null,
                    1 => json!(true),
                    2 => json!(123),
                    _ => json!([{"jsonrpc": "2.0", "id": 1, "method": "initialize"}]),
                })
                .unwrap()
            } else {
                let mut obj = serde_json::Map::new();
                if let Some(v) = &jsonrpc_choices[(next() as usize) % jsonrpc_choices.len()] {
                    obj.insert("jsonrpc".to_owned(), v.clone());
                }
                if let Some(v) = &id_choices[(next() as usize) % id_choices.len()] {
                    obj.insert("id".to_owned(), v.clone());
                }
                if let Some(v) = &method_choices[(next() as usize) % method_choices.len()] {
                    obj.insert("method".to_owned(), v.clone());
                }
                if let Some(v) = &result_choices[(next() as usize) % result_choices.len()] {
                    obj.insert("result".to_owned(), v.clone());
                }
                if let Some(v) = &error_choices[(next() as usize) % error_choices.len()] {
                    obj.insert("error".to_owned(), v.clone());
                }
                if let Some(v) = &params_choices[(next() as usize) % params_choices.len()] {
                    obj.insert("params".to_owned(), v.clone());
                }
                serde_json::to_vec(&Value::Object(obj)).unwrap()
            };

            match parse_message(&candidate) {
                Ok(msg) => {
                    assert!(msg.is_object());
                    assert_eq!(msg["jsonrpc"], "2.0");
                    let structured = msg
                        .get("params")
                        .is_none_or(|v| v.is_null() || v.is_object() || v.is_array());
                    let is_request = structured
                        && msg.get("method").is_some_and(Value::is_string)
                        && msg.get("id").is_some_and(request_id)
                        && msg.get("result").is_none()
                        && msg.get("error").is_none();
                    let is_notification = structured
                        && msg.get("method").is_some_and(Value::is_string)
                        && msg.get("id").is_none()
                        && msg.get("result").is_none()
                        && msg.get("error").is_none();
                    let is_response = msg.get("method").is_none()
                        && msg
                            .get("id")
                            .is_some_and(|id| id.is_null() || request_id(id))
                        && (msg.get("result").is_some() ^ msg.get("error").is_some())
                        && msg.get("error").is_none_or(|error| {
                            error["code"].is_i64() && error["message"].is_string()
                        });
                    assert_eq!(
                        usize::from(is_request)
                            + usize::from(is_notification)
                            + usize::from(is_response),
                        1,
                        "accepted message must belong to exactly one category: {msg}"
                    );
                }
                Err((extracted_id, code, _)) => {
                    assert!(code == -32700 || code == -32600);
                    assert!(extracted_id.is_null() || request_id(&extracted_id));
                }
            }
        }
    }
}
