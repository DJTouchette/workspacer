---
title: The hub's session observer is serial, so whatever it waits for or rereads delays every session
date: 2026-12-22
confidence: high
suggested_doc: session-lifecycle
related_paths:
  - services/hub-rs/src/services/sessions/service.rs
  - services/hub-rs/src/services/launch/agent_lifecycle.rs
  - services/hub-rs/src/services/fleet/task_store.rs
  - services/claudemon/src/daemon/embedded.rs
promoted: false
---

# The hub's session observer is serial, so whatever it waits for or rereads delays every session

## Observation
`Sessions::observe` turns every engine update into `sessions.snapshot` on one task. Two costs in it grew with an install's age rather than its load: `TaskStore::observe_batch` parsed and cloned the whole dispatch history for every update, even when no session had a task, and `Lifecycle::reconcile` waited for the lock a launch holds from start to finish. With 600 old launches and 600 attempts, 40 sessions and 4 clients, a snapshot took 35 ms (p50) after a message instead of 6 ms. Neither shows on a fresh data directory.

`data/agent-launches.json` keeps one record per launch ever made and a fresh launch rewrites all of it four times, each with an fsync. Records now keep their serialized form, but the writes remain.

## Impact
The observer reads the history only when an attempt names one of its sessions, and calls `reconcile_soon`, which queues behind a launch instead of waiting for it. `reconcile_soon` takes its place in the fair lock before returning: a resume asked for later must still find the stopped life's credential revoked. The embedded engine runs provider calls (`/oneshot`, `/providers/*/models`) in their own lane, because eight of them used to hold back every command.

## Recommendation
Benchmark hub changes against an aged data directory, not an empty one. In the observer, never await `Lifecycle.operations`, and never read a whole store per update. A new engine route that waits for a provider CLI belongs in `is_provider_command`.
