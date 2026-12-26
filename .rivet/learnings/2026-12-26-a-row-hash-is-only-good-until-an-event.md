---
title: A held row hash is only good until an event touches the row
date: 2026-12-26
confidence: high
suggested_doc: hub-federation
related_paths:
  - services/hub-rs/src/services/sessions/sidebar/mod.rs
  - services/hub-rs/src/services/sessions/service/fleet_list.rs
  - services/hub-rs/src/federation.rs
promoted: false
---

# A held row hash is only good until an event touches the row

## Observation
`sessions.snapshots {known}` answers `same` when the row still hashes to what the caller last read. A client that also folds `sessions.snapshot` events can hold something else by then: read idle, hear "working", miss "idle" on a full queue. The peer's row is the one that was hashed, so it says `same`, and the client keeps "working" for good. An answer can also be older than an event that overtook it.

## Impact
The repair read after a lost event is exactly the one this breaks.

## Recommendation
Drop a row's hash when an event for it is folded, and fold events that arrived during a read again after its answer. Native reads peers whole today; do both there if it moves to `known`.
