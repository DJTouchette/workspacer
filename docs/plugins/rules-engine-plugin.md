# Rules Engine Plugin — Build Spec

> A workspacer plugin: a tiny always-on **event → action interpreter** sitting on the
> hub bus. "When an agent needs approval, ping me and let me click through to it." "When an agent
> finishes, send my phone a push." The plugin is a **sidecar (the brain)** plus a
> **webview (the rule editor)**.
>
> This doc is self-contained — a fresh session can build the whole thing from it.
> Read §1 first if you don't know the hub yet.

---

## 0. TL;DR

- Build the plugin as its own GitHub repo (installable via “Install from GitHub…”).
- **Sidecar** (Go recommended): connects to the hub bus, subscribes to events,
  evaluates a rule list, and fires actions (call capabilities / emit its own
  events / hit webhooks). It also serves the webview + a small `/rules` HTTP API, and
  persists rules to a JSON file.
- **Webview**: a rule editor (list / add / edit / enable / delete) that reads &
  writes rules via the sidecar's `/rules` API.
- Ship with a handful of **starter rules** (§10).

---

## 1. Background: the workspacer hub + plugin system

**The hub** is the shared Rust backend in `services/hub-rs/`.
It's an event bus + capability router + plugin supervisor that everything connects
to. The native app, the phone client, plugin sidecars and plugin webviews are all
just clients of it. The session engine (claudemon) runs in the same process, and
its session changes reach the bus as `sessions.snapshot`.

- Bus + HTTP listen on **`127.0.0.1:7895`** by default.
- WebSocket bus endpoint: **`ws://127.0.0.1:7895/bus`**.
- Plugins live in **`~/.config/workspacer/plugins/<name>/`**, each with a
  `plugin.json`. `workspacer serve` reads `<configDir>/plugins` (or
  `--plugins-dir <dir>`) and seeds an empty one with the bundled webview
  examples; the native app keeps its own `config/plugins` in its data folder.
- Read `services/hub-rs/MIGRATION.md` for backend ownership and
  `services/hub-rs/src/protocol.rs` for the wire frame vocabulary. The bundled `plugins/examples/editor/`
  is a working **bus-native webview** (it connects to the bus and calls
  capabilities directly from the browser); the workspacer-plugins repos
  (fleet-radar, cost-hud, …) are fuller webview + sidecar references.

**A plugin** = a sidecar process + a manifest declaring what it contributes (panes,
hotkeys, capabilities, events). The hub supervises the sidecar (spawn / health /
restart) and announces the plugin so the UI injects its pane + hotkey.

**Install path:** push the plugin to a public GitHub repo → in workspacer, command
palette → "Install from GitHub…" → `owner/repo`. The hub downloads the tarball,
runs the manifest's `install` command (the build step), and supervises the sidecar.
For local dev, just drop the folder in `plugins/examples/` (dev seeds from there) or in
`~/.config/workspacer/plugins/`.

**Runtime ownership note:** the sidecar runs while its owning hub is running.
That hub is the native app's own or a standalone `workspacer serve`.
The advantage over a webview-only plugin is that rules can fire **even when the
rules pane is closed**. This build spec does not establish deployment uptime.

---

## 2. Architecture: why the brain is the sidecar

A webview pane only runs **while it's open**. Rules must keep firing in the
background while you look at other panes — so the evaluation engine lives in the
**sidecar** (the supervised server process), which stays alive while the plugin is
installed. The webview is only the config screen.

```
   ┌───────────────────────────── rules-engine plugin ──────────────────────────┐
   │  sidecar (Go, always-on)                          webview (editor, on-open) │
   │  • WS client → hub bus                             • lists / edits rules     │
   │  • subscribes sessions.* ui.* ...                  • GET/POST sidecar /rules │
   │  • evaluates rules on each event                   • served by the sidecar   │
   │  • actions: call capability / emit its own event /                           │
   │             HTTP webhook                                                     │
   │  • persists rules.json; polls sessions.snapshots (cost)                             │
   └──────────────────────────────────────────────────────────────────────────────┘
                 │ ws://127.0.0.1:7895/bus                  │ http://127.0.0.1:<port>/rules
                 ▼                                          ▼
              HUB BUS  ◀── sessions.snapshot (hub), ui.* (Electron app), ...
                       ──▶ capability calls / its own events
```

The webhook action is a second reason the brain is the sidecar: a webview is
CORS-boxed, but the sidecar process can POST to any external service (ntfy / Slack /
Pushover → your phone).

---

## 3. Bus protocol (what the sidecar speaks)

Open one WebSocket to `ws://127.0.0.1:7895/bus`. Exchange JSON frames.

**Client → hub:**
```jsonc
{ "op": "subscribe",   "topics": ["sessions.*", "ui.*"] }
{ "op": "unsubscribe", "topics": ["ui.*"] }
{ "op": "publish",     "event": { "type": "rules.fired", "source": "rules-engine", "data": { "rule": "…", "sessionId": "…" } } }
{ "op": "call",        "id": "c1", "method": "notifications.post", "params": { "title": "…", "body": "…", "sessionId": "…" } }
{ "op": "register",    "methods": ["workspacer.rules-engine.list"] }   // optional; a plugin's methods live under its own id
```

**Hub → client:**
```jsonc
{ "op": "hello" }
{ "op": "subscribed", "topics": ["sessions.*","ui.*"] }
{ "op": "event",  "event": { "id":"ev-12", "type":"sessions.snapshot", "source":"brain", "time":"…", "data":{…} } }
{ "op": "result", "id": "c1", "result": { … } }      // reply to your call
{ "op": "error",  "id": "c1", "error": "no provider for notifications.post" }
```

- **Event envelope:** `{ id, type, source, time, data }`. The hub stamps `id`/`time`.
- **Topic patterns:** exact (`sessions.snapshot`), namespace wildcard (`sessions.*`),
  or `*` (everything).
- **Calls** are request/reply correlated by your chosen `id`. For fire-and-forget
  actions you can ignore the `result`. Capabilities are provided by the hub
  itself and by plugins that `provides` them. A `--hub-only` hub has no session
  engine, so a session method errors with `no provider` until something
  registers it; handle that gracefully.

---

## 4. The rule vocabulary: what's actually on the bus today

### Events you can trigger on

| Event `type` | `source` | `data` fields | Meaning |
|---|---|---|---|
| `sessions.snapshot` | `brain` | the whole session row: `sessionId`, `mode`, `cwd`, `last_event`, `statusLine`, … | A session's row changed. Sent on every change, not only on transitions. |
| `ui.pane.opened` / `ui.pane.closed` / `ui.pane.focused` | `workspacer.ui` | `paneId`, `type`, `workspaceId`, `tabId` | UI pane lifecycle/focus (Electron app only) |
| `ui.tab.focused` / `ui.workspace.focused` | `workspacer.ui` | `tabId` / `workspaceId` | Focus changes (Electron app only) |
| `plugin.loaded` / `plugin.unloaded` | `hub` | manifest / `{id}` | Plugins (un)installed |
| `sidecar.running` / `sidecar.healthy` / `sidecar.crashed` / … | `supervisor` | `name`, `state`, `pid` | Plugin sidecar lifecycle |
| `command.*` | host / `mcp-facade` | per command | Window requests from the host or an agent's MCP UI tools. You can match them; you cannot publish them (below). |

**`sessions.snapshot` decoding** (the workhorse):
- `mode` ∈ `unknown` | `input` | `responding` | `approval` | `question` | `stopped`
  - `approval` → waiting on a tool-permission yes/no → **"needs approval"**
  - `question` → asking the user a multiple-choice question → **"needs input"**
  - `input` → back at the prompt → **"idle / your turn / finished"**
  - `responding` → actively working
  - `stopped` → session ended
- `last_event` = the latest raw Claude Code hook name (`SessionStart`, `UserPromptSubmit`,
  `PreToolUse`, `PostToolUse`, `Stop`, `SessionEnd`, `Notification`, …). Match
  `last_event == "Stop"` for "finished a turn".
- The row is re-sent on every change (usage, status line, tool counts), so a
  field you match can arrive many times with the same value. §7 shows how the
  engine turns that into one firing per transition.

### Capabilities you can call (actions)

| Method | params | returns | notes |
|---|---|---|---|
| `sessions.snapshots` | `{}` | `[{ sessionId, cwd, state, model, contextTokens, contextLimit, costUSD }]` | The roster + live cost/context. **Poll this** for cost-threshold rules (see below). |
| `sessions.sendMessage` | `{ sessionId, text }` | `{ ok, mode? }` | Send a prompt to an agent (only succeeds when it's at an input prompt). |
| `notifications.post` | `{ title, body, sessionId? }` | `{ ok }` | A notice in the native app's window, and an OS notification while the window is unfocused. With `sessionId`, clicking it opens that session. |

### Window commands are not yours to publish

`command.*` topics (`command.focus_agent`, `command.open_pane`,
`command.open_spawn_dialog`, `command.run_action`, ...) ask the person's window to
do something. The hub accepts them only from the host itself and from the MCP UI
tools an agent calls with a triage or operator credential (`focus_agent`,
`open_pane`, `open_browser`, `open_spawn_dialog`, `run_ui_action`); it refuses
them from a plugin token, so a rule cannot steer the window. To bring the person
to a session, `notify` with its `sessionId`: clicking the notice opens it.

### Cost/usage rides the session row

Per-agent **cost/context** arrive in the row's `statusLine` when the provider
reports one, so a threshold rule can match `sessions.snapshot` with a `where` on
that field. This spec keeps a simpler path for cost rules: **poll
`sessions.snapshots` on a timer** (e.g. every 15–30s) and evaluate threshold rules
against the result, which also covers rows that have not changed lately.

---

## 5. Rule schema

`rules.json` is an array of rules:

```jsonc
{
  "id": "approve-ping",
  "name": "Ping me on approvals",
  "enabled": true,

  // TRIGGER
  "when": {
    "event": "sessions.snapshot",            // event type, or a wildcard like "sessions.*"
    "match": { "mode": "approval" },        // shallow equality on event.data (AND of all keys)
    "where": [                              // optional richer conditions (AND)
      { "path": "data.cwd", "op": "contains", "value": "worky" }
    ]
  },

  // ACTIONS (run in order)
  "do": [
    { "type": "notify",  "title": "Needs approval", "body": "{{data.cwd}}", "sessionId": "{{data.sessionId}}" }
  ],

  // GUARDS
  "cooldownMs": 5000,                        // min gap between firings of this rule
  "once": false                             // if true, fire at most once per (rule, sessionId)
}
```

- **`when.match`** — shallow key/value equality on `event.data`. All keys must match.
- **`when.where`** — optional list of `{ path, op, value }` for richer checks.
  `path` is dotted into the event (`data.usage.costUSD`). `op` ∈ `eq` `ne` `gt`
  `lt` `gte` `lte` `contains` `regex`. All AND together.
- **Templating** — any action string may contain `{{path}}` (e.g. `{{data.sessionId}}`,
  `{{type}}`), interpolated from the matched event.
- **Cost rules** are special: they trigger off the internal `sessions.snapshots` poll, so
  use `"event": "agents.poll"` (a synthetic event the engine emits per agent each
  poll cycle, with `data` = one agent's list entry). See §7.

---

## 6. Action types → bus operations

| `do[].type` | fields | sidecar does |
|---|---|---|
| `notify` | `title`, `body`, `sessionId?` | `call notifications.post {title, body, sessionId}` |
| `sendMessage` | `sessionId`, `text` | `call sessions.sendMessage {sessionId, text}` |
| `emit` | `event` (type), `data` | `publish { type: event, source: "rules-engine", data }` |
| `webhook` | `url`, `method?`, `headers?`, `body?` | HTTP request from the sidecar (ntfy/Slack/Pushover/…) |

There is no `command` action: the hub refuses `command.*` from a plugin (§4).
All string fields support `{{…}}` templating. `emit`/`webhook` are
fire-and-forget; `notify`/`sendMessage` ignore the capability result (but log errors,
e.g. `no provider` when the app side is down).

---

## 7. Evaluation semantics

```text
on each bus event ev:
  for rule in rules where rule.enabled:
    if ev.type does not match rule.when.event (pattern): continue
    if not all rule.when.match[k] == ev.data[k]:          continue
    if ev.type == "sessions.snapshot" and rule.when.match
       and all rule.when.match[k] == prev[ev.data.sessionId][k]: continue  # no transition
    if not all rule.when.where conditions pass:           continue
    key = rule.id + (ev.data.sessionId or "")
    if rule.once and fired.has(key):                      continue
    if now - lastFired[rule.id] < rule.cooldownMs:        continue
    for action in rule.do: run(action, ev)
    lastFired[rule.id] = now; if rule.once: fired.add(key)
  if ev.type == "sessions.snapshot": prev[ev.data.sessionId] = ev.data

every POLL_INTERVAL (e.g. 20s):
  agents = call sessions.snapshots
  for a in agents:
    feed a synthetic event { type:"agents.poll", data: a } through the same loop
```

- **Edges come from `prev`:** `sessions.snapshot` re-sends the row on every
  change, so the engine keeps each session's last row and fires a `match` rule
  only when a field it names changes value. "Entered approval" then fires once,
  not on every usage update while the approval waits.
- **Cooldown + once** prevent spam (critical for `agents.poll` cost rules, which
  would otherwise refire every cycle — use `once` keyed by sessionId, or a high
  cooldown).
- **Templating** resolves against the triggering event (`ev`).
- **Composition:** `emit` lets one rule fire a custom event that another rule's
  `when.event` matches — rules-of-rules.

---

## 8. Plugin layout + manifest

```
rules-engine/
├── plugin.json
├── main.go            # sidecar: bus client + rule engine + /rules API + static server
├── go.mod             # requires github.com/coder/websocket
├── rules.json         # default/starter rules (also where edits persist)
└── web/index.html     # the rule-editor webview
```

`plugin.json`:
```json
{
  "id": "workspacer.rules-engine",
  "name": "Rules Engine",
  "apiVersion": "1",
  "server": { "command": "./rules-engine", "args": ["--port", "9120"], "port": 9120, "health": "/health" },
  "install": ["go", "build", "-o", "rules-engine", "."],
  "panes":   [{ "type": "workspacer.rules-engine", "title": "Rules", "icon": "⚙", "path": "/", "scope": "global" }],
  "hotkeys": [{ "id": "open-rules", "default": "ctrl+shift+r", "command": "open-pane:workspacer.rules-engine" }],
  "consumes": ["sessions.snapshot", "ui.*"],
  "capabilities": ["sessions.snapshots", "sessions.sendMessage", "notifications.post"]
}
```

Notes:
- `install` runs once post-clone (the hub runs it in the plugin dir). For a
  zero-build alternative, write the sidecar in Node/Python and set `server.command`
  accordingly (no `install`).
- `scope: "global"` → the Rules pane lives in the Overview workspace (it's
  cross-agent). Persist `rules.json` next to the binary (the plugin dir) or in
  `~/.config/workspacer/rules-engine/`.

---

## 9. Implementation plan

**Sidecar (`main.go`):**
1. Flags: `--port`. Resolve rules file path (alongside binary).
2. HTTP server: `GET /health`, `GET /rules`, `PUT /rules` (replace list), static
   files from `web/` at `/`.
3. Bus client (coder/websocket): connect to `ws://127.0.0.1:7895/bus`, on open send
   `subscribe {topics:["sessions.*","ui.*","command.*"]}`, reconnect with backoff.
4. Rule engine: load rules, the eval loop (§7), action runner (§6), template
   interpolation, cooldown/once state. A `call(method, params)` helper that sends a
   `call` frame with a fresh id and (optionally) waits for the `result` by id.
5. Poll loop: every 20s, `call sessions.snapshots`, feed `agents.poll` synthetic events.

**Webview (`web/index.html`):** a single page (mirror the bundled
`plugins/examples/editor/` webview's style) that `GET /rules` on load, renders the list with enable toggles + delete, an
"Add rule" form (event dropdown, match key/value rows, action builder), and `PUT
/rules` on save. It does NOT need a bus connection — it talks to the sidecar's HTTP
API. (Optionally also subscribe to the bus to show a live "recent firings" log if
the engine `emit`s a `rules.fired` event per action.)

**Milestones:**
1. Sidecar connects + logs every event (prove subscription).
2. Rule eval + `notify`/`emit` actions, hardcoded rules.
3. `/rules` API + persistence + webhook + sendMessage + poll/cost.
4. Webview editor.
5. Starter rules + README; publish to GitHub for install-from-URL.

---

## 10. Starter rules (ship these in `rules.json`)

```jsonc
[
  { "id": "needs-approval", "name": "Notify on approvals (click opens the session)", "enabled": true,
    "when": { "event": "sessions.snapshot", "match": { "mode": "approval" } },
    "do": [ { "type": "notify", "title": "Agent needs approval", "body": "{{data.cwd}}",
              "sessionId": "{{data.sessionId}}" } ],
    "cooldownMs": 4000 },

  { "id": "needs-input", "name": "Notify on questions", "enabled": true,
    "when": { "event": "sessions.snapshot", "match": { "mode": "question" } },
    "do": [ { "type": "notify", "title": "Agent has a question", "body": "{{data.cwd}}" } ],
    "cooldownMs": 4000 },

  { "id": "finished", "name": "Notify when an agent finishes a turn", "enabled": false,
    "when": { "event": "sessions.snapshot", "match": { "last_event": "Stop" } },
    "do": [ { "type": "notify", "title": "Agent finished", "body": "{{data.cwd}}" } ],
    "cooldownMs": 8000 },

  { "id": "over-budget", "name": "Warn when an agent passes $5", "enabled": false,
    "when": { "event": "agents.poll", "where": [ { "path": "data.costUSD", "op": "gt", "value": 5 } ] },
    "do": [ { "type": "notify", "title": "Agent over budget", "body": "{{data.cwd}} — ${{data.costUSD}}" } ],
    "once": true },

  { "id": "phone-on-approval", "name": "Push to phone on approval (edit URL)", "enabled": false,
    "when": { "event": "sessions.snapshot", "match": { "mode": "approval" } },
    "do": [ { "type": "webhook", "method": "POST", "url": "https://ntfy.sh/YOUR-TOPIC",
              "body": "Agent in {{data.cwd}} needs approval" } ],
    "cooldownMs": 10000 }
]
```

---

## 11. Testing (headless)

The bus + a fake provider are enough to test the whole engine without the app:

1. From the repository root, run `make build-cli`, then
   `services/hub-rs/target/release/workspacer-rust serve --hub-only --host 127.0.0.1 --hub-port 7895`
   (use `.exe` on Windows). Use isolated config/data directories and an unused
   port for a fixture; do not run beside an existing owner on 7895. This starts
   the control plane without an engine, so the fake provider below owns its methods.
   Retain the reported pairing token for authenticated fixture connections.
2. Start the sidecar pointed at it.
3. From a throwaway WS client (Node `ws` or a Go test): connect, **`register`** the
   methods `sessions.snapshots` / `notifications.post` / `sessions.sendMessage` and answer
   `call` frames (standing in for the engine a `--hub-only` hub lacks) — see
   `services/hub-rs/tests/bus_remaining.rs` and the `*_smoke.mjs` patterns in git history.
4. **`publish`** `sessions.snapshot` events (rows with a `sessionId` and various
   `mode`s, over a connection using the reported pairing token, since the topic
   is host-owned) and assert the
   sidecar fires the right actions (your fake provider records the `notifications.post`
   calls, and that the approval rule's call carries the row's `sessionId`).
5. For cost rules, have the fake `sessions.snapshots` return an agent with `costUSD > 5`
   and assert one (not repeated) `notify`.

Mirror the bus-native pattern in the bundled examples (`plugins/examples/*`) and the
workspacer-plugins repos.

---

## 12. Open questions / future

- **Event-driven cost rules:** `sessions.snapshot` rows already carry the status
  line (cost, context %) when the provider reports one; matching those rows with
  edge detection on the threshold would let the poll loop go away.
- **Rules authored by Claude:** once the MCP façade lands (Claude as a bus client),
  Claude could add/inspect rules via a capability — e.g. "set up a rule to notify me
  when this agent finishes."
- **Persistence location & multi-profile:** decide whether rules live in the plugin
  dir or `~/.config/workspacer/`.
- **Safety:** `sendMessage`/`webhook` actions act autonomously — consider a global
  "rules paused" switch and an audit trail (`emit rules.fired`).

---

## References

- `services/hub-rs/MIGRATION.md` — backend ownership and validation; `services/hub-rs/src/protocol.rs` — wire frame vocabulary.
- `plugins/examples/editor/` — bus-native, origin-isolated webview plugin to copy.
- `plugins/examples/clock-plugin/` — minimal self-contained plugin (manifest + static webview).
- `services/hub-rs/src/protocol.rs`, `runtime.rs` and `server.rs` — frames, capability routing and HTTP/WebSocket adapters; `services/hub-rs/tests/bus_remaining.rs` for test patterns.
- `sessions.stateChanged`, which older plugins consume, was bridged from claudemon's event stream by the hub-only link the Electron app used; that link was removed with the app and the event retired (`contracts/backend-capabilities.json`, `droppedEvents`). Each session's `sessions.snapshot` row carries the same `mode`, and `last_event` for the hook name.
- `services/hub-rs/src/plugins/` — manifest schema (`manifest.rs`) and installer (`install.rs`).
- Capability providers (what `sessions.snapshots` etc. return): `services/hub-rs/src/services/sessions/`.
- The native app's listener for window requests (`command.*`, from the host and the MCP UI tools) and for notices (`notifications.posted`): `apps/native/src/shell/ui_requests.rs`. Who may publish a topic: `Identity::may_publish` in `services/hub-rs/src/auth.rs`. The `ui.*` emitter was the Electron renderer's, and its source left this repository with the app.
