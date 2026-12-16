use std::io::{self, BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::framing;
use crate::gate::{Action, Gate};
use crate::recovery::{Recovery, ServerAction};

struct Trace(Option<std::fs::File>);

impl Trace {
    fn new() -> io::Result<Self> {
        Ok(Self(
            std::env::var_os("LEANSAIL_TRACE")
                .map(|path| {
                    std::fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(format!(
                            "{}.{pid}.jsonl",
                            Path::new(&path).display(),
                            pid = std::process::id()
                        ))
                })
                .transpose()?,
        ))
    }

    fn event(&mut self, event: &str) -> io::Result<()> {
        use std::io::Write;

        if let Some(file) = self.0.as_mut() {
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
        }
        Ok(())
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

pub(crate) trait BackendSink {
    fn is_open(&self) -> bool;
    fn send(&mut self, frame: Vec<u8>) -> bool;
    fn close(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    Continue,
    Stop,
}

struct ChannelSink {
    input: Option<Sender<Vec<u8>>>,
    closed: Option<Instant>,
}

impl ChannelSink {
    fn new(input: Sender<Vec<u8>>) -> Self {
        Self {
            input: Some(input),
            closed: None,
        }
    }
}

impl BackendSink for ChannelSink {
    fn is_open(&self) -> bool {
        self.input.is_some()
    }

    fn send(&mut self, frame: Vec<u8>) -> bool {
        self.input
            .as_ref()
            .is_some_and(|input| input.send(frame).is_ok())
    }

    fn close(&mut self) {
        if self.input.take().is_some() {
            self.closed = Some(Instant::now());
        }
    }
}

fn request_id(value: &Value) -> bool {
    value.is_string() || value.is_i64() || value.is_u64()
}

fn parse_message(body: &[u8]) -> Result<Value, (i32, &'static str)> {
    let message: Value =
        serde_json::from_slice(body).map_err(|_| (-32700, "Invalid JSON syntax"))?;
    // LSP uses individual JSON-RPC messages, not batches. Validate the envelope
    // before looking up IDs, but leave method parameters and results to Lean.
    let has_result = message.get("result").is_some();
    let has_error = message.get("error").is_some();
    let id = message.get("id");
    let valid = message["jsonrpc"] == "2.0"
        && match message.get("method") {
            Some(method) => {
                method.is_string() && !has_result && !has_error && id.is_none_or(request_id)
            }
            None => {
                id.is_some_and(|id| id.is_null() || request_id(id))
                    && (has_result ^ has_error)
                    && (!has_error || message["error"].is_object())
            }
        };
    if !valid {
        return Err((-32600, "Invalid LSP message"));
    }
    Ok(message)
}

fn invalid_request(stdout: &mut impl io::Write, code: i32, message: &str) -> io::Result<Flow> {
    let reply = json!({"jsonrpc":"2.0","id":null,"error":{"code":code,"message":message}});
    framing::write(stdout, &serde_json::to_vec(&reply)?)?;
    Ok(Flow::Continue)
}

#[derive(Clone)]
pub(crate) struct Session {
    gate: Gate,
    recovery: Recovery,
    closed: bool,
}

impl Session {
    pub(crate) fn new() -> Self {
        Self {
            gate: Gate::new(),
            recovery: Recovery::default(),
            closed: false,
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

    pub(crate) fn handle(
        &mut self,
        event: Event,
        stdout: &mut impl io::Write,
        backend: &mut impl BackendSink,
        trace: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<Flow> {
        match event {
            Event::Client(_) | Event::ClientClosed | Event::Failed(_, true) if self.closed => {}
            Event::Client(body) => {
                let message = match parse_message(&body) {
                    Ok(message) => message,
                    Err((code, message)) => return invalid_request(stdout, code, message),
                };
                if message.get("method").is_some()
                    && message
                        .get("id")
                        .is_some_and(|id| self.recovery.has_pending(id))
                {
                    return invalid_request(stdout, -32600, "Request ID is already in use");
                }
                // The gate still owns forwarding. A cancellation can suppress a
                // pending ordinary reply even when the gate is already stopping.
                self.recovery.observe_cancellation(&message);
                match self.gate.client(&message) {
                    Action::Forward => {
                        if backend.is_open()
                            && !forward(backend, self.recovery.client(&message), body)?
                            && !self.gate.exited()
                            && !self.closed
                        {
                            return backend_disconnected(stdout, self.recovery.fail_pending());
                        }
                        if message.get("method").and_then(Value::as_str)
                            == Some("textDocument/didOpen")
                        {
                            trace("did_open_forwarded")?;
                        }
                    }
                    Action::Drop => {}
                    Action::Reply(reply) => {
                        framing::write(stdout, &serde_json::to_vec(&reply)?)?;
                    }
                }
                if self.gate.exited() {
                    backend.close();
                    self.closed = true;
                }
            }
            Event::Server(body) => {
                let message = match parse_message(&body) {
                    Ok(message) => message,
                    Err(_) if !self.gate.exited() && !self.closed => {
                        return backend_disconnected(stdout, self.recovery.fail_pending());
                    }
                    Err(_) => return Ok(Flow::Stop),
                };
                if message.pointer("/result/capabilities").is_some() {
                    trace("initialize_response")?;
                }
                if message.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
                {
                    trace("publish_diagnostics")?;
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
                    return backend_disconnected(stdout, self.recovery.fail_pending());
                }
                let body = if let Some(reply) = &reply {
                    serde_json::to_vec(reply)?
                } else {
                    body
                };
                match self.gate.server(&message) {
                    Action::Forward => framing::write(stdout, &body)?,
                    Action::Drop => {}
                    Action::Reply(reply) => {
                        if backend.is_open()
                            && !backend.send(serde_json::to_vec(&reply)?)
                            && !self.gate.exited()
                            && !self.closed
                        {
                            return backend_disconnected(stdout, self.recovery.fail_pending());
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
                    return backend_disconnected(stdout, self.recovery.fail_pending());
                }
                return Ok(Flow::Stop);
            }
            Event::WriteFailed => {
                if !self.gate.exited() && !self.closed {
                    return backend_disconnected(stdout, self.recovery.fail_pending());
                }
            }
            Event::Failed(_, false) => {
                if !self.gate.exited() && !self.closed {
                    return backend_disconnected(stdout, self.recovery.fail_pending());
                }
                return Ok(Flow::Stop);
            }
            Event::Failed(error, true) => return Err(error),
        }
        Ok(Flow::Continue)
    }
}

struct Backend {
    child: Child,
    reaped: bool,
}

impl Backend {
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        let Some(status) = self.child.try_wait()? else {
            return Ok(None);
        };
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

fn backend_disconnected(
    stdout: &mut impl io::Write,
    pending: impl Iterator<Item = Value>,
) -> io::Result<Flow> {
    for id in pending {
        let reply = json!({"jsonrpc":"2.0", "id":id,
            "error":{"code":-32603,"message":"Connection to the native Lean backend closed"}});
        framing::write(stdout, &serde_json::to_vec(&reply)?)?;
    }
    let notification = json!({"jsonrpc":"2.0", "method":"window/showMessage",
        "params":{"type":1,"message":"Connection to the native Lean backend closed. Restart the language server."}});
    framing::write(stdout, &serde_json::to_vec(&notification)?)?;
    Err(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "connection to the native Lean backend closed before exit",
    ))
}

fn writer(mut input: impl io::Write, frames: Receiver<Vec<u8>>, events: SyncSender<Event>) {
    for body in frames {
        if framing::write(&mut input, &body).is_err() {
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
    let mut trace = Trace::new()?;
    trace.event("host_main")?;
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
    let mut backend = Backend {
        child: command.spawn()?,
        reaped: false,
    };
    trace.event("backend_spawned")?;
    let backend_stdin = backend.child.stdin.take().unwrap();
    let output = backend.child.stdout.take().unwrap();
    let (events, receive) = mpsc::sync_channel(64);
    let (writer_tx, writer_rx) = mpsc::channel();
    let mut sink = ChannelSink::new(writer_tx);
    let client_events = events.clone();
    let writer_events = events.clone();
    thread::spawn(move || writer(backend_stdin, writer_rx, writer_events));
    thread::spawn(move || pump(BufReader::new(io::stdin()), client_events, true));
    thread::spawn(move || pump(BufReader::new(output), events, false));
    let mut session = Session::new();
    let mut stdout = io::stdout().lock();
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
                    .handle(event, &mut self.bytes, &mut self.sink, &mut |_| Ok(()))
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
        let mut session = Session::new();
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
        let mut session = Session::new();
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
        ] {
            output.send(&mut session, bad, true);
        }
        assert!(session.pending_ids().is_empty());
        assert!(output.sink.frames.is_empty());
        assert_eq!(output.replies().len(), 8);
        assert!(
            output
                .replies()
                .iter()
                .all(|reply| reply["error"]["code"] == -32600)
        );
        output.send(
            &mut session,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            true,
        );
        assert_eq!(session.pending_ids(), [json!(1)]);
    }
}
