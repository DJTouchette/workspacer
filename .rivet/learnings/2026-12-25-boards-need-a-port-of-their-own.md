---
title: Boards are served from their own loopback port, because the built-in browser blocks the hub's
date: 2026-12-25
suggested_doc: mcp-tool-facade
related_paths:
  - services/hub-rs/src/services/boards/serve.rs
  - services/hub-rs/src/services/browser/sites.rs
  - apps/native/src/conversation/boards.rs
promoted: false
---

# Boards are served from their own loopback port, because the built-in browser blocks the hub's

## Observation
The built-in browser refuses the hub's own ports and opens other loopback ports without asking. A page on the bus port would never load. With `sandbox` and no `allow-same-origin`, each page has an opaque origin, so boards on one port cannot read each other.

The chat card is parsed from `publish_board`'s text (`published`, `id:`, `title:`). A long page's tool input is cut in the app's transcript, so its JSON does not parse there: the reply has to carry whatever the card needs.

## Impact
Serving boards from the hub's listener, or changing those reply lines, breaks opening them with no error in the hub's own tests.

## Recommendation
Keep the separate listener. Change `mcp/boards.rs` and `conversation/boards.rs` together.

Found only by running real agents: a hub row (`session_snapshots`) has no
`label`; the name a Session goes by comes from `snapshots::local_lookup` plus
`with_auto_title`. Phone screenshots are usually 780 or 1170 px wide, so tell a
phone by its shape. The app's browser pane is about 620 px wide by default:
check page layouts at that width, not only at 1000 and 390.

An agent follows what a guide shows more than what it says: charts landed one
under the other until the dashboard guide's example had two in a `grid`. Let
`page.js` draw what depends on width (charts), and refuse a table it cannot
read exactly: a wrong line is worse than a plain table.
