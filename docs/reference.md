# CLI Reference, Environment, and Maintenance

## Building the Native Backend (Cargo Installs)

When installing via `cargo install leansail`, build the matching Lean 4.37.1 native backend from a checkout of this repository with Lean and Lake 4.37.1 on `PATH`:

```sh
make -C native build
export LEANSAIL_BACKEND="$PWD/native/.lake/build/bin/leansail-backend"
```

leansail searches for the backend in this order:

1. `--backend`
2. `LEANSAIL_BACKEND`
3. `leansail-backend` alongside the `leansail` executable
4. `leansail-backend` on `PATH`

To run without installing via Nix:

```bash
nix run github:conao3/rust-leansail -- serve
```

On older Nix versions, install with `nix profile install github:conao3/rust-leansail`.

## Commands and Shutdown Options

- `leansail serve` (long form: `leansail server run-server`): speaks LSP on stdio.
- `leansail mcp`: runs the MCP server over stdio JSON-RPC.
- `leansail doctor`: checks the backend binary, the project's `lean-toolchain`, and the index cache directory. Exits with status 1 on failure.

When the project's `lean-toolchain` names a Lean version other than 4.37.1, leansail displays a single warning in the editor and keeps running.

By default, the host gives the backend 5 seconds to drain and exit after the client sends `exit` or closes stdin. Override the grace period with:

```bash
leansail serve --shutdown-timeout-ms 2000
```

On timeout, the host reports the error on stderr, terminates the backend process group (including child workers), and exits with status 255.

## Environment Variables

| Variable | Purpose |
| --- | --- |
| `LEANSAIL_BACKEND` | Path to the `leansail-backend` executable when `--backend` is omitted. |
| `LEANSAIL_INDEX_CACHE_DIR` | Directory for persistent project index snapshots. Defaults to `$XDG_CACHE_HOME/leansail/index` when `XDG_CACHE_HOME` is non-empty and absolute, or `$HOME/.cache/leansail/index` otherwise. |
| `LEANSAIL_INDEX_CACHE_GENERATIONS` | Number of index snapshots to keep per working directory (default: 3). Saving a snapshot removes older ones for the same directory. A Mathlib snapshot takes about 420 MiB. |
| `LEANSAIL_TRACE` | File path prefix for per-PID JSONL timing traces (`<prefix>.<pid>.jsonl`). Empty values are ignored, and trace write failures disable tracing without interrupting the session. |

## Testing, Auditing, and Lean Sync

- `make check`: builds the native backend and Rust host, then runs formatting, Clippy, Lean theorems (41 leanfran theorems + 6 native equivalence theorems), leankeel checks, Rust unit and DST tests, regression checks, `make check-acceptance`, and `make check-editors`.
- `make audit`: runs [leanassay](https://github.com/conao3/lean-leanassay) on the generated functions called by Rust and verifies the results table in [AGENTS.md](../AGENTS.md).
- `make sync`: regenerate Lean-compiled Rust bindings after changing Lean definitions. Commit `lean/`, `.leanfran/rust/cache/`, and `leanfran.manifest.json` together.
- `make bench-mathlib` and `make bench-mathlib-upstream`: run the dedicated and warm-cache Mathlib benchmark suites.

Supported Nix flake platforms: `x86_64-linux` and `aarch64-darwin`.

## Release

Maintainers publish a release from `master` with:

```sh
gh workflow run release.yml --repo conao3/rust-leansail --ref master -f version_bump=patch
```

Use `minor` or `major` for larger version bumps. The workflow requires a successful CI run on the released commit. Because the release version commit does not trigger CI by itself, run `gh workflow run ci.yml --repo conao3/rust-leansail --ref master` before releasing again from that commit.
