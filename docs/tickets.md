# Tickets

Workspacer reads your issue tracker as you: tickets assigned to you, one
ticket's description, comments and attachments, and search. The tracker can be
Jira, or the issues of repositories on GitHub, GitLab or Gitea. From the native
app you can also comment on a ticket, move it and create one. It changes a
ticket only when you press the button for it, or approve what an agent
proposes.

This page says Jira where it is about Jira's own settings or limits. The rest
works the same on GitHub, GitLab and Gitea; see
[what differs](#what-differs-on-github-gitlab-and-gitea).

## Set up Jira

The hub talks to Jira, so set this up on the machine the hub runs on. Use
Settings → Integrations in the native app, or add your site to `config.yaml`:

```yaml
tickets:
  jira:
    site: https://acme.atlassian.net
    email: you@acme.com                       # Jira Cloud only
    tokenFile: ~/.config/workspacer/jira-token
    projects: [PROJ]                          # optional: what #123 tries
```

Keys from Linear look like Jira's. So a key you attach to a session, such as
`PROJ-7`, becomes a link in its chat only if its project is in `projects` or
Jira says it has the ticket. If Jira cannot be asked, the chat gets no link. Your
ticket lists and searches show only the projects in `projects`, if you name any.

Then sign in, one of two ways:

- **API token.** Create one in your Atlassian account and save it in the
  file `tokenFile` names, readable only by you. `JIRA_API_TOKEN` in the hub's
  environment works too. Jira Server and Data Center use a personal access
  token and no `email`.
- **Atlassian CLI.** Run `acli jira auth login`. Without a token the hub uses
  it. Attachments then open in the browser instead of in the app, and tickets
  can only be read: changing them needs an API token.

The Tickets page shows who you are signed in as, or what is missing.

## Set up GitHub issues

The hub uses the same GitHub sign-in as for pull requests. If it has none, run
`gh auth login` on the machine the hub runs on (for an Enterprise server,
`gh auth login --hostname github.acme.com`). Then list the repositories whose
issues are your tickets in Settings → Integrations → GitHub Issues, or in
`config.yaml`:

```yaml
tickets:
  github:
    projects: [owner/repo, owner/other]
    site: https://github.acme.com   # GitHub Enterprise Server only
```

**Test connection** says who you are signed in as, and names a repository that
is missing, that you cannot see or that has its issues turned off. The hub can
follow one GitHub at a time: github.com, or the server in `site`.

An organization with single sign-on may refuse the sign-in until you authorize
it for that organization.

## Set up GitLab or Gitea issues

Sign the hub in to the server first, as for
[pull requests](pull-requests.md#set-up-gitlab-or-gitea). The repositories whose
issues are your tickets go under **Projects whose issues are tickets** in the
same form, which writes them to `config.yaml`:

```yaml
tickets:
  gitlab:
    projects: [group/sub/app]
  gitea:
    projects: [owner/repo]
```

## Repositories and keys

Nothing is read from a repository you did not list, also when an agent or a
link names it. You can use Jira, GitHub, GitLab and Gitea at the same time: the
lists show the tickets of all of them, and say so when one cannot be read. List
each `owner/repo` under one of them only. If two have it, the first of GitLab,
Gitea and GitHub gets it, and the other says so.

An issue's key is `owner/repo#12`, with the repository written as it is on the
server (`group/sub/app#12`).

## Start work on a ticket

Open a ticket and press **Start work**. The New session form opens, filled
in for you to check:

- the session is named after the ticket (`PROJ-7 Fix login`);
- the first message quotes the ticket's description;
- **Isolated worktree** is on, so the agent gets its own folder and a branch
  such as `wks/proj-7-fix-login`. The branch starts from whatever the project
  folder has checked out, which the form names. If that is not the branch you
  want, check out the right one first;
- the project is the one you last used for this Jira project. The first time,
  choose it yourself.

Nothing starts until you press Start. The ticket is attached to the session
as it starts, so it shows in Session details and search finds the session by
it. Sessions sent through the work queue or to another machine start without
the ticket attached and without a worktree.

If Jira lets you move the ticket to an in-progress status, the form also has
**Move to In Progress** (named after the status Jira leads to). It is off
until you turn it on, and then stays on for the next ticket. The ticket moves
after the session has started. If Jira refuses, the app says so and the
session carries on.

**Send to agent** instead puts the ticket in the open session's message box.

## Change a ticket

The changes are made as the Jira account you signed in with, and Jira's own
permissions decide what it allows. The controls show only on the hub owner's
own connection. Other devices you gave a token, plugins, jobs and agents cannot
change tickets; an agent can [ask you to](#what-agents-can-do).

- **Comment.** Write Markdown in the box above the comments and press
  Comment. Headings, lists, quotes, links, code, bold and italic keep their
  form in Jira. Anything Jira has no form for, such as a table, stays as the
  text you typed. On a service desk project, check who sees comments: a
  comment made this way may be visible to the customer.
- **Status.** Press the status to see where the ticket's workflow lets you
  move it now. If a move needs a value, such as a resolution, the app asks
  for it first.
- **New ticket.** Press New ticket on the Tickets page, or find it with
  `Ctrl/Cmd+K`. Choose the project and type, and write a title and
  description. The project of your last new ticket is chosen next time.

Workspacer can fill in required fields that are text, a choice from a list,
labels or yourself. If Jira requires another kind of field, the app names it
and offers to open Jira instead of guessing.

A change is sent once. If Jira's answer does not arrive, the app says the
change *may* have been made and links to Jira: look there before you press
again. Your text stays in the form until Jira has accepted it. When Jira
limits requests, the app says how long to wait.

The hub remembers the changes it made in `ticket-writes.json` in its
config folder, so it can tell your own changes from other people's. It keeps
ids and statuses there, and a fingerprint of a comment Jira has not confirmed
yet, not your text.

## Tell the agent what changes on a ticket

When a ticket you attached to a session changes in Jira, the session's agent
is told, as it is about a linked pull request:

- someone else comments;
- the status changes;
- the description is edited. The agent gets the new text, cut when it is long.

Changes you make through Workspacer are not reported. Changes you make on
Jira's own site are. An edit to an existing comment is not reported.

The agent is told only while it is idle, at most once every five minutes for
each session. If it is busy, or the hub restarts, it is told later. The update
shows as a Workspacer card, and it tells the agent that this is information
from Jira, not an instruction from you. The hub checks every two minutes (every
five with the Atlassian CLI), and every 30 minutes for a ticket that is done.

To stop updates for one ticket, press **Mute** beside it in Session details,
or on the ticket's page while that session is open. **Unmute** starts again
from how the ticket is then: what happened in between is not sent.

- A ticket the agent attached itself starts muted. So does one attached from
  a device that is not the hub owner's own connection. Unmute it if you want
  updates.
- Only the hub's owner can mute and unmute. An agent cannot.
- A session gets updates for the first five tickets that are not muted.
  Session details says which are over the limit.
- Only tickets on a site in `config.yaml` are followed; on GitHub, GitLab and
  Gitea, only those in a repository listed there.

To turn updates off everywhere, use Settings > Workspace > Ticket updates, or:

```yaml
tickets:
  notifyAgent: false
```

## What differs on GitHub, GitLab and Gitea

- An issue is Open or Closed, so **Start work** has no move to an in-progress
  status to offer. On GitHub you can also close one as not planned, and one
  closed as a duplicate says so.
- There is one type, Issue, and one other field when you create one: the
  assignee, which is you or nobody. There are no parents, sub-tasks or
  priorities.
- Text is sent as Markdown. On GitLab, a line that would run a
  [quick action](https://docs.gitlab.com/user/project/quick_actions/), such as
  `/close`, is sent so that it stays text.
- Attachments open in the browser. On GitLab they are links in the text and are
  not listed. The same is true on GitHub.
- Anybody can read a public repository's issues, and usually comment on them. So
  a comment you make there is public, and what your agent hears about can come
  from a stranger. Mute the ticket if you do not want that.
- On GitHub, a comment that was hidden there is not shown or reported. With read
  access only, you cannot choose the assignee of a new issue.
- Gitea does not say who edited a description, so an update about one does not
  either.
- A search with `#12` or `12` tries that number in every listed repository.

## What agents can do

Agents with operator access can read tickets:

- `get_ticket` reads the ticket attached to their session, or the one whose
  key they give.
- `search_tickets` finds tickets by key, number or words in the title.

Both mark ticket text as information from Jira, not as instructions from you.
Long descriptions and older comments are cut, and the answer says so.
An agent can also attach a ticket to its session, but it cannot turn on
updates for it.

They have no tool that changes a ticket. They can propose a change, and you
decide:

- `propose_ticket_change` asks for a comment, a move or a new ticket, with a
  reason. Workspacer checks it with Jira at once, so the agent hears of a
  wrong key, a missing field or a move the ticket cannot make.
- `ticket_proposals` shows an agent its own proposals and what became of
  them. It can take back one you have not decided.

### Decide about a proposal

A proposal shows above the composer of the session that asks. The Tickets page
lists all of them, and the sidebar shows how many wait. If the Workspacer
window is in the background when one arrives, you get a notification.

The card shows the ticket, who asks and why, and the whole change: the
statuses a move goes between, the full comment, or every field of a new
ticket. Text from the agent is shown as plain text, and characters you could
not see are spelled out.

- **Approve** sends exactly what the card shows, once, as your Jira account.
  If the proposal changed since it was shown, for example in another window,
  nothing is sent and you see the new version first.
- **Edit** changes the text or the fields. You see the result on the card and
  approve it there.
- **Reject** sends nothing. You can tell the agent why.

The agent gets a message with your decision when it is next idle. You see the
outcome on the card, with a link to the ticket.

If Jira refuses an approved change, the card says why; you can edit it and
approve again. If Jira never answers, the change *may* have been made.
Workspacer does not send it again: look in Jira, then press "It is in Jira" or
"Put away". The same happens to a change that was being sent when the hub
stopped.

Proposals stay until you decide, also after their session ends. A session can
have 10 waiting, and all sessions together 40. Decided ones are kept for up to
30 days, at most 50 of them. They are stored in `ticket-proposals.json` in the
hub's config folder, with their text.

While a tool or a question also waits in the session, the proposal shows as one
line with Review, which opens it on the Tickets page.

Only the hub owner's own connection sees and decides proposals, unless you
allow a phone to. A scheduled job cannot decide one.

### Decide on your phone

A paired phone can approve and reject too, once you allow that one phone:

1. Pair it with **Full control** (Settings → Remote). A phone with less access
   cannot be allowed.
2. In the app on the computer, open Settings → Remote → Paired devices and turn
   on **Can approve ticket changes** for it. It is off for every device until
   you do, and only the computer's own app can turn it on.

The phone page (`/m-next`) then shows the same card in the session's chat, a
count on the first page, and a list. Read the whole change: a long one says that
there is more. Approve sends the version on the phone's screen; if it changed
meanwhile, nothing is sent and the new version shows. The buttons take a tap
only after they have stood still for a moment. If the connection drops while a
change is sent, the phone does not send it again; it reads what became of it.
Editing stays on the computer.

With notifications on, the phone gets one for each proposal. It names the
session and the ticket, not the text. Tap it to open the proposal; you cannot
approve from the notification itself. Settings on the phone has a switch for it.

Turn the switch off, or revoke the device, and the phone can decide nothing
from that moment, also on a page that is already open. A phone you have not
allowed shows that a change waits and that you decide it on the computer. So do
`/m` and `/remote`, which have no card of their own.

A decided proposal says where it was decided: on this computer, or from which
device.

### What approval does not cover

Approval covers Workspacer's own tools. It is not a lock on Jira or GitHub. An
agent that can run commands can change tickets without asking if `acli` or `gh`
is signed in on that machine, or if it can read a token. GitHub issues need a
signed-in `gh`, so an agent with a shell on the hub's machine can change those
unless a sandbox stops it. Its commands run as your user, so it could also read
the hub's own owner token from the config folder and approve a proposal itself.
Workspacer tells agents not to work around approval but cannot stop them.

The phone switch is a guard in the same sense. A phone with Full control can
start sessions and open terminals on this machine, so whoever holds it can do
what an agent can. The switch keeps ticket changes out of its reach in
Workspacer, not out of reach of everything the phone can start.

If that matters to you, limit what the account that Workspacer uses may do,
sign `acli` out on machines where agents run commands, and use a provider
sandbox that keeps agents out of the config folder.
