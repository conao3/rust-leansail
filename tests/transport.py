#!/usr/bin/env python3
"""Exercise host stdio and process cleanup with a controlled backend."""

import json
import os
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

from client import frame_bytes as frame
from client import read_frame as receive
from client import write_frame


def send(stream, **message):
    write_frame(stream, message)


def backend():
    case = os.environ["LEANSAIL_TEST_TRANSPORT"]
    source, sink = sys.stdin.buffer, sys.stdout.buffer
    assert receive(source)["method"] == "initialize"
    if case == "bad-backend-response":
        # A recognizable ID alone is not a JSON-RPC response.
        send(sink, id=1)
        source.read()
        return
    if case == "bad-backend-syntax":
        sink.write(frame(b"{not-json"))
        sink.flush()
        source.read()
        return
    if case == "oversized-backend-response":
        sink.write(b"Content-Length: 67108865\r\n\r\n")
        sink.flush()
        source.read()
        return
    if case.startswith("timeout"):
        # Inherit stderr: the client's communicate() cannot finish until the
        # host and both backend processes have released the pipe.
        worker = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(5)"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
        )
    send(sink, id=1, result={"capabilities": {}})
    if case == "ok":
        assert receive(source)["method"] == "initialized"
        assert receive(source)["method"] == "shutdown"
        send(sink, id="shutdown", result=None)
        assert receive(source)["method"] == "exit"
        assert source.read() == b""
    elif case == "late-notifications-exit":
        assert receive(source)["method"] == "initialized"
        assert receive(source)["method"] == "shutdown"
        send(sink, id="shutdown", result=None)
        assert receive(source)["method"] == "exit"
        assert source.read() == b""
        payload = frame(
            json.dumps(
                {
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": "file:///late.lean",
                        "diagnostics": [],
                        "pad": "x" * 256,
                    },
                }
            ).encode()
        )
        for _ in range(2000):
            sink.write(payload)
        sink.flush()
    elif case == "late-notifications-eof":
        assert receive(source)["method"] == "initialized"
        assert source.read() == b""
        payload = frame(
            json.dumps(
                {
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": "file:///late.lean",
                        "diagnostics": [],
                        "pad": "x" * 256,
                    },
                }
            ).encode()
        )
        for _ in range(2000):
            sink.write(payload)
        sink.flush()
    elif case == "orphan-on-exit":
        pid_file = Path(os.environ["LEANSAIL_TEST_PID_FILE"])
        worker = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(30)"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
        )
        pid_file.write_text(str(worker.pid))
        assert receive(source)["method"] == "initialized"
        assert receive(source)["method"] == "shutdown"
        send(sink, id="shutdown", result=None)
        assert receive(source)["method"] == "exit"
        os.close(sink.fileno())
        return
    elif case == "queue-overflow":
        assert receive(source)["method"] == "initialized"
        # Outlive the client's writes; the host kills this process on overflow.
        time.sleep(60)
    else:
        source.read()
        if case == "timeout-stdout-closed":
            os.close(sink.fileno())
        worker.wait()


@contextmanager
def launch(case, extra_env=None, shutdown_timeout_ms="300"):
    env = dict(os.environ, LEANSAIL_TEST_TRANSPORT=case)
    if extra_env:
        env.update(extra_env)
    with subprocess.Popen(
        [
            "target/debug/leansail",
            "server",
            "run-server",
            "--backend",
            str(Path(__file__).resolve()),
            "--shutdown-timeout-ms",
            shutdown_timeout_ms,
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
    ) as process:
        try:
            yield process
        finally:
            if process.poll() is None:
                process.kill()


def malformed_json_recovery():
    with launch("ok") as process:
        packet = frame(b"{") + frame(b"[]")
        for byte in packet:
            process.stdin.write(bytes([byte]))
            process.stdin.flush()
        for code in [-32700, -32600]:
            reply = receive(process.stdout)
            assert reply["id"] is None and reply["error"]["code"] == code, reply
        process.stdin.write(frame(b'{"id":99,"method":"initialize"}'))
        process.stdin.flush()
        bad_with_id = receive(process.stdout)
        assert bad_with_id["id"] == 99 and bad_with_id["error"]["code"] == -32600, (
            bad_with_id
        )
        # Unsolicited client responses before Running must be dropped before the backend.
        send(process.stdin, id=500, result=None)
        send(process.stdin, id=1, method="initialize")
        assert receive(process.stdout)["id"] == 1
        send(process.stdin, id=501, result=None)
        send(process.stdin, method="initialized")
        send(process.stdin, id=502, result=None)
        send(process.stdin, id="shutdown", method="shutdown")
        assert receive(process.stdout)["id"] == "shutdown"
        send(process.stdin, method="exit")
        _, stderr = process.communicate(timeout=3)
        assert process.returncode == 0, stderr


def truncated_frame():
    with launch("ok") as process:
        stdout, stderr = process.communicate(b"Content-Length: 10\r\n\r\n{}", timeout=3)
        assert process.returncode == 255 and not stdout, (stdout, stderr)
        assert b"truncated LSP body" in stderr, stderr


def malformed_backend_response():
    for case, expected in [
        ("bad-backend-response", "Invalid LSP message"),
        ("bad-backend-syntax", "Invalid JSON syntax"),
        ("oversized-backend-response", "64 MiB"),
    ]:
        with launch(case) as process:
            send(process.stdin, id=1, method="initialize")
            reply = receive(process.stdout)
            assert reply["id"] == 1 and reply["error"]["code"] == -32603, reply
            assert expected in reply["error"]["message"], reply
            notice = receive(process.stdout)
            assert notice["method"] == "window/showMessage", notice
            assert expected in notice["params"]["message"], notice
            _, stderr = process.communicate(timeout=3)
            assert process.returncode == 255, stderr
            assert expected.encode() in stderr, stderr


def cli_help_spawn_hint_and_trace_resilience():
    top_help = subprocess.run(
        ["target/debug/leansail", "--help"],
        capture_output=True,
        text=True,
        check=True,
    )
    assert "Manage and run the LSP server host" in top_help.stdout, top_help.stdout
    run_help = subprocess.run(
        ["target/debug/leansail", "server", "run-server", "--help"],
        capture_output=True,
        text=True,
        check=True,
    )
    assert "Path to the native Lean backend executable" in run_help.stdout, (
        run_help.stdout
    )

    missing_backend = "/nonexistent/leansail-backend-probe"
    failed = subprocess.run(
        ["target/debug/leansail", "server", "run-server", "--backend", missing_backend],
        capture_output=True,
        text=True,
        check=False,
    )
    assert failed.returncode == 255, failed
    assert missing_backend in failed.stderr, failed.stderr
    assert "LEANSAIL_BACKEND" in failed.stderr, failed.stderr

    for trace in ["", "/nonexistent-leansail-trace-dir/prefix"]:
        with launch("ok", extra_env={"LEANSAIL_TRACE": trace}) as process:
            send(process.stdin, id=1, method="initialize")
            assert receive(process.stdout)["id"] == 1
            send(process.stdin, method="initialized")
            send(process.stdin, id="shutdown", method="shutdown")
            assert receive(process.stdout)["id"] == "shutdown"
            send(process.stdin, method="exit")
            _, stderr = process.communicate(timeout=3)
            assert process.returncode == 0, stderr
            assert (b"disabling trace" in stderr) == bool(trace), stderr
    assert list(Path(".").glob(".*.jsonl")) == []


def backend_trace_resilience():
    """The native backend applies the same trace rules as the host."""
    backend_path = Path("native/.lake/build/bin/leansail-backend").resolve()
    messages = [
        {"id": 1, "method": "initialize", "params": {"capabilities": {}}},
        {"method": "initialized", "params": {}},
        {"id": 2, "method": "shutdown"},
        {"method": "exit"},
    ]
    session = b"".join(
        frame(json.dumps({"jsonrpc": "2.0", **message}).encode())
        for message in messages
    )
    for trace in ["", "/nonexistent-leansail-trace-dir/prefix"]:
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run(
                [str(backend_path), "--server"],
                input=session,
                capture_output=True,
                check=False,
                cwd=tmp,
                env=dict(os.environ, LEANSAIL_TRACE=trace),
                timeout=10,
            )
            assert result.returncode == 0, result.stderr
            # One warning, although the backend records several events.
            assert result.stderr.count(b"disabling trace") == bool(trace), result.stderr
            assert list(Path(tmp).iterdir()) == []


def serve_doctor_and_backend_discovery():
    host = Path("target/debug/leansail").resolve()
    env = {k: v for k, v in os.environ.items() if k != "LEANSAIL_BACKEND"}

    def run(executable, *args, **options):
        return subprocess.run(
            [str(executable), *args],
            capture_output=True,
            text=True,
            check=False,
            **options,
        )

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        for name in ["empty", "bin", "project"]:
            (root / name).mkdir()
        toolchain = root / "project/lean-toolchain"
        toolchain.write_text("leanprover/lean4:v4.35.0\n")
        script = f"#!{sys.executable}\nprint('Leansail backend (Lean 4.35.0)')\n"
        for path in [root / "empty/leansail-backend", root / "bin/leansail-backend"]:
            path.write_text(script)
            path.chmod(0o755)
        sibling_host = root / "bin/leansail"
        sibling_host.write_bytes(host.read_bytes())
        sibling_host.chmod(0o755)
        lone_host = root / "project/leansail"
        lone_host.write_bytes(host.read_bytes())
        lone_host.chmod(0o755)
        options = {
            "cwd": root / "project",
            "env": env | {"PATH": "", "LEANSAIL_INDEX_CACHE_DIR": str(root / "cache")},
        }

        missing = run(lone_host, "serve", **options)
        assert missing.returncode == 255, missing
        assert "backend not found" in missing.stderr, missing
        failed = run(lone_host, "doctor", **options)
        assert failed.returncode == 1 and "[error] backend" in failed.stdout, failed

        beside = run(sibling_host, "doctor", **options)
        assert beside.returncode == 0, beside
        assert "(next to leansail)" in beside.stdout, beside
        assert "created on first use" in beside.stdout, beside
        assert not (root / "cache").exists()

        options["env"] |= {"PATH": str(root / "empty")}
        on_path = run(lone_host, "doctor", **options)
        assert on_path.returncode == 0 and "(PATH)" in on_path.stdout, on_path

        toolchain.write_text("leanprover/lean4:v4.34.0\n")
        other_version = run(lone_host, "doctor", **options)
        assert other_version.returncode == 1, other_version
        assert "[error] project toolchain" in other_version.stdout, other_version

        # The short command serves LSP and warns once about the other toolchain.
        with subprocess.Popen(
            [str(host), "serve", "--backend", str(Path(__file__).resolve())],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=dict(os.environ, LEANSAIL_TEST_TRANSPORT="ok"),
        ) as process:
            root_uri = (root / "project").as_uri()
            send(process.stdin, id=1, method="initialize", params={"rootUri": root_uri})
            assert receive(process.stdout)["id"] == 1
            warning = receive(process.stdout)
            assert warning["method"] == "window/showMessage", warning
            assert warning["params"]["type"] == 2, warning
            assert "v4.34.0" in warning["params"]["message"], warning
            send(process.stdin, method="initialized")
            send(process.stdin, id="shutdown", method="shutdown")
            assert receive(process.stdout)["id"] == "shutdown"
            send(process.stdin, method="exit")
            stdout, stderr = process.communicate(timeout=3)
            assert process.returncode == 0 and stdout == b"", stderr


def forced_shutdown(case):
    with launch(case) as process:
        send(process.stdin, id=1, method="initialize")
        assert receive(process.stdout)["id"] == 1
        if case == "timeout-stdout-closed":
            send(process.stdin, method="exit")
        started = time.monotonic()
        _, stderr = process.communicate(timeout=3)
        assert process.returncode == 255 and b"shutdown timeout" in stderr, stderr
        assert time.monotonic() - started < 3


def late_notifications_do_not_break_shutdown():
    with launch("late-notifications-exit", shutdown_timeout_ms="2000") as process:
        send(process.stdin, id=1, method="initialize")
        assert receive(process.stdout)["id"] == 1
        send(process.stdin, method="initialized")
        send(process.stdin, id="shutdown", method="shutdown")
        assert receive(process.stdout)["id"] == "shutdown"
        send(process.stdin, method="exit")
        process.stdin.close()
        process.stdout.close()
        stderr = process.stderr.read()
        assert process.wait(timeout=3) == 0, stderr

    with launch("late-notifications-eof", shutdown_timeout_ms="2000") as process:
        send(process.stdin, id=1, method="initialize")
        assert receive(process.stdout)["id"] == 1
        send(process.stdin, method="initialized")
        process.stdin.close()
        process.stdout.close()
        stderr = process.stderr.read()
        assert process.wait(timeout=3) == 0, stderr


def running(pid):
    """A killed process that its parent has not reaped yet is not running."""
    try:
        os.kill(pid, 0)
        if sys.platform != "linux":
            return True
        status = Path(f"/proc/{pid}/stat").read_text()
    except (ProcessLookupError, FileNotFoundError):
        return False
    return status.rpartition(")")[2].split()[0] != "Z"


def process_group_cleaned_on_leader_exit():
    with tempfile.TemporaryDirectory() as tmp:
        pid_file = Path(tmp) / "worker.pid"
        with launch(
            "orphan-on-exit",
            extra_env={"LEANSAIL_TEST_PID_FILE": str(pid_file)},
            shutdown_timeout_ms="2000",
        ) as process:
            send(process.stdin, id=1, method="initialize")
            assert receive(process.stdout)["id"] == 1
            send(process.stdin, method="initialized")
            send(process.stdin, id="shutdown", method="shutdown")
            assert receive(process.stdout)["id"] == "shutdown"
            send(process.stdin, method="exit")
            started = time.monotonic()
            _, stderr = process.communicate(timeout=3)
            assert process.returncode == 0, stderr
            assert time.monotonic() - started < 1.5
        worker_pid = int(pid_file.read_text().strip())
        deadline = time.monotonic() + 1.0
        alive = True
        while time.monotonic() < deadline:
            if not running(worker_pid):
                alive = False
                break
            time.sleep(0.02)
        assert not alive, f"orphan worker {worker_pid} survived process group cleanup"


def write_queue_backpressure_disconnects():
    with launch("queue-overflow", shutdown_timeout_ms="1000") as process:
        send(process.stdin, id=1, method="initialize")
        assert receive(process.stdout)["id"] == 1
        send(process.stdin, method="initialized")
        send(
            process.stdin,
            id=77,
            method="textDocument/hover",
            params={"textDocument": {"uri": "file:///a.lean"}},
        )
        chunk = frame(
            b'{"jsonrpc":"2.0","method":"$/noop","params":{"pad":"'
            + (b"x" * (33 * 1024 * 1024))
            + b'"}}'
        )
        try:
            for _ in range(12):
                process.stdin.write(chunk)
                process.stdin.flush()
        except BrokenPipeError:
            pass
        reply = receive(process.stdout)
        assert reply["id"] == 77 and reply["error"]["code"] == -32603, reply
        notice = receive(process.stdout)
        assert notice["method"] == "window/showMessage", notice
        try:
            process.stdin.close()
        except BrokenPipeError:
            pass
        stderr = process.stderr.read()
        assert process.wait(timeout=5) == 255, stderr
        assert b"write queue" in stderr, stderr


def main():
    if sys.argv[1:] == ["--server"]:
        backend()
        return
    malformed_json_recovery()
    truncated_frame()
    malformed_backend_response()
    forced_shutdown("timeout-eof")
    forced_shutdown("timeout-stdout-closed")
    late_notifications_do_not_break_shutdown()
    process_group_cleaned_on_leader_exit()
    write_queue_backpressure_disconnects()
    cli_help_spawn_hint_and_trace_resilience()
    backend_trace_resilience()
    serve_doctor_and_backend_discovery()
    print("LSP framing, malformed messages, and forced shutdown passed")


if __name__ == "__main__":
    main()
