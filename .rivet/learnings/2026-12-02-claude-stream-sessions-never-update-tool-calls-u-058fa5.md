---
title: Claude stream sessions never update tool_calls/user_prompts/last_event
date: 2026-12-02
confidence: high
suggested_doc: session-lifecycle
related_paths:
  - services/claudemon/src/session/store/hooks.rs
  - services/claudemon/src/session/state/mod.rs
  - services/claudemon/src/providers/claude_stream/driver.rs
promoted: false
---

# Claude stream sessions never update tool_calls/user_prompts/last_event

## Observation
SessionStore hook ingest (services/claudemon/src/session/store/hooks.rs ~L143) returns early for Transport::Stream rows: it only copies transcript_path and runs claude_subagents::hook. SessionState::apply, which is the only place that increments tool_calls/user_prompts and sets last_event, never runs for them, and the stream driver has no store mutator that does it. Live /sessions on 2026-12-02: all 47 rows (2 claude stream, 45 codex stream) had tool_calls=0, user_prompts=0, last_event=null, transcript_path=null.

## Impact
Snapshot counters for stream sessions are always zero, not lagging. SessionState::is_empty_stopped's doc comment says stream runs hooks so counters are trustworthy, which is false; stopped Claude stream sessions may be hidden from the default /sessions list as 'empty'.

## Recommendation
Count prompts/tool_use in the claude_stream driver through a store mutator (like update_background_task_list), or treat counters as unknown for Transport::Stream in is_empty_stopped.
