# Branch review and line comments

Status: built (2026-12-29), all four steps of the work plan. What is left is
under [Later](#later).

Two additions to the native app's Changes page:

1. **Branch**: everything a branch changes compared with its base, committed or
   not, in one list.
2. **Comments**: write notes on lines of a diff, then send them to the agent
   as one message.

## Problem

Changes shows the working tree, or one commit at a time. An agent that commits
as it goes leaves the page saying "No uncommitted changes" at the moment its
work is ready to read. The only way to see the whole result is to open each
commit, or to open a pull request.

Once you find something wrong, you describe the place in prose ("in the auth
file, where you read the token…"). Review threads on a pull request can be sent
to an agent, but there is no way to comment before one exists.

## Goals

- One view answers "what did this agent change?", whether or not it committed.
- The base is right without setup in the common cases, always visible, and one
  click to change.
- Several comments go out as one message, and the agent can find each place even
  if the file has moved on.
- No network access and no writes to the work tree when reading a diff.

Not in this design: posting line comments to GitHub or Azure DevOps, staging
single hunks, side-by-side diffs, commenting from the phone, and marking a
comment as "fixed" automatically. [Later](#later) covers how some of them fit.

## Part 1: the Branch view

### What is compared

The **merge base** of the branch and its base, against the **work tree**:

```sh
git diff -M <merge-base>            # committed, staged and unstaged together
git status --untracked-files=all    # plus untracked files
```

`base...HEAD`, which `pr.draft` uses, is not enough: it leaves out everything
uncommitted, and an agent has often committed only part of its work.

### Choosing the base

Always comparing with `origin/main` gives wrong answers. `worktrees.rs` starts
an agent's branch at whatever the project folder has checked out, which can be
an unpushed `main` or another feature branch, and git does not record which.

**Record it.** After making a `wks/…` branch, the hub writes its starting commit
to the repository's config:

```sh
git config branch.wks/<name>.workspacerBase <commit>
```

Git moves this entry when the branch is renamed and removes it when the branch
is deleted, so there is nothing to clean up. A failed write is logged and does
not fail the launch. Pull request review worktrees (`create_review`) record
nothing: they start at the author's last commit, so the view would be empty.

**Then pick the closest.** The first rule that applies wins:

1. The base you picked for this branch (remembered on this device).
2. The target of the branch's open pull request. Native already has it from
   `pr.forBranch`, and it makes the view match what a reviewer sees.
3. The candidate with the fewest commits in `<candidate>..HEAD`, out of: each
   remote's default branch, the local default branch, and the recorded start.
   On a tie, prefer the remote branch, then the local one, then the start.

The checked-out branch itself is never a candidate. On `main`, the view
therefore shows what is not on `origin/main` yet. A pushed copy of a feature
branch is not one either, because only default branches are.

Tested with git 2.43 in scratch repositories. The branch starts from a local
`main` that is one commit ahead of `origin/main`:

| Situation | Commits since start / `origin/main` / `main` | Picked | Result |
|---|---|---|---|
| Agent commits once | 1 / 2 / 1 | `main` | Only the agent's work. `origin/main` would add your unpushed commit |
| Rebased onto a newer `origin/main` | 3 / 2 / 3 | `origin/main` | Only the agent's work. The recorded start would add upstream's commit |
| `origin/main` merged in instead | 3 / 3 / 3 | `origin/main` | Also shows your unpushed commit (see below) |
| Branch merged into local `main` | 3 / 3 / 0 | `main` | Empty: "Everything on this branch is in main" |

In the third case no single commit isolates the agent's work: the start would
show upstream's changes instead. The view shows what a pull request would, and
the base menu is there for the rest.

Two alternatives were rejected:

- **The branch's reflog** ("Created from …"). For a branch checked out from a
  remote it names that same remote branch, so the view would be empty.
- **Asking the provider for the default branch**, as `pr.draft` can. That is a
  network call on every read. `<remote>/HEAD`, then `main` or `master`, is
  enough. If neither exists, the page asks for a base.

### Bus methods

Both are reads, open to the same callers as `git.diff`.

**`git.branchChanges { cwd, base? }`**: `base` is a branch name (looked for on
every remote, then locally), a full `refs/heads/…` or `refs/remotes/…`, or a full
commit hash, which is how the recorded start is asked for.

```jsonc
{
  "root": "/home/me/worktrees/api/fix-login",
  "branch": "wks/fix-login",          // null when HEAD is detached
  "head": "9c1f…",
  "base": {
    "name": "main",                   // name and ref are null for the
    "ref": "refs/heads/main",         // recorded start
    "source": "closest",              // chosen | closest | start
    "commit": "5dfb…",                // the merge base, full hash
    "ahead": 3                        // commits in base..HEAD
  },
  "bases": [{                         // what the menu offers
    "name": "origin/main", "ref": "refs/remotes/origin/main",
    "commit": "1ee2…",                // where it is now, not the merge base
    "ahead": 4
  }],
  "files": [{
    "path": "src/new.rs", "oldPath": "src/old.rs",
    "status": "R",                    // M A D R T, U conflicted, ? untracked
    "added": 12, "deleted": 3,        // null for binary and untracked files
    "uncommitted": true, "untracked": false
  }],
  "truncated": false,                 // more than 5,000 files
  "problem": null                     // why there is no base; files is then empty
}
```

**`git.branchDiff { cwd, commit, path, oldPath?, untracked? }`** returns
`{ "diff": "…" }` for one file, in the shape `git.diff` uses.

- `commit` is the merge base from the first call, as a full hex hash. The client
  passes it back so that a branch moving between the calls cannot mix two bases.
- A rename needs **both** paths. With only the new one, git reports the whole
  file as added.
- A file deleted in a commit and then re-created untracked appears in both
  commands' output, as deleted and as untracked. It becomes one row, shown as
  modified, and its diff compares the merge base's content with the file on disk
  (`git diff <commit>:<path> <path>`).

Both go through the existing `run`, so review worktrees keep their guard against
hooks, filters and text conversion. Paths must be plain and relative, and reach
git as literal pathspecs; an untracked file, which git reads by name, also goes
through `operand`. `base` goes through `check_name` so it cannot be read as an
option. The recorded start comes from the repository's config, so it is used
only when it is a full hex hash that names a commit.

`problem` covers: no commits yet, no base found, a chosen base that no longer
exists, and no common history with the base.

### In the app

```
┌ Changes ─ fix-login ────────────────────────────────────────────────┐
│ R  auth.rs  src/       +12 −3     Open in editor │ Branch Changed   │
│──────────────────────────────────────────────────│ Files  Commits   │
│  40  40   fn read(id: Id) -> Result<Token> {     │                  │
│  41      −    store.get(id)?.checked()           │ vs main ▾  3 ↑   │
│● 　  41  +    store.get(id)                      │ R auth.rs  +12−3 │
│  42  42   }                                      │ M api.rs   +4 −1 │
│                                                  │ ? notes.md     • │
│                                                  │                  │
│                                                  │ 1 comment        │
│                                                  │ [Add to message] │
└─────────────────────────────────────────────────────────────────────┘
```

- **Branch** is a new first segment beside Changed, Files and Commits.
- `vs main ▾` names the base and opens a menu of `bases`, plus a field for
  another branch. A recorded start reads "since the agent started". The menu's
  first row, **Automatic**, goes back to the open pull request's target or the
  hub's choice.
- A dot marks files with uncommitted changes. Staging, discarding and committing
  stay in Changed.
- The page opens on Branch when the branch has commits its base lacks, otherwise
  on Changed. The view and the base you pick for a folder win while the app runs.
- The page re-reads after a turn ends and after a git action, as Changed does.
- Opening the page and Refresh fetch the branch and the default branch, no more
  often than every two minutes and every five seconds. "3 behind main" counts
  against the default branch, with **Ask the agent to update from main**.
- Files in conflict have a group of their own in Changed. Stage all leaves out the
  unresolved ones, Commit says why it is off, and **Ask the agent to resolve**
  sends the list. Markers that were staged can still be committed on purpose with
  **Commit anyway**, since a file may contain such lines rightfully.

A refresh of the diff you are reading keeps it on screen and keeps your place.
Before this, every refresh scrolled to the top, so an agent finishing a turn threw
you out of the place you were reading.

## Part 2: line comments

### Writing one

- Hovering a line shows **+** in the gutter. Click it for one line, or drag
  (or Shift+click) for a range on one side of the diff. Lines you picked by
  clicking them offer **Comment** beside **Quote in message**.
- A small editor opens next to the line. Ctrl/Cmd+Enter saves, Esc cancels, and
  closing with text in it asks first.
- A commented line gets a gutter mark. Clicking the mark opens the comment to
  edit or delete.
- Comments work in Branch, Changed and Commits. The panel lists them all by
  file; clicking one goes to its line.

Comments do **not** sit between the diff lines. The diff is a GPUI
`uniform_list`: every row has the same height, which is what keeps 20,000 lines
fast and lets long lines scroll sideways. Inline cards need a variable-height
list, and that would mean giving up sideways scrolling or rebuilding it. The
gutter mark, popover and list avoid that. Inline cards can come later without
changing the data.

### What a comment holds

```rust
struct LineComment {
    id: String,
    path: String,
    side: Side,               // Old (removed lines) or New
    lines: (u32, u32),        // inclusive
    code: Vec<String>,        // the commented lines, as shown
    view: View,               // Branch { head, base, commit } | Changed { staged } | Commit { hash }
    body: String,
    sent_at: Option<i64>,
    outdated: bool,           // its lines were not found again
    repeated: bool,           // the same text was there more than once
}
```

At most 200 lines (16 KB) of code are kept with a comment. The old side is one
run of removed lines: an unchanged line is on the new side.

They belong to the session you were reviewing (or to the folder, when it is
reviewed without one) and are saved on this device, per
hub, in a `native-review-comments/` folder named and stored like
`native-drafts/`: readable by you alone. Two open windows add up, comment by
comment, on the same session too: a delete stays a delete, and sent stays sent.
Words written in one win over a delete in the other. They survive a restart. They are not on the hub: they are
unsent drafts, and no other client can show them yet.

Limits: 50 unsent comments per session, 4,000 characters each, and the last 200
sent ones. The message
quotes at most 10 code lines per comment, with `…` for the rest.

### Sending

**Add to message** attaches the comments to the session's composer as one
removable card, "3 review comments", and opens the chat. You can add your own
words and send as usual, so Send, Queue and Send now all behave as they do for
any message.

This follows chat quotes (`conversation/quotes.rs`): structured text at the head
of the message, attached per session, put back if the send is refused, and
recognised again in the transcript to draw a card. "Send to agent" for pull
request threads pastes raw text into the composer instead. That is hard to edit
once there are several comments.

What the agent reads:

```text
Review comments (2), comparing wks/fix-login with main at 5dfbc77:

- src/auth.rs:41
  > store.get(id)

  This drops the expiry check. Keep `checked()`.

- src/auth.rs:88 (removed line)
  > assert!(ttl > 0);

  Why did this go?

Line numbers are from when these comments were written. If the code has moved, find it by the quoted lines.
```

- Every line inside a comment is indented by two spaces, so nothing you write or
  quote can look like the next entry or the end of the block. The last line is
  fixed text, which is how the transcript finds the end.
- Comments from Changed read "in uncommitted changes" or "in staged changes",
  and a commit's "in commit 5dfbc77". When they are from more than one of these,
  each entry says its own instead of the first line.
- Order in a message: comments, then chat quotes, then your own words.
- It does not say "please fix these". A comment may be a question, and in a pull
  request review session the agent must not change the author's code.
- The message may not pass 64 KiB, the queue's limit for one entry. Over that,
  the card says so and asks you to send fewer. The card opens to take single
  comments off the message.

When no session is selected, or it has ended and cannot resume, the button reads
**Copy**.

### After sending

A message that comes back unread (the agent could not be started again), or that
you take out of the queue, gives its comments back: they wait again. Continuing
with another provider takes the comments along.

Sent comments stay in the list, dimmed, until you choose **Clear sent**. When
the diff reloads, each comment looks for its lines again:

1. The same text on the same line: unchanged.
2. The same text in exactly one other place on that side: moves there. Not when
   that text was there more than once when the comment was written or last found
   (a second `return None;`): the one left may be the other.
3. Anything else: **Outdated**, listed with its original code but not marked in
   the gutter.

"Outdated" means the line changed, not that the comment was handled. The page
does not claim more than that. An editor you have open keeps the code it was
opened on, even if the diff reloads behind it.

## Safety

- Both methods only read. The one write is the config entry, made while creating
  a branch the hub owns.
- Quoted code can be someone else's, for example in a pull request. It is always
  quoted and indented, beside words that are yours.
- Nothing is sent without your pressing Send. Agents cannot create comments.

## Work plan

Each step is one pull request and is useful by itself.

1. **Hub (done).** The start is recorded in `worktrees.rs`; `git.branchChanges`
   and `git.branchDiff` are in `git/branch_review.rs`. It does not share
   `create::default_branch`: that one asks a single remote and then the provider,
   while this one weighs every remote's default branch.
2. **Native: Branch view (done).** `ui/workspace/review/branch.rs`: the segment,
   the base menu and the scroll fix, with fixture data for captures.
3. **Native: comments (done).** The model, the message and the storage are in
   `workspace/line_comments/`, without UI. Under `ui/workspace/review/`, the
   gutter (`gutter.rs`), the editor (`comment_form.rs`) and the list
   (`comment_list.rs`) know nothing of sessions, so a pull request can use them;
   `comments.rs` owns the comments and sends them; the cards in the composer and
   the transcript are in `comment_cards.rs`.
4. **Native: finding lines again (done)** after a reload, sent and outdated
   states: `line_comments/find.rs`.

A new bus method must also be added to `hub-vocabulary.json`,
`brain-capabilities.json`, `contracts/backend-capabilities.json`,
`authorization-compositions.json`, the kernel constants, the parameter policy in
`tools/capability-source-check`, the list in `provider_relay/methods.rs` (which a
test compares with `brain-capabilities.json`), and the read-only list in
`quiescence.rs`. Missing the last one makes a read count as activity, which could
keep a server-mode host awake.

### Tests

- **Base choice:** every row of the table above, plus a stacked branch, a fork
  with two remotes, `main` itself, detached HEAD, no commits, unrelated history,
  a review worktree, and a recorded start that is missing or not a hash.
- **Files:** rename with edits, delete then re-create, partly committed, staged
  only, binary, names with spaces and non-ASCII letters.
- **Refusals:** a `base` starting with `-`, a path outside the repository, a
  short or non-hex `commit`.
- **Message format:** round trip with a body that contains `- file:1`, `>`, blank
  lines or the closing sentence.
- **UI:** a refresh keeps the scroll position; a refused send keeps the comments;
  switching session switches comments; the range stays on one side.

## Later

- **Post to the pull request.** GitHub's line comments take a path, side, line
  and commit, which a comment already has. Only valid when the local branch is
  exactly the pull request's latest commit.
- **"Since my comments."** Show only what changed after you sent them, using the
  turn checkpoints that already exist.
- **Phone.** `/m-next` can show Branch with the same two methods.
- **Send to another session**, such as a fresh agent to do the fixes.
- **Comments on "Changes in this turn"** in the chat, which draws the same rows.

## Decisions

These are the defaults the work goes ahead with.

| Question | Chosen | Alternative |
|---|---|---|
| Which view opens first? | Branch, when it has commits | Always Changed, as today |
| Where are unsent comments kept? | On this device | On the hub, so the phone could see them. Needs new methods and sync |
| How is the start recorded? | In the repository's git config | In hub data. Leaves git config alone, but needs its own rename and delete handling |
| Comments between the lines? | No: popover and list | Yes, after replacing the diff list. Larger, and riskier for big diffs |
