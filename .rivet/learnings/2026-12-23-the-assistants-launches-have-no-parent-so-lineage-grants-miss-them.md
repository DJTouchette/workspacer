---
title: The assistant's launches have no parent, so lineage access grants miss them
date: 2026-12-23
confidence: high
suggested_doc: agent-spawn
related_paths:
  - services/hub-rs/src/services/launch/spawn_plan.rs
  - services/hub-rs/src/services/launch/agent_spawn.rs
  - services/hub-rs/src/mcp.rs
promoted: false
---

# The assistant's launches have no parent, so lineage access grants miss them

## Observation
Sessions the Lookout (Juno) starts belong to the user, so its parent claim is stripped at launch. `agents.childFullAccess` and `agents.fleetFullAccess` key on the parent, so neither ever applied to them or to the Lookout itself. `agents.lookout.fullAccess` (default true) covers both. The coordinator learns that the Lookout asked only from the claim it strips, so the MCP facade must forward `parentSessionId` on a local spawn and strip it only for a Peer (`hub:`) launch.

## Impact
Stripping the parent earlier (in the facade, say) silently brings the approval prompts back. Jobs, forks, reviews and rejoined threads are left out on purpose.
