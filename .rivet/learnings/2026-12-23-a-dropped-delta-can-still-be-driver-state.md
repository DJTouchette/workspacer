---
title: Streamed deltas are driver state until the next message starts
date: 2026-12-23
confidence: high
suggested_doc: agent-shim
related_paths:
  - services/claudemon/src/providers/claude_stream/driver.rs
  - services/claudemon/src/providers/claude_stream/translate.rs
  - services/claudemon/src/agent_shim.rs
promoted: true
---

# Streamed deltas are driver state until the next message starts

## Observation
A reattach replays a Claude agent's journal into a scratch conversation, so the text of its `content_block_delta` lines goes nowhere, and they are most of the journal. They still leave two marks on the driver: `message_began` (the first text of a message was seen) and `thinking_streamed` (whose thinking must not be shown again from the whole `assistant` block). An engine restarted in the middle of a message goes on from both. Dropping every delta makes that message's thinking appear a second time.

The next main-thread `message_start` with another id replaces both. A subagent's does not: its frames carry `parent_tool_use_id` and never reach that state.

## Impact
`WithoutSpentDeltas` keeps the deltas of the last message to start. The test compares it with a whole replay at every record of a journal, and again after the rest was fed live, which is where the difference shows.

## Recommendation
State that `handle_line` or `translate` takes from a delta and that outlives the next `message_start` must be added to the filter too.
