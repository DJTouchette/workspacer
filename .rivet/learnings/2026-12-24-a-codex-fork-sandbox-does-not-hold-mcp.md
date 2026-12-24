---
title: A read-only Codex fork's sandbox does not hold MCP calls
date: 2026-12-24
confidence: medium
suggested_doc: claudemon-providers
related_paths:
  - services/claudemon/src/providers/codex/rpc.rs
  - services/claudemon/src/daemon/api/ask_fork.rs
promoted: false
---

# A read-only Codex fork's sandbox does not hold MCP calls

## Observation
Against the real `codex app-server` 0.180.0, WITHOUT a login: no model turn ran. The source was a full-access thread with injected history; "mid-turn" was a running `thread/shellCommand` turn, not a model turn.

- `thread/fork` with `sandbox: read-only`, `approvalPolicy: never` from a `danger-full-access` source reports a `readOnly` policy without network. `command/exec` under that policy could read, but not write or reach the network.
- A client's `mcpServer/tool/call` on such a fork ran the MCP tool, which wrote a file. The sandbox does not cover MCP servers. Whether the approval policy stops a MODEL's MCP call was not tested.
- `experimentalPredictionMode` (documented as maximizing prompt-cache reuse) refuses a `sandbox` override and inherits full access. `thread/settings/update` to `readOnly` was accepted afterwards, before any turn.
- An ephemeral fork needed `excludeTurns: true`. It wrote no rollout and was not in `thread/list`. With `config.thread_unload_delay_secs: 0`, `thread/unsubscribe` closed it; without, it was still loaded 1.5 s later. `thread/delete` refuses it.
- Forking mid-turn let the source's command finish. The copy gets a `<turn_aborted>` message: "The previous turn was interrupted on purpose."

## Impact
A sandbox override alone is not enough to hold a Codex `ask_fork` read-only. `lookout.askFork` still refuses Codex.

## Recommendation
With a logged-in Codex, test a model's MCP and Workspacer calls on a fork, and what each lock costs in cached tokens, before building it.
