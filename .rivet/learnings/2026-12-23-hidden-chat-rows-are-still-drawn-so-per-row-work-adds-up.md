---
title: Rows folded into a work card are still drawn, so per-row lookups add up
date: 2026-12-23
confidence: high
suggested_doc: hotspots
related_paths:
  - apps/native/src/conversation/tool_preview.rs
  - apps/native/src/ui/conversation/transcript.rs
promoted: false
---

# Rows folded into a work card are still drawn, so per-row lookups add up

## Observation
Every transcript row stays a list item; those folded into a card draw as zero-height items. When a card is one line (Simple mode), hundreds of them fit in the viewport and each is rendered on every frame. `group_span` walked the whole run for each row: a 300-call run cost about 18 ms a frame.

## Recommendation
In `render_chat_row`, look groups up with `group_of`, which works all of them out once per view (`group_spans`). Keep `group_span` for single lookups. After changing how rows group, call `regroup_chat`, not `remeasure_chat`: child cards are pinned to the last row of a group.
