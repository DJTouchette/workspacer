---
title: Guessed row heights must be corrected before the frame is painted
date: 2026-12-23
confidence: high
suggested_doc: hotspots
related_paths:
  - vendor/gpui-component/src/lazy_block.rs
  - vendor/gpui/src/elements/list.rs
  - vendor/gpui/src/elements/img.rs
  - apps/native/src/ui/tests/switched_chat.rs
promoted: false
---

# Guessed row heights must be corrected before the frame is painted

## Observation
`gpui::list` anchors scrolling to an item and an offset inside it. A height that changes inside a tall item, above that offset, moves the text the reader is on. Correcting it on the next frame shows as a jump, so `LazyBlock` asks the list to lay out again in the same frame (`Window::relayout_list_item`). The point to hold is the top of the *last* frame while it is still in view, not the new top: scrolling up uncovers unmeasured blocks above the old top.

Decoded images and their atlas tiles are released only when no window's element state holds them and every window has presented. Dropping a tile earlier can panic in the Blade atlas.

## Impact
Remembering heights without this makes scrolling up through unseen rows jump.

## Recommendation
For a column of many rows inside one list item use `BlockHeights::begin_estimated` and end the column with `heights.end()`. When testing positions, call `Window::clear_debug_bounds()` before each frame: `debug_bounds` keeps elements that are gone. The test platform draws no frame when an image finishes decoding; notify the view.
