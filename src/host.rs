use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::framing;
use crate::gate::{Action, Gate};
use crate::recovery::Recovery;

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

enum Event {
    Client(Vec<u8>),
    Server(Vec<u8>),
    ClientClosed,
    ServerClosed,
    WriteFailed,
    Failed(io::Error, bool),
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
) -> io::Result<i32> {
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

fn forward(input: &Sender<Vec<u8>>, restart: Option<Value>, body: Vec<u8>) -> io::Result<bool> {
    if let Some(restart) = restart
        && input.send(serde_json::to_vec(&restart)?).is_err()
    {
        return Ok(false);
    }
    Ok(input.send(body).is_ok())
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
    let mut input = Some(writer_tx);
    let client_events = events.clone();
    let writer_events = events.clone();
    thread::spawn(move || writer(backend_stdin, writer_rx, writer_events));
    thread::spawn(move || pump(BufReader::new(io::stdin()), client_events, true));
    thread::spawn(move || pump(BufReader::new(output), events, false));
    let mut gate = Gate::new();
    let mut recovery = Recovery::default();
    let mut stdout = io::stdout().lock();
    let mut closed = None;
    loop {
        if closed.is_some_and(|at: Instant| at.elapsed() > Duration::from_secs(5)) {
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
        match event {
            Event::Client(body) => {
                let message: Value = match serde_json::from_slice(&body) {
                    Ok(message) => message,
                    Err(error) => {
                        let reply = json!({"jsonrpc":"2.0","id":null,
                            "error":{"code":-32700,"message":error.to_string()}});
                        framing::write(&mut stdout, &serde_json::to_vec(&reply)?)?;
                        continue;
                    }
                };
                match gate.client(&message) {
                    Action::Forward => {
                        if let Some(input) = input.as_ref()
                            && !forward(input, recovery.client(&message), body)?
                        {
                            return backend_disconnected(&mut stdout, recovery.fail_pending());
                        }
                        if message.get("method").and_then(Value::as_str)
                            == Some("textDocument/didOpen")
                        {
                            trace.event("did_open_forwarded")?;
                        }
                    }
                    Action::Drop => {}
                    Action::Reply(reply) => {
                        framing::write(&mut stdout, &serde_json::to_vec(&reply)?)?
                    }
                }
                if gate.exited() {
                    input.take();
                    closed = Some(Instant::now());
                }
            }
            Event::Server(body) => {
                let message: Value = serde_json::from_slice(&body)?;
                if message.pointer("/result/capabilities").is_some() {
                    trace.event("initialize_response")?;
                }
                if message.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
                {
                    trace.event("publish_diagnostics")?;
                }
                let reply = recovery.server(&message);
                let body = if let Some(reply) = &reply {
                    serde_json::to_vec(reply)?
                } else {
                    body
                };
                match gate.server(reply.as_ref().unwrap_or(&message)) {
                    Action::Forward => framing::write(&mut stdout, &body)?,
                    Action::Drop => {}
                    Action::Reply(reply) => {
                        if let Some(input) = input.as_ref()
                            && input.send(serde_json::to_vec(&reply)?).is_err()
                        {
                            return backend_disconnected(&mut stdout, recovery.fail_pending());
                        }
                    }
                }
            }
            Event::ClientClosed => {
                input.take();
                closed = Some(Instant::now());
            }
            Event::ServerClosed => {
                if !gate.exited() && closed.is_none() {
                    return backend_disconnected(&mut stdout, recovery.fail_pending());
                }
                break;
            }
            Event::WriteFailed => {
                if !gate.exited() && closed.is_none() {
                    return backend_disconnected(&mut stdout, recovery.fail_pending());
                }
            }
            Event::Failed(_, false) => {
                return backend_disconnected(&mut stdout, recovery.fail_pending());
            }
            Event::Failed(error, true) => return Err(error),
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
