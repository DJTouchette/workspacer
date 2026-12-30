# Other agents as tools (`workspacer mcp`)

A Claude Code or Codex that Workspacer did not start can hand work to another
agent. In a plain `claude` in a terminal, "have Codex review this" starts a
Workspacer [Session](../.rivet/context/paradigms/ubiquitous-language.md) on Codex
and brings its answer back.

It is an extra. The caller's own subagents stay as they are.

## Install

```bash
workspacer mcp install    # adds it to your Claude Code and Codex
workspacer mcp remove     # takes it out again
```

It needs `workspacer` on your `PATH` or run by its full path, and it works for each of
the two clients it finds on the `PATH`. New conversations then have the tools; ask for
another agent in your own words. Run `install` again if you move Workspacer.

The entry is called `workspacer-agents`, in your user settings. Each client writes its
own file, so your other servers stay as they are: `claude mcp add-json` for Claude Code,
and its app server's `config/value/write` for Codex, because `codex mcp add` cannot set
a time limit. The entry carries a limit of a day for one call (see
[Waiting](#waiting)). A `--config-dir` or `--hub` given to `install` is kept in it; a
credential is refused, because it would end up in another program's settings; set
`HUB_TOKEN` where you start the client instead.

Your client asks before it uses the tools, by its own rules. `install` allows nothing
for you. `codex exec` cannot ask, so it refuses `start`, `send` and `stop` until you allow
them in `~/.codex/config.toml`; a later `install` keeps that:

```toml
[mcp_servers.workspacer-agents.tools.start]
approval_mode = "approve"
```

For another MCP client, the command is `workspacer mcp`.

## The tools

`workspacer mcp` is an MCP server over stdio with six tools:

| Tool | Does |
|---|---|
| `start` | Start an agent on a task and return its reply. Takes the agent, model, effort, directory, name and a worktree |
| `send` | Send a follow-up and return the reply |
| `wait` | Wait until an agent finishes or needs the user, and return its reply |
| `list` | List agents, and what those that wait for the user want |
| `read` | The last reply, or the transcript, without waiting |
| `stop` | End an agent |

`start` and `send` take `wait: false` to return at once, for several agents side by
side.

The agents are ordinary sessions: they are in the app, on the phone and in
`workspacer ps`. They run on when the caller exits, and any caller can `read` or
`wait` for the result by id or name.

## Which hub

The rules of [the agent commands](background-agents-cli.md#which-hub). `start` also
starts the background hub when none runs, so the desktop app need not be open. The
other tools say that there is none, as the commands do. The credential never reaches
the caller.

A background hub takes the environment of whoever starts it. One started from
Claude Code does not get the variables that name that conversation. One started
from Codex gets only the few variables Codex passes on, so API keys in your shell do
not reach its agents. If you use those, run `workspacer serve --detach` from your
shell first.

## Waiting

A call stays open until the turn ends. It returns early when the agent needs an
approval, an answer or a site allowed, and says what for. A failure says why.

Only the user settles a request. No tool does it, `send` refuses while one waits, and
the answer tells the caller to leave it to the user. `wait` for a request the caller
has been told of goes on until it is settled. None of this is a sandbox: a caller with a shell can
run `workspacer approve` like any program of yours, if you let it.

The server reports progress every ten seconds. What the clients do with a long call:

| | Claude Code 2.1.358 | Codex 0.180 |
|---|---|---|
| While it waits | After two minutes the call moves to the background. Claude goes on and gets the reply when it ends | The turn waits |
| Silence | Fails after 30 minutes; progress resets that | No such limit |
| Limit for the whole call | About 28 hours, or `MCP_TOOL_TIMEOUT`. Progress does not extend it; the server's own `timeout` replaces it | 300 seconds. Progress does not extend it; `tool_timeout_sec` replaces it |

`claude -p` does not move calls to the background: it waits. When a client gives up,
the agent runs on, and `wait` gets the reply.

## Permissions

The caller cannot choose an agent's permissions: `start` has no such setting and
refuses unknown ones. The hub's default mode and limits apply, as for any new
session. `wait`, `list` and `read` are marked read-only. Claude Code and Codex ask you
about the others by their own rules.

## Inside a Workspacer session

Sessions have `spawn_agent` and the rest from their hub, with its rules for children.
There `workspacer mcp` offers no tools, so an agent has one way to start another, and
the ones started from outside cannot use this server to start more.

It knows by `WORKSPACER_SESSION_ID`, which the hub gives every session. Codex passes a
server only the variables its settings name. `install` names it; an entry you write
yourself needs `env_vars = ["WORKSPACER_SESSION_ID"]`, for without it a session's Codex is offered the
tools as if it were outside. A hub run with `--no-mcp` gives its sessions neither its
own tools nor the variable, so there these tools are offered.

## How it is built

`cli/mcp.rs` is a face on the agent commands: `start` is `agents::launch`, `send` is
`agents::message`, and the waiting is `watch::Turn`. `tests/agents_as_tools.rs` runs it
against a real background hub with a fake provider, and the installer against fake
clients. `cli/mcp_install.rs` is the installer. The entry is not called `workspacer`,
because that is the hub's own server in every session it starts, and Codex refuses to
start when one name has both a command and a URL.
