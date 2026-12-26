---
title: CI time went to lost caches and serial tests, not to the tests themselves
date: 2026-12-26
suggested_doc: auto-update-release-channel
related_paths:
  - .github/workflows/ci.yml
  - scripts/ci-changes.py
  - apps/native/.config/nextest.toml
  - tools/capability-source-check/src/index.rs
promoted: false
---

# CI time went to lost caches and serial tests, not to the tests themselves

## Observation
- Every job logged "No cache found". Each pull request saved its own Rust caches, which passed the repository's 10 GB limit, so GitHub threw away the ones on main that everyone can read.
- The native suite ran with `--test-threads=1` because tests in one process share GPUI and environment state. With a process for each test (cargo-nextest) all of them pass in parallel in under half the time.
- `tools/capability-source-check` took most of 30 minutes to copy the same functions and scopes over and over.
- A release build with full caches still takes as long as one without: the time is in our own crates, not the dependencies. The hub binary takes 680 s with one codegen unit and 391 s with 16, but grows from 50.5 to 61.7 MB.

## Impact
A pull request waited 60 to 90 minutes, most of it compiling the same code again.

## Recommendation
Only main saves caches (`save-if`; `scripts/test_ci_changes.py` checks it). Run Rust suites with `cargo nextest run`. A test that loads every processor on purpose needs `threads-required = "num-cpus"` in `.config/nextest.toml`.
