---
title: GPUI test debug_bounds is never cleared; extra redraws make absence asserts fail
date: 2026-12-09
confidence: high
related_paths:
  - apps/native/src/ui/tests/*.rs
  - apps/native/src/ui/kit/chrome.rs
  - vendor/gpui/src/window.rs
promoted: false
---

# GPUI test debug_bounds is never cleared; extra redraws make absence asserts fail

## Observation
vendor/gpui Frame::clear() does not clear debug_bounds, and frames double-buffer (rendered/next swap). An element drawn in both buffers keeps its debug_bounds forever, so `visual.debug_bounds(x).is_none()` only works if x was drawn in at most one frame. A `chrome::measure` callback that returns true (notify) on its first layout adds a redraw and broke `the_page_shows_one_chooser_at_a_time`'s project-picker absence check.

## Recommendation
Assert absence with state, not debug_bounds. Make measure callbacks return false when the measured bounds are only read on a later user action (e.g. menu anchors).
