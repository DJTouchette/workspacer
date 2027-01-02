# Session roster: one hub-owned list of sessions

Status: in implementation (2026-11-01; amended the same day: no sidebar time window, Hide = archive, permanent history)

The Electron app and its `/app` web client have since been deleted. The
"desktop" rows and the Desktop main / Desktop renderer steps below describe
that removed client; there is no external-claudemon provider any more.

## Problem

Native drops sessions that are still around, and every client lists a
different set of them. The cause is that roster membership is decided in
several places, by different rules:

| Where | Rule today |
|---|---|
| claudemon | hides stopped rows idle more than 7 days; SQLite keeps the newest 100 |
| hub-rs `snapshots::visible` | hides `unknown`; hides a stopped row when a desktop layout exists and the row is not in it, otherwise after 24h |
| desktop main `hubCapabilities.ts` `sessions.snapshots` | TS copy: live store rows plus layout "ghosts"; no 24h fallback |
| desktop `agentStatusSummaryRuntime.ts` `summarySessionVisible` | third copy, used as an auth gate |
| native | replaces its list with `sessions.snapshots` every 30s; local `Settings::kept_open` read by id |
| hub `sessions.kept` | reads native's `native-settings.json` off the host disk |
| TUI | hides stopped rows not seen live this run |
| `/m-next`, `/m` | the hub list, plus `sessions.kept`, minus archive |

Concrete failures:

1. A stopped session that is not in desktop's layout is hidden from the list,
   **and its final stopped `sessions.snapshot` is never published**
   (`visible()` also gates `publish`, `live_streams`, `queue`,
   `pull_requests`). Native shows it live until the next 30s fleet read, then
   it disappears.
2. A spawn/resume sits in `unknown` until its first event and is hidden. A
   fleet read during that window drops the row, and native jumps selection to
   the first session.
3. Native's kept set drops a session that ends while watched, so it falls
   straight into case 1.

## Design

### 1. One roster policy (shared contract)

`contracts/session-roster-cases.json` holds vector cases. hub-rs
(`services/hub-rs/src/services/sessions/roster.rs`) implements the pure function
and loads the vectors in tests (the deleted Electron app had a TypeScript twin).

```
listed(row, ctx) -> bool
starting(row, ctx) -> bool

ctx = { open: Set<id>, layout: Set<id>, shells: Set<id>, now }
```

A row is **listed** when its state fields are well-formed and one of these holds:

- it is **live**: mode is not `stopped`/`unknown`, and not (mode empty and
  status `ended`);
- it is **starting**: mode is `unknown`, the id is not in `shells`, and either
  `transport == "stream"` or `provider` is set and not `claude`. A Claude PTY
  row in `unknown` stays hidden, because shells are indistinguishable from it
  by row fields;
- it is **stopped** and either:
  - the id is in `open` (on the sidebar, see 2), or
  - the id is in `layout` (desktop curation now only ever *adds* rows).

There is **no time window**. A stopped session stays on the sidebar until the
user hides it, and it is never listed only because it ended recently.

`archived == true` (claudemon's derived 7-day flag) does not matter for a row
in `open` or `layout`. A stopped archived row outside both is not listed. The
shared archive (`sessionArchive`) is the user's **Hide**. It removes the id
from `open` (see 2), so a hidden session drops off every sidebar; clients
still filter by the archive while that change propagates.

Removed rules: "a layout exists and the row is not in it, so hide it", and
"stopped more than 24h ago, so hide it". Both made rows disappear.

Listed rows carry `"starting": true` when `starting(row)` holds, so clients can
render them as Starting instead of guessing from `unknown`.

### 2. Sidebar set (`sessionOpen`)

`sessionOpen` is the shared sidebar: which sessions every client shows. It is
a hub-owned document modelled on `sessionArchive`
(`services/hub-rs/src/services/sessions/session_open.rs`, persisted to
`<data>/session-open.json`):

```
{ version, open: { sessionId: sinceMs }, ended: { sessionId: endedAtMs } }
sessionOpen.get  -> document
event sessionOpen.changed (whole document)
```

The hub maintains it itself, so every client agrees:

- Observing a **live** or **starting** row adds the id to `open` (since = now)
  and clears any `ended` mark (a resume).
- Observing a row go **stopped** after this hub run saw it live **keeps it in
  `open`** and records `ended[id] = now` ("ended on purpose", by the user or
  the agent). Nothing leaves the sidebar on its own.
- While the hub is shutting down, `ended` marks are fenced. Sessions stopped
  by the app or host closing therefore stay unmarked and read as **Paused** on
  the next run. The same is true of any session already stopped the first time
  this hub run sees it.
- A stop whose row carries `stop_reason: "idle"` (the engine's idle shutdown,
  see `.rivet/context/domains/session-lifecycle.md`) never gets an `ended`
  mark either: the process was freed, nobody finished the session, so it reads
  **Paused** and its next message resumes it, however long ago it stopped
  while the app keeps running (the history row keeps the reason). Closing it
  (`sessions.close`) ends it.
- A message resumes a session paused by the app closing only when the user
  typed it (`sessions.sendMessage` with `resumePaused: true`, or a client's own
  `launch.spawn` resume). For a manager or a Lookout conversation native always
  asks the hub, which resumes the current one and never a replaced one.
- **Hide = archive.** `sessionArchive` archiving an id removes it from `open`
  and `ended`. Restoring it adds it back to `open`, with an `ended` mark if
  the row is stopped. Every client's Hide/Close calls `sessionArchive.set`.
- Capped at `MAX_OPEN = 10_000`. Past the cap, the oldest *ended* entries are
  evicted first, then the oldest overall. Ids are validated like the archive's.

Observation comes from the hub bus `sessions.snapshot` stream, so it works both
with an embedded engine and when desktop main is the session provider.

Migration: when `session-open.json` does not exist, seed it once with:

- native's `kept_open` ids (`kept_sessions::read`), unmarked, so they stay Paused;
- every row currently live;
- every row stopped within the last 24h (those not in `kept_open` get an
  `ended` mark).

Nothing a user currently sees disappears at upgrade. `sessions.kept` keeps
its response shape (`{sessions:[{sessionId,since}]}`) and is served from the
open, unended ids, newest first.

**Paused** (every client) = row is stopped **and** id is in `open` **and**
id is not in `ended`. Stopped, in `open` and in `ended` = **Ended** (still on
the sidebar). A row that reads Paused also carries `paused: true`, on
`sessions.snapshots`, `sessions.snapshot` and the event. Clients of a linked
machine read only that: its open set never crosses the link.

`sessions.signal` with `SIGTERM` for a Paused session adds the `ended` mark and
starts nothing. After that only the user's own message or an explicit resume
brings it back.

An `open` id whose row claudemon has evicted from memory (idle more than 7
days) is still listed: the hub fills it from the history store (section 5) as
a sparse stopped row.

### 3. Events follow the roster

Every gate that used `visible()` uses `listed()` instead. A session that
stops while it is on the sidebar is still in `open`, so its stopped transition
is always published. The hub records the `ended` mark before it publishes that
transition.

### 4. Clients render the roster

- **Native**: drop `Settings::kept_open`, `KeepSessions` and by-id reads. Paused
  comes from `sessionOpen`. A fleet read still replaces the list, but the
  selected row is always retained, so selection never jumps. Rows changed by
  events during the read still win (`fleet_overlay`). `starting` renders as
  Starting. The serde-ignored legacy `kept_open` field is migrated by the hub.
- **Desktop main** (`sessions.snapshots` / `sessions.snapshot` provider when
  claudemon is external): build the roster with `sessionRoster.ts` from the live
  store plus claudemon's retained rows, with `open` from the hub's
  `sessionOpen`. `summarySessionVisible` uses the same function.
- **Desktop renderer**: closing an agent card hides its session
  (`sessionArchive.set {archived:true}`), the same Hide as every other client.
- **TUI**: stopped rows in the open set are shown without `toggle_stopped`, as
  paused or ended per the `ended` map.
- **`/m-next`, `/m`**: Paused/Ended from `sessionOpen`. The separate by-id
  `sessions.kept` reads go away because the roster lists open sessions.
- **History panes** (native, desktop, mobile) read `sessions.history`.

### 5. History: every session, forever

History is a separate list from the sidebar. It holds every session ever
seen, including hidden (archived) ones, which are labelled as such.

- **claudemon keeps every session row.** `prune_archived` no longer deletes
  session rows. Event rows may be trimmed for size later, but the session row
  (id, cwd, provider, transport, model, label, transcript path, first and last
  event) is permanent. In-memory eviction after 7 days stays: history is read
  from SQLite, not memory.
- **Paged history query.** claudemon serves
  `GET /history?before=<cursor>&limit=<n>&q=<text>&cwd=<path>` →
  `{sessions:[row…], next?}` from SQLite, newest first (limit 1–200, default
  50; cursor `"<last_event_at>:<id>"`). `GET /sessions/{id}` answers an id
  evicted from memory with its history row (`mode:"stopped"`, `history:true`,
  and `stop_reason:"idle"` when this engine run stopped it for idleness).
  Both session-list providers expose it on the bus, and the hub registers it
  like `sessions.recent`:
  ```
  sessions.history { cursor?: string, limit?: number, query?: string, cwd?: string, linked?: boolean }
    -> { sessions: [HistoryRow], next?: string }
  HistoryRow = the sessions.recent row
    { sessionId, provider, cwd, mode, transport, archived, updatedAt, startedAt, name, title, model,
      parentSessionId?: string }  // the session that started it, when the hub knows
    plus { hidden: bool        // in the shared archive (user Hide)
           onSidebar: bool     // in sessionOpen.open
           endedAt?: ms, firstPrompt?: string, userPrompts?: number, toolCalls?: number,
           transcriptCopy: bool }
  ```
  `parentSessionId` comes from the hub's launch record, else the live row;
  History stores no lineage, so a row the hub never launched has none. The
  native client nests history rows under a parent listed in the same group.
  `name` uses the same precedence as `sessions.recent`: launch label, then
  cwd rename, then auto title. `archived` keeps its legacy meaning
  (claudemon's 7-day flag); `hidden` is the user's Hide. With an engine, the
  hub's `live_controls` serves both methods. A hub-only hub has no engine:
  its upstream worker, which owns one, serves them. `sessions.recent` keeps its shape and is served from the
  first page.
- **Sidebar ids idle more than 7 days.** The roster fills an `open` id with no
  in-memory row from `GET /sessions/{id}` (cached, refreshed on
  `sessionOpen.changed`), so sidebar sessions never vanish because claudemon
  evicted them from memory. The same fill lists stopped sessions the engine's
  default list leaves out because it proved they were never used
  (`neverWritten` on the row; they read Ended). So `sessions.snapshots` waits for the
  first fill after a start (at most 2 s: a slow engine never hangs it), and a
  row found after a list was already answered is announced as a
  `sessions.snapshot`.
- **Transcript copies.** claudemon copies each session's provider transcript
  into `<data>/transcripts/<provider>/<sessionId>.<ext>` when the session stops
  and at least every few minutes while it is live (only if the file changed;
  a transcript that only grew has the new part appended to its copy), and
  records the original path. Before a resume, if the provider's original
  file is missing, claudemon restores the copy to the original path. A chat
  that was never saved is read from the copy. Copies are deleted only by a
  delete from History. This is for Claude and Codex, which resume from
  their own files.
- **Saved chats.** Every chat is saved as it happens in
  `chats.db`, beside claudemon's `state.db`, and read from there once the session
  has stopped. What a session said before that, or outside Workspacer, is read from its
  transcript once. Saved chats too go only with a delete from History. When that file cannot
  be opened, the session goes, the delete says that the text of its chat is left,
  and claudemon removes that at the first start that can.
- **Delete from History**: `sessions.forget {sessionId}` first counts once more
  what the session used (the analytics pass may be a minute behind; when that
  fails, nothing is deleted), notes the delete in `session-deletes.json`, and
  asks claudemon: `POST /sessions/{id}/forget`, 409 for a live session, and
  then nothing is touched. claudemon removes the row, events, transcript copy,
  saved chat and its handoff briefs. The agent's own file (Claude's transcript,
  Codex's rollout) stays where that program keeps it, and the apps say so where the
  delete is confirmed. Then the hub clears what it keeps: the sidebar,
  archive, triage and reading marks, queued and sent messages, attached tickets
  and links, the handoff briefs written here (one an agent wrote for an older
  version does not say whose it is, and stays), and the records of finished
  moves. In the analytics its rows move to a random id without name, folder or
  branch, so past totals keep the cost. Its launch record is stripped to a mark
  that the id was used: it cannot be resumed, forked or started again from
  here. Each context registers its part (`sessions/forget.rs`). Every part runs
  even when one fails; the call then says what is left. The hub finishes noted
  deletes by itself, at its next start and every half minute, unless the
  session was started again meanwhile. Deleting a linked machine's session also
  clears this hub's own marks for it. It is the only way anything leaves
  History: clients ask for confirmation first, and a chat older than the user
  set chats to be kept goes this way by itself (`daemon/retention.rs`).
- **A deleted session that runs again** (in a terminal, or under an older hub
  after a rollback) is a new row: the analytics remembers its id and when it
  was deleted, and only what it uses after that counts. The same goes for the
  next copy of an outside conversation whose earlier copy was deleted. Claude's
  transcript says when what was used. Of the other providers only running
  totals are known, so the first totals such a session reports are taken as
  what was used before, and its first turn may be missing from the totals. What
  one of them used under an older hub is not counted.

### 6. "Too many sessions": hub-owned cleanup prompt

Because nothing leaves the sidebar on its own, the hub tells every client when
the sidebar needs a cleanup. Each client renders the same prompt.

- The `sessionOpen` document carries a derived block, recomputed on every
  change and published with `sessionOpen.changed`:
  ```
  cleanup: { ended: <n>, threshold: <t>, suggested: <bool>, snoozedAt: <n|null> }
  ```
  `ended` counts sidebar sessions that are stopped, have an `ended` mark and
  are not archived. Paused and live sessions never count.
  `suggested = threshold > 0 && ended >= max(threshold, snoozedAt + 10)`.
  `threshold` comes from hub config (`sessions.cleanupThreshold`, default
  **20**, 0 disables).
- `chatsProblem: string` is derived the same way: why the engine cannot save
  chats, there only while that lasts. Clients say it once.
- `sessionOpen.snoozeCleanup {}` → document. It sets `snoozedAt = ended`, so
  the prompt returns only after 10 more sessions have ended. A cleanup or a
  manual hide that brings `ended` back under the threshold clears `snoozedAt`.
- `sessionOpen.cleanup { olderThanMs?: number, dryRun?: bool }` →
  `{ hidden: [ids] }` (or `{ wouldHide: [ids] }` when `dryRun` is set). It
  hides (archives) every counted ended session whose `ended` mark is at least
  `olderThanMs` old, or all of them when `olderThanMs` is omitted. It never
  touches Paused or live sessions. This is one archive change: one version
  bump and one `sessionArchive.changed`.
- `sessionArchive.setMany { sessionIds: [..], archived: bool }` → archive
  document. It is a bulk version of `sessionArchive.set`, with one version bump
  and one event (cap 1,000 ids). Clients use it to **undo** a cleanup with the
  returned ids.
- Client UX, the same everywhere:
  - when `cleanup.suggested` is true, show a dismissible banner/notice: "N
    ended sessions on your sidebar".
  - actions: **Hide all ended**, **Hide ended older than a day**, **Not now**
    (snooze). A cleanup shows an **Undo** for a few seconds, which calls
    `setMany archived:false` with the returned ids.
  - the CLI (TUI) shows a one-line notice and a key binding for the same
    actions.
  - every hidden session stays in History.

### 7. Finished but not opened (`sessionSeen`)

A turn that ended while nobody was looking needs the user as much as an
approval does. The hub keeps that as shared view state too, in
`session-seen.json`: `{version, unseen: {sessionId: finishedAtMs}}`.

- **Marked by the hub only.** The open set's observer feeds every row it sees
  to `services/hub-rs/src/services/sessions/session_seen.rs`. A mark is added only on
  an OBSERVED working → idle/stopped transition in this hub run. A row that is
  already idle when first seen (upgrade, restart, reconnect) marks nothing,
  and a pending approval or question pauses the turn rather than ending it.
  A turn that failed, was cut off or needs a sign-in marks nothing: its row
  needs you by its own `lastTurn`, opened or not, until it goes on, is ended or
  archived. One the user stopped never needs you.
- **A linked machine's sessions** are keyed `hub:<peer>/<id>`, from the rows
  that machine's hub sends. Its own list has its own marks: opening a chat
  clears the mark in the list it was opened from.
  When events were lost (the link dropped) while a session worked there, the
  hub reads that machine's list again, so the turn's end is not missed. A turn
  this hub never heard of at work marks nothing, like a local one.
- **Cleared by any client.** `sessionSeen.mark {sessionId}` (triage tier)
  removes the mark; `sessionSeen.get` (view tier) reads the document; every
  change publishes it whole as `sessionSeen.changed`.
- **What it says.** A row that waits, failed or finished unseen carries `line` in the sidebar
  document (the kernel's `status::line`): the command or question, the site its
  browser waits for, why its turn failed, or the first words of its reply
  (`lastTurn.reply`). `quietSince` stands in for a loader that would claim the
  agent is at work.
- **Rendering.** A marked session that is not busy reads **Finished** (**Limit**
  after a usage limit, which it keeps reading once opened) and has the
  mark for it at its edge (see "Marks" in
  [triage-view-and-lookout.md](triage-view-and-lookout.md)). Once seen, an idle session has no mark. A decision or a new turn outranks the mark. Native marks the open
  conversation seen when its window is focused, once per finished turn, and
  `/m-next` the open chat while the page is visible. The older web pages and
  the CLI do not read the marks yet.

### 7a. Looked at up to (`sessionRead`)

`sessionSeen` says a turn *ended* unopened, and opening the chat clears it. The
chat's unseen line needs something else: up to when anyone last looked, in the
middle of a turn too. The hub keeps one time per session for that
(`services/sessions/session_read.rs`), apart from `sessionSeen`.

- `sessionRead.get {sessionId}` (view tier) answers `{sessionId, at}`; `at` is
  null for a session no client ever marked, and then nothing is shown as new.
  A client reads it when it opens the chat, **before** it marks anything.
- `sessionRead.mark {sessionId, at?}` (triage tier) moves it to the hub's now
  (or `at`, for a linked machine whose clock runs ahead). It only moves
  forward. Every move publishes `sessionRead.changed {sessionId, at}`: one
  session's mark, not the document, because a chat being read moves it often.
- A linked machine's session is kept here, under `hub:<peer>/<id>`: where the
  reader is belongs to the hub they are connected to.
- Where the lines go, and when the unseen one moves or ends, is one set of
  rules written twice: `apps/native/src/conversation/chat_lines.rs` and
  `m-next/js/lines.js`, both held to `apps/native/tests/fixtures/chat-lines.json`.

### 8. Pinned, Later and Done (`sessionTriage`)

The sidebar (native and `/m-next`) lets the user decide where a lineage sits. The hub keeps that as shared view state in
`session-triage.json`:
`{version, linked, pinned: {id: {order, at}}, later: {id: {until, at}}, done: {id: {at}}, resurfaced: {id: at}}`,
keyed by lineage root. See `docs/triage-view-and-lookout.md` for the design.

- **Set by any client.** `sessionTriage.pin`, `.unpin`, `.reorder`, `.later`,
  `.done` and `.restore` are in the triage tier; `sessionTriage.get` is in the
  view tier. Every change publishes the whole document as
  `sessionTriage.changed`. `ifVersion` refuses a stale writer.
- **Done is not Archive.** A Done session keeps running and is still listed;
  it moves to the bottom of the sidebar.
- **Resurfaced by the hub only** (`services/hub-rs/src/services/sessions/session_triage.rs`),
  from the same observed local rows as `sessionSeen` (paired workers'
  proxy rows included): a request the user has not seen, or a turn that
  failed or was cut off since, brings back the lineage's Later and Done (a
  paired worker's proxy does not carry how its turn ended, so its failure
  reaches its manager only). A client restores Done when the user sends a
  message into the lineage.
- **A linked machine's sessions** are keyed `hub:<peer>/<id>`: the marks say
  where they sit in this hub's list, and that machine is not told of them.
- **Dropped with the session.** Archive, cleanup and forget remove a session's
  triage entries; undoing an archive does not restore them.
- **Rendering.** Native and `/m-next`.

### 9. One sidebar (`sidebar.get`)

Native and `/m-next` show the same list. Its rules (what is listed, sections,
order, nesting, status words and tones, model names, menu rows) live once, in
`crates/workspacer-kernel/src/sidebar` and `model_name.rs`. Native runs them
itself, because it must draw while the hub is unreachable; the hub runs them
for the phone (`services/hub-rs/src/services/sessions/sidebar`) and serves the
result. `contracts/sidebar-cases.json` holds both to one answer.

- **`sidebar.get {known?}`** (view tier): the whole list, `{version, view,
  sections, total, hosts, tidy?, assistant?, menuItems, rows}`, or
  `{version, same: true}` for whoever holds `known`. `loading: true` until the
  hub has read its fleet once.
- **`sidebar.changed`**: the new head, the rows that changed and `gone`, on top
  of version `base`. A client holding another version reads the list again.
  Published only while somebody has read the list in the last five minutes.
- **Shared by every client** (`sidebar.settings`, `sidebar.settingsChanged`;
  written by `sidebar.set` and `sidebar.clear`, triage tier): whether the
  first tidy was answered, and the cleared children. Each used to be kept
  per device; a client hands its old choices over once.
- **`view` is for older clients.** Some nightlies before 0.172.0 draw a
  Status or a Triage list by `sidebar.settings`' `view`, and one may still set it. While nobody has
  chosen, the hub says `triage`, so they show the list everyone else does (the
  stored value stays null). `sidebar.get` always answers with the one list and
  `view: "triage"`, whatever was chosen; newer clients read neither.
- **Per device:** the host and project filters, the search, which of Later and
  Done is open, the clock's 12 or 24 hours.

To change the list, change the kernel module, then rewrite the cases (see
`contracts/README.md`) and read the diff.

### Clients in scope

Every surface renders the same roster, Paused/Ended/Starting, Hide = archive
and the cleanup prompt:

- **native:** `apps/native`
- **web:** `/m-next`, `/m` and `/remote` (`services/hub-rs/assets/web/remote.html`)
- **CLI:** `apps/tui`

claudemon's built-in `watch` TUI reads claudemon directly, with no hub, and
stays a raw process view.

## Non-goals / follow-ups

- No `agent.removed` topic yet. Clients still converge on removal by re-reading
  the list. `sessions.close` publishing nothing is a pre-existing gap.
- Quiescence on hub-only/peer hubs will now see `starting` stream rows as
  `session-unknown` blockers. That matches the engine path, which already reads
  raw rows.
