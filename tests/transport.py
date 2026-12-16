#!/usr/bin/env python3
"""Exercise host stdio and process cleanup with a controlled backend."""

import json
import os
import subprocess
import sys
import time
from contextlib import contextmanager
from pathlib import Path


def frame(body):
    return f"Content-Length: {len(body)}\r\n\r\n".encode() + body


def send(stream, **message):
    stream.write(frame(json.dumps(dict(jsonrpc="2.0", **message)).encode()))
    stream.flush()


def receive(stream):
    header = stream.readline()
    assert header.startswith(b"Content-Length: "), header
    assert stream.readline() == b"\r\n"
    return json.loads(stream.read(int(header.split(b":")[1])))


def backend():
    case = os.environ["LEANSAIL_TEST_TRANSPORT"]
    source, sink = sys.stdin.buffer, sys.stdout.buffer
    assert receive(source)["method"] == "initialize"
    if case == "bad-backend-response":
        # A recognizable ID alone is not a JSON-RPC response.
        send(sink, id=1)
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
    else:
        source.read()
        if case == "timeout-stdout-closed":
            os.close(sink.fileno())
        worker.wait()


@contextmanager
def launch(case):
    with subprocess.Popen(
        [
            "target/debug/leansail",
            "server",
            "run-server",
            "--backend",
            str(Path(__file__).resolve()),
            "--shutdown-timeout-ms",
            "300",
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=dict(os.environ, LEANSAIL_TEST_TRANSPORT=case),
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
        send(process.stdin, id=1, method="initialize")
        assert receive(process.stdout)["id"] == 1
        send(process.stdin, method="initialized")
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
    with launch("bad-backend-response") as process:
        send(process.stdin, id=1, method="initialize")
        reply = receive(process.stdout)
        assert reply["id"] == 1 and reply["error"]["code"] == -32603, reply
        assert receive(process.stdout)["method"] == "window/showMessage"
        _, stderr = process.communicate(timeout=3)
        assert process.returncode == 255, stderr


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


def main():
    if sys.argv[1:] == ["--server"]:
        backend()
        return
    malformed_json_recovery()
    truncated_frame()
    malformed_backend_response()
    forced_shutdown("timeout-eof")
    forced_shutdown("timeout-stdout-closed")
    print("LSP framing, malformed messages, and forced shutdown passed")


if __name__ == "__main__":
    main()
