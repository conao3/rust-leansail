import json
import os
import stat
import subprocess
import sys
import tempfile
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


def main():
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as temporary:
        directory = Path(temporary)
        source = directory / "Fixture.ilean"
        source.write_text("索引の入力")
        executable = ROOT / "target/debug/leansail"
        cache_root = directory / "cache"
        manifest = {
            "files": [str(source)],
            "toolchain": "検査用の版",
            "backend": str(executable),
            "source_path": str(directory),
            "search_path": ["先に探す場所", "後に探す場所"],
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
        source.write_text("同長の変更")
        os.utime(source, ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns))
        assert not inspect()["valid"]
        source.write_text("索引の入力")
        assert inspect()["valid"]
        metadata = payload.with_name("metadata.json")
        original = metadata.read_text()
        for key, value in [
            ("version", 2),
            ("toolchain", "別の版"),
            ("key", "別のハッシュ"),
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
    print("索引キャッシュの内容、版、toolchain、破損、権限、親 PID の検査に成功")


if __name__ == "__main__":
    main()
