# Changelog

All notable changes to Workspacer are recorded here. Versions are the release
version in the root `VERSION` file; each `vX.Y.Z` tag builds the native app's downloads
for macOS, Windows, and Linux plus a standalone headless-server bundle. The
rolling `nightly` prerelease tracks `main` between tagged releases.

The format loosely follows [Keep a Changelog](https://keepachangelog.com/).

## [0.172.0] - 2026-12-30

### Added
- A built-in browser. Agents get tools to open the pages they build, click, type,
  look at them and read the console and network, each session in a browser of its
  own. The native app shows the same page beside the chat while the agent works
  (`Ctrl/Cmd+Shift+B`); use it too with mouse and keyboard, move it to a window of
  its own, or open any page in your own browser from the palette. Pages of this
  machine open freely; any other site waits for you to allow it, or turn on
  "Allow all sites" in Settings → Integrations → Sites. Agent runs are
  recorded on this machine for 7 days and play back in the pane, with each step
  marked; delete them there, or turn recording off in Settings → Integrations →
  Browser. Needs Chromium, Chrome, Brave or Edge on the machine that runs
  Workspacer. See `docs/architecture/browser.md`.
- Boards. Any agent, Juno and Fleet Managers included, can make you a page:
  screenshots side by side, a report, comparison, plan, explainer, dashboard,
  code review or prototype. A card in the chat opens it in the browser pane. Pages wear your
  theme; Settings → Integrations → Boards sets font, width and spacing and
  opens your own stylesheet and rules. "Boards" in the palette lists them all with a
  small picture of each, to rename, keep or delete. One nobody opened or updated for 30 days expires, unless you keep
  it; Settings changes how long.
  The phone page shows a Board's title and summary, and the terminal client does
  not show Boards yet. See
  `docs/architecture/boards.md`.
- A card in the chat for each time an agent uses the built-in browser. While it
  works: a small live picture, the site and the current step, with Watch, Join
  in, and Allow when it wants to open a new site. Afterwards it plays the
  recording.
- Agents can see the load of every linked host before they start work: the
  `list_hosts` tool gives each one's CPU, memory, disk and pressure, its live
  agents, the project's folder there and the one the hub would pick.
- The Hosts page shows each machine's CPU and memory over the last ten minutes,
  disk, what it runs on and how many agents are live there.
- Claude can suggest your next prompt. After a turn, the empty composer shows it
  as faint text: Tab puts it in the composer, typing dismisses it, and it is
  never sent by itself. Off until you turn on "Suggest the next prompt"
  (Settings, Chat), because each one is a short extra request that counts toward
  your usage. Needs Claude Code 2.1.321 or newer and a session started or
  resumed after you turn it on.
- When several agents of one project wait on the very same command, the
  approval offers Allow for all of them at once.
- The chat shows where each new day starts, and where the messages you have not
  seen start ("3 new"). Opening a chat goes to that line, which stays while you
  read and goes away when you send a message or come back later. The native app
  and the phone page agree on what you have seen. Jobs history and shared
  memory now also name the last week's days ("Monday").
- After a usage limit, "Continue at the reset" sends the queued messages, or
  "continue", as soon as the limit resets, for Claude and Codex, and tells you
  once. It also works while no window is open, as long as the hub is running.
- **Pull requests on GitLab and Gitea.** Add your server and a token under
  Settings → Integrations, where a button tests the connection, and merge requests there are linked, watched, opened, answered
  and reviewed like pull requests on GitHub and Azure DevOps. See
  [pull requests](docs/pull-requests.md).
- **GitLab and Gitea issues as tickets.** List your repositories under Settings →
  Integrations and their issues show beside your Jira tickets, or instead of them: start work, comment,
  close, create, and decide what agents propose. See
  [tickets](docs/tickets.md).
- On wide windows the native app's floating tool rail also shows what is going
  on in the session: a ring for the task list, lines changed, the pull request
  and background tasks. The task list opens beside the rail, by itself where
  there is room, instead of covering the top of the conversation, and the title
  bar no longer repeats the pull request and background tasks.
- A merged pull request offers what is left to do: move its ticket to Done, archive the session, and update the local main. They show on the pull request page and on the message that told the agent.
- A message Juno sends another agent says it is from Juno, by the name you gave
  it, in the native app, on the phone and in the terminal client. The app and
  the phone show Juno's new icon beside it. So does a message that picks a
  stopped session back up or goes to a linked machine. Messages between other
  agents on this machine name their sender the same way.
- Ctrl+K has "Open Juno", in every view.
- **Allow a site from your phone.** When an agent's browser asks to open a new
  site, the chat on your phone shows which one, and whether you can answer
  there. It is off for every phone until you turn on **Can allow sites for
  agents** for it in Settings → Remote → Paired devices. The phone needs Full
  control, and it can allow a site once, not for good.
- **Pictures, files and Boards on your phone.** With Full control, pictures an
  agent shows you are drawn in the chat, and the files it links to open
  read-only. A Board shows its title and summary on every phone; you open it on
  your computer.
- **Your phone shows a session's pull request.** The session menu says its
  number, whether it is open, and how its checks are doing.
- **See and manage queued messages on your phone.** What waits for an agent's
  turn to end is listed above the message box, where you can remove it, send it
  now or clear it. **Queue** next to Send leaves a new message for later, and
  held messages say so.
- **Start an agent in a worktree from the phone.** New agent has a Worktree
  switch, suggested when another agent already works in that folder. The phone
  shows the worktree's setup, and waits for setup that takes longer than a minute.
- Projects lists each folder's worktrees with their branch, session, uncommitted files (new ones too), unpushed commits and whether they are merged. Open a session or start a new one there. Deleting a session for good names the work its worktree still holds.
- Provider setup shows each missing CLI's official install command, with Copy, a link and Run in terminal, and offers Sign in when a CLI is signed out, for Codex too. A start that fails because the CLI is missing has a Provider setup button.
- Queued work and work sent to a linked machine can have its own worktree. An older Workspacer on the other machine refuses such work instead of running it in the project folder.
- Closing Workspacer while agents are working or waiting for you now names
  them and offers Stop them, Keep them running or Cancel. An agent that was
  cut off reads Interrupted afterwards, with a Continue button on its row.
- An agent that shows no sign of life for five minutes, with no command
  running, reads "No activity for 5 min". If it leaves an interrupt
  unanswered, the chat offers End and resume.
- Agents from the command line, with no window open. `workspacer run "…"` starts
  one and returns its id; `ps`, `logs`, `send`, `wait`, `approve`, `deny`,
  `answer`, `stop` and `resume` do the rest. `run` starts a hub in the background when none
  is running, or do it yourself with `workspacer serve --detach`; `workspacer
  shutdown` stops it. `workspacer link-app` shows those agents in the desktop
  app. See `docs/background-agents-cli.md`.
- `workspacer --version`, and the release each linked machine runs beside it in
  Settings, Remote.
- A [guide to running a Node](docs/node-relay.md).
- Juno can tell you when a session is done: `notify_when` takes
  `on: ["finished", "blocked", "ended"]`, and wakes the agent that asked.
- The `get_conversation` tool takes a `limit`.
- Ctrl/Cmd+J (or `g n`) opens the next session waiting on you, from anywhere in
  the desktop app; Ctrl+K lists it too. With a permission request or a plan on
  screen and nothing being typed, `y` allows it once and `x` denies it (on a
  plan, `x` asks what to change). A card that only just appeared ignores both.
- Ctrl+K finds settings by name, and more commands: open the editor, write a
  message, interface size, Vim navigation, Usage, Refresh and Quit.
- Closing the desktop app while a terminal is still running a command asks
  first, and names the command (Linux and macOS).
- "Write with AI" in the Create pull request form has the model behind
  automatic titles write the title and description from the branch's changes.
  Undo brings back what was there.
- An agent hears when the pull request linked to its session starts to conflict
  with its target branch, as it already does of comments and failing checks.
- New session in the native app has an account choice when there are two or more
  Claude accounts, for that session only.
- While a new worktree's setup commands run, the session says which one, and the
  window is free: open anything, or start another session.
- Reactions in Juno's chat, in the native app and on the new phone page. Juno
  can answer a thanks, an FYI or a nudge with a thumbs up on your message; when
  that says it all there is no reply and no "Worked for" line. You can react to
  what Juno says with 👍 ❤️ 😄 🎉 🤔 or 👎, change it, or take it back. Your
  reaction does not start Juno working: Juno hears of it with your next message.
  Reactions are kept with the conversation, on every device. They never answer
  a question, a plan or a permission request.
- Juno can ask a busy Claude session a question without interrupting it. It asks
  a read-only copy of the session, which knows what the session knew at that
  moment and why, and is then thrown away.
- Native app: a rail at the left edge of a chat has a mark for every message you
  sent, with the ones in view brighter. Point at a mark to see what you asked
  and how it was answered, click to go there, or drag along the rail to scrub
  through the conversation.
- Phone page (`/m-next/`): a pill above the composer steps to the message you
  sent before or after the one you are reading, and tapping its middle lists all
  your messages with how each was answered. It reads earlier pages as needed.
- Native app: Changes has a Branch view with everything the branch changes
  compared with its base, committed or not, so an agent that commits as it goes
  can still be reviewed as a whole. The base is the open pull request's target,
  the default branch, or the commit the agent's worktree started from, whichever
  fits; pick another from the menu. Changes opens on it when the branch has
  commits of its own.
- Simplified chat, in the native app (Settings, Chat) and on the new phone page
  (Settings, Appearance): one line, "Worked for 4 min", stands for a turn's tool
  calls, thinking and progress notes, and counts up while the agent works. Click
  it to see them as they look without it. Replies, questions, what waits on you
  and denials with their notes stay in view. A plain reply says how long it took
  too, with nothing to open. It is on by default; switch it off to see every
  step. It replaces the native app's "One card per turn".
- Simplified chat follows you: switch it in the native app or on a phone and every
  device on that hub changes (`ui.simpleChat`). A device whose token may not
  save the hub's settings keeps its own. The hub publishes `config.changed`
  when its shared settings change.
- An agent is told what other people change on the Jira tickets you attach to
  its session: comments, status changes and description edits, as a Workspacer
  card. Mute a ticket in Session details or on its page; one the agent attached
  itself starts muted, and only the hub's owner can unmute it. A session gets
  updates for up to five tickets. Settings, Integrations, Ticket updates turns
  them off everywhere (`tickets.notifyAgent`).
- Approve or reject a proposed Jira change on your phone (`/m-next`). Off until
  you turn on "Can approve ticket changes" for that phone in Settings, Remote,
  Paired devices; it needs a phone paired with Full control. The phone shows the
  whole change and gets a notification that names the session and the ticket.
  A decided proposal says which device decided it. While a tool waits for
  approval in the same session, the proposal is one line with Review.
- Agents can propose Jira changes (a comment, a move, a new ticket) with
  `propose_ticket_change`. Nothing reaches Jira until you approve it: the
  session's chat and the Tickets page show the whole change with Approve,
  Edit and Reject, and the sidebar counts what waits. The agent is told your
  decision. This covers Workspacer's own tools; an agent with a shell and a
  signed-in `acli` can still change tickets by itself. See
  `docs/tickets.md`.
- Native Pull requests page (`g r`): pull requests waiting for your review and
  your own open ones, across your projects' repositories. Open one without a
  session, and submit your review (comment, approve or request changes) for the
  commit you looked at. Only you can submit one, here or from a phone with Full
  control, and it is sent once.
- "Review with an agent" on a pull request opens the New session form for a
  review in a worktree at the pull request's latest commit, forks included.
  Project setup, git hooks, and the agent settings, hooks and MCP servers in
  the pull request are not run or loaded. See `docs/pull-requests.md`.
- Change Jira tickets from the native app: a Markdown comment box, a status
  menu with the moves the ticket's workflow offers, and New ticket (also in
  the command palette). Start work can move the ticket to its in-progress
  status once the session has started. Only the hub's owner can do this, not
  agents, plugins or shared devices. A change is sent once, and an answer
  that gets lost is reported as unknown. Needs a Jira API token.
- Native Tickets page: "Start work" opens the New session form filled in from
  the ticket (name, message, isolated worktree, the folder last used for that
  Jira project). The ticket is attached as part of the launch
  (`launch.spawn {references}`). The worktree switch now names the branch the
  worktree starts from.
- MCP tools `get_ticket` and `search_tickets`: agents read the ticket attached
  to their session and search Jira. See `docs/tickets.md`.
- Server mode for an unattended remote host (`workspacer serve
  --server-mode`, or `WKS_SERVER_MODE=1`). When nothing is running and no
  client is attached, the host pauses its sessions, stops every agent process
  and sends nothing, so a platform that sleeps idle containers can sleep it.
  The next request wakes it, and paused sessions resume from their
  transcripts. Quiet sessions are also paused after 5 minutes while the host
  is awake. Settings live under `server:` in config.yaml. An operator can see
  the state and any socket still open at `/debug/quiesce-status`. The native
  app and `/m-next` disconnect from such a host when you are away and show
  "Waking remote host…" while it starts. A Railway deployment is in
  `deploy/railway/`.
- The assistant (the hub's Lookout, Juno by default) keeps the user's
  skills: short recipes in `~/.workspacer/skills/<name>/SKILL.md` that
  every new session in every provider loads. It writes one when asked or
  after the same request comes two or three times, needs no approval, and
  each change it makes posts a notification. Native Settings → Skills
  lists and deletes them; `/m-next` Settings lists them, with delete on an
  operator token.
- The assistant writes and runs jobs: an on-demand job runs at once, a
  schedule waits as a proposal for the user's approval in Jobs. Its jobs
  are capped at 20, start only a plain session and never take
  `agents.jobFullAccess`.
- Switch provider inside one conversation: in a running Claude or Codex
  session's model menu, pick a model on the other provider and the
  conversation carries on there. The hub writes its digest of the session,
  a new agent starts in the same folder with it (`launch.spawn
  {continuesFrom}`), and the old agent ends. Queued
  messages, unsent text, the pull request, tickets, links, parent and child agents
  go along; if the new agent cannot start, they stay where they were. The chat shows the earlier
  messages above a "Switched to Codex · GPT-6 Astra" divider, and the
  sidebar keeps one row.
- A handoff brief names a transcript beside it with every retained message in
  full, so an agent that takes over can look up what the brief shortens.
  Handing on a conversation that already switched provider carries its earlier
  parts too; before, only the part since the last switch went along.
- A divider in the chat wherever a session's model, context window or
  thinking level changed ("Switched to Opus 5.5 · 1M · High thinking"),
  recorded by claudemon as a `model_switch` conversation item.
- The title's model menu shows the session's thinking level (Default while
  it runs at the provider's) and its context window, which it can change.
- While Claude waits to retry a failed request, the chat says so and why, such as
  "Overloaded · retry 3 of 10".
- When an agent's process ends without anyone stopping it, the chat says how.
- When Claude is signed out, its reply comes with a Sign in button.
- Settings can tell whether any current Codex version is signed in.
- Shared memory: Claude and Codex agents can share what they learn about a
  project and about you, whichever of the two saved it. Notes about you are read
  in every project. Off by default; turn it on in Settings, Providers, Shared
  memory (`agents.sharedMemory`), where the notes are listed, yours apart from
  each project's, and can be deleted. While it is on, new sessions outside a
  terminal use these notes instead of Claude's or Codex's own memory, which stays
  on disk. A note that looks like it holds a password or key is refused. Not yet
  tried with a real Codex model.
- **Other agents as tools for a Claude Code or Codex that Workspacer did not
  start.** `workspacer mcp install` adds the tools to both, through their own
  settings commands and with a time limit that lets an agent finish, and
  `workspacer mcp remove` takes them out; your other servers stay as they are.
  They start an agent, message it, wait for its reply, list, read and stop.
  Such agents are ordinary sessions, in the app and on your phone, with your
  hub's permissions, and approvals stay yours. See `docs/agents-as-tools.md`.
- **Merge a pull request from its page in the native app**: now, or once the
  checks and reviews the branch requires are in, in one of the ways the
  repository allows. A draft can be marked ready for review there too. Each is
  sent once, for the commit on screen, and only by you. Works on GitHub, GitLab,
  Gitea and Azure DevOps, as far as each allows; `docs/pull-requests.md` says
  what each can't do.
- When a check fails on a session's pull request, its agent gets the end of the
  failed job's log, not only the check's name and link. It can read more of the
  log and run a failed check again, a few times at most. Logs are masked for
  secrets, cut to size, and passed on as build output rather than as
  instructions.
- **Pull requests on your phone.** With Full control, a pull request has a page
  there: its checks with the end of a failed one's log, reviews, description,
  comments and changes. You can reply, resolve, comment, hand the comments to the
  agent, submit a review, mark a draft ready and merge. Settings list the ones
  that wait for you, and the Branch view of Changes opens a new one. A review or
  merge is for the commit you were shown and is sent once. Agents, plugins and
  linked hubs cannot do either.
- Save the commands you run often, such as a dev server or the tests, in a
  folder's settings on the Projects page. Run them there, from the play button in
  the tools beside a chat, or with Ctrl+K and the command's name. From a chat, the
  command runs in the session's own folder or worktree and its terminal opens
  under the chat. A command keeps running when its window closes, and pressing
  Run again shows its terminal instead of starting a second one. Commands are
  never read from the repository.
- Point at an element in the browser pane and tell the agent about it
  (Ctrl+Shift+C on the page). Click it, say what about it, and it goes above
  your message with its selector, a little of its HTML and a picture. Nothing is
  sent until you send the message, and what is typed in password fields is
  never part of it. On a Board, the agent hears which one it is about, and can
  publish a new version.
- When Claude's Auto mode, a deny rule or Codex's sandbox (at Read only or Own
  folder only) refuses something without asking you, the chat in the app and on
  the phone shows what was blocked and why. If the agent ends its turn without
  getting past it, the session reads Blocked, is listed as needing you, and alerts
  you or tells the agent that started it. Before, it looked finished. Not for
  Claude in a terminal yet, and a Codex command that only failed to go online is
  not recognised.
- The terminal client's new-agent form can start the agent in a git worktree of
  its own (`ctrl-t`). It says why a worktree could not be made, and which setup
  command failed.
- A session on a linked machine shows its changes, commits, files and search in
  the native app, read on that machine, and its terminal opens there too: a shell
  on that machine, in the session's folder. Files and Git there can only be looked
  at from here, apart from what you type in that terminal. Both sides need Full
  control of the hub; a link with less says so, on the phone as well.
- Agents that speak the Agent Client Protocol can be added, changed and removed
  in the native app, under Settings → Providers. A test button starts the agent
  and says whether it answers. Values of environment variables are hidden once
  saved.
- Attachments take text and log files as well as images and PDFs, several at
  once, up to 8 MiB each. Drop them on a conversation, choose them, or paste an
  image, also in New session. Each shows its name and size and can be removed.
  A file that can't be attached says why, and so does a provider that takes no
  images or PDFs in a message.
- A chat can have a window of its own in the desktop app, for another monitor or
  workspace: choose Open in its own window in a session's menu, or find it with Ctrl/Cmd+K.
  Going to that session in the main window brings its window forward, and the button in its
  title brings the chat back. Its alerts stay quiet while its window is in front.
- Chats side by side in the desktop app: Ctrl-click (⌘-click on a Mac) or middle-click
  a session, choose Open beside in its menu, or press Ctrl/Cmd+\ to open it next to the
  one on screen. Up to three chats fit in a window, each with its own message box,
  terminal, browser and scroll position. Ctrl+Alt+Left and Right move between them, the
  divider changes their widths, and a double-click on it evens them out. A split has its
  own row in the sidebar, so you can keep several, go back and forth, and find them again
  after a restart. A chat on screen counts as seen while the app is focused. In a narrow
  window the chat in use is shown with a strip to switch, and a tall one stacks them.
  Settings → General → Chats side by side turns it off.
- Codex sessions have two more access levels. **Read only** reads files and runs
  commands that change nothing, and asks before it changes a file or goes online.
  **Own folder only** never asks: it can change files in its own folder and the
  temp folder, and changes elsewhere, git commits and going online are refused.
  Choose one for a new session, a running chat (it applies from the next turn), a
  scheduled job or an agent another agent starts, in the app, on the phone, in the
  terminal client and with `workspacer run --permission-mode`. A resumed, forked
  or handed over session keeps its level. A linked computer needs this version
  too; an older one is refused rather than started with more access.
- **The `workspacer` command and the terminal client `wks-tui` come with every
  download.** The AUR package and the Linux archive put both on your `PATH`, with
  completions for bash, zsh and fish. In the macOS app, run
  `/Applications/Workspacer.app/Contents/MacOS/workspacer install-cli` once. The
  AppImage starts them by name: `./Workspacer-*.AppImage workspacer ps`. So an
  AppImage, or a link to one, that is itself called `workspacer` now runs the
  command instead of opening the app. The
  Windows installer and the server download now have `wks-tui` too.
- `workspacer completions <shell>` prints the completion script for a shell.
- The note about an expired prompt cache has a **Compact** button beside "Start
  fresh from a summary", also for a paused Claude session, which starts again to do
  it. Nothing is compacted until you press it.
- Continue a session on another machine: "Continue on another machine…" in its
  menu starts a new session on a linked machine with its commits, uncommitted
  files and notes from its agent; "Continue on this computer…" brings one here.
  You see first what stays behind, such as files Git ignores. The original
  session and its files are kept.
- **Continue conversations you started in a terminal.** History has a new list,
  **From a terminal**, with the conversations you started with plain `claude` or
  `codex`, in any folder and any account set up in Workspacer. Search finds them
  by their first words, folder or provider. **Continue** opens one as a new
  session in the same folder, with everything said so far. It works on a copy:
  continuing never changes or deletes the original, even if it is old or still
  open in the terminal. If your Claude Code or Codex is too old to copy a
  conversation, Workspacer says so and leaves the original alone.
- Comment on lines of a diff in Changes, then send the comments to the agent as
  one message. Press **+** beside a line, or drag for more lines. Comments are
  kept until you send them, also after a restart, and follow their lines when
  the code changes.
- **Type `@` in the message box to name a file of the project.** Part of the
  name is enough, words in any order, or `ui/pal` to follow the path. Tab puts
  the file in, and so does Enter when what you typed is part of its path.
  Files Git ignores are left out. With nothing typed after the `@`, the files
  changed last come first.
- **Open a file of the project by name from the palette** (`Ctrl/Cmd+K`), under
  Files.
- Find in a chat in the desktop app: Ctrl+F (Cmd+F on macOS) searches the
  whole conversation, also messages that are not loaded and tool output that
  is folded away. Enter goes to the match before, Shift+Enter to the one
  after, and Esc closes it.
- GitHub issues can be tickets, beside Jira, GitLab and Gitea. List the
  repositories in Settings → Integrations → GitHub Issues; the sign-in is the
  one pull requests use. Read, comment on, close, reopen and create issues, start
  work from one, and approve what agents propose to change.
- **Quitting the app no longer has to stop everything.** Run
  `workspacer service install` once and the app's hub runs as a service of your
  own (systemd on Linux, launchd on macOS): the phone page, notifications, jobs
  and agents go on with the app closed, and it is the same hub, with the same
  sessions, settings and paired phones, when you open it. It starts when you log
  in and again after a crash. `workspacer service remove` goes back. Without it
  the app works as before. See `docs/hub-service.md`.
- Settings → Background has a choice for how long a quiet Claude or Codex
  session keeps running before it is paused, or never. Agents, plugins and
  paired devices cannot change it.
- A job can start its agent in a git worktree of its own instead of the folder
  you are working in. Turn on **Work in a worktree of its own** on the job, or
  when you approve it. Later runs take the same worktree again when no session
  is open in it and nothing in it is uncommitted or unpushed; otherwise they get
  a new one.
- A job can start when something happens: a pull request is opened, checks fail
  on one of yours, a ticket is assigned to you, or a session finishes. Ask an
  agent for one and approve it on the Jobs page. The agent gets what others
  wrote marked as data, and settings that give sessions full access do not apply
  to these jobs. A job's own work does not start it again, and a burst starts
  only a few agents at a time.
- Workspacer can keep the computer awake while an agent, a background task or a
  job works, and lets it sleep again a minute after the last one stops. Turn on
  **Keep the computer awake while agents work** in Settings, Background. The
  screen still locks, and a closed laptop lid still puts most laptops to sleep.
- When a Claude session reaches its usage limit, the limit card also offers your
  other signed-in Claude accounts, with how much each has left. Press one and the
  same conversation goes on there; a turn the limit cut short continues first.
  Workspacer never switches accounts by itself.
- The browser of an agent on a linked machine can be watched and used from
  here: click, type and open pages in the native app. Nothing is shown until
  you allow it on that machine with `workspacer token browsers <id>`; `<id>` is
  in `workspacer token list`. Your own browser is never shown.
- Pin, Do later and Done work on the sessions of linked machines, in the app
  and on the phone. They move the session in the list of the computer you are
  connected to; the other machine's own list stays as it is.
- **Name another session with `@` in the message box.** Below the files, the menu
  lists other sessions by title. The agent is told where the one you pick is and
  can read its conversation itself; nothing of it is copied into your message.
  Sessions on linked machines are listed too, for agents on this one.
- A session moves to Done when its pull request is merged, once its agent is at
  rest and nothing waits on you. Not if it is pinned, set to Later, or you
  wrote in it since. Its row says Merged; Bring back (in its menu, and beside
  the merged pull request) undoes it for good, and so does sending it a message.
- Choose what raises a desktop notification in Settings → General: approvals and
  questions, finished work, failures and limits, pull requests, and messages
  from jobs and plugins. A notification can play a sound, and a session can be
  muted from its details.
- The new phone page can mute a session, turn the notification sound off and
  keep quiet hours. Each applies to that phone only.
- The sidebar warns when the machine is overloaded and lists the agents that
  use most of its CPU or memory, with their builds, servers and other child
  processes counted. Stop next to an agent ends it and everything it started,
  after you confirm. Nothing is stopped by itself. The Hosts page lists the
  same for every linked machine.
- The phone page can stage files, commit, push and pull. Open a session's menu,
  then Changes. It needs Full control. A push is never forced, and nothing is
  committed or pushed if the branch moved after you looked.
- Search on the new phone page looks inside messages too: History lists where
  something was said, and a tap opens the chat at it.
- On the phone page, a message written without a signal waits on the phone
  and goes out when the page reaches your computer again. What waits is shown
  over the composer and in the list, and can be edited or cancelled. Nothing
  is sent while the page is closed or in the background. Approvals and
  answers are never kept for later.
- The hub delivers a message sent twice under one `messageUuid` once, also
  after it restarts.
- The phone page (`/m-next/`) connects to several machines at once. Under
  Settings → Machines, paste a pairing link made on another machine, and its
  sessions join the list with its name on each. The machines need no link
  between them, one that is off does not stop the others, and a session reached
  two ways shows once. Each machine keeps its own access level, notifications,
  unsent messages and sign-out. Needs the page over HTTPS (Tailscale).
- On the new phone page, an agent that hit a usage limit has a card with
  Continue at the reset, and one that fell silent or did not answer an
  interrupt has one with End and resume. A notification about it opens there.
- The new phone page shows an agent's task list: one line over the composer,
  and the whole list on a tap.
- Tap Usage on the new phone page to see every usage window, including the
  weekly ones per model, and when each resets.
- See what a pull request changes without leaving the app: **Show changes** on its
  page lists the files, and each opens its diff. Works with GitHub, GitLab,
  Gitea and Azure DevOps.
- Comment on lines of a pull request you review. The comments wait on this device
  and are posted with your review, on GitHub, GitLab, Gitea and Azure DevOps.
- See which dev servers are running and whose they are: Running servers (`g v`
  or Ctrl+K) lists each port with its program, worktree and the session or
  project command it belongs to. A button beside the chat shows that session's
  port and opens it in the browser pane.
- Search in a project's files from the desktop app: press Ctrl+Shift+F
  (Cmd+Shift+F on macOS), or type in the field above the file explorer. Matches
  are grouped by file with the words marked, and open at their line. Match case,
  whole words and regular expressions are a click away.
- Stage, unstage or discard part of a file in Changes: pick lines, or use the
  buttons on a hunk's heading. A discard can be undone, also one of a whole
  file.
- Every session row has a mark at its left edge: amber when it waits on you, red
  when it failed, green when it finished unseen, blue while it works. The counts
  beside "Sessions" say how many there are of each; click one to see only those.
- Searching the sidebar also shows matches in Later and Done.
- The terminal client says when a session needs you, fails or finishes: in its
  header, with the terminal's bell and, while you are elsewhere, with a desktop
  notification in terminals that support them. `alerts` in `tui.json` turns it
  down to the bell or off.
- The terminal client's message box has a cursor: move by letter, word, row or
  line, and edit in the middle. Alt+Enter or Ctrl+J adds a line, and the box
  grows with the message.
- Pasting into the terminal client puts the text in as it is. A copied line
  break no longer sends a half-pasted message, and text pasted outside a text
  field no longer runs as commands.
- The Usage window has a **History** tab: what your sessions cost and used over
  the last 7, 30 or 90 days, by day, project, model and provider. The open
  session's cost shows beside its context figures. Costs are estimates from list
  prices, not a bill. Tokens on a model without a known price (some newer GPT
  models) are shown as unpriced instead of counting as free or being given a
  guessed rate, and rates guessed earlier are taken back out of the history.
- A project's setup commands for new worktrees can be edited in the native app:
  open the folder's settings on the Projects page. Until now they had to be
  written as `worktreeSetup` in `config.yaml`.

### Changed
- Agents on Claude run Workspacer's read-only tools side by side instead of one at
  a time, so checking several linked machines, pull requests or tickets takes as
  long as the slowest one.
- Automatic titles written by Claude send no tools: the request is about a fifth of
  its size, and the title model can no longer try to run calls it reads in your
  message.
- The assistant starts with its everyday tools loaded, without a request to look
  them up first.
- Native app: the open file diffs under a finished turn, the Conversation history
  page and an open subagent transcript draw only what is on screen, so a large
  one no longer makes the whole window stutter while it is open. A reply that
  follows hundreds of edits streams in more smoothly. On Linux, new text is laid
  out about twice as fast, which shows most when resizing.
- The phone page shows the native app's sidebar: the same order, nesting, names,
  status words, counts and menu, with the host and project filters. Hold a row for its menu. The rules
  now live in one place, so a change to the list reaches both.
- The finished agents you cleared and the answer to "Move them to Done?" are
  shared by every client of a hub instead of kept per device.
- The chat is tidier, and looks the same in the native app and on the new phone
  page. Your messages are as wide as their words, with the time and actions on a
  quiet line under them. Code, quotes and attached files in them are drawn as
  such. Replies, cards and the "Worked for" line share one left edge, and cards
  share one shape.
- On the phone page, tables with a one-dash separator line are tables, notices
  about the agent no longer look like its replies, and a message sent while the
  agent works says when it is read.
- Agents that approve or answer for another session (Juno included) must name
  the request they read. A request that was settled meanwhile is refused, where
  a second approval could land on a command nobody had looked at. A typed answer
  that is a number is no longer taken for that option.
- The `list_agents` tool returns running sessions only, about half the size per
  session; `includeEnded` adds the stopped ones.
- "Fleet Manager provider" in Settings is now
  "Assistant provider", which is what it still chooses. The Fleet workers switch
  shows only where it was left on.
- Scheduled jobs survive a restart. One that came due while Workspacer was
  closed runs once when it starts again, an interval keeps the wait it had left,
  and a run the stop cut short is listed as interrupted instead of vanishing.
- The native Jobs page follows runs as they start and end, says what closing the
  window does to jobs, with "Keep running when closed" beside it, and shows why a
  job can no longer run. Notices about jobs open it, and the Workspace menu says
  how many wait for approval.
- A pull request's draft names the ticket attached to the session it is opened
  from: its key in the title, its link in the description.
- Tickets that already have a session are marked in the native Tickets page, and
  the mark opens the session.
- The plugin list tells the hub's owner when a plugin could not be loaded or
  keeps stopping, with its last error and output. A broken plugin is named by its
  folder, and a failed install command shows what it printed.
- A new session's account is decided in one place, however it is started: the
  one asked for, else the account of the session it comes from, else your
  default. Sessions started from the phone, by agents, by "respawn", or by a
  handoff used to ignore both.
- Model lists are those of the account the session runs on.
- Archiving a session on the new phone page ends its agent, as in the native app.
- A worktree with no session name is called after the first words of its task,
  and its session shows the project it was made from.
- The working indicator is calmer: its braces are grey and still, and the bar
  between them fades down and back instead of bouncing, in the native app and on
  the new phone page. It also redraws less often while agents work.
- Questions, plans and permission requests are cards at the end of the chat, in
  the native app and on the new phone page, instead of sitting over the message
  box. Scrolled away, "Waiting on you" leads back to the card. Once settled, the
  card becomes what was decided: the answers or the plan as a receipt that
  opens, a permission as a mark on its tool call, and a denial with its note in
  view even when the turn's work is folded. Decisions are kept with the
  conversation, so they are still there after a reload or on another device.
  Ones made before this version are not shown.
- Juno, and the agents Juno starts, run with full access: they no longer stop
  for their provider's approval prompts. Set `agents.lookout.fullAccess: false`
  in `config.yaml` to have them ask again. Jobs Juno writes, pull request
  reviews and threads it picks back up keep their own access.
- Juno's row no longer counts "new" events, which only cleared when you wrote
  to Juno. It says when something needs you.
- The terminal client uses far less CPU, and makes the server do less, while
  many agents work: it reads the session list and redraws at a steady pace
  instead of on every change. Keys and what they type still show at once.
- The phone page uses far less processor time while agents work,
  and the Sessions list updates only the rows that changed. A swipe is no longer
  lost when its row updates, and the first tap after a swipe works.
- Pairing links and the server's Mobile link open the new phone page,
  `/m-next/`. `/m` still works for phones that already use it.
- The phone page opens faster and uses far less data over a slow link: it loads
  as two files instead of over thirty, session updates leave out detail it never
  shows, and chats are compressed on the way. The native app asks a hub on
  another machine for the same compression. `/m` and `/remote` are also sent
  compressed, and not re-sent when unchanged.
- The phone page opens, and catches up after a dropped connection, a network
  round trip sooner. Replies being written appear about three times as often,
  and sessions on this machine no longer wait for a slow linked machine.
- An approval or a stop sent from a slow connection is acted on at once, also
  while a long transcript is still loading, and a long reply is no longer cut
  off after five seconds.
- Turn checkpoints (the undo points for an agent's file changes) no longer slow
  down `git fetch` and `git pull` in the repository. Existing ones are converted
  in the background once they are a day old. An older Workspacer cannot diff or
  restore the new ones.
- Old undo points now go away. A repository keeps its newest 500 turns and
  restore snapshots across all sessions, none older than 30 days, including
  those of ended sessions and removed worktrees. The newest 10 turns of a
  session in use always stay. `sessions.checkpoints.maxPerSession` still limits
  each session.
- Deleting a session from History also drops its undo points when its worktree
  is already gone.
- Linked machines use far less data between their hubs, so their sessions stay
  current and answer quickly over a home upload or a phone hotspot while many
  agents work. Both machines need this release; an older one still links.
- The native app notices a dead connection to a remote hub in about 35 seconds
  instead of 60 to 80, and within seconds of waking from sleep.
- A linked pull request also reports reviews, CI and its end. The agent is told
  about approvals, requested changes and review summaries, a CI failure (once
  per commit, after every check has ended), CI passing again, and a merge or
  close. The native Pull request page and title chip show checks, reviews,
  conflicts and the description, Refresh re-reads all of it, and alerts cover
  failed checks, requested changes and merges. Settings, Integrations, Pull
  requests has the switches for linking and for telling the agent.
- Pull requests on GitHub Enterprise Server refresh after they are linked.
- New review comments sent to an agent about its linked pull request show as a
  Workspacer card in the native app and on the phone pages, not as a message
  you typed: the pull request with a link, how many comments are new, and
  each one's place, author and text.
- Native app: the model, thinking level and access are one pill and one
  menu. New Agent's harness, model and access dropdowns became a popover
  with a rail (Favorites, each harness), a model search across every
  harness, the chosen model's thinking level and context window, and access
  in its footer. Star a model to keep it in Favorites (saved on this
  device) and pick the first nine with `Ctrl/Cmd+1`–`9`; a model on another
  harness switches to it. The title's model chip opens the same menu on a
  running session, for its own harness, and applies each pick at once.
- Jobs the assistant wrote carry `createdBy` in `jobs.json`. A hub from
  before this release ignores a file that holds it (it keeps its last good
  schedule, none on a fresh start), so after a downgrade remove those rows
  or their `createdBy` to run the file's jobs again.
- Native app: long chats draw faster. Only the visible part of a long message
  is laid out, so a long reply no longer slows down as it streams in, a chat
  continued in another provider no longer redraws everything said before the
  switch on every frame, and scrolling back does not format messages again.
- Native app: a chat continued in another provider opens, and follows a window
  resize, without a pause of about half a second.
- Native app: selecting text in a long code block no longer lags behind the
  pointer.
- Native app: memory used by pictures you looked at (in the file viewer, or in
  a chat) is given back once they are off screen, all but the most recent.
- Native app: Settings is easier to find your way around. Categories sit in three
  groups (this app, agents, connections). The assistant has its own page, Jira
  and pull requests are under Integrations, and fonts are part of Appearance.
  Each page is split into titled cards, most of which say whether they are saved
  on this device or in the hub. The category list and search stay in view while
  you scroll, a category opens at its top, and a search result names where the
  setting lives.
- On Linux, the native app and the hub give memory back to the system after
  chats end and after reading a long transcript, instead of keeping it until
  they are restarted.
- Restarting Workspacer with Claude agents running is ready several times sooner
  when they have worked for long, and uses about half the memory while starting.
- The copies kept of Claude and Codex transcripts write only what is new, not the
  whole file every five minutes, so a day of long chats writes far less to disk.
- OpenCode can no longer be launched, or chosen as the Manager: its adapter does
  not work with current OpenCode versions and could hang a session. The launch
  is refused with that reason, as Pi's is.
- Costs use Anthropic's current prices, and Claude's own total where it is
  higher. GPT-5.x and GPT-6 models show no cost, because their prices could not
  be confirmed; add them in `~/.workspacer/model-rates.json` to have one.
- **The sidebar shows your sessions as one list**, in the app and on the phone,
  instead of Needs you, Working and Idle sections. Your pins are on top, Later and
  Done at the bottom. A row moves up when something happens on it (a message, a
  question, a finished turn), and stays put while its agent works or when you open
  it.

### Improved
- Archiving a session at work offers Undo for a few seconds before its agent
  ends. `workspacer ps --all` lists archived sessions too.
- Changes fetches when it opens and on Refresh, so "3 behind main" and Pull show up when they should. **Ask the agent to update from main**, **Ask to fix checks** and **Ask to resolve conflicts** send the agent a prepared message.
- Create pull request says how many uncommitted files will not be included, with a way to commit them first.
- **Your phone says when your computer is not answering.** After about 20
  seconds of trying, it tells you when it last heard from the computer and why
  that may be. The Remote settings on the computer say what a phone needs, with
  **Keep running when closed** next to it.
- Sessions that need you say what for under their title: the command, the
  question, why the turn failed, or how the reply began.
- When an agent's browser waits for you to allow a site, every session list
  says so and phones get the notification. The agent is told before its own
  time limit runs out. You answer in the desktop app, or on a phone
  you let do it.
- A message found with Ctrl+K opens the chat at that message.
- Message search finds words in any order. Put words in quotes to find them
  exactly as written.

### Fixed
- A terminal hidden and shown again at once no longer sometimes stays blank and
  dead to typing. One the hub has stopped sending output for now comes back by
  itself within seconds.
- The session list no longer waits for usage totals. On the first start after an
  update that changed prices, or after a month, every transcript was read before
  the list showed: seconds with a lot of history. The list now shows at once and
  each session's cost and context fill in behind it. Updates that only change
  prices no longer re-read transcripts at all. This update still does once, in
  the background, because the saved totals are kept in a new form.
- A message sent the moment the assistant, or any new session, opens is no longer
  refused because its CLI is still starting.
- Showing the title's tools in a narrow chat no longer keeps the window redrawing
  while the context figures come and go.
- The title's tools stay inside the capsule in narrow windows. Tools that do not
  fit are in the command palette, and the context figures move to the composer.
- A terminal whose shell fails as it starts says so. It used to open and stay
  blank.
- On Windows, settings no longer refuse to save for ten seconds when a scanner
  has the lock file open at the moment it is released, however long it does.
- Keyboard shortcuts in the native app keep working after a click removes the
  button that was clicked.
- On a slow machine, several writers of one project brief wait for each other
  instead of the last giving up after three seconds.
- A session deleted from History just after it stopped no longer comes back.
- Quitting, updating or restarting Workspacer no longer loses what agents wait
  for. Juno's watches are kept, and a child that finished meanwhile is still
  reported. When you go on with an agent whose children were cut off, your
  message starts with which ones, and it sees them in its own list of agents.
- A fresh Juno conversation keeps the watches the last one set.
- `workspacer serve` starts again after the desktop app has been used: its window settings no longer count as a lost hub ("STATE LOSS").
  When a hub's credential really is gone, start it with `--allow-new-token`.
- `workspacer status`, `jobs`, `fleet`, `token` and `cleanup-agents` use the hub
  that `--hub` names, and otherwise the one running on this machine, the desktop
  app's included. They could act on another hub before, and `token` could write to
  a store no hub reads.
  `cleanup-agents` exits 3 when the hub named with `--hub` does not answer. With
  no hub running and none named, it deletes nothing, lists each worktree it finds
  as skipped, and exits 0.
- A session you close no longer comes back to the sidebar when one of its last
  updates arrives while the close is being saved.
- Sending from the composer while a plan waits for you now keeps the agent
  planning with your words as the note. The button says "Keep planning with
  this note", and it never approves the plan. Before, the message reached the
  agent only after you had decided. Queue still holds it for later.
- Stage all no longer stages files that still have merge conflicts, and a commit with conflict markers in it is refused. Changes lists conflicts first, says why Commit is off, and can ask the agent to resolve them.
- Unsent messages with the quotes above them, half-typed answers and a new session's first message are kept when the app quits, crashes or updates.
- Changes says when a folder isn't a Git repository, with a button to start tracking it. The worktree switch is off, with the reason, in a repository that has no commits.
- Queued messages wait when a turn ends in a usage limit, an error or your own
  stop, instead of being sent one after another. The queue says why it is held,
  with Send and Clear.
- The usage limit card goes away once the limit has reset.
- Juno and parent agents are told how an agent really ended: it failed and why,
  you stopped it, its process ended, or the app closed under it. The card says
  so too, instead of a green "Finished".
- An agent that is only waiting for its own children no longer counts as
  finished for Juno. Its parent is told how many are still running.
- A job's card always says what its sessions may do, warns when a job will stop and wait for your approval or runs with full access, and lets you pick the access when you approve it. The guide agents read no longer says a job's permission mode is lowered: it is used as written.
- A job's run now lasts as long as its agent works. It shows Running, Needs approval, Finished with the agent's last reply, or Failed with the reason, instead of Succeeded as soon as the agent started. The next run is skipped meanwhile, a failure notifies you, and a restart does not lose the run.
- A run in a job's history opens its session, archived ones included.
- A chat opened just after its turn finished now shows that turn's changes
  once they are recorded.
- At a usage limit, **Continue with Codex** or **Continue with Claude** switches at once from a quick summary, instead of waiting two and a half minutes for the agent that is out of usage. A handoff also stops waiting as soon as the agent's turn fails.
- A linked machine's `ws://` or `wss://` address works without `/bus` at the end.
- A linked machine where nothing is running offers the folders its last sessions
  worked in, not only its configured projects.
- An agent that finished on a linked machine no longer keeps showing as working
  when the link is slow. The text of open chats is no longer sent over links,
  where nothing used it, and a machine whose updates did not fit says so, so its
  list is read again. Update both machines to get all of it.
- After a linked machine restarts, the desktop app can continue its sessions: a
  message resumes the session on that machine. Until then it reads "Paused"
  there and in the lists of linked machines, not "Ended".
- Workspacer uses less memory when it runs for days: on Linux, the memory of
  paused and ended chats now goes back to the system.
- A session whose worktree was deleted says which folder is gone. Recreate the worktree from its branch and resume, or continue in the project.
- The desktop app started without an address no longer waits forever when no hub
  is running: it offers "Start Workspacer on this computer". The Linux installer
  and the server download's README show commands that work.
- An agent that paused after sitting idle while its child worked is now told
  when the child finishes, asks for something or sends a progress note: the
  message brings it back, as yours does. So does a watch Juno set. A message
  the agent could not take is tried again instead of dropped.
- **Your assistant's chat on the phone shows the sessions it started.** Tap one
  to open it.
- **Changes stay visible on the phone after a commit.** With Full control, a
  turn's card and diffs show what changed on disk, shell commands included, and
  Changes has a Branch view. Other phones still see an estimate, which no longer
  counts edits that were denied or failed.
- **A phone with Triage can continue a paused agent.** Sending it a message now
  picks up where it left off, as on the computer. A phone that can't restart an
  agent says so, instead of inviting a message it can't send.
- **Jobs work on a phone with Full control.** It can list your jobs, see what
  they did, pause them and run them. Approving or changing a job stays on the
  computer, and other phones no longer show the button.
- The phone shows a linked machine's paused session as paused, not ended, and
  says that a message continues it.
- **"Needs you" notifications leave your phone once they are dealt with.**
  Opening the app closes those of sessions that no longer wait for you.
- Lines of a diff can be picked, in Changes and on a turn's card: click one, or
  drag or Shift+click for a range. "Quote in message" puts them and their place
  in your next message, "Copy" copies them, and "Open in editor" goes to that
  line. Opening a file from Changes goes to its first change, not to line 1.
- A CLI you install while Workspacer is open is found on Recheck or on your next start, and new sessions start with a provider you have when Claude is not installed and you never chose a default.
- When checks fail, a reviewer comments or a conflict appears before the first look at a pull request its session just opened, the agent is now told, and the app alerts. The branch is also looked up as soon as a turn ends, not only every five minutes.
- The terminal client shows a waiting plan whole, as a formatted document. There,
  `n` on a plan now asks what to change and
  sends it, and `d` does the same for any request.
- A half-typed refusal no longer appears on another agent's request. It waits
  with the request you wrote it for.
- "Rewind files to here" on Claude no longer drops your later edits unsaid and
  leaves behind what shell commands changed. It now restores Workspacer's own
  snapshot from before the turn: it covers every file, warns about files
  changed since, and can be undone. The same restore is on the changes card of
  Claude and Codex turns too. Claude's own rewind is used only when a turn has
  no snapshot, and says what it misses.
- A session whose pull request was merged or closed picks up the next one it opens. A pull request of a session that has ended keeps showing how it went.
- The session database stays small. It no longer keeps the output of every tool
  call of terminal sessions, output stored earlier is removed, and the file
  shrinks. Chats are not affected: they are read from the provider's transcript.
- When agents share a folder, a turn's changes card and its restore now say
  whose work they may include, instead of showing another agent's changes as
  this one's.
- An agent is told when a worker it started finishes, even if the worker's turn was so short that a busy hub never saw it running.
- Agents wait for Workspacer's slower tools, such as starting an agent or
  opening a page you have to allow. Claude used to give up after a minute and
  report a failure for something that then happened anyway.
- A message you send while Claude is working stays in the chat after the
  session stops.
- The terminal client reads everything from its hub, so it also works with a hub
  on another machine or port, wss included, and starts no engine beside it. It
  shows and keeps the names every other client shows, lists agents under the one
  that started them, and counts only approvals and questions as "needs you".
- A turn that failed, hit a usage limit or was stopped no longer reads as a
  green "Finished". Sessions say Failed, Limit, Stopped or Interrupted, with the
  reason, in the desktop app, on the phone, in `wks-tui`, in `workspacer ps`
  and in alerts. Failed and interrupted sessions stay in Needs you.
- A new worktree starts from the newest commit of the project's default branch on its remote, instead of whatever the project folder was last updated to. The new session page and `workspacer run` say where it starts ("Starting from origin/main (abc1234)"), and you can pick another base there or with `--base`. Offline it starts from the folder as before, and says so.
- An always-on host goes to sleep when idle: Workspacer's own library
  watcher counted as a client, so it never did. A host with a scheduled job stays
  awake for it, since nothing could wake it in time.
- A server-mode host going to sleep stops only the agents it started. It used to
  look for every `claude` process of that user, a session in your own terminal
  included. The Railway image, which runs nothing else, sets
  `WKS_DEDICATED_HOST=1` to keep the wider sweep.
- A linked machine that cannot connect says why (a refused token, an untrusted
  certificate, nothing listening, a name that does not resolve) instead of only
  "Unreachable".
- A Node that cannot start says which step is missing instead of "backend
  readiness timed out".
- The share screen says what Triage allows.
- An agent stopped to save memory still counts as there: it is listed for other
  agents, hears about the work it handed out, and its watches stay.
- A message sent to a running agent shows when it was sent, and the line under
  its reply how long the work took.
- The phone page counts a diff's added and removed lines as the desktop app does.
- A Codex chat opened again after a restart keeps the times of its messages.
- Changing the model after a reply no longer adds the wait to "Worked for".
- In Changes, staging or unstaging everything no longer leaves the open file
  without its diff. "Pushed" and "Opened pull request" read as done, not as
  warnings, and the note for a clean folder fits its panel.
- An agent watched for its finish reports "Finished" on its card, not "Threshold
  crossed". Juno's chat no longer warns that its folder is no git repository,
  and a job's run status sits beside the first line of its output.
- Opening Juno after its idle pause shows its chat at once instead of "Starting…"
  until it gives up, and a new session asked for from there no longer offers
  Juno's own folder. A project counts its paused sessions as stopped, not ended.
- The Sign in button also comes with the words Claude uses when it runs without a
  terminal ("Failed to authenticate. API Error: 401 …").
- A linked machine that connects just as the desktop app reads its list of
  machines no longer shows as unreachable until its next connection.
- The phone page says when a session was paused for sitting idle, shows the whole
  time of each session in history, and no longer starts New agent in Juno's own
  folder.
- Phone page: a long "Always allow…" button stays on the screen, the model list
  marks only the model that runs, and Access follows a plan you approved.
- A commit whose hooks take longer than 30 seconds is no longer stopped halfway:
  it may take ten minutes, and a push, a pull and opening a pull request several
  minutes.
- Pull signs in with your saved Git credentials, as Push already did.
- A diff on the phone shows changes to files git already knows, and staged ones,
  instead of treating every file as new. The Changes list says what happened to
  each file in words.
- A change to a file with very long lines, such as minified code, no longer
  freezes the window. Long lines are cut in the diff and say so.
- A very large commit's diff no longer drops the connection: its first part is
  shown, with a note, and a count of its lines is not given for the whole.
- A commit message stays with its folder, and a pull request comment or reply
  with its pull request and thread. They leave the box only once they were sent.
  An edited title and description survive closing the Create pull request form.
- "Open pull request #N" in Changes opens it in the app instead of the browser.
- A staged rename shows what changed in the file instead of all of it as new,
  and a changed link can be staged, compared and discarded.
- Phone page: a number typed as an answer is taken as typed. "3" used to be read
  as the third option.
- Phone page: a message or reply that repeats an earlier one word for word shows
  again instead of disappearing.
- Phone page: when the connection drops while a message or a new agent is on its
  way, it says that it may have gone through instead of "Not sent", which led to
  sending it twice.
- Phone page: a plan to approve reads as a document and in full, an edit shows
  the lines it changes, and a permission can be allowed for the session or denied
  with a note, as in the native app. Declining a question no longer interrupts the
  agent when that question is already gone, and a card answered elsewhere says so
  in words.
- Phone page: the Sessions list stays where you left it, Back closes an open sheet
  or menu before it leaves the screen, and scrolling up through one long turn no
  longer jumps.
- Phone page: an unsent message survives a reload, what you type while another
  message is being sent is kept, and a saved prompt is added below what you wrote
  instead of replacing it.
- Phone page: signing out in Settings really ends this phone's access. "Forget
  this device's token" left it signed in.
- Phone page: after you decide on one session it links to the next that waits. New
  agent checks its folder and models again after a reconnect instead of saying
  "Folder not found", and Jobs says why it could not load.
- Phone page: an open chat and Settings no longer redraw for every change in other
  sessions.
- An agent is told when a session it started finishes with the same words as
  last time ("Done."), and when one is stopped while waiting for an approval or
  an answer. Both went unreported.
- A watch on a session that ends says so instead of disappearing.
- A brief written from a worktree goes to the project's own brief, not to a
  copy that no other session reads and that goes with the worktree. A brief
  kept in Git stays on its branch.
- A progress update that could not be delivered can be sent again.
- Desktop alerts say what is wanted: the command to allow, the question, or that
  a plan is ready. On Linux an alert goes away once its request is answered,
  here or on another device. An agent finishing work for its parent no longer
  raises one, nor does a turn that only handed work to other agents.
- One unreadable value in the desktop app's settings file no longer resets every
  setting: the rest are kept, the file as it was is saved beside it, and the app
  says so. Settings are also written so that a crash cannot leave half a file.
- Terminals have colour when the app is started from a launcher: programs are
  told what terminal they run in (`TERM=xterm-256color`, `COLORTERM=truecolor`).
- The file tree shows files an agent added: open folders are read again when a
  turn ends and when the tree opens.
- `wks-tui`, and a second desktop window started without `--local`, find the
  desktop app running on this machine, with its port and token, instead of being
  refused or starting another server.
- A fork from a message that is refused says why, and one that works brings the
  message into the new session's message box.
- A job that calls a method the hub no longer has can be turned off.
- `workspacer serve` says how to go on when a `config.yaml` written before its
  first start makes it refuse to start.
- Resuming a session on the new phone page keeps Auto and Accept edits; Auto used
  to become "Ask". The page also offers Auto, resumes sessions of every
  provider that can be, lets a stopped session's model be changed for when it
  resumes, and keeps a new agent's task you leave before sending.
- "Respawn" keeps the original's permission mode, account and ACP agent, and
  says what access the new agent really got.
- "Session created in an isolated worktree" is shown as a success, not a warning.
- Stopped Claude chats scroll back to messages that were cut off before: only
  the last 8 MB of a chat, and 2,000 entries, could be reached. The app and the
  phone page load older messages up to their own limits, and History shows as
  much of a stopped chat as of a running one. Such a message can be forked
  from too.
- Claude chats load less data: a hidden usage record came with every message and
  took up nearly half of each page. Context size, cost and spend are unchanged;
  they never came from it.
- Watching a running sub-agent in the native app no longer downloads its whole
  chat every two seconds, only what is new.
- On Windows, saving a project brief, settings or a saved list no longer fails with
  "Access is denied" when something else is reading the file at that moment.
- Many agents streaming at once no longer stop the native app's backend, and
  every agent with it, while the window stays open. A busy hub now makes the
  window (and phones and other clients) wait instead of cutting it off, and a
  window that fell behind reads again what it missed.
- The server no longer hangs, very rarely, when it is stopped just after it
  started.
- Windows: quitting, or restarting the server, right after it started no longer
  stalls or reports a failed shutdown on a busy machine.
- A linked machine that goes to sleep or loses its network is shown as offline
  after about 35 seconds instead of 15 minutes or more, with the time it was
  really last heard from, and what was asked of it fails then instead of hanging.
- Removing a Claude profile no longer stops usage history from being saved.
  Sessions of the removed profile keep the usage recorded so far, and the rest
  is saved as usual instead of being re-read every 30 seconds.
- A resumed or long Claude chat that used subagents shows its messages again.
  The newest page could be empty, "No messages yet" on a phone, because the
  subagents' token counts filled it. Costs and token totals are unchanged. In
  the session API, conversation `usage` items no longer include subagents'.
- Searching what was said in past chats is much faster for a rare word.
- The first start after a reboot no longer takes seconds for people with a long
  history of terminal agents. The first start after this update can still be
  slow, once.
- Native app: a diff in Changes stays where you were reading when the agent
  finishes a turn, instead of going back to the top.
- Native app: Changes reads its diff again after a reconnect, instead of saying
  "Loading the diff…" until you clicked something.
- Opening the library right after the hub's first start no longer fails with
  "config.yaml is locked by another process" on a slow disk.
- Phone page: a chat opened from a notification could stay on "Loading the
  conversation…" until its agent did something, and an open chat could miss
  messages for up to 15 seconds after a reconnect.
- macOS: reviewing a pull request, and other steps that run a short command,
  no longer fail now and then with "child does not own a verified separate
  process group".
- New session beside an agent in a worktree, and Start work on a ticket, no
  longer pick that agent's worktree as the project: they start in its
  repository. The first ticket of a Jira project asks which project to use.
  Projects counts sessions in worktrees under their repository.
- The window no longer stays black after launch on X11 until you move the
  pointer over it.
- A queued message sent as a turn ends shows its own time and changed files,
  not the previous turn's.
- A chat at its end keeps "Changes in this turn" in view when it arrives. It
  was drawn under the composer, where scrolling down did not reach it.
- A queued message stays reachable below an approval with its details open:
  the approval gets more room, and the wheel scrolls the cards.
- Pull requests no longer says nothing is waiting for your review when GitHub
  or Azure DevOps could not be read.
- Pull requests, Jira, plugin downloads and the update check work behind a
  proxy, or against a server, whose certificate comes from a private authority
  your system trusts. Before, only the public authorities built in were used.
- Starting the native app with `--demo` no longer replaces the logs of your
  own app. The demo's are in `demo/logs` in the data directory.
- Queueing a message for a session that has only just started no longer fails
  with "unknown session" on a busy machine. A queued message no longer goes out
  into a turn that has just begun or waits without end after two quick sends,
  and the queue shown is always the latest.
- Pushing a pull request's branch, and starting a review of one, work when the
  repository's remote is an SSH address. Git uses the SSH command from your own
  Git settings, or `ssh`, never one the repository sets.
- Switching a session to the other provider while its agent is still at work
  stops that agent first, and starts the new one only once it has ended, so
  two agents never edit the folder at once.
- Changing a paused session's model or thinking level is no longer refused
  ("nothing was sent"): the hub keeps the pick and the session's next message
  starts on it. Every session is paused after the app closes, so this hit any
  reopened chat.
- Switching a session on a 1M context window to another model that has one (Opus to
  Sonnet) no longer fails with `conflicting-model-identity`, and a resume
  keeps the window and model of the last switch instead of the launch's.
- Comments on a linked pull request reach every session linked to it, not
  only the first, and every session in a working directory is linked to its
  branch's pull request. An agent's own replies are no longer announced to it
  after a restart, and on Azure DevOps a new thread's comments are no longer
  missed. A fault in this watch no longer stops the hub.
- Native app: the chat no longer jumps to its first message while you read
  history. An image preview arriving, or toggling the 12-hour clock,
  re-measured every message and dropped the scroll position;
  so could new messages landing while the window was in the background.
- Quiet Claude and Codex sessions pause after the idle limit again. Sessions
  started from the app never did, so their processes stayed in memory. One that
  is working, waiting on you, running something in the background or due to wake
  itself is never paused.
- Changing the model or thinking level in a Codex chat takes effect: it applies
  from the next message instead of failing with an error.
- A resumed Codex chat no longer shows the context Codex sends its model as if
  you had written it.
- Copilot sessions no longer report that Workspacer's tools are missing while
  they are still connecting.
- Starting an agent whose program is not installed says that, instead of that
  the launch may have run.
- Terminals show accented letters, emoji and box drawing when Workspacer was
  started without a locale, as from a desktop launcher or in a container: they
  now start with a UTF-8 `LC_CTYPE` then. A locale Workspacer was started with is
  left alone.
- The terminal client's new-agent form shows the end of a long folder path, and
  Ctrl-U clears it.
- The changes shown for a turn no longer count code the agent pulled, rebased onto
  or merged from a remote during it. The card says how many files were left out,
  on the phone too. A turn that only pulled has no card.
- A session you set aside for later or marked done comes back when its agent
  fails or is cut off, as it already did for a new request. A failure you set
  aside yourself stays there.
- Ctrl+J (Cmd+J) also goes to sessions that failed or that finished without
  you having looked, as Needs you lists them.
- Images attached in the native app reach agents that take images as
  real images, instead of as a file path to read.
- Files attached to an unsent message are still there after the app or the
  computer restarts. The hub keeps uploads beside its other data for 30 days,
  not in the system's temp folder.
- **Workspacer's own background Claude runs no longer delete old
  conversations.** Claude Code removes conversations older than 30 days (or your
  `cleanupPeriodDays`) whenever it starts, so naming a session, checking usage or
  testing a provider could remove them too. Sessions you start still follow your setting.
- Changes left open in the desktop app follows commits, pushes and newly
  changed files from elsewhere, such as the phone or an agent.
- Discarding or staging a file with `[`, `]`, `*` or `?` in its name no longer
  touches other files its name fits as a pattern. A new file `a[1].txt` took
  `a1.txt` with it.
- A session in a worktree can open a pull request on GitHub Enterprise.
  Worktrees now follow their project's Git provider and remote settings, on
  every Git service. On Windows, a project's own folder follows them too.
- Keys no longer answer, type or send in a chat you can't see: one behind Usage, a diagnosis, the question before closing, or the background tasks or browser of a narrow window. Escape now closes a diagnosis and those background tasks.
- Images in a linked machine's chat are read from that machine. Before, the
  same path was looked up on this one, which could show the wrong picture, and
  the link menu could offer to open this machine's file.
- On the new phone page, an answer that came after you left a chat could take
  you off the screen you had moved on to.
- On the new phone page, a tap in a chat acted on every chat opened before it
  too: Stop could interrupt other agents, and Send could send a draft left in
  another chat. A tap now acts only on the chat on the screen.
- **Restore files to before this turn** no longer undoes code that was pulled,
  rebased onto or merged from a remote since the turn began. Only work done in
  the folder goes back, the agent's own pushed commits included. A file whose
  local and pulled changes cannot be told apart stays as it is and is listed,
  and the preview warns when the folder is on another branch by now.
- Agents' `search_project` works without ripgrep installed, says what is wrong
  with a pattern, answers with what it found when it runs out of time, and
  never returns files from `.git`.
- **A hub crash no longer ends its agents in the server download.** It now has
  `wks-shim`, like the desktop packages: agents keep working and the hub picks
  them up when it is back, within 30 minutes. On Windows, run
  `workspacer install-cli` again to get it beside the installed command.
- Settings pages with text fields no longer redraw the desktop window twice a
  second for each field the app has filled in.

### Removed
- The limit on how many queued agents a host runs (`queue.maxAgents`, "session
  slots"). A host now takes work while its measured load allows, starting
  queued agents at least ten seconds apart so each one's load shows before the
  next. "Best fit" picks the host with the most free CPU and memory instead of
  the most free slots. A new limit, sustained CPU use (`queue.maxCpuUsage`,
  90%), covers macOS and Windows, which report no pressure. A config file that
  still has `maxAgents` loads; the value is ignored. The limit on scripts
  running at once stays.
- The "Make a workspacer plugin" starter is hidden in the Library until plugins
  work in the native app. A copy you edited stays.
- The Fly.io deployment (`deploy/fly`: images, runbooks, the upgrade and
  verification scripts) and the hub's Fly self-stop for `machine.stop`.
  Worker nodes in a nodes file can still be woken through the Fly Machines API.
- The Status sidebar view and the setting to choose between it and Triage: there
  is one list now. On the first start, sessions idle for more than a week can be
  moved to Done in one click.

### Security
- A phone paired with Triage can no longer message agents that run without
  asking for permission, Juno included: the hub refuses and the phone says why.
  Such an agent would do what the message says unasked, which made Triage as
  strong as full control. This applies to phones already paired, and to sessions
  on linked machines and Nodes. To allow it for one phone, pair it again with
  "Can message agents that don't ask for permission" on (Settings, Remote, or
  `workspacer token pair --drives-full-access`), or with Full control. Nodes need
  this release for a Triage phone to message their sessions.
- The limit on wrong pairing codes no longer trusts the `Fly-Client-IP` header,
  which a client could forge to lock everyone else out of pairing.
- Settings saved by an agent, a plugin or a paired device can no longer change a
  project's setup commands (`projects.<path>.worktreeSetup`), what an MCP client
  without a token may do (`facade.untokenedAccess`) or the server's heartbeat
  address (`server.heartbeatUrl`), nor erase the program paths and commands that
  were already guarded. The new `gitServers` section, which says where your
  GitLab and Gitea tokens go, is guarded the same way.

## [0.171.0] - 2026-12-08

### Added
- ACP agents: list any agent that speaks the Agent Client Protocol under
  `acp.agents` in the hub's `config.yaml` (`id`, `name`, `command`, `args`,
  `env`) and start it from New Agent, `launch.spawn` (`provider: "acp"`,
  `acpAgent`) or the MCP `spawn_agent` tool. Each agent gets approvals, plans,
  tool cards, model and mode choices, stop and resume, and Workspacer's tools
  when it accepts HTTP MCP servers. Commands run as argv, never through a
  shell, and only the hub owner can change `acp` (a bus `config.save` drops
  it). Only the hub owner reads `env` values: `config.get` and `get_config`
  show anyone else each key as `<redacted>`, and saving that placeholder back
  keeps the stored value. An agent that does not start its session within
  45 seconds is stopped with an error that shows its last output; a resume
  that loads the history is stopped only after 2 minutes with nothing from
  the agent. In the native app an ACP agent starts in "Ask to approve". See
  `docs/acp-agents.md`.
- Review can open a pull request for the branch you are on. "Create pull
  request" appears when the branch has commits its base lacks, with a title
  and description drafted from those commits, the base (the repository's
  default branch unless you change it) and a draft switch; "Open pull
  request #N" appears instead when one is already open. If the remote lacks
  your commits, exactly that branch is pushed first (never forced), and the
  pull request is opened on GitHub or Azure DevOps as the user signed in to
  `gh` / `az` on the hub's machine, then linked to the selected session.
  The hub refuses a detached HEAD, the default branch and a branch with
  nothing to propose before pushing anything. Agents can do the same with
  the new `create_pull_request` MCP tool, which links the pull request to
  their own session. New bus methods: `pr.draft` and `pr.create` (operator
  scope). Calling it again for a branch that already has an open pull
  request pushes any new commits. Pushes use only the credential helpers
  from your global and system git config (such as `gh auth setup-git` or
  Git Credential Manager), never one named in the repository's own config,
  and none at all when the repository's own config changes how git connects
  or handles credentials (`http.*`, `url.*`, `remote.<name>.proxy`,
  `credential.*` other than helpers, `push.recurseSubmodules`, or an
  include): the push then runs without saved credentials, and if it fails to
  sign in the error names the setting to remove. That includes a
  repository-local `credential.useHttpPath`, common with Azure DevOps; move
  it to your global config to keep using the saved credential. Review refuses to open the pull request if
  another branch was checked out after the form was filled in.
- The New session form has an "Isolated worktree" switch for projects that
  are git repositories: the agent works on a branch of its own in a separate
  folder, leaving the project folder as it is. The choice is remembered per
  project, and the notice after launch names the branch, or says why the
  agent runs in the project folder instead.
- Phones and browsers pair with a single-use pairing link that works for ten
  minutes (Settings → Remote, or `workspacer token pair --scope triage --url
  https://<node>`). The code travels in the link's `#` fragment, so it never
  reaches a server, proxy or log. Opening it gives the phone its own device
  session, held in an HttpOnly cookie that no page script can read. A session
  lasts 30 days from last use. Each one is listed under Settings → Remote →
  Paired devices and in `workspacer token list`, and can be revoked there or
  with `workspacer token revoke <id>`.
- `workspacer serve --tls-cert <pem> --tls-key <pem>` (or `remote.tlsCert` and
  `remote.tlsKey` in `config.yaml`) serves the hub over HTTPS and WSS and
  prints the certificate's SHA-256 fingerprint. The same port still answers
  plain HTTP from this machine, so the TUI and plugins are unaffected.
- Settings → Remote says whether the share path is encrypted.
- Turn checkpoints, for every provider. When an agent's turn starts and when
  it ends, Workspacer snapshots the session's git work tree into refs under
  `refs/workspacer/checkpoints/`, without touching your index, HEAD, branch
  or stash. Under each turn that changed files the chat shows "Changes in
  this turn · N files +a −d", which opens the turn's files and diff. For
  providers without a rewind of their own, "Restore files to before this
  turn" previews what would change, warns when files were edited again
  later, applies only if nothing changed since the preview, and can be
  undone (Undo previews too, and asks first when files changed since the
  restore). Ignored files, submodules and anything outside the repository
  are never touched: a file that was ignored before the turn is neither
  shown as added nor deleted, even if the turn edits `.gitignore`. A folder
  with more ignored files than `maxFiles` (an in-tree build's object files)
  is still recorded; a restore there checks every file it would delete
  against the ignore rules in force when the snapshot was taken (its
  `.gitignore` files, `.git/info/exclude`, your global excludes file) and
  keeps the ignored ones, deleting nothing when those rules cannot be
  read. No git
  hook runs during a capture or restore; clean and smudge filters (Git LFS)
  do. When two sessions work in the same folder at once, each turn also
  holds the other session's changes. Settings live under
  `sessions.checkpoints` (`enabled`, `maxPerSession`, `maxFiles`,
  `maxMegabytes`, `timeoutSeconds`); a turn over the size or time budget, in
  a folder that is not a git work tree, or during a merge or rebase is not
  recorded, and a notice says so when that keeps happening. Hiding or
  forgetting a session trims or drops its refs. New bus
  methods: `sessions.checkpoints`, `sessions.turnDiff` and
  `sessions.restoreCheckpoint`.
- Settings → Remote → Phone notifications lists the phones subscribed to
  notifications with their push service, access level, last delivery and the
  reason deliveries fail, and sends a test notification to one of them.
- Workspacer updates itself on macOS and Linux. An archive installed with
  `./install.sh`, an AppImage, or a `Workspacer.app` in a folder you can write
  gets Install and restart under Settings → About: the update is checked
  against the release's SHA-256 (and, for a `.dmg`, with `codesign`), staged
  beside the install, and swapped in when the app closes. The replaced
  version is kept for 14 days. If the new one fails to start it is rolled
  back automatically, and About offers Roll back by hand; a rollback does not
  undo data or config upgrades, and is refused when the session database is
  already in a newer format. A copy installed by a package manager is never
  replaced; About shows its update command (`yay -Syu workspacer-bin` for the
  AUR package). An interrupted update is finished or undone at the next
  start.
- Agents keep running while Workspacer updates or restarts, on Linux, macOS
  and Windows, for every provider (Claude, Codex, OpenCode, Antigravity, Pi,
  Copilot, and terminal agents). Each agent runs under a small `wks-shim`
  process instead of directly under the app. Installing an update leaves
  running agents alone, and a crash of the app no longer kills them: the next
  start reconnects and restores each session, including an approval a Claude
  session was waiting on. Quitting still stops agents, as before;
  `WORKSPACER_AGENT_SHIM=detach` keeps them running across any quit, and
  `WORKSPACER_AGENT_SHIM=0` turns shims off. A shim that no app reconnects to
  stops its agent after 30 minutes (`WORKSPACER_SHIM_ORPHAN_SECS`).
- Downloads for Intel Macs (`Workspacer-<version>-macos-x64.dmg`) and Linux
  arm64 (`workspacer-<version>-linux-arm64.tar.gz`), and a `.sha256` beside
  the Windows installer as the other downloads already had.
- A Linux AppImage for x64 and arm64
  (`Workspacer-<version>-linux-x64.AppImage`,
  `Workspacer-<version>-linux-arm64.AppImage`, each with a `.sha256`), made
  from the same archive as the `.tar.gz`. It needs no `libfuse2`, so it runs
  as is on Arch-based and other FUSE 3 desktops, and started without
  arguments it owns its local engine like the installed launcher.
- An AUR package, `workspacer-bin`, for Arch Linux. Publishing a stable
  release updates it automatically once the `AUR_SSH_PRIVATE_KEY` repository
  secret is set; `scripts/aur-update.py` fills the PKGBUILD by hand.
- macOS releases can be signed with a Developer ID certificate, notarized and
  stapled, so they open without the `xattr` step. This runs on stable tags
  once the Apple signing and notary secrets are added
  (`docs/macos-notarization.md`); until then, and for nightlies, the `.dmg`
  is signed ad hoc as before.
- Starting Workspacer while it is already running brings the open window
  forward instead of failing on the session database.
- An agent's `notify` call, and a job that is proposed or fails, now shows as
  a notice in the window, and as an OS notification when the window is in the
  background. Silent and in-app-only notices stay in the window.
- Settings → About offers "Import from the Electron app" on a machine that has
  the Electron app's data. "Import at next start" replaces this app's sessions
  and settings with the Electron app's at the next launch, after moving the
  current ones to a backup folder beside the data.
- The Electron import also carries usage history, so History and Usage keep
  what was recorded before the switch.
- Keep-warm (`claude.keepWarm`) and automatic cleanup of build artifacts in
  stopped agent worktrees (`agents.artifactCleanup`) now run in the native app
  and under `workspacer serve`. Both were Electron main-process features until
  now. Keep-warm stays off unless enabled; cleanup is on by default, and on
  Windows it reports what it would skip and removes nothing.
- The native app lists sessions on linked machines (hub federation peers)
  beside this machine's, each labelled with its machine. A filter above the
  list shows all hosts, this machine, or one linked machine. A machine that
  goes offline keeps its sessions in the list, greyed and marked Unreachable.
  Opening one shows its conversation, and replies, approvals, interrupt and
  stop go to that machine. Its files, terminal, Review, attachments and
  archive stay on that machine and are turned off here, with a tooltip.
- Settings → Remote → Linked machines lists the hub's peers with their link
  state, and adds (name, address, token file) or removes one. Changes apply
  without a restart. The token stays in a file in the config folder; the
  editor names the file and never shows its contents, and refuses the hub's
  own files there (its pairing token, trust list and stores). Only the hub's
  own owner can change peers.

### Changed
- On Windows the update helper now checks the downloaded installer's
  signature before running it: a signed build installs only an installer
  validly signed by the same publisher (same subject, issued by the same
  organization), and reports the update as failed otherwise. A build with no
  signature records that no check was made; a build whose own signature is
  not valid installs nothing.
- On macOS and Linux, choosing Keep editing while closing for an update
  withdraws it instead of installing it at the next quit.
- A new pairing link defaults to triage access, the lowest level that can
  approve and reply from a phone. Full control asks for confirmation and shows
  a warning first. Links created before this release keep their access level.
  Triage's description no longer says it can answer an agent's questions:
  answering a multiple-choice question has always needed full control.
- The phone and browser clients and the TUI no longer put a credential in a
  URL. The phone and browser clients authenticate the bus with their session
  cookie, and the TUI sends an `Authorization` header. Old `?token=` links
  still work by default: they are redirected to a clean URL, given a session
  cookie, and logged as a warning that never includes the token. Set
  `remote.legacyTokenLinks: reject` to refuse them. Plugin webviews and
  sidecars still carry their own plugin token in a URL, and the agents' MCP
  facade still accepts `?t=` on loopback; `docs/remote-sharing-security.md` §5
  lists these.
- `workspacer serve` no longer prints the host token in a URL. Its Mobile and
  Remote lines are the bare page addresses, followed by two single-use
  full-control pairing links (`/m#pair=…`, `/remote#pair=…`) that each work
  once within ten minutes. The JSON banner's `mobileUrl` and `remoteUrl` are
  those links, and it adds `mobilePageUrl`, `remotePageUrl` and
  `pairingExpires`. The host token itself is still printed on its own line.
- A phone added to the Home Screen keeps its own sign-in, separate from the
  browser. The `/m` and `/m-next` pairing screens say to paste a fresh link
  there, and Settings → Remote says so too. An expired pairing link disappears
  from Settings → Remote when it expires.
- `workspacer serve` and the low-level `wks-hub` refuse to listen on a
  non-loopback address over plain HTTP unless you pass
  `--allow-insecure-remote`. Addresses in `100.64.0.0/10` (the CGNAT range,
  which includes every Tailscale address), Tailscale's IPv6 range and
  `tailscale serve` (which fronts a loopback hub) are unaffected. The Fly
  deployments pass the flag, because they are reached only through the Fly
  proxy or WireGuard.
- `/auth/pair` refuses a client's pairing attempts after ten failures in a
  minute, counted per client address, with a ceiling of 200 failures a
  minute for all clients together. Behind Tailscale Serve, or behind a remote
  TLS proxy when `serve` runs with `--allow-insecure-remote` (as on Fly), the
  client address is the one the proxy forwards (`Fly-Client-IP`, else the
  last `X-Forwarded-For` hop). An IPv6 client counts as its /64.
- A browser's session cookie is accepted only from a page of exactly this
  hub's origin, scheme included: on HTTPS, an `http://` page of the same host
  and port is refused.
- The `remote` config section can be changed only on the host. A `config.save`
  sent over the bus drops it.
- The Windows app is named "Workspacer Native" instead of "Workspacer Native
  Rust Preview". Installing over a preview upgrades it in place and leaves one
  entry in Windows Settings → Apps.
- The app's data folder is renamed from `Workspacer Native Rust Preview` to
  `Workspacer Native` on every platform. It is moved on first launch; if the
  new folder already holds data or the old one is in use, nothing is moved and
  the app keeps using the folder it had. Names, archives and bookmarks saved
  on this device are kept.
- On macOS and Linux, the update card's Download button fetches this
  platform's package directly. Installing an update from inside the app is
  still Windows-only.
- On Linux, launched from the desktop menu, the app uses your login shell's
  PATH, so `claude`, `codex`, `node` and `git` resolve as they do in a
  terminal. Set `WKS_NATIVE_KEEP_PATH` to keep the session's PATH.
- A first launch uses ports 7895 (hub) and 7897 (agent tools) when they are
  free, the ports the Electron app used, so Tailscale sharing and paired
  devices set up there keep working. If one is busy the app uses another port
  for that run and tries the preferred one again next time.
- Windows release installers are code signed when signing is configured for
  the release; nightlies remain unsigned.
- Agents can no longer open the Workspacer Guide or a plugin pane (the
  `open_guide` and `open_plugin` tools are gone, as those panes do not exist
  in the native app). The descriptions of `open_pane`, `open_browser`,
  `run_ui_action` and `notify` now describe what the native app does.

### Removed
- Limit-aware routing and per-directory model ceilings are gone. A spawn
  launches exactly the provider and model it names, or the provider's
  configured default, whoever starts it: New Agent, `spawn_agent`, a Fleet
  workflow step, a job or a paired worker. The hub no longer reads
  `routing.yaml`, writes `routing-decisions.jsonl` or reads a `routing:` block
  in `config.yaml`. The `routing.select`, `routing.preview`,
  `routing.preferences.*` and `fleet.selectDispatchModel` bus methods answer
  that they are retired, and the MCP `select_model`, `routing_preview`,
  `routing_preferences_*` and `select_dispatch_model` tools are gone.
  A workflow step without an explicit model launches the provider default.
  New Agent loses its "Auto (routing)" model choice, the Usage window its
  "Routing mode" row, and Settings its routing toggles. Usage reports and
  pacing are unchanged.
- The Electron app and its full web client (`/app`) are deleted from the
  repository. Browsers use `/remote` and phones `/m`, both built into the hub.
  `workspacer serve` no longer serves `/app` or accepts `--webapp-dir` (nor
  reads `WORKSPACER_WEBAPP_DIR`), and the standalone server bundle no longer
  carries a `web/` folder. An installed Electron 0.170.0 keeps working on its
  own, and the native app still imports its data.

### Fixed
- Antigravity now runs on the shared ACP client. Stopping a turn also cancels
  an approval it was waiting on. Error messages name Antigravity. An agent that
  exits mid-turn shows an error, with its last stderr output when there is any.
  The launch's model and access mode are compared with what the agent reports
  at start, and changed only when they differ. Model and thinking-level
  switches, resume and the protocol version are handled as before.
- An ACP session (Antigravity or a configured agent) switched to "Ask to
  approve" keeps asking after Workspacer restarts and picks the agent up
  again; before, it could go back to approving everything if it had been
  launched with full access. "Ask" chosen while the agent is still switching
  to its launch mode now reaches the agent too. When the record of the
  approval handling is missing or unreadable, a reattached session approves
  nothing on its own instead of returning to the launch's full access, and
  says so: it asks before each tool call, or names the agent's own
  full-access mode when the agent is in one. The record is now readable by your user only, written to disk
  before it replaces the old one, and a record cut short keeps its session
  id, so a resume still works.
- An Antigravity resume that replays a long history is no longer stopped
  after 45 seconds: a load is stopped only when the agent sends nothing for
  2 minutes.
- Approving an ACP permission request picks the agent's one-time option
  only. An agent that offers none is answered "cancelled" with a notice, not
  with an "always allow" option or whichever option came first.
- Push in Review publishes the branch under its own name. A branch made
  from `origin/main` (which tracks main) is pushed as itself instead of onto
  main, and an upstream that names another branch is never pushed to. After
  the push the branch tracks its own copy on the remote ("Pushed. Now
  tracking origin/<branch>."), so Review stops counting it against main.
  The remote is the branch's push remote, then `remote.pushDefault`, then
  its upstream's remote, then `origin`, then the only remote; a detached
  HEAD is refused with a clear message. The push always runs the standard
  `git-receive-pack`, so a `remote.<name>.receivepack` command in the
  repository's config is not run, and never pushes submodules, whatever
  `push.recurseSubmodules` says.
- Push in Review works again on HTTPS remotes that sign in through a
  credential helper (`gh auth setup-git`, Git Credential Manager): the hub
  uses only the helpers from your global and system git config, never one
  the repository's own config names, and none when the repository's own
  config changes how git connects or handles credentials (`http.*`,
  `url.*`, `remote.<name>.proxy`, `credential.*` other than helpers such as
  a repository-local `credential.useHttpPath`, `push.recurseSubmodules`, or
  an include), since those could send the credential to another server.
  The sign-in error then names the setting. A push that has no credential
  fails at once instead of waiting on a prompt or a sign-in window.
- Phone notifications are delivered more reliably. The hub keeps a
  needs-you notification for an offline phone for 6 hours (landed and ended
  1 hour, still-running 15 minutes, a test 10 minutes; it was 60 seconds),
  sends needs-you and tests at high urgency, tries a busy or failing push
  service up to four times in all, retrying after 2 s, 8 s and 30 s (or
  longer when the service asks with `Retry-After`), and removes a device
  only when the push service says it is gone, or after it refuses five times
  in a row. A queued retry of "needs
  you" is dropped once the session has moved on, so it never lands after the
  "landed". A new approval or question while a session is still waiting now
  notifies; questions show "+N more", and MCP servers that ask for input are
  named. Run times count from the start of the run, not from the last
  approval. Previews mask more credential shapes (assignments, JSON keys,
  API-key headers, bearer tokens, cookies, URL passwords, passphrases,
  `--password`/`--token`, `mysql -p…`, `sshpass -p`, `curl -u`/`-su`,
  `docker login -p`, `redis-cli -a`, `htpasswd -b`, `"password" => …`), and
  labels and previews drop bidi and invisible format characters before the
  masking runs, so they cannot hide a credential name from it. A phone's test
  can only reach a device stored under its own pairing. Not yet verified on
  a real device.
- The phone clients always show a notification for a push, keep "needs you"
  on screen, never let an older notification replace a newer one, subscribe
  again when the browser changes the subscription or the hub's key changed,
  and get each notification once when both `/m` and `/m-next` have
  notifications on. Tapping an `/m` notification no longer focuses an
  `/m-next` window. "Send me a test notification" tests that phone and shows
  the push service's reason when it fails.
- The update check reads the new version from any platform's package, so a
  nightly that lacks the Windows installer or this platform's package still
  reports that an update exists.
- An Electron import that fails while replacing existing data puts that data
  back instead of leaving the app with a partial store.
- `/app` on the native app's hub explains that the full web client is not
  installed and where to get it, instead of answering with a bare 404. It is
  served when `WORKSPACER_WEBAPP_DIR` or a `web` folder beside the binary holds
  a built web client.
- An installed Electron 0.170.0 no longer reports an update error after newer
  releases are published, and the last Electron nightly updates itself to
  0.170.0.

## [0.170.1] - 2026-11-13

### Changed
- Releases ship only Workspacer Native (Windows installer, Apple Silicon
  `.dmg`, Linux archive) and the standalone server and claudemon bundles. The
  Electron app is deprecated: v0.170.0 was its final release, and its
  installers stay on that release. An Electron install stays on 0.170.0 and
  shows where to get the native app.

## [0.170.0] - 2026-11-13

Workspacer is now a native app on Windows, macOS and Linux. This is the
final release of the Electron desktop app: it still installs and updates to
this version, then receives no further updates. Download Workspacer for your
platform from this release instead. On first launch the native app imports
the Electron app's settings, session list, jobs and library; the Electron
app's own data is left untouched.

### Added
- Native downloads for every desktop platform: a Windows x64 installer
  (`Workspacer-Setup-<version>-x64.exe`), an Apple Silicon `.dmg`
  (`Workspacer-<version>-macos-arm64.dmg`, ad-hoc signed; clear the quarantine
  flag once with `xattr -cr /Applications/Workspacer.app`) and a Linux x64
  archive (`workspacer-<version>-linux-x64.tar.gz`, per-user `./install.sh`).
  Opened from Finder, the macOS app starts its local engine and uses your
  login shell's PATH to find agent CLIs, Node and Git.
- The Electron app shows that it has moved to the native app and links to the
  download.
- A new native install imports the Electron app's `config.yaml`, profiles,
  library, jobs, hub state and session database on first launch, from a
  consistent snapshot even while the Electron app is still running. An
  existing native install can import over its own data with
  `wks-native --local --import-electron`, which first moves that data to a
  `…before-electron-import-<time>` backup beside it.
- Native Windows x64 installer, separate from the Electron app. The Start
  menu shortcut launches the Rust/GPUI interface with its embedded local
  engine, shared Rust backend and C++ runtime. The installer is unsigned and
  updates in place from Settings → About; agent CLIs and Git remain separate
  prerequisites. Uninstall preserves sessions and shared settings.
- Native client themes, project and settings views, keyboard navigation, and
  live session creation for Claude and Codex against local or existing hubs.
- Native and headless hosts stop Claude and Codex sessions that sit idle at
  their prompt for `sessions.idleShutdownMinutes` (default 30, `0` turns it
  off). The session stays on the sidebar as Paused, and the next message to
  it from any client, the queue, a child agent or a job resumes the same
  conversation.

### Improved
- Native sidebar nests spawned agents and grandchildren beneath their parent,
  includes Codex/Claude native agents with conversation previews, and supports
  resizing with a wider default and saved width.
- Native chat keeps compact child-agent cards beneath their dispatch, with
  distinct icons for Workspacer children and Claude/Codex native subagents,
  reported activity and usage, elapsed time, and parent-scoped transcript previews.
- Native new-session flow uses live Codex model labels and default metadata,
  retains exact launch IDs, and exposes model discovery failures.
- Native Workspacer spawn-agent receipts offer direct child-session navigation;
  ordinary Claude and Codex launches retain the shared collaboration skill.
- Native chat has floating controls, syntax-highlighted tool cards, stable
  reading positions across updates, and persisted turn durations.
- Native chat typography and file previews use bundled fonts and updated controls.
- Bounded concurrent backend requests reduce stalls during slower operations.
- Completed the shared Rust backend cutover and retired the legacy Go implementation,
  preserving contract fixtures and an explicit historical reference checkout.

### Fixed
- Stopping a Claude stream session now also stops the MCP servers and
  background shells its CLI started, instead of leaving them running.
- A resumed session keeps the context window, effort and access it was
  launched with when the resuming client does not name them.
- Windows native background provider, model-query, Git and plugin commands no
  longer create extra console windows.
- Standalone native Claude sessions discover their own subagent artifacts and
  retain child metadata without changing the parent's approvals or busy state.
  Detached children remain active after the parent's turn ends; transcript reads
  stay confined to known children and their parent's artifact directory.
- Native live chat and History preserve raw Codex patches, deleted-file diffs,
  namespaced edit/write tools, command errors and empty failed results.
- MCP tool catalogs include the cache metadata required by modern clients,
  preventing Claude Code from rejecting all Workspacer tools after connecting.
- Context-window recognition for Claude Opus 5.5's default 1M window.
- Web clients publish plugin actions and UI events through the broker correctly.

## [0.169.0] - 2026-09-26

### Added
- Automatic cleanup of recognized, Git-ignored build and dependency folders in
  stopped agent worktrees, with a one-hour cooldown and configurable policy.
  Source edits, branches, live sessions and shared dependency targets are kept.
- Agent startup and history-write timing logs, plus repeatable performance and
  artifact-cleanup commands for diagnosis and manual reclamation.

### Improved
- Batched fleet/history updates, compact background IPC snapshots, focused
  attention subscriptions and incremental transcript indexes reduce work when
  many agents stream or conversations grow long.
- Worktree launches reuse dependency discovery; concurrent model-catalog probes
  share results and have bounded timeouts. Transcript polling advances sessions
  fairly and avoids repeatedly scanning inactive subagent files.
- Large fleets reuse compacted tool and file-change payloads across updates,
  avoiding repeated serialization when many agents are active.

### Fixed
- Dropped lifecycle events now trigger state recovery on desktop and headless
  hosts, preventing exited agents from remaining visibly live after overload.
- Shared history polling avoids duplicate reads, and stale fetches or queued
  updates cannot overwrite newer session endings and task edits.
- Worktree cleanup and provider admission share a maintenance lock so cleanup
  cannot race an agent starting in the same working tree.
- Concurrent agents can start in the same linked worktree without rejecting
  each other's launches; cleanup remains blocked until registration completes.
- Background snapshot caches keep tool and file-change results separate across
  agents and remote hubs.

## [0.168.0] - 2026-09-17

### Fixed
- Restored **Full access — skip all permission prompts** under Settings → Fleet
  Manager. The saved preference now bypasses provider command and file-change
  approvals for new manager and worker launches on desktop and headless hosts.
- Fleet workers follow recorded manager lineage, including nested children, while
  unrelated agents keep their own permission choices. Existing sessions need a
  restart to enable bypass; a running manager's next dispatch reads the current
  setting. Turning it off stops forcing bypass and preserves per-session choices.
- Spawn results and session permission indicators report the effective Fleet
  permission mode. Workspacer and plugin tool access remains automatic; the
  restored setting does not reintroduce token grants.

## [0.167.0] - 2026-09-16

### Added
- Ordinary agents can spawn direct children and receive their progress, completion,
  and blocker updates. Project skills guide child spawning and atomic project-brief
  maintenance while Fleet Managers retain their task and workflow lifecycle.
- The chat slash picker now offers `spawn-agent` and `project-brief` for ordinary
  Codex, Claude Code, GitHub Copilot, and OpenCode sessions, including remote chats.
  Selecting a skill inserts its instructions into an editable draft.

### Changed
- Redesigned New Agent with a provider-logo sidebar, a compact form for checkout,
  name, model, effort, permissions, mode, and context, and a launch-summary footer.
  The layout adapts to narrow screens and keeps extra options under Advanced.
- Simplified the launch sidebar to a compact runtime indicator with expandable
  diagnostics and a refresh action for runtime, provider, and folder checks.
- Authenticated agent sessions receive Workspacer tools and enabled plugin tools
  without per-session grant selection. Provider-native permission modes remain
  configurable; lifecycle-bound identities preserve parent routing and provenance.

### Fixed
- Kept ordinary-agent collaboration skills out of Fleet Manager discovery.
- Hardened facade readiness and identity cleanup during agent launch and shutdown,
  and aligned collaboration behavior and tests across desktop and headless hosts.

## [0.166.0] - 2026-09-15

### Removed
- Removed the Intent workspace preview and its board, tracker synchronization, and
  execution lifecycle. Existing Intent data is left untouched; Fleet inbox
  requests, tracked tasks, workflows, and task references remain available.

## [0.165.0] - 2026-09-08

### Added
- **Optional Headroom routing for local Claude Code and Codex sessions.** Install
  Headroom from Plugins → Browse examples, run your own proxy, and select it under
  Launch integration in Spawn agent. The choice persists on restart/resume;
  unavailable integrations stop launch with an error. The versioned plugin
  contribution supplies child-local environment and arguments through existing
  Claude and Codex drivers, including Windows. Setup and supported routing
  configurations are documented; selecting None keeps ordinary launches.
- **Fleet brings the manager, workers and their conversations into one view.**
  A worker timeline shows current activity and needs-attention states. Open a
  worker's chat from its card, then return to Fleet without losing the chat or
  draft. Manager-first chat, retained viewers, send feedback and guarded
  termination actions make it easier to follow a coordinated task.
- **Recent agents keeps local dispatch history and explicit task stages.**
  Reopen a previous agent, inspect its reported outcome, or start an explicitly
  linked implementation, review or retry. Task relationships come from recorded
  dispatch provenance; unrelated launches are not guessed into the same task.
- **Review a local Fleet worker's changed files inside its result.** Retained
  diff snapshots remain available after the worker stops. The diff reader is
  restricted to the local desktop host; remote and headless clients report the
  unsupported operation rather than reading a different machine's files.
- **Agents can present sandboxed HTML response cards in chat.** Cards support
  interactive views with guarded host actions, alongside the existing structured
  cards. The bundled response-card guidance and discovery checks cover this
  format; rendering a card does not grant it unrestricted host access.
- **Agent status summaries are configurable and requested on demand.** Choose
  the summary provider and model in Settings, or disable summaries. Claude,
  Pi and Copilot have adapters that disable model tools; Codex and OpenCode
  summaries remain unavailable. A request uses a bounded excerpt of visible
  conversation and progress, with no fallback to a different provider. Summaries
  are interpretations of that excerpt, not verified completion or canonical
  worker status. Headless hosts without the desktop summary service report
  unavailable.
- **Define Fleet task workflows in desktop Settings.** Clone a starter, arrange
  bounded steps, choose dispatch templates and set a default or project override.
  New tasks pin the selected revision and template contracts, so later edits do
  not change a task already underway. Required reviews and explicit no-review
  policies remain visible, and failed or blocked steps return control to the
  manager or user. This is a desktop-owned workflow runtime; headless and peer
  execution of configured workflows is unavailable.
- **Edit model routing preferences with a preview before saving.** Settings and
  the host-authorized MCP tools expose validated preferences, conflict recovery
  and reset. Saved preferences reach routing decisions while preserving host
  model classifications and permission ceilings. Scoped and peer credentials
  cannot use the editor's host authority. First-task help links the workflow
  and routing settings.
- **The website has an enterprise pilot page and shared enquiry forms.** The
  page describes desktop workflow coordination and provider access, with shared
  Formspree submission feedback and an ordinary form fallback.

- **The Inspector's Usage tab now shows the account allowance a session spends
  from.** The paced provider windows that Overview draws per account are now on
  the session surface too — the same 5-hour, 7-day and monthly readings, the
  same expected-usage tick, the same *above pace* wording and colour, following
  the same Usage schedule. They sit under their own **Account allowance**
  heading, apart from this session's context window, tokens and cost, because
  they are not this session's spending: they are the plan limit every session on
  that login shares. Which login is decided by the session's own identity, and
  when that is not decidable the tab says so rather than showing a plausible
  stranger's numbers: a machine with two Claude logins and a session that names
  neither reads "2 claude accounts are reported here", a session running on a
  peer hub says the reading covers this machine only, and a window whose reset
  has already passed is dropped instead of drawn. No extra polling — the block
  reads the report Overview already fetches once a minute, only while the Usage
  tab is open. Against a server too old to report usage, the tab is exactly what
  it was.

- **Overview's weekly usage pacing can follow a five-day working week.**
  Settings → Session now has a **Usage schedule** with two answers: *Work week
  (Mon–Fri)* and *Every day (7 days)*. On the work week, the expected-usage tick
  on a 7-day card climbs Monday to Friday and stays exactly where it is across
  Saturday and Sunday, in the hub machine's own timezone — so a week's allowance
  spent over five working days reads as on plan rather than 40% over it, and
  Sunday afternoon no longer suggests you are behind. Weekend work still counts:
  only the expectation pauses, never the observed figure. *Every day* is the
  calendar shape the cards shipped with. Leaving the setting untouched changes
  nothing at all, including for anyone who has hand-set a curve in the hub's
  `routing.yaml`, which keeps answering until a choice is made here. A window
  whose elapsed part is entirely weekend shows no pace verdict rather than a
  fabricated one, because there is no weekday progress yet to compare against.
  The 5-hour and monthly cards are untouched by the setting either way, and
  neither is any routing decision: the schedule is read only when the usage
  report is projected, never when a model is chosen. The choice is stored by
  the hub, so it survives a restart and applies to the desktop, the web client
  and the phone alike; changing it re-reads the visible cards immediately. Only
  a host-authority client may change it — a phone or a scoped pairing token can
  see which schedule is in force but not switch it. A server whose hub predates
  the setting shows the control dimmed with the reason, rather than a default
  nobody chose.

### Fixed
- **Overview hides profiles without usable allowance readings.** Real 0%
  readings remain visible even when pace is unknown.
- **Concurrent brief and configuration writes retry transient Windows lock
  contention** without bypassing the exclusive lock.
- **First-task launch preserves the task and folder when setup fails.** Runtime
  readiness, accessible-folder validation, retry guidance and startup notices
  explain the next step. Direct local tasks can remain available when only
  Fleet services are degraded. Readiness checks do not restart services and do
  not claim that a detected provider is authenticated or that a task succeeded.
- **Dispatch templates now use the allocated worktree's folder.** Rendering
  happens after allocation, and optional history provenance no longer prevents
  an otherwise valid launch.
- **Codex session ownership and cleanup follow the active generation.**
  Transactional ownership and bounded lifecycle evidence reduce stale-driver
  races and keep process-group cleanup tied to the owned generation. The
  inspector also uses authoritative subagent model metadata when available.

### Changed
- **Ordinary New Agent creation no longer includes a first-message field.**
  Create the agent and write in its chat; explicit task and history dispatch
  flows retain their task input.
- **The session daemon now dispatches through an internal execution-engine
  registry.** Production still uses only `claudemon-v1`; the replay engine is
  compiled only for tests. Versioned leases and additive snapshot metadata
  preserve the native execution lineage across compatible restarts. This first
  slice adds no user-selectable engine, third-party plugin execution, durable
  event replay or live migration.
- **Spending faster than your allowance refills now looks like a problem, not
  an achievement.** A usage window over its expected curve was labelled *ahead*
  in the amber needs-you colour, so a 7-day window at 89% with two days left
  read as encouraging news. Ahead of schedule is good; ahead of your allowance
  is the opposite. That state is now labelled **above pace** and drawn in the
  error colour, on the word and on the consumed bar together — they come from
  one presentation mapper, so they cannot disagree. On pace, under, and a
  window with no readable pace stay neutral, because a meter that colours every
  reading is a meter nobody reads. The comparison itself is untouched: the same
  inclusive ±2 percentage-point band, compared before rounding, and no routing
  threshold moved.

## [0.164.0] - 2026-09-03

### Fixed
- **The built-in browser pane can now open a local file, and a refused URL says
  so instead of showing an empty rectangle.** Every `open_browser` call on a
  `file://` URL, and every "Open in browser" on a local HTML file, used to
  produce a blank pane with no message at all: the main process refused the
  webview before a page existed, so nothing was left to report a failure. A
  local file is now allowed when it sits under the user's home directory or a
  configured project directory, resolves to a real file rather than a directory
  or a symlink pointing out of those roots, and carries an extension a browser
  can render (html, htm, svg, png, jpg, jpeg, gif, webp, txt, css, js).
  Credential and agent-configuration files are refused whatever they are named.
  Everything else is still refused, including a `file://` URL with a remote
  host, a path outside those roots, and any attempt by a web page to navigate
  the pane onto a local file. A refusal now reaches the pane as a banner
  reading "Blocked:" and the reason. Markdown is routed to the markdown preview
  pane, which can actually render it, rather than to a browser that would only
  offer to download it.

- **A "Credit balance is too low" error from Claude Code now comes with the
  actual fix, not just the raw API text.** On a subscription account this
  message usually means the Claude Code CLI is signed in with stale or wrong
  credentials, not an empty balance, and the fix is to run `claude` in a
  terminal and re-authenticate with `/logout` then `/login`. That guidance
  now shows up everywhere the raw error used to: attached under the chat
  bubble in the session pane with a copyable `claude` command, in a sidebar
  card's tooltip with that card's last line flagged in the error color, in the
  toast a died worker used to raise as a plain "finished" notification, and in
  the wake a Fleet Manager reads when a dispatched worker hits it. The match is
  a case-insensitive search for Claude Code's own wording anywhere in the error
  text, and it only fires on a turn the agent daemon marked as a failure, so an
  ordinary reply that merely mentions the phrase never picks up the advice. The
  advice also names the other possibility: if Claude Code is signed in with an
  API key or console billing rather than a subscription, the balance really is
  empty and the fix is to add credits in the Anthropic Console. The
  notification version is shorter than the rest so that the two slash commands
  fit inside a toast's 180-character body instead of being cut off before them.
- **A failure is now only reported as "out of credits" when the error is
  actually about credits.** With overage disabled on an account, any worker
  that died was labeled out of credits in a Fleet Manager's wake, whatever
  killed it: an expired login, a server overload, a blocked message. That sent
  a manager, and through it the user, down the account billing path for
  problems billing had nothing to do with. The label now needs the error's own
  wording to be about a usage or credit limit, and headless
  `workspacer serve` gets the same treatment and the same re-login advice as
  the desktop app.

## [0.163.0] - 2026-09-02

### Fixed
- **The hub no longer takes five seconds to start, so "the control plane is
  slow to start" stops appearing on every boot.** The routing layer validated
  the matrix's model ids against the live model catalog inside `routing.New`,
  which runs before the hub binds its HTTP listener, and the catalog's Claude
  half is asked over the bus that listener serves and answered by a desktop
  that only connects once `/health` returns. The check could therefore never be
  answered, and it spent the bus client's full five-second readiness window
  failing on every start. It now runs on the routing service's first tick, at
  the first moment it can succeed, and a decision now records whether the
  check had run yet, so a matrix nobody has checked is not read as a clean
  one. Measured on a scratch port with the shipped matrix in place, the hub
  answers `/health` in 0.015s instead of 5.04s.

  Two follow-ups closed the gap that deferring the check opened up. The first
  catalog check now fires five seconds after the routing service starts,
  rather than waiting for the ordinary 30-second matrix-reload tick, so a
  capability's fallover list is not walked against zero catalog findings for
  most of a minute after every boot. A fallover taken in the short window
  before that first check runs now says so in its own reasoning. And a
  catalog retry now forces a fresh probe instead of reading the provider
  catalog's own ten-minute cache, which had made every retry before the cache
  expired a guaranteed no-op.

## [0.162.0] - 2026-09-02

### Added
- **A switch for the boot-time account-usage poll.** The agent daemon reads
  every signed-in Claude account's 5-hour and 7-day limits when it starts, so
  the usage cards are right before anything is running. That is still what
  happens by default, and `usage.pollOnBoot` is now the way to say otherwise:
  turn it off and the daemon polls only accounts that have a live session, so
  an idle machine makes no account-usage requests at all. The setting reaches
  the daemon in its environment at spawn from both places that start one, the
  desktop app and `workspacer serve`, and there is a checkbox for it in
  Settings under Session, beside keep-warm. A daemon started without the
  setting polls on boot, so nothing changes for an install that never touches
  it.
- **The Overview usage cards read the daemon directly when no session is
  running.** They drew their windows only from a live session's status line, so
  a freshly opened app showed nothing at all until the first agent started, no
  matter how good the daemon's own reading was. They now fall back to
  claudemon's usage report, which answers from disk and from the account poll
  with nothing running, refreshed every five minutes. A live status line still
  wins wherever there is one, per window rather than per card. A window the
  report says has already rolled over, or that carries no reset time, is shown
  as not running rather than as an empty meter: the percentage against a
  lapsed window is history, and drawing it would state a false present. The
  web and remote clients keep their previous behaviour, since the daemon is
  reachable only from the machine it runs on.
- **Effort stepping: a routing mode can now trim thinking time instead of
  changing the model.** Until now a mode had one lever — move the role to a
  different capability — which swaps the model out entirely. Between "the
  same model" and "a different model" there is a gentler move, and
  `mode_shifts.<mode>.effort_step` is it: a notch count on the provider's own
  reasoning ladder, applied to the row the answer lands on. Conserve
  ships at `-1`, spend_down at `+1`. It is a count rather than a level name
  because the ladders are not portable — Claude runs low..max, Codex stops at
  xhigh — so one notch down means the same thing on both.

  Where it fires is the point. A provider merely running *ahead* of its
  window curve — past `block_spend_down_at_ratio`, not yet at
  `conserve_at_ratio` — used to block a spend-down and do nothing else. It
  now also trims one notch and leaves the capability exactly where it is:
  being slightly ahead of the curve is a reason to spend a little less, not a
  reason to change which model does the work. The harsher tier shift stays
  where it was, for the band that needs it. That pace-armed trim is
  per-provider by its own rationale: when a fallover lands the answer on a
  different provider, the band is re-read for the provider that will run the
  work, and the trim applies only if that provider is itself running ahead.
  A conserve or spend_down step is not re-derived, because the mode owns the
  whole decision. Under conserve both levers can fire on one answer: a
  `judge` on `codex_only` drops from `frontier_plus` to `deep_reviewer` and
  from `high` to `medium` at once.

  Three rules bound it. A row that declares no `effort:` is not stepped —
  there is no rung to count from, and the answer says so rather than
  inventing a level nobody wrote. `effort_step_capabilities` limits the step
  to the tiers where reasoning is the expensive part (frontier, frontier_max,
  deep_reviewer, frontier_plus by default), because a scout at `medium` is
  mostly a worse scout rather than a cheaper one. And a per-row `min_effort`
  floor — set to `high` on every review capability in the shipped `mixed` and
  `anthropic_only` profiles, primaries and alternatives alike — is what stops
  a conserving fleet from trimming its own reviewer. A floor written ABOVE
  the row's own `effort:` is a contradiction the loader reports, and it
  disables stepping for that row rather than raising the effort: a floor
  holds an effort down and never lifts one.

  Under spend_down there is one promotion per decision, and the shipped
  reading of that rule is worth stating plainly. The router judges it on
  capability ranks rather than on whether a shift fired, because the ceiling
  runs between the two and routinely takes the promotion straight back: a
  spend_down implementer is moved from `frontier` to `frontier_max` and the
  shipped `default` ceiling clamps it back to `frontier` in the same decision.
  Nothing was promoted there, so nothing is held back, and the effort steps one
  rung ABOVE what the landing row declares. On the shipped `mixed` profile that
  is codex `gpt-5.6-sol` at `xhigh` where the `frontier` row says `high`: the
  same model, thinking longer, which is the gentler half of the promotion the
  ceiling refused. When the tier promotion does survive, the effort is left at
  the tier's own declared value instead. The bounds above are what keep that
  interpretation contained: `effort_step_capabilities` decides which tiers may
  step at all, so nothing outside the four frontier and review tiers is raised
  this way; a `min_effort` floor holds a downward step up; a `min_effort`
  written above the row's own `effort:` disables stepping for that row in
  either direction; and the provider's ladder is a hard stop, so a codex row
  already at `xhigh` stays there.

  The answer carries `effortStep` (from, to, why) whenever a step was armed,
  including when it was armed and then clamped or floored, and the field
  rides the `routing.decision` event and the decision log. `effort_step: 0`
  reproduces the previous answers byte for byte, reasons included.

- **Live provider availability is a fallover trigger.** Every reason the
  router could pass over a candidate was a fact about the routing file — a
  row switched off, a load-time issue, a health reading. One live fact was
  missing: a provider whose CLI runs and reports that it can launch no model
  at all, however healthy its allowance looks. The hub's existing
  per-provider model-catalog probe now also answers that question, and the
  map is injected into the decision rather than fetched inside it, so the
  policy layer stays pure.

  A provider whose CLI ran and listed no launchable model is routed around,
  with the reason naming it. Everything else is unknown and routes exactly as
  it did before, which is what keeps a hub that cannot reach its daemon for
  thirty seconds from declaring every provider dead.

  Three limits are worth stating plainly, because the obvious reading of the
  paragraph above is wider than the feature. It **cannot** tell you a CLI is
  not installed: a missing binary makes claudemon's `list_models` spawn fail,
  claudemon answers 502, and a failed probe reads as unknown rather than as
  unavailable. Unknown fails open, so an uninstalled provider is still offered
  work, and the spawn that fails there is the loud and immediate answer. It can
  never mark `claude` unavailable, because that catalog is assembled from
  alias names and ids seen in transcripts rather than reported by a running
  CLI, so an empty answer there means "I do not know". And it is consulted
  only inside the fallover walk, so a pinned provider, a capability with no
  `alternatives:`, and the provider a mode shift lands on are not checked
  against it.

  A verdict that found models is cached for the catalog TTL. An `unavailable`
  verdict and an unreachable daemon are both re-probed on the next background
  refresh, because a provider somebody has just installed or logged into is
  exactly the one whose verdict has gone stale.

### Changed
- `routing.select`'s answer, the `routing.decision` event, the decision log,
  the MCP `routing` help topic and the `select_model` tool description all
  describe effort stepping and availability. `docs/limit-aware-routing.md`
  gains a section per knob, including the honest limit: an effort step trims
  thinking tokens, not context re-reads, so it degrades gracefully and will
  not rescue a red window — the tier shift is still the tool that bends the
  curve.

### Fixed
- **The Claude usage bar no longer blanks for the first few minutes after you
  start an agent.** The card stayed, the meter emptied, and it filled itself
  back in some minutes later. Two causes, one symptom.

  In the daemon, an account rate-limit reading was treated as authoritative
  for five minutes but refreshed at worst every fifteen. A headless Claude
  session has no percentage of its own, because its wire event carries the
  reset time and leaves the utilization out, so the percentage on its status
  line comes entirely from that account reading, injected on each rebuild.
  Every rebuild landing in the ten-minute hole between "declared stale" and
  "refreshed" went out with no percentage, which is the empty bar. The
  freshness ceiling is now derived from the refresh cadence rather than
  written down beside it, so a reading is never retracted between two of its
  own polls, and a test ties the two constants together. The ceiling is still
  a ceiling: a reading from a poller that has died stops being asserted after
  one refresh cycle plus a minute of grace.

  The poller also booked its next attempt from whether the account was busy at
  the moment it last ran, so an account polled while idle kept a quarter-hour
  appointment even after you started work on it. A root that goes from idle to
  live is now due on the next scheduler tick, which is what makes the meter
  correct within half a minute of starting an agent rather than up to fifteen
  minutes later. Every poll outcome is logged, success and failure alike, with
  the account it was for and when it was observed, so a reading's age is
  something you can now account for instead of guess at.

  On the desktop, the Overview usage card remembered the last reading as one
  whole thing, so a newer status line carrying a reset time and no percentage
  displaced a good percentage, and a live reading older than what was
  remembered was drawn in preference to it. The card now remembers each
  figure separately: a line that does not mention a percentage says nothing
  about it, and the fresher of the two readings wins per field.

## [0.161.0] - 2026-09-01

### Added
- **Limit-aware agent routing.** The hub now reads how much of each
  provider's subscription allowance is actually left and resolves the *kind*
  of work being dispatched into a concrete model and reasoning effort, so
  work moves off a provider whose window is tight instead of draining it.
  Whatever dispatches names a role (`scout`, `implementer`, `reviewer`,
  `judge` and the rest); a matrix resolves the role to a capability and a
  profile resolves the capability to a `(provider, model, effort)`. Nothing
  outside that file names a model, so a vendor rename is one edit. An
  operator-tier agent gets it as the `select_model` tool, which is read-only:
  it answers and starts nothing.

  The matrix is `routing.yaml` in the hub's own state directory, beside
  `jobs.json`. It is written there on first run with its comments intact,
  deep merged over the compiled-in defaults so anything you omit still
  resolves, and re-read on the same 30-second tick jobs use, so a saved edit
  applies with nothing restarted. A file that does not parse leaves the
  running matrix exactly as it was. Three profiles ship: `mixed` (the
  default, and the recommendation whenever both subscriptions exist, because
  it draws two allowances down in parallel and gives review a different model
  family from the implementer), `codex_only` and `anthropic_only`.

  The rule the whole thing rests on: **a usage reading is believed only while
  its reset time is still in the future.** A window that has already reset
  reads as *unknown* rather than as a stale percentage, because one expired
  row is wrong twice over. It makes a provider with a fresh allowance look
  two-thirds spent, and its reset look imminent when it already happened.

  `routing.yaml` also carries per-directory **ceilings**: the most capability
  and the most authority a spawn started in a given tree may be given,
  matched on the resolved path by longest ancestor. Every `agents.spawn` over
  the bus is clamped to it, and the clamp is reported back in the spawn's own
  answer rather than applied silently. The shipped default caps capability at
  `frontier` and leaves authority at `operator`, which is what a `judge`
  dispatch meets first: the role asks for `frontier_plus`, so out of the box
  it resolves to `frontier` and says so, and raising the ceiling is the way to
  get the reserved tier. Every decision and every clamped spawn is appended to
  `routing-decisions.jsonl` beside the matrix, joined by a decision id.
  Documented on the docs site and in `docs/limit-aware-routing.md`; there is
  no UI for the matrix, which is what keeps a ceiling out of reach of the
  agents it governs.

- **Routing reads how fast an allowance is being spent, not only how much of
  it is left.** Health answers what share of a window is gone. It cannot
  answer whether that share is a lot for the hour it is: the same 40% is
  comfortable six days into a seven-day window, and is a fleet about to run
  dry six hours into one. Claudemon now stamps the length of each Anthropic
  window onto its usage report: five hours and seven days, the two lengths
  the window names already assert and the endpoint never stated. The monthly
  overage window carries no length, because a calendar month is not a fixed
  number of minutes. The hub divides the share used by the share the
  window's curve expects by now, and the result is a ratio where 1.0 is
  exactly on the curve.

  `thresholds.pacing` in `routing.yaml` holds the two bands, the ratio at
  which the mode becomes conserve and the ratio at which being near a reset
  with capacity left stops licensing a spend-down, plus the bootstrap floor
  underneath them, since a window's first minutes divide by nearly nothing
  and every reading taken there would read as overspend. The seven-day
  window can be paced on a `calendar` curve, which ships and is linear in
  wall-clock time, or on a `workdays` curve that budgets a weekend hour at a
  fraction of a weekday hour in the host's own timezone, so a week's
  allowance spent across five working days is on plan rather than 40% over
  it. Every knob is validated at load.

  Pace can only tighten. It is read after the health verdict and before the
  spend-down, so it can add conserve and it can block a spend-down, and it
  can never talk a red or exhausted allowance back down or promote anything.
  A window nobody measured, and a reading the daemon flagged stale, both
  pace as *unknown* rather than confidently against data that was never
  taken. Where a provider has two readable windows, the worse ratio binds.
  `thresholds.pacing.enabled: false` reproduces the pre-pacing answers
  exactly, down to the absent fields on the decision and on the
  `routing.decision` event. Three smaller corrections ride with it: the
  workday curve walks local midnights and used to stall in a timezone whose
  DST transition lands at midnight, silently degrading to the calendar curve
  for any window spanning it; a stamped window length outside a sane range
  is refused rather than overflowed; and a legitimate on-curve ratio of
  exactly `0` now survives onto the wire instead of being dropped as an
  empty field.
- **A capability can name a second provider, and the router falls over to
  it.** Each capability in a routing profile may now carry an ordered
  `alternatives:` list, other providers that serve the same tier of work.
  When the primary pairing cannot be used, the router walks that list, takes
  the first candidate that can be, and names what it moved off in the
  decision's reasons and in a new `fellOverFrom` field. What makes a
  candidate unusable is judged with that candidate's own capacity, never the
  primary's: its allowance is red or exhausted, its own provider's mode
  verdict is conserve, the provider or the entry carries `enabled: false`,
  or the loader flagged that row. If nothing in the list can be used, the
  primary stands, exactly as it did before the key existed.

  The shipped `mixed` profile now names both a `claude` and a `codex` entry
  on every tier, held by a test, so no tier of work becomes unreachable
  because one subscription is down. Family independence for review changes
  shape with it. It is a preference the router honours by trying a different
  family first and then reports on, not a rule it enforces by refusing. A
  codex outage can therefore land a `mixed` reviewer back on codex, and the
  answer says so. `fresh: true` on the review capabilities is untouched and
  is still the only hard rule: a reviewer does not inherit the implementer's
  conversation, before or after a fallover.

  Health and pace on the `routing.decision` event now describe the provider
  that was chosen, so a reviewer that fell over from a red claude to a green
  codex is no longer published as `provider: codex, health: red`.
  Only the primary's `fresh:` is read, which makes an alternative's own
  setting advisory, so the loader raises an issue at load time when the two
  disagree rather than letting a fallover quietly carry the primary's flag.

  An existing `routing.yaml` keeps working unchanged, and gains the shipped
  alternatives through the same deep merge as any other key it omits. Its
  comments are the part that does not update: a file written before this
  release still says the `mixed` profile buys family diversity *by
  construction*, which is now stale prose beside correct behaviour. The
  shipped defaults, `docs/limit-aware-routing.md`, the `routing` help topic
  and the docs site all say the accurate thing.

### Changed
- **Context-window controls are now provider-scoped, and requests stay
  provisional.** Claude context variants may be selectable in supported live
  session controls, but Codex context-window choice is made at spawn time;
  existing Codex sessions show their runtime/provider-managed effective context
  read-only. The Fleet Manager keeps a separate saved
  preference for each provider. A fresh Codex session with no explicit choice
  requests a 1,000,000-token window, while a resume keeps its durable request
  when it has one and a legacy resume without one stays on Codex's
  provider/default behaviour. A requested window is not a promise that the
  runtime granted it: occupancy, context bars and `contextUsedPct` watches use
  only the provider's runtime-confirmed effective window.
- **Context health now reports only active, runtime-confirmed occupancy.** Legacy
  Codex telemetry that has no last-request usage now shows context waiting
  instead of inventing a percentage; Copilot occupancy uses
  prompt/input tokens rather than adding completion output; and
  `contextUsedPct` watches wait for runtime-confirmed active occupancy before
  they arm or fire.
- **Keep-warm knows Codex's window without a Codex session.** Warming a
  5-hour window starts by asking whether one is already running, and for
  Codex that question used to be put to whatever live sessions happened to
  be open — so on a cold start, with no Codex agent running, the answer was
  "no idea" and keep-warm sent a warm ping that a still-open window did not
  need. It now reads the window from `GET /usage/report`, which reads the
  rollout the Codex CLI already wrote to disk, so a running window is
  recognised with nothing open. A live session's status line is still
  consulted, as the fallback for the one reading the rollout cannot settle.
  Codex's *percentage* is deliberately not used to decide this: a reading of
  67% against a reset time that has passed is real history and a false
  present, and treating it as a live window would stop keep-warm warming at
  all. Claude's check is unchanged — `GET /usage` already answers with no
  session, for the one login that is warmed, and refetches on demand. This
  also gives `/usage/report` its first client: the endpoint shipped in
  0.160.0 with nothing in the app reading it.
- The Windows containment corpus no longer asks NTFS to keep two spellings
  of one directory apart. Two cases built their fixture tree from two
  casings of a single name, which is one directory on a case-insensitive
  filesystem, so the denial they asserted was a false refusal, and the
  Windows CI leg failed around thirty subtests. Those cases now carry a
  `caseSensitiveOnly` flag and are skipped there, and the regression gains
  the Windows-native vector it was missing: a sibling whose path is the
  granted root plus more letters. No production code changed. The
  containment guard was right.

## [0.160.0] - 2026-08-29

### Added
- **GitHub Copilot is a supported harness.** `copilot` joins Claude Code,
  Codex, OpenCode and Pi as a first-class managed backend, everywhere the
  others are: the spawn dialog, handoff, the Fleet Manager's dispatch, the
  MCP facade and `/m`. It runs one `copilot -p … --output-format json`
  process per turn and resumes by session id, so a restart genuinely
  preserves the conversation and a model or effort change lands on the next
  turn instead of needing a respawn. Two things behave differently from the
  other harnesses and the UI now says so rather than implying otherwise:
  Copilot cannot prompt for approval in non-interactive mode, so its
  permission pill reads **Workspace only** / **Full access** — the allow
  flags control path confinement, not a gate that will ask you; and its
  model catalogue cannot be enumerated and is account-gated, so the picker
  offers `auto` alone instead of ids the account would refuse. Copilot bills
  AI credits with no dollar figure on the wire, so cost is estimated from
  the shared pricing table, which gained the OpenAI rates the desktop side
  had been missing entirely.
- **Copilot can run the Fleet Manager.** `agents.managerProvider` now
  accepts `copilot` beside `claude` and `codex`. One caveat is surfaced in
  Settings when you select it, because it is the one manager harness whose
  tool access is not decidable before the session starts: a GitHub org
  policy can disable third-party MCP servers, and a manager that cannot
  reach Workspacer's tools cannot dispatch. That case raises a session error
  naming the missing servers rather than passing for a healthy manager.
- **Usage is there at boot.** The Overview cost tile, the Inspector's Usage
  tab and the History pane used to be able to answer only for a session that
  was running right now, so a restored agent showed nothing beside a database
  that had already recorded every dollar it spent. Those surfaces now fall
  back to the desktop's own recorded session history, so cost and token
  figures are real on a cold start with no session open. An absence stays a
  dash rather than a fabricated `$0.00`, and the dash says which absence it
  is: nothing was ever recorded for that session, or the recorded usage could
  not be read. Account rate-limit windows are the part that still needs a
  live session. After a restart the rate-limit cards render nothing at all,
  which also puts the new usage detail modal out of reach on the dashboard,
  though it still opens from the inspector and shows each window's duration
  alongside its percentage. The daemon can answer for windows without a live
  session, over `GET /usage/report`, which reads what each CLI already left
  on disk for Claude, Codex and Copilot. Nothing in this release reads that
  endpoint.
- **Account profiles for every harness, not just Claude.** A profile is a
  config root, and each harness has one: `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
  `COPILOT_HOME`. So a second Codex or Copilot login is now a profile you
  create in Settings, pick in the spawn dialog, and see attributed in usage.
  Codex additionally gets `-p <preset>`, kept deliberately separate from the
  root because a preset layers settings over the *same* account. Copilot is
  the one harness where the root is not the identity — its login lives in
  the OS credential store — so a Copilot profile names an environment
  variable holding a token, and the value is resolved at spawn and never
  written to `claude-profiles.json`. The Settings form, the spawn picker and
  rate-limit failover all follow the selected harness now, and a field a
  harness does not support is absent or disabled with the reason, instead of
  present and inert.
- **Remote worker nodes, and a Connect button.** A machine can now be off on
  purpose. The hub keeps a node registry with a four-state model — running,
  waking, stopped, unreachable — plus `nodes.list`, `nodes.wake` and a Fly
  Machines client to do the waking; a woken node is claudemon plus a headless
  brain, so its sessions arrive as ordinary sessions. The client half is a
  strip at the top of the sidebar on the desktop and `/app`, and at the top
  of the Fleet screen on `/m`, with the same surface in `wks-tui`. Waking
  costs money, so the button says so in plain words and asks for confirmation
  before it spends any; a wake that failed is shown as a machine still
  running and still billing, not as a silent nothing. A view- or triage-tier
  client sees the state and not the button, with the reason beside it. A hub
  with no node registry renders nothing at all, so nothing changes for an
  install that has none. `deploy/fly/` ships the node image, `fly.toml`,
  entrypoint and an ordered bring-up runbook.
- **Dispatch templates.** A new `dispatch` library kind holds a reusable
  prompt with named placeholders and an optional default result schema.
  `spawn_agent` takes `template` + `templateParams` and the host renders it
  at spawn, so a manager spends no tokens retyping boilerplate. A template
  is pure text with no trust boundary — tool scope, cwd, model, worktree and
  permissions always come from the caller and pass the caller's clamps — and
  an unfilled placeholder refuses the spawn by name rather than silently
  defaulting, so the task-specific reasoning still has to be written.
- **The first message rides the spawn.** Every spawn surface takes a
  `message`, delivered inside the spawn handler before it answers. A
  dispatch used to be spawn-then-send with a live worker holding no
  instructions in the gap, and on a headless session that send could land
  before the wrapper existed and be dropped with only a console error.
- **A headless Fleet Manager gets its wakes.** A manager running on a box
  with no desktop is now woken on a worker finishing, on catching up after
  it was away, and on a worker becoming blocked on an approval or a
  question — that last one broadcast to every live wake target rather than
  to a parent, since two live managers after a handoff is the ordinary case.
- **`fleet.quiescence`, and a power-down-when-quiet job.** A read-only bus
  method that answers whether this machine's fleet is genuinely at rest, so
  "shut the box down while nothing is happening" can be automated without
  reimplementing the safety logic in a shell script. It refuses when unsure:
  a session in an unrecognised state, a row that will not parse, a provider
  that does not answer or a peer it cannot reach all block, and `blockers[]`
  names each reason. Settings ▸ Jobs ships a template for it that arrives
  **disabled**, with a deliberately blank command, because the command is
  yours to write. `jobs.json` is also hand-editable now and re-read on the
  tick.
- **Plan, subagents and workflows on every harness that has them.** Copilot
  and OpenCode really do plan and delegate and the evidence was being
  dropped; both now fill the Plan and Agents tabs, including on `/app`.
  OpenCode subagents are routed to their own row instead of appearing as the
  parent's own work. On Pi — whose tool set has no plan or delegate verb —
  the tabs say so, instead of an indefinite "No plan yet".
- **Pickers only offer harnesses you have installed.** A spawn, handoff or
  manager picker no longer lists all five backends on a machine that has
  one. Detection failing open is the rule: a harness we have no answer for
  stays visible, and a harness named by your config or by a live session
  stays listed and flagged "not installed" rather than vanishing.
- **`/app` in a browser caught up with the desktop.** Real file attachments,
  plugin panes reachable from a browser on another machine, an iframe
  fallback for every `<webview>` pane, the transcript fetch a headless
  session's snapshot never carried, and `open_terminal`. Transcripts now
  arrive as deltas over the bus, subscribed per open pane, instead of
  re-downloading the whole in-progress reply every 500ms.
- **Brief and dispatch housekeeping.** A worker's structured result can be
  appended to the brief directly; `## Now` lines that outlived the dispatch
  that created them are flagged; over-long lines are refused with the
  section's size reported; and the archive move is a first-class operation
  rather than a hand edit.
- **Draft this with an agent.** Settings fields that want prose can be
  handed to an agent to draft, and the notification it raises knows which
  field it points at.

### Changed
- **BREAKING for mixed-version fleets: the enriched-snapshot key
  `isSupervisor` is now `isWakeTarget`.** The flag that marks a session as a
  wake target is renamed on the wire, in `agents.list`, and in every client,
  and there is **no dual-emit** — the old key is not written at all. A
  federation peer, a Fly node, or an installed `/m` PWA still running an
  older build will silently lose the MANAGER chip and crew nesting until it
  updates. **Update federated peers and any headless hub together with the
  desktop, and hard-refresh an installed `/m` PWA.** The rename is
  deliberate and lands before the key is frozen for public integrators: it
  is a wake target, which is what the code has meant by it since the
  supervisor role was retired.
- **Codex runs headless by default, on every platform including Windows.**
  `codex.transport` is a real config key shipping `stream`, the twin of
  `claude.transport`, with its own Settings row so the TUI+viewer hybrid
  stays one click away. Codex previously had no configured transport at all
  and four spawn entry points each guessed, which is why the same fleet came
  up GUI-only on one machine and hybrid on another. Both shapes now ride the
  wire explicitly. On Windows, a headless session that cannot bring its
  app-server up degrades to the hybrid in place — with a notice in the
  conversation and the terminal actually appearing — instead of hard-failing
  into a dead pane.
- **An unknown context window is no longer spelled `200,000`.** Four places
  asserted a 200k window on a session whose model was not even known yet,
  which is the "every session starts at 200k and upgrades later" complaint
  at its source. The limit is nullable end to end — absent on the wire means
  not reported, never zero — and the twelve render paths that already
  guarded on a positive limit now hide the meter for real. OpenCode and Pi
  sessions, and the first turn of a stream session, lose their context
  meters until something reports one. One shared contract table now settles
  the window for Rust, TypeScript and Go, closing a divergence where
  `gpt-5-codex` reported 272,000 through the status line and 200,000 through
  usage at the same instant for the same session.
- Workers see what they are **holding** rather than what they have billed,
  and a fleet card reads occupancy from the one place that guards it.

### Fixed
- **A config write could empty your `projects` map and report success.** The
  Go writer replaced the whole map with `{}` when a wholesale config path
  (`projects`, `ui.customThemes`, `claude.budgets`) received anything that
  was not a JSON object — a string, a number, `null` — taking every
  project's label, colour, icon, favourite, delivery mode and worktree
  hooks with it. Since every agent's config write goes through that path,
  this was reachable, not theoretical. A non-object at a wholesale path is
  now refused instead of coerced.
- **Sessions no longer report idle while work is live**, on three separate
  paths, and a dead subagent no longer holds its parent active while a live
  one reads idle.
- **Managed-provider stalls are diagnosed honestly** instead of every one of
  them being called "No signal".
- **Codex, OpenCode and Pi are no longer handed a Claude model id** on
  spawn, and a Codex turn that failed no longer gets swallowed.
- `agents.sendMessage` honours `fromSessionId` on the desktop, so a message
  from one agent to another is attributed to the sender.
- `spawn_agent` defaults its model to the configured default when the
  caller omits one, rather than to nothing.
- Restored sessions bill real cost: `transcript_path` is persisted, the
  account is recorded at spawn rather than inferred from a path, and
  attribution survives path canonicalisation.
- The price cache writes by TTL and the prompt-cache read/write split is
  surfaced; two live producers of absurd context numbers were stopped; and
  the model a session was *asked* for is recorded and persisted on every
  spawn path.
- **tmux-mode pane navigation uses the actual pane geometry**, not flat
  index arithmetic, so up/down go where you are looking.
- `mcp_ask` no longer takes over a pending approval slot it does not own.

### Removed
- **The supervisor role.** The `supervisor: true` spawn flag, the `/supervise`
  skill, and the `supervisor` config block are gone, along with the
  Settings ▸ Supervisor section (folded into Settings ▸ Fleet Manager). The
  Fleet Manager is now the only fleet-coordination role. "Ask the fleet"
  survives: it now spawns a plain agent at the `triage` tool tier instead of a
  supervisor.

### Security
- **The MCP facade no longer serves an uncredentialed caller.** It listens on
  `127.0.0.1:7897` over plain HTTP and exposes the whole fleet — `spawn_agent`,
  `send_message`, `write_file`, `save_config` — and it used to hand that entire
  operator tool set to any request that presented no token at all. Loopback is
  reachable by every process and every user account on the machine, and by a
  container sharing the host network namespace, so "reached the port" was
  effectively no authentication. The shipped default of the `-untokened` dial is
  now `deny`: `/mcp` and `/sse` answer 401 to a credential-less request, while
  `/health` stays open for liveness probes.

  **Nothing you spawn needs configuring.** Every facade session the desktop or
  the headless brain starts already mints its own per-session scoped token and
  presents it (an `Authorization` header on the generated `--mcp-config` for
  Claude PTY/stream, `?t=` on the URL for codex/opencode/copilot), so tiers and
  tools are unchanged for agents, workers and the Fleet Manager. The one thing
  this breaks is a *hand-configured* MCP client that sent no token: give it one
  with `workspacer token create --scope operator`, or set
  `facade.untokenedAccess: operator` in `config.yaml` to opt the whole facade
  back open.

  The `facade.untokenedAccess` key (`deny` | `view` | `operator`) is now
  documented — on the [docs](landing/docs.html) configuration page, in the
  [build & internals](landing/build.html) MCP section, in
  `services/hub/README.md`, and in `docs/remote-sharing-security.md` — including
  what each value costs.

  Unchanged, and worth stating because they were already right: the facade's
  DNS-rebinding `Host` guard, and the policy that refuses at startup to bind a
  non-loopback address without a credential. Also unchanged, and still a gap:
  claudemon's session API on `127.0.0.1:7891` accepts message injection and
  spawns from any local process with no credential.

## [0.150.0] - 2026-08-23

### Added
- **The Fleet Manager.** A dedicated orchestrator agent — a real session at
  operator tier, not a script — that dispatches worker agents, watches them
  finish or block, and keeps a per-project brief. It runs on Claude or Codex
  (`agents.managerProvider`) and dispatches to all four supported harnesses.
  The manager never polls: it is woken on a worker finishing, blocking,
  hitting a threshold it armed, or reporting its own progress
  (`agents.reportProgress`), all through one wake channel.
- **The brief.** A living per-project markdown file the manager writes as
  work lands, with a shape that encodes decay — a `## Now` list that empties
  as work finishes, a durable `## Direction`, and a `## Recently` log that
  records not just what happened but *why*, including retracted decisions
  and do-not-re-dispatch markers. `/checkpoint` prunes and archives it rather
  than letting it grow forever; the new Board pane renders it as a kanban
  with drag-to-archive. `brief_append` is safe for a worker and the manager
  to write to at the same moment.
- **Fleet succession, while the app is running.** If a manager crashes or is
  closed, its workers are discoverable as orphans (`list_orphans`) and can be
  adopted by a successor (`adopt_workers`, `reparentChildren`); crashed
  managers leave a tombstone their successor can read.
  `agents.list` now reports `parentSessionId`, `label`, and `isSupervisor` so
  the fleet's shape is visible. This bookkeeping lives in memory — it does
  not survive an app restart.
- **Structured results.** A dispatch can ask a worker for a JSON-Schema-shaped
  answer; the worker returns it as a fenced `wks-result` block, which is
  validated and rendered as a real card — on desktop and on the `/m` phone
  client — instead of a raw JSON dump in the transcript.
- **Mobile fleet-wake detection.** `/m` now distinguishes a worker that's
  merely taking a while from one that's actually stuck: a working agent with
  no progress for several minutes raises a "Not moving" item, and one whose
  status line has gone silent raises "No signal" instead.
- **Tiered dispatch tokens.** Workers can be minted a capability token scoped
  to view, triage, or operator tools, derived from one allowlist shared by
  the MCP facade and the hub — so a read-only scout genuinely cannot mutate
  anything.
- **Worktree setup hooks + node_modules auto-link.** Project-defined hooks run
  deterministically when a worktree is created for a dispatched agent, and
  `node_modules` is auto-linked into it at whatever depth the project needs,
  so a fresh worktree doesn't need a full reinstall to run.
- **Hub federation, on every client.** Two machines can be one fleet: hubs
  pair with each other (`peers.json`), events are stamped with the hub they
  came from, and a capability on a peer is called through a `hub:<peer>/`
  address. Remote sessions are chattable, not just visible, and the desktop,
  the `/app` browser client, the `/m` phone client and `wks-tui` are all
  federation-aware — a peer's agents appear in the fleet with a hub marker,
  and a session that goes away leaves a tombstone rather than a ghost row.
  *(Shipped in this release but omitted from its notes at the time.)*
- **The hub runs errands: jobs.** Recurring or one-off jobs owned by the hub
  — spawn an agent, call a bus capability, or run a shell command — with a
  Settings ▸ Jobs surface, a `workspacer jobs` CLI, and job-creation RPCs
  restricted to a trusted caller so an agent may only *suggest* one. A job
  can run code before it wakes a model, so the cheap check happens first.
  *(Shipped in this release but omitted from its notes at the time.)*

### Fixed
- **Security: a federated call could forge caller identity.** `router.call`
  and the cross-hub `federatedCall` path each maintained their own
  hand-written list of which fields to strip or stamp for caller identity
  before dispatch (profile/yolo-grant on `agents.spawn`, `callerSessionId` on
  `agents.reportProgress`). The two lists could drift, and one gap did: a
  view-tier token could forge a `callerSessionId` across a federated hop.
  Both paths now consult a single sanitizer table so they cannot diverge
  again.
- **Hardened the pending-message-slot invariant** across the Rust session
  state machine, the hook feed, and the store, closing several races where a
  send could be dropped or a parked approval clobbered.
- Numerous smaller fixes to worker-finished wake reliability, model/profile
  respawn duplicate cards, and sidebar/grandchild session display.

### Changed
- `CLAUDE.md` and the `.rivet/context` documentation are now tracked in the
  repository.
- The mobile end-to-end suite (`/m`, Playwright) was repaired — it had been
  silently unrun for two days — and is now wired into CI on every PR.

## [0.149.0] - 2026-08-14

### Added
- **Widgets.** A project's widget board lives in the inspector rail's Project
  tab: small (1x1), medium (2x1) and large (2x2) tiles pinned to a *directory*
  rather than to a session, so every agent working in that repo sees the same
  board. Built-in git and usage tiles ship with it, and plugins can contribute
  their own — a widget is declared separately from a pane, because a pane may own
  a PTY or a 1.2MB editor bundle and none of that reads at 150px.
- **Release notes in the app.** Settings → Updates lists every release, newest
  first, with the running version marked. A one-time notice appears the first
  time an install runs a new version. Both read the same `CHANGELOG.md` the
  GitHub release page is cut from, so they cannot disagree.
- **See what's new before you restart.** The "Update ready" prompt has a third
  button that opens the release notes for the build it is offering. It then asks
  again rather than treating "I read them" as an answer. The notes open on the
  release page because a running build cannot contain them — its copy of the
  changelog was baked before that release existed.
- **Notifications say what the agent actually said.** They used to name the
  event and nothing else — "Approve a tool use" told you an agent was blocked
  but not on what. They now carry the tool and its argument (`Bash rm -rf
  build/`), the text of the question being asked, or the tail of the reply that
  just finished. It is per device and switchable, because that text lands on a
  lock screen: **Show message contents**, on by default. There is also an opt-in
  **Ping while still running**, at 10 and 30 minutes into a single run, for when
  you have walked away from something long.
- **"Send me a test notification", and settings you can actually reach.** The
  phone can now provoke a push on demand and reports how many devices it went
  to, so "I got nothing" stops being a scavenger hunt across trigger, delivery,
  subscription and permission — it deliberately ignores the per-kind switches,
  since a test something could silence cannot tell muted from broken. The More
  sheet also opens without an agent selected (it used to be a dead button on the
  screen the app lands on), and the notification banner now explains itself when
  push is unavailable — "Add to Home Screen" or "needs an HTTPS address" —
  instead of rendering nothing at all, which is what made this invisible.
- **More kinds of phone notification, and per-device control of them.** The
  phone used to buzz for one thing: an agent blocked on you. It now also
  notifies when a run *finishes* and when a session *ends* — and because every
  turn ends, "finished" only fires for runs longer than a threshold, so the
  twenty-second exchange you are watching stays silent while the thing you
  walked away from tells you it is done. Each kind is switchable per device
  (More → Notification settings), with the length threshold picked from Any /
  1m / 5m / 15m, so a phone and a tablet need not agree.
- **Spawn an agent from the command palette.** It already could, under a name
  nobody would search for.
- **Projects have a face.** A fleet of a dozen agent cards had exactly one thing
  saying which repo each belonged to: its cwd, in a tooltip. Every directory now
  carries a mark — initials from its name, a colour from its path — shown on the
  sidebar cards, the Fleet Deck, the spawn dialog, the overview, and the TUI's
  sidebar and roster. The point is that it works with **no configuration**: the
  fleet is legible the first time you look at it, and Settings → Projects is
  where you override something you didn't like rather than a form you must fill
  in before anything happens. Initials break on word boundaries, so `api-gateway`
  and `api-worker` don't both read `AP`. Override with an emoji, a favicon, a
  label or a colour; a project you have *named* names its agents too, instead of
  every one of them being called after the folder it happened to start in.
- **Per-project plugin settings.** A plugin marks a setting `"scope": "project"`
  and it is stored against the directory and edited on the Projects page beside
  that project's identity. Three plugins had already invented this privately —
  shiplight's repo, ci-watcher's repo, jira's directory-to-prefix map — each with
  its own storage and its own editor. A plugin reads the values through the
  `config.get` it can already declare, so this needed no new capability. Project
  scope names *which* thing; the plugin's own settings file still holds the key
  to it, and "project-scoped **and** secret" is refused when the plugin loads.
- **Forget a project.** A project entry outlived its directory: a repo you
  deleted kept its row, its icon and its plugin settings forever. The Projects
  page now marks the ones whose directory is gone and offers to forget them.
- **Claude's built-in skills are visible.** The Library pane showed zero skills
  in a repo with no `.claude/` of its own, and the Context pane showed eighteen
  names with nothing behind sixteen of them — both only ever looked in
  `<cwd>/.claude`. All the roots are read now (project, then user, then plugins),
  including `CLAUDE_CONFIG_DIR` for the first time, which is what Claude profiles
  set. Of eighteen skills a session reports, three are files; the other fifteen
  are compiled into the `claude` binary, so those now say **built-in** rather
  than leaving a blank row. A `Skill` tool call also gets a proper card — it was
  falling through to "the first string value in the input", so any invocation
  carrying arguments printed your argument text where the skill's name belongs.

### Changed
- **A widget tile has no title bar.** The host used to draw the widget's name
  above it, which spent a fifth of a 148px square restating what the tile already
  said and pushed the content into a corner. Tiles now own their whole square and
  small ones centre; the name moved to the picker and to Edit mode, which is when
  you are identifying a tile rather than reading it.
- **The editor's file tree reads like the rest of the app.** It picked up the
  review pane's tree language: inset rounded rows, a tinted accent selection
  instead of a solid fill, and single-child folder chains collapsed into one row
  (`apps/desktop/src` rather than three). The sidebar is on the app's sans now —
  it is chrome, not code — while the file bar and status bar stay mono.
- **The plugin docs now say `agent.snapshot` carries a conversation *window*.**
  It always described a "full per-agent snapshot"; nothing told an author the
  transcript on it is bounded, so the first plugin to read `data.conversation`
  would have got twelve turns with no way to know that was by design. The note
  points at `sessions.conversation` (`sinceSeq`) for anyone who needs real
  history, and at the wake-up-and-re-query pattern for anyone who does not.
- **Shiplight's pipeline widget shows a stopwatch, not an age.** A running
  pipeline gets a live `m:ss` clock and a finished one shows how long it took —
  "4m" looks identical whether a run is alive or wedged.
- **A pasted project icon is downloaded once, not hot-linked forever.** The URL
  used to go straight into an `<img src>`, so the mark vanished offline, the
  request repeated on every render, and the obvious way to get such a URL — a
  third-party favicon service — was told every project domain you work on. It is
  fetched once now and served from disk. `http(s)` only, 2 MB cap, 8s timeout,
  and it has to actually be an image; the file extension comes from the
  response's content type and never from the URL.
- **Your recent projects are a timestamp, not a capped list.** Opening a project
  used to shuffle a fixed-length array, so a project you had configured could
  fall off it because you opened eight others. Pins and ordering from an older
  config are read as they were, and never rewritten — downgrading loses nothing.

### Fixed
- **Web Push never worked on iPhone at all.** Every notification to
  `web.push.apple.com` came back `403` and always had: the VAPID `sub` claim was
  `mailto:workspacer@localhost`, and Apple requires a real domain or an `https:`
  URL. Chrome and Android accept it, so the one push service that refused it was
  the one the feature was built for — and the send path discarded its error
  without a log, so the refusal was invisible from the moment it shipped. Send
  failures are now logged with the push service and status code, and the phone's
  test button reports what was actually delivered rather than how many
  subscriptions it tried (it said "sent to 4 devices" while four of them were
  being refused). Existing subscriptions keep working; the subject is a claim
  inside the signed JWT, not part of the keypair.
- **The phone client could sit on "Offline" far longer than it needed to.** Its
  handshake watchdog gave every connection attempt a flat 4.5 seconds — but the
  case it exists for is a sleeping host or a cold tailnet link, which takes far
  longer than that. So it killed the very attempt it was written to survive,
  over and over, and only recovered once repeated tries had warmed the route.
  The budget now grows with the retry backoff (4.5s → 9s → 20s), and tapping
  the status pill while it reads "Offline" retries immediately instead of
  waiting out the backoff.
- **Your newest message stopped riding the top of the viewport.** Sending
  scrolled the transcript so your message sat at the top with the reply growing
  into the space below it; since 0.148.0 the message was landing at the bottom
  instead, with the blank space stranded below the fold. The spacer was being
  built correctly and never scrolled into: the scroll the pin itself issued was
  being read as *you* scrolling away, which unstuck the pin a few milliseconds
  after it armed.
- **Connecting a web or remote client took far longer than it should have.** The
  hub published every session's entire transcript on every flush of every
  session — for a 500-turn agent that is 2.73 MB per push, so a fleet of fifteen
  cost 41 MB before the window rendered anything and a single streaming agent
  pushed ~27 MB/s at every connected client. Snapshots now carry a bounded
  window of the newest turns (2.73 MB → 160 KB, 94% smaller; connect 41 MB →
  2.3 MB), anchored so a client holding full history splices it in rather than
  losing scrollback. This applied to the desktop too, not just browsers, any
  time remote sharing was on. Plugins that read `agent.snapshot` should treat
  the conversation as a window — see the note in the plugin docs.
- **The editor's file tree did not follow the file you opened.** Opening a file
  from outside the tree — right-click → Open in editor, a search hit, or a file
  you just created — loaded it into the editor while the sidebar stayed wherever
  it was, with nothing selected. The tree now expands to the file, highlights it
  and scrolls it into view, and keeps that highlight across a Refresh or an
  on-disk change. The plugin also read paths as POSIX-only, so on Windows every
  file was titled with its whole path instead of its name.
- **Settings that would not stick.** With remote sharing on, the hub handed the
  brain its own wildcard bind address as a *dial* URL, which the DNS-rebinding
  guard correctly refused — so the brain reconnected into a 403 forever with its
  output going to `/dev/null`, and every capability it is the sole provider for
  (config, library, saved layouts, sessions, profiles) answered "no provider" on
  the bus. The app runs on that bus by default, so every settings write failed
  silently. It reached people as a widget board that would not persist.
- **HTTPS via Tailscale returned 403 on every route.** The Remote Share dialog's
  one-tap toggle fronts a loopback hub with `tailscale serve`, which forwards a
  public `Host` to a loopback socket — indistinguishable from the rebinding shape
  the hub refuses. It was the only path to the secure context the phone client
  and Web Push need.
- **Writes that reported success without reaching disk.** The desktop config
  writer adopted and then served a value it had failed to write; the hub's layout
  document reported a version bump for a document that never landed; the
  quit-save handshake said "saved" on failure; the web Settings pane printed a
  green "Saved" for a pricing write that was a no-op stub. The TUI said "Renamed"
  into a directory it never created, so on a TUI-only machine every rename, pin
  and note had been failing silently since the feature shipped.
- **The live-agent view could go permanently empty under `workspacer serve`.** A
  non-2xx from the daemon was read as a clean end-of-stream and both callers
  discarded even that, so a permanent failure produced no log line anywhere.
- **A same-millisecond write by the other process was invisible to both config
  writers**, and was silently reverted through the lock with both sides reporting
  success.
- **Setting an icon on one project wiped every other project's identity.** Three
  config maps are replaced outright on save rather than merged, because a merge
  can only add keys — under one, an entry you just deleted would come straight
  back. The renderer trims every save down to what actually changed, so it has to
  leave those maps whole; both ends listed them and the lists drifted. The result
  was that saving one project shipped a one-entry map that the writer took as the
  whole truth, so every other project lost its icon, label, colour, pin and
  per-project plugin settings and fell back to derived initials. There is one
  list now, imported by both ends.
- **`push.test` reached the consent dialog as a raw method id.** The capability
  that provokes a test notification had no label, so the prompt asked you to
  approve `push.test` instead of "Send a test push notification" — the guard that
  catches exactly this had been failing, and was dismissed as pre-existing.

### Security
- **The library's MCP editor wrote API tokens in the clear.** It invites you to
  type a token into a server's `env` or `headers`, then wrote it as plain text
  into markdown under `.workspacer/library` — which the service's own header
  describes as per-repo and committable. No attacker was needed; `git add -A` was
  enough. Both fields are now redacted on the way out, and an echoed placeholder
  resolves back against what is stored so a round-trip through the masked editor
  keeps the real token. Redaction is the default and the spawn paths opt in by
  name: a missed redaction leaks a live credential, while a missed *un*-redaction
  produces a visibly broken token and a bug report.
- **Path containment on Windows.** Two escapes, neither reachable on Linux and
  both found the first time the guards were executed on Windows at all. A path
  *through a regular file* was allowed, because Windows reports that as
  not-exist where POSIX says ENOTDIR. And a trailing space made `..` a literal
  child name to the guard while Win32 read it as a parent traversal — enough to
  list the config directory, which holds the token that promotes a bus connection
  to trusted. All three copies of the containment rule carried both.
- **The git per-user-config gate was off on Windows**, so a dotfiles-symlinked
  `~/.gitconfig` was an ordinary writable file — and `filter.<drv>.clean` is
  command execution one write away.
- **Seven rounds of adversarial hardening** across the capability plane: plugin
  grants, boot-document restore, the event and HTTP planes, provider adapters,
  session lifecycle, and the twins that implement each rule more than once. The
  method and the findings are written up in `docs/adversarial-hardening.md`.

## [0.148.0] - 2026-07-29

### Added
- **Resizable sidebar.** Drag the panel's right edge to set any width from 220px
  to 560px (double-click to reset; arrow keys nudge once the handle has focus).
  The width persists in `config.ui.sidebarWidth` and is re-clamped to at most 45%
  of the window on load, so a width set on an ultrawide can't swallow a laptop
  screen. A drag writes config once on release, not once per frame.
- **The chat says how long it has been working.** A live elapsed timer on the
  in-progress turn, driven by the turn actually being open (an approval-parked
  turn is not over) rather than by the streaming flag.
- **Copy button on agent messages.** Hover an assistant message for a quiet
  action row that copies its raw markdown; the row reserves its height whether
  revealed or not, so it can't reflow a streaming transcript.
- **Sent messages admit they aren't acknowledged yet.** Until the daemon echoes
  the turn back, the bubble is dimmed and marked "Sending…" or "Queued".

### Changed
- **The sidebar's bottom belongs to the feed.** The full-width "Spawn agent"
  pill and the hub status row are gone. Spawn is now an icon in the header
  cluster beside the notification bell, and the mobile-client (Remote control)
  phone icon moved there with it — the same three actions, in the same order, in
  the collapsed rail. The History row pins to the real bottom of the panel.
- Your newest message rides the top of the viewport while the reply streams in
  below it, instead of both being crushed against the composer.
- Stop moved into the composer beside send rather than replacing it, so you can
  still queue a message mid-turn. Esc still cancels.
- The chat column is narrower (900px) and now a token, `--wks-chat-width`.

### Removed
- The hub connection dot. Reconnect was always automatic (`useHubReconnect`,
  and plugins re-subscribe) — the indicator was something to watch, not to act
  on. The "? Help" button in that row went with it; help is still F1, the
  command palette, and onboarding.

## [0.144.0] - 2026-07-22

### Added
- **Real plugin update detection.** Plugin manifests now carry a `version`
  field, and the Plugins Manager checks each installed plugin's install source
  for a newer published version instead of showing a permanent Reinstall button.
  A new guarded hub route `POST /plugins/updates` re-fetches every sourced
  plugin's manifest and compares versions; the pane shows a version chip, a
  **Check for updates** action, an accent **Update → vX** button only when the
  source is genuinely newer, and a muted **Reinstall** otherwise.
- The **Browse catalog** dialog now shows each plugin's published version.

### Changed
- Every plugin in the public catalog (and the bundled example plugins) is
  baselined at `1.0.0`; `build_index.py` now carries `version` into `index.json`.
- Documented the `version` field and the version-driven update flow in the
  build-a-plugin landing docs.

### Fixed
- The Plugins Manager no longer implies an update is available for every plugin
  installed from a source. A plugin with no declared `version` reports no update
  (it can still be reinstalled on demand), so the badge only appears for a real
  upgrade.

## [0.143.0] - 2026-07-21

### Added
- Review pane **history mode**: browse recent commits and their diffs.

### Changed
- Plugin panes split in place, scoped to the active agent; opening a global pane
  from an agent workspace highlights the right tab.
- Sidebar EARLIER and RECENT sections dock to the bottom of the feed.

### Fixed
- Plugin failures stay contained to their pane (focus recovery, timeouts, a
  Ctrl+P fallback), and a plugin update can no longer gut a live install on
  Windows file locks.
- The command palette can never trap the keyboard; webview key forwarding
  derives from the live keybinding config.
- Conversation no longer flickers when switching agents in stream mode.

## [0.142.0] - 2026-07-20

### Added
- **Keep-warm** learns Codex: per-provider heartbeats warm ChatGPT windows too.

### Fixed
- Agents reconnect after a reboot (reconcile + auto-resume at boot); terminated
  agents reach the sidebar RECENT list promptly.

## [0.141.0] - 2026-07-20

### Added
- **Keep-warm**: auto-start the 5h rate-limit window on a schedule; keep-warm
  pings become logged, listable claudemon heartbeats.
- PostHog analytics on the landing pages.

### Changed
- Styling consistency sweep: icons over symbols, single-source design tokens.
- Stop interrupting agents on usage warnings; keep the accurate gauges.

## [0.140.0] - 2026-07-19

### Added
- Approval cards for stream-transport Claude sessions, resolved structurally
  from the inbox.

### Changed
- The needs-you dock is minimizable and denser.

## [0.139.0] - 2026-07-19

### Changed
- Expanded sidebar reworked into live activity-feed cards (action log, provider
  hues, inline Approve/Reply); RECENT lists resumable sessions with auto titles.
- Single implicit session — named sessions removed; boot restores the most
  recent. Stopped daemon rows revive on resume; attach viewers stay alive.

## [0.138.0] - 2026-07-18

### Added
- Plugin authoring loop: `workspacer plugin dev` hot-reload, sidecar log
  streaming, and a `window.workspacer` SDK auto-injected into plugin webviews.
- `make-workspacer-plugin` skill + a build-a-plugin landing page.

### Changed
- New configs default to the everforest theme; a single `DEFAULT_THEME` constant
  replaces scattered `dark` fallbacks.

[0.144.0]: https://github.com/DJTouchette/workspacer/releases/tag/v0.144.0
[0.143.0]: https://github.com/DJTouchette/workspacer/releases/tag/v0.143.0
[0.142.0]: https://github.com/DJTouchette/workspacer/releases/tag/v0.142.0
[0.141.0]: https://github.com/DJTouchette/workspacer/releases/tag/v0.141.0
[0.140.0]: https://github.com/DJTouchette/workspacer/releases/tag/v0.140.0
[0.139.0]: https://github.com/DJTouchette/workspacer/releases/tag/v0.139.0
[0.138.0]: https://github.com/DJTouchette/workspacer/releases/tag/v0.138.0
