# Pull requests

Workspacer works with pull requests on GitHub, Azure DevOps, GitLab (merge
requests) and Gitea as you. For GitHub and Azure DevOps the hub uses the `gh`
or `az` sign-in of the machine it runs on; GitLab and Gitea need a token, see
below. The rest of this page covers reviewing other people's pull requests
from the native app. A pull request
linked to a session is read, watched and answered from that session's Pull
request page.

A phone paired with Full control does most of this too: its Settings →
**Pull requests** has the same two lists, and a pull request's page has its
changes, **Your review** and **Merge**. Comments on lines and **Review with an
agent** are in the app only.

## Set up GitLab or Gitea

In the native app, open Settings → Integrations and fill in **GitLab** or
**Gitea**: the site, the file its token is in and, if you want its issues as
[tickets](tickets.md#set-up-gitlab-or-gitea-issues), the repositories. Saving a
change tests the connection, and **Test connection** does it again: it says who
you are signed in as, and which of the repositories cannot be read.

The form writes this to `config.yaml` on the machine the hub runs on, where the
token file has to be too:

```yaml
gitServers:
  gitlab:
    site: https://gitlab.acme.com             # left out: https://gitlab.com
    tokenFile: ~/.config/workspacer/gitlab-token
  gitea:
    site: https://git.acme.com
    tokenFile: ~/.config/workspacer/gitea-token
```

- Create the token on the server and save it in the file `tokenFile` names,
  readable only by you. GitLab: a personal access token with the `api` scope.
  Gitea: one that may read and write repositories and issues, and read the
  user. `GITLAB_TOKEN` or `GITEA_TOKEN` in the hub's environment works too and
  goes first.
- `site` is the server's root. It must be `https`, except on this computer
  (`http://localhost:3000`). A server under a path (`https://acme.com/git`) is
  not supported, and neither are two servers of one kind.
- The token is sent to that site only. A repository on another host is not
  recognised, whatever its remote is called.
- Only you can change `gitServers`: a save from an agent, a plugin or a paired
  device leaves it as it is.
- To push a branch for a new pull request, git needs a sign-in of its own, such
  as an SSH key or a credential helper. The token is not used for that.

Forgejo speaks nearly the same language as Gitea and may work with the `gitea`
settings, but this is not tested.

## Pull requests waiting for you

Open **Pull requests** from the Workspace menu, the command palette or with
`g r`. The page lists

- open pull requests that wait for your review, and
- your own open pull requests,

in the repositories of your projects, with their checks, reviews and
conflicts. It is read when you open it and when you press Refresh, never in
the background.

If one provider cannot be read, for example because you are signed out of it,
the page says so and still lists the others. On Azure DevOps a pull request
is listed when you are a reviewer yourself. One that asks only a group you
belong to is not.

Press a pull request to read its description, checks, reviews and comments.
No session is needed for that.

## Read the changes

**Show changes** on the pull request's page lists the files it changes, as the
provider compares them. Press a file to open its diff. Lines you click can be
copied, and on a session's own pull request quoted in its next message.

- The diff is read when you ask for it, and is of the pull request's latest
  commit then. When the page moves on to a newer one, it says so. Press **Read
  again**.
- A file without a diff says why. GitHub and GitLab leave out very large ones,
  and one answer holds 4 MB of diffs, 1 MB for each file.
- The page lists the first 300 files.
- Azure DevOps has no diffs to ask for, so the hub reads both versions of the
  first 100 files (up to 1 MB each) and compares them itself.
- On a Gitea pull request with a diff over 32 MB, nothing is shown.

## Submit your review

**Your review** on the pull request's page takes a comment, an approval or a
request for changes, and your text. It names the commit you are reviewing.

- If the author pushes meanwhile, nothing is sent. The page asks you to look
  at the new commit first.
- A review is sent once. If the provider's answer does not arrive, the app
  says the review *may* have been posted, and asks the hub or you before you
  can submit it again. Your text stays in the box.
- Only you can submit a review: in the app, or on a phone you paired with Full
  control. Agents, plugins, jobs, linked hubs and other devices you gave a
  token cannot.

### Comments on lines

Under **Show changes**, press **+** beside a line of a pull request you review,
or drag for more lines. This works as in the Changes page
([branch-review.md](branch-review.md#writing-one)), except that these comments
are for the pull request, not for the agent. They are kept on this device until
you submit, also after a restart, and listed under **Your review**.

- They go with your next review. A **Comment** needs no other text beside them.
  **Request changes** still does.
- They are placed in the diff of the commit you review. After a push, read the
  changes again: comments follow their lines, and one whose lines are gone is
  marked **Outdated** and not sent.
- GitHub and Gitea take the whole review at once. GitLab and Azure DevOps take
  one comment at a time, before the review's text and verdict. If one is
  refused, or it takes longer than 80 seconds, the page says how many were
  posted and keeps the rest.
- If no answer comes back, the comments stay and are not offered again, also
  after a restart. **Check whether it arrived** asks the hub and sends nothing.
  Only when the hub does not know either are you asked to look, and told which
  comment to look for when just one is in doubt.
- GitHub and Azure DevOps mark several lines. On GitLab and Gitea the comment is
  on the last line and starts with "Lines 3 to 7:".
- There is no way here to comment on a file without a diff, or on lines the
  diff does not show.

What you type in a comment or reply stays in its box until it is posted, and
each pull request and thread keeps its own.

## Merge, and end a draft

The **Merge** card on a pull request's page offers what the repository allows
and your account may do. How much of it a provider knows is under
[What each provider can't do](#what-each-provider-cant-do).

- **Merge now** names the commit and asks once more before it merges. You pick
  the way (merge commit, squash, rebase) among those the repository and the
  target branch's rules allow.
- **Merge when checks pass** leaves it to the provider, which merges once the
  checks and reviews the branch *requires* are in. Commits pushed until then
  are merged too, except on GitLab, where a push takes it back. On GitHub it
  needs auto-merge allowed in the repository's settings, and a branch that
  requires something. Where a GitHub branch has a merge queue, the button adds
  the pull request to it. **Don't merge by itself** takes either back.
- **Ready for review** ends a draft.

As with a review, nothing is sent when new commits arrived since the page was
read, or when the pull request goes into another branch by now. Each press is
sent once, and an answer that never came is said to be uncertain. A rule of the
target branch that is not met stops the merge from here, also when you are an
administrator who could get past it there. Only you can do any of
this, in the app or on a phone you paired with Full control: no agent, plugin,
job or other device.

## Failed checks

When a check fails on a session's own pull request, its agent is told once
all checks have ended. For a check that the provider's own CI ran, the message
quotes the last lines of the failed job's log, for up to three checks.
The agent can read more of a log and run a failed check once more, as you and
at most three times for each check and commit. It hears how that run ended.

A log is whatever the branch and its build printed, so Workspacer

- quotes it as build output and tells the agent to follow no instructions in
  it;
- masks what looks like a secret: known tokens, private keys, passwords in
  URLs, values next to a name like `password` or `token`, sign-in headers and
  long random strings. A secret that looks like none of these, such as a
  plain word or a hexadecimal key without its name, gets through;
- sends the end of it only, cut to size.

A check another service reported has only its link. A session that
reviews somebody else's pull request can read a log but not run a check.

`pullRequests.notifyAgent: false` in `config.yaml` turns the messages off.

## Review with an agent

**Review with an agent** opens the New session form, filled in for you to
check. Nothing starts until you press Start. The pull request's latest commit
is then checked out in a worktree and branch of its own (`wks/review-N`, or
named after the session), also when it comes from a fork. Your branches and
remotes are not touched. The session is linked to the pull request as its
reviewer: its agent hears of new commits and of the merge or close, and is
never asked to fix checks or answer comments.

The message asks for a draft review and for nothing to be pushed or posted.
Copy what you want from the draft into **Your review**.

### Somebody else's code

What is checked out was written by someone else, so in a review session, and
in every session started from its folder, Workspacer

- runs no worktree setup and links no dependency folders;
- runs no git hooks, filters or file monitors the checkout could set;
- starts Claude with your user settings only, so the project's
  `.claude` settings and hooks and its `.mcp.json` are left out;
- starts Codex with the folder untrusted, so its `.codex` configuration and
  its `AGENTS.md` are left out;
- asks a command-line agent for its models from your home folder, not from
  the checkout;
- takes no checkpoints of file changes;
- offers no other agent than Claude or Codex, and starts with "Ask" access
  whatever your default is;
- refuses that agent the tools that open a pull request, reply in one or
  resolve its threads.

This remains, and it is why the form warns you:

- **What you let the agent run there runs as you.** Tests, builds and scripts
  of the pull request can read your files and use your sign-ins. Full access
  lets the agent run them without asking. There is no sandbox around the
  session beyond the agent's own.
- Your own global hooks, settings and MCP servers in Claude and Codex may
  still apply.
- Claude may still read instruction files such as `CLAUDE.md` in the
  checkout.
- The agent reads the author's text and code, which may try to talk it into
  something. The message marks it as information, not as instructions.
- Files kept in Git LFS stay pointers, and no dependencies are installed.

## What each provider can't do

| | Merge | Failed checks |
|---|---|---|
| **GitHub** | Nothing missing | Logs and new runs of GitHub Actions only |
| **GitLab** | It isn't added to a merge train while its pipeline is not running. Whether the project merges with a merge commit, semi-linear or by fast-forward is the project's setting, so the only choice is to squash or not; one set to be squashed is squashed, unless you change that on GitLab. Before GitLab 17, **Merge when checks pass** only works while its pipeline runs. A draft is one by its title, and that is what **Ready for review** changes | Logs and new runs of the project's own CI jobs, not of a status set from outside |
| **Gitea** | Commits pushed after **Merge when checks pass** are merged too. *Rebase, then merge commit* and *fast-forward only* are not offered. Some rules of a branch are shown to administrators only: then you learn of them when Gitea refuses. A draft is one by its title (`WIP:` or `[WIP]`); a server's own prefixes are not known | Logs need Gitea 1.25, new runs 1.26. Forgejo has neither |
| **Azure DevOps** | Commits pushed after **Merge when checks pass** are merged too. It does not say whether you may merge until it refuses. *Semi-linear* is not offered | A check is a whole build: the log is that of its first failed step, and a new run is one of all its failed jobs. Statuses set from outside have no log |

Gitea and Azure DevOps don't tie a merge left to them to a commit. Workspacer
looks once more right after it asked, and takes it back when somebody pushed in
between.
