---
title: Claude's plan is in ExitPlanMode's input only because the CLI puts it there
date: 2026-12-26
confidence: high
suggested_doc: claudemon-providers
related_paths:
  - services/hub-rs/src/cli/transcript.rs
  - apps/tui/src/types.rs
promoted: false
---

# Claude's plan is in ExitPlanMode's input only because the CLI puts it there

## Observation
With Claude Code 2.1.358 the model writes its plan to a plan file and calls `ExitPlanMode` with an empty input. The CLI reads the file and adds `plan` to the input, which is what the approval and the transcript's `tool_use` both carry.

## Impact
The transcript is enough to show a whole plan (`workspacer logs`, the TUI), with no read of the plan file. A stand-in API for trying plans must write that file first: an `ExitPlanMode` with the plan in its input alone shows an empty one.
