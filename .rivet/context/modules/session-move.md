---
title: "Session move: packing a folder's work for the same project on another machine"
tags: [hub, rust, git, worktree, federation, multi-machine, data-safety, security]
related_paths:
  - "services/hub-rs/src/services/topology/session_move/mod.rs"
  - "services/hub-rs/src/services/topology/session_move/scan.rs"
  - "services/hub-rs/src/services/topology/session_move/pack.rs"
  - "services/hub-rs/src/services/topology/session_move/unpack.rs"
  - "services/hub-rs/src/services/topology/session_move/submodule.rs"
  - "services/hub-rs/src/services/topology/session_move/lfs.rs"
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
tests use real repositories; they ran on Linux only, also with the temporary
folder on a disk that folds case (`TMPDIR` on a `ciopfs` mount with
`attr_timeout=0,entry_timeout=0`; binding a socket fails there). See
[worktree artifact cleanup](worktree-artifact-cleanup.md) for the allocation
record that a finished worktree gets like any other.
