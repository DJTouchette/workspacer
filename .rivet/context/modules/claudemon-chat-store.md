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
  - "services/claudemon/src/session/conversation/children.rs"
  - "services/claudemon/src/session/conversation/counts.rs"
  - "services/claudemon/src/providers/opencode/children.rs"
  - "services/claudemon/src/providers/copilot/children.rs"
  - "services/claudemon/src/session/conversation/stored.rs"
  - "services/claudemon/src/session/conversation/beside.rs"
  - "services/claudemon/src/session/conversation/linked.rs"
  - "services/claudemon/src/session/conversation/links.rs"
  - "services/claudemon/src/daemon/api/items.rs"
  - "contracts/schemas/chat-item.schema.json"
  - "services/claudemon/src/session/conversation/file.rs"
  - "services/claudemon/src/session/conversation/claude_file.rs"
  - "services/claudemon/src/session/conversation/codex_file.rs"
  - "services/claudemon/src/session/conversation/follow.rs"
  - "services/claudemon/src/session/conversation/import.rs"
  - "services/claudemon/src/session/conversation/amend.rs"
  - "services/claudemon/src/session/conversation/doubles.rs"
  - "services/claudemon/src/session/conversation/tail.rs"
  - "services/claudemon/src/session/unsent.rs"
  - "services/claudemon/src/daemon/chat_import.rs"
  - "services/claudemon/src/providers/adapter.rs"
  - "services/claudemon/src/providers/acp/driver.rs"
  - "services/claudemon/src/providers/codex/messages.rs"
  - "services/claudemon/src/providers/codex_rollout.rs"
owner: Damien Touchette
last_reviewed: 2027-01-02
---

# Saved chats

Chats are saved in `chats.db`, beside `state.db` (a database of another name, `x.db`, has
`x-chats.db`). It is the user's data, not a cache: no code deletes, renames or
recreates the file. A chat goes by a delete from History or, when the user set a period, by
its age, which is the same delete (*How long chats are kept* below).

| File | Knows |
|---|---|
| `store/chats.rs` | rows: schema, one writing and one reading connection, delete |
| `conversation/stored.rs` | how an item is a row: kind, body, size cap |
| `conversation/saving.rs` | who writes when; open, forget, delete, every read |
| `conversation/source.rs` | what a driver must say so nothing is saved twice or lost |
| `conversation/children.rs` | chats of subagents whose driver hears them |
| `conversation/counts.rs` | prompts, tool calls and the first prompt of a session |
| `conversation/linked.rs` | the items for what an agent made or touched, and the `error` field |
| `conversation/beside.rs` | when those go into the chat |
| `conversation/links.rs` | the pull requests and tickets in messages, and that a chat names each thing once |
| `conversation/file.rs` | what of a provider's file a chat lacks |
| `conversation/turns.rs` | putting Codex's turns in order that a driver heard only a part of |
| `conversation/claude_file.rs`, `codex_file.rs` | how Claude's transcript and Codex's rollout are read |
| `conversation/import.rs` | adding that to a chat nobody runs |
| `conversation/amend.rs` | changes in the middle of a chat: a late result, a rewind |
| `conversation/doubles.rs` | what an engine from before saved Claude and Codex chats added a second time |
| `conversation/tail.rs`, `follow.rs` | adding it to one that runs: a Claude terminal's, and Codex's |
| `daemon/chat_import.rs` | when: on demand, and all of History in the background |
| `conversation/retention.rs` | how long chats are kept: what was agreed, what is due, what may go |
| `conversation/trim.rs` | what is taken out of old tool output, and what never is |
| `daemon/retention.rs` | doing it, backups and their import; the `/chats/retention` and `/chats/backup` routes |
| `store/chats/aging.rs`, `backup.rs` | the rows for that |

## Which sessions are saved

Those of every managed provider. `open_chat` starts it, on the log and
before the driver runs: from `handle_managed` (`load_chat`, off the runtime) through
`start_native_managed`, and from `reattach_shims` for an agent an earlier engine left
running. A log nobody opened is never saved.

The file can hold chats of a provider this version does not save: a later version ran on
it and was taken back. `save_chats_in` sets them aside (`ChatDb::leave_alone`): no reader
or writer finds them, so the session is shown from the provider's files as before, and the
later version goes on where it was. Only a delete from History takes them out. They never
expire, but are in a backup. An empty provider is not known, which is no reason to set a
chat aside, and is never saved.

A driver that replays or recites anything on a reattach uses a source (below), or every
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

## What is beside what was said

Every kind, its fields and its reason is in `contracts/schemas/chat-item.schema.json`, and a
test fails when it and `ConversationItem` differ. Boards, pull requests, tickets, files and
started agents (`Linked`) come from the hub (`POST /sessions/:id/items`, which ends in
`put_beside`) or from what was said (`beside::Derive`). Easy to get wrong:

- A chat names each board, pull request, ticket and agent once, and again only for more: a
  stronger action, or a newer revision (`links.rs`). So whoever adds one need not look first, and
  the hub may send it twice. What is only in the store is read for that once, and again after a cut.

- They wait until the message that streams is over (`message_over`, or the next item that ends
  it). One pushed into it would split it for good.
- What the hub sends is said once, by nobody else. So `POST /sessions/:id/items` answers after
  the write (`save_now`, 2 s at most), and what waits for a message is saved with the chat's place
  (`Cursor::waiting`): the next engine puts it in once it opens the chat and the message is over.
  What follows from a message needs none of this: it is written together with the message's end.
- Everything that adds items without `push` (a followed file, turns put in order, a late result)
  goes through `with_derived` or `derive_new`. An import does not: its chat is an old one.
- They have no source id, so a file that is read again never finds or replaces them.
- A reader that looks for the last reply skips kinds it does not know
  (`workspacer_kernel::chat_item`): a later version adds more.
- Do not raise `user_version` for a new kind. An older engine keeps the row and hides it.

## Numbers and epochs

An item's id is the sequence it was first pushed at, and names it for good: a resumed
chat counts on, and a taken-back message (`truncate_before_user`) leaves a hole,
as does a message shown before what was said earlier is known, which is then put behind it
(`before_message`: OpenCode after a restart). The
epoch is still new for every log, also after a rewind (so a reader that counts must go by
the sequence and not by the epoch alone), and clients reload on the `reset` delta that opening
sends (the newest 5000 items). With no log, a chat is named by `idle_epoch`: a hash of
its row and revision, kept in memory, so `ready` and a read agree without the disk.

A number is told at once and written up to 400 ms later, so a killed engine has given out
numbers that are not in the store, and readers go on from them (`since`; agents through
`get_conversation`'s `sinceSeq`, with no epoch). What the next engine adds to such a chat is
therefore numbered from its own start (microseconds since 2026, `saving::Before`): higher
than all that was given out. So ids have holes of any size: never count with their
difference, nor take `first_seq + n` for the nth item. The first item is always 1, and a
chat nobody adds to keeps its place. Chats begun by the running engine count 1, 2, 3.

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

Claude and Codex keep a file that says more than the wire, so their drivers count nothing: a
kill or a missed record is made good from the file, by id (next sections).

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
| Claude, Codex, and terminals with them | the `unsent` table (`session/unsent.rs`), before the API answers | once the agent is known to have it |

What Claude's CLI was sent is in its shim's journal: the next engine sends what is not. For
Codex the rollout or a turn tells that it has a message, for a terminal its transcript. A
prompt hook only says that Claude began with it: if it dies before it writes that down, the
chat tells the message as in doubt. What was on its way to these two (`Step::Handed`, `Typed`) when the engine went
is not sent again: if nothing tells that they have it, the chat says so. What waits for a
terminal's turn waits for its `Stop` hook, or for what stands in for a missed one
(`session/missed_ends.rs`, see session-lifecycle).

After a power cut the chat tells what is on record as not got. In the sidecar the prompt at
work leads the queue (`at_work`): it is in the chat already, and was cut off. What OpenCode had been sent
and not begun to answer (`unread` there) it "may not have got": it can have come to that
without an engine. So can Claude and Codex with what was on its way to them.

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

### Subagents a driver hears

Claude, Codex and Antigravity keep a file of each subagent, and its chat is brought up from
that ("Subagents" below). Copilot and OpenCode tell everything on the wire of the
parent, so their drivers push it under the child's key (`child_chat`): `open_child`, push,
`close_child`. Nobody is told of these items, a client reads the chat when it looks at it.
`get_subagent_conversation` reads what is there and asks for a file only where there is one.

- **Copilot** (1.0.129): every frame of a subagent has its `agentId` at the top level, the
  task it was given (`user.message`) included. `copilot/children.rs` reads them as a session
  of its own, each child a source with its own count in the life of the turn's process. In the
  background a child goes on after the parent's first answer, in the same turn.
- **OpenCode** (1.19.6): a subagent is a session with a `parentID`, and `/event` tells of every
  session on the server. `opencode/children.rs` keeps the family and one `Taken` per child.
  After a join a task of its own asks for `/session/:id/children` and the messages of each
  (`catch_up`): a saved chat may end in the middle, so none is skipped. The driver does not wait; what
  such a child says meanwhile is held until its list is in. The row is the child's session; the `task` call names it in
  `state.metadata.sessionId` only once it runs, and only then there is a row.
- **ACP** has no such thing: a subagent is a tool call like any other. `opencode acp` 1.19.6
  names the child only in the `rawOutput` of the finished call and never tells its steps. Nothing
  is listed rather than guessed.

## How much a session was used

`counts.rs` counts user messages and tool calls as they enter the log (`save_soon`, which every
way in passes), so a replay or a resume counts nothing twice. The totals are in `chats.prompts` and
`chats.tool_calls`, written with the items, never fall, and go on over a cut. A chat from before
those columns counts what it holds. They reach the session's row (`set_use_store`, `raise_use`) and,
when there is none, `state.db`. At start, History rows without a first prompt get it from their chat
(`count_earlier`). Claude's driver counts for itself (`UseTally`), and a subagent's words are not
its parent's. A fork counts the part of its source that it begins with.

## An agent that died with its engine

After a power cut the journal in the dead shim's folder is the only place that has what
the agent said last. `reattach_shims` lets the driver replay it from the saved counts on,
as if the agent ran, against a scratch `SessionStore`; the session itself stays over.
`AgentProcess::Gone` stands for the process, and its `shutdown` removes the folder, after
the chat is on disk. Only for providers that leave something to read or to tell
(`providers::leaves_words`); the others keep the conversation themselves. A shim that
stopped its agent for want of an engine (30 minutes) leaves no folder, so that is lost.

### Last words

An agent gets a grace period to end, and what it says then belongs in the chat. A driver calls
`SessionStore::said_last_words` once it has read all of it; the app's close waits for that
(`wait_for_last_words`, 3 s at most) before `close_chats`. A driver that has ended counts too,
so one that never calls it holds every close up until its agent is gone. Where the agent's own
file has what it says while it ends (Claude, Codex), the driver calls it before the grace
period, and the next read or resume takes the rest from the file.

One that reads on after its session shows as stopped (the terminals of Pi and of Codex, with
their files) says `is_ending` first, and a resume waits for it (`last_driver_over`): two
drivers over one source would add the same twice.

## Claude: the wire, the transcript and the import

The same item arrives by up to five ways: the live stream, the shim's replay, a terminal's
tail, the import, and a fork's copy. `items.source` names it (`stored::source_of`): `u:` a
user message's uuid, `m:` an assistant message's id, `k:` a reasoning block, `t:`/`r:` a tool
call and its result by the call's id. The uuid of a wire frame is the uuid of the row in the
transcript.

`FileReader` turns a provider's file into items; `Joining` decides what of it is new:

1. `FilePlace`: the chat holds the file up to this byte, and the first 512 bytes and the
   512 before that place are still the same (the files of a Codex thread that went back
   twice can be the same but for their first line). A file of the same length is not read
   at all. A message that the place is in the middle of is in `within`, with how much of it
   the chat has: its later rows add only the rest.
2. `Place::tip`: the last record a driver heard, or the one a fork was made at. All
   before it was heard, or is not to be shown.
3. The ids. An item without one goes with the item before it. Only an error is known by the
   message it came after and by being one of the API's, else by its text (`Held::failed`): a
   driver hears of it apart from its record, and two in a row are one item.

What is new goes to the end, but a result that comes late in front of the next message of the
user (`amend.rs`, which also takes back only what a rewind took back in its own file, and no
file of the set still has). A Codex thread's own chat is not read this way, see "Turns heard in
part" below; its subagents' are.

A file that was cut, rewritten, moved or deleted never takes anything out of the chat, and a
new file (`/clear`, a resume with another id) goes on in the same chat: the hooks of a
terminal say which terminal they are of (see
[session-lifecycle](../domains/session-lifecycle.md)), never its folder; a stream's
frames name the conversation they are of (those of one that died while no engine listened
are in its shim's journal: `observe_conversations`).

The transcripts of a Claude session are a set: `transcript_path` is the current one and
`earlier_transcripts` all of them, the current one included, as an earlier engine moves
`transcript_path` and keeps no list. Any of them may be missing, grow or come back (a
`/resume` typed back, an earlier engine that goes on in the first file). `file::Place` keeps
how far each was read, told apart by its content, and each is read to its end once, in the
order of their last words (`by_last_words`). The tail of a terminal looks at the others
whenever their length changed (`Tail::past`). `tail/walk_tests.rs` walks through all of this
at random. Subagents' files are beside each of them (`claude_subagents::artifacts`), and the
usage is one fold over all, as `/branch` copies messages with their ids.

An earlier engine gave what a `/clear` began to the terminal of the folder that was started
last, and nothing tells for certain whose it is. So nothing is moved to another session: such a
row keeps what it names, and its chat is the session's first transcript and then that one. At
start `Db::list_transcripts` begins the list of such a row, once. The one it names is in the
list only if the session's own hooks show that its first one ended right before, and nobody else
can have been in the folder (no other session there at that time, no hook of another
conversation, no session or row of its own for it). In any other case the list lacks it
(`may_be_anothers`, also of a row that an earlier engine moved on later): a resume goes by the
session's own id, and a terminal that still runs is not known by it. Once such a session goes on
in its own, the chat loses the words of the other one if something says that they are another
session's (`Db::is_anothers`, `ConversationStore::leave`), as it did in that engine. A hook that
names the first one in the middle of its conversation (no `SessionStart`) says so too: the
session never left it. Only a `SessionEnd` does not, while that file was never written: a Claude
that finds no conversation to resume sends nothing else, and the row stays as it was. (`record_event` writes
the file a hook names straight into the row, before the state is saved, but not that of a `SessionEnd`.) A terminal that was open all along is in the other one if its own hooks
went on there right after they ended the first, and nobody else ended one then
(`Db::went_on_itself`). If that cannot be told, the other one is read on into its chat until a
hook does: two that were cleared at the same moment had their hooks mixed up, and the chat of the
one that is in there would stand still. Limits: where nothing says so the words stay, as they may be its own; and
until then the same words can be in two sessions.

An engine that ends before it has taken those words out leaves that to the next one, which finds
it in the hooks of a terminal that still runs (`Db::was_put_in`). If nothing says
yet whose that transcript is, its words go with the first hook of another session that names it
(`SessionStore::is_named_by`).
A resume, a fork and a move to another account go on in the one with the newest words
(`daemon::spawn::claude_transcripts`); a terminal's hooks tell of a `/resume`, so there the
row's current one comes first. A fork nothing was said in has no file, as Claude
writes it with its first message: its resume forks the source again, where the chat of the
fork ends (`outside::fork_again_if_unwritten`). What a rewind left behind stays in the transcript as a branch of the `parentUuid`
tree: `claude_file` leaves it out, and a rewind seen while the chat grows
(`Record::took_back`) takes the messages back from the chat too. A message that follows none
(`parentUuid` null) begins a tree of its own and takes nothing back: there are files in which
no row names another. Readers keep little for each row and never look back over all of them,
so a file with tens of thousands of rewinds is read in seconds. A branch that goes on after it was taken back
(two terminals on one conversation) is added again (`FileReader::came_back`). An older engine
that resumes a saved chat adds the whole file to it once more, without ids; `doubles.rs`
takes that out before the next import adds what is missing. A compaction adds its
summary as before and takes nothing away.

A live agent is heard on the wire; its file is read only when it was picked up and on
a resume. `is_driven` keeps the import off a chat somebody runs. Who opens a chat and an import
take turns (`All::step`), so neither adds what the other just did. A terminal session is only
in its transcript, so the tail (400 ms) puts it in the chat. Who reads a file along like this says
so (`reads_along`), and `bring_up` waits for it to get to where the file ended when it was
asked (`until_read`; not while the agent is at work, and for 2 s at most, 5 s for a stopped
session). Without that, a chat read right after its session ended was empty or lacked its end.

**Import.** `bring_up` runs before a chat nobody runs is read, forked, handed on or
resumed. `spawn` walks History 10 s after the start, newest first, one session at a time,
with rests as long as its work, and again every hour or when asked. A part is at most 500
items or 4 MB and saves how far it got, so a kill costs one part. The source is the recorded
transcript, else one found by session id under the Claude accounts (for Codex, by the thread
in the session's sidecar, `archived_sessions/` included), else our copy.

What cannot be saved because the disk refuses is held in memory for who opens the chat, up to
20,000 items; the background import leaves it for later. Nobody reads a file on while more
than half of that waits to be written (`has_room`), since a log beyond it loses its oldest.
An import that lost something all the same fails, and its place stays where it was.

`imports` in `chats.db` keeps why a session has no chat: `gone` (no file left), `empty`
(nothing is said in it; told among the failed ones if the session was used, but it opens as an
empty chat) or `failed`
(tried again when opened or asked). `reading` has the imports that are going on. An engine
that finds one there did not end in order; after two in a row without getting any further the
file is left out, with the reason, until somebody asks again: also when its session is used
meanwhile, and a subagent's file is told of with its parent. A resume in the app tries it once
more, and when a history cannot be read then, the chat says what is missing before it goes on
(`bring_up_to_go_on`): later it would come behind the new words. It covers imports only: a file
that a running session reads is read again. A session that is being deleted is left alone
(`is_deleting`); a delete that a crash cut off is finished before the first import.
`GET /chats/import` is the state (`gone_titles`: the first five without a file), `POST` clears the notes and starts. The hub has
`sessions.chatImport` and `sessions.importChats`, the CLI `workspacer import-chats`;
Session history shows it. Outside conversations are in no History, so none is read before
one is continued. Codex rows of older versions count no prompts: `HistoryRow::was_used` also takes the end of a
last turn or a copy for use, and one without any of it counts as waiting if it has a file.

**Subagents.** The chat of a subagent has the key `session\0agent` (`child_chat`), a row of
its own with `agent_id`, and goes with its parent when that is deleted. Where the provider has
a file of it, it is brought up from that when it is read, and with its parent. Which ones a session had is in its History
row (`sessions.subagents`), so they are listed after a restart.

**Agents of a Claude workflow run** (`session/claude_workflows.rs`; seen with 2.1.358) have their
files in `<session>/subagents/workflows/wf_<run>/` and no tool call of their own: `agent-*.meta.json`
has the label and the phase, `journal.jsonl` says `started` and `result` of each, and
`<session>/workflows/wf_<run>.json` comes when the run ends. Their chats are saved as those of any
subagent, all of them, and go with the session. They are in `state.subagents` with `workflow_run`,
but the snapshot has them apart, in `workflow_agents` (`workflowAgents` to clients), so that the
sidebar and an older client do not take them for subagents. Only 128 are listed, beside the 128
of its own: those at work, then those that wrote last. The chat of another still opens by its id.
- An agent is done by its `result`, by an `end_turn` or by its run's end. One that failed or was
  skipped has none of these, so silence ends it too: 12 minutes, or 30 seconds in a stream that
  has no `local_workflow` task at work. One that writes after all is at work again.
- A resume of a run keeps the run's id, its folder and the id of an agent that was cut off, which
  then writes again: its last row is later than its end, so it is opened again.
- After an engine restart beside a live process, those that were at work are again
  (`cut_off_agents`, `is_still_running`).
- A stopped session's folders are looked through when its chat is opened (`list_children`), and
  again only if its transcript changed. Of a session that only History has, `GET /sessions/:id`
  gives both lists (`children_of`); the apps ask for them when it is opened from History.
- A resumed run has two Workflow calls in the chat. Its agents are on the last one's card.
- Such an agent has neither the Agent nor the Workflow tool, so it has no agents of its own.
- Their tokens are in no usage figure: `usage_inputs` and the hub's analytics read only
  `subagents/*.jsonl`.

**What transcripts are still for:** resuming and forking (`claude --resume` and Codex read
their own files), the import, usage, subagent status, and listing outside conversations. Our
copies in `transcripts/` stay for the same reason: Claude deletes its files after 30 days, a
resume needs one in its own format, and one that was never imported is imported from the
copy. The chat cannot replace them: it does not hold signatures, attachments or whole tool
output.

An older engine reads the transcripts as before and never opens `chats.db`. What was said
under it is added when this one next reads the chat.

### Adding a provider with a file

Implement in its adapter: `chat_file(child)`, a `FileReader` whose items have ids in
`source_of`, the same from every way they come; `source_transcript` and `find_transcript`;
`child_chat_files` if it has subagents; `fork_plan` returning `ForkedChat::Of` (copy our chat
up to a message) or `ForkedChat::File`. Its driver tells `heard` the id of each record it heard.

## Codex: the wire and the rollout

An item arrives live from the app-server, from the terminal's rollout tailer, from the rollout
when the engine picks the agent up or resumes it (`follow.rs`), and by the import. The last
three read the file with the same `CodexFile`.

**The rule: an item is named by the id the wire and the file both have; where the file has
none, by its turn and its number there (`<turn>/<n>`).** Such a name says nothing to the wire,
so an unnamed message of the file is matched by its text against what was said since the last
turn the chat has whole.

| Item | Id | In the file since |
|---|---|---|
| user message | ours: the echo's uuid, sent as `clientUserMessageId`, there as `client_id` | 0.142 |
| user message not from us | Codex's item id | 0.155 |
| reply, reasoning | `msg_…`, `rs_…` | 0.142 |
| tool call, its result | `call_id` | all seen |
| proposed plan, async message | the plan item's id, the call's id | all seen |
| a review's answer | its `msg_…`; before that `<turn>/review` live, unnamed in the file | 0.155 |

**Turns heard in part** (`turns.rs`). Codex goes on without the engine, and there are calls it
tells no driver of at all (`view_image` of a file that is not there, `get_goal`, bad arguments,
an unknown tool). So no item of a turn that an engine joined has a place by itself, and no
single item is ever placed: that was tried twice. `settle` lays what the chat has behind a
place beside what the rollout has behind it, and writes the chat again, in a new epoch, from
where the two differ.

- **The place** is the end of a turn: `Place::tip` names it in the rollout (`turn_end`), and
  `Place::at` is the chat's last item up to it. It holds only if it proves itself: the turn is
  in the conversation as it is now, and the chat still has that item (`proven`). If not, after
  a fork, a revert, a turn taken back outside or an import that failed (`Place::lacks`), the
  whole rollout is read and the whole chat settled against it. Nothing is ever added at the
  end because the place is not known, and who changes a chat behind the file's back clears it
  or takes it back with the chat.
- The rollout says what there is, once, and in which order; an item that both have stays as
  the chat has it. What only the chat has (a notice, a decision, the part of an answer that
  was broken off) stays in its turn, behind what it followed, and an answer that is not in the
  file yet is the last. A row leaves the chat only because its turn was taken back
  (`Conversation` knows all turns of a thread, those that are gone too), or because an engine
  that was killed had added it twice.
- Nothing leaves it unless `Conversation::is_whole`: every rollout of the thread and of those
  it builds on was found, opened and read from its first line to its end, and the first one
  builds on no other. With the middle one of three missing, the first looks like one that was
  left behind. So with any of them missing, cut, compressed or unreadable, what the others say
  is added and put in order, and nothing goes. `Place::settled_with` keeps which others there
  were and how each stood (length and time), and the same of its own if anything was not whole:
  once that changes, the next import settles the whole chat again. How they stand is looked up
  before they are read and after a first search: one that was away for that and is back would
  not be missed again. And a chat that was read from another file last is settled whole. A turn that was heard moves
  the place on, but not that. Behind the end of a turn that is in its own rollout only that one
  counts.
- An id names an item only within its turn (`call_key`): a model may count its calls from
  `call_0` in each. Where it calls every one `call_0`, what the call says tells them apart.
  The same text sent twice is told apart by its turn.
- It is done as an engine joins, at the end of the first turn it hears end, when a frame says
  what the chat has already, and by the import. What the rollout told is then not taken again
  from the wire (`Told`, `codex/settling.rs`).
- A driver reads the whole rollout once. Then it has what is told in the earlier turns, and
  looks over only what comes from the turn on that the place is the end of (`turn_of`,
  `CodexFile::read_before`), unless something there cannot be told without the lines before.
- A long turn is more than a log holds: until it is written none of it goes from memory
  (`Saved::holds_until`).

`providers/codex/joining_tests.rs` plays random sessions of a made-up Codex (its rows and
frames come in the order that 0.180 was recorded to have) with engines that are killed, forks,
reverts, turns outside and failed imports, and compares each chat with an import of the same
rollouts into an empty store (`WKS_JOINING_FROM`, `WKS_JOINING_COUNT` for more of them;
`WKS_ONCE_FROM`, `WKS_ONCE_COUNT` for the sessions that went wrong once). In a turn of which no
engine missed anything, the calls Codex tells nobody of are not in the chat. A second test takes
away, cuts or breaks any one of the rollouts for a while (`WKS_SPOILS_FROM`,
`WKS_SPOILS_COUNT`): nothing may go meanwhile, and all is right once it is back. It lets pass what
is listed below for such a file.

Seen with 0.104, 0.118, 0.132, 0.142, 0.149, 0.155, 0.160 and 0.180.

Easy to get wrong:

- The file says most things twice, as `event_msg` and as `response_item`. What the user and
  the agent said is what an event names: the folder, instructions, summaries and a subagent's
  end are `response_item`s of role `user` that no event names.
- Tools are shown in the form of the app-server's items, live and from the file
  (`codex_file/tools.rs`, through the driver's `translate_item`). Since 0.155 the file has those
  items too (`item_completed`): a call stands where the model made it, and the item says how it
  went. What a script ran (`exec`, the code mode) has only items; the script is not shown. An
  older file has what the model asked for and was answered, which is converted; there a script is
  shown, since nothing else says what it did.
- Before 0.160 the item of a command that paused has only what it said after that, live and in
  the file, and the item of a refused one has nothing (live in 0.180, too). What the model
  was answered has it all, so the longer one counts where it ends in the other (`has_more`). The
  driver settles the chat at the end of each turn with a command of such a Codex or a refused
  one, and a saved result gets the rest.
- `file::READ_AS` counts up when more is read from a file than before: a chat that was settled
  under an earlier count is settled whole once more.
- Going back: before 0.155 a `thread_rolled_back {num_turns}` in the same file. Since then a
  new file, `rollout-<time>-<thread>_<own id>.jsonl`, whose `session_meta.history_base` names
  the earlier file and the byte up to which it counts, or which has none when the thread went
  back to its first message. A fork that goes back to before it began builds on the original's
  file, not on its own. So what was left is found by comparing the new file's conversation
  with that of every earlier file of the thread, and of those it was forked from.
- A fork copies the history (old) or names it (`history_base`, new). `Conversation` reads both as
  one thread, a part at a time. Our own fork copies our chat (`ForkedChat::Of`).
- A compaction (`compacted`) replaces what the model has, not the chat. It adds one item.
- An app-server closes the connection of a client that reads too slowly, and goes on. So
  `codex/hearing.rs` takes what comes off the socket by itself, and joins pieces that wait, also
  those of several items that take turns. An
  answer gets into the rollout only once it is over: when the connection is lost all the same,
  the driver stops Codex after the turn (`until_it_is_over`), and settles the chat.
- A driver that joins a running turn takes only whole messages until one begins before its
  eyes, and none that the catch-up read from the file (`codex/messages.rs`).
- A session that fell back to a terminal starts a thread of its own. The sidecar notes the one
  it left (`left`), so the tailer does not follow that.
- What is typed into that terminal goes to a prompt only (`codex/screen.rs`): the row with the
  cursor begins with `›` in the first column and nothing under it says "enter submit". A form of
  an MCP server, notes on a question, `/rename` and `/review` have such a field too, and since
  0.180 Codex says `state=blocked` in an OSC 7501 while it asks. In doubt the message waits: also
  while a draft of more than one line is there. Since 0.180 it also asks where its cursor is after
  each resize, such as those of an engine that finds it again, and does nothing for two seconds if
  nobody says it. Our panes do not, so the engine does (`Screen::says_where`).
- With `local_thread_store_compression` (off by default in 0.180) Codex turns a rollout that was
  not used for some time into `.jsonl.zst`, and back as it resumes the thread. Only a chat that
  is not there or not whole looks for its own among those (`Unpacking`), and every one that is
  settled for what its own builds on. They go to a folder that goes afterwards, or at the next
  start after a crash. One that unpacks to more than 2 GB is refused, with the reason. A fork
  whose beginning is in one that cannot be unpacked has only its own words until it can: it is
  told as failed, and tried again. A whole chat does not hear of a turn that was taken back in
  another terminal if its own rollout was compressed before anybody opened it: it has that once
  the thread goes on.
- Codex moves files to `archived_sessions/`. A subagent has a thread and a file of its own that
  names its parent (`source.subagent.thread_spawn`).

What is not covered:

- If a file that another builds on is gone, an import has only the later part. A chat that had
  the rest keeps it. What a chat took in while a file of it was away can have a second mark of
  the same compaction, and a piece of an answer that Codex gave up, or a message it never took,
  can stand in another place. Where a model counts its calls, a late result can stand with a
  later call of the same id, and a call that was cut off can be there twice.
- A rollout that is cut exactly behind a line looks whole. The chat loses nothing by it, but if
  a turn is heard meanwhile, a turn that was cut off and is not in the chat stays out. So it is
  with one that is cut before the end of its first line of the conversation, if the chat is new.
- Codex does not resume a thread while a file that it builds on is missing. A headless session
  then keeps the messages it is sent, says so in the chat, and asks again with each message and
  while one waits (`codex/rejoin.rs`). What waits is lost if the engine goes.
- Where the chat of a terminal is read from the rollout as it runs (the app-server could not be
  joined), a command of a Codex before 0.160 has only its end until the chat is next settled.
- A call that did not come to run (bad arguments, a picture that is not there) is only in the
  file. Before 0.155, web searches are not read from it, a patch in a shell command is the
  command there, and the end of a command that outlived its turn is not in it.
  The text of a failed turn's error is only heard live, and so is the part of a reply that was
  cut off: both are saved as they come, but an import cannot know them.
- `/new` or `/resume` typed into Codex's own terminal is not followed. The chat gets a notice
  (`goes_on_elsewhere`): Codex names the threads that begin or work to every connection.
- `/` and `!` commands typed into Claude's terminal are on no record from then on: nothing
  tells for sure that it ran them. An image sent to Claude or Codex goes as its path after a
  restart.
- If `chats.db` is lost, the transcripts of a Claude session are read one after the other:
  a conversation that was gone back to stands in one piece.
- Which transcripts a Claude session went through is known only for a `/clear` that an engine
  with `earlier_transcripts` heard. The files themselves do not name the one before them, so
  an older session has its first one and what its row names, and the chat does not say what it
  lacks. A terminal that runs through the update in a conversation that is a session of its own
  goes on in that session's chat until it is resumed.
- An error that the chat lacks for an earlier turn than its last one stays out of it where the
  driver had heard the record.
- A message sent into a running turn less than half a second before the engine is killed can
  stand at the end of that turn, after ones sent later:
  until then only Codex has it. Calls that run side by side stand in the order they ended.

## Antigravity: why old chats are not imported

Its chats are saved from ACP as they happen, and those of its subagents from their own files
(`ChildFile`), which nothing else tells of: each step there has a number, and a result
answers the first call that has none yet. The main file
(`~/.gemini/antigravity-cli/brain/<session>/.system_generated/logs/transcript.jsonl`) is read for
which subagents and tasks there are only. The rows seen from a real server (1.5.13) are the subagents' own files, and of
the main file those that start subagents and tasks. For an import it is not known:

- whether the main file has the user's messages as typed (or wrapped, or without images);
- any id of a message or a call: results follow their calls by order only, and nothing in the
  file is shared with ACP, so a chat that goes on could not be joined;
- what a compaction, a `session/load`, a cancelled turn and calls side by side do to the file
  and to `step_index`.

An old session that is resumed gets its history all the same: the agent recites it after
`session/load`, and an empty chat takes it. A real file of a session with each of these would
settle the rest.

## Reading

`snapshot_window` (a page) and `whole_chat` (search, hand-off, reactions) read the log and go
on into the store where it ends. They may block;
`window_in_memory` never does and says what is missing. `retained_conversation` in
`daemon/api/conversation.rs` brings a chat nobody runs up to its file first.

No reader shows what is in a provider's file. Who may look for one at all, and why (resuming,
importing, usage, what goes on in a running session), is listed in
`services/claudemon/tests/provider_files.rs`, which fails for a file that is not on the list,
over the engine, the hub and both apps.

A chat that is there and cannot be read is an error (`read_window`, `whole_chat`;
500 over HTTP, 422 for a handoff, which wrote nothing), never an empty
chat. So is the chat of a stopped session while `chats.db` cannot be opened at all
(`withheld`), and a search says so in `incomplete.problem`. Where the live log has some
of what was asked for, that is served.

## Searching

`GET /search` finds what was said in every saved chat: messages, replies, commands typed, and
the questions an agent put with their answers and notes (`search::said`; a `decision` item,
but not one that says a question was stopped before anyone saw it). Not what tools did,
notices, reasoning or context the hub adds, and not titles: `sessions.history` with a `query`
finds those. The boards, pull requests, tickets and agents a chat links to are found by their
names; one that is only mentioned only by its number (`links::is_told_by_message`), as the message
itself has the rest. Nor is found what Workspacer wrote in the user's place, such as a `[fleet]` report or
`[Request interrupted by user]`: `user_request::is_generated` in the kernel. It takes a message
for that only when all of it is, or when it can tell where that part ends, so what the user wrote
after it, or about it, is found. A message quotes others, so the last line that ends like one of its
kind ends it, and when in doubt it is ours. Claude's elements go by whole names, here and in
`conversation/rows.rs`: the user's own XML (`<command-line>`) is theirs. (`is_user_request` asks less, as it decides who acts on a
message.) Messages are not marked when they are sent: a chat read again from its provider's file
would lose the mark. A new text the hub sends needs its first and last line there; the hub's tests
ask `is_generated` of each. Of a message from another agent its text is found, as that agent's
words. So is the task an agent was started with by another: a hit that is the first message of its
chat says how that begins (`opening`), and the hub's record a hash of how the task did (`agentTask`, `launch/agent_task.rs`; also for
what the assistant or a linked hub's agent starts, and for a fork). After a revert another message
may be the first, and is the user's. Questions in a chat that was imported from a transcript are tool calls there, and
are not found. `GET /sessions/:id/find` looks through all of one chat, tools too, and uses no
index; with `item` it names that match however many came after it.

`store/chats/index.rs` holds the index and its head comment says how it works: which message
has which three characters in a row, in parts of about 128 KB that are written once. What was
said after a chat's last part is read as it is, so a running chat is found at once and a
streamed reply is never indexed twice.

Only saved chats are searched, no provider's file. So a search first has the 300 sessions used
last brought up to their files, and the subagents of those used in the last two hours, if that
was not done within 5 s (`chat_import::is_ready_to_search`). One look serves every search that
waits for it, takes eight chats at a time, and asks for the times of Codex's day folders once. It waits half a second for that,
then goes on and says `importing`. Sessions that run are looked at with every search. What a
stopped session, continued in a terminal of its own, said less than 5 s ago can be missing
without the answer saying so: to know it costs as much as to find it. It says `importing` too while sessions of History still wait for
their first import, and starts that if it has not begun. Older sessions that went on outside of
Workspacer are found after the next import of all, which a search asks for when the last is
five minutes old. A chat whose file could not be read is missing what is new in it, and Session
history says which ones those are. A search reads that file again when it has changed since the
last try, or after five minutes (`tries_again`). Rules:

- **SQLite's FTS5 is not used.** Measured with 3.46.0: `secure-delete` with three-character
  tokens is slow and ends in a "malformed" index. A contentless table (`contentless_delete`,
  `detail=none`) works, but deleted words stay in the file until a merge, an older engine would
  leave a deleted chat in it, and there are no searches for two characters.
- Triggers in the file take a part out when an item in it is deleted or changed, in the same
  transaction, whichever engine does it. An engine that only adds leaves `chats.seq` ahead of
  `search_chats.seq`, which is how this one sees it.
- A trigger may only use what an older engine can run: no function of ours.
- A change of `fold`, of the pieces or of the kinds said needs `FORMAT` counted up. The triggers name
  those kinds too, and are renewed when a file has others (`renew_triggers`). Chats of
  another format are indexed anew.
- The index is derived: a damaged one is made again, the chats stay. `quick_check` of its
  tables tells its damage from that of the chats, so damaged chats never cost a good index.
  One that lacks a table or a trigger at open is made anew as well.
- SQLite cannot drop a table with a damaged page. Those are renamed (`search_index_old_1`) and
  new ones made. Until the new index is whole, chats are read instead, so nothing is missed.
  `Writer::clear_old_indexes` takes a deleted chat out of the old tables too. Where it cannot,
  the delete keeps the chat's row as a note (`PiecesLeft`, `chat_left` in the reply), and each
  start tries again. Once everything is in the new index the old tables go (`drop_old_indexes`).
  One that cannot be dropped is taken off `sqlite_master`, and a `VACUUM` writes the file anew
  without its pages. Nothing is saved meanwhile, and it needs about twice the file's size free:
  the log is emptied before, and after one that failed, so a disk that got full has its room
  back. An engine that stops gives it up before its agents end (`ChatDb::stop_rewriting`).
  `search_rebuild` is there until it worked, so the next start tries again.
- Rows of `chats` are reused: a part also compares `created_at`.
- What writes items past `Writer::save` (`name`, `copy`) has to call `Index::written`. The
  triggers and `seq` keep a search right without it, but nobody would index what is new.
- What a subagent said in a turn that was taken back is still found: nothing says which turn
  began a subagent's chat.
- An item keeps its id, and none is ever put between two others: where a chat is put in order
  (`turns.rs`, `amend.rs`) everything from there on is deleted and comes again with new ids. The
  triggers do not see a new item below `search_chats.upto`. A list of matches that is still open
  then names ids that are gone; the apps go by the time and the words instead.
- What was taken back is in the file until the next write is through. Until then `search` and
  every other read leave out what is at or after `Saved::cut()`.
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
since is looked through in the last group, where its matches may come a second time. Later
pages leave out what was said since the search began: it would take one of the chat's three
places from a match still to come. An import dates a chat to when something was said in it, so
`ChatDb::brought_up` keeps which ones moved that way, when, and from which item on. Not after
a rewind: what that puts in place of what it took back can still hide an older match of its
chat. Clients drop doubles by session, agent and `item`. Each hit has the `cursor` after it,
for a hub that shows only a part of a page. A chat shows three matches at most; the last says
`more: true`.

It reads through a connection that only searches use, on a blocking thread, and stops when its
request goes. That works for whoever asks the engine itself: a search through the hub runs to its
end, as the hub does not hear that nobody waits any more.

Matching is `workspacer_kernel::search_text`: case, accents, how Unicode spells a character
(NFC; NFKC for full- and half-width letters and ligatures), ß or ss, and which hyphen or dash it
is do not matter. What cannot be seen (soft hyphens, zero-width characters, variation selectors) is
left out, so a joined emoji (👩‍💻) is also found by its first one. Every word
must be in one message, a digit at a word's edge matches whole numbers only. `m-next/js/search.js` has
the same rule to mark the words. A hit has `item` (the id `find` uses), `seq` and `rank`; the
order is `search_text::rank`, how well it matches and then how recent it is. `next` is a cursor.

It takes two characters, or one from U+2000 on (a CJK character, a kana, an emoji, a sign):
`Words::is_enough`. The index has such a character by the pairs that begin with it, and for
the last one of a message as a pair with nothing. For less the answer is `incomplete: {too_short}`, and
every client says `search_text::TOO_SHORT`.

The hub adds the linked machines and, first, the sessions with a matching ticket or pull request
attached. While there are more of those its cursor is `r<how many were listed>.<the engine's>`
(`live_controls/linked.rs`, see the [remote page](../domains/remote-mobile.md)).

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
| its words are in a damaged part of the search index | goes on; `chat_left` | is gone, and those pieces go once there is a whole new index |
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

## How long chats are kept

`daemon::retention` looks once an hour, when the user changed something, and after each
import of History; never while that runs. One thing at a time (`Keeper::turn`), in parts of
about 1 MB, each followed by a rest as long as it took. A backup or import that somebody
asked for goes first.

- **The config is a wish.** What the user agreed to in the app is in the table `retention` of
  `chats.db` (`agreed`). The longer of the two holds (`in_force`), and a longer wish replaces
  what was agreed. So an edited or lost `config.yaml` never makes anything shorter; the status
  says `unconfirmed`. A config that cannot be read pauses everything.
- **`passed`** is how far deletion has got: everything last used before it may go at once. To
  agree sets it to now minus the period, for what gets shorter or is held (`Policy::releases`;
  the preview counts the same). What became due since waits until the clock ran evenly
  for 15 minutes, and is `held` for the user when it is more than 3 chats and more than a fifth
  of all, or every chat that nobody uses. That is what a wrong clock looks like. Chats that
  were saved only after that (`*_at`), such as imported ones, count as become due since. A
  shorter period is refused (409) while the earlier chats are still being imported.
- **Age** is from the latest of the chat's, its subagents' and the History row's times, and of
  its return from a backup. One unknown or future time keeps the chat. A computer that
  starts with an old time dates no chat before the last pass (`ChatDb::at_least`).
- **Who stays** is `Retention::is_in_use` plus what the hub says (`Host::wanted`). Opening,
  resuming, forking and handing over all go through `bring_up_whole`, which marks the chat as
  used for ten minutes. An embedded engine does nothing before its host is set.
- **Expiry** calls `Host::delete`, the hub's delete from History, which ends in
  `forget_session`; that asks `may_go` once more. Sessions without a saved chat do not expire.
  One that cannot be deleted or trimmed is noted and the others go on; five in a row end the pass,
  unless it is damage. A long chat goes in parts of 8 MB: once one is gone it is never shown
  again, and the writer thread takes out the rest.
- **Only a whole chat goes** (`chat_import::bring_up_to_let_go`, also before trimming). Its files
  and its subagents' are read once more, compressed ones and those that moved too. It stays while
  one is there and gives an error: lookups leave such files out, so each adapter says so
  (`ProviderAdapter::is_shut`). What is not found is gone and holds nothing up, as Claude deletes
  its own files after 30 days; so does a whole disk that is not there.
- **Trimming** rewrites bodies and leaves ids, sequence and `updated_at` alone, so a client, a
  cursor and an import all go on where they were. `trimmed.through` says how far; items after
  it are looked at the next time the chat is old. `trim::keeps` has the calls that are cards:
  a new tool whose input or result an app turns into a card has to be added there.
- **Search**: the index's triggers take a chat's pieces along with it. A long chat goes from its
  newest item to its oldest, as the trigger drops everything from the part on that has the first
  deleted item. Trimming changes no row that is searched. A chat that is being put back
  (`aging::UNFINISHED`) is neither indexed nor found until it is whole.
- **Backups** are written as `*.partial` (the path is in `retention` too, for a kill), synced,
  read back and compared row by row, and only then renamed. What is in one and not gone yet
  (`Keeper::copies`) goes later without another; a chat that cannot be read is left out, and stays. Rows are copied as they are, so
  unknown kinds are carried. `history` in the file has what `state.db` says of each session,
  with the paths of all its transcripts: by its own id alone a resume would go on before a
  `/clear`. One that is elsewhere now is found by the conversation's id, and
  one that is another session's by now is left out (`bring_back_facts`).
- **Import** writes a chat under an `agent_id` that starts with U+0001 until it is whole. No
  reader and no older engine finds it by its session then. A chat that is here is left as it is.

An older engine ignores the tables. A trigger removes their rows with the chat.

## When it does not work

- A file that is damaged throughout, written by a later version (`user_version`), or missing
  or empty beside a `-wal` that is not (SQLite would throw that log away) is left as it is.
  Chats stay in memory.
- Known limit: a file that cannot be opened at start, as while another program keeps it
  locked, is not tried again before the next start. What was saved stays unread until then,
  and the chats of that engine's sessions are only in memory.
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
cd services/claudemon && cargo test --lib -- conversation claude_stream store::chats saved_chats api::search
cargo test --test saved_chats
```

`tests/support/retention.rs` does every step above with `kill -9` at random moments; with
`WKS_CHATS=2000 WKS_CHAT_KB=512` on 1 GB (`--nocapture` prints how long readers waited).
`source/tests.rs` kills a fake engine at every point of a stream; `tests/saved_chats.rs`
does it to the real binary with `kill -9`. The agents there are stand-ins; `tests/support/agents.py`
speaks as OpenCode 1.19, Pi 1.12 and Copilot 1.0.129 were seen to. OpenCode and Pi run
without an account against any local OpenAI-compatible endpoint, which is how to check it
against a new version. Claude Code runs the same way with `ANTHROPIC_BASE_URL` and a made-up
key: kills, `/compact`, `/clear`, rewinds and forks were checked with 2.1.358. Codex runs with
a `model_providers` entry in `config.toml` that points at a local `/responses` endpoint: the
files in `testdata/codex` were written that way by the version each folder names (`-agents`: a
subagent, `-turns`: a review, a plan, questions), and random kills, going back, forks, resumes
and turns outside were compared item by item with 0.132, 0.142, 0.155 and 0.180.
