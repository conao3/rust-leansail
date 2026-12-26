#!/usr/bin/env python3
import sys
from pathlib import Path

from client import read_frame, write_frame

source = Path("Test File.lean")
uri = source.resolve().as_uri()
version = 0
text = None

while message := read_frame(sys.stdin.buffer, eof_ok=True):
    method = message.get("method")
    params = message.get("params")
    if method == "initialize":
        assert params["rootUri"] == Path.cwd().as_uri()
        result = {"capabilities": {}}
    elif method == "initialized":
        continue
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        doc = params["textDocument"]
        assert doc["uri"] == uri
        assert doc["version"] == version + 1
        version += 1
        text = doc["text"] if version == 1 else params["contentChanges"][0]["text"]
        continue
    elif method == "textDocument/waitForDiagnostics":
        assert params == {"uri": uri, "version": version}
        if text == "race":
            source.write_text("external")
        diagnostics = (
            [{"severity": 1, "message": "type error"}] if text == "bad" else []
        )
        for v in (version, version - 1):
            if text == "missing" and v == version:
                continue
            write_frame(
                sys.stdout.buffer,
                {
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": uri,
                        "version": v,
                        "diagnostics": diagnostics if v == version else [],
                    },
                },
            )
        result = {}
    elif method in ("textDocument/hover", "$/lean/plainGoal"):
        assert params["textDocument"]["uri"] == uri
        assert params["position"] == {"line": 1, "character": 2}
        result = {"contents": text} if method.endswith("hover") else {"goals": [text]}
    else:
        raise AssertionError(message)
    write_frame(sys.stdout.buffer, {"id": message["id"], "result": result})
