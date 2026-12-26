import json
import os
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from mathlib import ROOT


def pid1_prefix():
    if sys.platform != "linux":
        return None
    prefix = ["unshare", "--pid", "--fork", "--map-root-user"]
    try:
        probe = subprocess.run(
            [*prefix, "true"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
    except OSError:
        return None
    return prefix if probe.returncode == 0 else None


def generation_limits(executable, directory):
    """Commits keep the newest generations of one working directory only."""
    cache_root = directory / "generations"
    source = directory / "Generation.ilean"
    projects = [directory / name for name in ["first", "second"]]
    for project in projects:
        project.mkdir()

    def commit(contents, project, limit=None):
        source.write_text(contents)
        env = dict(os.environ, LEANSAIL_INDEX_CACHE_DIR=str(cache_root))
        env.pop("LEANSAIL_INDEX_CACHE_GENERATIONS", None)
        if limit is not None:
            env["LEANSAIL_INDEX_CACHE_GENERATIONS"] = limit
        manifest = {
            "files": [str(source)],
            "toolchain": "test version",
            "backend": str(executable),
            "source_path": None,
            "search_path": [],
        }

        def run(*args, stdin=""):
            return subprocess.run(
                [str(executable), "index-cache", *args],
                input=stdin,
                capture_output=True,
                text=True,
                check=True,
                env=env,
                cwd=project,
            )

        temporary = json.loads(run("--prepare-temp").stdout)["temporary"]
        Path(temporary).write_text(contents)
        result = run("--commit", "--payload", temporary, stdin=json.dumps(manifest))
        return Path(json.loads(result.stdout)["path"]).parent, result.stderr

    def remaining():
        return {path for path in cache_root.iterdir() if path.is_dir()}

    other, _ = commit("other project", projects[1])
    unknown = cache_root / ("0" * 64)
    unknown.mkdir(mode=0o700)
    (unknown / "metadata.json").write_text(json.dumps({"key": unknown.name}))
    os.chmod(unknown / "metadata.json", 0o600)
    kept = {other, unknown}

    saved = [commit(f"generation {n}", projects[0])[0] for n in range(4)]
    assert remaining() == kept | set(saved[1:])

    # Saving an old generation again makes it the newest one.
    assert commit("generation 1", projects[0])[0] == saved[1]
    newest, _ = commit("generation 4", projects[0])
    assert remaining() == kept | {saved[1], saved[3], newest}

    # An invalid limit falls back to the default with a warning.
    _, stderr = commit("generation 4", projects[0], limit="0")
    assert "LEANSAIL_INDEX_CACHE_GENERATIONS" in stderr, stderr
    assert remaining() == kept | {saved[1], saved[3], newest}

    # A generation with an unexpected file is reported and does not fail the save.
    (saved[3] / "notes.txt").write_text("keep")
    last, stderr = commit("generation 5", projects[0], limit="1")
    assert "failed to remove index cache generation" in stderr, stderr
    assert remaining() == kept | {saved[3], last}
    assert [path.name for path in saved[3].iterdir()] == ["notes.txt"]


def abandoned_temporaries(executable, directory):
    """Preparing a save removes old temporary files of sessions that are gone."""
    cache_root = directory / "abandoned"
    cache_root.mkdir(mode=0o700)
    ended = subprocess.Popen(["true"])
    ended.wait()
    old = time.time() - 2 * 60 * 60

    def temporary(name, age):
        path = cache_root / name
        path.touch()
        os.utime(path, (age, age))
        return path

    removed = [
        temporary(f"snapshot.bin.{ended.pid}.7", old),
        temporary(f"snapshot.bin.{ended.pid}.7.tmp.{ended.pid}", old),
    ]
    kept = [
        temporary(f"snapshot.bin.{ended.pid}.8", time.time()),
        temporary(f"snapshot.bin.{os.getpid()}.7", old),
        temporary("snapshot.bin.0.7", old),
        temporary("snapshot.bin.notes", old),
        temporary("notes.txt", old),
    ]
    subprocess.run(
        [str(executable), "index-cache", "--prepare-temp"],
        capture_output=True,
        check=True,
        env=dict(os.environ, LEANSAIL_INDEX_CACHE_DIR=str(cache_root)),
    )
    assert not any(path.exists() for path in removed)
    assert all(path.exists() for path in kept)


def non_utf8_directory(executable, directory, manifest):
    """The cache works in a directory whose name is not UTF-8."""
    projects = [os.fsencode(directory) + name for name in [b"/\xff", b"/\xfe"]]
    try:
        for project in projects:
            os.mkdir(project)
    except OSError:
        return  # The file system accepts only UTF-8 names.
    env = dict(os.environ, LEANSAIL_INDEX_CACHE_DIR=str(directory / "non-utf8-cache"))

    def run(project, *args, check=True, env=env):
        return subprocess.run(
            [str(executable), "index-cache", *args],
            input=json.dumps(manifest),
            capture_output=True,
            text=True,
            check=check,
            env=env,
            cwd=project,
        )

    temporary = json.loads(run(projects[0], "--prepare-temp").stdout)["temporary"]
    Path(temporary).write_text("snapshot")
    run(projects[0], "--commit", "--payload", temporary)
    assert json.loads(run(projects[0]).stdout)["valid"]
    assert not json.loads(run(projects[1]).stdout)["valid"]

    env = dict(env, LEANSAIL_INDEX_CACHE_DIR=os.fsdecode(projects[0]))
    failed = run(directory, "--prepare-temp", check=False, env=env)
    assert failed.returncode not in (0, 101), failed
    assert "must be valid UTF-8" in failed.stderr, failed


def main():
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as temporary:
        directory = Path(temporary)
        source = directory / "Fixture.ilean"
        source.write_text("index input")
        executable = ROOT / "target/debug/leansail"
        cache_root = directory / "cache"
        manifest = {
            "files": [str(source)],
            "toolchain": "test version",
            "backend": str(executable),
            "source_path": str(directory),
            "search_path": ["searched first", "searched second"],
        }

        def base_env(**extra):
            return dict(
                os.environ,
                LEANSAIL_INDEX_CACHE_DIR=str(cache_root),
                **extra,
            )

        def inspect(commit=False, payload_src=None, expected_key=None, parent_pid=None):
            args = [str(executable), "index-cache"]
            if parent_pid is not None:
                args += ["--parent-pid", str(parent_pid)]
            if commit:
                args.append("--commit")
            if payload_src is not None:
                args += ["--payload", str(payload_src)]
            if expected_key is not None:
                args += ["--expected-key", expected_key]
            return json.loads(
                subprocess.run(
                    args,
                    input=json.dumps(manifest),
                    capture_output=True,
                    text=True,
                    check=True,
                    env=base_env(),
                ).stdout
            )

        def prepare_temp():
            info = json.loads(
                subprocess.run(
                    [
                        str(executable),
                        "index-cache",
                        "--prepare-temp",
                        "--parent-pid",
                        str(os.getpid()),
                    ],
                    capture_output=True,
                    text=True,
                    check=True,
                    env=base_env(),
                ).stdout
            )
            return Path(info["temporary"])

        # Lookup miss must not create empty cache or key directories.
        first = inspect(parent_pid=os.getpid())
        assert not first["valid"]
        assert not cache_root.exists()

        # Mismatched --parent-pid must exit with status 1.
        mismatch = subprocess.run(
            [str(executable), "index-cache", "--parent-pid", str(os.getpid() + 100000)],
            input=json.dumps(manifest),
            capture_output=True,
            text=True,
            check=False,
            env=base_env(),
        )
        assert mismatch.returncode == 1, mismatch

        # PID 1 parent (inside unshare PID namespace) must succeed when --parent-pid matches 1.
        if prefix := pid1_prefix():
            script = (
                "import json, os, subprocess, sys; "
                "assert os.getpid() == 1; "
                "res = subprocess.run([sys.argv[1], 'index-cache', '--parent-pid', '1'], "
                "input=sys.argv[2], capture_output=True, text=True, check=True); "
                "assert json.loads(res.stdout)['valid'] is False"
            )
            subprocess.run(
                [
                    *prefix,
                    sys.executable,
                    "-c",
                    script,
                    str(executable),
                    json.dumps(manifest),
                ],
                check=True,
                env=base_env(),
            )

        # Failed commit or key mismatch must clean up temporary snapshot.bin.* files
        # and avoid creating empty key directories.
        stale_temp = prepare_temp()
        stale_temp.write_bytes(b"stale-snapshot")
        rejected = inspect(
            commit=True,
            payload_src=stale_temp,
            expected_key="wrong-key",
            parent_pid=os.getpid(),
        )
        assert not rejected["valid"]
        assert not stale_temp.exists()
        assert [p for p in cache_root.iterdir() if p.is_dir()] == []

        error_temp = prepare_temp()
        error_temp.write_bytes(b"partial-snapshot")
        broken_manifest = dict(manifest, files=[str(directory / "Missing.ilean")])
        failed_commit = subprocess.run(
            [
                str(executable),
                "index-cache",
                "--commit",
                "--payload",
                str(error_temp),
                "--parent-pid",
                str(os.getpid()),
            ],
            input=json.dumps(broken_manifest),
            capture_output=True,
            text=True,
            check=False,
            env=base_env(),
        )
        assert failed_commit.returncode != 0
        assert not error_temp.exists()
        assert list(cache_root.glob("snapshot.bin.*")) == []

        # Commit a valid snapshot with 0700 directory and 0600 file permissions.
        staged = prepare_temp()
        staged.write_bytes(b"snapshot")
        committed = inspect(
            commit=True,
            payload_src=staged,
            expected_key=first["key"],
            parent_pid=os.getpid(),
        )
        assert committed["valid"]
        assert not staged.exists()
        payload = Path(committed["path"])
        key_dir = payload.parent
        assert stat.S_IMODE(cache_root.stat().st_mode) == 0o700
        assert stat.S_IMODE(key_dir.stat().st_mode) == 0o700
        assert stat.S_IMODE(payload.stat().st_mode) == 0o600
        assert inspect(parent_pid=os.getpid())["valid"]

        # World-writable (0777) cache directories and symlinks must be rejected.
        os.chmod(key_dir, 0o777)
        assert not inspect()["valid"]
        os.chmod(key_dir, 0o700)
        assert inspect()["valid"]

        os.chmod(cache_root, 0o777)
        assert not inspect()["valid"]
        os.chmod(cache_root, 0o700)
        assert inspect()["valid"]

        backup = directory / "snapshot.backup"
        payload.rename(backup)
        payload.symlink_to(backup)
        assert not inspect()["valid"]
        payload.unlink()
        backup.rename(payload)
        assert inspect()["valid"]

        # Lookup miss on a modified search_path must not create a new empty key directory.
        manifest["search_path"].reverse()
        miss = inspect()
        assert not miss["valid"]
        assert not (cache_root / miss["key"]).exists()
        manifest["search_path"].reverse()
        assert inspect()["valid"]

        # Content hash, metadata fields, and corruption checks.
        original_stat = source.stat()
        source.write_text("same length")
        os.utime(source, ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns))
        assert not inspect()["valid"]
        source.write_text("index input")
        assert inspect()["valid"]
        metadata = payload.with_name("metadata.json")
        original = metadata.read_text()
        for key, value in [
            ("version", 1),
            ("toolchain", "other version"),
            ("key", "other hash"),
        ]:
            data = json.loads(original)
            data[key] = value
            metadata.write_text(json.dumps(data))
            os.chmod(metadata, 0o600)
            assert not inspect()["valid"], key
        metadata.write_text(original)
        os.chmod(metadata, 0o600)
        payload.write_bytes(b"corrupt!")
        os.chmod(payload, 0o600)
        assert not inspect()["valid"]
        payload.write_bytes(b"")
        assert not inspect()["valid"]
        payload.unlink()
        assert not inspect()["valid"]

        # XDG_CACHE_HOME="" or relative paths fall back to $HOME/.cache/leansail/index.
        fake_home = directory / "home"
        fake_home.mkdir(mode=0o700)
        for bad_xdg in ["", "relative/cache"]:
            env = dict(os.environ, HOME=str(fake_home), XDG_CACHE_HOME=bad_xdg)
            env.pop("LEANSAIL_INDEX_CACHE_DIR", None)
            out = json.loads(
                subprocess.run(
                    [str(executable), "index-cache"],
                    input=json.dumps(manifest),
                    capture_output=True,
                    text=True,
                    check=True,
                    env=env,
                ).stdout
            )
            assert Path(out["path"]).is_relative_to(
                fake_home / ".cache/leansail/index"
            ), out

        generation_limits(executable, directory)
        abandoned_temporaries(executable, directory)
        non_utf8_directory(executable, directory, manifest)
    print(
        "Index cache contents, version, toolchain, corruption, permissions, parent PID, generation limits, abandoned files and non-UTF-8 directories passed"
    )


if __name__ == "__main__":
    main()
