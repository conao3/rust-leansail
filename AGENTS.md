# Development

Leansail is a Rust language-server host with a native Lean backend. Pure protocol
rules are written in Lean and compiled into Rust with leanfran. Keep native Lean
objects and the leanfran runtime separate; communicate through LSP frames.

- Use English for code, tests, commit messages and documentation.
- Keep user-visible source strings in English; use translation resources for
  additional languages.
- Run `nix develop --command make check` and `nix build` before committing.
- Run `nix fmt` before reviewing the staged diff.
- Run `nix develop --command make sync` whenever embedded Lean changes, and commit `lean/`,
  `.leanfran/rust/cache/` and `leanfran.manifest.json`.
- Use lsp-touchstone as a development dependency to validate real sessions;
  record remaining conformance findings honestly.
- Keep worker isolation and the complete upstream Lean protocol as design goals.

## Lean and Rust

The `lean!` blocks in `src/lifecycle.rs`, `src/capabilities.rs`, `src/recovery.rs`
and `src/index_cache.rs` define the protocol decisions called by the Rust host.
Rust owns JSON, LSP frames, files, hashing and process management. The native
backend owns Lean objects and the upstream language-server implementation.

The lifecycle theorems describe legal protocol progress and rejection:

- `exit_is_always_accepted`: every phase accepts exit.
- `exited_is_terminal`: an exited session stays exited or rejects the event.
- `running_has_a_valid_predecessor`: running is reached exactly by completing
  initialization, serving a request while running, or failing shutdown.
- `requests_require_running`: ordinary requests are accepted exactly while running.
- `initializing_iff_initialize`: initialization starts exactly from a fresh session.
- `ready_iff_initialize_success`: readiness requires a successful pending initialization.
- `fresh_iff_initialize_failure`: a failed initialization permits a retry.
- `stopping_iff_shutdown`: shutdown starts exactly from a running session.
- `stopped_iff_shutdown_success`: a session stops exactly when pending shutdown succeeds.
- `exited_iff_exit`: only an exit event enters the exited phase.
- `repeated_initialize_is_invalid`: a rejected initialize request is an invalid request in every phase.
- `not_initialized_iff_early_request`: the server-not-initialized error is used exactly for
  other requests before the client completes initialization.
- `notifications_require_running`: ordinary notifications are accepted exactly while running.
- `client_responses_require_active_session`: client responses are accepted exactly while
  running, stopping or stopped.
- `initialize_response_completes_initialization`: a response to initialize leads to ready on
  success and to a fresh session on failure.
- `shutdown_response_completes_shutdown`: a response to shutdown leads to stopped on success
  and back to running on failure.

The capability theorems protect the client's declared support:

- `refresh_requires_support`: each of the six supported refresh methods is forwarded
  exactly when the client declares its support.
- `unsupported_refresh_is_acknowledged`: each unsupported refresh is acknowledged locally.
- `watched_files_require_dynamic_registration`: file-watcher registration follows
  the client's dynamic-registration flag.
- `registration_requires_all_entries`: registration is forwarded exactly when all
  entries are allowed.
- `unsupported_registration_is_rejected`: a disallowed entry rejects registration.
- `unrelated_requests_are_forwarded`: unrelated requests pass through.
- `unrelated_registrations_are_allowed`: registration of another method passes through.
- `refresh_capabilities_are_independent`: the six refresh methods use distinct
  capability paths, so enabling one does not enable another.

The recovery theorems protect pending requests and worker restarts:

- `cancelled_response_is_rejected`: cancellation takes priority over document version.
- `stale_response_is_rejected`: an uncancelled stale response is reported as modified.
- `forwarded_response_is_current`: forwarded responses are current and uncancelled.
- `restart_requires_crash`: a healthy worker is kept.
- `restart_requires_open_request`: restarting requires an open document and a request.
- `crashed_open_request_restarts`: a request for an open document restarts its crashed worker.
- `stale_fatal_is_ignored`: a fatal progress notification for a non-current or closed document is ignored.
- `idle_fatal_marks_crashed`: a fatal progress notification with no current-version pending request marks the worker crashed.
- `pending_fatal_restarts_now`: a fatal progress notification with a current-version pending request triggers an immediate restart.
- `restart_now_requires_match_and_pending`: immediate restart on fatal progress requires both a matching version and an in-flight request.
- `recorded_iff_valid_update`: a document version is recorded exactly for an open or a non-empty
  change with a valid version.
- `forgotten_iff_closed`: a document is forgotten exactly when it is closed.

The cache theorems protect the stored index identity:

- `valid_requires_current_files`: an accepted cache matches the current files.
- `valid_requires_current_version`: an accepted cache matches the format version.
- `valid_requires_current_toolchain`: an accepted cache matches the toolchain.
- `valid_requires_current_payload`: an accepted cache matches the payload hash.
- `matching_cache_is_valid`: a cache matching all identity fields is accepted.

## Generation and verification

`nix develop --command make sync` generates `lean/LeanRustGen/Embed/leansail/`,
`.leanfran/rust/cache/` and `leanfran.manifest.json` from the embedded Lean blocks.
Commit these generated files with their source; `cargo build` fails while they are out of date. The source-path hash identifies each generated module.

`audit/` is a separate Lake package using Lean 4.35.0 and lean-leanassay at
`da091b2d76c449ecb2894de1e7f9650c5a2edb0f`. Each embedded block has its own
audit module because the blocks share `namespace model`. Its targets are `transition`, `requestError`,
`notificationAccepted`, `clientResponseAccepted`, `responseEvent`, `refreshCapability`,
`registrationAllowed`, `decide`, `restartWorker`, `responseDecision`,
`fatalDecision`, `documentAction` and `cacheValid`.
A generated function called by Rust gets a useful theorem and an `#assay` command
in the same change.
All 13 generated functions called by Rust are included. The audit covers
477 mutants: 439 refuted, 0 holes, 0 untested, 0 equivalent, 0 timed out and
38 rejected during typechecking.

| Function | Mutants | Refuted | Equivalent | Rejected during typechecking |
| --- | ---: | ---: | ---: | ---: |
| `transition` | 338 | 303 | 0 | 35 |
| `requestError` | 10 | 7 | 0 | 3 |
| `notificationAccepted` | 5 | 5 | 0 | 0 |
| `clientResponseAccepted` | 7 | 7 | 0 | 0 |
| `responseEvent` | 12 | 12 | 0 | 0 |
| `refreshCapability` | 44 | 44 | 0 | 0 |
| `registrationAllowed` | 6 | 6 | 0 | 0 |
| `decide` | 9 | 9 | 0 | 0 |
| `restartWorker` | 8 | 8 | 0 | 0 |
| `responseDecision` | 5 | 5 | 0 | 0 |
| `fatalDecision` | 5 | 5 | 0 | 0 |
| `documentAction` | 18 | 18 | 0 | 0 |
| `cacheValid` | 10 | 10 | 0 | 0 |

`lake -d audit build --wfail` rejects holes, missing theorems, vacuous hypotheses
and functions whose theorems refute no mutant. An equivalent mutant means equal
outputs on the inputs tested, subject to the theorems' hypotheses; it is not a
proof of equivalence.

- `nix develop --command make audit`: audit the generated functions with `lake -d audit build --wfail`
  and compare the results with the table above. Run it after a change to one of the functions
  or its theorems, and update the table and the totals with the results. CI runs it on every change.
- `nix develop --command make check`: build both backends, verify `lean/` and
  `.leanfran/rust/cache/` freshness, format, lint (Clippy and Ruff), check Lean
  proofs, run Rust unit/PBT/DST tests and protocol regressions, compare upstream
  acceptance and drive Emacs/Eglot and Neovim. After building the Lean proofs,
  leankeel checks `lean/LeanRustGen`, `audit/Audit`, and
  `native/Leansail{Completion,Symbols,Trace,Highlight}.lean` using the
  six deny rules in `leankeel.toml`. The policy in `native/leankeel.toml`
  allows unsafe declarations for `native/Main.lean` and `native/LeansailIndex.lean`,
  which define the backend entry point and compacted-region index loader.
  Set `CHECK_JOBS` to change how many checks run concurrently (default: 4). Add a
  check to `CONCURRENT_CHECKS` in the `Makefile`, or to `DEADLINE_CHECKS` when it
  fails on a busy machine because of a short deadline.
- `nix build`: build the packaged host and native backend.
- `nix develop --command make check-protocol`: check a real LSP session with lsp-touchstone.

## Release

Maintainers can publish a patch release from `master` with the following command.
Use `minor` or `major` for a larger version bump.

```sh
gh workflow run release.yml --repo conao3/rust-leansail --ref master -f version_bump=patch
```

The workflow requires a successful CI run on the released commit. `Cargo.toml` holds the
version, and `flake.nix` reads it from there.
