---
title: A conversation item nobody draws can still hide a chat's history
date: 2026-12-23
confidence: high
suggested_doc: claudemon-http-api
related_paths:
  - services/claudemon/src/session/conversation/tail.rs
  - services/claudemon/src/session/conversation/rows.rs
  - services/claudemon/src/providers/claude_stream/driver.rs
  - services/claudemon/src/daemon/api/conversation.rs
promoted: false
---

# A conversation item nobody draws can still hide a chat's history

## Observation
The tailer pushed one `usage` item per subagent row into the parent's log. No client reads them, but `limit`, `before` and the 5,000-item cap count items, so a few finished children filled the newest pages and evicted the messages. They also made `has_conversation` true for a log with nothing said in it. `seed_resumed_history` and `retained_conversation` both skip the transcript when it is, so usage that arrived before the seed left a resumed chat without its past.

A stream session's own turns never produce `usage` items. They come only from transcript rows: a terminal session's tail, or a replay. Nothing can depend on seeing one per request.

## Impact
Child spend stays out of the log and is counted by `session::usage` from the files. The parent's own items stay, because `landing/build-client.html` documents them and there is at most one per assistant row.

## Recommendation
Before adding an item kind, ask what a page made only of it looks like, and whether a log holding only it should count as a conversation.
