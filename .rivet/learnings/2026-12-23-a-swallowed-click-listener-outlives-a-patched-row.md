---
title: A once-only click listener outlives the gesture when rows are no longer rebuilt
date: 2026-12-23
confidence: high
suggested_doc: remote-mobile
related_paths:
  - services/hub-rs/assets/web/m-next/js/views/sessions.js
  - services/hub-rs/assets/web/m-next/js/ui.js
promoted: false
---

# A once-only click listener outlives the gesture when rows are no longer rebuilt

## Observation
A swipe added a `{ once: true }` click listener to swallow the click that ends
a drag. A finger's drag produces no click, so the listener waited and ate the
next real tap (Archive on the row just opened). Rebuilding the list on every
event used to hide this by throwing the element away. When elements are kept
across updates, anything hung on them needs its own end: here a 50 ms timeout.
`node scripts/test-mobile-next-list.mjs` (Playwright) covers it.
