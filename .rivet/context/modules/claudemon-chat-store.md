---
title: claudemon Saved Chats (chats.db)
tags: [claudemon, rust, sqlite, conversation, persistence, reattach]
related_paths:
  - "services/claudemon/src/store/chats.rs"
  - "services/claudemon/src/session/conversation/mod.rs"
  - "services/claudemon/src/session/conversation/saving.rs"
  - "services/claudemon/src/session/conversation/source.rs"
  - "services/claudemon/src/session/conversation/stored.rs"
  - "services/claudemon/src/providers/adapter.rs"
  - "services/claudemon/src/providers/acp/driver.rs"
owner: Damien Touchette
last_reviewed: 2026-12-31
---

# Saved chats

Most agents keep no transcript the engine can read, so their chats are saved in
`chats.db`, beside `state.db` (a database of another name, `x.db`, has
`x-chats.db`). It is the user's data, not a cache: no code deletes, renames or
recreates the file, and only a delete from History removes a chat.

| File | Knows |
|---|---|
| `store/chats.rs` | rows: schema, one writing and one reading connection, delete |
| `conversation/stored.rs` | how an item is a row: kind, body, size cap |
| `conversation/saving.rs` | who writes when; open, forget, delete, every read |
| `conversation/source.rs` | what a driver must say so nothing is saved twice or lost |

## Which sessions are saved

`ProviderAdapter::saves_chats`: Copilot, Antigravity, OpenCode, Pi, ACP. Claude and
Codex are still read from their own files. `open_chat` starts it, on the log and
before the driver runs: from `handle_managed` (`load_chat`, off the runtime) through
`start_native_managed`, and from `open_picked_up` for an agent an earlier engine left
running. A log nobody opened is never saved.

A driver uses a source (below) before its provider answers `true` there, or every
reattach saves the replay again.

`open_chat` also adds the decisions `state.db` has and the chat lacks: they are recorded
at once, the chat a moment later. `set_decisions` goes before it.

## Writing

`push` never waits for the disk. The live log is the queue: a saved log knows up to
which sequence it is on disk (`Saved::seq`), and the `chat-writer` thread writes what
all logs gained, in one transaction, 400 ms after the first change (at once from 1000
unwritten items). A streamed reply is one row, rewritten as it grows. A failed write
moves no mark, so the next one takes it along, with pauses doubling to 30 s.

- A log drops its oldest items (over 5000) only once they are on disk, up to 20,000
  unsaved ones; beyond that they are lost, logged, and `history_truncated` is set.
- `forget` means free memory. The log goes once it is written; while the disk refuses
  it stays and is read from memory.
- `flush_chats` waits until everything pushed is on disk. `close_chats` does it once
  more at shutdown, after the drivers wound down, and stops the writer.
- A push after the log is gone goes on the saved chat (`log_to_append_to`), without
  a `reset`, so clients keep what they show.

Tool results, command output and every string in a tool's input are stored up to
128 KiB (start and end). What was said is never cut. In memory everything is whole.

## Numbers and epochs

An item's id is the sequence it was first pushed at, and names it for good: a resumed
chat counts on, and a taken-back message (`truncate_before_user`) leaves a hole. The
epoch is still new for every log, so clients reload on the `reset` delta that opening
sends (the newest 5000 items). With no log, a chat is named by `idle_epoch`: a hash of
its row and revision, kept in memory, so `ready` and a read agree without the disk.

`first_seq` is the oldest item there is, saved ones included: page back until it.

## A driver and its source

An agent outlives the engine under a shim, and the next engine replays its journal. A
driver takes a handle with `from_source(session, life)` and wraps each record in
`begin(Step::Said)` / `end()` and each message it sends in `begin(Step::Sent)` / `end()`.
The counts are saved in the transaction of the items they stand for, and never in the
middle of a record; what the same life already gave the chat is dropped on replay. The
rules are at the top of `source.rs`. Easy to get wrong:

- Count every record, also those that mean nothing, exactly as
  `agent_shim::journal_lines` cuts them. A line the replay cut short arrives live and is
  the next one.
- The two counts are separate because the engine and the shim can order an agent's line
  and a message sent at that moment differently.
- Call `caught_up` when the replay ends. A message saved but never journaled would
  otherwise swallow the next one.
- End a `Sent` step after the write, so a message the agent never got is not saved.
- Whether to listen to an agent that recites its history (`session/load`) is
  `had_messages`, never `has_conversation`: the log may hold only an error.
- `tool_running`, `has_reasoning` and `last_reply` look at the agent's present life only.
- Records that carry their own time give it with `happened_at`, so a replay does not
  date them to the restart.

What is a life, and a record, per provider:

| Provider | Life | Told apart by |
|----------|------|---------------|
| ACP, Antigravity, Pi headless | the process | lines of the journal, messages sent |
| Copilot | the process of one turn | lines of that turn's journal |
| Pi terminal | the path of its session file | lines of the file, read from the start each time |
| OpenCode | its session and the server process | the server's ids (`opencode/taken.rs`), not counts |

OpenCode has no journal. After a reattach the driver subscribes to `/event`, then asks for
the message list and adds what `Taken` does not find in the chat. A text the server is
still writing is empty in that list and follows when it is done. The life names the
OpenCode session (`source_life`), so a resume goes on in it when the server still has it.
Pi goes on under `--session-id`. Where the agent's own conversation is gone, the driver
puts a notice in the chat.

No provider's tool call id is unique in a chat: some models count `call_0` anew every
turn. OpenCode's calls go by their part id, and an ACP `toolCallId` used again in a later
turn becomes `call_0#2` (`TranslateState::calls`).

A message that waits behind a running turn is not in the chat until it is sent. ACP and
Antigravity write theirs into the sidecar (`Sidecar::record_queue`) with the number of
messages sent by then, so the next engine sends each once. If the agent ends first they
are shown as the user's messages, with a notice that it never got them.

Copilot's `history.jsonl` holds what a revive needs besides the chat (messages not sent
yet, the turn in flight, usage). A turn is written before its process starts
(`"r": false`) and again once it runs, so an engine that finds neither process nor shim
knows whether to run it again or to say in the chat that it was lost. Its text is shown only for a session without a chat: one
that an engine from before saved chats left running.

### An agent that died with its engine

After a power cut the journal in the dead shim's folder is the only place that has what
the agent said last. `reattach_shims` lets the driver replay it from the saved counts on,
as if the agent ran, against a scratch `SessionStore`; the session itself stays over.
`AgentProcess::Gone` stands for the process, and its `shutdown` removes the folder, after
the chat is on disk. Only for providers that speak in the journal
(`providers::speaks_in_journal`); the others keep the conversation themselves. A shim that
stopped its agent for want of an engine (30 minutes) leaves no folder, so that is lost.

## Reading

`snapshot_window` (a page), `whole_chat` (search, hand-off, reactions) and
`summary_source` read the log and go on into the store where it ends. They may block;
`window_in_memory` never does and says what is missing. `Retained` in
`daemon/api/conversation.rs` is the one place that chooses between this and a provider's
file.

## Deleting

`POST /sessions/:id/forget` deletes the row in `state.db`, then the chat. A trigger
notes every deleted row in `deleted_sessions` (also when an older engine deletes it),
and `delete_noted_chats` works that list off, right away and at each start, clearing an
entry only when the chat is gone. So a crash in between, a rollback and a file that
could not be opened are all the same case. An empty or new `state.db` deletes nothing.

`secure_delete` blanks the rows and `wal_checkpoint(TRUNCATE)` empties the log, so the
text is not in either file afterwards. A mark in memory (`deleted`) keeps a driver that
is still winding down from starting the chat again; `open_chat` lifts it.

## When it does not work

A file that is damaged, or written by a later version (`user_version`), is left as it is:
chats stay in memory as before, `chats_problem()` says why, and `GET /health` carries it in
`x-workspacer-chats` (the body stays `ok`). The same header is there while writes fail.
The hub asks the embedded engine (`EmbeddedClient::chats_problem`) and puts the text in
the `sessionOpen` document as `chatsProblem`; the native sidebar and `/m-next` show it
until it is read.
`state.db` keeps its version, and an older engine never opens `chats.db`.

The stored format is only ever added to. `stored.rs` pins every kind as version 1 wrote it.
A kind this version does not know stays in the file and is not shown.

## Verification

```bash
cd crates/workspacer-shim && cargo build --bins --examples
cd services/claudemon && cargo test --lib -- conversation::sav conversation::source conversation::stored store::chats saved_chats
cargo test --test saved_chats
```

`source/tests.rs` kills a fake engine at every point of a stream; `tests/saved_chats.rs`
does it to the real binary with `kill -9`. The agents there are stand-ins; `tests/support/agents.py`
speaks as OpenCode 1.19, Pi 1.12 and Copilot 1.0.129 were seen to. OpenCode and Pi run
without an account against any local OpenAI-compatible endpoint, which is how to check it
against a new version.
