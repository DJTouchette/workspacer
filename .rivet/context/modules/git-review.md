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

Run desktop git parser/service tests, renderer git query tests, headless git
tests (especially untracked selected-repo containment), overlap checks and the
review-pane browser flow for user-visible changes.

## Pull requests from Review (Rust hub and native app)

`pr.draft` and `pr.create` live in
`services/hub-rs/src/services/workspace/pull_requests/create.rs`; the native
side is `apps/native/src/ui/workspace/review/create_pr.rs`.

- Refusals come first and are checked in one place (`create::plan`): a
  detached HEAD, the default branch (`<remote>/HEAD`, then the provider,
  then a local `main`/`master`), a branch that is its own base, a base that
  reads as an option or revision (`check_name`), nothing ahead. `pr.draft`
  returns them as `problem`; `pr.create` as errors, before any push.
- Publishing never trusts `push.default` or the branch's upstream (which may
  be `origin/main` or another remote): it is always `git push [-u] <remote>
  refs/heads/<b>:refs/heads/<b>` to the remote `pr.detect` chose, and `-u`
  is added unless the upstream already is that branch. Whether to push is
  asked of the remote (`git::remote_branch`: `ls-remote --heads` at the push
  URL), never `refs/remotes/<remote>/<b>`, which outlives a branch deleted
  after a merge. If the remote cannot be asked, the push is tried and its
  error is the answer.
- Credentials: `GIT_NO_EXEC` clears `credential.helper` for every git call.
  `git::run_remote` (push, `ls-remote`, also `git.push`) puts back only the
  helpers from `git config --system` / `--global` (`credential.helper` and
  `credential.<url>.helper`, in read order), never `.git/config` or
  `config.worktree`, adds `protocol.ext.allow=never`, and pins
  `--receive-pack` / `--upload-pack`. `GIT_TERMINAL_PROMPT=0` is set on
  every hub git call. Tests point `GIT_CONFIG_GLOBAL` at a temp file through
  the `git::TEST_GIT_ENV` task-local, not the process environment.
- An open pull request for the branch is matched only in the same
  repository (GitHub `isCrossRepository`/head owner, Azure DevOps
  `forkSource`), and is returned with `created: false`; new commits are
  still pushed (`pushed`), and a failed push is `pushError` rather than an
  error that hides the pull request. A create that loses a race also
  returns the winner.
- `git.push` (`git::push`) is the same publish (`publish_branch`), not a
  bare `git push`: the branch's own name, never its upstream's merge ref (a
  branch made from `origin/main` tracks `refs/heads/main`, and following it
  pushed the branch onto main). Remote order: `branch.<b>.pushRemote`,
  `remote.pushDefault`, `branch.<b>.remote`, `origin`, the only remote; `.`
  is passed over; a name failing `check_name` is refused. `-u` only when
  `branch.<b>.merge` is unset. Detached HEAD is refused.
- The branch is `symbolic-ref HEAD` with `refs/heads/` stripped, never
  `--short` (which answers `heads/<b>` when a tag has the same name).
- `sessionId` links through `Sessions::link_opened_pull_request`, the same
  checks as `sessions.linkPullRequest` (local, known session; an agent never
  replaces a user's link). The linker is late-bound (`OnceLock`) because the
  pull request service is built before Sessions.
- `git.status` now reports `head`. Native Review re-asks `pr.draft` and
  `pr.forBranch` (its own `review-pr-branch` slot) only when the branch,
  upstream, ahead/behind or `head` change, never on the file count, and
  only when the connection may call `pr.create`. The lookup alone is also
  re-asked when Review opens or the window regains focus, at most every
  `LOOKUP_EVERY` (30 s, the executor's clock so tests can advance it).
- A create's answer attaches to the pull request's `sourceBranch` (else the
  branch recorded in `PrCreate.branch`), never to whatever is checked out
  when it answers.
