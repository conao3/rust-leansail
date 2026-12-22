export CARGO_BUILD_JOBS ?= 4
check check-acceptance check-protocol check-editors: export LEANSAIL_INDEX_CACHE_DIR ?= $(CURDIR)/target/test-index-cache

.PHONY: build
build:
	$(MAKE) -C native build
	cargo build

.PHONY: check
check: build
	git diff --exit-code -- lean .leanfran/rust/cache
	test -z "$$(git ls-files --others --exclude-standard -- lean .leanfran/rust/cache)"
	nix fmt -- --ci
	ruff check tests
	ruff format --check tests
	cargo clippy --all-targets -- -D warnings
	lake -d lean build --wfail
	leankeel --output text source check-source --config leankeel.toml --paths lean/LeanRustGen
	leankeel --output text source check-source --config leankeel.toml --paths audit/Audit
	leankeel --output text source check-source --config leankeel.toml --paths native/LeansailCompletion.lean native/LeansailSymbols.lean native/LeansailTrace.lean native/LeansailHighlight.lean
	leankeel --output text source check-source --config native/leankeel.toml --paths native/Main.lean native/LeansailIndex.lean
	cargo test
	python3 tests/mathlib_upstream_report_test.py
	python3 tests/bench_mathlib_upstream_test.py
	timeout 120s python3 tests/index_cache.py
	timeout 300s python3 tests/workspace_symbols.py
	timeout 600s python3 tests/completion.py
	timeout 30s python3 tests/capabilities.py
	timeout 30s python3 tests/transport.py
	timeout 60s python3 tests/large_frames.py
	timeout 180s python3 tests/baseline.py --lean "$$(pwd)/tests/command" --output target/session.json --samples 2 --declarations 30 --edits 2 --regression --lifecycle-check
	timeout 180s python3 tests/semantic_tokens.py
	$(MAKE) check-acceptance
	$(MAKE) check-editors

.PHONY: audit
audit:
	lake -d audit build --wfail

.PHONY: check-acceptance
check-acceptance: build
	timeout 360s python3 tests/conformance.py
	timeout 300s python3 tests/recovery.py

.PHONY: check-protocol
check-protocol: build
	mkdir -p test-out
	lsp-touchstone check check-server --record-file test-out/strict.ndjson --open-file tests/fixtures/Dependency.lean --language-id lean4 --server-command-args target/debug/leansail server run-server --backend "$$(pwd)/native/.lake/build/bin/leansail-backend"

.PHONY: check-editors
check-editors: build
	timeout 360s python3 tests/editors.py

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
