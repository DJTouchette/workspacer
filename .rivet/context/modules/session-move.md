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
  - "services/hub-rs/src/services/topology/session_move/submodule.rs"
  - "services/hub-rs/src/services/topology/session_move/lfs.rs"
  - "services/hub-rs/src/services/topology/session_move/have.rs"
  - "services/hub-rs/src/services/topology/session_move/names.rs"
  - "services/hub-rs/src/services/topology/session_move/git.rs"
  - "services/hub-rs/src/services/topology/session_move/tests.rs"
  - "apps/native/src/topology/session_move.rs"
  - "apps/native/src/ui/topology/session_move.rs"
  - "apps/native/src/ui/tests/continue_on.rs"
  - "apps/native/tests/session_move_hub.rs"
owner: Damien Touchette
last_reviewed: 2026-12-29
---

# Session move

A move continues a session on another machine, with its uncommitted work: a new
session starts in a new worktree there, and the old one stays, marked with where
it went on. It is not a **Handoff**, which continues a Session with another
Provider. The native app offers it; the phone and the terminal client do not yet.

## The hub's part

The hub the user is at is the **driver** (`driver.rs`). One of source and
target is that hub, the other one linked hub; both directions run the same
steps. For the part that is here the driver calls `parts.rs` directly, for the
other one over the link as `hub:<peer>/moves.*`. No link back is needed.

`look`, `folders`, and once the project is known `have` and `look` with it
(the check) -> `brief` -> `have` -> `pack` -> `receive` ->
`read`/`write` -> `unpack` -> `start` -> `release`. The brief comes before the
pack, because the agent that writes it may change files.

**What the source sees of it.** The hub does not write to the source's folder or
end its session. But with the brief `agent`, the default, that agent writes the
notes: one more turn in its conversation, which uses tokens, and in which it
could change files. `sessions.moveCheck` takes `brief` too and says so in
`notes`. `summary` and `digest` leave the conversation alone.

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

**Nothing starts that the source does not know of.** Only `moves.brief` without
a `digest` opens a move on the source. Before the launch the driver sends the
digest along, and the source refuses unless that move is open still and packed
as that. After a launch whose answer was lost, the driver first asks the target
with `moves.start` without a `launch`, which starts nothing.

**Notes that may not have arrived are kept.** The launch receipt says whether the
first message got to the agent. If not, or if nobody knows, the target keeps it
as `target/<id>/notes.md` for 7 days, the move's `notesFile` names it, and a
note tells the user. The agent is never started again for it.

**The source is marked last.** `moves.release` needs the digest the target
reported, the same as was packed, and then a fresh fingerprint, the same last
turn and an idle session. Otherwise it answers `changed` and marks nothing.
`continuedOn` and `movedFrom` reach the rows through `journal::Marks`. If the
source has forgotten the move, or its link is gone, the move still ends as
`done`, with a note that the original could not be marked. An answer that is
only lost, or a link with too little access, stops the move, and it can go on.

**What stays behind is said twice.** The check reads one side only, so it does
not know which commits will be sent, and with them the local tags and older Git
LFS contents that stay. Once packed, `carry` adds a note with what the check's
notes do not say yet. The session's folder is `Unpacked::folder`, never a path
joined from the manifest.

**An unrelated project is refused by the check.** `moves.look` with `have` only
answers whether the source has a commit to build on, as `pack` finds out much
later: before the agent spends a turn on its notes, and before there is a move
to continue. A source with an older hub answers the plain look, and one that
takes too long (`TOGETHER`) is not waited for: then `pack` says it.

**A stopped move that is cancelled is not stopped.** `cancel` puts `state` back
to `reached` with `cancelling`, so no client offers to continue what is being
undone. The app reads a row of an older hub the same way.

**A restart continues nothing.** The driver turns unfinished moves into
`stopped`. Whether a move goes on is what `Driver::running` says, not the saved
state: that it stopped may not have reached the disk. A cancel discards on the target and then on the source. It is
refused once a session started there; while that is not known, the move stays
`stopped` and says so. `discard` keeps a worktree somebody has used (compared
with `traces`, taken when the hub last did something there).

**Who may call.** `admission::move_caller`: `moves.*` only a linked hub with an
operator credential, `sessions.move*` only the user's own operator clients. An
agent's `session:` token, a facade token, a plugin and a client's own
`hub:<peer>/moves.*` are refused. Each row belongs to the credential that
opened it. Sending to a hub also needs its link's `dispatch`.

**Access.** `host::access` lists the permission modes of each provider and is the
only place that says which are full access. Both sides use it, and a mode that
is not on it, or not spelled exactly so, is refused: providers read modes more
freely than this. The new session gets the source's permission mode. Full access goes
along only with `fullAccess: true` from the user, else the new session asks.
Profile, MCP items, account and parent stay behind.

**Answers are cleaned.** `driver::received` takes control characters and marks
that turn text around out of every answer, and bounds its texts and lists. Only
what passes through to the target as it is (manifest, data, commit ids) is left
alone, and the target checks that.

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
engine and a made-up `claude`. `apps/native/tests/session_move_hub.rs` drives
the app's controller over two complete apps, there and back.

## The app's part

`apps/native/src/topology/session_move.rs` is the model,
`ui/topology/session_move.rs` the dialog, the card beside the chat and the
notices of both sessions. The app holds no state of a move: it reads
`sessions.moves` on every connect, on `sessions.moves.changed` (empty, up to
once a second) and after each start, resume or cancel, refused ones included.
An event that arrives while a read is out makes one more read afterwards
instead of cutting it short. A failed read leaves the last list of the
connection on screen, says so, and is made again after 5 seconds, then after
twice as long each time. A list from another connection is dropped. A hub that
answers that it has no such method, or not for this client, is asked once per
connection and nothing is shown: an owner's method list is `*`, so an older hub
cannot be told apart before.

**The dialog has the keyboard.** While it is open the window's key context is
`MoveDialog` and focus is held in it (`hold_move_focus`), so no letter answers a
permission request or types into the chat behind it. The question before the
window closes is above it and does the same for itself (`ClosingQuestion`,
`hold_closing_focus`): one Tab trap, `dialog_tab`, serves whichever is on top.
Usage, Diagnosis and a narrow window's tasks (`ui/shell/covers.rs`) hold it
only while neither of those two is open.

**What asks for care is always in sight.** The switch for full access is below
the part of the dialog that scrolls, and that has a scrollbar whenever there is
more. Cancel stands alone at the left: a button that goes away when it is
pressed must not leave Cancel under the pointer.

**Who is offered it.** `offer()` needs both methods, a hub that has listed its
moves, a session of this computer or of a machine linked directly, and no move
of it that is still open. Whether a machine takes work from here (`dispatch`)
is known only to the owner, from `federation.peerConfig`; when it is not known
the hub refuses with its own sentence.

**One answer, one choice.** The dialog uses a check only if its request names
the session, machine and brief on screen and its number is past the one the slot
had when it was asked, so an answer from an earlier opening is not used either.
Another brief or a new connection asks again; for a brief the last answer stays
on screen meanwhile, without its notes, and nothing can be started from it. When a move of the session appears in the list, the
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
skip-worktree files are refused when they differ from the index. What the walk
finds under a name git does not have is refused, unless the disk says it is a
known file under another spelling and no second file claims that name.

**`core.ignoreCase` is not believed.** Where it is wrong git hides files. The
disk is asked instead, without writing: does `.git` answer to `.GIT` although
no such name is listed (`folds_case`).

**A submodule is read like the project.** Only its commit id goes, so
`submodule.rs` runs the same scan in it, and in those inside it, and refuses
any difference. No filter of it is run: line endings are left to git, a Git LFS
pointer is computed from the file, and for any other filter git's own note of
the file's size and times decides. Its commit must be on a remote branch or be
where a shallow history ends, which was fetched. One that only a tag has is sent
and named in `NotSent::submodules_unproven`; any other is refused.

**The original is only read.** The index is copied and git works on the copy.
Objects are written to a scratch folder, by commands that do not see the
original's objects: git updates the times of objects it finds it has already.
It does the same to `sharedindex.*` whenever it reads a split index, so the copy
is made whole with a stand-in Git directory (`copy_index`), and every command
that reads an index gets the copy (`Scan::git`).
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
the source only suggests a name. The session's folder is `Unpacked::folder`, and
never the manifest's `subfolder` joined by hand: that may be, or lead through, a
link the source sent. If it did not arrive, `folder` is the worktree and
`subfolder_missing` says so.

**Private stays private.** What only its owner can use on the source is named
in `Manifest::private` and is created 0600 or 0700, never tightened afterwards.
The pack with such a file is readable by its owner only.

**The copy is proven.** After writing, the worktree and its index are read back
by the same scan and compared with the manifest, without excusing line endings.
A file counts there under the name its folder lists, or a rename that changes
only the case could never pass on a disk that takes both names for one.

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
- `NotSent::lfs_contents` names what Git LFS pointers stand for and is not on
  disk. At most 100,000 small files are looked at; `lfs_unchecked` says when
  there were more. It does not know what an LFS server has.
- A partial clone is refused if it lacks objects the work needs, as the target
  (`PartialClone`) and as the source (`PartialSource`).
- A submodule fetched with `--depth` of 2 or more at a commit that no remote
  branch or tag has is refused: only the end of its history proves a fetch.
- Only files without any access for group and others are private. Windows has no
  such modes to read or set. When the target's git repacks its objects, it uses
  its own modes.
- A submodule file with a filter other than Git LFS is taken for changed when
  git's note of it is not fresh. `git status` in the submodule refreshes it.
- `index-pack --strict` refuses malformed objects, which very old histories can
  contain, if the target lacks them.
- A file edited under `core.autocrlf` keeps its CRLF, and shows as wholly
  changed on a machine without that setting.
- Where the file system has no executable bit, `Unpacked::executable_bits_lost`
  names the files.

## Validation

`cargo nextest run --locked -E 'test(session_move)'` in `services/hub-rs`. The
tests use real repositories. Versions of git differ: 2.51 fails where 2.49 and
2.56 pass, so also run them with another one, mounted over `/usr/bin/git` in a
private mount namespace (`unshare -m`). On a Mac, `real_sessions_leave_and_arrive`
uses Apple's git and the others the first in `PATH`. With 2.39, which cannot
switch off lazy fetching, `a_partial_clone_that_lacks_what_is_sent` fails. They
also ran on Linux with the temporary folder on a disk that folds case (`TMPDIR` on a `ciopfs` mount with
`attr_timeout=0,entry_timeout=0`; binding a socket fails there). See
[worktree artifact cleanup](worktree-artifact-cleanup.md) for the allocation
record that a finished worktree gets like any other.
