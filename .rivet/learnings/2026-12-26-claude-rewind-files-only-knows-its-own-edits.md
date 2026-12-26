---
title: Claude's own file rewind only knows the edits its file tools made
date: 2026-12-26
confidence: high
suggested_doc: session-lifecycle
related_paths:
  - services/claudemon/src/session/checkpoints/mod.rs
  - apps/native/src/ui/sessions/session_tools.rs
promoted: false
---

# Claude's own file rewind only knows the edits its file tools made

## Observation
Claude Code's `rewind_files` puts back copies it kept before its own Edit/Write calls. Files made or changed through the shell stay, and a hand edit made later in one of those files goes with no word. Its answer says success either way.

Workspacer's turn checkpoints are whole-tree snapshots, taken for every provider in a git folder, so they cover both, list what goes, and can be undone.

A checkpoint is of the folder, not the agent. `spells` in the checkpoint store says which other sessions were at work in the tree while a turn ran (`sharedWith`). A turn that is only waiting for an approval counts as at work, hence "may include".

## Impact
"Rewind files" opens the checkpoint restore when the message's turn has one. Claude's own rewind is the fallback (no git, turn already pruned) and has to say what it misses.

## Recommendation
Do not add a path that calls `rewind_files` without that warning.
