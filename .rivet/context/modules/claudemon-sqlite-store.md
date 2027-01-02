---
title: claudemon SQLite Persistence + Boot Hydration
tags: [claudemon, rust, sqlite, rusqlite, persistence, hydration]
related_paths:
  - "services/claudemon/src/store/mod.rs"
  - "services/claudemon/src/store/schema.rs"
  - "services/claudemon/src/store/compact.rs"
  - "services/claudemon/src/daemon/mod.rs"
  - "services/claudemon/src/session/store.rs"
  - "services/claudemon/src/session/store/registry.rs"
  - "services/claudemon/src/session/state.rs"
owner: Damien Touchette
last_reviewed: 2026-12-31
---

# Claudemon SQLite persistence and boot hydration

## Durable data versus runtime state

`services/claudemon/src/store/mod.rs` provides `Db`, a shared mutex-protected
SQLite connection. The schema stores hook events, session history/spawn facts,
keep-warm heartbeat records, and execution leases. PTY buffers, live processes,
channels, and pending runtime operations are not restored by reopening this DB.
Chats are not in it either: see `claudemon-chat-store`.

`default_db_path` prefers XDG_DATA_HOME/claudemon/state.db, then the user’s
.claudemon/state.db, with a relative fallback if no home can be resolved. A
launcher can explicitly pass a different DB path. Do not assume a second set
of daemon ports selects a different database automatically; the serve launcher
has its own alternate-stack path checks.

`Db::open` applies WAL, synchronous NORMAL and foreign-key enforcement, then
migrations. Reads/writes through this handle share one connection mutex. A panic
poisoning that mutex makes later expect/unwrap acquisition fail; there is no
pool of unaffected connections to fall back to.

## Hook persistence and upsert semantics

The daemon subscribes to the hook broadcast and writes on the blocking pool.
`record_event_with_spawn_facts` upserts the session and inserts its event in one
transaction. The hook response does not wait for successful durable storage.
Write failures are logged; broadcast lag loses events from persistence with a
warning, and a closed channel ends the task. Do not claim every accepted hook
has reached disk or that missed persistence events are retried.

The hook writer and the history recorder (`daemon/history.rs`) both run behind
the live state, so a delete from History can overtake a write they still hold.
`forget_history` notes when it ran (`store/forgotten.rs`, in memory, for an
hour), and both writers leave out anything from before that moment. A new writer
that can create a session row must check it too. This is why `ingest` stamps a
hook with its arrival time before passing it on.

`upsert_session_tx` has field-specific merge rules:

- First nonempty cwd and first non-null reported model/branch are preserved.
- Name/project are chosen at insertion, not replaced by later hook payloads.
- Last-event time updates; PreToolUse increments the hook-derived tool counter.
- A supplied canonical requested-model identity replaces the legacy model,
  identity and context-window columns together, including a null window.
  Absent selection facts leave the existing selection untouched.
- A new non-null transcript path replaces the stored path.
- First non-null config_root sticks. The default account is stored as its folder
  (`root_to_store`) and read back as `""` by an engine with the same default;
  rows from before that hold `""` and mean whatever the reading engine's is. In
  memory and on the wire the empty string is the known default root,
  while null means no account attribution.

These are hook-upsert rules, not a claim that separate model-selection updates
can never change a column. `note_requested_model_selection` updates the
selection for an already-existing row after appropriate control acceptance.

## Decisions on pending requests

`decisions` holds how each Approval, Question and Elicitation was settled, one
serialized `decision` conversation item per row. Provider transcripts record a
denial only as an error string and never record an allow, so a replayed
conversation would lose them otherwise. `daemon/api/pending.rs` reads the card
before the driver can take it down and writes only once the decision was
accepted; the same request id settled twice is one row. Replays merge the rows
into the conversation by time (`session/conversation/decisions.rs`). Secret
answers and MCP form answers are never written, and no row says who decided.
The table is outside `user_version` so an older engine can still open the file.

## Reactions

`reactions` holds the user's and the agent's Reactions, one per message and
side, by `message_id`, with the start of the message and its time so a replay
that names it differently can find it again. Written through
`POST /sessions/:id/react` for any Session, running or stopped. They are not
conversation items: reads, live deltas and the hub's `ready` carry the whole
list with a content version (`session/conversation/reactions.rs`). The hub
decides which Sessions offer them. Also outside `user_version`.

## The row-creation ordering rule

A spawn-time in-memory value can precede the first hook that creates its session
row. An UPDATE at that point may match nothing. The persistence task therefore
reads `SpawnFacts` from the session store and carries requested selection and
config-root attribution into the row-creating INSERT. Keep RestoredSession,
hydration and the INSERT/update rules aligned when adding another durable fact.

Execution leases use their own table precisely because native admission can
precede hook-created history. Lease claims compare the expected prior lease
inside an immediate transaction and increment the generation. Do not fold that
identity into a build stamp or substitute an in-memory spawn generation for the
durable compatibility pin.

Transcript paths retain the provider’s spelling. A profile may symlink its
projects into another root; canonicalizing the stored path can destroy account
attribution. Usage is re-derived from transcript/provider evidence, not a
permanently stale total-cost column in sessions (that column was removed in v7).

## Hydration and retention

At startup the daemon loads up to 100 most-recent session rows and hydrates
Stopped/resumable state, restoring timestamps, tool/user-prompt counts,
transcript path, requested selection, account facts, and provider/transport
(so Codex and stream rows no longer come back as Claude PTY rows). Hydrate deliberately does not install its reported
model as fresh live telemetry; this is not full cross-provider snapshot serialization. Existing in-memory rows win over
hydration. Loading history can fail with a warning while the daemon continues;
that differs from a failure to open/migrate the database itself.

Hydration does not revive a process. Requested capacity is not confirmed live
capacity, and retained history is not proof of current liveness. Resume may
recreate state and replay provider history under the appropriate launch path.

Archive display and retention are separate. Stopped rows older than seven days
are hidden by the archive predicate and evicted from **memory** by maintenance,
but **neither deletes a session row**: History is permanent, unless the user set
how long chats are kept (see `docs/session-roster.md` §5).
A day after a session ends, maintenance drops
its hook events (`store/compact.rs`, `daemon::trim_ended_hooks`): every row but
`UserPromptSubmit` goes, and those stay with an empty payload, because the
prompt count is their only reader. `first_prompt` is filled from the oldest one
first if a row from before that column lacks it. "Ended" is `ended_at` plus an
execution lease (this engine started it) or a `SessionEnd` hook with no later
`SessionStart`: `ended_at` alone is also written for a terminal agent only known
through its hooks, when it is silent for long or the engine restarts. Those go
by the older rule instead, idle for seven days and outside the newest 100. Never for a
session that is live in memory or has a record under `agent-shims/`: a
reattached terminal agent gets its state back from these rows. The check is
made again, under the connection's lock, in the step that deletes. Steps are
at most 500 rows with a pause between, as everything else waits for the same
connection.

The only way a row leaves SQLite is `POST /sessions/:id/forget` (refused for a
live session), for a delete from History and for a chat that is older than the
user keeps them (`daemon/retention.rs`). It also deletes the transcript copy,
launch preambles, decisions,
reactions, the execution lease, the usage fold (`usage-cache/`), the ACP or
Antigravity session record, the saved chat (`deleted_sessions`, filled by a
trigger, is the list of those still to be deleted) and the conversation still in
memory. The Codex
thread record (`~/.workspacer/codex-threads`) stays: `outside.rs` uses it to tell
our rollouts from conversations started elsewhere.

A finished tool's `tool_input` and `tool_response` (`PostToolUse`,
`PostToolUseFailure`) are not stored (`store/compact.rs`). Event payloads do have
a reader: `hooks_since_start` rebuilds the state of a terminal agent found still
running under its shim, from `tool_name`, the `tool_input` of `PreToolUse`,
`agent_*`, `transcript_path` and a permission request's whole payload. Check it
before dropping another field. Each engine run removes what an older engine
stored of them, 100 rows at a time.

SQLite never shrinks the file by itself. New databases are created with
`auto_vacuum = INCREMENTAL`, and hourly maintenance cuts free pages off 256 at a
time, keeping 256 for the next rows. An older file gets one full `VACUUM` the
first time it has more free than that (it holds the connection: 0.4 s for a
1 GB file that was nearly all output); the pragma alone does nothing to a file
that has tables. A file with over 64 MB free and under 100 MB in use is
rebuilt at once too: freed session by session, 2 GB took minutes in small steps
and 0.7 s that way. In WAL mode the file and the log shrink only at
`wal_checkpoint(TRUNCATE)`. `PRAGMA incremental_vacuum` frees one page a step,
so its rows must be read to the end.

Rows are written by two paths: Claude hook events (`record_event_with_spawn_facts`)
and the session-update recorder (`daemon/history.rs`), which every provider
drives, so stream and managed sessions are persisted too. The recorder writes on
mode changes and at most every 30s otherwise, creates rows only for sessions
seen in an agent mode (terminal shells stay out), and re-sweeps after broadcast
lag. Extra nullable columns (`provider, transport, title, first_prompt,
user_prompt_count, transcript_copy, ended_at, stop_reason`) were added without bumping
`user_version`, so the v8 rollback promise still holds. An index on
`(last_event_at, id)` serves `GET /history`, which pages newest-first with a
`"<last_event_at>:<id>"` cursor. `GET /sessions/:id` answers an evicted id from
its history row. An index on `events(session_id, event_type)` serves the prompt
count and the trim, neither of which may read event rows: they hold the payloads.
It is unversioned too, and failing to build it only logs a warning. With those
two there, `events_session_time` and `sessions_last_event` are dropped.

`unsent` holds the messages that Claude and Codex may not have yet
(`session/unsent.rs`, see claudemon-chat-store): text and state only, until the
agent has them or the session is deleted. It is unversioned: an older engine
leaves it alone, and `stint` tells the next one that it ran in between.

Every connection keeps 64 prepared statements (use `execute_cached` and
`query_row_cached` for anything that runs often) and a `journal_size_limit` of
8 MB, so one large write does not leave the log that large. `secure_delete` is
on all the time: switched on only for a delete, copies left by earlier page
splits stay in the file. A delete also empties the log. This holds from SQLite
3.55 on (rusqlite 0.44): the ones before left a piece of a deleted row in the
unused part of a page they rebuilt, `secure_delete` or not. So a file that an
older SQLite wrote last (its header says which) is rebuilt once, in the background
after the start: with 100 MB or less in use, and otherwise once it has become that
small. The table `rebuild_due` is there until then. The header only changes when the
first page is written, so a trigger on `sessions` (`older_deletes`) has an older
engine note a deleted session in `older_deleted` as well. It asks `sqlite_version()`,
so this engine's own deletes note nothing.

`stop_reason` is the live row's (`"idle"` for an idle shutdown), so an evicted
row still says whether its next message resumes it. It is written with a stop
and cleared by a resume or an end, and holds only for the engine run that
stopped the session: `Db::forget_stop_reasons` clears all of them at start, and
hydration restores none. A row from before the column, or stopped by an earlier
run, reads `null`, which the hub treats as not idle-stopped (the user's own
message still resumes it as paused by the closing app).
`POST /sessions/:id/signal` with SIGTERM or SIGKILL on an idle-stopped session,
in memory or not, clears it: that session has ended.

Transcript copies live in `<db dir>/transcripts/<provider>/<id>.<ext>` (Claude
and Codex). They are taken on stop and every 5 minutes while resident if size
or mtime changed, skipping files over 1 GiB. A copy that is still, byte for
byte, the beginning of its original only gets the rest appended
(`append_to_copy`); any other is replaced whole, with temp-file plus rename. An
append a crash cut short is itself such a beginning, so the next sweep finishes
it. Before a resume, a missing provider original is restored from the copy
(without a half line such a crash left: `whole_lines`), never overwriting
(`create_new`), and only into Claude's projects roots or Codex's
`sessions` directory. A chat that is not in `chats.db` yet is imported from the
copy when no original is left; reads go to `chats.db` only.

Stream Claude sessions have no hooks: their driver counts prompts, main-thread
tool calls and the first prompt (`raise_use`), and the recorder max-merges them.
A row whose `transport` is NULL reads as `pty` with `transport_assumed: true`;
the guess is never written back, and no resume or respawn (hub, Lookout,
`respawn_with`, TUI) takes it for the session's own: the config decides. v0.171.0
did write the guess back, so rows it saved say `pty` like a real terminal
session's; they cannot be told apart and still reopen in a terminal.

`session/evidence.rs` decides whether a stopped Claude session was never used:
nothing counted or recorded, and no transcript under any known root. A config
root that is missing, or a folder that cannot be read, proves nothing, and the
session stays listed and resumable. The answer is `never_written` on the row
(`neverWritten` on the hub), settled at stop, at boot (2 s limit) and hourly by
the sweep. Listing never touches the disk; an evicted row's
`GET /sessions/{id}` uses a listing of the folders kept for a minute.

## Migration and rollback contract

`schema.rs` currently supports user_version 8 and refuses a higher version.
Numbered forward steps commit DDL and their version stamp together. Every step
also needs replay-safe DDL/catalog checks so partially applied older databases
can recover. A bare ADD COLUMN without checking the catalog is not replay-safe.

Canonical selection columns are additive and deliberately unversioned during
the v8 rollback window. The normal catalog check avoids an unnecessary write
transaction when both columns exist; a missing column is rechecked under an
immediate transaction before alteration. Rebuilding sessions must copy both
columns. Raising the version ends a compatibility promise and is not formatting
cleanup. `execution_leases` is also created idempotently outside numbered steps.

Rollback-compatible selection restore compares legacy projections before deciding
that canonical and legacy evidence disagree. A marker-free native-large-window
identity and an older marked spelling can represent the same legacy request.
Canonical selection is published additively on current snapshots; it is not
serde-skipped or safe for clients to reconstruct from an unrelated settings field.

## Verification

From `services/claudemon`:

```bash
cargo test --lib store::
```

Inspect the result count: these tests live in the library, not the binary target.
They cover schema creation/replay/rollback, event transactions, selection/account
round trips and retention. Use API and session-state tests as well when changing
publication or control acknowledgement, because a correct DB row alone does not
prove clients receive the same owner fields.
