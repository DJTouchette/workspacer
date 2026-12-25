---
title: The sidebar's rules live in the kernel, and the phone draws the hub's answer
date: 2026-12-24
confidence: high
suggested_doc: session-lifecycle
related_paths:
  - crates/workspacer-kernel/src/sidebar/mod.rs
  - services/hub-rs/src/services/sessions/sidebar/mod.rs
  - services/hub-rs/assets/web/m-next/js/sidebar.js
  - apps/native/src/ui/sessions/sidebar.rs
promoted: false
---

# The sidebar's rules live in the kernel, and the phone draws the hub's answer

## Observation
Native and `/m-next` had each grown their own list: 35 differences, from section order to the words for the same state. The rules are now pure functions over a `Row` trait in the kernel. Native still runs them itself, because it draws while its hub is unreachable; the hub runs them for the phone as `sidebar.get` and `sidebar.changed`.

## Impact
A rule added to a client only is a new difference. The hub reads its own sparse rows, native reads rows it has merged, so the same rule can still see different facts: `contracts/sidebar-cases.json` is what catches that. Ids differ too: a linked machine's session is `hub:<peer>/<id>` in native and the bare id plus `host` on the phone.

## Recommendation
Change the kernel, then rewrite the cases and read the diff. On the phone, an indent or any other style belongs on a row's wrapper: a swipe moves the row through its own `style`, and an update that writes that attribute stops the swipe.
