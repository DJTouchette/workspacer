# ACP agents

Workspacer can run any coding agent that speaks the
[Agent Client Protocol](https://agentclientprotocol.com) (ACP) over stdio. You
add them in the native app, or in the hub's `config.yaml`. Each one then shows
up in the New Agent picker, in `launch.providers` and in the MCP `spawn_agent`
tool, beside Claude, Codex and Antigravity.

The built-in Antigravity provider uses the same ACP client. ACP agents get the
same session handling as Antigravity: approvals, plans, tool cards, cancel and
resume.

## Configuring an agent

In the native app, open Settings → Providers → **Your own agents** and choose
**Add an agent**. Give it a name and the command that starts it, then its
arguments and environment variables, one per line. **Test** starts the agent,
says whether it answers and which models it offers, and stops it again; if it
does not answer, you see its last output. Once saved, the values of environment
variables are not shown again: type a new value to replace one, or remove it.

The form writes this to `config.yaml`:

```yaml
acp:
  agents:
    - id: gemini            # what a launch names (acpAgent)
      name: Gemini CLI      # what the picker and session rows show
      command: gemini       # a name on PATH, an absolute path, or ~/...
      args: ["--experimental-acp"]
      env:
        GEMINI_MODEL_HINT: fast
```

- `id` is required and must be unique. `name` defaults to the id.
- `command` is run directly with `args` as its argv. Nothing goes through a
  shell, so quoting, pipes and `$VARS` are passed literally.
- `command` must be a name found on the hub's `PATH`, an absolute path, or a
  path under your home directory written as `~/...`. A relative path such as
  `./agent` or `bin/agent` is refused, because it would depend on each
  session's working directory.
- `env` is added to the agent's environment.

`env` values are the hub owner's alone. `config.get`, `config.reload`, the
result of `config.save` and the MCP `get_config` tool show every other caller
(a view or operator token, a phone, an agent, a catalog relay) each `env` key
with the value `<redacted>`. A save that sends `<redacted>` back for a key
keeps the value stored for that key of the same agent id. Even so, prefer
putting keys where the agent's own CLI reads them, such as its login or its
own config file: `config.yaml` is a plain file on the hub's machine, and
the agent can read its own environment.

`acp` is host-trusted. A `config.save` that comes over the hub bus (a remote or
web client, a plugin, or an agent through the MCP tools) has its `acp` section
removed before the save. Only the hub owner can add or change an agent, in
Settings or by editing `config.yaml`. Launches name an agent only by `id`. The command, args and env always come from this config, never
from the request.

The engine is the trust boundary below the hub, as for every provider. Its
loopback `/sessions/spawn-managed` endpoint takes the resolved `bin`, `args`
and `env` from its caller and runs them; it trusts that caller (the hub that
owns it, on the same machine) to have resolved them from `acp.agents`.
Model discovery (`/providers/acp/models?agent=<id>`) carries only the id and
resolves it through the hub, never from the request.

## Starting one

- **Native app:** the New Agent harness menu lists configured agents by name,
  after Claude, Codex and Antigravity. An agent whose command is not on the
  hub's machine says "Command not found on the hub". ACP agents start only on this hub, right away: they cannot be
  queued or sent to a peer.
- **Bus:** `launch.spawn` with `provider: "acp"` and `acpAgent: "<id>"`. An
  empty or unknown id is refused. The launch records `settings.acpAgent` and
  `settings.acpAgentName`, and a resume relaunches the same agent.
- **MCP:** `spawn_agent` with `provider: "acp"` and `acpAgent`.
  `list_providers` returns one `acp` row per agent, with `acpAgent`, `name` and
  whether its command was found.
- **Models:** `launch.models` with `provider: "acp"` and `acpAgent` runs a
  short handshake with that agent and lists the models it reports. An agent
  that reports none gets one `default` row. The list is cached; `test: true`
  starts the agent each time and quotes its stderr when it does not answer,
  and is refused to anyone but the hub's owner.

## What Workspacer sends

- `initialize` with `protocolVersion: 1` and
  `clientCapabilities: {fs: {readTextFile: false, writeTextFile: false}, terminal: false}`.
  The agent reads and writes files itself. An agent that leaves out
  `protocolVersion` is treated as version 1. An agent that answers with any
  other version ends the session with an error that names that version.
- `initialize` and `session/new` must be answered within 45 seconds in all.
  An agent that has not started its session by then is stopped, and the
  session shows an error with the agent's name and its last stderr output
  (for example a login prompt it is waiting on). A `session/load` or
  `session/resume` replays the whole history, so it has no overall limit: it
  is stopped, with the same kind of error, only when the agent sends nothing
  for 2 minutes.
- `session/new` with the Workspacer MCP tools (`workspacer`, plus
  `workspacer_ask` for questions) as `{name, type: "http", url, headers: []}`
  entries, but only when the agent advertises `mcpCapabilities.http`. If it
  does not, the session gets no tools and shows a notice saying so.
- Role instructions (the skills pointer, result contracts) go in front of the
  first prompt of each fresh session. ACP has no system-prompt channel.
- The launch's model and access mode. When they differ from what the agent
  reports, Workspacer sends `session/set_model` (or the model config option) and
  `session/set_mode`.

## Access modes

The picker offers Claude's access modes, and they map onto the agent's own
modes by id or by alias:

| Workspacer       | Agent mode ids it matches                         |
|------------------|---------------------------------------------------|
| Ask to approve   | `default`, `ask`, `normal`, `manual`              |
| Accept edits     | `acceptEdits`, `accept-edits`, `edit`, `edits`    |
| Auto             | `auto`, `agent`                                   |
| Plan mode        | `plan`, `architect`, `read-only`, `readonly`      |
| Full access      | `bypassPermissions`, `bypass`, `yolo`, `full-access` |

If an agent has no mode for "Ask to approve", asking again returns it to the
mode it started in. If it started in a mode that skips approvals, or it cannot
go back, Workspacer says so and asks you to restart the session.

Approvals use the agent's own options (`allow once`, `allow always`,
`reject`). "Approve" picks the agent's one-time option only. If the agent
offers none, the request is answered `cancelled` and the session shows a
notice; it is never answered with an "always" option you did not pick.
Stopping a turn sends `session/cancel` and answers any approval still open
with `cancelled`.

In the native app, a new ACP agent launch starts in "Ask to approve", whatever the default
access chosen for Claude or Codex. Workspacer records the approval handling
in force (and a mode switch on its way to the agent) in the session's
`~/.workspacer/acp-sessions/` file, so after Workspacer restarts and picks a
running agent up again, a session switched to "Ask to approve" keeps asking.
If that record is missing, unreadable or was never written (for example by
an older release), Workspacer approves nothing on its own and does not fall
back to the launch's access level. It shows a notice: the session asks
before each tool call, or, when the agent is in its own full-access mode
(such as `full-access` or `bypassPermissions`), the notice names that mode,
because the agent then runs tool calls without asking. The record
is readable by your user only (`0600`, in a `0700` directory). If it was cut
short, Workspacer keeps the agent session id it can still read, so a resume
still finds the session.

## Resume

When the agent advertises `loadSession`, a resume uses `session/load` and the
agent replays the conversation. When it advertises `sessionCapabilities.resume`,
the resume uses `session/resume`. Otherwise the resume starts a fresh agent
session and shows a notice. Workspacer keeps the mapping from its session id
to the agent's in `~/.workspacer/acp-sessions/`.

## Limits

- A line from the agent longer than 8 MiB is dropped (with a warning in the
  engine log), and stderr lines are cut to 4 KiB, so an agent cannot exhaust
  the engine's memory with output that never ends a line.
- Updates (`session/update`) that name a different ACP session than the one
  the session runs are ignored.

## Usage

Token counts come from what the agent reports. Cost is unknown unless the agent
reports it in US dollars.

## Pi

Pi stays refused for Workspacer spawns. It has no MCP bridge, and its ACP
wrapper does not take `mcpServers`, so it cannot receive Workspacer's tools.
