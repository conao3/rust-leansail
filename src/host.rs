use std::io::{self, BufRead, BufReader};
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
        self.input.take();
        self.closed = Some(Instant::now());
    }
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
            Event::Client(body) => {
                let message: Value = match serde_json::from_slice(&body) {
                    Ok(message) => message,
                    Err(error) => {
                        let reply = json!({"jsonrpc":"2.0","id":null,
                            "error":{"code":-32700,"message":error.to_string()}});
                        framing::write(stdout, &serde_json::to_vec(&reply)?)?;
                        return Ok(Flow::Continue);
                    }
                };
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
                let message: Value = match serde_json::from_slice(&body) {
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
                match self.gate.server(reply.as_ref().unwrap_or(&message)) {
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

struct Backend(Child);

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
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

pub fn run(path: &Path) -> io::Result<i32> {
    let mut trace = Trace::new()?;
    trace.event("host_main")?;
    let mut command = Command::new(path);
    command
        .arg("--server")
        .env("LEAN_WORKER_PATH", path)
        .env("LEANSAIL_INDEX_HELPER", std::env::current_exe()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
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
    let mut backend = Backend(command.spawn()?);
    trace.event("backend_spawned")?;
    let backend_stdin = backend.0.stdin.take().unwrap();
    let output = backend.0.stdout.take().unwrap();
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
        if sink
            .closed
            .is_some_and(|at: Instant| at.elapsed() > Duration::from_secs(5))
        {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "backend did not stop after client EOF",
            ));
        }
        let event = match receive.recv_timeout(Duration::from_millis(100)) {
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
    let start = Instant::now();
    loop {
        if let Some(status) = backend.0.try_wait()? {
            return Ok(status.code().unwrap_or(255));
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "backend did not exit",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}
