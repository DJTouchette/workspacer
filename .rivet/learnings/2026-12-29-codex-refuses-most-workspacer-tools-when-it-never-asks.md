---
title: Codex refuses most Workspacer tools when it never asks
date: 2026-12-29
confidence: high
suggested_doc: claudemon-providers
related_paths:
  - services/claudemon/src/providers/codex/rpc.rs
  - services/claudemon/src/daemon/mcp_ask.rs
  - services/hub-rs/assets/mcp-tools.json
  - crates/workspacer-kernel/src/codex_access.rs
promoted: false
---

# Codex refuses most Workspacer tools when it never asks

## Observation
With `approvalPolicy: never` and a sandbox, Codex 0.180.0 decides an MCP call from the tool's annotations: `readOnlyHint: true` runs, an unannotated tool fails with "MCP tool call requires approval, but approval policy is never". Every other refusal looks different: a sandboxed command ends `failed` with "Command denied by sandbox", while a refused patch or escalation raises no app-server event at all and is only in the rollout JSONL. An omitted `approvalsReviewer` may be `auto_review`, where a model approves in the user's place.

## Impact
An agent at `workspace` cannot use `send_message` or `spawn_agent`, and a new tool that only reads must carry `readOnlyHint` or it is unusable there. Always send `approvalsReviewer: user` with a level that asks.

## Recommendation
Mark read-only tools as such (`scripts/mcp-catalog.py` checks the hub's). Check refusals against the real CLI with a stub model API, not from the schema, which does not show them.
