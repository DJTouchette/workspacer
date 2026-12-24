---
title: A mid-turn fork reads the source's cache, misreads its last turn and inherits its bill
date: 2026-12-24
confidence: high
suggested_doc: claudemon-providers
related_paths:
  - services/claudemon/src/providers/claude_stream/ask.rs
  - services/hub-rs/src/services/fleet/lookout/ask_fork.rs
promoted: true
---

# A mid-turn fork reads the source's cache, misreads its last turn and inherits its bill

## Observation
Live, on CLI 2.1.357 with Opus 5.6 and full-access sources forked while they worked:

- `--resume <id> --fork-session` with the source's own launch reads its cache whatever the permission mode: 160,695 tokens read and 392 written, from a `bypassPermissions` source into a `dontAsk` fork.
- The CLI closes the unfinished turn in the copy. A call with no result is reported as interrupted, and an assistant line "No response requested." is added. A fork that is not told this says the work was cut short or the turn had ended.
- `result.total_cost_usd` starts from the last `cost-state` row in the source's transcript (written when a CLI exits), so for a session that was ever resumed it includes everything spent before: $1.748 for an ask that cost $0.065.
- An SDK `PreToolUse` hook registered in `initialize` refuses calls from a source launched with `--dangerously-skip-permissions`, MCP tools included.

## Impact
The question's framing explains both artefacts, and `saved_cost` subtracts the inherited total. Without a readable transcript no cost is given.

## Recommendation
Re-check the four points when the supported CLI version moves. They are the CLI's behaviour, not a documented contract.
