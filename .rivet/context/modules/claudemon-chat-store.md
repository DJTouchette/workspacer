---
title: claudemon Saved Chats (chats.db)
tags: [claudemon, rust, sqlite, conversation, persistence, reattach]
related_paths:
  - "services/claudemon/src/store/chats.rs"
  - "services/claudemon/src/store/chats/index.rs"
  - "services/claudemon/src/session/conversation/search.rs"
  - "crates/workspacer-kernel/src/search_text.rs"
  - "services/claudemon/src/session/conversation/mod.rs"
  - "services/claudemon/src/session/conversation/saving.rs"
  - "services/claudemon/src/session/conversation/source.rs"
  - "services/claudemon/src/session/conversation/stored.rs"
  - "services/claudemon/src/session/conversation/file.rs"
  - "services/claudemon/src/session/conversation/claude_file.rs"
  - "services/claudemon/src/session/conversation/import.rs"
  - "services/claudemon/src/session/conversation/tail.rs"
  - "services/claudemon/src/daemon/chat_import.rs"
  - "services/claudemon/src/providers/adapter.rs"
  - "services/claudemon/src/providers/acp/driver.rs"
owner: Damien Touchette
last_reviewed: 2026-12-31
---

# Saved chats

Chats are saved in `chats.db`, beside `state.db` (a database of another name, `x.db`, has
`x-chats.db`). It is the user's data, not a cache: no code deletes, renames or
recreates the file, and only a delete from History removes a chat.

| File | Knows |
|---|---|
| `store/chats.rs` | rows: schema, one writing and one reading connection, delete |
| `conversation/stored.rs` | how an item is a row: kind, body, size cap |
| `conversation/saving.rs` | who writes when; open, forget, delete, every read |
| `conversation/source.rs` | what a driver must say so nothing is saved twice or lost |
| `conversation/file.rs` | what of a provider's file a chat lacks |
| `conversation/claude_file.rs` | how Claude's transcript is read |
| `conversation/import.rs`, `tail.rs` | adding that to a chat nobody runs, or to a running terminal's |
| `daemon/chat_import.rs` | when: on demand, and all of History in the background |

## Which sessions are saved

`ProviderAdapter::saves_chats`: Claude (stream and terminal), Copilot, Antigravity,
OpenCode, Pi, ACP. Codex is still read from its own file. `open_chat` starts it, on the log and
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

Claude keeps a file that says more than the wire, so its driver counts nothing: a kill or a
missed record is made good from the transcript, by id (next section).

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

A message is in the chat as soon as the driver has it, also while the agent still starts
or works. ACP and Antigravity are the exception: theirs shows when it is sent, or when it
never will be. What the agent does not have yet is on record for the next engine:

| Provider | Where | Left the record |
|----------|-------|-----------------|
| ACP, Antigravity | the sidecar (`Sidecar::record_queue`), with the number of messages sent by then | once sent |
| OpenCode | `unsent` in the server's engine record (`opencode/outbox.rs`) | before it is sent |
| Pi terminal | `sent` in the TUI's engine record (`pi/typed.rs`), marked before it is typed | once Pi wrote it into its file |
| Copilot | `history.jsonl` | see below |

After a power cut the chat tells what is on record as not got. What OpenCode had been sent
and not begun to answer (`unread` there) it "may not have got": it can have come to that
without an engine.

An engine sends what is on record only when the engine right before it wrote that
(`AgentProcess::stint_before`: how many engines have been with this agent, by the shim's
count). Else another one, maybe an older release that knows no such record, drove the agent
in between, and the messages may have been said again: they are shown with a notice, never
sent. When the session ends with messages the agent did not take in, the chat says how
many (`providers::stopped_before`).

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

## Claude: the wire, the transcript and the import

The same item arrives by up to five ways: the live stream, the shim's replay, a terminal's
tail, the import, and a fork's copy. `items.source` names it (`stored::source_of`): `u:` a
user message's uuid, `m:` an assistant message's id, `k:` a reasoning block, `t:`/`r:` a tool
call and its result by the call's id. The uuid of a wire frame is the uuid of the row in the
transcript.

`FileReader` turns a provider's file into items; `Joining` decides what of it is new:

1. `FilePlace`: the chat holds the file up to this byte, and the 512 bytes before it are
   still the same. A file of the same length is not read at all.
2. `Place::tip`: the last record a driver heard, or the one a fork was made at. All
   before it was heard, or is not to be shown.
3. The ids. An item without one goes with the item before it.

An import only adds. A file that was cut, rewritten, moved or deleted never takes anything
out of the chat, and a new file (`/clear`, a resume with another id) goes on in the same
chat. What a rewind left behind stays in the transcript as a branch of the `parentUuid`
tree: `claude_file` leaves it out, and a rewind seen while the chat grows
(`Record::took_back`) takes the messages back from the chat too. A compaction adds its
summary as before and takes nothing away.

A live agent is heard on the wire; its transcript is read only when it was picked up and on
a resume. `is_driven` keeps the import off a chat somebody runs. Who opens a chat and an import
take turns (`All::step`), so neither adds what the other just did. A terminal session is only
in its transcript, so the tail (400 ms) puts it in the chat.

**Import.** `bring_up` runs before a chat nobody runs is read, searched, forked, handed on or
resumed. `spawn` walks History 10 s after the start, newest first, one session at a time,
with rests as long as its work, and again every hour or when asked. A part is at most 500
items or 4 MB and saves how far it got, so a kill costs one part. The source is the recorded
transcript, else one found by session id under the Claude accounts, else our copy.

`imports` in `chats.db` keeps why a session has no chat: `gone` (no file left) or `failed`
(tried again when opened or asked). A session that is being deleted is left alone
(`is_deleting`); a delete that a crash cut off is finished before the first import.
`GET /chats/import` is the state, `POST` clears the notes and starts. The hub has
`sessions.chatImport` and `sessions.importChats`, the CLI `workspacer import-chats`;
Session history shows it. Outside conversations are in no History, so none is read before
one is continued.

**Subagents.** The chat of a subagent has the key `session\0agent` (`child_chat`), a row of
its own with `agent_id`, and goes with its parent when that is deleted. It is brought up
from its file when it is read, and with its parent.

**What transcripts are still for:** resuming and forking (`claude --resume` reads its own
file), the import, usage, subagent status, and listing outside conversations. Our copies in
`transcripts/` stay for the same reason: Claude deletes its files after 30 days, a resume
needs one in its own format, and one that was never imported is imported from the copy. The
chat cannot replace them: it does not hold signatures, attachments or whole tool output.

An older engine reads the transcripts as before and never opens `chats.db`. What was said
under it is added when this one next reads the chat.

### Adding a provider with a file

Implement in its adapter: `saves_chats`; `chat_file(child)`, a `FileReader` whose items have
ids in `source_of`; `source_transcript` and `find_transcript`; `child_chat_files` if it has
subagents; `fork_plan` returning `ForkedChat::Of` (copy our chat up to a message) or
`ForkedChat::File`. Its driver tells `records_held` the id of each record it heard. Then
`Retained::Replayed`, `replay_transcript` and `idle.rs`' rows lose their last reader. Codex is
the one that is left.

## Reading

`snapshot_window` (a page), `whole_chat` (search, hand-off, reactions) and
`summary_source` read the log and go on into the store where it ends. They may block;
`window_in_memory` never does and says what is missing. `Retained` in
`daemon/api/conversation.rs` is the one place that chooses between this and a provider's
file.

A chat that is there and cannot be read is an error (`read_window`, `whole_chat`,
`summary_source`; 500 over HTTP), never an empty chat. Where the live log has some of
what was asked for, that is served.

## Searching

`GET /search` finds what was said in every saved chat: messages, replies, commands typed, and
the questions an agent put with their answers and notes (`search::said`; a `decision` item,
but not one that says a question was stopped before anyone saw it). Not what tools did,
notices, reasoning or context the hub adds, and not titles: `sessions.history` with a `query`
finds those. Questions in a chat that was imported from a transcript are tool calls there, and
are not found. `GET /sessions/:id/find` looks through all of one chat, tools too, and uses no
index; with `item` it names that match however many came after it.

`store/chats/index.rs` holds the index and its head comment says how it works: which message
has which three characters in a row, in parts of about 128 KB that are written once. What was
said after a chat's last part is read as it is, so a running chat is found at once and a
streamed reply is never indexed twice. Rules:

- **SQLite's FTS5 is not used.** Measured with 3.46.0: `secure-delete` with three-character
  tokens is slow and ends in a "malformed" index. A contentless table (`contentless_delete`,
  `detail=none`) works, but deleted words stay in the file until a merge, an older engine would
  leave a deleted chat in it, and there are no searches for two characters.
- Triggers in the file take a part out when an item in it is deleted or changed, in the same
  transaction, whichever engine does it. An engine that only adds leaves `chats.seq` ahead of
  `search_chats.seq`, which is how this one sees it.
- A trigger may only use what an older engine can run: no function of ours.
- A change of `fold`, of the pieces or of the kinds said needs `FORMAT` counted up. Chats of
  another format are indexed anew.
- The index is derived: a damaged one is made again, the chats stay. `quick_check` of its
  tables tells its damage from that of the chats, so damaged chats never cost a good index.
  One that lacks a table or a trigger at open is made anew as well.
- SQLite cannot drop a table with a damaged page. Those are renamed (`search_index_old_1`) and
  new ones made. Until the new index is whole, chats are read instead, so nothing is missed.
  `Writer::clear_old_indexes` takes a deleted chat out of the old tables too. Where it cannot,
  the delete keeps the chat's row as a note (`PiecesLeft`, `chat_left` in the reply), and each
  start tries again. Once everything is in the new index the old tables are dropped if they can be.
- Rows of `chats` are reused: a part also compares `created_at`.
- Clearing or cutting a tool's output in place (`UPDATE items`) does not touch the index: the
  trigger looks at the kinds that are said.

The thread `chat-index` does the work, one part at a time with the writer's lock held only to
write it. It waits for a chat to be quiet for 10 s, or for more than a part of new text. Until
it is through, answers carry `incomplete: {chats, damaged, importing, problem}`: `chats` of
those this answer went through were not looked at in full, and `damaged` cannot all be read. A
chat somebody works in all the time gets a part after 64 messages, so a search reads few
that are in none (5,000 at most, the chats used last first).

A search goes from the chat used last back until it has 200 matches, sorts those, and the cursor
goes on from there (`Place`). It holds when the search began and which chats the group has, so
nothing that matched then is left out because somebody wrote or deleted meanwhile: a chat used
since is looked through in the last group, where its matches may come a second time. Clients drop
doubles by session, agent and `item`. Each hit has the `cursor` after it, for a hub that shows
only a part of a page. A chat shows three matches at most; the last says `more: true`.

It reads through a connection that only searches use, on a blocking thread, and stops when its
request goes. That works for whoever asks the engine itself: a search through the hub runs to its
end, as the hub does not hear that nobody waits any more.

Matching is `workspacer_kernel::search_text`: case, accents, how Unicode spells a character
(NFC; NFKC for full- and half-width letters and ligatures) and ß or ss do not matter, every word
must be in one message, a digit at a word's edge matches whole numbers only. `m-next/js/search.js` has
the same rule to mark the words. A hit has `item` (the id `find` uses), `seq` and `rank`; the
order is `search_text::rank`, how well it matches and then how recent it is. `next` is a cursor.

The hub adds the linked machines (`live_controls/linked.rs`, see the
[remote page](../domains/remote-mobile.md)).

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
| its words are in a damaged part of the search index | goes on; `chat_left` | is gone, and those pieces are tried again at each start |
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
`chatsProblem`; the native sidebar and `/m-next` show it until it is read.
`state.db` keeps its version, and an older engine never opens `chats.db`.

The stored format is only ever added to. `stored.rs` pins every kind as version 1 wrote it.
A kind this version does not know stays in the file and is not shown.

## Verification

```bash
cd crates/workspacer-shim && cargo build --bins --examples
cd services/claudemon && cargo test --lib -- conversation claude_stream store::chats saved_chats api::search
cargo test --test saved_chats
```

`source/tests.rs` kills a fake engine at every point of a stream; `tests/saved_chats.rs`
does it to the real binary with `kill -9`. The agents there are stand-ins; `tests/support/agents.py`
speaks as OpenCode 1.19, Pi 1.12 and Copilot 1.0.129 were seen to. OpenCode and Pi run
without an account against any local OpenAI-compatible endpoint, which is how to check it
against a new version. Claude Code runs the same way with `ANTHROPIC_BASE_URL` and a made-up
key: kills, `/compact`, `/clear`, rewinds and forks were checked with 2.1.358.
