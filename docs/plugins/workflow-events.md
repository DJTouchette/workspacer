# Workflow telemetry on the bus

The hub polls Claude Code's on-disk workflow artifacts for each session it
tracks and produces live per-run / per-agent state. That state is also published
onto the hub event bus (source `brain`), so the rules engine — or any plugin that
subscribes to `workflow.*` — can react to it.

Events are published **only on transitions**, never on every watcher tick, so the
bus stays quiet during a long run.

## Event types

| Type | When | Notable `data` fields |
| --- | --- | --- |
| `workflow.started` | a run is first seen running | `runId`, `name`, `description`, `phases`, `agents`, `cwd`, `sessionId`, `startedAt` |
| `workflow.completed` | a run finishes ok | `runId`, `name`, `durationMs`, `totalTokens`, `totalToolCalls`, `agents`, `cwd` |
| `workflow.failed` | a run fails | same shape as `workflow.completed` |
| `workflow.agent.finished` | one agent in a run reaches `done` or `failed` | `runId`, `agentId`, `label`, `model`, `status`, `durationMs`, `tokens`, `toolCalls`, `phaseTitle`, `cwd` |

All payloads carry `sessionId` and `cwd` so rules can route a notification or
`focus_agent` command back to the originating agent.

## What is *not* here (and why)

- **Agent attention** (needs-approval / question / input / Stop) is already on the
  bus: every `sessions.snapshot` row carries the session's `mode` and its
  `last_event` (the latest hook name). Match those events instead. (The retired
  `sessions.stateChanged` carried the same facts; its only publisher was the
  Electron app's claudemon link, removed with the app.)
- **Cost / budget** is covered by the rules engine's `sessions.snapshots` poll loop, which
  synthesizes `agents.poll` events carrying `costUSD`. See the `over-budget` rule.

## Example rules

The bundled `rules.json` ships these disabled by default — flip `enabled` to turn
them on:

```json
{
  "id": "workflow-completed",
  "name": "Notify when a workflow run finishes",
  "enabled": true,
  "when": { "event": "workflow.completed" },
  "do": [
    { "type": "notify", "title": "Workflow done: {{data.name}}", "body": "{{data.totalTokens}} tokens in {{data.cwd}}" }
  ]
}
```

```json
{
  "id": "workflow-agent-failed",
  "name": "Alert when an agent inside a workflow fails",
  "enabled": true,
  "when": { "event": "workflow.agent.finished", "match": { "status": "failed" } },
  "do": [
    { "type": "notify", "title": "Agent failed: {{data.label}}", "body": "{{data.phaseTitle}} — {{data.cwd}}" }
  ],
  "cooldownMs": 2000
}
```

## Wiring (for reference)

```
WorkflowArtifacts::scan()               (hub; polls each session's Claude workflow files)
  → Telemetry::update()                 [transition diff]
    → sessions service workflow_update() → merges the row, publishes sessions.snapshot
      → hub.publish_wait(workflow.*)    → bus subscribers, e.g. the rules engine on "workflow.*"
```

Source: `services/hub-rs/src/services/fleet/workflow_artifacts/` (`mod.rs` polls,
`telemetry.rs` diffs) and `workflow_update` in
`services/hub-rs/src/services/sessions/service.rs`. The deleted Electron app
emitted the same events from `hubTelemetry.ts`.
