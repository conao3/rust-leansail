import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from client import Client, concurrently, lean_binary
from conformance import finish, initialize
from mathlib import ROOT

QUERIES = [
    "",
    "leansailProbe",
    "LEANSAILPROBE",
    "lP",
    "😀",
    "α",
    "hiddenProbe",
    "leansailProbeUnsaved",
    "leansailProbeEdited",
    "zzzzMissingProbe",
]


ORIGINAL = "\n".join(f"def leansailProbe{i:04} : Nat := {i}" for i in range(1100)) + (
    "\nprivate def hiddenProbe : Nat := 7\ndef «😀» : Nat := 1\ndef α : Nat := 2\n"
)
CHANGED = "def leansailProbeDiskChanged : Nat := 3\n"


def compiled(directory, text):
    """Compile one version of the fixture; sessions copy the result."""
    directory.mkdir()
    module = directory / "SymbolFixture.lean"
    module.write_text(text)
    subprocess.run(
        [
            "lean",
            "-R",
            str(directory),
            "-i",
            str(module.with_suffix(".ilean")),
            str(module),
        ],
        check=True,
        capture_output=True,
    )
    return directory


def traced(directory, marker):
    return any(marker in p.read_text() for p in directory.glob("trace.*.jsonl"))


def check(directory, versions, command, save=False):
    original_version, changed_version = versions
    ilean = directory / "SymbolFixture.ilean"
    shutil.copytree(original_version, directory, dirs_exist_ok=True)
    environment = dict(os.environ)
    environment.pop("LEAN_WORKER_PATH", None)
    environment["LEAN_PATH"] = str(directory)
    environment["LEAN_SRC_PATH"] = str(directory)
    environment["LEANSAIL_INDEX_CACHE_DIR"] = str(directory / "cache")
    environment["LEANSAIL_TRACE"] = str(directory / "trace")
    with Client(command, environment) as client:
        initialize(client)
        client.response(client.start("$/lean/waitForILeans", {}), timeout=120)

        def query():
            return {
                q: client.request("workspace/symbol", {"query": q}) for q in QUERIES
            }

        original = query()
        assert len(original["leansailProbe"]) == 1000
        assert original == query()
        if save:
            deadline = time.monotonic() + 120
            while not traced(directory, '"event":"index_saved"'):
                if time.monotonic() > deadline:
                    raise TimeoutError(
                        "the persistent index containing the searched name was not saved"
                    )
                client.drain(0.1)
        uri = (directory / "Unsaved.lean").as_uri()
        client.notify(
            "textDocument/didOpen",
            {
                "textDocument": {
                    "uri": uri,
                    "languageId": "lean4",
                    "version": 1,
                    "text": "def leansailProbeUnsaved : Nat := 1\n",
                }
            },
        )
        client.response(
            client.start("$/lean/waitForILeans", {"uri": uri, "version": 1}),
            timeout=120,
        )
        opened = query()
        client.notify(
            "textDocument/didChange",
            {
                "textDocument": {"uri": uri, "version": 2},
                "contentChanges": [{"text": "def leansailProbeEdited : Nat := 2\n"}],
            },
        )
        client.response(
            client.start("$/lean/waitForILeans", {"uri": uri, "version": 2}),
            timeout=120,
        )
        edited = query()
        assert opened != edited
        client.notify("textDocument/didClose", {"textDocument": {"uri": uri}})
        closed = query()
        assert closed == original
        shutil.copytree(changed_version, directory, dirs_exist_ok=True)
        client.notify(
            "workspace/didChangeWatchedFiles",
            {"changes": [{"uri": ilean.as_uri(), "type": 2}]},
        )
        changed = query()
        assert len(changed["leansailProbe"]) == 1
        client.notify(
            "workspace/didChangeWatchedFiles",
            {"changes": [{"uri": ilean.as_uri(), "type": 3}]},
        )
        deleted = query()
        assert deleted["leansailProbe"] == []
        finish(client)
        phases = {
            "original": original,
            "opened": opened,
            "edited": edited,
            "closed": closed,
            "changed": changed,
            "deleted": deleted,
        }
        # Each server has its own workspace, so compare paths relative to it.
        return json.loads(
            json.dumps(phases).replace(directory.as_uri(), "file:///workspace")
        )


def main():
    binary = Path(
        os.environ.get("LEANSAIL_TEST_BINARY", ROOT / "target/debug/leansail")
    )
    candidate = [str(binary), "server", "run-server"]
    if "LEANSAIL_TEST_BINARY" not in os.environ:
        candidate += [
            "--backend",
            str(ROOT / "native/.lake/build/bin/leansail-backend"),
        ]
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as temporary:
        directory = Path(temporary).resolve()
        workspace = directory / "leansail"
        versions = concurrently(
            lambda: compiled(directory / "original", ORIGINAL),
            lambda: compiled(directory / "changed", CHANGED),
        )

        def saved_then_cached():
            saved = check(workspace, versions, candidate, save=True)
            assert not traced(workspace, '"detail":"cache"')
            return saved, check(workspace, versions, candidate)

        upstream, (leansail, cached) = concurrently(
            lambda: check(
                directory / "upstream", versions, [lean_binary(), "--server"]
            ),
            saved_then_cached,
        )
        assert upstream == leansail
        assert cached == upstream
        assert traced(workspace, '"detail":"cache"')
        output = ROOT / "target/workspace-symbols.json"
        output.write_text(
            json.dumps(
                {
                    "queries": QUERIES,
                    "phases": list(upstream),
                    "equal": True,
                    "cache_hit": True,
                },
                ensure_ascii=False,
                indent=2,
            )
            + "\n"
        )
    print(
        "workspace/symbol order, limit, Unicode, private names, edits, file changes and the persistent index match upstream"
    )


if __name__ == "__main__":
    main()
