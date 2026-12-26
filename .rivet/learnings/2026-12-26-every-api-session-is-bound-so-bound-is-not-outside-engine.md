---
title: Every session spawned through the API is bound to an engine, native ones included
date: 2026-12-26
confidence: high
suggested_doc: session-lifecycle
related_paths:
  - services/claudemon/src/execution.rs
  - services/claudemon/src/session/store/lifecycle.rs
  - services/claudemon/src/daemon/api/input.rs
promoted: false
---

# Every session spawned through the API is bound to an engine, native ones included

## Observation
`engines.bound(id)` is `Some` for native sessions too, so it does not tell an outside engine's session from ours; `engines.pausable(id)` does. A store built by hand in a unit test has no binding, so a check on `bound` passes there and does nothing in the real daemon.

A new managed row reads `Input` before its driver registers a prompt channel (after the CLI's `--version` probe and process start). `POST /message` waits for that (`driver_started`); the store itself still answers `NoWrapper`.

## Impact
Test start-up races through a real spawn (`services/hub-rs/tests/auto_titles.rs`), on a cold hub: once the version probe is cached, the window is too short to hit.
