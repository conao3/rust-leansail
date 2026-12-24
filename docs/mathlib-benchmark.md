# Mathlib measurements

`make bench-mathlib` opens real Mathlib files and measures LSP requests, analysis after edits and RSS per process. The ordinary `make check` and CI compare features on small documents. The Mathlib dependency and the results are created in `target/`.

## Comparison with upstream

For `IntegralEqImproper.lean`, the median ratios to upstream are 5.72 for the first highlight, 727.37 for repeated highlight, 18.85 for repeated semantic tokens, 4.58 for repeated completion and 9.73 for repeated workspace/symbol. Hover is 0.94 and plainGoal 0.92. The tables show the time of each request.

The official `lean --server` is compared with the release host and native backend of `2fc5678` on master in paired runs. The server implementation is the same as in `f618e81`. Both configurations use the official Lean 4.35.0 (git hash `eb6cafb7290e8bd5f2937522d8d804f58f02bafc`) and the Lake workspace of the same Mathlib v4.35.0 (`56a005855ea17e0b0958f73ec801ae140b0a1679`). The backend is built from the sources in `native/` with that official toolchain.

The measurement host is helios (Intel Core i5-8400, 6 cores). Repetitions alternate between upstream first and Leansail first. The OS file cache is kept, and a run is accepted when the external CPU load is at most 0.75 cores both in the 2 seconds before the start and over the whole session. Runs skipped before the start, runs rejected for load after completion and interrupted runs are recorded separately.

The 3 documents are opened in order, and requests are measured after every `waitForDiagnostics` and the `$/lean/waitForILeans` of the project and of each document finish. All 3 documents stay open during the requests. Highlight is the first request to each document, so its first run after analysis is summarized separately. For the other repeated requests, the samples are also the 10 runs after the first request. The workspace/symbol query is `aecover_ball`, and each session runs the same search once per document.

The time from startup to the first non-empty diagnostics uses the first document (`IntegralEqImproper.lean`). Index readiness is measured from startup to the response to `$/lean/waitForILeans {}` in separate sessions that open no document. The Lean 4.35.0 Watchdog stops processing requests while it waits for this one, so it is evaluated apart from the diagnostics time.

Leansail creates its own persistent index, and every completed run of the comparison is checked for a cache hit. The single initial creation took 32427.254 ms from startup until the index was searchable and 60619.046 ms until it was saved, with an external CPU load of 0.302 cores (accepted: true). The initial creation has 1 accepted run, 0 rejected for load, 28 skipped before the start and 0 interrupted. It is reported as this one sample.

Values are median / p95. Times are in ms and PSS in MiB. Ratios are upstream / Leansail, computed separately for the median and p95, and values above 1 mean that Leansail is faster or smaller. First requests and session metrics have 5 samples each, and repeated requests have 50 samples per document and request. The p95 is the nearest rank in the raw samples, so the p95 of 5 samples is the maximum. The distributions include repetitions within a session; each configuration has 5 independent sessions.

PSS is the sum over all child processes at the same moment (Watchdog and 3 workers for upstream; the same plus the Rust host for Leansail). The moment right after analysis and index preparation is separate from the moment after all requests. The JSON also holds the time series at 100 ms intervals and the values per process.

For all completed runs over the 3 documents and 8 requests, the 3,432 bodies of first and repeated responses match upstream. The comparison uses the SHA-256 of the JSON with object keys sorted and array order kept. The completionItem/resolve of `twice` matches as well. Diagnostics notifications match once the order of 2 warnings and 1 information message in Tactic.lean is normalized. Additional receive logs confirm both array orders and their hashes, and the JSON keeps representative bodies. `target/*.responses.json` holds representative bodies per configuration and repetition, and [mathlib-upstream-comparison.json](mathlib-upstream-comparison.json) holds the compared hashes, samples, acceptance decisions and fingerprints of the executables and sources.

![Ratio of request times to upstream for 3 documents](mathlib-upstream-comparison.svg)

The chart shows the ratios of each document on the same logarithmic axis, with separate marks for the median and p95. The reference line is at 1.

### IntegralEqImproper.lean

| Item | Upstream median / p95 | Leansail median / p95 | Ratio median / p95 |
| --- | ---: | ---: | ---: |
| Highlight, first | 673.635 / 794.671 | 117.852 / 121.331 | 5.72 / 6.55 |
| Highlight, repeated | 672.346 / 694.872 | 0.924 / 1.094 | 727.37 / 634.90 |
| Semantic tokens, repeated | 74.716 / 81.904 | 3.963 / 9.207 | 18.85 / 8.90 |
| Completion, repeated | 322.236 / 360.081 | 70.428 / 97.846 | 4.58 / 3.68 |
| workspace/symbol, repeated | 850.690 / 871.502 | 87.456 / 89.395 | 9.73 / 9.75 |
| References, repeated | 20.872 / 23.427 | 13.106 / 14.219 | 1.59 / 1.65 |
| Definition, repeated | 21.493 / 22.622 | 13.333 / 14.388 | 1.61 / 1.57 |
| hover, repeated | 1.364 / 1.713 | 1.445 / 1.564 | 0.94 / 1.10 |
| plainGoal, repeated | 1.446 / 1.751 | 1.573 / 2.135 | 0.92 / 0.82 |

### FiniteDimension.lean

| Item | Upstream median / p95 | Leansail median / p95 | Ratio median / p95 |
| --- | ---: | ---: | ---: |
| Highlight, first | 294.766 / 312.369 | 65.228 / 65.880 | 4.52 / 4.74 |
| Highlight, repeated | 288.780 / 296.347 | 0.694 / 0.842 | 416.04 / 351.85 |
| Semantic tokens, repeated | 38.285 / 45.192 | 1.736 / 2.003 | 22.05 / 22.56 |
| Completion, repeated | 283.781 / 402.643 | 59.541 / 82.585 | 4.77 / 4.88 |
| workspace/symbol, repeated | 844.978 / 876.922 | 88.049 / 91.592 | 9.60 / 9.57 |
| References, repeated | 19.186 / 21.116 | 12.610 / 13.252 | 1.52 / 1.59 |
| Definition, repeated | 20.259 / 21.380 | 13.614 / 14.324 | 1.49 / 1.49 |
| hover, repeated | 1.491 / 6.844 | 1.495 / 1.660 | 1.00 / 4.12 |
| plainGoal, repeated | 3.490 / 4.004 | 4.009 / 4.165 | 0.87 / 0.96 |

### Tactic.lean

| Item | Upstream median / p95 | Leansail median / p95 | Ratio median / p95 |
| --- | ---: | ---: | ---: |
| Highlight, first | 2.936 / 9.129 | 1.454 / 1.520 | 2.02 / 6.00 |
| Highlight, repeated | 1.993 / 3.285 | 0.396 / 0.636 | 5.03 / 5.16 |
| Semantic tokens, repeated | 3.101 / 4.046 | 0.963 / 1.613 | 3.22 / 2.51 |
| Completion, repeated | 262.081 / 355.528 | 68.030 / 91.967 | 3.85 / 3.87 |
| workspace/symbol, repeated | 846.395 / 871.173 | 88.022 / 91.333 | 9.62 / 9.54 |
| References, repeated | 19.093 / 21.914 | 12.484 / 13.176 | 1.53 / 1.66 |
| Definition, repeated | 19.667 / 25.430 | 13.502 / 14.825 | 1.46 / 1.72 |
| hover, repeated | 1.205 / 2.719 | 1.216 / 1.407 | 0.99 / 1.93 |
| plainGoal, repeated | 1.086 / 1.219 | 1.248 / 1.477 | 0.87 / 0.83 |

### Startup and PSS of 3 documents

| Item | Upstream median / p95 | Leansail median / p95 | Ratio median / p95 |
| --- | ---: | ---: | ---: |
| Startup to first non-empty diagnostics | 6884.395 / 10684.064 | 7015.356 / 7273.548 | 0.98 / 1.47 |
| Startup to project index ready | 21418.880 / 21545.757 | 5519.296 / 5563.834 | 3.88 / 3.87 |
| Total PSS right after analyzing 3 documents | 3596.155 / 3604.026 | 2526.203 / 2528.910 | 1.42 / 1.43 |
| Total PSS after requests on 3 documents | 3767.910 / 3781.936 | 3126.693 / 3139.848 | 1.21 / 1.20 |

| Measurement | Configuration | Accepted | Rejected for load | Skipped before start | Interrupted |
| --- | --- | ---: | ---: | ---: | ---: |
| 3 documents | Upstream | 5 | 3 | 3 | 0 |
| index only | Upstream | 5 | 1 | 0 | 0 |
| 3 documents | Leansail | 5 | 0 | 0 | 0 |
| index only | Leansail | 5 | 0 | 0 | 0 |

### Reproducing the comparison with upstream

Use the Linux development environment. Prepare the official toolchain and Mathlib as described in "Reproduction steps". Use a new `index_cache_dir` for the initial creation.

```bash
toolchain_prefix="$(nix shell nixpkgs#elan --command elan run leanprover/lean4:v4.35.0 lean --print-prefix)"
index_cache_dir="$PWD/target/upstream-comparison-cache"
nix develop --command cargo build --release -j 4
nix develop --command bash -c '
  export PATH="$1/bin:$PATH" LEAN_SYSROOT="$1"
  python3 -c '\''import sys; sys.path.insert(0, "tests"); from mathlib import build_backend; print(build_backend())'\''
' bash "$toolchain_prefix"
backend="$PWD/target/mathlib-backend/.lake/build/bin/leansail-backend"
nix develop --command python3 tests/mathlib_index_prime.py \
  --toolchain "$toolchain_prefix" --backend "$backend" \
  --server leansail --index-cache-dir "$index_cache_dir" \
  --samples 1 --repetitions 1 --wait-idle \
  --output target/upstream-comparison-prime.json
for scenario in documents index; do
  extra=()
  if [ "$scenario" = index ]; then extra=(--startup-only); fi
  nix develop --command make bench-mathlib-upstream \
    BENCH_ARGS="--toolchain $toolchain_prefix --backend $backend --index-cache-dir $index_cache_dir --require-cache-hit --server upstream --server leansail --samples 10 --repetitions 5 --edits 2 --wait-idle --resume ${extra[*]} --output target/upstream-comparison-$scenario.json"
done
nix develop --command python3 tests/mathlib_diagnostics.py \
  --toolchain "$toolchain_prefix" --backend "$backend" \
  --index-cache-dir "$index_cache_dir" --server upstream --server leansail \
  --samples 1 --repetitions 1 --edits 2 --wait-idle \
  --output target/upstream-comparison-diagnostics.json
nix develop --command python3 tests/mathlib_upstream_report.py \
  target/upstream-comparison-documents.json \
  --index target/upstream-comparison-index.json \
  --prime target/upstream-comparison-prime.json \
  --diagnostics-reference target/upstream-comparison-diagnostics.json \
  --output docs/mathlib-upstream-comparison.json \
  --markdown target/upstream-comparison-tables.md \
  --chart docs/mathlib-upstream-comparison.svg
```

The report checks that each configuration has at least 5 accepted sessions, that the document and index measurements share the same host and backend binaries, machine and toolchain, that all responses match, and that every Leansail session hit the cache. `--resume` reuses accepted runs and fills in the missing ones, keeping the records of runs skipped or rejected for load.

## Reproduction steps

Use Linux and the official Lean 4.35.0 toolchain. Mathlib is pinned to commit `56a005855ea17e0b0958f73ec801ae140b0a1679` of v4.35.0. The compared `lean --server` and native backend use the compiler, runtime and standard library of the same toolchain, and the host is a release build.

```bash
nix shell nixpkgs#elan --command elan toolchain install leanprover/lean4:v4.35.0
toolchain_prefix="$(nix shell nixpkgs#elan --command elan run leanprover/lean4:v4.35.0 lean --print-prefix)"
nix develop --command make bench-mathlib \
  BENCH_ARGS="--prepare --toolchain $toolchain_prefix --samples 10 --repetitions 5 --edits 2 --wait-idle --output target/mathlib-results.json"
```

`--prepare` creates a small Lake project and adds the pinned Mathlib as a dependency. It fetches all of Mathlib and its dependencies with `lake exe cache get` from [Mathlib's cache command](https://github.com/leanprover-community/mathlib4/blob/v4.35.0/Cache/README.md), checks the import and finishes `lake setup-file` for each target. `--prepare-only` stops there. Later runs omit `--prepare` and reuse the same workspace. The measurement environment takes about 7.3 GiB, and the project and its dependencies have 9,049 `.ilean` files.

Lean 4.35.0 from Nix has an empty git hash and bundles leantar 0.1.19. The official toolchain has the git hash `eb6cafb7290e8bd5f2937522d8d804f58f02bafc` and leantar 0.1.20, so it can use the official Mathlib cache. The scripts check the git hash of the compiler. `--toolchain` applies to fetching the cache, preparing Lake, building the backend and running both servers. The ordinary Nix package is verified with `nix build`.

The native backend sources are copied from `native/` to `target/mathlib-backend/` and built there. `--backend` selects a saved backend to compare. When saving an earlier backend, also create a symlink to the sources of the same toolchain at `../src/lean` relative to the executable.

## Scenarios

| Target | Size | Reason for the choice |
| --- | ---: | --- |
| [IntegralEqImproper.lean](https://github.com/leanprover-community/mathlib4/blob/56a005855ea17e0b0958f73ec801ae140b0a1679/Mathlib/MeasureTheory/Integral/IntegralEqImproper.lean) | 77,968 bytes, 4 direct imports | The largest source in this version of Mathlib. Its integral proofs are elaborated again. |
| [FiniteDimension.lean](https://github.com/leanprover-community/mathlib4/blob/56a005855ea17e0b0958f73ec801ae140b0a1679/Mathlib/Topology/Algebra/Module/FiniteDimension.lean) | 40,074 bytes, 14 direct imports | Has many imports and real proofs. |
| [Tactic.lean](https://github.com/leanprover-community/mathlib4/blob/56a005855ea17e0b0958f73ec801ae140b0a1679/Mathlib/Tactic.lean) | 18,296 bytes, 397 direct imports | Imports many tactics. |

The 3 documents are opened in order and stay open to the end. The test reads the Mathlib sources on disk unchanged and sends unsaved documents with a small definition `twice`, a proof and a `#check` appended. Hover, definition, references, highlight and completion are measured on this shared identifier, and plainGoal at its proof. Semantic tokens cover the whole Mathlib source. The number of references found depends on the open documents and on the `.ilean` files that load asynchronously.

The time from `didOpen` to the first non-empty `publishDiagnostics` and the time to the `waitForDiagnostics` response are measured separately. The time from startup covers the diagnostics of the first document. The time of the initialize response is saved as well. Each request records its first run and the following `--samples` runs.

Edits are incremental notifications with UTF-16 ranges that alternately insert and delete one space. `tail` edits the proof appended at the end, and `early` edits right after the first `by` in the real source. For `Tactic.lean`, `early` is right after the real source. Each edit is measured until `waitForDiagnostics` finishes, and positions and samples are saved in the JSON.

## Aggregation and load

Each repetition starts a new server and alternates the order. The OS file cache is kept. First and repeated requests, and the first and additional documents, are compared separately. The median and p95 come from the original samples, and the p95 uses the nearest rank.

Linux `/proc` is read every 100 ms to tell apart the host, Watchdog, FileWorker and Lake setup processes. The maximum RSS per process and the maximum of the RSS summed at one moment are saved. RSS counts shared pages in every process, so the sum differs from the physical memory in use.

The CPU use of other processes is checked in the 2 seconds before the start and during the session. The default limit is 0.75 cores. A run above the limit is saved with `accepted: false`, and `--resume` measures it again while reusing successful runs. Profiled runs are kept apart from the ordinary performance tables.

`--wait-idle` retries automatically after a run is skipped or rejected for load. `--retry-delay` sets the interval (30 seconds by default), and `--max-attempts` limits the attempts per condition and repetition (200 by default). A functional failure stops with an error. Runs skipped before the start are also saved per server in the JSON. When resuming, the script checks the machine, scenario, executable hashes, sample counts and load limit, and the report also rejects samples from different hosts.

`--before-backend` selects the saved backend from before an improvement. With `--server upstream --server before --server leansail`, the 3 conditions alternate in each repetition. Get the earlier sources with `git show 1fa2f5a:native/Main.lean` and `git show 1fa2f5a:native/lakefile.toml`, and run `lake build` with the same official toolchain. Point `../src/lean` of the executable at the sources of that toolchain. The result JSON contains the hashes of the saved executable and the one it is compared with.

The following command reproduces the 3 conditions. `toolchain_prefix` is the value from "Reproduction steps".

```bash
nix develop --command bash -c '
  set -euo pipefail
  export PATH="$1/bin:$PATH" LEAN_SYSROOT="$1"
  mkdir -p target/mathlib-before-backend
  git show 1fa2f5a:native/Main.lean > target/mathlib-before-backend/Main.lean
  git show 1fa2f5a:native/lakefile.toml > target/mathlib-before-backend/lakefile.toml
  lake -d target/mathlib-before-backend build
  mkdir -p target/mathlib-before-backend/.lake/build/src
  ln -sfn "$1/src/lean" target/mathlib-before-backend/.lake/build/src/lean
' bash "$toolchain_prefix"
nix develop --command make bench-mathlib \
  BENCH_ARGS="--prepare --toolchain $toolchain_prefix --before-backend target/mathlib-before-backend/.lake/build/bin/leansail-backend --server upstream --server before --server leansail --samples 10 --repetitions 5 --edits 2 --wait-idle --resume --output target/mathlib-remeasure.json"
```

## Completion

`textDocument/completion` reuses one search result per worker for imported constants (header declarations) inside native Lean. It compares the completion string, the current namespace, `open` declarations with their exclusions, the module name and whether the identifier ends in a dot, and keeps declaration names and display names in the upstream order. Local declarations, local variables, aliases, keywords and namespaces are computed from the environment of each request, and results carry the URI, position and completion info number. `reuseHeaderMatches_eq` checks that reusing a search result equals recomputation.

"Before" is `ddd558d` and "after" is [`9025a84`](https://github.com/conao3/rust-leansail/commit/9025a84715cd01400f838b4263506177f2399c97). Both use the official Lean 4.35.0, Mathlib v4.35.0 and the same release host on helios. After preparing the persistent index of both backends, 5 sessions each are accepted before and after for the normal measurement and for parallel analysis of 3 documents. The external CPU limit is 0.75 cores, averaged over the 2 seconds before the start and over the session. Processes of other sessions keep running; rejected and skipped runs are saved, and `--resume` fills in the missing ones. The [completion summary and all samples](https://github.com/conao3/rust-leansail/blob/master/docs/mathlib-completion-results.json) hold the SHA-256 of the executables, the acceptance decisions, the request times and the response hashes.

### Normal measurement

Values are median / p95 (ms). The first run after analysis has 5 samples per document, and repeated runs have 15. Each session separates the first run from the 3 that follow.

| Document | Before, first | After, first | Before, repeated | After, repeated |
| --- | ---: | ---: | ---: | ---: |
| IntegralEqImproper.lean | 981.382 / 1057.237 | 913.456 / 969.452 | 322.921 / 355.756 | 70.225 / 75.580 |
| FiniteDimension.lean | 969.839 / 1000.259 | 841.340 / 862.009 | 286.276 / 351.625 | 60.254 / 247.513 |
| Tactic.lean | 1058.549 / 1101.019 | 997.892 / 1030.294 | 265.261 / 291.478 | 72.636 / 84.768 |

### Parallel analysis

The same 3 documents stay open. Right after an edit at the end of the integral file, hover, completion and the end of diagnostics are requested. Two conditions alternate 3 times each: the 2 background documents are already analyzed, or they are being analyzed again. Each condition has 5 sessions and 15 samples, and values are the median / p95 (ms) from the edit notification to receiving the completion.

| Condition | Before | After |
| --- | ---: | ---: |
| background already analyzed | 350.612 / 411.427 | 83.902 / 141.368 |
| background analyzed again | 404.009 / 549.504 | 92.070 / 108.758 |

### Accepted and rejected runs

The normal and parallel measurements have all 5 runs before and after. Plain Lean also serves to check responses, and its speed samples fall short of 5 runs, so they are "not measured". The staged measurements run one normal and one parallel session each before and after, and are kept apart from the speed samples.

| Measurement | Configuration | Accepted | Rejected for load | Skipped before start | Interrupted | Status |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| normal | plain Lean (response check) | 3 | 1 | 11 | 0 | not measured |
| normal | Before | 5 | 0 | 7 | 0 | measured |
| normal | After | 5 | 3 | 10 | 0 | measured |
| parallel | plain Lean (response check) | 1 | 7 | 13 | 0 | not measured |
| parallel | Before | 5 | 0 | 13 | 0 | measured |
| parallel | After | 5 | 2 | 17 | 0 | measured |
| staged / normal | Before | 1 | 1 | 3 | 0 | measured |
| staged / normal | After | 1 | 0 | 0 | 0 | measured |
| staged / parallel | Before | 1 | 0 | 0 | 0 | measured |
| staged / parallel | After | 1 | 0 | 1 | 0 | measured |

### Breakdown by stage

The normal staged measurement has 9 repeated samples over the 3 documents, and each cell is the median elapsed time (ms). The measurement backend for "before" separates enumeration, matching and candidate construction with intermediate arrays. It runs different work from the normal measurement, which uses the original loop and cancellation checks, so judge the speedup from the normal tables. JSON is generated directly by the upstream `compressFast`, so building and serializing JSON are one stage.

| Stage | Before ms | After ms |
| --- | ---: | ---: |
| Wait for the syntax tree and InfoTree | 0.373 | 0.345 |
| Choose the preferred partition | 0.041 | 0.041 |
| Enumerate all constants | 18.036 | search result reused |
| Match namespaces, open and subsequences | 195.344 | search result reused |
| Look up the search result cache | not applicable | 0.021 |
| Get attributes and build candidates (headers only after) | 6.707 | 7.976 |
| Match local declarations and build candidates | included in the stage for all constants | 0.356 |
| Aliases | 0.510 | 0.535 |
| Keywords | 0.020 | 0.019 |
| Generate namespace candidates | 20.322 | 20.755 |
| Join candidate arrays | 0.125 | 0.127 |
| Remove duplicates | 1.932 | 1.934 |
| Generate and serialize JSON directly | 10.535 | 10.151 |
| Backend total | 248.006 | 42.375 |
| Transfer and client processing | 28.010 | 26.795 |
| Request round trip | 276.152 | 69.864 |

Waiting for the syntax tree and InfoTree includes waiting for elaboration and for the task to run. Transfer and client processing is the request round trip minus the time inside the backend for the same sample. It includes the Watchdog, the Rust host, the OS, JSON parsing in the client and the cost at the measurement boundaries. The median of each stage comes from a different sample, so the medians are not added up to a total.

In the first completion after analysis, preparing the table of header kinds and tags takes 637.568 / 659.405 ms, and the first name matching "after" takes 172.136 ms. Name matching is computed again when a key such as the completion string or `open` changes. The server performs subsequence matching, chooses the preferred partition of the completion info, removes duplicates and returns all candidates in the upstream enumeration order.

The upstream `completionItem/resolve` pretty-prints types and generates documentation. The table of kinds and tags built by the first completion is separate from showing types. Resolving `twice` has 1 sample per document, and values are medians (ms).

| Resolve stage | Before ms | After ms |
| --- | ---: | ---: |
| Wait for the syntax tree and InfoTree | 0.367 | 0.355 |
| Choose the completion info | 0.042 | 0.043 |
| Pretty-print the type | 0.602 | 0.644 |
| Generate documentation | 0.049 | 0.050 |
| Generate and serialize JSON | 0.023 | 0.023 |
| Request round trip | 1.989 | 2.134 |

The parallel staged measurement has 3 samples per condition on the integral file. The values below are median elapsed times (ms) from sending the request, unlike the speed tables, which start at the edit notification.

| Condition | Before, waiting | After, waiting | Before, backend | After, backend | Before, round trip | After, round trip |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| background already analyzed | 4.203 | 3.543 | 350.289 | 51.392 | 387.618 | 89.262 |
| background analyzed again | 3.907 | 3.603 | 378.147 | 52.952 | 440.899 | 88.417 |

### Parity and room for improvement

`tests/completion.py` resolves every item of 4,224 candidates in total at 14 positions in the normal, edited and reopened states. They cover namespaces, `hiding`, explicit `open`, aliases, private declarations, local variables and Unicode, and the counts, order, initial contents and resolved contents match upstream. On Mathlib, the completions and the resolution of `twice` are checked for every completed run, accepted or rejected for load. The hashes of the JSON match with object keys sorted and array order kept. The staged measurement backend also matches the responses of the normal measurement.

Repeated completion on an analyzed document still takes 20.755 ms to generate namespace candidates, 10.151 ms for JSON and 26.795 ms for transfer and client processing after the improvement. Waiting for the InfoTree takes 0.345 ms, and 3.603 ms while the background is analyzed again. Including the first attribute table and matching of new keys, the server layer still has room for improvement. This measurement does not support the conclusion that elaboration makes up most of the remainder. The adopted improvement is reusing search results in native Lean, and the Rust host keeps forwarding frames and applying the leanfran rules.

The stage breakdown of the p95 sample of repeated completion in the finite-dimension file is unknown, because the normal measurement does not record stage logs. The summary includes all samples.

### Reproducing the completion measurement

Set `toolchain_prefix` to the root of the official toolchain. The commit above pins the sources for "after". Confirm that the index of each backend is saved before running the normal measurement below. The preparation time is not part of the compared samples.

```bash
implementation=9025a84715cd01400f838b4263506177f2399c97
for variant in before after profile-before profile-after; do
  revision="$implementation"
  profile_args=()
  case "$variant" in
    before|profile-before) revision=ddd558d ;;
  esac
  case "$variant" in
    profile-*) profile_args=(--profile) ;;
  esac
  nix develop --command python3 tests/mathlib_completion_profile.py \
    --toolchain "$toolchain_prefix" --revision "$revision" \
    --output "target/completion-$variant" "${profile_args[@]}"
  nix develop --command python3 tests/mathlib_index_prime.py \
    --toolchain "$toolchain_prefix" \
    --backend "target/completion-$variant/.lake/build/bin/leansail-backend" \
    --index-cache-dir target/completion-cache --server leansail \
    --samples 1 --repetitions 1 --wait-idle \
    --output "target/completion-prime-$variant.json"
done
for scenario in normal parallel; do
  script=tests/mathlib.py
  if [ "$scenario" = parallel ]; then script=tests/mathlib_parallel.py; fi
  nix develop --command python3 "$script" --toolchain "$toolchain_prefix" \
    --backend target/completion-after/.lake/build/bin/leansail-backend \
    --before-backend target/completion-before/.lake/build/bin/leansail-backend \
    --server upstream --server before --server leansail \
    --index-cache-dir target/completion-cache --samples 3 --repetitions 5 \
    --edits 2 --wait-idle --max-attempts 5 --retry-delay 10 \
    --continue-incomplete --resume --output "target/completion-$scenario.json"
done
```

For the staged measurement, pass `--backend target/completion-profile-after/.lake/build/bin/leansail-backend --before-backend target/completion-profile-before/.lake/build/bin/leansail-backend --server before --server leansail --repetitions 1` to `tests/mathlib_completion_stages.py`. Keep the other conditions, and add `--parallel` to measure the parallel stages. Write the outputs to `target/completion-profile.json` and `target/completion-parallel-profile.json`. The following command summarizes them.

```bash
nix develop --command python3 tests/mathlib_completion_report.py \
  --normal target/completion-normal.json --parallel target/completion-parallel.json \
  --profile target/completion-profile.json \
  --parallel-profile target/completion-parallel-profile.json \
  --output target/completion-summary.json
```

## Parallel analysis and PSS

```bash
nix develop --command make bench-mathlib-parallel \
  BENCH_ARGS="--toolchain $toolchain_prefix --samples 10 --repetitions 5 --edits 2 --wait-idle --resume --output target/mathlib-parallel.json"
nix develop --command python3 tests/mathlib_parallel_report.py \
  target/mathlib-parallel.json --output target/mathlib-parallel-summary.json
```

The same 3 documents are opened without waiting in between, and the time until all are analyzed is recorded. The integral document is the one being edited. With all 3 documents open, 2 conditions alternate: `quiet` starts after the background documents are analyzed, and `busy` starts right after notifying `early` edits to the finite-dimension and Tactic documents. The background edits alternately insert and delete a space.

Hover and completion run once each before the measurement, and those first times are saved separately. Each operation edits the `tail` of the integral document and requests hover, completion and `waitForDiagnostics` for the latest version at the same time. Times run from the edit notification to receiving each response, so they include waiting for the foreground document to be analyzed again. The time of the last diagnostics notification for the latest version is saved separately. The response bodies, the diagnostics version and the presence of errors are checked. The number of background documents whose analysis had not completed when the foreground operation finished is also recorded, to identify the samples that really ran in parallel. With 10 operations per condition and session and 5 sessions per configuration, each condition has 50 samples.

`Pss` from Linux `smaps_rollup` is sampled for all child processes started by the server. Samples are 100 ms apart, and each keeps the elapsed time, the PSS per process and the total PSS. PSS counts shared pages proportionally. The sum of the maxima per process is distinguished from the maximum of the total within one sample. PSS after all operations is recorded as well. An exception while sampling fails the measurement. The ordinary sequential scenario samples only RSS and does not include the cost of reading PSS.

## Startup and project index

The official Lean 4.35.0 and the same Mathlib are used, with 5 accepted runs per condition on helios. The external CPU limit is 0.75 cores before the start and during the run. The OS file cache is kept, and conditions alternate per repetition. The comparison of the persistent reference index covers `df0bdf2`. The [startup and index summary](https://github.com/conao3/rust-leansail/blob/master/docs/mathlib-index-results.json) holds the SHA-256 of the executables, all samples, the acceptance decisions and the response hashes.

`upstream` is the official `lean --server`. `baseline` runs the measurement backend alone with the upstream handlers. `no-cache` uses the Rust host and builds the index from `.ilean` files. `leansail` loads the validated persistent index of the executable under comparison. `no-index` is a control that leaves out the project-wide `.ilean` index. `no-index` exists only for measurement and keeps the references of documents analyzed by the workers.

### workspace/symbol search

`workspace/symbol` prepares the definition names and UTF-16 ranges of each module in native Lean and persists them with the reference index. A search scans only the prepared definitions and applies the upstream fuzzy match, sorting rules and selection of the first 1,000 sorted results. Unsaved documents and updates from file watching appear in the references of each request. `reuseDefinitions_eq` checks in Lean that reusing the cache equals recomputation.

"Before" is `cec5cc6`, which includes the persistent reference index, and "after" is `c7ec746`. They use helios, the official Lean 4.35.0, the same Mathlib v4.35.0 and the same release host. In the `make bench-mathlib-index` scenario with 3 documents and `aecover_ball`, plain Lean, before and after alternate with 5 accepted runs each. The external CPU limit is 0.75 cores before the start and during the run. Both before and after require a cache hit. The [search summary](https://github.com/conao3/rust-leansail/blob/master/docs/mathlib-symbol-results.json) holds the samples, the SHA-256 of the executables, accepted and rejected runs and the response hashes.

Median / p95 (ms) of the normal measurement. "Warm" is the last 2 of 3 runs after the index and documents are ready, with 10 samples per document and condition. The reduction is relative to the median before.

| Document | Plain Lean warm | Before warm | After warm | Reduction |
| --- | ---: | ---: | ---: | ---: |
| IntegralEqImproper.lean | 844.967 / 856.185 | 707.883 / 714.545 | 80.736 / 82.852 | 88.6% |
| FiniteDimension.lean | 818.698 / 833.758 | 706.462 / 717.417 | 82.328 / 83.472 | 88.3% |
| Tactic.lean | 861.640 / 874.151 | 708.878 / 721.304 | 82.751 / 86.187 | 88.3% |

"Cold" and the first run after preparation have 5 samples per document and condition.

| Document | Before cold | After cold | Before, first after preparation | After, first after preparation |
| --- | ---: | ---: | ---: | ---: |
| IntegralEqImproper.lean | 38.401 / 39.050 | 39.925 / 40.307 | 704.637 / 724.536 | 83.533 / 84.370 |
| FiniteDimension.lean | 734.371 / 737.499 | 88.511 / 90.290 | 714.913 / 715.895 | 84.985 / 93.049 |
| Tactic.lean | 737.353 / 748.701 | 89.074 / 91.335 | 714.937 / 718.118 | 83.861 / 86.176 |

For the integral document, "cold" returned a partial result with 0 items in all 5 runs of both configurations. After preparation, workspace/symbol returned 2 items for all 3 documents in every accepted run. After preparation, the hashes of the response bodies of workspace/symbol, references, definition and highlight, including the result order, match plain Lean. `tests/workspace_symbols.py` compares with upstream the empty string, letter case, short fuzzy queries, Unicode, private names, the top 1,000 of 1,100 items, editing and closing unsaved documents, changing and deleting `.ilean` files, and reloading the persistent index.

The median time to prepare the index goes from 5.668 to 5.762 seconds, the median Watchdog PSS after analyzing 3 documents from 457.1 to 484.0 MiB, and the median PSS of all processes from 2940.7 to 2967.8 MiB. The payload goes from 396.8 to 420.7 MiB, which includes the data kept for searching.

The staged measurement is separate from the normal one and alternates before and after, with 5 accepted sessions and 30 warm samples each. About 1.31 million references contain about 408,000 definitions. Display names follow the rule `String → Name → privateToUserName? → String`. The measurement handler for "before" allocates intermediate arrays to separate scanning, name conversion and matching. Its times include these arrays and the tracing cost, so they differ from the normal measurement.

| Stage | Before ms | After ms |
| --- | ---: | ---: |
| Build the reference table of modules | 4.790 / 4.904 | 4.911 / 5.154 |
| Scan all references and extract definitions | 136.280 / 146.723 | done when preparing the index |
| Convert display names | 568.832 / 587.070 | done when preparing the index |
| Look up and update prepared definitions | included in scanning and name conversion | 8.757 / 9.858 |
| fuzzy match | 62.208 / 64.778 | 68.517 / 72.046 |
| Rank and select the first 1,000 | 0.047 / 0.051 | 0.043 / 0.052 |
| Build result positions and structures | 0.013 / 0.021 | 0.013 / 0.019 |
| Build JSON | 0.019 / 0.020 | 0.017 / 0.019 |
| Serialize JSON | 0.023 / 0.033 | 0.023 / 0.031 |
| Write from the backend | 0.016 / 0.023 | 0.016 / 0.024 |
| Rest of the client round trip | 0.599 / 0.714 | 0.581 / 0.629 |
| Whole client round trip | 774.097 / 802.909 | 82.862 / 86.801 |

"Rest of the client round trip" is the client response time minus the sum of the stages inside the backend for the same sample. Treat it as an estimate that includes forwarding in Rust, waiting in the OS, receiving and parsing JSON in the client, and the cost at the trace boundaries. Converting display names and scanning all references are the main targets of the improvement. Matching and ranking use the upstream implementation in native Lean.

| Condition | Accepted | Rejected for load | Skipped before start | Interrupted |
| --- | ---: | ---: | ---: | ---: |
| normal / plain Lean | 5 | 0 | 1 | 0 |
| normal / before | 5 | 1 | 1 | 0 |
| normal / after | 5 | 1 | 0 | 0 |
| staged / before | 5 | 2 | 0 | 0 |
| staged / after | 5 | 0 | 0 | 0 |

All conditions have 5 runs. For definition and highlight, "cold" waits for the elaboration of the document, so it counts as waiting for analysis.

#### Reproducing the search measurement

`toolchain_prefix` is the root of the official toolchain from "Reproduction steps". First build the backends for the normal measurement and prepare the index of each executable. `before` is the condition that includes the persistent reference index.

```bash
nix develop --command python3 tests/mathlib_symbols_profile.py \
  --toolchain "$toolchain_prefix" --revision cec5cc6 \
  --output target/symbol-before
nix develop --command python3 tests/mathlib_trace.py --toolchain "$toolchain_prefix"
for variant in before after; do
  if [ "$variant" = before ]; then
    backend=target/symbol-before/.lake/build/bin/leansail-backend
  else
    backend=target/mathlib-trace-backend/.lake/build/bin/leansail-backend
  fi
  nix develop --command make bench-mathlib-index-prime \
    BENCH_ARGS="--toolchain $toolchain_prefix --backend $backend --server leansail --index-cache-dir target/symbol-cache --repetitions 1 --wait-idle --output target/symbol-prime-$variant.json"
done
nix develop --command make bench-mathlib-index \
  BENCH_ARGS="--toolchain $toolchain_prefix --backend target/mathlib-trace-backend/.lake/build/bin/leansail-backend --before-backend target/symbol-before/.lake/build/bin/leansail-backend --server upstream --server before --server leansail --index-cache-dir target/symbol-cache --require-cache-hit --samples 3 --repetitions 5 --wait-idle --resume --output target/symbol-comparison.json"
```

Build these 2 backends for the staged measurement. Run the same `bench-mathlib-index-prime` on each to prepare its index.

```bash
nix develop --command python3 tests/mathlib_symbols_profile.py \
  --toolchain "$toolchain_prefix" --revision cec5cc6 --profile \
  --output target/symbol-profile-before
nix develop --command python3 tests/mathlib_symbols_profile.py \
  --toolchain "$toolchain_prefix" --profile --output target/symbol-profile-after
nix develop --command make bench-mathlib-index \
  BENCH_ARGS="--toolchain $toolchain_prefix --backend target/symbol-profile-after/.lake/build/bin/leansail-backend --before-backend target/symbol-profile-before/.lake/build/bin/leansail-backend --server before --server leansail --symbol-profile --index-cache-dir target/symbol-cache --require-cache-hit --samples 3 --repetitions 5 --wait-idle --resume --output target/symbol-profile.json"
nix develop --command python3 tests/mathlib_symbols_report.py \
  target/symbol-comparison.json --profile target/symbol-profile.json \
  --output target/symbol-summary.json
```

### Startup stages

The startup-only scenario initializes, opens the integral document and sends no request until diagnostics arrive. Time 0 is when the client starts the process. Empty and non-empty `publishDiagnostics` notifications are separate. "Startup to first diagnostics" in the other tables means the non-empty one.

The table shows Leansail medians with the `.ilean` method in ms. Sampling PSS after initialization is included in the time until the client sends `didOpen`. Processing times are summarized from the differences within each run, not from differences between medians.

| Stage | Time from startup ms |
| --- | ---: |
| Host main loop | 1.346 |
| Backend spawned | 1.859 |
| Backend main | 37.459 |
| Initialize response received | 38.247 |
| didOpen forwarded to the backend | 56.811 |
| Worker spawn started | 59.030 |
| Worker accepts requests | 94.745 |
| Lake setup start / end | 97.669 / 1,454.436 |
| Import start / end | 1,454.556 / 2,641.304 |
| First publishDiagnostics (may be empty) | 298.338 |
| First non-empty publishDiagnostics | 6,688.016 |

The additional handler initialization takes 0.022 ms, Lake setup 1,356.767 ms and import 1,190.270 ms. The highlight and semantic tokens caches are built when the corresponding request arrives.

| Condition | Median / p95 to first non-empty diagnostics ms |
| --- | ---: |
| Plain Lean | 6681.644 / 6745.835 |
| Backend alone with upstream handlers | 6670.366 / 6693.101 |
| Leansail with .ilean | 6688.016 / 6746.991 |
| Control without the index | 6332.783 / 6504.002 |

The median paired difference between plain Lean and Leansail is +6.372 ms, and the bootstrap 95% interval of the median over 5 pairs is -40.048 to +65.487 ms. A fixed delay of about 0.57 seconds does not reproduce. The values 6.903 and 7.469 seconds are medians of two Leansail conditions, and plain Lean took 6.732 seconds in the same comparison. Even between those two Leansail conditions, the median paired difference is 95.1 ms. The stage logs and the initialization cost give no grounds for attributing the difference of medians to initializing the additional caches. Attribution of those 5 runs to stages is unknown, because their stage logs are incomplete.

The control without the index is 337.3 ms faster than plain Lean in the median paired difference. It shows that loading `.ilean` files, which continues in parallel after Lake setup and import, competes with document analysis for CPU. This is distinct from the cost of forwarding in the host and registering handlers.

### Index preparation and retained memory

Retained memory, request times and sharing between sessions in this section apply to `df0bdf2`, which saves only the reference index. "workspace/symbol search" has the retained memory and request times of `c7ec746`, which includes definition names and ranges.

The index covers 9,049 `.ilean` files of the dependent project and 2,546 of the official toolchain, 11,595 files in total (366.1 MiB). Upstream loads them asynchronously in the Watchdog and shares them with all workers. The persistent method saves the same index in a Lean compacted region and loads it in the next session. The payload on disk is 396.8 MiB.

Each condition has 5 sessions. Times in the table are median / p95, and memory is the median at the same moment after the analysis of 3 documents and their requests. The PSS of all processes is summed per sample before aggregation.

| Target | .ilean method | Persistent index |
| --- | ---: | ---: |
| Startup to project index ready ms | 22811.288 / 22910.577 | 5616.544 / 5640.721 |
| First document and index ready ms | 22811.717 / 22910.963 | 7822.702 / 7945.663 |
| First non-empty diagnostics ms | 6733.733 / 6788.132 | 6717.351 / 6756.275 |
| Watchdog PSS MiB | 1169.9 | 456.5 |
| Rust host PSS MiB | 1.8 | 1.8 |
| PSS of all processes MiB | 3610.7 | 2937.5 |

Index preparation is 17.204 seconds (75.4%) shorter and the Watchdog PSS 713.4 MiB (61.0%) smaller. The retained PSS of all processes falls by 18.6%. The median paired difference to the first non-empty diagnostics is -17.3 ms with a bootstrap 95% interval of -70.8 to +45.2 ms, so no fixed startup delay is added. The load of about 5.6 seconds includes hashing the inputs and the payload. From the end of validation to the loaded region takes a few ms.

The Watchdog PSS of the control without the index is 53.4 MiB. The difference of 1,116.5 MiB to the `.ilean` method is an upper bound on the memory retained by the index and its construction. The import environment and InfoTree of a document belong to its FileWorker. The effect of persisting the index is evaluated on the memory retained by the Watchdog.

### Request response times

`cold` sends 4 requests at once right after each `didOpen`. `warm` is the last 2 of 3 runs after `waitForDiagnostics` and `waitForILeans` finish; the first is summarized separately. First runs have 5 samples and repeated runs 10. For the second and third documents, `cold` falls right after the analysis of the opened document starts, while the project index is already prepared.

Times are median / p95 in ms. References, definition and highlight target the `twice` at the end, and workspace/symbol targets `aecover_ball`.

| Document | Request | .ilean cold | Persistent cold | .ilean warm | Persistent warm |
| --- | --- | ---: | ---: | ---: | ---: |
| IntegralEqImproper.lean | References | 39.027 / 39.676 | 39.459 / 39.782 | 20.403 / 22.673 | 12.566 / 12.876 |
| IntegralEqImproper.lean | Highlight | 7447.697 / 7466.075 | 7382.636 / 7432.286 | 1.142 / 1.468 | 1.088 / 1.273 |
| IntegralEqImproper.lean | Definition | 6683.762 / 6739.912 | 6660.385 / 6712.495 | 20.057 / 21.337 | 13.162 / 13.724 |
| IntegralEqImproper.lean | workspace/symbol | 38.927 / 39.633 | 39.407 / 39.706 | 842.942 / 865.089 | 702.405 / 719.386 |
| FiniteDimension.lean | References | 9.122 / 9.179 | 3.557 / 3.696 | 18.709 / 21.232 | 12.583 / 13.859 |
| FiniteDimension.lean | Highlight | 10340.156 / 10684.759 | 9408.265 / 9429.901 | 0.720 / 0.911 | 0.731 / 0.894 |
| FiniteDimension.lean | Definition | 10102.633 / 10414.280 | 9140.532 / 9170.335 | 19.205 / 20.541 | 13.339 / 14.207 |
| FiniteDimension.lean | workspace/symbol | 905.518 / 913.419 | 735.866 / 744.116 | 807.098 / 810.961 | 711.212 / 732.751 |
| Tactic.lean | References | 7.559 / 11.416 | 2.805 / 3.287 | 18.192 / 21.228 | 12.377 / 12.957 |
| Tactic.lean | Highlight | 3474.721 / 3577.312 | 2808.056 / 3751.270 | 0.625 / 0.743 | 0.626 / 1.663 |
| Tactic.lean | Definition | 3474.667 / 3576.969 | 2807.335 / 3750.197 | 18.781 / 19.409 | 12.750 / 13.209 |
| Tactic.lean | workspace/symbol | 882.474 / 900.546 | 736.948 / 763.686 | 853.176 / 864.867 | 711.679 / 731.997 |

For the first document, `cold` references and workspace/symbol returned 0 results in all 5 runs of both methods. The short responses are partial results from before the index was ready. After preparation there are 3 references, 2 workspace/symbol results, 1 definition and 3 highlights, and the hashes of the response bodies match upstream for all 3 documents and all accepted sessions. The first highlight build after analysis is separated as `first_after_ready`. The comparison of the persistent index does not mix first builds with repeated runs.

Loading the project index alone does not make `cold` definition and highlight immediate, because they wait for the elaboration of the document. The upper bound on what further sharing could save also has to separate index preparation from this wait. After preparation, workspace/symbol includes the time to search the whole index.

### Sharing between sessions

Two sessions load the same validated index without opening a document. After the same workspace/symbol search, only the mapping of `snapshot.bin` is summed from `/proc/<pid>/smaps`. Each condition has 5 runs, all with a confirmed cache hit.

| Mapping of the index file | 1 session | Total of 2 sessions |
| --- | ---: | ---: |
| RSS MiB | 395.1 | 790.2 |
| PSS MiB | 395.1 | 395.1 |
| Shared_Clean MiB | 0.0 | 790.2 |
| Private_Dirty MiB | 0.0 | 0.0 |

The OS shares the read-only pages of the index, which saves 395.1 MiB of duplication for the index of the second session. The workers of one Watchdog use the same project index too, so this index has 0 MiB of copies per worker left to share. The analysis state of the workers for the 3 documents is separate retained data. The smallest configuration with a measured effect is used: the persistent Lean region and the existing sharing by the Watchdog.

### Accepted and rejected runs

Rejected runs exceeded the external CPU limit during the run, and skipped runs exceeded it before the start. No run was interrupted. Every complete condition has 5 accepted runs.

| Scenario / condition | Accepted | Rejected for load | Skipped before start | Decision |
| --- | ---: | ---: | ---: | --- |
| startup / upstream | 5 | 0 | 0 | measured |
| startup / no-cache | 5 | 0 | 0 | measured |
| startup / baseline | 5 | 0 | 0 | measured |
| startup / no-index | 5 | 0 | 0 | measured |
| persistence / leansail | 5 | 0 | 1 | measured |
| persistence / no-cache | 5 | 1 | 1 | measured |
| control / upstream | 5 | 0 | 0 | measured |
| control / no-cache | 5 | 0 | 0 | measured |
| control / reference for the initial build | 3 | 0 | 7 | not measured |
| control / no-index | 5 | 0 | 7 | measured |
| 2 sessions sharing the same index | 5 | 0 | 0 | measured |

The reference for the initial build has only 3 runs with a `cache miss`, so its distribution over 5 runs is **not measured**. It is kept apart from the 5 cache hits. Separately, one preparation that opened no document and waited for the save took about 58.9 seconds, which is a reference value for the initial creation. Saving runs in a separate task from index readiness. How often short sessions finish saving and the p95 of a cache miss are not measured.

### Validity and reproduction steps

The key covers the contents and paths of all `.ilean` files, the format version, the toolchain, the contents of the host and backend, the Lake manifest, the order of the search paths and the working directory. The SHA-256 of the payload is checked too. The 5 Lean theorems check that acceptance requires matching input hash, version, toolchain and payload hash, and the host calls the Rust functions generated by leanfran. Reading and writing files and the compacted region itself are outside the proofs. Tests check changed contents, changes with equal length and modification time, the version, the toolchain, the search order, corruption and real communication.

`LEANSAIL_INDEX_CACHE_DIR` selects the directory. The default is `$XDG_CACHE_HOME/leansail/index/`, or `$HOME/.cache/leansail/index/` when `XDG_CACHE_HOME` is unset. A payload is kept per input key, and saving one removes the generations of the same working directory beyond the newest `LEANSAIL_INDEX_CACHE_GENERATIONS` (3 by default). Rust receives only paths and hashes, and native Lean owns the native Lean objects.

```bash
toolchain_prefix="$(nix shell nixpkgs#elan --command elan run leanprover/lean4:v4.35.0 lean --print-prefix)"
index_cache_dir="$PWD/target/mathlib-index-cache"
nix develop --command make bench-mathlib-index-prime \
  BENCH_ARGS="--toolchain $toolchain_prefix --index-cache-dir $index_cache_dir --server leansail --samples 1 --repetitions 1 --wait-idle --output target/index-prime.json"
nix develop --command make bench-mathlib-startup \
  BENCH_ARGS="--toolchain $toolchain_prefix --server upstream --server no-cache --server baseline --server no-index --samples 2 --repetitions 5 --wait-idle --resume --output target/startup-stages.json"
nix develop --command make bench-mathlib-index \
  BENCH_ARGS="--toolchain $toolchain_prefix --index-cache-dir $index_cache_dir --server leansail --server no-cache --samples 3 --repetitions 5 --require-cache-hit --wait-idle --resume --output target/index-persistence.json"
nix develop --command python3 tests/mathlib_index_memory.py \
  --toolchain "$toolchain_prefix" --index-cache-dir "$index_cache_dir" \
  --server leansail --samples 1 --repetitions 5 --wait-idle --resume \
  --output target/index-sharing.json
nix develop --command python3 tests/mathlib_startup_report.py \
  --input startup target/startup-stages.json \
  --input persistence target/index-persistence.json \
  --input sharing target/index-sharing.json --output target/index-summary.json
```

Run the preparation after fetching the Mathlib dependencies, and wait until the index is saved. The measurement backend adds stage timestamps to the upstream sources of the pinned toolchain, and its build checks the replaced locations and the source hash. The measurement copy of the FileWorker uses names that avoid registering options twice and keeps the default diagnostics delay. Its diagnostics time and the response bodies after analysis are compared with the real plain Lean. `--require-cache-hit` requires that the target region was loaded, and relative paths are resolved before changing to the workspace. `--continue-incomplete` saves a shortage of accepted runs and moves on to the other conditions, and the summary shows "not measured". Executables are kept during the measurement and must not be overwritten by another build.

## Document index and semantic tokens measurement

The measurement host is helios (6 logical CPUs). "Before" is a backend equivalent to `1fa2f5a`, and "after" is a backend with the highlight index and semantic tokens optimizations of `00cbf90`. Both backends are built with the same official Lean 4.35.0 and compared with the same release host, and their hashes are saved in the JSON.

| Configuration | Host | Accepted | Completed but rejected for load | Skipped before start | Interrupted |
| --- | --- | --- | --- | --- | --- |
| Plain Lean | helios | 5 | 0 | 2 | 0 |
| Before | helios | 5 | 1 | 0 | 0 |
| After | helios | 5 | 6 | 59 | 1 |

Each configuration has 5 sessions. Repeated requests have 50 samples each, first requests 5, and edits 10 per kind. Times are **median / p95 in ms**. The p95 uses the nearest rank, so the p95 of 5 samples is the maximum. The first response bodies of all 3 files and 7 kinds of requests match across all accepted configurations and sessions.

The one interrupted run was stopped to run a verification and is saved in `interrupted_sessions`. The improvements target the first highlight index and repeated requests for completed semantic tokens. From an edit at the end to the end of analysis takes about 1.30 seconds in both configurations. Startup and the project index are evaluated by the staged measurements under equal conditions.

### IntegralEqImproper.lean

| Target | Plain Lean | Before | After |
| --- | --- | --- | --- |
| Open to analysis complete | 7898.015 / 10367.803 | 8083.488 / 8843.967 | 8676.814 / 9060.701 |
| textDocument/hover | 1.351 / 1.541 | 1.546 / 2.011 | 1.582 / 1.859 |
| textDocument/definition | 7.655 / 8.587 | 7.314 / 8.143 | 7.925 / 9.877 |
| textDocument/references | 7.789 / 9.199 | 7.383 / 7.965 | 7.637 / 10.328 |
| textDocument/documentHighlight | 662.849 / 700.836 | 1.038 / 6.675 | 0.926 / 4.263 |
| textDocument/semanticTokens/full | 74.569 / 94.002 | 75.085 / 90.037 | 4.012 / 6.572 |
| textDocument/completion | 341.086 / 446.507 | 334.147 / 409.798 | 338.129 / 430.978 |
| $/lean/plainGoal | 1.628 / 4.078 | 1.648 / 1.993 | 1.629 / 2.071 |
| Highlight, first | 655.289 / 692.603 | 675.450 / 756.378 | 118.954 / 188.783 |
| Edit tail | 1304.064 / 1341.211 | 1306.481 / 1340.508 | 1304.430 / 1338.907 |
| Edit early | 5079.787 / 5446.765 | 5283.485 / 5903.414 | 5229.281 / 5690.638 |

### FiniteDimension.lean

| Target | Plain Lean | Before | After |
| --- | --- | --- | --- |
| Open to analysis complete | 10989.616 / 11983.693 | 10925.175 / 11185.351 | 10605.040 / 11025.577 |
| textDocument/hover | 1.421 / 1.542 | 1.552 / 1.826 | 1.584 / 2.012 |
| textDocument/definition | 20.061 / 21.556 | 20.441 / 22.145 | 21.177 / 22.175 |
| textDocument/references | 19.526 / 21.742 | 19.580 / 21.287 | 20.206 / 22.307 |
| textDocument/documentHighlight | 288.280 / 296.746 | 0.701 / 0.878 | 0.640 / 0.854 |
| textDocument/semanticTokens/full | 38.475 / 50.286 | 39.441 / 50.418 | 1.659 / 1.732 |
| textDocument/completion | 292.421 / 332.624 | 291.776 / 564.438 | 296.554 / 387.128 |
| $/lean/plainGoal | 3.597 / 3.952 | 3.927 / 4.124 | 3.832 / 4.370 |
| Highlight, first | 291.771 / 305.889 | 283.501 / 285.377 | 67.660 / 70.069 |
| Edit tail | 685.790 / 895.900 | 691.189 / 756.971 | 689.084 / 741.788 |
| Edit early | 7244.404 / 7736.203 | 7242.633 / 7470.541 | 7250.354 / 7455.906 |

### Tactic.lean

| Target | Plain Lean | Before | After |
| --- | --- | --- | --- |
| Open to analysis complete | 3998.374 / 5230.594 | 4022.346 / 4319.118 | 3807.901 / 4345.892 |
| textDocument/hover | 1.091 / 1.365 | 1.164 / 1.277 | 1.241 / 1.463 |
| textDocument/definition | 19.671 / 21.817 | 19.667 / 20.995 | 19.738 / 20.399 |
| textDocument/references | 19.244 / 22.358 | 19.243 / 20.033 | 19.230 / 21.004 |
| textDocument/documentHighlight | 1.646 / 1.978 | 0.406 / 0.583 | 0.362 / 0.554 |
| textDocument/semanticTokens/full | 3.044 / 3.501 | 3.262 / 4.010 | 0.835 / 0.994 |
| textDocument/completion | 257.211 / 369.644 | 256.741 / 324.893 | 264.127 / 348.741 |
| $/lean/plainGoal | 1.088 / 1.283 | 1.207 / 1.471 | 1.243 / 1.358 |
| Highlight, first | 2.119 / 2.144 | 2.345 / 4.822 | 1.383 / 1.496 |
| Edit tail | 203.950 / 210.510 | 205.580 / 209.980 | 206.394 / 210.063 |
| Edit early | 208.865 / 230.173 | 211.746 / 220.111 | 211.521 / 218.417 |

### Memory

Values are in MiB and show the maximum RSS over the accepted sessions. The maximum per process is separate from the maximum of the RSS summed within one sample. RSS includes shared pages, so judge physical memory together with the PSS of the parallel analysis.

| Process | Plain Lean | Before | After |
| --- | --- | --- | --- |
| host | not present | 18.3 | 18.2 |
| setup | 864.7 | 862.1 | 865.1 |
| simultaneous_total | 6346.6 | 6418.5 | 6402.6 |
| watchdog | 1234.9 | 1237.1 | 1241.4 |
| worker:MeasureTheory/Integral/IntegralEqImproper.lean | 1943.1 | 1971.8 | 1954.0 |
| worker:Tactic.lean | 1676.3 | 1690.6 | 1687.9 |
| worker:Topology/Algebra/Module/FiniteDimension.lean | 1594.6 | 1608.1 | 1611.8 |

## Worker comparison with the .ilean method

This section covers the document index and semantic tokens configuration that builds its index from `.ilean` files. For current completion results, see the tables in "Completion".

The host is helios. The same 3 documents are opened at once, and the integral document is the one being edited. With all 3 documents open, 2 conditions alternate 10 times each: the background is already analyzed, or the finite-dimension and Tactic documents are analyzed again. The first hover and completion requests are recorded separately. Each configuration has 5 sessions and each condition 50 samples, and all hover and completion response bodies match.

| Configuration | Accepted | Completed but rejected for load | Skipped before start | Interrupted |
| --- | --- | --- | --- | --- |
| Plain Lean | 5 | 3 | 13 | 0 |
| Leansail | 5 | 3 | 15 | 0 |

Times are the p95 (ms) from the edit notification to receiving the response or diagnostics notification. Both configurations are compared under the same conditions, including PSS sampling. The diagnostics notification is distinguished from the end of analysis reported by `waitForDiagnostics`, which also waits for the snapshot stream to complete after the notification.

| Configuration | Condition | hover | Completion | Diagnostics notification | Analysis complete |
| --- | --- | --- | --- | --- | --- |
| Plain Lean | background already analyzed | 12.806 | 433.951 | 227.757 | 1357.217 |
| Plain Lean | background analyzed again | 23.363 | 497.745 | 260.367 | 1479.751 |
| Leansail | background already analyzed | 12.626 | 506.244 | 229.350 | 1413.924 |
| Leansail | background analyzed again | 23.706 | 562.340 | 262.257 | 1531.662 |

When the background was analyzed again, its analysis was still running after all foreground requests had finished in 50 of 50 runs for both configurations. The version of the latest diagnostics and the presence of errors are checked.

| Configuration | 3 documents opened at once (median / p95 ms) | Peak total PSS MiB | Median total PSS after analysis MiB |
| --- | --- | --- | --- |
| Plain Lean | 12930.113 / 13747.983 | 3805.3 | 3784.3 |
| Leansail | 12749.309 / 15727.553 | 3850.9 | 3796.7 |

The maximum PSS per process over the accepted sessions is shown below. The maxima per process are not added up; the total of all processes is the maximum of the total within one sample.

| Process | Plain Lean (MiB) | Leansail (MiB) |
| --- | --- | --- |
| Rust host | not present | 13.9 |
| Watchdog | 1223.7 | 1228.4 |
| FileWorker (integral) | 978.8 | 984.1 |
| FileWorker (finite dimension) | 826.3 | 836.5 |
| FileWorker (Tactic) | 855.2 | 861.8 |
| Setup such as Lake (largest single process) | 747.2 | 814.8 |

## Decision on worker management and the index

With these 3 documents and 6 cores, the native Watchdog keeps managing the workers. In Leansail, background analysis adds 11.1 ms to the p95 of hover, 56.1 ms to completion and 32.9 ms to the diagnostics notification. Even in the quiet condition, the p95 is 506.2 ms for completion and 1413.9 ms for the end of analysis. These numbers do not show enough benefit from moving the boundary of worker dispatch, priority, cancellation and recovery to Rust.

After analysis, a median total PSS of 3796.7 MiB is retained. The difference between the maximum of each session and the value after analysis is 2.6 to 56.6 MiB. A worker that finished analysis keeps the document and its import environment while the document is open. A memory limit would therefore require a comparison that covers evicting and rebuilding retained documents and the wait for analyzing them again, besides the number of concurrent analyses.

This decision applies to a 6-core host with 3 open documents. For more documents, fewer CPUs or limited memory, decide from the foreground p95 and the retained PSS under those limits. When a new scheduling rule is added to the host, define its priority, version and limit rules in Lean, check the theorems and generate the Rust code with leanfran.

The project index is loaded from the persistent native Lean region and shared by all workers of a Watchdog and by sessions that load the same region. For preparation time, PSS and responses, use the measurements in "Startup and project index". The parallel analysis tables apply to the decision on worker management with the `.ilean` method.

## CPU cost of the document index

```bash
nix shell nixpkgs#perf --command nix develop --command python3 tests/mathlib.py \
  --toolchain "$toolchain_prefix" --server leansail \
  --profile --perf --samples 5 --repetitions 1 --edits 2 \
  --output target/mathlib-profile/results.json
nix shell nixpkgs#perf --command perf report \
  -i target/mathlib-profile/leansail-0.perf.data
```

`--profile` enables `LEAN_LS_PROFILE` in the native backend and saves the elapsed time of stateless and stateful handlers in a JSONL file per process. It includes waiting for snapshots and serializing responses. Look at the processes and stacks in perf for the reference search done by the Watchdog, the transport and the Rust host.

`--perf` samples `cpu-clock:u` at 99 Hz and saves DWARF call graphs in the same directory as the result JSON. Ordinary performance measurements omit both options.

The elaboration of the large integral file can also be examined by passing the JSON returned by `lake setup-file` to `--setup` with `lake env lean -Dprofiler=true -Dprofiler.threshold=50`. The cumulative times of the profiler include nested and parallel work, so do not add up the entries as shares of the wall time.

## Reusing semantic tokens

In native Lean, `textDocument/semanticTokens/full` keeps one response of a completed document per worker. It compares the URI and version and reuses the serialized body. An edit advances the generation and discards the entry, so a computation that started before the edit cannot register a response of the old generation. Partial responses use the upstream processing and its refresh mechanism.

The retained data is the serialized response. The Lean worker still owns all analyzed InfoTrees and the import environment. Cancellation is checked when a request is accepted and when its response is returned. The decision and the cache stay inside native Lean, and the Rust host uses the existing rules for the lifecycle, capabilities, stale responses and fault recovery generated by leanfran.

`tests/semantic_tokens.py` in `make check` compares the same contents with plain Lean. It checks repeated requests on one version, adding and undoing text, reopening with the same URI and version, the transition from partial analysis to completion, and Unicode.

## Building the highlight index

The highlight index takes the name of the module that a reference belongs to directly from the import array. The upstream `getModuleContainingDecl?` calls `allImportedModuleNames` for every reference, and that function maps over the array of all imports. The direct index lookup avoids allocating and scanning this intermediate array.

The 4 theorems in `native/LeansailHighlight.lean` check that looking up the module name, the identifiers of each Info, the collection of references and the index with duplicates combined each equal the upstream processing. Together with reusing the index per document version, this handles the first highlight and highlights after edits. The background index notifications of the FileWorker use the upstream implementation.

## Summarizing results

```bash
nix develop --command python3 tests/mathlib_report.py \
  --series upstream upstream target/mathlib-remeasure.json \
  --series before before target/mathlib-remeasure.json \
  --series after leansail target/mathlib-remeasure.json \
  --output target/mathlib-summary.json
```

`--allow-incomplete` summarizes only the accepted runs and shows a configuration without any as "not measured". The JSON also saves the names of the configurations whose responses were compared. The samples and the summary are in [mathlib-results.json](mathlib-results.json).
