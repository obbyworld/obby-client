.DEFAULT_GOAL := help

# a Rust staticlib carries no dependencies of its own, so the platform's libraries come last
FFI_SYSTEM_LIBS := $(if $(filter Darwin,$(shell uname -s)),-framework CoreFoundation -framework Security,-lpthread -ldl -lm)
SMOKE = -Wall -Wextra -Werror -D_GNU_SOURCE -Ibindings/obby-ffi/include bindings/obby-ffi/tests/smoke.c
# a fresh environment for each command, holding the wheel we just built and nothing else
WITH_WHEEL = uv run --quiet --no-project --isolated --with target/python/*.whl
.PHONY: help install fix precommit check test test-features live snap snap-accept doc \
        fmt-check features portability header generated msrv deny dupes machete wasm python dart c-smoke ts-types types ts-check \
        examples site ci release-patch release-minor release-major

help: ## list available targets
	@grep -E '^[a-zA-Z0-9_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  %-14s %s\n", $$1, $$2}'

install: ## install the dev toolchain and git hooks
	cargo install cargo-nextest cargo-deny cargo-machete cargo-insta cbindgen wasm-pack --locked
	rustup toolchain install 1.90 --profile minimal
	rustup target add wasm32-unknown-unknown riscv32imac-unknown-none-elf
	uv tool install pre-commit
	pre-commit install

# --- inner loop ---

check: ## the one command to run after every change
	cargo clippy --workspace --all-targets --all-features -- -D warnings

test: ## unit, integration and doc tests
	# ts-rs generates one test per exported type, and they all write the same file, which only
	# holds together in one process. `make ts-types` runs them under cargo test for that reason
	cargo nextest run --workspace --all-features -E 'not test(/export_bindings_/)'
	cargo test --doc --workspace

test-features: ## the tests of the engine for the feature sets people build it with
	for f in std std,serde std,e2ee; do \
		cargo nextest run -p obby-client --no-default-features --features "$$f" || exit 1; \
	done

live: ## smoke test against the server in OBBY_LIVE_SERVER, over TLS
	cargo test -p obby-client --test live --all-features -- --ignored --nocapture

snap: ## replay the golden transcripts and show what changed
	cargo insta test --workspace

snap-accept: ## accept the changed snapshots, after reading the diff
	cargo insta accept

fix: ## autofix what is mechanical
	cargo clippy --workspace --all-targets --all-features --fix --allow-dirty --allow-staged
	cargo fmt --all

precommit: fmt-check check ## hook entry

# --- checks, which CI runs by the same names ---

fmt-check:
	cargo fmt --all -- --check

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps

portability: ## the core has to build for the browser and for a target without std
	cargo check -p obby-proto -p obby-client -p obby-wasm --all-features --target wasm32-unknown-unknown
	cargo check -p obby-proto -p obby-client --no-default-features --target riscv32imac-unknown-none-elf

features: ## every feature combination has to pass clippy, which --all-features hides
	cargo clippy -p obby-client --no-default-features -- -D warnings
	for f in std std,serde std,obby std,obby,voice std,obby,e2ee std,serde,obby,voice,e2ee; do \
		cargo clippy -p obby-client --no-default-features --features "$$f" --all-targets -- -D warnings || exit 1; \
	done
	cargo clippy -p obby-proto --no-default-features -- -D warnings
	cargo clippy -p obby-proto --no-default-features --features serde -- -D warnings

msrv: ## the crate must build on the rust-version in Cargo.toml
	cargo +1.90 check --workspace --all-features

deny: ## licence and advisory hygiene
	cargo deny check

dupes: ## find copy-pasted code
	npx --yes jscpd@4 crates/

machete: ## unused dependencies
	cargo machete

CORE_CHECKS = fmt-check check test test-features doc features portability msrv deny dupes machete generated
BINDING_CHECKS = wasm ts-check c-smoke python dart examples
ci: $(CORE_CHECKS) $(BINDING_CHECKS) ## everything CI runs

# --- bindings ---

header: ## regenerate the C header from the ffi crate
	cbindgen --config bindings/obby-ffi/cbindgen.toml --crate obby-ffi --output bindings/obby-ffi/include/obby_ffi.h

ts-types: ## regenerate the TypeScript definitions from the Rust types
	rm -rf crates/obby-client/bindings
	cargo test -p obby-client --features ts export_bindings
	cp crates/obby-client/bindings/obby.ts bindings/obby-wasm/src/types.d.ts
	rm -rf crates/obby-client/bindings bindings/obby.ts

types: ts-types ## regenerate the Python and Dart model types from the TypeScript definitions
	python3 scripts/generate-model-types.py

GENERATED = bindings/obby-ffi/include/obby_ffi.h bindings/obby-wasm/src/types.d.ts \
	bindings/obby-python/obby_client.pyi bindings/obby-dart/lib/src/model.dart
generated: ## fail when a generated file differs from what the Rust code says
	mkdir -p target
	cat $(GENERATED) >target/generated-before
	$(MAKE) header types
	cat $(GENERATED) | cmp target/generated-before -

wasm: ## browser and bun package
	wasm-pack build bindings/obby-wasm --target web --out-dir pkg
	# wasm-pack names the package after the crate, and npm shows the name a consumer types
	cd bindings/obby-wasm/pkg && npm pkg set name=obby-client
	# driver.ts is typechecked against ./pkg/obby_wasm.js in place (see ts-check); the emitted
	# driver.js ends up living beside obby_wasm.js instead, so the import path has to move with it
	npx --yes -p typescript@5 tsc --strict --target es2022 --lib esnext,dom \
	  --module es2022 --moduleResolution bundler --declaration \
	  --outDir bindings/obby-wasm bindings/obby-wasm/driver.ts
	sed 's#\./pkg/obby_wasm\.js#./obby_wasm.js#' bindings/obby-wasm/driver.js > bindings/obby-wasm/pkg/driver.js
	sed 's#\./pkg/obby_wasm\.js#./obby_wasm.js#' bindings/obby-wasm/driver.d.ts > bindings/obby-wasm/pkg/driver.d.ts
	rm bindings/obby-wasm/driver.js bindings/obby-wasm/driver.d.ts
	node scripts/package-driver.mjs
	# wasm-bindgen indents the generated types past the right edge of any screen
	npx --yes prettier@3 --log-level warn --print-width 100 --ignore-path /dev/null --write "bindings/obby-wasm/pkg/*.d.ts"
	@if command -v wasm-opt >/dev/null; then \
	  wasm-opt -O --enable-bulk-memory --enable-nontrapping-float-to-int \
	    bindings/obby-wasm/pkg/obby_wasm_bg.wasm -o bindings/obby-wasm/pkg/obby_wasm_bg.wasm; \
	  echo "optimised with $$(wasm-opt --version)"; \
	else \
	  echo "wasm-opt is not installed, shipping the unoptimised module"; \
	fi

c-smoke: ## drive the whole ABI from C with the static library and from C++ with the shared one
	cargo build -p obby-ffi
	cc -std=c11 $(SMOKE) target/debug/libobby_ffi.a $(FFI_SYSTEM_LIBS) -o target/obby-smoke
	./target/obby-smoke
	c++ -std=c++17 -x c++ $(SMOKE) -Ltarget/debug -lobby_ffi -Wl,-rpath,target/debug -o target/obby-smoke
	./target/obby-smoke

ts-check: ## typecheck a consumer and the driver, then run each against the built module
	npx --yes -p typescript@5 tsc --strict --noEmit --target es2022 --lib esnext,dom \
	  --module es2022 --moduleResolution bundler \
	  bindings/obby-wasm/tests/typecheck.ts bindings/obby-wasm/driver.ts
	node bindings/obby-wasm/tests/runtime.mjs
	node --test bindings/obby-wasm/tests/driver.mjs

site: ## build the documentation site into target/site
	scripts/build-docs.sh

python: ## cpython wheel, and its tests against the built one
	rm -rf target/python
	uvx 'maturin>=1.9,<2' build --manifest-path bindings/obby-python/Cargo.toml --out target/python
	$(WITH_WHEEL) python bindings/obby-python/tests/test_client.py
	$(WITH_WHEEL) --with mypy mypy --strict bindings/obby-python/tests/test_client.py

dart: ## dart package, which builds the C ABI through its build hook
	cd bindings/obby-dart && dart pub get && dart analyze && dart test

examples: ## run the full example of every README, after the bindings are built
	cargo build -p obby-client -p obby-ffi
	uv run --quiet --no-project --with websockets python scripts/check-readmes.py

release-patch: ## check, wait for CI, then tag the next patch version, which publishes everywhere
	scripts/release.sh patch

release-minor: ## the same for the next minor version
	scripts/release.sh minor

release-major: ## the same for the next major version
	scripts/release.sh major
