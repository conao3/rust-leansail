# Architecture

```mermaid
flowchart LR
    Editor <-->|LSP| Host[Rust host]
    Rules[Lean lifecycle rules] -->|leanfran generation| Host
    Host <-->|LSP| Backend[Native Lean watchdog]
    Backend <--> A[Lean worker A]
    Backend <--> B[Lean worker B]
```

## Implemented boundary

The Rust host limits LSP headers to 64 KiB and bodies to 64 MiB. A frame
must have one decimal `Content-Length` header and CRLF line endings. The body
buffer grows with bytes actually read. A malformed or truncated frame ends
the session because the next frame boundary cannot be trusted. A complete
frame with malformed JSON or an invalid JSON-RPC envelope receives an error
without advancing the lifecycle or registering a request. The envelope requires
`params` to be an object, an array or null when present, and an error response to
have an integer `code` and a string `message`. A malformed backend message before
exit is treated as a backend disconnect.

The host looks for the backend in `--backend`, `LEANSAIL_BACKEND`, the directory of
the `leansail` executable and `PATH`, in this order. It reads the nearest
`lean-toolchain` at or above the `rootUri` of `initialize`. When that file names
another Lean version, the host sends one `window/showMessage` warning after the
successful `initialize` response and continues the session.

Valid messages not rewritten by the host retain their original body. A
bounded event channel carries complete frames from the two readers. A
separate writer drains a bounded 256 MiB write queue to backend stdin without
blocking the event loop, disconnecting cleanly with a diagnostic cause on queue
overflow.

On client EOF or accepted exit, the host suppresses further client stdout writes,
drains queued backend input and closes the pipe. A single shutdown deadline covers
output draining and waiting for the backend process. It defaults to five seconds
and is configurable with the server's `--shutdown-timeout-ms` option. Before
reaping the backend leader (both on normal exit and when the deadline expires),
the host sends `SIGKILL` to the backend process group so surviving FileWorker
processes cannot outlive the session. Linux also sets a parent-death signal on
the backend. Native Lean still manages per-file workers during the session.

The host sends the original exit frame before closing backend stdin. Lean
4.35.0 may wait for EOF after receiving an exit notification with empty-object
params (Eglot uses this form).

Lifecycle transitions come from the embedded Lean model. It determines whether
initialization, ordinary client requests, shutdown and exit are accepted.
Rust associates initialize and shutdown responses with their request IDs and
applies the generated transitions. Unrelated responses cannot advance the gate.
Client request IDs must be unique while in flight and can be reused once the
backend replies. Backend requests with colliding IDs are a separate direction
and do not complete client requests. While shutdown is pending, the host
records cancel notifications for ordinary requests but lets the lifecycle gate
decide which notifications to forward. The backend's initialize and shutdown
replies remain authoritative for lifecycle transitions.

The host checks requests from the server against the capabilities received in `initialize`. The Lean definitions in `src/capabilities.rs` decide the capability path of each refresh request, whether dynamic registration of file watching is accepted, and whether a request is forwarded, answered by the host or rejected. Rust reads the JSON, combines the decisions for all registration entries and answers the backend with the ID of the original request. The host answers a refresh with `null` and rejects an unsupported dynamic registration with `-32601`. Supported requests, ordinary responses, notifications, Lean extensions and widget RPC are forwarded as the original frames.

Malformed registration arrays or entries missing a string ID or method
receive Invalid Params (`-32602`). Well-formed registration requests still
go through the Lean capability rules.

The capability theorems check that forwarding a refresh requires declared support, that an unsupported refresh is answered by the host, that registering a watcher requires dynamic registration support, when a registration is allowed or rejected, and that unrelated requests are forwarded. JSON parsing, the transport and the backend itself are outside the proofs. Rust unit tests and communication tests that start the host check them.

The model proves that ordinary requests require the running phase, that exit is
accepted from every phase, that the exited state is terminal, and that entry to
the running phase has an allowed predecessor. It also defines which notifications
and client responses each phase accepts, the event that completes a pending
initialize or shutdown request, and the error for a rejected request: a request
before initialization completes receives `-32002` (server not initialized), while a
repeated `initialize` and any request after shutdown receive `-32600` (invalid
request). The host drops a lifecycle reply that the model rejects. These are properties of this state
machine, not a proof of the entire server or the LSP specification.

The Lean backend builds a highlight index from the completed snapshot stream, and each worker keeps one entry for its URI and document version. Module names are read directly from the import array. The 4 theorems in `native/LeansailHighlight.lean` check that the direct lookup, the identifiers, the collection of references and the final index equal the upstream implementation. Highlights during analysis and highlights specific to syntax use the upstream handler.

For `semanticTokens/full`, each worker keeps one serialized body of a completed response. It is reused when the URI and version match, and an edit advances the generation and discards it. On completion, the generation at the start of the request is compared as well, so an old computation cannot register its result after an edit. Partial responses, refresh and the order of the upstream stateful handler are preserved. Cancellation is checked both on a cache hit and when a build completes.

All of this stays inside native Lean. The Rust host uses its existing rules generated by leanfran. [Mathlib measurements](mathlib-benchmark.md) describes the performance comparison and the profiling steps.

`native/LeansailCompletion.lean` keeps one search result per worker for the header declarations in identifier completion. The key consists of the module name, the current namespace, simple `open` declarations with their explicit exclusions, the identifier to complete and whether it ends in a dot. When the table of header declarations and the key are equal, it reuses the array of declaration names and display names that was built in the same traversal order as upstream. `PreparedHeader` holds the equality with recomputation, and `reuseHeaderMatches_eq` checks both the pointer identity test and the array equality test.

Local declarations, local variables, aliases, explicit `open` declarations, keywords and namespaces are computed from the environment of each request. Header candidates also take their kind and tags from the upstream table and carry the current URI, position and completion info number. Counts and order, the choice of the preferred completion info, the removal of duplicates, `isIncomplete` and fast JSON serialization follow the upstream rules. The upstream `completionItem/resolve` renders types and documentation. Lean theorems check that the cache is equivalent, and communication tests check that all candidates and their resolved contents match upstream.

## Request versions and fault recovery

`src/recovery.rs` records the integer version of each open document and an internal identifier that advances on every open and change. Pending requests are managed with a normalized ID key and a counter per document revision, and each request keeps the identifier from when it was accepted, which also tells apart a document reopened after closing. The Lean `documentAction` decides whether a notification records a version, forgets the document or changes nothing: a version is recorded only for an integer version, and a change also needs at least one content change. When a reply arrives, the Lean `responseDecision` returns `-32800` (`Request was cancelled`) for an explicitly cancelled request and `-32801` (`Document changed`) for a request whose document changed. This covers every request that names a document, including `completionItem/resolve` and `codeAction/resolve`: their data comes from an earlier response, so a result for the old version may carry stale edits. Rust interprets and records the URI and ID in the JSON, and Lean defines how cancellation and version matching decide the reply.

On a fatal `$/lean/fileProgress`, the host calls the Lean `fatalDecision`. It ignores a notification for an old version or a closed document. If a request for the current version is already pending, it immediately sends a `didChange` that inserts an empty string at the same version to restart the FileWorker, which resolves the `worker_inflight_race` race. For a crash while idle, it marks the document as crashed, and the next request calls the Lean `restartWorker`. When the document has crashed and is open and a request arrives, the host sends the empty `didChange` for the same version and then the original request. The Watchdog restarts the FileWorker from the document it holds. `src/recovery.rs` has 12 theorems: 3 for `responseDecision`, 3 for `restartWorker`, 4 for `fatalDecision` and 2 for `documentAction`. Rust operates the processes and delivers the messages.

If the Watchdog connection ends before `exit`, the host answers pending requests with `-32603` and the cause of the disconnect in FIFO order, sends an error through `window/showMessage` and exits with code 255. The client restarts the whole language server and opens the documents again. This boundary rebuilds the state inside the Watchdog, including its index, pending requests and RPC sessions, per session.

Lean.Server looks up standard library sources relative to the executable. `.lake/build/src/lean` of the development backend and `src/lean` of the Nix backend refer to the sources of the same toolchain. They are used together with the project's `LEAN_SRC_PATH` supplied by `lake env`. Type definitions, the module hierarchy and Widget go-to locations use the same search path.

## Using leanfran

Use leanfran actively for deterministic rules that benefit from an executable
specification shared by Lean and Rust: lifecycle transitions, document version
acceptance, stale-request decisions, cancellation state and scheduling policy.
Add each policy when the host actually needs it, together with the relevant
invariants and behavior tests. Keep OS I/O, threads and process control in Rust.

The generated runtime and native Lean each own their objects. The host and the backend exchange LSP frames, and the index helper process exchanges JSON with paths and hashes. Interpreting and owning native Lean objects is the job of native Lean. leanfran Tasks run synchronously, so the host uses Rust threads for concurrency and calls generated pure functions on the forwarding path.

## Project index

`native/LeansailIndex.lean` builds the Watchdog's reference index from `.ilean` files asynchronously and saves it in a Lean compacted region. Saving runs in a separate task from index readiness. The next session loads the validated region and gives priority to the references of unsaved documents reported by the workers, following the upstream rules. The region stays loaded while the Watchdog lives. File change notifications, reference requests and the start and recovery of workers use the upstream Watchdog.

`workspace/symbol` prepares the display names and UTF-16 ranges of the definitions of each module and saves them in the persistent region with the reference index. References of unsaved documents take priority through the upstream `allRefs`, and candidates are enumerated in its module and definition order. The upstream fuzzy match, the ordering of ties by name length and the selection of the first 1,000 sorted results apply. Position objects are built only for the selected candidates.

`PreparedModule` in `native/LeansailSymbols.lean` holds the original immutable references and a proof that the prepared definitions equal recomputation. `withPtrEq` detects the same reference object, and for other references the definition arrays are compared for equality. `reuseDefinitions_eq` checks that both cases equal recomputation. Index changes from edits, closing and file watching appear in the references received by each request, and the cache keeps only the modules in that request. The event loop of the native Watchdog dispatches this request to its own handler, and calls upstream functions for other requests, notifications and worker management.

The Rust `index-cache` helper process builds the key from the paths and SHA-256 of all `.ilean` files, the toolchain, the SHA-256 of the host and backend, the Lake manifest, the ordered module and source search paths, the working directory and the format version. It checks `--parent-pid` and, on Linux, uses the parent-death signal. A save creates directories with mode `0700`, checks the key, and renames the payload and metadata atomically from temporary files. A load checks that entries are not symbolic links, that the effective user owns them, that group and others cannot write to them, and that the hash of the payload matches. The payload hash is the SHA-256 of the SHA-256 digests of its 8 MiB chunks. The helper computes these digests and the hashes of the `.ilean` files on all CPUs. A lookup miss does not create an empty key directory. The Lean definition and 5 theorems in `src/index_cache.rs` require matching input hash, version, toolchain and payload hash for a valid cache, and accept a cache when all of them match. Rust calls the string and integer comparison generated by leanfran. Hashing, file operations and saving and loading the compacted region are outside the proofs; checks for changed contents and corruption and comparisons of real LSP sessions cover them.

Each input key is one generation, and its metadata records the working directory. After a save, the helper keeps the generation it saved and the newest others of the same working directory, 3 in total by default, and removes the rest. `LEANSAIL_INDEX_CACHE_GENERATIONS` changes the number. Only key directories that pass the ownership and permission checks and record the same working directory are removed. Commits take turns through a lock file. A failure to remove a generation is reported on stderr and does not fail the save, and a session that finds its generation removed builds the index from `.ilean` files. A session that ends while saving leaves its temporary snapshot behind. Preparing a later save removes such a file when it is at least one hour old and its session is gone.

The cache is stored in `$XDG_CACHE_HOME/leansail/index/` when `XDG_CACHE_HOME` is a non-empty absolute path, and in `$HOME/.cache/leansail/index/` otherwise. A non-empty `LEANSAIL_INDEX_CACHE_DIR` overrides it. I/O errors while checking or saving the cache are reported on stderr, and the index is still built from `.ilean` files. A backend started on its own also uses `.ilean` files. Analysis state and highlight indexes are kept per worker for each document version. Further work moves to Rust only when a measurement shows that it is slow.

When `LEANSAIL_TRACE` names a non-empty output prefix, the host and the backend record monotonic timestamps in JSONL files per PID. If a write fails, tracing in that process prints one warning on stderr and stops, and the session continues. For staged measurements, `tests/mathlib_trace.py` builds a backend that adds measurement points to the Watchdog and FileWorker of the pinned toolchain. It checks the hash of the upstream sources and that each replacement is unique. `no-cache` and `no-index` are comparison conditions of this measurement backend only.
