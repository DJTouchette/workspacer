# Workspacer monorepo — top-level orchestrator.
#
#   apps/native       GPUI client (Rust/cargo)  — the app: what `make dev`,
#                                                 `make package` and releases build
#   apps/tui          wks-tui (Rust/cargo)      — the terminal client
#   services/claudemon  Claude session daemon (Rust/cargo)
#   services/hub-rs     shared Rust backend and standalone launcher
#   crates/workspacer-kernel  shared kernel (ids, enums, bus consts) the Rust crates path-depend on
#
# The release version is the root VERSION file (see scripts/check-version.mjs).
#
# Each component also builds on its own from its directory; these targets just
# delegate so you have one entry point from the repo root.

TUI       := apps/tui
NATIVE    := apps/native
CLAUDEMON := services/claudemon
HUB       := services/hub
HUB_RUST  := services/hub-rs
KERNEL    := crates/workspacer-kernel

.PHONY: dev dev-tui run-tui install install-native \
        build build-hub build-claudemon build-tui \
        build-cli test test-hub test-tui test-claudemon test-kernel \
        claudemon-routes docs-drift package package-native clean \
        dev-native run-native build-native test-native \
        dev-native-local run-native-local build-native-local bench-native-switch bench-native-long-chat \
        package-native-linux package-native-appimage package-native-macos package-native-windows check-version \
        landing-shots

## dev: run the native app (debug build) with its embedded Rust backend.
##      Same as `make dev-native-local`; nothing else has to be running.
##      ARGS="--keep-running" minimizes the window on close.
dev: dev-native-local

## dev-tui: run wks-tui (debug); builds the Rust services first. The TUI
##          defaults to the hub bus (auto-starting the Rust backend); pass
##          `ARGS="--direct"` for the standalone claudemon-direct path.
dev-tui: build-hub
	cd $(CLAUDEMON) && cargo build
	cd $(TUI) && cargo run -- $(ARGS)

## run-tui: run wks-tui (release); builds Rust services + tui first.
##          Defaults to the bus; `ARGS="--direct"` for claudemon-direct.
run-tui: build-claudemon build-hub build-tui
	cd $(TUI) && cargo run --release -- $(ARGS)

## dev-native: run the native GUI against an already running hub.
##             ARGS="--bus wss://host/bus --token-file /path/to/token" for remote.
##             Demo data is opt-in only: ARGS="--demo".
##             Use dev-native-local to own an embedded backend instead.
dev-native:
	cargo run --locked --manifest-path $(NATIVE)/Cargo.toml -- $(ARGS)

## dev-native-local: run the native GUI with its shared in-process Rust backend.
##                   ARGS="--keep-running" minimizes the window on close.
##                   No standalone claudemon executable is needed.
dev-native-local:
	cargo run --locked --manifest-path $(NATIVE)/Cargo.toml -- --local $(ARGS)

## run-native: build and launch the release native GUI against the running hub.
run-native: build-native
	cargo run --locked --release --manifest-path $(NATIVE)/Cargo.toml -- $(ARGS)

## run-native-local: build and launch the release GUI with its embedded backend.
run-native-local: build-native-local
	cargo run --locked --release --manifest-path $(NATIVE)/Cargo.toml -- --local $(ARGS)

## build-native: build the native GUI binary (existing-hub or embedded mode).
build-native:
	cd $(NATIVE) && cargo build --locked --release --bin wks-native

## build-native-local: build the native binary and all required local services.
build-native-local: build-native

## package: build the native app's download for this OS into
##          apps/native/target/package/ (Linux tar.gz, macOS .dmg, Windows
##          installer).
package: package-native

package-native:
	@case "$$(uname -s)" in \
	  Linux) $(MAKE) package-native-linux ;; \
	  Darwin) $(MAKE) package-native-macos ;; \
	  *) $(MAKE) package-native-windows ;; \
	esac

## package-native-linux: release build packed as a tar.gz with a per-user
##             installer (apps/native/target/package/). Linux only.
package-native-linux:
	$(NATIVE)/scripts/package-linux.sh

## package-native-appimage: the Linux tar.gz, then an AppImage made from it
##             (pinned appimagetool, downloaded once). Linux only.
package-native-appimage: package-native-linux
	$(NATIVE)/scripts/package-appimage.sh

## package-native-macos: release build as Workspacer.app in a .dmg
##             (apps/native/target/package/). macOS only.
package-native-macos:
	$(NATIVE)/scripts/package-macos.sh

## package-native-windows: Workspacer-Setup-<version>-x64.exe
##             (apps/native/target/package/). Windows x64 only; needs NSIS and
##             NATIVE_CRT_DIR (see apps/native/scripts/package-windows.mjs).
package-native-windows: build-native build-rust-backend build-shim-windows build-tui-windows
	node $(NATIVE)/scripts/package-windows.mjs

## build-shim-windows: wks-shim.exe beside wks-native.exe, where the Windows
##             payload takes it from. Built in its own directory so its .cargo
##             config (static C runtime) applies.
.PHONY: build-shim-windows
build-shim-windows:
	cd crates/workspacer-shim && cargo build --locked --release
	node -e "require('fs').copyFileSync('crates/workspacer-shim/target/release/wks-shim.exe', '$(NATIVE)/target/release/wks-shim.exe')"

## build-tui-windows: wks-tui.exe beside wks-native.exe, for the same payload.
.PHONY: build-tui-windows
build-tui-windows:
	cargo build --locked --release --manifest-path $(TUI)/Cargo.toml
	node -e "require('fs').copyFileSync('$(TUI)/target/release/wks-tui.exe', '$(NATIVE)/target/release/wks-tui.exe')"

## check-version: VERSION must hold a single release version.
check-version:
	node scripts/check-version.mjs

## landing-shots: retake the website's pictures (landing/shots) from the real app and
##             phone page. Linux only; landing/capture-shots.sh lists what it needs.
##             WKS_NATIVE_BIN uses an app that is already built.
landing-shots:
	[ -n "$$WKS_NATIVE_BIN" ] || (cd $(NATIVE) && cargo build --locked --bin wks-native)
	landing/capture-shots.sh

## test-native: native UI/protocol tests and embedded-engine lifecycle regression.
test-native:
	cd $(NATIVE) && cargo test --locked --features ui-tests
	cd $(CLAUDEMON) && cargo test --locked --test embedded

## bench-native-switch: parent/child chat switching cost, dense fixtures.
##                      Controller latency + hub reads per switch, then the
##                      GPUI update/frame cost (test platform: no text shaping
##                      or GPU). PROFILE=release for an optimized build;
##                      the dev profile is unoptimized and much slower.
PROFILE ?= dev
bench-native-switch:
	cd $(NATIVE) && cargo run --locked --profile $(PROFILE) --bin native-harness -- bench-switch
	cd $(NATIVE) && WKS_NATIVE_BENCH_SWITCH=10 cargo test --locked --profile $(PROFILE) --features ui-tests --bin wks-native bench_switch_frames -- --nocapture

## bench-native-long-chat: opening, scrolling, streaming into and paging a long
##                         chat. PROFILE=release for an optimized build. Real
##                         text shaping on Linux, no GPU.
bench-native-long-chat:
	cd $(NATIVE) && cargo run --locked --profile $(PROFILE) --bin native-harness -- bench-long-chat --items 3000
	cd $(NATIVE) && WKS_BENCH_REAL_TEXT=1 WKS_NATIVE_BENCH_LONG_CHAT=250 cargo test --locked --profile $(PROFILE) --features ui-tests --bin wks-native bench_long_chat -- --nocapture

## install: build the native app and install it for the current user
##          (Linux: ~/.local, or PREFIX=...; removable with wks-native-uninstall).
##          The native app has no dependencies to install first. On macOS and
##          Windows use `make package` and open the .dmg / run the installer.
INSTALL_STAGE := $(NATIVE)/target/package/install-stage
install: install-native

install-native:
	@case "$$(uname -s)" in \
	  Linux) ;; \
	  *) echo "make install is Linux-only: run 'make package' and open the result from apps/native/target/package/" >&2; exit 1 ;; \
	esac
	@set -e; \
	archive=$$($(NATIVE)/scripts/package-linux.sh | tail -n 1); \
	rm -rf $(INSTALL_STAGE); mkdir -p $(INSTALL_STAGE); \
	tar -xzf "$$archive" -C $(INSTALL_STAGE); \
	(cd $(INSTALL_STAGE)/workspacer-*-linux-* && ./install.sh); \
	rm -rf $(INSTALL_STAGE)

## build: build every component
build: build-hub build-claudemon build-tui build-native

build-hub: build-rust-backend

.PHONY: test-hub-rust test-hub-reference test-hub-parity hub-migration hub-vocabulary test-native-rust hub-mcp-catalog
hub-mcp-catalog:
	python3 scripts/mcp-catalog.py --write

.PHONY: check-hub-mcp-catalog
check-hub-mcp-catalog:
	python3 scripts/mcp-catalog.py --check
	python3 -B -m unittest discover -s scripts -p 'test_mcp_catalog.py' -v
test-native-rust:
	cargo test --locked --manifest-path $(NATIVE)/Cargo.toml --no-default-features --features rust-hub
test-hub-rust:
	cargo test --locked --manifest-path $(HUB_RUST)/Cargo.toml

# Optimized without the cross-crate pass releases add: that pass is most of the
# build and only makes the hub faster, so a budget kept here holds in a release.
.PHONY: test-hub-latency
test-hub-latency:
	CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo test --locked --release --manifest-path $(HUB_RUST)/Cargo.toml --test bus_latency -- --ignored --nocapture

# Optional historical oracle: validation fails before any compiler runs unless
# WKS_HUB_REFERENCE_ROOT names the pinned, clean historical repository checkout.
test-hub-parity:
	python3 scripts/hub-reference.py parity

hub-migration:
	python3 scripts/hub-migration.py check

.PHONY: check-hub-capability-parameters
check-hub-capability-parameters:
	cargo fmt --manifest-path tools/capability-source-check/Cargo.toml --check
	cargo test --locked --manifest-path tools/capability-source-check/Cargo.toml
	cargo run --locked --manifest-path tools/capability-source-check/Cargo.toml -- --root . --check

.PHONY: check-hub-rust-windows-platform
check-hub-rust-windows-platform:
	cargo check --manifest-path tools/windows-contract-check/Cargo.toml --target x86_64-pc-windows-gnu --tests

.PHONY: check-hub-rust-assets
check-hub-rust-assets:
	node scripts/check-retained-plugin-assets.mjs
	python3 scripts/mcp-catalog.py --check
	python3 scripts/generate-rust-launch-assets.py --check
	python3 scripts/test-generate-rust-launch-assets.py
	node scripts/generate-rust-brain-capabilities.cjs --check
	python3 scripts/gen-mobile-tokens.py --check
	python3 scripts/test-gen-mobile-tokens.py
	node scripts/check-mobile-next-assets.mjs
	node --test scripts/test-changelog-section.mjs
	node scripts/test-mobile-next-fleet.mjs
	node scripts/test-link-update-cards.mjs
	node --no-warnings scripts/test-mobile-next-bus.mjs
	node --no-warnings scripts/test-mobile-next-store.mjs
	node --no-warnings scripts/test-mobile-next-starting.mjs
	node --no-warnings scripts/test-mobile-next-sending.mjs
	node --no-warnings scripts/test-mobile-next-changes.mjs
	node --no-warnings scripts/test-mobile-next-commit.mjs
	node --no-warnings scripts/test-mobile-next-pulls.mjs
	node --no-warnings scripts/test-mobile-next-push.mjs
	node --no-warnings scripts/test-mobile-next-triage.mjs
	node --no-warnings scripts/test-mobile-next-tickets.mjs
	node --no-warnings scripts/test-mobile-next-transcript.mjs
	node --no-warnings scripts/test-mobile-next-lines.mjs
	node --no-warnings scripts/test-mobile-next-usage.mjs
	node --no-warnings scripts/test-mobile-next-machines.mjs
	node --check services/hub-rs/assets/web/sw.js
	node --check services/hub-rs/assets/web/m-next/sw.js

# Read-only comparison; explicit export is available through hub-reference.py.
hub-vocabulary:
	python3 scripts/hub-reference.py vocabulary-check

## build-cli: build the standalone shared Rust backend.
build-cli: build-rust-backend

build-claudemon:
	cd $(CLAUDEMON) && cargo build --release

build-tui:
	cd $(TUI) && cargo build --release

## test: run all test suites
test: test-hub test-claudemon test-tui test-native test-kernel

## test-hub: shared Rust backend and standalone CLI.
test-hub:
	cargo test --locked --manifest-path $(HUB_RUST)/Cargo.toml

## test-hub-reference: explicit pinned historical Go oracle, never a live backend.
test-hub-reference:
	python3 scripts/hub-reference.py test

test-claudemon:
	cd $(CLAUDEMON) && cargo test

test-tui:
	cd $(TUI) && cargo test

## test-kernel: the shared kernel crate, including the bus-vocabulary drift check.
test-kernel:
	cargo test --locked --manifest-path $(KERNEL)/Cargo.toml

## claudemon-routes: regenerate contracts/claudemon-routes.json from the two
##                    axum routers in services/claudemon/src/daemon/{api,hook}.rs.
##                    The fixture is the SERVED half of the claudemon HTTP seam:
##                    capspec's caller sweep and apps/tui's mock_server both read
##                    it, so a hand-edited copy is a caller guard checking a list
##                    nobody serves. Run this after adding or deleting a route.
claudemon-routes:
	cd $(CLAUDEMON) && UPDATE_CLAUDEMON_ROUTES=1 cargo test --lib routes_contract

## docs-drift: informational scan for stale maturity wording in component READMEs
docs-drift:
	bash scripts/check-doc-drift.sh

## clean: remove build artifacts across components
clean:
	rm -rf release
	rm -f $(HUB)/hub $(HUB)/hub.exe $(HUB)/mcp $(HUB)/mcp.exe $(HUB)/brain $(HUB)/brain.exe \
	      $(HUB)/workspacer $(HUB)/workspacer.exe $(HUB)/claudemon $(HUB)/claudemon.exe
	cd $(CLAUDEMON) && cargo clean
	cd $(TUI) && cargo clean
	cd $(NATIVE) && cargo clean

.PHONY: hub-mcp-inventory
hub-mcp-inventory:
	cargo run --manifest-path $(HUB_RUST)/Cargo.toml --bin wks-hub -- --mcp-inventory

.PHONY: hub-capability-inventory
hub-capability-inventory:
	cargo run --manifest-path $(HUB_RUST)/Cargo.toml --example capability_inventory

.PHONY: build-rust-backend
build-rust-backend:
	cargo build --release --manifest-path $(HUB_RUST)/Cargo.toml --bin workspacer-rust

.PHONY: test-tui-rust-backend
## test-tui-rust-backend: exercise the TUI client against an already-built real Rust backend.
# Explicit probe; normal TUI unit tests do not require a backend executable.
test-tui-rust-backend:
	@test -n "$(WKS_RUST_BACKEND_BIN)" || (echo "Set WKS_RUST_BACKEND_BIN to an absolute built workspacer-rust executable" >&2; exit 1)
	WKS_RUST_BACKEND_BIN="$(WKS_RUST_BACKEND_BIN)" cargo test --locked --manifest-path $(TUI)/Cargo.toml daemons::backend_smoke::real_rust_backend_calls_events_reconnect_and_owned_shutdown -- --ignored --exact --nocapture

.PHONY: check-retained-plugin-assets
check-retained-plugin-assets:
	node scripts/check-retained-plugin-assets.mjs
