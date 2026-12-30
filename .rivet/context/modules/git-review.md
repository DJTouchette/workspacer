---
title: Host-side git service and review pane flows
tags: [git, review-pane, ipc, hub-bus, diff, containment]
related_paths:
  - "services/hub/cmd/brain/git.go"
  - "services/hub/cmd/brain/gitactions.go"
  - "apps/native/src/workspace/line_comments"
  - "apps/native/src/ui/workspace/review"
owner: Damien Touchette
last_reviewed: 2026-12-29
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

Turn diffs are a separate read: the engine's turn checkpoints
(`sessions.turnDiff`, see the session-lifecycle doc) diff two snapshots of a
session's own work tree, never the caller's choice of repository; native
renders them with the review pane's `diff_row`.

Run desktop git parser/service tests, renderer git query tests, headless git
tests (especially untracked selected-repo containment), overlap checks and the
review-pane browser flow for user-visible changes.

## What worktrees still hold, and getting one back

- `workspace/git/checkouts.rs` answers `worktrees.list` (a project's worktrees),
  `worktrees.check` (one session's folder) and `git.updateDefault`. "Merged" is
  the default branch holding every commit; a branch with no commits of its own
  is not "merged". A squash merge leaves other commits there, so native also
  counts a session's merged pull request for the same branch.
- Nothing here removes a worktree. "Delete for good" in History only deletes the
  session; the confirmation names what stays in the folder.
- `worktrees.restore` makes a deleted worktree again, on its own branch and at
  its own path (Claude finds a conversation by its folder, so another path could
  not resume it). `worktrees.rs::record_start` writes
  `branch.<b>.workspacerForeign` for a branch made from somebody else's pull
  request, and those are never restored: the new folder would lack the review
  mark. A mark that cannot be read counts as set.
- `git.updateDefault` only fast-forwards. Where a folder has the branch checked
  out it runs `merge --ff-only` there; else it moves the ref with
  `fetch . <remote ref>:<branch>`. The project folder's own branch never changes.
- Native keeps two `worktrees.check` slots (`worktree-check` for the open
  session, `worktree-delete-check` for History) so neither replaces the other.
  The open session's folder is looked at when it stops, when the conversation is
  shown again, and after a refused launch.

## Fetching, and where a worktree starts

`services/hub-rs/src/services/workspace/git/freshness.rs` is the only code that
fetches for the user's own branches (`git.rs::fetch_commit` is for reviews).

- It fetches with an explicit `refs/heads/B:refs/remotes/R/B`, so a mirror
  refspec cannot move a local branch, and it never touches the checkout.
- Ages: 120 s when a page opens, 5 s for Refresh, 20 s for a launch. The time of
  the last one is kept per repository, not per worktree.
- `git.status` never fetches. It is polled; clients call `git.fetch` and re-read.
- `worktrees.bases` answers what `launch.spawn {worktree:true}` would start from,
  with the same code (`freshness::start`), so the label and the launch agree.
- An automatic start falls back to HEAD with a `note`. A base the caller named
  (`worktreeBase`) that cannot be found refuses the launch.

## Conflicts

`git/conflicts.rs`: an unmerged row carries `conflict` (`markers`, `undecided` for
a delete/modify or binary one, `resolved`). Stage all skips all but `resolved`;
staging one file by name still works. Commit reads the staged blobs for markers and
takes `allowMarkers` for a file that has such lines rightfully.
Stage all names the files one by one while something is skipped: git 2.56 ignores
`:(exclude)` for unmerged files in `add -A`.

## Changes left open (native)

No hub event says that a folder's git state moved, so open pages look: `/m-next` every
10 s, the native Changes page too (`review/watch.rs`; every 30 s behind another window,
and at once when it comes to the front). That read is `quiet`: it does not say "Loading…", an unchanged status redraws
nothing, and a changed one reads the diff, branch and log again without touching the
page's notice. An edit that leaves a file's status letter as it was is not seen by it.

## Committing what was shown

`git.commit` and `git.push` take an optional `branch` and `head` (as `git.status`
gives them) and refuse when the checkout is on another one; a push then sends that
commit (`<head>:refs/heads/<branch>`), so one made meanwhile stays out. `-u` does not
work with a commit as the source, so the upstream is written with `git config` after.
`/m-next` sends what the status gave (a detached HEAD has no `branch`, a repository
without a commit neither) and reads the status once more first, because an older linked
hub ignores the fields and no hub knows which files the phone listed. A file staged again
with other contents is not noticed, there or on the desktop. An empty `head` is refused:
as a push's source it would delete the remote branch.

The hub's summary for a refused push ("the remote has changes this branch does not have")
is put on every "rejected", a protected branch's or a hook's too. `/m-next` believes it only
with `non-fast-forward` or `fetch first` on Git's own `! [rejected]` line, and then asks the server again
(`git.fetch` with `refresh`: without it the hub answers from its last fetch).

## Branch review (Rust hub and native app)

`git.branchChanges` and `git.branchDiff`
(`services/hub-rs/src/services/workspace/git/branch_review.rs`, design in
`docs/branch-review.md`) compare a branch's merge base with the **work tree**,
so uncommitted work shows too. `base...HEAD` would leave it out.

- `worktrees.rs` (`record_start`) writes `branch.<b>.workspacerBase` for each
  `wks/…` branch it makes, because a worktree starts at whatever the project has
  checked out. Not for a pull request review, whose start is the author's tip.
  `git branch -D` and `-m` keep the entry right; `git update-ref -d` does not.
- The default base is the candidate with the fewest commits in `<base>..HEAD`:
  every remote's default branch, the local ones, the recorded start. A tie goes
  to a remote's branch. No network, so not `create::default_branch`.
- The start is read from the repository's own config, so it is used only as a
  full hash that names a commit.
- A rename's diff needs both pathspecs, or git reports the whole file as added.
- A file deleted in a commit and written again untracked is `D` in the diff and
  `??` in the status: one row, whose diff is `git diff <commit>:<path> -- <file>`.
- Native (`apps/native/src/ui/workspace/review/branch.rs`): an owner's hello
  lists `*` and the in-process hub lists nothing (`methods` is `None`), so
  `may_call` cannot tell that a hub is too old for a method. The view is also
  hidden once the answer is "no provider for …".
- Every connect re-selects the session (`Controller::select`), which clears and
  aborts Review's slots. Review reads again when `shell.connection` changes.
- Review's `diff` slot is shared by Changed, Branch and Commits. Ask through
  `read_diff`, which scrolls to the top only for another diff
  (`WorkspaceRequest::same_diff`); the slot keeps its text through a re-read of
  the same one, so the parsed rows are cached by text and not by answer number.
- The open pull request's target is asked for as the base. When the checkout
  never fetched that branch the hub answers a `problem`, and Review asks again
  without it (`unusable`), once.

## Staging and discarding part of a file (Rust hub and native app)

`git.applyLines {cwd, path, oldPath?, action, diff, lines}` (`git/lines.rs`) and
`git.undoDiscard {cwd, path, undo}` (`git/undo.rs`).

- `diff` is the text `git.diff` answered and is only compared with a fresh one.
  `lines` are line numbers of that text (`split('\n')`, from 0), which are also
  native's `Diff::rows` indexes. The client never sends what to write.
- New contents are put together from the file's own bytes, each shown line
  checked at its place. `git apply` is not used for that: it looks for a hunk
  elsewhere when it does not fit. It only writes the index, from a patch with the
  whole file and no context, so it fits the exact entry that was read or fails
  under git's own lock.
- A picked added line takes the place of the removed line picked with it, so one
  pair out of a changed block keeps the order.
- Refused: `filter` and `working-tree-encoding` attributes, a text converter,
  `ident` (discard), mixed endings under `core.autocrlf` (discard), lines that
  are not UTF-8, links, submodules, binaries, conflicts, discarding from a
  deleted file, a diff cut at `PATCH_LIMIT`. Only lines change: a new mode stays
  unstaged. A line picked after a last line without a newline needs that line's
  change too.
- A discard moves the file into a `.workspacer-discard-*` folder beside it, looks
  at it there and puts the new one in place without replacing anything. A write
  that came in between is noticed. `Aside` puts the file back when dropped; if
  its name was taken, the folder stays and the error says so.
- What was thrown away is a blob in the object store. What an `undo` stands for
  is only in the hub's memory (the last 200): a restart ends it, and a client
  cannot forge one. The whole-file `git.discard` answers `undo` too, but none for
  a file over 64 MB, so ask first there. A copy that fails for another reason
  stops the discard. An undo makes missing folders again, never through a link.
- Discards, undos, line changes and staging take turns per work tree
  (`exclusive`): a file being discarded is out of its place for a moment, and
  another call read that as a deletion.
- Native: `review/stage_lines.rs`. `line_edits` offers this only while the rows
  on screen are those of the diff slot's own text, which goes back unchanged. A
  hunk's lines are read from that text (`diff::changes_under`), because the rows
  stop at `MAX_ROWS`. Discards are kept as a stack: two in one file only undo in
  that order. One that cannot be undone leaves room for another file's last one.
  They are not in `extras.notice`, which the next read clears.
- A path from a caller is a pattern to git unless it goes through `literal`:
  `git clean -- 'a[1].txt'` deleted `a1.txt` as well.

## Line comments (native app)

Design: `docs/branch-review.md`, Part 2. Model, message, storage and finding
lines: `apps/native/src/workspace/line_comments/` (no UI).

- `review/gutter.rs`, `comment_form.rs` and `comment_list.rs` report what was
  touched and know no session. `review/comments.rs` owns the comments: which
  session they belong to, saving, attaching, sent.
- Lines are picked by `diff_pick.rs`. A press on a line picks plain lines (Quote,
  Copy, Open); a press on **+** picks for a comment, on one side. `DiffSource`'s
  `comments` says what a comment there is made on; `None` (turn cards) has no
  gutter.
- Comments are looked for again in `diff_body`, once per parsed diff, view and
  change of the comments (`mark_comments`). A diff that was cut short answers
  `Unknown`, which leaves a comment as it was; only a whole diff outdates one.
- Every `diff`/`show` in the hub passes `--src-prefix=a/ --dst-prefix=b/`
  (`git.rs::command`), or `diff.noprefix` would change the names in a patch.
- `store::save` merges by comment id: what this window last read, what it has,
  and what the file holds. It returns the result, which becomes the memory.
- The old side is removed lines only, so a context line has one side.
- `message::split` must undo `message::write` for any comment. Everything a
  person or a file wrote is indented by two spaces; the closing sentence is not.
  Changing either text stops older messages from drawing as a card.
- The transcript splits comments off **before** attachments: quoted code can
  hold something that reads as an attachment marker.

## Limits, links and drafts (Rust hub and native app)

- A commit runs the repository's hooks, so it gets `COMMIT_TIMEOUT` and a push
  or pull `TRANSFER_TIMEOUT`, not the 30 s of a read. Three numbers must keep
  their order: the git process's, the method's budget in `protocol.rs`
  (`provider_timeout`), and native's `answer_within` in `wire/backend.rs`.
- A patch is cut at `PATCH_LIMIT` bytes of JSON, on a whole line, and answered
  with `truncated: true`: one bus frame past 16 MiB drops native's connection.
  Its line counts are then short, so native shows the branch list's or none.
- `operand` resolves the folders of a path but never the last component: a
  symlink is staged, diffed and discarded as itself.
  `git diff --no-index /dev/null <link to a folder>` still reads `<folder>/null`,
  also outside the repository, so an untracked link to a folder has no diff
  (`new_file`).
- A staged rename needs both names (`git.diff` with `oldPath`, from the
  status row's `orig_path`), as in Branch.
- `git status` columns are `" "` when unchanged, never empty, and `?` when new.
  A file with both columns set has two diffs.
- Laying out and coloring one line takes time that grows with its square: 1 MB
  on a line held the native window for 9 s. `conversation/diff.rs` cuts a row at
  `MAX_LINE`, and a cut row is not colored.
- One input that serves many subjects (commit message, pull request comment,
  thread reply) goes through `ui/workspace/drafts.rs`: bind it to its subject,
  and forget the text when the answer says it was sent, never on the click.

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
  `git::run_remote` (push, `ls-remote`, also `git.push` and `git.pull`) puts back only the
  helpers from `git config --system` / `--global` (`credential.helper` and
  `credential.<url>.helper`, in read order), never `.git/config` or
  `config.worktree`, adds `protocol.ext.allow=never`, and pins
  `--receive-pack` / `--upload-pack`. It puts back NO helper when the
  repository's own config (`config --local --includes --name-only --list`,
  plus `--worktree` when `extensions.worktreeConfig` is on) has a
  `git::connection_key` (`http.*` including URL-scoped, `url.*`,
  `remote.*.proxy`, `include.*`/`includeIf.*`, `push.recurseSubmodules`,
  every `credential.*` but `*.helper`, e.g. `credential.protectProtocol=false`,
  and so also a repo-local `credential.useHttpPath`, common for Azure
  DevOps) or cannot be read. Not `submodule.*`: `git submodule add`/`init`
  always write `submodule.<name>.url`/`.active`, and `--recurse-submodules=no`
  alone stops a submodule push. Those keys let
  a repository send a helper's credential for github.com to its own server
  (`http.curloptResolve` + `http.sslVerify=false`, a proxy, a CA file), and
  a URL-scoped `http.<url>.sslVerify` beats any `-c` override. An auth
  failure then leads with "Not using your saved Git credentials because
  this repository's config sets <keys>". `GIT_TERMINAL_PROMPT=0` and
  `GCM_INTERACTIVE=never` are set on every hub git call. `publish_args`
  passes `--recurse-submodules=no`: a submodule's push reads
  `.git/modules/<sub>/config`, which nothing checks, and inherits the `-c`
  helpers through `GIT_CONFIG_PARAMETERS`. Tests point `GIT_CONFIG_GLOBAL` at a temp file through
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
  is passed over; a name failing `check_name` is refused. `-u` unless the
  upstream already names the branch (`branch.<b>.merge` is `refs/heads/<b>`
  on a real remote), and the reply's `tracking` then names `<remote>/<b>`
  for Review's notice. Detached HEAD is refused.
- `pr.create` takes an optional expected `branch` (Review sends the one its
  form was opened on) and refuses before any push when another is checked
  out.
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

## Watching linked pull requests (Rust hub)

`sessions/service/watch.rs` holds the rules for telling an agent about what
its session is linked to; `sessions/service/pull_request_watch.rs` is the pull
request `Adapter` (what to read, what is news, how it is worded). Another
source implements `Adapter` and gets one more `watch.pass(…)` in
`Sessions::run_link_watch`.

- Timers are per (source, subject), never per session: a due subject is read
  once and every session watching it is considered. The five-minute gap
  between messages is per session and shared by all sources.
- Idle is judged after the read, right before the send. The seen baseline in
  `pr-links.json` moves only on `MessageOutcome::Delivered`; an `Uncertain`
  send starts the gap but is told again after it.
- The watch shares the session service's task, whose end stops the hub, so
  every step runs in `contained`. `Links` ignores lock poisoning for the same
  reason (each session snapshot reads it), which is safe because changes are
  made on a copy.
- Never call back into `Links` (or `Service::posted_by_us`, which reads it)
  from inside `Links::modify`: it holds the one lock.
- Azure DevOps comment ids restart at 1 in every thread. Compare comments by
  `PrRef::comment_key` (`thread/comment` there, the bare node id on GitHub),
  and across pull requests by `global_comment_key`. Bare ids from hubs through
  0.171.0 are converted on the link's first read (`Link::upgrade_seen`).
- `pr-links.json` also keeps the last 2,000 ids the hub posted, and
  `sessions.forget` drops the session's entry. Closing a session does not: it
  stays in History and may be resumed with its link or its explicit unlink.
- What an agent has been told besides comments is `Link.told`: the state, the
  ids of its reviews, and the last commit whose failure was announced. Each
  part is `None` until it was read once, and then starts from what is there:
  a `pr-links.json` written by 0.171.0 announces nothing old. It is separate
  from the stored details, which `pr.get` and every read refresh, so a
  refreshed row never swallows news.
- Except for a pull request created after its session's `started_at`
  (`Link::expect_news`, `duringSession` on the wire): its `Told` starts empty but
  known, so what its first read finds is told, and native alerts. Not for one a
  person linked by hand, nor for a reviewer. One opened with `pr.create` counts
  whoever pressed the button.
- A turn's end (`Sessions::turn_ends`, marked in `refresh`) wakes the watch, which
  looks the branch up again if it last did 20 s ago or more. Otherwise every 5
  minutes. Auto-linking runs before the pass, so a new link is read at once.
- A link whose end the agent was told of no longer blocks auto-linking, and an
  agent may replace a user's ended link (`Link::ended`). An untold end does block:
  replacing the link then would lose the news of the merge.
- Sessions that have ended are followed too, every 30 minutes, for 30 days after
  the link was made and until the pull request ends. They are never told.
- A conflict is news once, when `mergeable` turns to conflicting, and again only
  after a read said it was gone. Unknown (GitHub is still working it out) is
  neither.
- CI is news only when every check on the head commit has ended
  (`Checks::settled`), once per commit; passing is news only after an
  announced failure. A pull request whose required check never reports
  therefore never announces a failure, though its row shows one.
- Details are optional part by part. GitHub answers one query for everything
  and keeps what it could read next to `errors[].path`; a server that does
  not know a field is asked again for the plain ones. `None` (unknown) and
  `CheckState::None` (no checks) are not the same.
- Lists are asked newest first (`last:100`) and flagged `truncated` when
  older entries exist, so what is missing is never the news.
- A stored link is parsed by `links::linked`, with GitHub as the hint: its
  host was accepted when it was linked, and a GitHub Enterprise address does
  not say what it is. Requests about a link send its `provider`.
- `sessions/link_updates.rs` writes the message: discussions
  (`- place (thread id)`) and events (`- title (event kind)`). Provider text
  in a title goes through `titled`, everything else is quoted. Clients draw
  kinds they do not know, so a new source or kind needs no client change.
  `contracts/link-update-message-cases.json` pins the writer and the three
  readers (native, `/m` and `/remote`).
- The switches are `pullRequests.autoLink` and `pullRequests.notifyAgent` in
  config.yaml (Settings, Workspace, Pull requests in native); both default on.

- Link updates have three sources: a linked pull request and an attached
  ticket (both through `watch.rs`), and the user's decision on a ticket change
  the session proposed (`ticket_decisions.rs`, which waits seconds, not
  minutes). Both senders take turns through one `pace.rs`: a row says busy only
  some time after a message, so "idle" alone would let both send at once.

## Watching attached tickets (Rust hub)

`sessions/service/ticket_watch.rs` is the ticket `Adapter` of the same watch
(`docs/tickets.md` has the behaviour), one instance for each tracker. The watch runs when there is a pull
request service or a ticket service.

- Tickets are read in batches, so the adapter paces itself: `look()` runs
  before `watch.pass`, does the reads, and `watched()` then offers only the
  tickets read in this pass. It lists the references afresh each time, because
  a launch writes them straight to the store.
- One `key in (...)` search says which tickets moved (`updated`); only those
  are read in full. Jira refuses the whole search (400) for one key it does
  not know, so a refused batch is halved until the bad keys stand alone. Any
  other error, and 429 with its Retry-After, waits and is never news.
- What an agent knows of a ticket is in `<config>/ticket-watch.json`
  (`ticket-watch-gitlab.json`, `ticket-watch-gitea.json`,
  `ticket-watch-github.json`): status,
  a fingerprint of the description, the newest comment ids. It moves only on
  a delivered message. Muting or detaching drops it, so unmuting starts afresh
  instead of sending everything missed.
- "Ours" is `tickets/ledger.rs`. A write is recorded as expected before it is
  sent (its text as a fingerprint), so neither a read that races Jira's answer
  nor a write whose answer was lost comes back as news.
- Whether a ticket reports is `Reference::notify`: unset means the user's do
  and the agent's do not. Clients read `updates` (`on`, `muted`, `limit`).
  `sessions.setReferenceNotify` is the owner's alone. A session token has
  operator scope and may attach with `source: "user"`, so an attach (or a
  launch) from any caller but the owner starts muted; otherwise detaching and
  attaching again would unmute.
  A job runs with the owner's authority too, so `Caller::hub_service` marks the
  hub's own services and `write::in_person` leaves them out.

## Adding a pull request provider or a tracker

- Pull requests: implement `GitProvider` (`pull_requests/`), add the arm to
  `with_provider!` and a `Kind` in `remote.rs`. Tickets: implement
  `TicketProvider` (`tickets/tracker.rs`), add the arm to `with_tracker!` and a
  `TrackerId`. No dynamic dispatch, no provider parameter on a ticket call:
  `Service::route` reads the tracker from the key (`PROJ-12` is Jira's,
  `owner/repo#12` belongs to the server whose `projects` list it).
- `servers.rs` holds what both sides of a self-hosted server share: site and
  token. A token goes only to the configured site, because a remote or a pasted
  URL can name any host. `servers::plain` keeps text from running GitLab quick
  actions; every body sent to GitLab goes through it.
- `links.rs` keeps an entry of `pr-links.json` it cannot read and writes it
  back, so an older hub does not lose what a newer one linked.
- Seen on real servers (GitLab 19.7, Gitea 28.5), not in their docs: Gitea says
  `mergeable: false` for every draft and while it still computes it; its issue
  search matches whole words only; `/issues/N` also answers with pull requests;
  its `updated_at` has whole seconds. GitLab links an issue as
  `/-/work_items/N`, and `/-/issues/N` still works.
- GitHub's issues (`tickets/github.rs`) use pull requests' sign-in: one
  `Credentials` for both services, so a `gh` account switch reaches both. Reads
  are GraphQL, changes REST. REST's `/issues` lists pull requests too, which
  crowd the issues out of a page; GraphQL answers for every listed repository
  at once, but errors arrive with a 200 and a path. A path into a repository
  costs that one only (`List::problem`); a partial answer is never read as an
  empty list or as an issue without comments.
- GitHub traps: a transferred issue answers from its new repository, so the
  answer's repository is compared with the one asked for; a comment on a pull
  request is the same REST call, so an issue is read before one is sent; an
  assignee is dropped without a word when the user has only read access;
  `databaseId` is too small for today's comment ids (the id is taken from the
  comment's URL); a rate limit can be a 403, or a 200 with `RATE_LIMITED`. The
  tests' stand-in was written from the docs and the published schema, not from
  a live server.
- A session can carry links to issues of repositories nobody listed. They have
  no `updates` and take none of the five places: `SessionReferences::follow`
  asks `tickets::Service::follows`.
- `pull_requests/live_tests.rs` says how to run the ignored `live_*` tests
  against real servers. The stand-in tests were written from their answers.

## A worktree's project

- `projects.<path>` is matched by folder, and Workspacer's worktrees live outside
  the project's. `Service::project_git` falls back to the main checkout
  (`worktrees::main_checkout`). Without that, a GitHub Enterprise remote in a
  worktree is not recognised as GitHub, and `git.remote` is ignored.
- The app writes a bare `lastOpened` entry for each folder a session is started
  in, worktrees and the home folder included. Only an entry with a provider or a
  remote counts, or one on the top of a repository (its "Automatic", which is
  saved as nothing), and the deepest of those wins. For a worktree, one on a folder
  above it is not its own: the main checkout's comes first.
- A resolved Windows folder starts with `\\?\` and a project's key does not:
  `project_git` compares both through `paths::plain_path`.

## Reviewing other people's pull requests

- `pr.inbox` (`pull_requests/inbox.rs`) derives repositories from the remotes
  of the hub's configured projects plus the folders the client names, asks
  each provider host once, and reports a failure per source, never for the
  whole answer. Nothing polls it.
- `pr.diff` (`pull_requests/diff.rs`) reads the head before and after the files
  and answers for one commit. Azure DevOps serves no patches: it compares the
  blobs of the newest iteration itself.
- `pr.submitReview`'s `comments` (`pull_requests/line_comments.rs`): GitHub and
  Gitea take them inside the review. GitLab and Azure DevOps take them one by
  one before it, and a stop half way answers `partial` with how many are there,
  never an error, which would invite sending them twice. GitLab names an
  unchanged line by both sides' numbers (`otherLine`); Azure DevOps wants the
  file's `changeTrackingId` in the newest iteration.
- `pr.submitReview` (`pull_requests/review.rs`) is for the user in
  person: an authenticated host connection, or a paired device with Full control
  (`auth.rs::PULL_REQUEST_WRITES`; the broker reads its stored record for every
  call and names it in `Caller::decider`), trusted, operator scope, no plugin. A
  session token is operator scope too, so scope alone never decides. No switch
  per device, unlike tickets and sites: Full control can push already. It is one of
  `auth.rs::PERSONAL_METHODS`, with the three ticket writes: the hub's own
  services hold the owner's authority and act for agents, so the broker refuses
  these methods on their connections, and `jobs.rs::refuse_personal` refuses
  them when a job is saved and again when it runs (context steps, earlier names
  and `hub:<peer>/` included). A new owner-only method has to be put on one
  side in the `auth.rs` test. The head is read right before posting and the
  commit is pinned in the request; a lost answer is `uncertain` and nothing
  retries. There is no MCP tool.
- `pr.merge` and `pr.markReady` (`pull_requests/merge.rs`) follow the same
  rules through the shared `pull_requests/once.rs`; put a new write that speaks
  for the user there too. GitHub's `mergePullRequest` lets an administrator
  past branch protection without a word, so the hub reads `mergeStateStatus`
  first and refuses anything but a clean (or, once shown, unstable) state.
  `enablePullRequestAutoMerge` also enters a merge queue. After a lost answer
  the state is read again, never the request sent again. Merges left to the
  provider differ: GitLab drops one when somebody pushes (`push_cancels`),
  Gitea and Azure DevOps keep it and don't tie it to a commit, so both read the
  head once more after asking and take it back when it moved.
  `live_tests.rs` merges for real on a throwaway GitLab or Gitea with a runner.
- `pr.checkLog` and `pr.rerunCheck` (`pull_requests/check_log.rs`) work on a
  check that failed on the last commit, found among those `pr.get` lists.
  `Check::id` is the provider's own handle; without one another service ran
  it. On GitHub it comes from the check's page address, which whoever made the
  check chose, so the job's `head_sha` is compared before anything is read or
  run. GitLab numbers jobs and outside statuses together and leaves `target_url`
  empty for a job of its own; Gitea's page numbers are not its API's ids; on
  Azure DevOps a check is a whole build, which keeps its id when run again. Order matters in a log: terminal codes off, private keys masked over
  all that is kept, then `secrets::mask_output` on the lines shown, then cut.
  A log is cut at whole lines, because half a token is recognised by nothing.
- The watch reads logs in `fetch`, only for a failure an idle author has not
  heard of (`Links::unheard`). `ToldCi::rerun` makes a second failure on the
  same commit news; `MAX_RERUNS` keeps that from becoming a loop.
- `launch.spawn {reviewPullRequest:{url,provider?}}` checks out the head
  (`refs/pull/N/head`; the source branch, or the fork's, on Azure DevOps)
  under a dedicated ref and a `wks/` branch. The link with the role `review`
  is stored before the agent starts and taken back only when it certainly did
  not start.
- A review worktree is marked `"review": true` in
  `<gitdir>/workspacer-allocation.json`, outside the checkout, where the pull
  request cannot write it. An unreadable marker counts as a review.
  `worktrees.rs::add_foreign` makes the worktree with `--no-checkout` on an
  empty commit, writes the marker, and only then resets it to the pull
  request's commit with hooks and filters off. A crash therefore leaves an
  empty worktree or a marked one, never an unmarked copy of the code. Keep that
  order. A failure on the way removes the worktree and its branch.
  `spawn_plan::isolate` reads it for EVERY launch in such a folder: children,
  resumes, forks and pre-warms (`launch.prewarm` builds its plan after
  `isolate`). A new launch path must go through it as well.
- Isolation: Claude gets `--setting-sources user` and a strict MCP config.
  Codex gets the folder as untrusted plus `project_doc_max_bytes=0`. Both get
  git with hooks, filters and fsmonitor off through `GIT_CONFIG_PARAMETERS`.
  Other providers are refused, because nothing verified keeps them from
  loading the checkout's configuration. Claude may still read `CLAUDE.md`.
- `launch.models` starts a provider CLI in the folder it is given, and OpenCode
  or Pi would load plugins there, so in a review worktree it asks from the
  home folder. Keep any new probe that runs a CLI out of the checkout too.
- claudemon takes no turn checkpoints in a review worktree: `git add` there
  could run filters.
- The watch tells a reviewer only about new commits and the end. `needs()` in
  native is empty for a review link, so a failing check of somebody else's
  never alerts the user.

## Folders without Git

`git.init {cwd}` only runs `git init`: no `git add` and no commit, and it refuses
a tracked folder, the home folder and a filesystem root. Until a first commit
exists a worktree cannot be made, so `git.status` answers `head: null` and the
new-session form turns the switch off.
