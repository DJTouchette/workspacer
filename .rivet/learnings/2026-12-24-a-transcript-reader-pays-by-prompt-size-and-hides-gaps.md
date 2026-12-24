---
title: A transcript reader's price jumps at 100k tokens, and it hides gaps unless told
date: 2026-12-24
confidence: high
suggested_doc: claudemon-http-api
related_paths:
  - services/hub-rs/src/services/fleet/lookout/transcript.rs
  - services/claudemon/src/daemon/oneshot.rs
  - services/claudemon/src/daemon/embedded.rs
promoted: true
---

# A transcript reader's price jumps at 100k tokens, and it hides gaps unless told

## Observation
Live, on CLI 2.1.358, with stopped Claude chats (one real and short, one synthetic and 556 KB long):

- Haiku 5.5 reported $0.10 per million input tokens at 98,993 tokens and $0.50 at 101,073, for the whole prompt.
- A one-shot writes its prompt to the cache at up to twice the input price although nothing reads it again; `DISABLE_PROMPT_CACHING=1` stops that (Sonnet, 156k tokens: $0.62 to $0.32).
- With only a "[... n entries left out ...]" mark in the record, Haiku answered that something in the gap "never appears". Told in its instructions that the record is incomplete, it said it may be in the part left out.
- `claude --print --tools "" --strict-mcp-config` with an empty MCP config starts with `tools: []` and `mcp_servers: []` in its `init` event. `codex exec --sandbox read-only` gives no such proof (see the Codex fork learning).
- `EmbeddedClient` cut every `/oneshot` off at 30 s, although the hub gives a handoff brief 90 s.

## Impact
`transcript::MAX_RECORD` keeps an ask under 100k tokens, the prompt states the gap, the engine drops the answer of a CLI that does not report an empty tool list, and `/oneshot` now has its own command timeout.

## Recommendation
Measure the price step again when the default reader model changes.
