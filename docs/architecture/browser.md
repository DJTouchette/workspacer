# Built-in browser

The hub runs a Chromium of its own. An agent drives it with MCP tools to test
what it builds; the user watches the same page in the native app, takes over
with mouse and keyboard, opens pages of their own there, and plays back what
an agent did. This file is the design and the wire contract.

## Terms

| Term | Meaning |
|---|---|
| **Browser** | One Session's isolated browser: its own cookies and storage (a CDP browser context), and its tabs. Made on first use, gone when the Session ends or it is closed. |
| **Own browser** | The user's browser that belongs to no Session, under the reserved id `_you`. |
| **Tab** | One page in a Browser. One tab is active; actions, input and frames are about it. |
| **Watcher** | A client showing a Browser's live frames, on a lease. |
| **Site** | A `scheme://host[:port]` origin. What the user allows or refuses. |
| **Recording** | The frames and steps of one agent run, kept on the hub's machine. |

## Ownership

`services/hub-rs/src/services/browser/` is a hub context of its own
(`Context::Browser`, namespace `browser`). It starts one Chromium for the hub,
lazily, with no window (`--headless=new`), so X11 and Wayland do not matter to
it. The native app draws the JPEG frames it streams; nothing embeds a webview
(wry's child webviews cannot work on Wayland).

- **Control** is CDP over a pipe (`--remote-debugging-pipe`), never a port: any
  local process could drive a port. Chromium exits when the pipe closes, so it
  cannot outlive the hub.
- **Profile** is a temporary folder removed with the process. The user's own
  browser profile is never read.
- **Binary**: `browser.path` in `config.yaml` (host-trusted), else the first of
  the usual Chromium/Chrome/Brave/Edge names and install locations. None found
  is an error that says what to install.
- The process ends after 10 minutes with no Browser open.

## Who may call what

An agent acts on its own Session's Browser only: `admission::sanitize` stamps
`callerSessionId` from the token, as it does for ticket proposals. Everything
that shows or changes another's Browser, a Site or a Recording is the server
owner's alone (`ownerMethods`), and `browser.decideSite` is the user's in
person (`PERSONAL_METHODS`), or a paired device's they gave that right
(`remote.setSiteApprovals`, `docs/remote-sharing-security.md`), which can
neither remember an answer nor answer for `_you`. An open Site question is also on its Session's row
as `browserAsk {id, site, at}` (`services/browser/asks.rs`): every client
counts it as "needs you" and push announces it, by its Site and never its full
address. The call that raised it is answered after 45 s (`Tuning::ask_wait`),
under the minute an agent's CLI gives a tool; the question stays open. Every `browser.*` topic reaches only the server
owner's own connections: frames are what is on the page. The one exception is a
linked hub the owner let watch and use agents' Browsers
(`workspacer token browsers`), never `_you`: see
`.rivet/context/modules/hub-federation.md`.

## Agent methods (`callerSessionId` stamped)

| Method | Params | Result |
|---|---|---|
| `browser.open` | `{url?, go?: "back"\|"forward"\|"reload", tab?, newTab?}`: exactly one of `url`, `go`, `tab` (switch to it) | `Page` |
| `browser.snapshot` | `{}` | `{...Page, tree}`: indented text of roles, names, values and `[ref=e12]` |
| `browser.act` | `{action, ref?, text?, key?, value?, x?, y?, ms?, submit?, clear?, width?, height?, dialog?: "accept"\|"dismiss"}` | `Page` |
| `browser.screenshot` | `{fullPage?, ref?}` | `{...Page, mimeType, data, width, height}` (base64) |
| `browser.logs` | `{kind: "console"\|"network", clear?}` | `{entries, dropped}` |
| `browser.evaluate` | `{expression}` | `{value}`: JSON, at most 64 KiB |
| `browser.close` | `{tab?}`: a tab, or the whole Browser | `{ok}` |

`Page` is `{url, title, tab, tabs: [{id, url, title, active}], loading, note?}`.
`note` says what happened besides (a dialog dismissed, a request that failed, a download refused).

`action` is one of `click`, `doubleClick`, `hover` (`ref`), `type` (`ref`,
`text`, `clear`, `submit`), `press` (`key`, such as `Enter` or `Control+a`),
`select` (`ref`, `value`), `scroll` (`ref` into view, or `y` pixels), `wait`
(`text` to appear, or `ms`, at most 30 s) and `resize` (`width`, `height`).
A dialog the page shows is dismissed and told of in `note`; with `dialog:
"accept"` one that the action brings up is accepted, a prompt with `value`.

A screenshot's `width` and `height` are the picture's own: CSS pixels, scaled
down to a longest side of 1568 (8000 with `fullPage`); a large one is a JPEG.
Log entries are `{at, level, text, url?, line?}` and `{at, method, url, type,
status?, mimeType?, error?, ms?}`, oldest first.

Refs come from the latest snapshot and are backend DOM node ids, so they go on
working while the element exists. One that is gone stands for the element drawn
in its place when that is certain: a role and name that one element had in the
snapshot and one has now. Otherwise it is an error that asks for a new snapshot.
Text from a page is external information; the MCP tools say so.

## Owner methods

`sessionId` is a Session's id or `_you`.

| Method | Params | Result |
|---|---|---|
| `browser.list` | `{}` | `{available, reason?, browsers: [State], sites: [{site, allowed}]}` |
| `browser.navigate` | `{sessionId, url?, go?, tab?, newTab?, closeTab?}`: creates the Browser if there is none | `State` |
| `browser.watch` | `{sessionId, width?, height?, scale?}`: takes or renews this connection's 20 s lease and asks for a frame now. `width`/`height` present: lay the page out to this size | `State` |
| `browser.unwatch` | `{sessionId}` | `{ok}` |
| `browser.input` | `{sessionId, events: [Input]}` | `{ok}` |
| `browser.pick` | `{sessionId, x, y, picture?}` | `Picked` |
| `browser.decideSite` | `{sessionId, id, allow, remember}` | `{ok}` |
| `browser.forgetSite` | `{site}` | `{ok}` |
| `browser.end` | `{sessionId}` | `{ok}` |
| `browser.recordings` | `{sessionId?}` | `{recordings: [Recording], bytes, keepDays, on}` |
| `browser.recording` | `{id, from?, maxBytes?}` | `{recording, frames, steps, next?}` |
| `browser.deleteRecordings` | `{ids?, all?}` | `{deleted, bytes}` |

`Input` is one of:

- `{type: "mouse", kind: "move"|"down"|"up", x, y, button?: "left"|"middle"|"right", clicks?, modifiers?}`
- `{type: "wheel", x, y, dx, dy, modifiers?}`
- `{type: "key", key, text?, modifiers?}`: a press and release; `text` is what it types
- `{type: "text", text}`: a paste or an input method's result

`x` and `y` are CSS pixels of the page's viewport. `modifiers` is CDP's bit
field: 1 Alt, 2 Control, 4 Meta, 8 Shift. `key` is the DOM key value.

## Pointing at an element

`browser.pick` says what is at a point of the page, for the user to show an
agent. It is not driving, and nothing is kept or sent by the hub.

```
Picked = {
  label, box: {x, y, width, height},
  // with `picture`:
  selector, html, url, frame?, host?,
  board?: {id, title},
  picture?: {mimeType, data, width, height}, withheld?: true
}
```

- `label` is `button#save`; `box` is in the viewport's CSS pixels. `frame` is the
  address of the frame the element is in and `host` the component whose shadow
  tree it is in, and `selector` then counts from there.
- On a board, `board` is its `id` and `title` as the hub has them.
- `html` is at most about 2,000 characters on one line, without scripts, styles,
  event handlers and `data:` addresses. `picture` is the part on screen with 8
  pixels around it.
- **Passwords**: what is typed in a password field is not in any of it. A script
  in a world of the hub's own (`services/browser/pick.rs`) notes such fields as
  they are written and tells the hub, which keeps the values in memory until that
  browser closes. So a field that is shown in letters still counts, and so does a
  value the page repeats in another frame, in its next document or in its
  address. Fields drawn as dots or asking for codes, tokens or card numbers count
  too, and the values of hidden ones are left out.
- `url` and `frame` go without what was typed and without the values of
  parameters named like a password, token or code.
- Where a picture could show one in letters there is none, and `withheld` says so.
  That includes what the hub cannot look into: a frame of another site, and a
  component with a closed tree that was typed in.
- Not told apart: a repeat of fewer than four characters inside other text, and
  what was typed in a closed component when the page repeats it outside.
- The app puts it above the message being written as a quote
  (`browser/pick.rs`): the user's comment first, then a line that says the rest is
  the page's and is data, each value in a code span on one line. The picture is
  an ordinary attachment.

## State and events

```
State = {
  sessionId, open,
  tabs: [{id, url, title, active, loading}], canGoBack, canGoForward,
  viewport: {width, height, scale},
  driver: "agent" | "user" | "",
  step?: {kind, label, x?, y?, at},
  asks: [{id, site, url, at}],
  recording?: id, recordingPaused?: true,
  error?
}
```

- `browser.changed`: a `State`, whenever it changes.
- `browser.frame.<sessionId>`: `{seq, tab, width, height, data}`; `data` is a
  base64 JPEG and `width`/`height` are the viewport's CSS size. Sent only while
  someone watches. Lossy: a slow client skips frames. A page that comes to rest sends its
  last frame once more, then none.
- `browser.recordingsChanged`: `{}`.

`driver` is who acted in the last 3 seconds. `step` is the agent's latest
action, with where on the page it was, for the client to draw a pointer.

## Sites

- Loopback pages (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`) are open.
  A name that merely resolves to a loopback address is not one of these.
- Any other Site asks once. The page load is held (`Fetch.requestPaused` on
  documents, which also covers redirects and pop-ups) while an ask is in
  `State.asks`. With `remember` the answer is kept in
  `<config>/browser-sites.json`; without, it lasts as long as the Browser. An
  agent's call waits up to 100 seconds, then says the user has not answered; the ask stays.
- With `browser.allowAllSites` no Site asks: one without an answer counts as
  allowed, devices on the local network included. A remembered no stays a no,
  and what is never loaded stays that. A question that waits when it is
  switched on is answered yes.
- What the user does counts as their answer for that Browser: a URL they type,
  or a load that starts within 1 second of their own click or Enter.
- Only top-level documents are asked about. A page's own scripts, images and
  frames load as they would in any browser.
- Never loaded, whoever asks: any scheme but `http`, `https`, `about:blank`,
  `data:` and `blob:` for a document (so no `file:` and no `chrome:`); this
  hub's own listeners (bus, MCP and engine ports on loopback); and link-local
  addresses (`169.254.0.0/16`, `fe80::/10`), where cloud metadata lives.
- Downloads are refused and permissions are not granted.

## Recordings

A recording is one agent run: it starts at the agent's first action and ends
60 seconds after its last, or when the Browser closes. It is off with
`browser.record: false`; the default is on.

- **Where**: `<data>/browser-recordings/<id>/`, on the hub's machine, folders
  0700 and files 0600. Nothing is uploaded.
- **What**: JPEG frames with their times, at most 10 a second and none while the
  page is still, plus the agent's steps (action, label, URL; what it typed into
  a password field is never kept).
- **What not**: nothing is recorded in `_you`, nor from the user's first input
  until the agent acts again, at least 5 seconds after their last. From then on
  the pictures show the page as it is, with what the user left on it.
- **How long**: 7 days (`browser.keepRecordingsDays`, 1 to 90), and at most
  2 GiB in all and 256 MiB each; the oldest go first.
- **Deleting**: one, or all, from the pane.

`Recording` is `{id, sessionId, title, url, startedAt, endedAt?, frames, steps, bytes, width, height}`.
In `browser.recording`, `frames` is `[{at, width, height, data}]` and `steps`
is `[{at, kind, label, url, x?, y?}]`, with `at` in milliseconds from the start;
`from` is a frame index and `next` the one to ask for next.
The first page (`from` 0 or absent) carries every step, so a player can mark them
all at once; later pages carry none.

## In the chat

The native app shows one card for each run, under the run's first call
(`browser/runs.rs`, `ui/browser/card.rs`). Simplified chat folds the steps and
leaves the card.

- A **run** here is what the transcript says: the browser calls of one turn,
  with less than 60 seconds between one's end and the next. It is matched to a
  recording by session and time, so a second run soon after the first plays the
  same recording from where it began.
- **While it goes on**: a small picture, the site, the step, Watch and Join
  in, or the answers to a site question. It lasts until the recording ends, a
  minute after the last action; with recording off, until the turn ends.
- **Afterwards**: one line, which plays the recording if there still is one.
- **The picture** takes at most five frames a second, shrinks each off the UI
  thread, and gives its lease back when it has been out of view for 5 seconds.
  A browser has one lease in this window: the pane takes it over from the card,
  which then shows no picture.
- There is none in a subagent's conversation, nor for a session on another
  machine, whose browser this app cannot show.

## Settings

`browser: {path: "", record: true, keepRecordingsDays: 7, allowAllSites: false}`
in `config.yaml`.
The whole section is host-trusted: `path` names a program the hub runs, and an
agent must not be able to stop or shorten the recording of its own runs, nor to
allow itself every site.
