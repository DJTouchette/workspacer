# ACP agents

Workspacer can run any coding agent that speaks the
[Agent Client Protocol](https://agentclientprotocol.com) (ACP) over stdio. You
list the agents in the hub's `config.yaml`. Each one then shows up in the New
Agent picker, in `launch.providers` and in the MCP `spawn_agent` tool, beside
Claude, Codex and Antigravity.

The built-in Antigravity provider uses the same ACP client. ACP agents get the
same session handling as Antigravity: approvals, plans, tool cards, cancel and
resume.

## Configuring an agent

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

**Do not put secrets in `env`.** The whole config is returned by the
`config.get` bus method and by the MCP `get_config` tool, so any API key you put
in `env` can be read by connected clients and by agents. Put keys where the
agent's own CLI reads them instead, for example its login or its own config
file.

`acp` is host-trusted. A `config.save` that comes over the hub bus (a remote or
web client, a plugin, or an agent through the MCP tools) has its `acp` section
removed before the save. Only the hub owner can add or change an agent, by
editing `config.yaml` or through the hub's own process. Launches name an agent
only by `id`. The command, args and env always come from this config, never
from the request.

## Starting one

- **Native app:** the New Agent harness menu lists configured agents by name,
  after Claude, Codex and Antigravity. An agent whose command is not on the
  hub's machine says "Command not found on the hub". With no agents
  configured, the menu shows one row that points at `acp.agents` in
  `config.yaml`. ACP agents start only on this hub, right away: they cannot be
  queued or sent to a peer.
- **Bus:** `launch.spawn` with `provider: "acp"` and `acpAgent: "<id>"`. An
  empty or unknown id is refused. The launch records `settings.acpAgent` and
  `settings.acpAgentName`, and a resume relaunches the same agent.
- **MCP:** `spawn_agent` with `provider: "acp"` and `acpAgent`.
  `list_providers` returns one `acp` row per agent, with `acpAgent`, `name` and
  whether its command was found.
- **Models:** `launch.models` with `provider: "acp"` and `acpAgent` runs a
  short handshake with that agent and lists the models it reports. An agent
  that reports none gets one `default` row.

## What Workspacer sends

- `initialize` with `protocolVersion: 1` and
  `clientCapabilities: {fs: {readTextFile: false, writeTextFile: false}, terminal: false}`.
  The agent reads and writes files itself. An agent that leaves out
  `protocolVersion` is treated as version 1. An agent that answers with any
  other version ends the session with an error that names that version.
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
`reject`). Stopping a turn sends `session/cancel` and answers any approval
still open with `cancelled`.

## Resume

When the agent advertises `loadSession`, a resume uses `session/load` and the
agent replays the conversation. When it advertises `sessionCapabilities.resume`,
the resume uses `session/resume`. Otherwise the resume starts a fresh agent
session and shows a notice. Workspacer keeps the mapping from its session id
to the agent's in `~/.workspacer/acp-sessions/`.

## Usage

Token counts come from what the agent reports. Cost is unknown unless the agent
reports it in US dollars.

## Pi

Pi stays refused for Workspacer spawns. It has no MCP bridge, and its ACP
wrapper does not take `mcpServers`, so it cannot receive Workspacer's tools.
