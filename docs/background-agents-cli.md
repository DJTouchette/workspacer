# Running agents from the command line

`workspacer` can start an agent, follow it, answer it and stop it with no window
open. This note says how the commands behave and why. A new agent started here is
an ordinary [Session](../.rivet/context/paradigms/ubiquitous-language.md): the
CLI is another client of the hub, beside the desktop app, `wks-tui` and the phone
page.

## The uses it is designed for

**Fire and walk away.** Start work from a shell, close the terminal, come back.

```sh
workspacer run "Fix the flaky login test and open a pull request"
workspacer ps
workspacer logs 3f2a91c0 --last
```

**Several at once.** Each in a worktree of its own, then wait for all of them.

```sh
for t in login billing search; do
  workspacer run --worktree --name "$t" "Raise test coverage of $t"
done
workspacer wait login billing search
```

**Scripts and CI.** The reply on stdout, everything else on stderr, and an exit
code to branch on.

```sh
git diff main | workspacer run --wait --timeout 10m "Review this diff" - > review.md
```

**An always-on hub on another machine.** Over SSH the command simply runs there;
from here, name the hub.

```sh
ssh box workspacer run --cwd /srv/api "Upgrade the dependencies"
workspacer --hub https://box.tailnet.ts.net ps
```

**An agent calling the CLI.** Inside a session `workspacer run` starts a child
session, under the agent's own credential.

## Commands

| Command | Does |
|---|---|
| `run [PROMPT…]` | Start an agent. Prints its short id and returns; `--wait` prints its reply, `--follow` its transcript |
| `ps` | List agents, paused and crashed ones included; `--all` adds ended and archived ones |
| `logs AGENT` | Print the transcript, plans whole; `--follow`, `--last` (only the final reply; says on stderr when its turn failed), `--tail N`, `--full` (tool output too) |
| `search WORD…` | Find what was said in any chat, earlier ones and those of linked machines too. All words must be in one message; `-n N` prints more matches |
| `send AGENT [TEXT…]` | Send a message; `--now` interrupts first, `--wait` prints the reply |
| `wait AGENT…` | Block until each has finished or needs you |
| `approve AGENT` / `deny AGENT [REASON…]` | Settle an approval; `approve --always=N` also grants the "always allow" choice `ps` lists as N |
| `answer AGENT ANSWER…` | Answer a question, one argument per question |
| `stop AGENT…` | End the agent, paused ones included; `--interrupt` ends only the current turn |
| `resume AGENT [TEXT…]` | Start a paused or ended agent again on its own settings; `--wait` prints the reply |
| `serve --detach` / `shutdown` | Start and stop the background hub |
| `import-chats` | Save the chats of earlier sessions from their transcripts, which the hub also does by itself. Waits and exits 1 if some could not be read; `--status` only says how far it is |
| `link-app` | Show the background hub's agents in the desktop app |
| `service install\|start\|stop\|restart\|status\|remove` | Keep the desktop app's own hub running with the app closed. See [hub-service.md](hub-service.md) |

`wait` is separate from `run --wait` because parallel work starts first and is
waited for later. `deny` is a command rather than a flag so that a mistyped
`approve` cannot turn into a grant. There is no `attach`: `logs --follow` and
`send` cover it, and `wks-tui` is the interactive terminal client.

## Which hub

One rule decides, and every command uses it, `status`, `jobs`, `fleet`, `token` and
`cleanup-agents` included:

1. `--hub URL`, or `--host`/`--hub-port`, if given. Nothing else is tried. The URL is
   the hub's `https`, `http`, `wss` or `ws` address; `/bus` may be left out.
2. Inside an agent's session: the hub that runs that session.
3. The hub on `127.0.0.1:7895`, with the credential in the Workspacer config folder.
4. The desktop app's hub, if the app is running or `workspacer service` runs it. If a background hub was started and
   has stopped answering, the CLI says so on stderr and names the command that starts
   it, because the app's agents are other ones.
5. Otherwise there is none.

With no hub, `run` starts one in the background (`--no-start` turns that off)
and says so. Two `run`s at once start one hub between them. Commands that need a hub fail with exit code 3:
listing or messaging agents on a hub started a moment ago would answer "none" and
hide the mistake. `status` reports it as down and exits 1. `cleanup-agents` then
asks the engine at `http://127.0.0.1:7891`; when none answers it deletes nothing,
lists the worktrees as skipped and exits 0. With a `--hub` that does not answer it
exits 3.
Nothing is started for an explicit `--hub`, nor inside a session.

Two commands work on files, so they refuse a hub on another machine and say to run
them there: `token`, which edits the credentials next to the hub, and
`cleanup-agents`, which deletes build output. `status` shows `-` for the session
engine of a hub that does not say where its engine listens.

A second hub is never started beside a running one, so there is one list of
agents and one owner of the ports and the database.

### The background hub

`serve --detach` starts `serve` in a session of its own, with no terminal, waits
until it is ready and returns. It listens on loopback unless told otherwise, logs
errors to `background-hub.log` in the config folder, and runs until `shutdown`, a reboot
or a crash. `shutdown` refuses while agents are working unless given `--force`;
agents it stops read Paused and carry on with the next `send`. It only stops a
hub started with `--detach`: a `serve` in a terminal or under systemd belongs to
whoever started it. After a crash or a reboot it only forgets the hub that is gone.

A config folder that has a hub's files but no `remote-token` has lost its identity:
starting a hub there would drop every paired device. `serve`, `serve --detach` and
`run` refuse it. `--allow-new-token` on any of them (or `WORKSPACER_ALLOW_NEW_TOKEN=1`)
accepts a new identity. The files the desktop app and `wks-tui` keep in the same
folder, such as their window settings, are no sign of a lost hub.

With the desktop app on the machine, [`workspacer service install`](hub-service.md) keeps
the app's own hub running, through reboots too. For a hub that survives reboots on a
machine without the app, let the service manager own `serve` in the foreground:

```ini
# ~/.config/systemd/user/workspacer.service
[Unit]
Description=Workspacer hub

[Service]
ExecStart=%h/.local/bin/workspacer serve --quiet
Restart=on-failure
# Agents outlive a crash of the hub, which picks them up when it is back.
KillMode=process

[Install]
WantedBy=default.target
```

`systemctl --user enable --now workspacer`, and `loginctl enable-linger` if it
should run while you are logged out. A user service does not read your shell
profile, so provider CLIs outside the default `PATH` need an `Environment=PATH=…`
line.

### With the desktop app

The app runs its own hub, and stops its agents when it quits.

- **With `workspacer service install`.** The app's hub is a service: `run` uses it,
  the agent is in the app, and quitting the app stops nothing. The rest of this
  section is about doing without it.

- **App open, no other hub.** `run` uses the app's hub, so the agent appears in the
  app at once. The CLI warns that quitting the app pauses it.
- **Background hub running.** `run` uses that one. The agents survive the app, and
  `link-app` (once) lists them in the app as a linked machine called "background".
- **Work that must outlive the app.** Run `serve --detach` before opening the app,
  or attach the app to the running hub with `wks-native` without `--local`.

The CLI does not move agents between hubs, and does not start a background hub
while the app is open: the two would contend for port 7895.

`wks-tui` and `/m-next` on the same hub need nothing: they list every session.

## Waiting, output and exit codes

`run` returns as soon as the launch is accepted. Stdout then carries only the
short id, so `id=$(workspacer run …)` works; the hub used, the model, the
permissions and the worktree go to stderr.

| Code | Meaning |
|---|---|
| 0 | Done: the command worked, and with `--wait` the agent finished its turn |
| 1 | Failed: refused, no such agent, or the agent ended or errored |
| 2 | Wrong usage |
| 3 | No hub to talk to, or it refused the credential |
| 4 | The agent needs you: an approval or an answer |
| 124 | `--timeout` passed. The agent keeps running |

`wait` on several agents returns the most serious: 1, then 4, then 124.
Interrupting a waiting command stops the waiting, not the agent.

"Done" means the turn ended, not that the task succeeded. The CLI cannot judge
that; ask the agent to report it in a form the script can check.

`run --wait`, `send --wait` and `resume --wait` print the answer to the message
they sent. Another one that reaches the agent meanwhile, from you or from the hub,
has an answer of its own, which is not printed.

**Prompts** come from the arguments, or stdin when there are none. `-` among the
arguments appends stdin after them. Stdin is not read otherwise, because in CI it
is often open and empty and reading it would hang.

**`--json`** prints one JSON value on stdout (`logs` prints one item per line).
Session rows and transcript items are the hub's own shapes, plus `state` and
`shortId`. Errors stay on stderr, as text.

**Naming an agent.** Any command takes the full id, a unique prefix of at least
four characters, or the name from `--name`, letter case ignored. When several
have the name, it means the running one, else the paused one, and of several like
that the newest; `run` says so when it reuses a name that is still in use. An id
prefix that fits several is refused and lists them.

## How a turn ended

`ps`, its `state` in `--json`, `wait` and `--wait` go by the engine's record of
the last turn (`lastTurn` on a session row). An agent whose turn finished is
`idle`. Otherwise it is `failed` (an error, a missing sign-in, or its process
died), `limit` (a usage limit), `stopped` (you interrupted it), `interrupted`
(it was stopped mid-turn with the app or the hub) or `blocked` (it was refused a
permission without anybody being asked, and nothing worked after that), and `ps` prints the reason
under it. Waiting on any of these returns 1 with that reason.

A turn that did not finish also holds the messages queued behind it: `ps` and
`stop --interrupt` say how many.

An agent that shows nothing for five minutes, with no command running, has "No
activity for N min" under it. One that leaves an interrupt unanswered says so:
`stop` ends it, and a message resumes its conversation.

## Approvals and permissions

An unattended agent that needs an approval **waits**. It is never approved or
denied on a timer. `ps` shows what it wants, phones get the usual notification,
and `run --wait`, `send --wait` and `wait` return 4 with the command that settles
it. An agent whose browser waits for you to allow a site reads `needs site` and
returns 4 as well; you answer that in the desktop app, or on a phone you let do it. `logs --follow` keeps following, since someone else may settle it.

`approve`, `deny` and `answer` name the request the CLI just showed. If the agent
has moved on to another, the hub refuses instead of settling the wrong one.

`--permission-mode` is `ask`, `accept-edits`, `plan`, `auto` or `full-access`.
Codex takes `read-only`, `own-folder`, `ask` or `full-access`, and Copilot only
`ask` and `full-access`; others are refused, not approximated. Without the flag the hub's configured default applies, exactly as
in `launch.spawn` from any other client. Being unattended never widens it: a
script that wants an agent never to stop must say `full-access`. The mode that
took effect is printed by `run` and shown in `ps`, because hub settings such as
`agents.childFullAccess` can change it.

## Launch options

| Option | Default |
|---|---|
| `--cwd DIR` | The current directory. Required for a hub on another machine |
| `--provider` | `claude`, or an installed one where Claude Code is not |
| `--model`, `--effort` | The hub's configured model, the provider's effort |
| `--profile` | Name or id of an account profile. Default: the hub's choice |
| `--worktree` | Off: works in the directory itself |
| `--base BRANCH` | With `--worktree`. The newest commit of the default branch, see below |
| `--name` | Named automatically after its first exchange |

A launch that asks for a worktree and cannot have one **fails**. The hub's other
clients fall back to the main checkout and show a notice; a detached agent has
nobody reading notices, and parallel agents would edit the same files. The CLI
sends `requireWorktree`, a new optional `launch.spawn` key. For a hub too old to
know it, the CLI reads the receipt and stops the session.

A new worktree starts from the remote's newest commit of the default branch when
the directory has that branch checked out and nothing of its own on it, and
otherwise from what is checked out. The CLI prints which: `Starting from
origin/main (abc1234)`. `--base` names another branch, a tag, a commit, or `HEAD`
for the directory as it is. A base that does not exist fails the launch, and a hub
too old for `--base` stops the session. The directory itself is never moved.

If the answer to a launch is lost, the CLI says that an agent may be running and
does not try again.

## Inside an agent

Each launch gets three variables that hold no secret: `WORKSPACER_SESSION_ID`,
`WORKSPACER_HUB_URL` and `WORKSPACER_SESSION_ACCESS_FILE` (the hub's scoped token
store). The CLI looks up that session's own credential there, the one its MCP
tools already use. So:

- access rules, revocation and limits are the hub's, unchanged;
- `run` makes a child session; `send` is marked as from the agent, not the user;
- the owner's credential is never used as a fallback. If the session has none,
  the command fails;
- an agent cannot settle its own request, message itself, or start, stop or link
  the hub.

These keep an agent from acting as you by accident. They are not a sandbox: an
agent with full access to your files can read the owner's credential like any
other program you run.

MCP tools remain the better route for an agent that has them; the CLI is for
scripts an agent runs. A sandboxed Codex session cannot reach the hub from its
shell.

## How it is built

`cli/target.rs` picks the hub, `cli/background.rs` owns the detached one,
`cli/agents.rs` holds the commands, `cli/watch.rs` follows a session and
`cli/transcript.rs` prints one. `tests/background_agents.rs` runs them all
against a real background hub with a fake provider. Launches
go through the function behind the MCP `spawn_agent` tool and then `launch.spawn`;
no launch logic lives in the CLI. Calls use the method's own time budget (six
minutes for a launch), not the 20 seconds of the admin commands.

`jobs` stays the way to run on a schedule. Its spawn action has no worktree
option; `workspacer run --worktree` from cron or a systemd timer does.

## Left out

- Attaching a terminal to a session (`wks-tui` does this).
- Agents on linked machines: `ps` lists one hub; use `--hub`.
- Images, references and reviews of pull requests, which the apps offer.
- Generating a systemd unit for `serve`: paths and `PATH` differ too much to guess.
  `workspacer service` writes one for the desktop app's hub, whose paths are known.
