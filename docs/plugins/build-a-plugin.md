# How to build a Workspacer plugin

> Plugins do not work in the native app yet, so this guide is not on the website.
> It was the `build-plugin.html` page there. The hub side it describes exists.

## What a plugin can do

A plugin is a folder with a `plugin.json` manifest and a small program of your own, in any language. The hub starts the program, keeps it running, and connects it to the same bus every Workspacer client uses. With that, a plugin can:

- **give every agent new tools**. Search your tracker, ask your staging server, roll a die. Agents see them beside the built-in Workspacer tools.
- **watch and drive sessions**. React when an agent needs approval, send a message, start an agent, post a notification.
- **answer methods** that other plugins and clients can call.
- **prepare Claude Code and Codex launches**, for example to route them through a proxy. See launch integrations.

### Where it works

The hub runs plugins, so they work the same in the native app and under `workspacer serve`. Three things to know before you start:

- **Plugins have no screen.** Neither the native app, the phone page nor the terminal client draws anything a plugin contributes. The manifest can still declare panes and widgets, but nothing shows them today. See panes and widgets.
- **There is no plugin manager in the app.** You install a plugin by copying its folder or with one HTTP request, and change its settings the same way. See installing.
- **A plugin belongs to one hub.** It serves the agents of the machine it runs on. It hears about sessions on linked machines, but cannot call methods there.

### Trust

Enabling a plugin trusts its code with your machine. It runs as you, with no sandbox, and it can approve requests and start agents. What the manifest lists under `capabilities` tells people what the plugin uses. It does not limit it.

## Your first plugin

This one gives every agent a tool that rolls a die. It is two files, needs Node 22 and has no dependencies.

### 1. The folder

```
my-hello/
  plugin.json
  server.mjs
```

### 2. The manifest

```json
{
  "id": "example.hello",
  "name": "Hello",
  "apiVersion": "1",
  "version": "1.0.0",
  "server": { "command": "node", "args": ["server.mjs"] },
  "provides": ["example.hello.roll"],
  "tools": [{
    "name": "roll_die",
    "description": "Roll a die and return the number.",
    "inputSchema": { "type": "object", "properties": { "sides": { "type": "integer" } } },
    "method": "example.hello.roll"
  }]
}
```

`apiVersion` must be the string `"1"`. `server` is the program to run. `provides` names the bus method it answers, which has to start with the plugin's own id. `tools` turns that method into a tool for agents.

### 3. The program

```js
// server.mjs: Node 22 or newer, no dependencies
const ws = new WebSocket(`${process.env.HUB_URL}?token=${encodeURIComponent(process.env.HUB_TOKEN)}`);
const send = (frame) => ws.send(JSON.stringify(frame));

ws.addEventListener('open', () => {
  send({ op: 'register', methods: ['example.hello.roll'] });
});
ws.addEventListener('message', (message) => {
  const frame = JSON.parse(message.data);
  if (frame.op === 'call' && frame.method === 'example.hello.roll') {
    const sides = frame.params?.sides ?? 6;
    send({ op: 'result', id: frame.id, result: { rolled: 1 + Math.floor(Math.random() * sides) } });
  }
});
ws.addEventListener('close', () => process.exit(1));   // the hub starts it again
```

The hub hands your program three variables: `HUB_URL` (the bus address), `HUB_TOKEN` (the plugin's own token) and `WKS_SETTINGS` (its settings, as JSON). Always read `HUB_URL`. The native app's hub does not use the default port.

### 4. Run it

Copy `my-hello/` into the hub's plugins folder and restart the hub:

- **`workspacer serve`**: `~/.config/workspacer/plugins` on Linux and macOS, `%APPDATA%\workspacer\plugins` on Windows, or the folder you pass as `--plugins-dir`.
- **The native app**: `config/plugins` inside its data folder, which is called `Workspacer Native` and sits in your system's local data directory (`~/.local/share` on Linux).

Now ask an agent to roll a twenty-sided die. The tool is called `example_hello_roll_die`; Claude Code shows it as `mcp__workspacer__example_hello_roll_die`. An agent that was already running may need a restart, because some agents read their tool list only once.

### A helper for bigger plugins (`wks.mjs`)

Raw frames are fine for one method. For more, put this file next to your program:

```js
// wks.mjs: a small hub client for sidecars. Node 22 or newer, no dependencies.
const { HUB_URL, HUB_TOKEN, WKS_SETTINGS = '{}' } = process.env;
const ws = new WebSocket(`${HUB_URL}?token=${encodeURIComponent(HUB_TOKEN)}`);
const send = (frame) => ws.send(JSON.stringify(frame));
const calls = new Map();      // call id: { resolve, reject }
const methods = new Map();    // method: handler(params)
const listeners = new Map();  // topic: handler(data, event)
let lastId = 0;

export const settings = JSON.parse(WKS_SETTINGS);
export const ready = new Promise((resolve) => ws.addEventListener('open', resolve));

// call a method and wait for its result
export async function call(method, params = {}) {
  await ready;
  const id = `c${++lastId}`;
  const reply = new Promise((resolve, reject) => calls.set(id, { resolve, reject }));
  send({ op: 'call', id, method, params });
  return reply;
}
// answer a method that is listed in "provides"
export async function provide(method, handler) {
  methods.set(method, handler);
  await ready;
  send({ op: 'register', methods: [method] });
}
// listen for one topic, such as "sessions.snapshot"
export async function on(topic, handler) {
  listeners.set(topic, handler);
  await ready;
  send({ op: 'subscribe', topics: [topic] });
}
export async function publish(type, data = {}) {
  await ready;
  send({ op: 'publish', event: { type, data } });
}

ws.addEventListener('message', async (message) => {
  const f = JSON.parse(message.data);
  if (f.op === 'event') return listeners.get(f.event.type)?.(f.event.data, f.event);
  if (f.op === 'result') { calls.get(f.id)?.resolve(f.result); calls.delete(f.id); }
  if (f.op === 'error') { calls.get(f.id)?.reject(new Error(f.error)); calls.delete(f.id); }
  if (f.op === 'call') {
    try {
      const result = await methods.get(f.method)(f.params);
      send({ op: 'result', id: f.id, result: result ?? null });
    } catch (error) {
      send({ op: 'error', id: f.id, error: String(error?.message ?? error) });
    }
  }
});
ws.addEventListener('close', () => process.exit(1));   // the hub starts it again
```

Here is a second plugin that uses it. It posts a notification when an agent is waiting for approval, once per request, and a click on the notification opens that session:

```js
// server.mjs
import { call, on } from './wks.mjs';

const told = new Map();   // session id: the request we already mentioned

on('sessions.snapshot', async (session) => {
  const request = session.pendingApproval?.requestId;
  if (!request) return told.delete(session.sessionId);
  if (told.get(session.sessionId) === request) return;
  told.set(session.sessionId, request);
  await call('notifications.post', {
    title: 'An agent needs you',
    body: `${session.label ?? session.cwd}: ${session.pendingApproval.toolName}`,
    sessionId: session.sessionId,
  });
});
```

```json
{
  "id": "example.needs-you",
  "name": "Needs you",
  "apiVersion": "1",
  "version": "1.0.0",
  "server": { "command": "node", "args": ["server.mjs"] },
  "consumes": ["sessions.snapshot"],
  "capabilities": ["notifications.post"]
}
```

### Which Node your program runs on

Workspacer ships no Node. The command `node` is whichever Node is on the user's `PATH`, so say in your README which version you need. `workspacer serve --sidecar-node <path>` (or `WORKSPACER_SIDECAR_NODE`) picks a specific one. The native app has no such setting.

The easiest plugin to install has no dependencies and no build step. If you compile to a binary, name it per platform in `command`: `./bin/${os}-${arch}/server${exe}`, where `os` is `darwin`, `linux` or `windows` and `arch` is `amd64` or `arm64`.

## The manifest

The loader is `services/hub-rs/src/plugins/manifest.rs`. A manifest that breaks one of these rules is refused, and the hub's log says why.

- `id` (required). Letters, digits, `.`, `_` and `-`. Put your own name in front (`owner.thing`). The first part cannot be a name the hub uses itself, such as `sessions`, `launch` or `agents`.
- `name`: what people read.
- `apiVersion` (required): the string `"1"`.
- `version`: your release, such as `"1.4.0"`. The update check compares it, so raise it with every release.
- `server`: the program. `command` is required; `args`, `port` and `health` (a path such as `/health`) are optional.
- `provides`: the bus methods you answer. Each one is `<your id>.something`, or `<your id>.*` for all of them.
- `tools`: tools for agents, each bound to a method in `provides`. See agent tools.
- `settings`: typed settings the hub stores for you. See settings.
- `install`: a command to run once after an install, as a list of words: `["go", "build", "-o", "server", "."]`. The person installing has to agree to the exact command. It does not run for a folder you copy in by hand.
- `launchIntegration`: see launch integrations.
- `capabilities`, `consumes`, `emits`: the methods you call, the events you listen to and the events you publish. For people reading the manifest. The hub does not enforce them.
- `ui`, `panes`, `widgets`, `hotkeys`: see panes and widgets.

### How the hub runs your program

- If you give a `port` and a `health` path, the hub asks `http://127.0.0.1:<port><health>` every two seconds and expects a 200.
- If your program exits, the hub starts it again: after one second, then two, up to thirty. The wait goes back to one second once it has run for thirty.
- To stop it, the hub sends SIGTERM and kills it five seconds later if it is still there (on Windows it is ended at once).
- Its standard output is thrown away. The last lines it writes to standard error are kept, and `GET /plugins` shows them after a crash. `workspacer plugin dev` shows you everything.

## The bus protocol

A plugin is an ordinary client of the hub's bus: one WebSocket at `$HUB_URL?token=$HUB_TOKEN`, carrying JSON in both directions. Four frames do all the work:

```js
// listen for events: one topic, or a family such as "sessions.*"
ws.send(JSON.stringify({ op: 'subscribe', topics: ['sessions.snapshot'] }));

// publish an event of your own
ws.send(JSON.stringify({ op: 'publish',
  event: { type: 'example.hello.tick', source: 'example.hello', data: { n: 1 } } }));

// call a method
ws.send(JSON.stringify({ op: 'call', id: 'c1', method: 'sessions.snapshots', params: {} }));

// answer the methods you list in "provides"
ws.send(JSON.stringify({ op: 'register', methods: ['example.hello.roll'] }));
```

And these come back:

```json
{"op":"event","event":{"id":"ev-9","type":"…","source":"…","time":"…","data":{…}}}
{"op":"result","id":"c1","result":{…}}
{"op":"error","id":"c1","error":"why it failed"}
{"op":"registered","methods":["example.hello.roll"]}
{"op":"call","id":"17","method":"example.hello.roll","params":{…}}
```

Answer that last one with a `result` or an `error` carrying the same `id`. You have 30 seconds.

- `registered` lists the methods the hub accepted. A method that is not covered by your `provides` is left out, without an error. Each method has one owner.
- An event from a linked machine also has `hub`, that machine's name.
- A slow listener misses events and never holds up the others, so treat events as a hint and read the state again when it matters.

## Capabilities and agent tools

### Methods to call

These are the ones you are likely to need first:

- `sessions.snapshots`: every session with its state, usage and open request.
- `sessions.conversation`: what was said, `{ sessionId, sinceSeq, limit, kinds }`. `limit` keeps the newest items. `kinds: ["board", "file"]` gives only items of those kinds (the names in `contracts/schemas/chat-item.schema.json`), and `limit` then counts those. An older engine ignores it: its reply has no `kinds`. While the reply's `window_first_seq` is greater than its `first_seq`, there are older ones.
- `sessions.sendMessage`: `{ sessionId, text }`.
- `sessions.approve`: `{ sessionId, decision: "yes" | "no", requestId }`, and `sessions.answer` for questions. Always send the `requestId` you saw, so your decision cannot land on a newer request.
- `sessions.signal`: `{ sessionId, signal, processes }`. `SIGINT` stops the turn, `SIGTERM` ends the session. `processes: true` with `SIGTERM` also ends the builds and servers it leaves running; ask the user first.
- `launch.spawn`: start an agent, `{ provider, cwd, message, label }`. Returns its `sessionId`.
- `notifications.post`: `{ title, body, sessionId }`. The native app shows a notice in its window, and a system notification when the window is in the background; clicking it opens that session. `silent: true` keeps it in the window. The text also goes to the hub's log.
- `fs.read`, `fs.write`, `fs.watch`, `search.files`, `search.project`: files and search on the hub's machine.

A plugin can call almost everything. The hub keeps a few methods for the person who owns it, such as submitting a pull request review or changing a ticket, and it refuses `hub:<machine>/…` calls to linked machines.

> **Where to look up the rest.** The parameters are not a frozen API yet. The handlers in `services/hub-rs/src/services/` are the authority, and `services/hub-rs/assets/mcp-effective-tools.json` describes the same methods as agent tools, with their parameters.

### Agent tools

Each entry in `tools` becomes a tool for every agent the hub starts:

```json
"provides": ["myorg.jira.search"],
"tools": [{
  "name": "search",
  "description": "Search Jira issues with a JQL query.",
  "inputSchema": { "type": "object", "properties": { "jql": { "type": "string" } } },
  "method": "myorg.jira.search"
}]
```

```js
import { provide } from './wks.mjs';

provide('myorg.jira.search', async ({ jql }) => {
  const issues = await searchJira(jql);
  return { issues };   // plain data: a model reads this
});
```

- The plugin id `myorg.jira` and the tool name `search` become the tool `myorg_jira_search`.
- `name` starts with a small letter and uses small letters, digits and `_`, 64 at most. `description` is required: it is how an agent decides to use the tool.
- `inputSchema` is a JSON Schema with `"type": "object"`. Leave it out if the tool takes nothing.
- If your handler throws, the agent gets the error's text.
- A new or changed tool reaches agents within about 15 seconds. An agent that keeps its tool list needs a restart to see it.

## Events

Methods answer when you ask. Events tell you when something changed.

### Events to listen to

- `sessions.snapshot`: one session's row, sent each time it changes. This is the one most plugins need. It has `sessionId`, `cwd`, `label`, `provider`, `mode` (`input`, `responding`, `approval`, `question` or `stopped`), `usage`, and `pendingApproval` or `pendingQuestions` when it needs someone. It repeats, so remember the last `mode` or request if you want to act once. A session that ends sends `mode: "stopped"`. The conversation is not in it: call `sessions.conversation`.
- `sessions.statusline`: context, cost and rate limits of one session.
- `sessions.conversation.<sessionId>`: new conversation items of one session, as they are written.
- `fs.changed`: something changed under a path you gave to `fs.watch`.
- `jobs.changed`, `queue.changed`, `config.changed`: scheduled jobs, queued work or the settings changed. Read them again.
- `hub.peer.connected`, `hub.peer.disconnected`: a linked machine came or went.

The hub's own plugin events (`plugin.*`, `sidecar.*`) and `notifications.posted` do not reach plugins.

### Events to publish

Publish under your own id, such as `example.hello.tick`, and other plugins can listen to it. The hub refuses events that belong to it: session events, `command.*`, `notifications.posted`, and names that older releases used. So a plugin cannot steer someone's window. To point a person at a session, call `notifications.post` with its `sessionId`.

## Settings

Declare settings in the manifest and the hub checks, stores and delivers them:

```json
"settings": [
  { "key": "interval", "label": "Poll interval (s)", "type": "number", "default": 30,
    "help": "How often to check." },
  { "key": "loud", "label": "Notify on done too", "type": "boolean", "default": false },
  { "key": "channel", "label": "Alert channel", "type": "select",
    "default": "slack", "options": ["slack", "none"] },
  { "key": "token", "label": "API token", "type": "string", "secret": true }
]
```

Your program finds them in `WKS_SETTINGS`, as one JSON object with the defaults filled in. When a value changes, the hub restarts your program with the new ones.

### Changing a value

No Workspacer client has a screen for plugin settings, so send them to the hub. `TOKEN` is the hub's own token, from installing below:

```
curl -X POST http://127.0.0.1:7895/plugins/settings \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"pluginId": "example.hello", "values": {"channel": "none"}}'
```

`null` puts a setting back to its default. `GET /plugins/settings?pluginId=example.hello` reads the values. On the bus the same call is `plugins.setSettings`.

### Secrets

Mark an API key with `"secret": true`. Only your program ever gets the value. Everywhere else it reads `"__WKS_SECRET__"`. It is stored in `.settings.json` in the plugin's folder, a plain file that only you can read. A secret must be a `string` and cannot have a default.

### One value per project

Add `"scope": "project"` to a setting that belongs to a folder, such as which Jira project a repository uses. The hub does not store these for you. By convention the value goes in `config.yaml` under `projects.<folder>.plugins.<your id>`, and your program reads it with `config.get`. A project setting cannot be secret.

## Launch integrations

A plugin can add environment variables and arguments to a Claude Code or Codex launch. [Headroom](https://github.com/DJTouchette/workspacer/blob/main/plugins/examples/headroom/README.md), one of the bundled examples, uses this to send a session through a proxy you run.

```json
"provides": ["example.route.prepareLaunch"],
"launchIntegration": {
  "version": 1,
  "agents": ["claude", "codex"],
  "prepareMethod": "example.route.prepareLaunch"
}
```

It runs only for a launch that asks for it. The `launch.spawn` call names the plugin with `launchIntegrationId`, and it must hold the hub owner's token. New Agent in the native app does not offer a choice yet.

The hub then calls your method with `{ version: 1, agent, cwd, model, resume, provider }`. `model` is there when one was chosen, and `provider` only for Codex. Return either or both of these:

```json
{ "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:8787" }, "args": [] }
```

The program and the folder cannot be changed. If your method fails, or returns anything else, the launch stops. The choice is saved with the session and runs again when it is resumed. The [full contract](https://github.com/DJTouchette/workspacer/blob/main/docs/launch-integrations.md) has the limits.

## Panes and widgets

A manifest can also describe a user interface: `ui` (a folder of static files, used instead of `server`), `panes`, `widgets` and `hotkeys`. The hub still checks these fields, serves the `ui` folder at `/plugins/ui/<id>/` and lists them in `GET /plugins`.

**No current client draws them.** The last one that did was the Electron app, whose final release was v0.170.0. A plugin that is only a pane has nowhere to appear, and that includes two of the bundled examples, `editor` and `transcript-timeline`.

If your plugin needs a page, let its program serve one on its own port and open it in a browser.

## Developing with hot-reload

The `workspacer` command has a mode for this. It comes with every download, or build it with `make build-cli`.

```
workspacer plugin dev ./my-hello --hub-only
```

It starts a hub with only your plugin in it, watches the folder, and prints your program's output and what happens on the bus. When a file changes it runs the `install` command, if there is one, and restarts your program. If the build fails or the manifest is wrong, the running version stays.

- Leave out `--hub-only` to get a session engine too, so you can start agents against your plugin.
- It takes the same options as `serve`. If a hub is already running, choose other ports: `--hub-port 17895 --mcp-port 17897`.
- `--build=false` skips the `install` command.

To work inside a hub that is already running, tell it to load your folder again after a change:

```
curl -X POST http://127.0.0.1:7895/plugins/reload \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"dir": "/absolute/path/to/my-hello"}'
```

## Publishing and installing

To share a plugin, put it in its own GitHub repository with `plugin.json` at the top. Say in the README what it can reach. Raise `version` for each release.

### Installing

The simple way works everywhere: copy the built folder into the hub's plugins folder and restart, as in your first plugin.

The hub can also fetch a plugin from GitHub while it runs. There is no button for this in the app. Send the request from the hub's own machine, with the hub's token:

```
TOKEN=$(cat ~/.config/workspacer/remote-token)
curl -X POST http://127.0.0.1:7895/plugins/install \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"url": "owner/repo"}'
```

- For the native app, the token is `config/remote-token` and the port is in `config/hub-port`, both in its data folder.
- `url` is `owner/repo`, a GitHub address with `/tree/<ref>`, or the address of a `.tar.gz`.
- If the manifest has an `install` command, the first answer is a `409` that shows it. Read it, then send the request again with `"allowInstallCommand": true` and `"consentedArgv"` set to the same list.
- Installing a plugin that is already there updates it and keeps its settings.
- Installing needs the hub's own token, because it runs code on that machine. Every other token gets `403`.

### Managing what is installed

- `GET /plugins`: what is installed, with its state and its last error.
- `GET /plugins/updates`: compares each installed `version` with the one it was fetched from.
- `POST /plugins/setEnabled` with `{ "pluginId", "enabled" }`: switch one off or on. An empty file called `.disabled` in its folder does the same at the next start.
- `POST /plugins/remove` with `{ "pluginId" }`: stop it and delete its folder.

### The catalog

There is a list of ready plugins at [github.com/DJTouchette/workspacer-plugins](https://github.com/DJTouchette/workspacer-plugins). Read each one's manifest first. Those with a `server` and no `panes` do their work with every client. The dashboards are panes and show nothing today. To add yours, open a pull request there.
