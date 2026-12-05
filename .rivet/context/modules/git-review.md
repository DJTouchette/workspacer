---
title: Host-side git service and review pane flows
tags: [git, review-pane, ipc, hub-bus, diff, containment]
related_paths:
  - "services/hub/cmd/brain/git.go"
  - "services/hub/cmd/brain/gitactions.go"
owner: Damien Touchette
last_reviewed: 2026-09-26
---

# Host-side git service and review pane flows

The desktop host and headless brain expose `git.*` using the system `git`
binary; the brain’s review mutations and commit-history reads are in
`services/hub/cmd/brain/gitactions.go`. Authenticated agents have ambient host-path access, so callers may
select any repository the desktop user can access. Workspacer does not restrict
repository selection to live-agent cwd roots.

Once selected, semantic repository containment remains. `rev-parse
--show-toplevel` establishes the work-tree root, commands run from that root,
and caller pathspecs are anchored beneath it. The untracked-diff operand must
remain inside the selected work tree because `git diff --no-index` reads it as a
filesystem path. This is selected-object integrity, not a directory grant.

Key invariants:

- Resolve every cwd through `rev-parse --show-toplevel`.
- Treat `git diff --no-index` exit 1 with output as success.
- Keep porcelain and numstat rename parsers in sync.
- The router is single-owner; declare intentional desktop/headless overlaps.
- Renderer status types remain backward-compatible with older hosts.
- Remote view/triage/operator method policy remains separate from repo paths.

`git.push` (hub `services/hub-rs/src/services/workspace/git.rs`) always
names its refspec: `push <remote> HEAD:<upstream merge ref>` when the branch
pushes where it pulls from, `HEAD:refs/heads/<branch>` otherwise, and
`push -u <remote> HEAD:refs/heads/<branch>` on a first push (remote from
`branch.<name>.pushRemote`, `remote.pushDefault`, the upstream, `origin`, or
the only remote). It never relies on `push.default` or a configured push
refspec, so it cannot publish other branches or the turn checkpoint refs
under `refs/workspacer/`; a detached HEAD is refused. The hub `git` test
`push_names_its_refspec_and_never_publishes_other_refs` covers it.

Turn diffs are a separate read: the engine's turn checkpoints
(`sessions.turnDiff`, see the session-lifecycle doc) diff two snapshots of a
session's own work tree, never the caller's choice of repository; native
renders them with the review pane's `diff_row`.

Run desktop git parser/service tests, renderer git query tests, headless git
tests (especially untracked selected-repo containment), overlap checks and the
review-pane browser flow for user-visible changes.
