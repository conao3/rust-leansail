# Acceptance testing

`nix develop --command make check` sends the same documents, capabilities and requests to `lean --server` from Lean 4.35.0 and to Leansail, and compares the 59 entries below. `make check-acceptance` runs only this comparison and the fault checks. CI runs both as part of `make check`.

## Scope of the comparison

All 34 ordinary requests, 10 client notifications, 3 server-to-client requests, 2 server notifications and 10 Widget RPC calls match. No entry is excluded. At run time, the test also checks the method list in `tests/protocol.json` against `ProtocolOverview.lean` from the pinned toolchain.

The test compares the bodies of ordinary responses, including array order. Opaque references in Widget RPC are replaced by serial numbers so that the same reference always gets the same number. After obtaining a reference, the test fetches the popup, the go-to location, the message conversion and the lazy trace, and it checks the error returned once the reference is released. The value of `sessionId` differs per process, so the test compares a successful connection and calls on that session. `tests/fixtures/Protocol.lean` provides references to `MessageData` and a lazy trace, a widget source and a lazy code action.

Server-to-client requests are compared as a set of bodies without request and registration IDs, and the client answers each request with its original ID. The client declares dynamic registration of file watching and refresh of semantic tokens and inlay hints. The 5 cases in `tests/capabilities.py` cover missing, `false`, wrongly typed, partial and full support.

Diagnostics are compared at the final version, and file progress by the completion notification per document and version. Notification counts, arrival order and progress ranges during analysis depend on timing, so they are left out. Saving and file watching use a real import from another document: the test notifies while the import closure registers asynchronously and compares the diagnostics that reach the dependent document.

`target/conformance.json` holds the result per entry and `target/recovery.json` the fault results. The full traffic is saved in the same directory. The comparison covers this fixture and these operations. Every parameter of each method and every operation of a real editor need separate evaluation.

## Results per entry

| Method | Result | What is compared |
|---|---|---|
| `$/cancelRequest` | match | `-32800` after an explicit cancellation, and hover on the latest document |
| `initialize` | match | response body |
| `initialized` | match | requests succeed after initialization |
| `shutdown` | match | response body |
| `exit` | match | exit code 0 after shutdown |
| `client/registerCapability` | match | method and registerOptions of the registration, and the reply with the original ID |
| `textDocument/didOpen` | match | goal and diagnostics of the opened document |
| `textDocument/didClose` | match | `-32801` after close |
| `textDocument/didChange` | match | diagnostics of version 2 and the rebuilt highlight |
| `textDocument/didSave` | match | diagnostic reporting a stale import in the dependent document |
| `workspace/didChangeWatchedFiles` | match | diagnostic reporting a stale import in the dependent document |
| `textDocument/publishDiagnostics` | match | body, range, severity and version of the final diagnostics |
| `$/lean/fileProgress` | match | completion notification per document and version. The fault tests also check the fatal notification of a crash |
| `textDocument/completion` | match | response body |
| `completionItem/resolve` | match | response body |
| `textDocument/codeAction` | match | response body |
| `codeAction/resolve` | match | response body |
| `textDocument/signatureHelp` | match | response body |
| `textDocument/hover` | match | response body |
| `textDocument/documentHighlight` | match | response body |
| `textDocument/documentSymbol` | match | response body |
| `textDocument/foldingRange` | match | response body |
| `textDocument/documentColor` | match | response body |
| `textDocument/semanticTokens/range` | match | response body |
| `textDocument/semanticTokens/full` | match | response body |
| `workspace/semanticTokens/refresh` | match | set of request methods and params, and the reply |
| `textDocument/inlayHint` | match | response body |
| `workspace/inlayHint/refresh` | match | set of request methods and params, and the reply |
| `textDocument/definition` | match | response body |
| `textDocument/declaration` | match | response body |
| `textDocument/typeDefinition` | match | response body |
| `textDocument/references` | match | response body |
| `textDocument/prepareCallHierarchy` | match | response body |
| `callHierarchy/incomingCalls` | match | response body |
| `callHierarchy/outgoingCalls` | match | response body |
| `$/lean/prepareModuleHierarchy` | match | response body |
| `$/lean/moduleHierarchy/imports` | match | response body |
| `$/lean/moduleHierarchy/importedBy` | match | response body |
| `textDocument/prepareRename` | match | response body |
| `textDocument/rename` | match | response body |
| `workspace/symbol` | match | response body |
| `$/lean/plainGoal` | match | response body |
| `$/lean/plainTermGoal` | match | response body |
| `textDocument/waitForDiagnostics` | match | response body |
| `$/lean/waitForILeans` | match | response body |
| `$/lean/rpc/connect` | match | a sessionId is returned and RPC succeeds on that session |
| `$/lean/rpc/release` | match | error body of an RPC call that uses a released reference |
| `$/lean/rpc/keepAlive` | match | RPC with the same reference still succeeds after the notification |
| `$/lean/rpc/call` | match | 10 built-in Widget RPC calls and round trips of references |
| `Lean.Widget.getInteractiveDiagnostics` | match | response body (normalized reference IDs) |
| `Lean.Widget.getInteractiveGoals` | match | response body (normalized reference IDs) |
| `Lean.Widget.getInteractiveTermGoal` | match | response body (normalized reference IDs) |
| `Lean.Widget.getWidgets` | match | response body (normalized reference IDs) |
| `Lean.Widget.InteractiveDiagnostics.infoToInteractive` | match | response body (normalized reference IDs) |
| `Lean.Widget.getGoToLocation` | match | response body (normalized reference IDs) |
| `Lean.Widget.lazyTraceChildrenToInteractive` | match | response body (normalized reference IDs) |
| `Lean.Widget.highlightMatches` | match | response body (normalized reference IDs) |
| `Lean.Widget.getWidgetSource` | match | response body (normalized reference IDs) |
| `Lean.Widget.InteractiveDiagnostics.msgToInteractive` | match | response body (normalized reference IDs) |

## Cancellation and faults

`tests/conformance.py` sends `$/cancelRequest` for a hover that waits for analysis and checks `-32800`. It invalidates another waiting request with an edit and checks that Leansail returns `-32801`, that the latest hover returns `current : Bool`, and that no successful response arrives for the withdrawn request.

Upstream Lean 4.35.0 may return `null` for a hover invalidated by an edit. Leansail compares the document identifier recorded when it accepted the request with the current one, and answers an invalidated request with `-32801`. Explicit cancellation and the hover on the latest version are compared with upstream, and requests invalidated by an edit use Leansail's own error condition.

`tests/recovery.py` kills real FileWorker and Watchdog processes with SIGKILL and checks 5 Leansail fault cases (`worker_idle`, `worker_pending`, `worker_inflight_race`, `watchdog_idle` and `watchdog_pending`) plus an upstream-only baseline (`upstream_worker`). For FileWorker faults, it checks the fatal file progress, `-32902` for requests on the crashed worker, the start of a worker with another PID, and that the version and contents after full and incremental edits are kept. Besides the idle case (`worker_idle`) and the pending case (`worker_pending`), it runs a race (`worker_inflight_race`) in which the next request precedes the fatal notification: an immediate empty `didChange` restores the worker without a stall. The upstream-only session checks that an ordinary request stays pending and is answered after a `didChange`.

For Watchdog faults (`watchdog_idle` and `watchdog_pending`), the host sends `window/showMessage` with the cause of the disconnect, answers pending requests with `-32603` in FIFO order and exits with code 255. The client rebuilds the session by restarting the whole language server.

To reproduce only the upstream behavior:

```bash
nix develop --command python3 tests/conformance.py --upstream-only --output target/upstream-stale.json
nix develop --command python3 tests/recovery.py --upstream-only --output target/upstream-worker.json
```

The 12 Lean theorems in `src/recovery.rs` check that cancelled and stale responses are rejected and when a response is forwarded (3 for `responseDecision`), that restarting a worker requires a crash, an open document and a request (3 for `restartWorker`), that a fatal notification for an old version is ignored, an idle crash is recorded, and a pending request causes an immediate restart only under its conditions (4 for `fatalDecision`), and when a notification records or forgets a document version (2 for `documentAction`). The Rust unit tests of the module and the in-process DST scenarios in `src/dst/` cover numeric IDs (including `i64::MIN` and `u64::MAX`) and string IDs, the FIFO order of failures, IDs of server-to-client requests, isolation from other documents, closing and reopening, fatal progress for an old version, non-integer `version` values, empty change notifications and interleavings of concurrent events.
