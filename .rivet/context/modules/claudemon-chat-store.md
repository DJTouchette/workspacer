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
`start_native_managed`, and from `reattach_shims` for an agent an earlier engine left
running. A log nobody opened is never saved.

The file can hold chats of a provider this version does not save: a later version ran on
it and was taken back. `save_chats_in` sets them aside (`ChatDb::leave_alone`): no reader
or writer finds them, so the session is shown from the provider's files as before, and the
later version goes on where it was. Only a delete from History takes them out.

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
chat counts on, and a taken-back message (`truncate_before_user`) leaves a hole,
as does a message shown before what was said earlier is known, which is then put behind it
(`before_message`: OpenCode after a restart). The
epoch is still new for every log, also after a rewind (so a reader that counts must go by
the sequence and not by the epoch alone), and clients reload on the `reset` delta that opening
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

The engine waits for `replayed` (`reattach_shims`) before it answers clients. A driver sends
it once the chat has all this engine was left: what is on record too, not only the replay.
Of an agent that died it waits for the driver's end (its `SessionStore` is dropped): the driver
lets go of the chat then, which would take a session's that was started again meanwhile.

No provider's tool call id is unique in a chat: some models count `call_0` anew every
turn. OpenCode's calls go by their part id, and an ACP `toolCallId` used again in a later
turn becomes `call_0#2` (`TranslateState::calls`).

A tool call is one item. An ACP agent may announce a call before it has its input
(OpenCode does), and may never say it or the call's status, so the item waits
(`TranslateState::held`) for the first `rawInput`, the call to run, end or ask, anything said
after it, five seconds, or the end of the turn or the driver. Input that comes later is put
into the item where it stands (`ConversationStore::give_input`), id and sequence as before,
and the item is written again (`Saved::changed`). No client is told: a delta can only add,
and a new epoch would send every client the whole chat. An open page shows the call without
its input until it reads the chat again.

A message is in the chat as soon as the driver has it, also while the agent still starts
or works. ACP and Antigravity are the exception: theirs shows when it is sent, or when it
never will be. What the agent does not have yet is on record for the next engine:

| Provider | Where | Left the record |
|----------|-------|-----------------|
| ACP, Antigravity | the sidecar (`Sidecar::record_queue`), with the number of messages sent by then | once sent |
| OpenCode | `unsent` in the server's engine record (`opencode/outbox.rs`) | before it is sent |
| Pi terminal | `sent` in the TUI's engine record (`pi/typed.rs`), marked before it is typed | once Pi wrote it into its file |
| Copilot | `history.jsonl` | see below |

After a power cut the chat tells what is on record as not got. In the sidecar the prompt at
work leads the queue (`at_work`): it is in the chat already, and was cut off. What OpenCode had been sent
and not begun to answer (`unread` there) it "may not have got": it can have come to that
without an engine.

An engine sends what is on record only when the engine right before it wrote that
(`AgentProcess::stint_before`: how many engines have been with this agent, by the shim's
count). Else another one, maybe an older release that knows no such record, drove the agent
in between, and the messages may have been said again: they are shown with a notice, never
sent. When the session ends with messages the agent did not take in, the chat says how
many (`providers::stopped_before`). `left_in` closes the driver's input before that, so a
message that comes still later is refused and not lost.

A resumed session may have more to say than its chat: OpenCode's server ended a turn that no
engine saw, or a Pi terminal's file is from before saved chats. Messages taken before that is
in the chat are held (`Held` in `opencode.rs`, `held` in `pi.rs`; on record all the same) and
shown behind it. If the session ends first, they are shown with their fate.

OpenCode gets one message at a time, the next once it says `message.updated` for the one
before: it stores messages that arrive together in any order.

Copilot's `history.jsonl` holds what a revive needs besides the chat (messages not sent
yet, the turn in flight, usage). A turn is written before its process starts
(`"r": false`) and again once it runs, so an engine that finds neither process nor shim
knows whether to run it again or to say in the chat that it was lost.

An engine from before saved chats also writes what was said
there. That is put in the chat once: all of it for a session without a chat, and for one that
ran under such an engine for a while the turns that began after the chat's end
(`turns_the_chat_lacks`). A turn this engine began and the older one finished is not
completed. The other providers' chats have no such copy: what was said while an older engine
ran stays missing, unless the agent still runs and its journal has it.

### An agent that died with its engine

After a power cut the journal in the dead shim's folder is the only place that has what
the agent said last. `reattach_shims` lets the driver replay it from the saved counts on,
as if the agent ran, against a scratch `SessionStore`; the session itself stays over.
`AgentProcess::Gone` stands for the process, and its `shutdown` removes the folder, after
the chat is on disk. Only for providers that leave something to read or to tell
(`providers::leaves_words`); the others keep the conversation themselves. A shim that
stopped its agent for want of an engine (30 minutes) leaves no folder, so that is lost.

### Last words

An agent gets a grace period to end, and what it says then belongs in the chat. A driver of
a provider that saves its chats calls `SessionStore::said_last_words` once it has read all of
it; the app's close waits for that (`wait_for_last_words`, 3 s at most) before `close_chats`.
A driver that never calls it makes every close take 3 s. The chat is saved before
(`save_chat`), also at the end of a session that was stopped. One that reads on after its
session shows as stopped (the Pi terminal and its file) says `is_ending` first, and a resume
waits for it (`last_driver_over`): two drivers over one source would add the same twice.

## Reading

`snapshot_window` (a page), `whole_chat` (search, hand-off, reactions) and
`summary_source` read the log and go on into the store where it ends. They may block;
`window_in_memory` never does and says what is missing. `Retained` in
`daemon/api/conversation.rs` is the one place that chooses between this and a provider's
file.

A chat that is there and cannot be read is an error (`read_window`, `whole_chat`,
`summary_source`; 500 over HTTP), never an empty chat. Where the live log has some of
what was asked for, that is served.

## Deleting

`POST /sessions/:id/forget` deletes the files, then the chat, then the row in `state.db`.
It notes itself in `begun_deletes` before the chat goes, and `Db::finish_deletes` finishes one
that was cut off there before the next start lists any session (unless the session was used
since). A session started again meanwhile keeps its chat: 409.
`delete_chat` hides the chat at once (`ChatDb::hidden`: no reader finds it), so the id can
start a new one meanwhile. `Deletion::finish` takes it out of the file:

| What happens | The delete | The chat |
|---|---|---|
| the disk or another writer refuses | fails with 500, the session stays in History | is back |
| `chats.db` cannot be opened, or is damaged there | goes on; the reply has `chat_left`, which the hub turns into a message | is noted and goes at the next start that can |
| another process is reading | goes on | is gone, its text leaves the `-wal` when the reader is done |

The rows are blanked (`secure_delete`), and the text is out of the files once
`wal_checkpoint(TRUNCATE)` emptied the log. That never waits: the `chat-writer` thread tries
again (`Saver::tidy`), after 1 s and up to every 30 s.

A trigger in `state.db` notes every deleted session in `deleted_sessions`, also when an
older engine deletes it. At start the noted chats are hidden before anything is read, and
the writer thread deletes them one by one and clears their notes. `open_chat` clears a note
that was left over; a chat opened under an id whose old chat is still in the file replaces
that in its first write. A mark in memory (`deleted`) keeps a driver that is still winding
down from starting the chat again; `open_chat` lifts it.

## A lost `state.db`

At start every chat with neither a row in `sessions` nor a note gets a stopped History row
(`restore_history`): provider, folder (`chats.cwd`), first prompt, prompt count, times. One in
which nothing was said is left out, as History never had it. A `state.db` that is empty or new
deletes nothing. Putting an old copy of `chats.db` back brings back what was deleted since.

## When it does not work

- A file that is damaged throughout, written by a later version (`user_version`), or missing
  or empty beside a `-wal` that is not (SQLite would throw that log away) is left as it is.
  Chats stay in memory.
- One damaged page costs the chats on it. Reading them is an error, and one that cannot be
  written is given up (`Saved::given_up`); the others go on.
- Two engines on one folder: a write compares the chat's revision with the one this engine
  last saw. On a mismatch it does not write and gives the chat up; opening the session again
  goes on from the file.

While the file cannot be opened, the conversation of a stopped session that may have a saved
chat is a 500 with the reason, not an empty one.

`chats_problem()` says all of it, and `GET /health` carries it in `x-workspacer-chats` (the
body stays `ok`). The same header is there while writes fail. The hub asks the embedded engine
(`EmbeddedClient::chats_problem`) and puts the text in the `sessionOpen` document as
`chatsProblem`; the native sidebar, `/m-next` and the terminal app's footer show it until
it is read. The terminal app without a hub (`--direct`) does not have it.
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
