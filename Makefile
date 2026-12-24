export CARGO_BUILD_JOBS ?= 4
check-protocol: export LEANSAIL_INDEX_CACHE_DIR ?= $(CURDIR)/target/test-index-cache
CHECK_JOBS ?= 4

.PHONY: build
build:
	$(MAKE) -C native build
	cargo build

# leanfran writes the Rust cache and a Lean workspace; lean/ keeps the committed copy
# of its modules for the proof checks and the audit.
.PHONY: sync
sync:
	leanfran --lang rust sync
	rm -rf lean/LeanRustGen/Embed
	cp -R .leanfran/rust/workspace/LeanRustGen/Embed lean/LeanRustGen/Embed

.PHONY: check
check: build
	$(MAKE) sync
	git diff --exit-code -- lean .leanfran/rust/cache leanfran.manifest.json
	test -z "$$(git ls-files --others --exclude-standard -- lean .leanfran/rust/cache)"
	nix fmt -- --ci
	ruff check tests
	ruff format --check tests
	cargo clippy --all-targets -- -D warnings
	lake -d lean build --wfail
	cargo test --no-run
	$(MAKE) --jobs=$(CHECK_JOBS) --output-sync=target $(CONCURRENT_CHECKS)
	$(MAKE) --jobs=1 $(DEADLINE_CHECKS)

# These checks share no writable state, so `check` runs them concurrently.
CONCURRENT_CHECKS := lint-audit test-workspace_symbols test-completion test-rust \
	test-semantic_tokens lint-proofs test-baseline test-index_cache \
	test-capabilities test-reports

# These checks depend on short deadlines, so `check` runs them one at a time.
DEADLINE_CHECKS := test-transport test-large_frames test-conformance \
	test-recovery test-editors

.PHONY: $(CONCURRENT_CHECKS) $(DEADLINE_CHECKS)
$(CONCURRENT_CHECKS) $(DEADLINE_CHECKS): export LEANSAIL_INDEX_CACHE_DIR = $(CURDIR)/target/test-index-cache/$@

LEANKEEL := leankeel --output text source check-source

lint-proofs:
	$(LEANKEEL) --config leankeel.toml --paths lean/LeanRustGen
	$(LEANKEEL) --config leankeel.toml --paths native/LeansailCompletion.lean native/LeansailSymbols.lean native/LeansailTrace.lean native/LeansailHighlight.lean
	$(LEANKEEL) --config native/leankeel.toml --paths native/Main.lean native/LeansailIndex.lean

# Checking an audit module elaborates every mutant. The result depends only on these
# files, so a stamp named after their contents records each module that passed.
AUDIT_FILES := $(shell git ls-files --cached --others --exclude-standard -- audit lean leankeel.toml flake.nix flake.lock)
AUDIT_STAMPS := target/leankeel-audit/$(shell sha256sum $(AUDIT_FILES) | sha256sum | cut -c1-16)

lint-audit: $(patsubst audit/%.lean,$(AUDIT_STAMPS)/%,$(filter audit/Audit/%.lean,$(AUDIT_FILES)))

$(AUDIT_STAMPS)/dependencies:
	lake -d audit build Leanassay LeanRustGen
	mkdir -p $(@D)
	touch $@

$(AUDIT_STAMPS)/Audit/%: | $(AUDIT_STAMPS)/dependencies
	$(LEANKEEL) --config leankeel.toml --file audit/Audit/$*.lean
	mkdir -p $(@D)
	touch $@

test-rust:
	cargo test

test-reports:
	python3 tests/mathlib_upstream_report_test.py
	python3 tests/bench_mathlib_upstream_test.py
	python3 tests/audit_table_test.py

test-index_cache:
	timeout 120s python3 tests/index_cache.py

test-workspace_symbols:
	timeout 300s python3 tests/workspace_symbols.py

test-completion:
	timeout 600s python3 tests/completion.py

test-capabilities:
	timeout 30s python3 tests/capabilities.py

test-transport:
	timeout 30s python3 tests/transport.py

test-large_frames:
	timeout 60s python3 tests/large_frames.py

test-baseline:
	timeout 180s python3 tests/baseline.py --lean "$(CURDIR)/tests/command" --output target/session.json --samples 2 --declarations 30 --edits 2 --regression --lifecycle-check

test-semantic_tokens:
	timeout 180s python3 tests/semantic_tokens.py

test-conformance:
	timeout 360s python3 tests/conformance.py

test-recovery:
	timeout 300s python3 tests/recovery.py

test-editors:
	timeout 360s python3 tests/editors.py

.PHONY: audit
audit:
	python3 tests/audit_table.py

.PHONY: check-acceptance
check-acceptance: build
	$(MAKE) --jobs=1 test-conformance test-recovery

.PHONY: check-protocol
check-protocol: build
	mkdir -p test-out
	lsp-touchstone check check-server --record-file test-out/strict.ndjson --open-file tests/fixtures/Dependency.lean --language-id lean4 --server-command-args target/debug/leansail server run-server --backend "$$(pwd)/native/.lake/build/bin/leansail-backend"

.PHONY: check-editors
check-editors: build
	$(MAKE) test-editors

.PHONY: bench-mathlib
bench-mathlib:
	cargo build --release
	python3 tests/mathlib.py $(BENCH_ARGS)

.PHONY: bench-mathlib-parallel
bench-mathlib-parallel:
	cargo build --release
	python3 tests/mathlib_parallel.py $(BENCH_ARGS)

.PHONY: bench-mathlib-startup
bench-mathlib-startup:
	cargo build --release
	python3 tests/mathlib_startup.py --startup-only $(BENCH_ARGS)

.PHONY: bench-mathlib-index
bench-mathlib-index:
	cargo build --release
	python3 tests/mathlib_startup.py $(BENCH_ARGS)

.PHONY: bench-mathlib-index-prime
bench-mathlib-index-prime:
	cargo build --release
	python3 tests/mathlib_index_prime.py $(BENCH_ARGS)

.PHONY: bench-mathlib-upstream
bench-mathlib-upstream:
	cargo build --release
	python3 tests/mathlib_upstream.py $(BENCH_ARGS)
