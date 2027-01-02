# Workspacer features

What Workspacer does today, and how finished each part is. It covers the desktop
app (`apps/native`), the phone page, the `workspacer` command and the backend they
share. The detail behind the app's screens is in
[`apps/native/README.md`](../apps/native/README.md).

The Electron app has been deleted. Its last release was v0.170.0, and what only it
had is listed under [What is not here](#what-is-not-here).

**How finished**

- **Solid**: complete, wired end to end, covered by tests.
- **Working**: complete and wired, with lighter tests.
- **Partial**: usable, with gaps or not yet tried against the real service. The
  row says which.

## Agents

| Feature | What it does | State |
|---|---|---|
| Starting agents | New session starts Claude Code, Codex, Antigravity and any agent listed under `acp.agents`. Choose the folder, model, thinking level, access and first message. GitHub Copilot, OpenCode and Pi are started by another agent or with `workspacer run --provider <name>` | Working |
| ACP agents | Any agent that speaks the Agent Client Protocol over stdio, added under Settings → Providers. It gets Workspacer's tools only if it accepts HTTP MCP servers. See [acp-agents.md](acp-agents.md) | Partial |
| Access levels | Ask to approve (the default), Accept edits, Auto, Plan mode, Full access. Codex has the first and the last, and two of its own: Read only (asks before it changes a file or goes online) and Own folder only (never asks; changes files in its own folder and the temp folder, and the rest is refused, which the chat says). Copilot never asks for approval. OpenCode and Pi have Ask and Full access; OpenCode follows what your own OpenCode config says about a tool first | Working |
| Agents that start agents | `spawn_agent` starts a child on any provider above, in its own worktree if asked. The child sits under its parent, which is woken when it finishes, is blocked or is stopped | Working |
| Isolated worktrees | A switch in New session, and `--worktree` on the command line. The project's setup commands run in the new worktree; set them in the folder's settings on the Projects page (`projects.<path>.worktreeSetup`). Workspacer never deletes a worktree or a branch | Partial (UI and wire tests only so far) |
| Project commands | Commands you run often, such as a dev server, saved by name in a folder's settings on the Projects page (`scripts.<path>`). Run them there, from Ctrl+K or from the play button beside the chat, where they run in the session's own folder or worktree. Each has a terminal of its own, which keeps running when it is hidden. Never read from the repository, and only the hub's owner can change them | Working |
| Running servers | Which ports the programs of your sessions and terminals listen on, and those of anything else at work in a session's folder: the port, the program, its worktree, and the session or project command it belongs to. A page of its own (`g v`, Ctrl+K) and a port button beside the chat that opens the server in the browser pane. Read on the hub's machine from `/proc` on Linux, `lsof` on macOS and `netstat` on Windows. Not shown for sessions on a linked machine, and there is no stop button | Working |
| Continue with another provider | "Continue with Codex…" and "Continue with Claude…" start the other agent in the same folder from a written summary | Working |
| Pause and resume | A quiet Claude or Codex session pauses after 30 minutes, or what you choose under Settings → Background, and resumes on your next message. Stopped Claude, Codex, Antigravity and ACP sessions can be resumed from History, and Copilot ones on the phone page | Working |
| Agents that outlive the app | Each agent runs under `wks-shim`, so an update or a crash of the app does not stop it. The server download has it too, for a crash of the hub | Working |
| Claude accounts | Two or more launch profiles can be chosen per session. Claude only | Working |

## The chat

| Feature | What it does | State |
|---|---|---|
| Approvals, questions and plans | Cards in the chat they belong to, with the command or diff: Allow once, Deny, Deny with note, and any wider grant the agent offers. A decision is tied to the request you saw | Working |
| Message while it works | A message reaches the agent at its next step. Queue holds it until the turn ends. The queue belongs to the hub, so every device sees the same one | Working |
| Model, thinking and access | Change them in a running session, where the provider allows it | Working |
| Changes per turn | Each turn that changed files in a git repository has a card with its files and diffs. "Restore files to before this turn" puts them back, with a preview and Undo; on Claude, "Rewind files to here" on a message opens it too. When another session worked in the folder, the card says so. Codex also has "Undo from here", which shortens the conversation and restores no files | Solid (not yet tried against every live provider) |
| Background tasks | Claude's background shells and agents, each with a live log and a Stop button. See [background-tasks.md](features/background-tasks.md) | Working |
| Usage | Limits per account in the sidebar, a context meter in the composer, and a note when a cold prompt cache will cost more. Costs are estimates, and newer GPT models show none | Working |
| Name a file | Type `@` in the message box to find a file of the session's folder by name, on a linked machine too. The palette (`Ctrl/Cmd+K`) opens one. Files Git ignores are left out. App only | Working |
| Name another session | `@` in the message box also lists other sessions by title. The agent gets the title, id, folder and machine, and reads the conversation itself with its Workspacer tools. Stopped sessions are listed too when they have a chat. Not for Pi, which has no Workspacer tools. App only | Working (not yet tried against every live provider) |
| Attachments | Images and PDFs in the app, images from the phone | Working |
| Codex Persistent mode | On models that offer it, `/persistent` keeps Codex working toward a goal within the turn | Partial (not yet tried on a live model that has it) |

## The list

| Feature | What it does | State |
|---|---|---|
| One list | The same sections, order, names and status words in the app and on the phone, from one shared crate | Working |
| Pins, Later and Done | One list in the order something last happened, with a mark on each session: waiting on you, failed, finished or working. Click a count to see only those. Pin sessions, set them aside or mark them done, on every device of the hub. See [triage-view-and-lookout.md](triage-view-and-lookout.md) | Working |
| Juno | An assistant that watches the other sessions, at the top of the sidebar. Ask what finished or is stuck, have it start work and hear when that is done, tidy the list or write jobs. It and the agents it starts have full access unless `agents.lookout.fullAccess` is `false` | Working |
| Shared memory | Off by default (Settings → Providers → Shared memory). New Claude and Codex sessions outside a terminal save what they learn where the next one finds it, whichever provider it runs on, instead of in Claude's or Codex's own memory: notes about you, read in every project, and notes about a project. Settings lists the notes and deletes them. A note that looks like it holds a password or key is refused. Not yet run with a real Codex model | Partial |
| Search | `Ctrl/Cmd+K` finds sessions, messages, tickets, pull requests, projects, commands and settings. Messages come from every saved chat, earlier ones and those of linked machines too. Also in Session history on the phone page, in the terminal client, as `workspacer search`, and for agents | Working |
| Chats side by side | In the app, up to three chats in one window. `Ctrl`-click (`⌘`-click on a Mac) or middle-click a session, "Open beside" in its menu, or `Ctrl/Cmd+\`; `Ctrl+Alt+←/→` moves between them, where the desktop does not use those keys itself. Each split is a row in the sidebar and is kept over a restart. Settings → General turns it off | Working |
| Chat in its own window | In the app, "Open in its own window" in a session's menu, or in `Ctrl/Cmd+K`, for another monitor or workspace of the desktop. Going to that session in the main window brings its window forward; the button in its title brings the chat back. Not opened again after a restart | Working |
| Next session waiting | `Ctrl/Cmd+J` opens the next request, failure or unread finish. `y` allows once and `x` denies | Working |
| Projects | A named group of folders, kept by the hub. The phone page and the terminal client still list folders. See [projects.md](features/projects.md) | Working |
| History | Every session of this and the linked machines, grouped by project, with resume | Working |
| How long chats are kept | Chats stay forever, or for a number of days you choose, and can be backed up before they expire. Tool output stays for 90 days unless you choose otherwise. Back up now and Import a backup, in Settings → Background, cover the saved notes and the memory of your assistant too | Working |

## The browser

| Feature | What it does | State |
|---|---|---|
| Agents test in a real browser | Tools to open a page, click, type, take a screenshot and read the console and network. Each session's cookies and storage are its own. Needs Chromium, Chrome, Brave or Edge on the hub's machine. See [browser.md](architecture/browser.md) | Working |
| Watch and join in | `Ctrl/Cmd+Shift+B` shows the agent's page beside the chat, live. Use it with mouse and keyboard, or move it to its own window. App only, not on the phone | Working |
| A card in the chat | Each run has one: a small live picture, the site and the step while the agent works, with Watch, Join in and Allow. Afterwards it plays the recording | Working |
| Asking before a site opens | Pages of the hub's machine open freely. Any other site an agent opens waits for Allow once, Always allow or Don't allow. Settings → Integrations → Sites can allow all of them | Working |
| Your own browser | Open any address in a browser no agent can reach, from the palette | Working |
| Recordings | An agent's run is kept on the hub's machine for 7 days, up to 2 GiB, and plays back with each step marked. It stops while you drive. Delete one or all, or turn it off | Working |

## Boards

| Feature | What it does | State |
|---|---|---|
| Pages agents make for you | Juno, managers and ordinary agents can publish a page: a screenshot gallery, report, comparison, plan, explainer, dashboard, review or prototype. The chat has a card that opens it in the browser pane. See [boards.md](architecture/boards.md) | Working |
| Your design | Pages wear your Workspacer theme. Settings → Integrations → Boards sets font, width and spacing, and opens your own stylesheet and rules for agents | Working |
| All boards | A page listing every one with who made it, to open, rename or keep, and to delete one or several at once. From the palette or Settings | Working |
| Expiry | A board nobody opened or updated for 30 days goes; Settings has 7 days, 90 days and Forever. One you keep never does | Working |
| On the phone and in the terminal client | Opening a board | Not yet |

## Code, pull requests and tickets

| Feature | What it does | State |
|---|---|---|
| Changes | Everything the branch changed against its base, committed or not, plus changed files, all files and commits. Stage by file, by hunk or by line, commit, push, pull. Discard the same way, with Undo. Comment on lines and send the comments to the agent as one message. Pick lines to quote, copy, or open in the editor. See [branch-review.md](branch-review.md) | Working |
| Push | Publishes the checked-out branch under its own name. Never forced | Working |
| Create a pull request | Title and description drafted from the commits, or written by a model. Opens it as you on GitHub, GitHub Enterprise or Azure DevOps, with the `gh` or `az` sign-in, or on GitLab or Gitea with a token. Agents can open one with `create_pull_request` | Partial (tried against real GitLab and Gitea servers, not yet against live GitHub or Azure DevOps) |
| Follow a pull request | A session is linked to its branch's pull request. The agent hears about comments, reviews, failed checks (with the end of their logs), conflicts and the merge while it is idle. It can answer threads, read more of a log and run a failed check again | Working |
| Review pull requests | The ones waiting for your review and your own, with their diffs. Comment on lines or on the whole, approve or request changes. "Review with an agent" checks it out in a worktree without its hooks or project settings, and drafts only. See [pull-requests.md](pull-requests.md) | Partial (tested against stand-ins only) |
| Merge a pull request | Merge now or when the required checks pass, with a method the repository allows, and mark a draft ready. [What each provider can't do](pull-requests.md#what-each-provider-cant-do) | Partial (tried against real GitLab and Gitea servers, but only against stand-ins for GitHub and Azure DevOps) |
| Tickets from Jira, GitHub, GitLab or Gitea | Read, comment, move and create tickets. "Start work" fills in a session from one. A linked session's agent is told what others change. See [tickets.md](tickets.md) | Partial (tested against real GitLab and Gitea servers, but only against stand-ins for Jira and GitHub) |
| Ticket changes from agents | An agent proposes, you approve the exact version shown, in the app or on a phone you allowed to. This covers Workspacer's tools, and not an agent's own shell | Partial (as above) |
| Files and terminal | A file tree with a code editor and Markdown preview, and one shell per session in its folder | Working |

## Jobs

| Feature | What it does | State |
|---|---|---|
| Scheduled and on-demand jobs | Every so many minutes, daily, once or on demand. A job starts an agent, runs a command or calls the hub | Working |
| Approval | Agents write jobs. A new one waits, switched off, until you approve it, and so does a change to one. On-demand jobs written by Juno run without approval | Working |
| Restarts | A job that came due while Workspacer was closed runs once at the next start | Working |
| Work queue | Sends sessions to this or a linked machine when there is room. See [host-work-queue.md](host-work-queue.md) | Working |

## Phone and other devices

| Feature | What it does | State |
|---|---|---|
| Phone page (`/m-next/`) | Served by your own hub. Read, reply, approve and deny. With Full control: answer questions, start Claude or Codex, read diffs, stage, commit, push and pull, and open pull requests, read their checks, changes and comments, reply, review and merge. No terminal, and nothing is discarded or restored from it | Working |
| Several machines on the phone | Pair the phone page with each machine's hub: one list, the machine's name on each session, and one that is off does not stop the others. Notifications, unsent messages and sign-out are per machine too. No link between the hubs is needed. Needs HTTPS. Projects, jobs, tickets, pull requests, history and starting sessions stay with the machine the page comes from | Working (not yet checked on a real phone) |
| Notifications | Web Push with the page closed: needs you, finished, ended, ticket changes. On the new page (`/m-next`), also sound, quiet hours and muting a session, for that phone only. An iPhone needs the page on its Home Screen | Partial (recent fixes not yet checked on a real device) |
| Sharing | Off by default. Settings → Remote shares the hub over Tailscale HTTPS. See [remote-sharing-security.md](remote-sharing-security.md) | Working |
| Pairing | A link or QR code that works once, within ten minutes. Each device is listed and can be revoked | Working |
| Access levels | Read-only, Triage (the default) and Full control, enforced by the hub. A Triage device cannot message an agent that never asks for permission unless you allow it when pairing | Solid |
| Linked machines | Another machine's sessions join your list: read, reply, approve, interrupt, stop. Its changes and files open here read-only, when both sides have Full control (on the phone page `/m-next` they can also be staged and committed), and its terminal runs there. Its agents' browsers can be watched and driven once that machine allows it. One hop only. See [hub-federation.md](hub-federation.md) | Working |
| Continue on another machine | In a session's menu or the palette (`Ctrl/Cmd+K`): go on with its work on a linked machine, or with a linked machine's session here. Commits and uncommitted files go into a new folder and branch there, and a new session starts with notes from the old one, which stays. Says first what stays behind, such as files Git ignores. The project must be on both machines. Desktop app only. See [hub-federation.md](hub-federation.md#continue-a-session-on-another-machine) | Working |
| Nodes | A machine that lends its agents to a central hub. See [node-relay.md](node-relay.md) | Working |

## Without a window

| Feature | What it does | State |
|---|---|---|
| Agent commands | `workspacer run`, `ps`, `logs`, `send`, `wait`, `approve`, `deny`, `answer`, `stop`, with `--json` and fixed exit codes. See [background-agents-cli.md](background-agents-cli.md) | Working |
| Other agents as tools | `workspacer mcp`, an MCP server that `workspacer mcp install` adds to Claude Code and Codex: a Claude Code or Codex that Workspacer did not start can start, message, wait for, list, read and stop agents. See [agents-as-tools.md](agents-as-tools.md) | Working |
| Background hub | `run` starts one when none runs. `serve --detach` and `shutdown` control it, and `link-app` shows its agents in the app | Working |
| The app's hub as a service | `workspacer service install` keeps the app's own hub running with the app closed, from login on. systemd or launchd, not Windows. See [hub-service.md](hub-service.md) | Working |
| Server | `workspacer serve` runs the whole backend in one process. It listens on this machine by default and refuses plain HTTP beyond it and the tailnet, unless `--allow-insecure-remote`. `--tls-cert` and `--tls-key` serve HTTPS | Working |
| Sleep when idle | `--server-mode` goes quiet when nothing runs, so a host such as Railway can sleep. See [the recipe](../deploy/railway/README.md) | Working |
| Terminal client | `wks-tui`: list, chat, approvals, starting agents, live terminals and splits. In every download, with the `workspacer` command. See [its README](../apps/tui/README.md) | Working |

## Extending it

| Feature | What it does | State |
|---|---|---|
| MCP tools | Every agent Workspacer starts gets tools to list, read, message, start and approve sessions, and for files, jobs, tickets and pull requests. An outside client needs a token with a level | Solid |
| Skills | Built-in ones for starting agents, project briefs, jobs and cards, plus your own, given to every session | Working |

## The app itself

| Feature | What it does | State |
|---|---|---|
| Downloads | Windows x64 installer, macOS `.dmg` for Apple Silicon and Intel, Linux archive and AppImage for x64 and arm64. Windows builds are unsigned and macOS builds are signed ad hoc until signing is set up | Working |
| Updates | Install and restart from Settings → About on all three systems. macOS and Linux go back to the old version if the new one does not start | Partial (no rollback on Windows) |
| Themes | Eight built in, plus an editor for your own | Working |
| Keys | Vim-style navigation, on by default | Working |
| Import | A fresh install imports settings, sessions, jobs and library from the Electron app | Working |

## What is not here

- Bitbucket, Azure DevOps Server, and ticket systems other than Jira, GitHub,
  GitLab and Gitea (so not Linear or Azure Boards).
- User accounts, single sign-on or team administration. One hub serves one person.
- A sandbox. Worktrees separate branches.
- Plugins in the app. The hub can load them, but the native app does not support
  them yet. The guides are in [docs/plugins](plugins/README.md).
- From the Electron app: the Fleet Manager and its workflow editor, tiled panes,
  the brief board and the `/app` web client. The
  hub keeps the manager and workflow code, but no client starts it.
