---
title: Native UI tests only compile with --features ui-tests
date: 2026-12-09
confidence: high
suggested_doc: tui-client
related_paths:
  - apps/native/src/ui.rs
  - apps/native/Cargo.toml
promoted: false
---

# Native UI tests only compile with --features ui-tests

## Observation
apps/native `cargo test` / `cargo check --tests` without `--features ui-tests` silently skips src/ui/tests (gated `#[cfg(all(test, feature = "ui-tests"))]` in src/ui.rs): the bin target reports ~51 passing tests and rc=0 even when the UI tests would not compile.

## Recommendation
Check and test native UI changes with `cargo test --locked --no-fail-fast --features ui-tests --bin wks-native --lib -- --test-threads=1` (the CI command).
