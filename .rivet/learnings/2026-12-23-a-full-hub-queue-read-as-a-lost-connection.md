---
title: A full hub command queue was read as a lost connection, and stopped the app's backend
date: 2026-12-23
confidence: high
suggested_doc: hub-bus-control-plane
related_paths:
  - services/hub-rs/src/client.rs
  - services/hub-rs/src/runtime/connection.rs
  - apps/native/src/wire/backend.rs
promoted: false
---

# A full hub command queue was read as a lost connection, and stopped the app's backend

## Observation
With forty agents streaming, the hub's command queue (256) is often full. The
window's own next call was then refused by `try_send`, and `client.rs` took any
failed send for a lost connection. It looked like the hub dropping a slow reader,
but the hub never closed anything: the reader's queues only drop events. Before
blaming a slow consumer, log which side ended the connection.

The hub's own services use the same client, and the work queue, the sidebar
observer and the remote-dispatch observer end the hub when it goes.

`apps/native/tests/event_flood_hub.rs` needs the processors kept busy and the app
in use during the flood; on an idle machine the hub keeps up and nothing fails.
