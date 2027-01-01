---
name: spawn-agent
description: Ordinary-agent helper for spawning a bounded direct child and handling only that child's wakes. Do not use for Fleet Manager dispatches, tracked tasks, or workflows.
---

# Spawn an agent

This skill is for ordinary agents. Fleet Managers must follow the Fleet
workflow/task doctrine and must not use this skill to bypass it with
`trackTask:false`.

Use `spawn_agent` with `trackTask:false`; ordinary agents do not own Fleet
Manager tasks or workflows. The host derives your parent identity, so do not
invent or copy a `parentSessionId`.

Give the child one self-contained first message: objective, acceptance criteria,
verified files or findings, constraints, expected checks, and a concise delivery
summary. Set `cwd` to the project that owns the work. Use `worktree:true` for
code changes that need isolation; use the current checkout for read-only work or
when the user explicitly wants shared edits.

Honor an explicit provider or model choice. Supported providers are `claude`
(default), `codex`, `antigravity`, `copilot`, `opencode` and `acp` — check
`list_providers` before spawning on a non-default harness. Pass an explicitly
named model with its provider and `exactModel:true`; otherwise let the
configured default apply. Never broaden the child's task or external authority beyond
the user's request.

For Antigravity (`provider:"antigravity"`, backed by the `agy` CLI over stream
ACP): omit `transport` and `contextWindow` (Antigravity always uses stream
transport and rejects `contextWindow`). Omit `model` for the CLI default, or
pass an explicit model ID (either a base model ID with optional `effort` in
`low` | `medium` | `high` | `xhigh` | `max`, or a compound `<model>-<effort>`
ID) together with `exactModel:true`. Workspacer attaches its MCP tools and role
skills automatically, and `skipPermissions` maps to Antigravity's auto-approve
mode.

For an ACP agent the user configured (`provider:"acp"`): pass `acpAgent` with
the agent's id. `list_providers` returns one `acp` row per configured agent,
with its `acpAgent` id and `name`. Only the user's config chooses the agent's
command, so never try to pass one. Omit `transport` and `contextWindow`. Omit
`model` unless the user named one the agent lists.

After spawning, end your turn. Do not poll. Workspacer sends you the child's
progress, blocker/escalation, completion, and missed-wake catch-up events. Reply
with `send_message` when the child needs direction, and validate its reported
outcome before presenting it as complete. These wakes cover only your own direct
children; Fleet Manager broadcasts, task ownership, and handoff remain separate.

If you are the user's assistant (the Lookout role), all of this holds for you
too, though the sessions you start are the user's and have no parent: each one
reports to you when it finishes, waits on someone or has news, and again after
every message you send it. So never arm `notify_when` for one. `trackTask` is
off for you already.

If the user's assistant started you, your final message and your
`report_progress` notes go to it. An agent you start reports to you, not to the
assistant, and you count as finished only once your own agents are.
