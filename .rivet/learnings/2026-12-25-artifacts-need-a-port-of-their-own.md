---
title: Artifacts are served from their own loopback port, because the built-in browser blocks the hub's
date: 2026-12-25
suggested_doc: mcp-tool-facade
related_paths:
  - services/hub-rs/src/services/artifacts/serve.rs
  - services/hub-rs/src/services/browser/sites.rs
  - apps/native/src/conversation/artifacts.rs
promoted: false
---

# Artifacts are served from their own loopback port, because the built-in browser blocks the hub's

## Observation
The built-in browser refuses the hub's own ports and opens other loopback ports without asking. A page on the bus port would never load. With `sandbox` and no `allow-same-origin`, each page has an opaque origin, so artifacts on one port cannot read each other.

The chat card is parsed from `publish_artifact`'s text (`published`, `id:`, `title:`). A long page's tool input is cut in the app's transcript, so its JSON does not parse there: the reply has to carry whatever the card needs.

## Impact
Serving artifacts from the hub's listener, or changing those reply lines, breaks opening them with no error in the hub's own tests.

## Recommendation
Keep the separate listener. Change `mcp/artifacts.rs` and `conversation/artifacts.rs` together.
