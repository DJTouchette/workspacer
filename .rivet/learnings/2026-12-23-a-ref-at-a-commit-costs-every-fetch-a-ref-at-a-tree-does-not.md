---
title: A ref at a commit costs every fetch; a ref at a tree does not
date: 2026-12-23
confidence: high
suggested_doc: session-lifecycle
related_paths:
  - services/claudemon/src/session/checkpoints/git.rs
promoted: false
---

# A ref at a commit costs every fetch; a ref at a tree does not

## Observation
`git fetch` offers the server the commit of every local ref, whatever its
namespace, newest first, before it reaches shared history. Private refs at
commits the server has never seen (turn checkpoints did this) therefore add
round trips to every fetch and pull in the repository. Trees are never offered,
and `gc` keeps everything a tree holds, so private data belongs in a wrapper
tree: `mktree` with a metadata blob beside the content. A commit named inside
it by a gitlink or by text is not kept alive.

`GIT_TRACE_PACKET=1 git fetch` and counting `have` lines shows it, but only with
refs dated now: old ones sort after the shared history and hide the cost.

To add a git process without adding its start-up time, start it before its
input is known and feed its stdin later (`Repo::save`).
