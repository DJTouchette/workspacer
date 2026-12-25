---
title: A launch can settle after its window has moved on
date: 2026-12-24
confidence: high
suggested_doc: agent-spawn
related_paths:
  - apps/native/src/launch/launch_controller.rs
  - apps/native/src/launch/state.rs
  - services/hub-rs/src/services/launch/agent_spawn.rs
promoted: false
---

# A launch can settle after its window has moved on

## Observation
`launch.spawn` answers only once the worktree's setup commands have run, up to minutes later. Native's `creating`/`shown`/`spawn_receipt` describe one launch, so a slow one held Settings and the next launch, and its answer moved the selection. The hub now says `launch.progress` as each setup command starts, and native moves that launch to `ControllerLoop::background` on the first one.

## Impact
More than one session can be shown early. Code that asks "is this the session being launched" must go through `launches_shown()`/`launching()`, never compare `launch.shown` alone: roster reads would drop the background row, and reads the hub refuses would go out for it. The launch's outcome comes through `LaunchState::late`, not the receipt, which was already given.

## Recommendation
A failed background launch gives back its task, folder and name; its ticket references and pull request review are not restored. The event reaches only callers that may `launch.spawn`, since it carries a command from the owner's config.
