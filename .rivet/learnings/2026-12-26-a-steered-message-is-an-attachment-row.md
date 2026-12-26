---
title: A message Claude picks up while working is an attachment row, not a user row
date: 2026-12-26
confidence: high
suggested_doc: claudemon-providers
related_paths:
  - services/claudemon/src/session/conversation/rows.rs
  - services/claudemon/src/session/conversation/testdata/queued-command-2.1.358.jsonl
promoted: false
---

# A message Claude picks up while working is an attachment row, not a user row

## Observation
Claude Code 2.1.358 writes a message taken in mid-turn as `{"type":"attachment","attachment":{"type":"queued_command",…}}`. `prompt` is a string or a list of blocks, `source_uuid` is the id the message was sent with, and `commandMode` is `prompt` for a person's words and `task-notification` for a background task. Versions may also write a plain user row for the same message.

The live session shows it from the stream, so leaving the row out only shows once the transcript is read again: after a stop, a restart or a resume.

## Impact
Anything reading Claude transcripts must go through `rows::RowReader`, which reads both shapes and drops the repeat.

## Recommendation
To capture a new transcript shape, point the installed CLI at a local fake API (`ANTHROPIC_BASE_URL`) and copy the file it writes; the fixture was made that way.
