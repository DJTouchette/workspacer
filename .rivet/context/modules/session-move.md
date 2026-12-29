---
title: "Session move: packing a folder's work for the same project on another machine"
tags: [hub, rust, git, worktree, federation, multi-machine, data-safety, security]
related_paths:
  - "services/hub-rs/src/services/topology/session_move/mod.rs"
  - "services/hub-rs/src/services/topology/session_move/scan.rs"
  - "services/hub-rs/src/services/topology/session_move/pack.rs"
  - "services/hub-rs/src/services/topology/session_move/unpack.rs"
  - "services/hub-rs/src/services/topology/session_move/have.rs"
  - "services/hub-rs/src/services/topology/session_move/names.rs"
  - "services/hub-rs/src/services/topology/session_move/git.rs"
  - "services/hub-rs/src/services/topology/session_move/tests.rs"
owner: Damien Touchette
last_reviewed: 2026-12-29
---

# Session move: packing and unpacking a folder's work

`services/hub-rs/src/services/topology/session_move` is a library for a move
between two linked hubs. It has no bus method, no UI and no session logic, and
nothing calls it yet. It is not a **Handoff**, which continues a Session with
another Provider.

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

`cargo nextest run --locked -E 'test(session_move)'` in `services/hub-rs`. The
tests use real repositories; they ran on Linux only. See
[worktree artifact cleanup](worktree-artifact-cleanup.md) for the allocation
record that a finished worktree gets like any other.
