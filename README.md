<p align="center">
  <img src="docs/assets/banner.png" alt="leansail: a Lean language server with a Rust host" width="880">
</p>

<p align="center"><strong>A Lean language server with a Rust host and Lean-verified lifecycle rules</strong></p>

<p align="center">
  <a href="https://github.com/conao3/rust-leansail/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-leansail/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-leansail" alt="License: Apache-2.0"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-edition%202024-orange" alt="Rust edition 2024"></a>
  <a href="lean-toolchain"><img src="https://img.shields.io/badge/Lean-v4.37.1-blue" alt="Lean v4.37.1"></a>
  <a href="https://github.com/conao3/rust-leansail/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-leansail?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> |
  <a href="#performance">Performance</a> |
  <a href="#key-capabilities">Capabilities</a> |
  <a href="#how-it-works">How it works</a> |
  <a href="#documentation">Docs</a> |
  <a href="#development">Development</a> |
  <a href="https://github.com/conao3/lean-leanfran">leanfran</a> |
  <a href="https://github.com/conao3/rust-lsp-touchstone">lsp-touchstone</a>
</p>

# leansail

Large Lean 4 workspaces like Mathlib spend hundreds of milliseconds on repeated document highlights, completions, and workspace symbol queries while holding gigabytes of RAM. **leansail** is a drop-in replacement for `lean --server` in Lean 4.37.1 projects that pairs a Rust LSP host with an indexed native Lean backend and Lean-verified lifecycle rules.

Every response body across all 59 upstream protocol entries matches `lean --server`, while repeated editor queries and project index startup run multiples faster with lower total memory (PSS).

## Quick start

Install the Nix package (which bundles both the Rust host and the matching Lean 4.37.1 native backend) or install the Rust CLI from crates.io:

```bash
nix profile add github:conao3/rust-leansail
# or: cargo install leansail  (requires native backend; see docs/reference.md)
```

Start the LSP server over stdio from the root of a Lean 4.37.1 project (or wrap with `lake env` when using dependencies like Mathlib):

```bash
leansail serve
# With Lake dependencies:
lake env leansail serve
```

Run `leansail doctor` in your project root to verify the backend binary, `lean-toolchain`, and index cache directory.

## Performance

Medians for `IntegralEqImproper.lean` in Mathlib v4.35.0 with 3 documents open on an Intel Core i5-8400 (6 cores), 5 alternating sessions each (5 first-request samples, 50 repeated-request samples, warm persistent index cache). Ratios are `upstream / leansail` (higher is better):

| Operation | Upstream `lean --server` | leansail | Ratio (higher is better) |
| --- | ---: | ---: | ---: |
| Document highlight, repeated (ms) | 672.346 | 0.924 | 727.37x |
| Semantic tokens, repeated (ms) | 74.716 | 3.963 | 18.85x |
| `workspace/symbol`, repeated (ms) | 850.690 | 87.456 | 9.73x |
| Document highlight, first (ms) | 673.635 | 117.852 | 5.72x |
| Completion, repeated (ms) | 322.236 | 70.428 | 4.58x |
| Startup to project index ready (ms) | 21418.880 | 5519.296 | 3.88x |
| Total PSS after analyzing 3 docs (MiB) | 3596.155 | 2526.203 | 1.42x |
| Total PSS after requests on 3 docs (MiB) | 3767.910 | 3126.693 | 1.21x |

Hover (`1.445 ms` vs `1.364 ms`), `plainGoal` (`1.573 ms` vs `1.446 ms`), and time to first diagnostics (`7015.356 ms` vs `6884.395 ms`) stay close to upstream. All 3,432 benchmark response bodies match upstream byte-for-byte. See [docs/mathlib-benchmark.md](docs/mathlib-benchmark.md) and [results/README.md](results/README.md) for p95 latency, remaining documents, and reproduction commands.

## Key capabilities

- **Drop-in LSP compatibility**: Verified against upstream `lean --server` across all 59 protocol entries (34 requests, 10 client notifications, 3 server requests, 2 server notifications, 10 Widget RPC calls), real Emacs/Eglot and Neovim sessions, and [lsp-touchstone](https://github.com/conao3/rust-lsp-touchstone).
- **Persistent project index**: Stores compacted index snapshots under `$XDG_CACHE_HOME/leansail/index` with generation pruning and `0700` permissions.
- **Lean-verified host rules**: Lifecycle state, client capability gating, stale-response suppression, worker recovery, and cache validation are proved in Lean (41 theorems plus 6 native equivalence theorems) and compiled into Rust via [leanfran](https://github.com/conao3/lean-leanfran).
- **MCP server for coding agents**: `leansail mcp` exposes `status`, `diagnostics`, `hover`, `goal_state`, and atomic `apply_checked_edit` over stdio JSON-RPC.
- **Fault recovery and DST**: Tested with real FileWorker and Watchdog process kills plus 10 in-process deterministic simulation scenarios (`src/dst/`).

## How it works

```mermaid
flowchart LR
    Editor <-->|LSP| Host[Rust host]
    Rules[Lean lifecycle rules] -->|leanfran generation| Host
    Host <-->|LSP| Backend[Native Lean watchdog]
    Backend <--> A[Lean worker A]
    Backend <--> B[Lean worker B]
```

The Rust host handles LSP framing, process supervision, and the leanfran-generated lifecycle gate. The native Lean backend (`native/Main.lean`) embeds upstream `Lean.Server` for Lean 4.37.1 and accelerates highlight, completion, symbol, and semantic-token lookups while keeping upstream worker isolation.

## Documentation

- [Editor setup (Emacs / Eglot and Neovim)](docs/editors.md)
- [MCP server for coding agents](docs/mcp.md)
- [CLI options, environment variables, and release guide](docs/reference.md)
- [Architecture and leanfran decision rules](docs/architecture.md)
- [Mathlib benchmark results and reproduction](docs/mathlib-benchmark.md)
- [Verification, tests, and lsp-touchstone findings](docs/verification.md)
- [Protocol acceptance matrix (59 entries)](docs/acceptance.md)

## Development

```bash
nix develop
make build
nix develop --command make check
nix build
```

`make check` builds the native backend and Rust host, then runs formatting, Clippy, Lean proofs, Rust unit/DST tests, `make check-acceptance`, and `make check-editors`. See [docs/reference.md](docs/reference.md) for `make sync`, `make audit`, and maintainer release commands.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

## Related projects

- [leanfran](https://github.com/conao3/lean-leanfran): checks theorems about Lean definitions and compiles them into Rust.
- [lsp-touchstone](https://github.com/conao3/rust-lsp-touchstone): strict LSP client and checking proxy for real sessions.
- [Leankeel](https://github.com/conao3/rust-leankeel) and [Leanwake](https://github.com/conao3/rust-leanwake): sibling Rust tools for Lean 4.
