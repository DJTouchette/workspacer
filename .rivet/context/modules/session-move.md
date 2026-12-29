---
title: "Session move: a session's work continues on another machine"
tags: [hub, rust, git, worktree, federation, multi-machine, data-safety, security]
related_paths:
  - "services/hub-rs/src/services/topology/session_move/mod.rs"
  - "services/hub-rs/src/services/topology/session_move/driver.rs"
  - "services/hub-rs/src/services/topology/session_move/parts.rs"
  - "services/hub-rs/src/services/topology/session_move/host.rs"
  - "services/hub-rs/src/services/topology/session_move/journal.rs"
  - "services/hub-rs/tests/session_moves.rs"
  - "services/hub-rs/src/services/topology/session_move/scan.rs"
  - "services/hub-rs/src/services/topology/session_move/pack.rs"
  - "services/hub-rs/src/services/topology/session_move/unpack.rs"
  - "services/hub-rs/src/services/topology/session_move/have.rs"
  - "services/hub-rs/src/services/topology/session_move/names.rs"
  - "services/hub-rs/src/services/topology/session_move/git.rs"
  - "services/hub-rs/src/services/topology/session_move/tests.rs"
  - "apps/native/src/topology/session_move.rs"
  - "apps/native/src/ui/topology/session_move.rs"
  - "apps/native/src/ui/tests/continue_on.rs"
owner: Damien Touchette
last_reviewed: 2026-12-29
---

# Session move

A move continues a session on another machine, with its uncommitted work: a new
session starts in a new worktree there, and the old one stays as it is, marked
with where it went on. It is not a **Handoff**, which continues a Session with
another Provider. The native app offers it; the phone and the terminal client do
not yet.

## The hub's part

The hub the user is at is the **driver** (`driver.rs`). One of source and
target is that hub, the other one linked hub; both directions run the same
steps. For the part that is here the driver calls `parts.rs` directly, for the
other one over the link as `hub:<peer>/moves.*`. No link back is needed.

`look`, `folders` (the check) -> `brief` -> `have` -> `pack` -> `receive` ->
`read`/`write` -> `unpack` -> `start` -> `release`. The brief comes before the
pack, because the agent that writes it may change files.

**An answer says who decided.** A part method answers `{"done": ...}`,
`{"refused": "sentence"}` or `"working"`; a bus error therefore means that
nobody answered, or that the other hub is older or does not allow it. A slow
step goes on in a task of its own and the caller asks again.

**Asking again is looking up.** Every part method reads its journal first and
answers what was done. There is no separate status method. The driver repeats
a call only for that reason.

**The new session's id is on disk before the launch.** After a lost launch the
hub asks its lifecycle record and the engine about that id: running, never
started, or not known, which is an error and not a guess. `Journal::change`
is an atomic write that is synced.

**The source is marked last.** `moves.release` needs the digest the target
reported, the same as was packed, and then a fresh fingerprint, the same last
turn and an idle session. Otherwise it answers `changed` and marks nothing.
`continuedOn` and `movedFrom` reach the rows through `journal::Marks`.

**A restart continues nothing.** The driver turns unfinished moves into
`stopped`. A cancel discards on the target and then on the source. It is
refused once a session started there; while that is not known, the move stays
`stopped` and says so. `discard` keeps a worktree somebody has used (compared
with `traces`, taken when the hub last did something there).

**Who may call.** `admission::move_caller`: `moves.*` only a linked hub with an
operator credential, `sessions.move*` only the user's own operator clients. An
agent's `session:` token, a facade token, a plugin and a client's own
`hub:<peer>/moves.*` are refused. Each row belongs to the credential that
opened it. Sending to a hub also needs its link's `dispatch`.

**Access.** The new session gets the source's permission mode. Full access goes
along only with `fullAccess: true` from the user, else the new session asks.
Profile, MCP items, account and parent stay behind.

On disk: `<config dir>/session-moves/`: `moves.json` (driver), `source.json`,
`target.json`, and one folder of data for each open move in `source/` and
`target/`. An open row is cleaned up after 7 days. A journal that cannot be
read makes every method refuse, and the hub still starts.

A session cannot be moved while it works or waits for an answer, if it is a
Fleet Manager or the assistant, has running child sessions, runs on a linked
hub or Node, was started by a plugin's launch integration, or uses an ACP agent
(`host.rs`). Dependency folders are not linked and no review start is recorded
on the target; the project's setup commands do run.

`tests/session_moves.rs` runs two real hubs through a proxy that can cut the
link, with a made-up `Host` (`Options::move_host`), and one hub with its real
engine and a made-up `claude`.

## The app's part

`apps/native/src/topology/session_move.rs` is the model,
`ui/topology/session_move.rs` the dialog, the card beside the chat and the
notices of both sessions. The app holds no state of a move: it reads
`sessions.moves` on every connect, on `sessions.moves.changed` (empty, up to
once a second) and after each start, resume or cancel, refused ones included.
An event that arrives while a read is out makes one more read afterwards
instead of cutting it short. A list from another connection is dropped.

**Who is offered it.** `offer()` needs both methods, a hub that has listed its
moves, a session of this computer or of a machine linked directly, and no move
of it that is still open. Whether a machine takes work from here (`dispatch`)
is known only to the owner, from `federation.peerConfig`; when it is not known
the hub refuses with its own sentence.

**One answer, one choice.** The dialog uses a check only if its request names
the session and machine on screen and its number is past the one the slot had
when it was asked, so an answer from an earlier opening is not used either. A
new connection asks again. When a move of the session appears in the list, the
dialog follows it, also when the answer to the start was lost.

**Marks are the other hub's words.** `continuedOn` on a local row names one of
this hub's links. On a linked machine's row it uses *that* machine's name for
its link, so it leads to a session here only when the list of moves or that
session's own mark says the same; otherwise the app says "another computer" and
gives no link.

The menu's two rows are in the shared kernel menu (`Item::ContinueThere`,
`Item::ContinueHere`), but only a client that sets their `Facts` shows them.

# Packing and unpacking a folder

The library below knows nothing of sessions or the bus.

The order of calls: `have` on the target, `pack` on the source, the manifest
and `objects.pack` over the link, `unpack` on the target, then `fingerprint` on
the source just before the move is confirmed. The digest of all three must be
the same.

## What must hold

**Nothing is lost in silence.** Every file in the folder is sent, or named in
`NotSent`, or the folder is refused. `scan.rs` walks the folder itself for what
`git ls-files` passes over without a word: repositories inside it, sockets and
pipes, folders git may not read, empty folders. Index entries a tree cannot
hold (`--intent-to-add`) are carried by name. Assume-unchanged and
skip-worktree files are refused when they differ from the index.

**The original is only read.** The index is copied and git works on the copy.
Objects are written to a scratch folder, by commands that do not see the
original's objects: git updates the times of objects it finds it has already.
Locks taken only to be helpful are off (`GIT_OPTIONAL_LOCKS=0`). The tests
compare the whole folder, `.git` included, with its times.

**Bytes are bytes.** What differs from the commit travels as it is on disk, with
no filter and no line-ending conversion, so Git LFS files arrive with their
content. One exception: an unchanged file whose line endings differ only through
the source's own `core.autocrlf` arrives as committed, or every file of a
Windows checkout would look edited elsewhere. `NotSent::line_endings` counts
those.

**A change during packing is seen.** `pack` reads everything again afterwards,
tries once more if it differs, then gives up. A fingerprint reads every file:
time stamps are never trusted.

**The target believes nothing.** Size and SHA-256 come first, then
`index-pack --strict` in a folder of its own, then connectivity, names and the
manifest's lists. Only then do objects join the project's. No path may reach a
Git directory by any spelling, files are only ever created new, and links are
written last. Hooks, filters and the file monitor are off. The branch name from
the source only suggests a name.

**The copy is proven.** After writing, the worktree and its index are read back
by the same scan and compared with the manifest, without excusing line endings.

**Only its own things are removed.** The new branch carries
`workspacer move <id>` in its reflog and the worktree is locked with that reason
until it is done. A failure or `cleanup` removes only what has the mark. A
finished worktree is never removed or written to again: the same id answers it
while it is as it arrived, and is refused once somebody has worked in it.

## What a crash leaves

On the source: files in the folder given to `pack`; remove that folder. A crash
in `fingerprint` leaves a copy of the index in the system's temporary folder.

On the target, `cleanup(project, id)` removes the record in
`<git dir>/workspacer-moves`, the half-filled worktree and its branch, and
`unpack` with the same id does so before it starts again. The pack of objects
that joined the project stays, after a failure too: git may already rely on it
for something else, and collects what nothing refers to by itself.

`discard(project, id, traces)` also removes a worktree that is done, with its
branch, but only while nobody has touched it.

## Limits

- 2 GiB of changed files, and of data file (`MAX_BYTES`).
- The two copies need a commit in common that `have` names.
- `index-pack --strict` refuses malformed objects, which very old histories can
  contain, if the target lacks them.
- A file edited under `core.autocrlf` keeps its CRLF, and shows as wholly
  changed on a machine without that setting.
- Where the file system has no executable bit, `Unpacked::executable_bits_lost`
  names the files.

## Validation

`cargo nextest run --locked -E 'test(session_move)'` in `services/hub-rs`. They
use real repositories; they ran on Linux only. See
[worktree artifact cleanup](worktree-artifact-cleanup.md) for the allocation
record that a finished worktree gets like any other.
