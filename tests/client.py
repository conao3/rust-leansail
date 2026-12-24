import json
import os
import queue
import shutil
import signal
import subprocess
import threading
import time
from concurrent.futures import ThreadPoolExecutor


def concurrently(*sessions):
    """Run sessions that share no state and return their results in order."""
    with ThreadPoolExecutor(len(sessions)) as pool:
        futures = [pool.submit(session) for session in sessions]
        return [future.result() for future in futures]


def lean_binary():
    path = shutil.which("lean")
    if path is None:
        raise RuntimeError(
            "lean executable not found on PATH; run via 'nix develop --command make check'"
        )
    return path


def frame_bytes(body):
    return f"Content-Length: {len(body)}\r\n\r\n".encode() + body


def read_exact(stream, size):
    chunks = bytearray()
    while len(chunks) < size:
        chunk = stream.read(size - len(chunks))
        if not chunk:
            break
        chunks.extend(chunk)
    return bytes(chunks)


def read_frame(stream, *, eof_ok=False):
    headers = {}
    while (line := stream.readline()) not in (b"\r\n", b"\n"):
        if not line:
            if not headers and eof_ok:
                return None
            raise EOFError("server stdout closed")
        key, value = line.decode().split(":", 1)
        headers[key.lower()] = value.strip()
    size = int(headers["content-length"])
    body = read_exact(stream, size)
    if len(body) != size:
        raise EOFError("truncated LSP frame")
    return json.loads(body)


def write_frame(stream, message):
    payload = dict(jsonrpc="2.0", **message)
    data = json.dumps(payload, ensure_ascii=False).encode()
    stream.write(frame_bytes(data))
    stream.flush()
    return payload


class Client:
    def __init__(self, command, env=None):
        self.process = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
            env=env,
        )
        self.messages = queue.Queue()
        self.notifications = []
        self.server_requests = []
        self.responses = {}
        self.transcript = []
        self.errors = []
        self.next_id = 0
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.stderr_reader = threading.Thread(target=self.read_errors, daemon=True)
        self.reader.start()
        self.stderr_reader.start()

    def read(self):
        try:
            while True:
                self.messages.put(read_frame(self.process.stdout))
        except (EOFError, ValueError, KeyError, OSError) as error:
            self.messages.put(error)

    def read_errors(self):
        for line in self.process.stderr:
            self.errors.append(line.decode(errors="replace"))

    def send(self, message):
        payload = write_frame(self.process.stdin, message)
        self.transcript.append({"send": payload})

    def notify(self, method, params=None):
        self.send(
            {"method": method, **({"params": params} if params is not None else {})}
        )

    def start(self, method, params=None):
        self.next_id += 1
        self.send(
            {"id": self.next_id, "method": method}
            | ({"params": params} if params is not None else {})
        )
        return self.next_id

    def receive(self, timeout):
        message = self.messages.get(timeout=timeout)
        if isinstance(message, Exception):
            raise message
        self.transcript.append({"receive": message})
        if "method" in message:
            if "id" in message:
                self.server_requests.append(message)
                self.send({"id": message["id"], "result": None})
            else:
                self.notifications.append(message)
        else:
            assert message["id"] not in self.responses, message
            self.responses[message["id"]] = message
        return message

    def until(self, predicate, timeout=30):
        deadline = time.monotonic() + timeout
        while not predicate():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"timed out waiting for a message: {self.errors}")
            self.receive(remaining)

    def response(self, request_id, timeout=30):
        self.until(lambda: request_id in self.responses, timeout)
        return self.responses[request_id]

    def request(self, method, params=None):
        response = self.response(self.start(method, params))
        assert "error" not in response, (method, response)
        return response.get("result")

    def request_all(self, method, items, window=32):
        """Send one request per item, keeping a bounded number in flight."""
        results = []
        for first in range(0, len(items), window):
            ids = [self.start(method, item) for item in items[first : first + window]]
            for request_id in ids:
                response = self.response(request_id)
                assert "error" not in response, (method, response)
                results.append(response.get("result"))
        return results

    def drain(self, seconds=0.2):
        deadline = time.monotonic() + seconds
        while (remaining := deadline - time.monotonic()) > 0:
            try:
                self.receive(remaining)
            except queue.Empty:
                break

    def close(self):
        try:
            os.killpg(self.process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.process.wait(timeout=10)
        self.reader.join(timeout=2)
        self.stderr_reader.join(timeout=2)
        self.process.stdin.close()
        self.process.stdout.close()
        self.process.stderr.close()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()
