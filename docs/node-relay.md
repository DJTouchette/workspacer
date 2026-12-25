# Running a Node (the provider relay)

A **Node** is a machine that runs agents for a hub somewhere else. It keeps no
jobs, linked machines, plugins or phones of its own: the central hub has those,
and the Node's sessions show up on it as its own. To see two machines that each
stay a whole Workspacer, link them instead
([hub federation](hub-federation.md)).

Both machines must run the same Workspacer release.

## On the central hub

The Node needs two credentials, made on the central hub's machine:

```sh
# 1. For the Node to offer its sessions.
workspacer token create --scope provider --label node-gpu

# 2. For what the Node's agents ask of the hub.
workspacer token create --scope operator --label node-gpu-caller
workspacer token facade-authority --label node-gpu-caller --enabled true
```

The last command is the step that is easy to miss. It lets the relay say which
of its agents is asking; without it the Node does not start. Never give a Node
the hub's own host token.

## On the Node

Save each token in a file only you can read, then start it:

```sh
workspacer serve \
  --upstream wss://hub.example.ts.net/bus \
  --upstream-token-file ~/.config/workspacer/node.token \
  --upstream-caller-token-file ~/.config/workspacer/node-caller.token \
  --node-id gpu
```

- Leave the MCP facade on (no `--no-mcp`): the Node's agents reach the hub
  through it.
- `--jobs-file`, `--peers-file`, `--plugins-dir`, `--nodes-file` and
  `--push-dir` are refused here. Set those on the central hub.
- `--node-id` is how placement and the Hosts page name this machine.

## When it does not start

| It says | Do this on the central hub |
|---|---|
| `may not act for this machine's agents yet` | `workspacer token facade-authority --label <label> --enabled true` |
| `is the upstream hub's own` | make an operator token for the relay; don't reuse the host token |
| `has … access; it needs an operator token` | the two token files are swapped, or the second token was made with another scope |
| `runs an older Workspacer` / `runs a newer Workspacer` | update both to the same release |

`providerRelay.status` on the Node gives the link's state and reason later on.
