import json
import os
import subprocess
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent / "fixtures"
REPO = Path(__file__).resolve().parent.parent


def write_message(stream, message):
    body = json.dumps(dict(jsonrpc="2.0", **message)).encode()
    stream.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    stream.flush()


def read_message(stream):
    headers = {}
    while (line := stream.readline()) != b"\r\n":
        if not line:
            return None
        name, value = line.decode().split(":", 1)
        headers[name.lower()] = value.strip()
    body = stream.read(int(headers["content-length"]))
    return json.loads(body)


def main():
    binary = os.environ.get("LEANSAIL_TEST_BINARY", str(REPO / "target/debug/leansail"))
    command = [binary, "server", "run-server"]
    if "LEANSAIL_TEST_BINARY" not in os.environ:
        command.extend(
            ["--backend", str(REPO / "native/.lake/build/bin/leansail-backend")]
        )

    process = subprocess.Popen(
        command,
        cwd=ROOT,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )

    responses = {}
    notifications = [0]
    read_error = []
    ready = threading.Condition()

    def reader():
        try:
            while True:
                message = read_message(process.stdout)
                if message is None:
                    break
                with ready:
                    if "id" in message and ("result" in message or "error" in message):
                        responses[message["id"]] = message
                    else:
                        notifications[0] += 1
                    ready.notify_all()
        except (OSError, ValueError, KeyError) as error:
            with ready:
                read_error.append(error)
                ready.notify_all()

    thread = threading.Thread(target=reader, daemon=True)
    thread.start()

    try:
        write_message(
            process.stdin,
            {
                "id": 1,
                "method": "initialize",
                "params": {"rootUri": ROOT.as_uri(), "capabilities": {}},
            },
        )
        deadline = time.monotonic() + 30
        with ready:
            while 1 not in responses and not read_error and time.monotonic() < deadline:
                ready.wait(timeout=0.1)
        assert not read_error, read_error[0]
        assert 1 in responses, "timed out waiting for initialize response"

        write_message(process.stdin, {"method": "initialized", "params": {}})

        noisy_uri = (ROOT / "LargeFramesNoisy.lean").as_uri()
        noisy_text = "\n".join(f"#check Nat.add {i} {i}" for i in range(500)) + "\n"
        write_message(
            process.stdin,
            {
                "method": "textDocument/didOpen",
                "params": {
                    "textDocument": {
                        "uri": noisy_uri,
                        "languageId": "lean4",
                        "version": 1,
                        "text": noisy_text,
                    }
                },
            },
        )

        big_uri = (ROOT / "LargeFramesTarget.lean").as_uri()
        pad = ("-- " + "x" * 1000 + "\n") * 16800
        big_text = "def target : Nat := 42\n" + pad
        assert len(big_text.encode()) >= 16 * 1024 * 1024

        write_message(
            process.stdin,
            {
                "method": "textDocument/didOpen",
                "params": {
                    "textDocument": {
                        "uri": big_uri,
                        "languageId": "lean4",
                        "version": 1,
                        "text": big_text,
                    }
                },
            },
        )
        for version in (2, 3):
            write_message(
                process.stdin,
                {
                    "method": "textDocument/didChange",
                    "params": {
                        "textDocument": {"uri": big_uri, "version": version},
                        "contentChanges": [{"text": big_text}],
                    },
                },
            )

        hover_count = 200
        for index in range(hover_count):
            write_message(
                process.stdin,
                {
                    "id": 100 + index,
                    "method": "textDocument/hover",
                    "params": {
                        "textDocument": {"uri": big_uri},
                        "position": {"line": 0, "character": 4},
                    },
                },
            )

        expected = 1 + hover_count
        deadline = time.monotonic() + 30
        with ready:
            while (
                len(responses) < expected
                and not read_error
                and time.monotonic() < deadline
            ):
                ready.wait(timeout=0.1)
        assert not read_error, read_error[0]
        assert len(responses) == expected, (
            f"timed out waiting for hover responses: got {len(responses)}/{expected}"
        )

        write_message(process.stdin, {"id": 999, "method": "shutdown"})
        deadline = time.monotonic() + 10
        with ready:
            while (
                999 not in responses and not read_error and time.monotonic() < deadline
            ):
                ready.wait(timeout=0.1)
        assert 999 in responses, "timed out waiting for shutdown response"
        write_message(process.stdin, {"method": "exit"})
        process.stdin.close()
        process.wait(timeout=10)
        assert process.returncode == 0, process.stderr.read().decode()
        print(
            f"large frames stress test: {hover_count} hovers and {notifications[0]} notifications passed"
        )
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()


if __name__ == "__main__":
    main()
