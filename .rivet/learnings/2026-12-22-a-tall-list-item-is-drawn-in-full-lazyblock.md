---
title: gpui::list draws a visible item in full; tall rows need LazyBlock
date: 2026-12-22
confidence: high
suggested_doc: hotspots
related_paths:
  - vendor/gpui-component/src/lazy_block.rs
  - vendor/gpui-component/src/text/text_view.rs
  - apps/native/src/ui/conversation/transcript.rs
promoted: false
---

# gpui::list draws a visible item in full; tall rows need LazyBlock

## Observation
The transcript list skips rows that are off screen, but a row that shows at all is built, laid out and painted whole. The earlier parts of a switched conversation are one row (up to 400 items each) and cost about 230 ms per frame; a 60 KB streaming reply cost about 20 to 80 ms. GPUI also drops a TextView's parsed state on the first frame it is not drawn, so scrolling back parsed again on the UI thread.

## Impact
Anything unbounded put inside one transcript row makes every frame slow while any part of the row is visible.

## Recommendation
Give each unbounded child a `gpui_component::LazyBlock` with one shared `BlockHeights`, and drop the heights when the content changes. Do not test this with `rendered_fills`: painting already skips fills outside the content mask, so old code passes. Assert on `gpui_component::blocks_built()`. Measure with `make bench-native-long-chat`; without `WKS_BENCH_REAL_TEXT` text shaping is a no-op.
