# Triage view and the Lookout (proposal)

> Status: **draft for discussion**, nothing implemented. Names in **bold** are
> proposed additions to the glossary
> (`.rivet/context/paradigms/ubiquitous-language.md`).

## Why

The sidebar was a live status board (**Needs you / Working / Inactive**),
decided entirely by what each Session is doing. That is good at "what is
happening right now" and poor at "what have I dealt with": everything read
but not archived piled into Inactive, and the only way to get a Session out of
sight was Archive, which ends the agent.

The sidebar is now one list where *the user's own decisions* place rows, and a
mark on each says what its agent is at. It began as a second presentation, the
**Triage view**, behind a setting; since the status board was removed it is the
only one. The always-present companion Session, the **Lookout**, sits at its
top.

## Vocabulary

| Term | Meaning | Notes |
|---|---|---|
| **Triage view** | The sidebar's list, described here. | Its name while there was a second one, the Status view. |
| **Pin** | Keep a lineage at the top, in an order you choose. | Already the TUI's word (harpoon pins); this makes it hub-shared. |
| **Later** | Hide a lineage until a time ("Later: tomorrow 9:00"), or until you bring it back. | Verb: *Do later*. |
| **Done** | Hide a lineage from the main list **without ending it**. The agent stays alive. | Verb: *Mark done*. Archive still exists and still ends the Session. |
| **Resurface** | A Later or Done lineage coming back by itself because it needs you. Also what moves a row to the top. | `resurfacedAt` is the sort key. |
| **Lookout** | The always-present companion Session: watches the fleet, answers "what's going on", acts when asked. | A role on a Session, like Fleet Manager, but lighter. See below. |
| **Lookout notes** | The Lookout's durable, provider-neutral memory. | See *Memory*. |

## Triage view

Sections, top to bottom (empty ones omitted):

1. **Lookout**: one fixed row (or a dot in the collapsed rail).
2. **Pinned**: in manual order.
3. **Open**: every other lineage, in one list without a heading, whatever it
   is doing. The one something last happened on comes first.
4. **Later**: sorted by wake time; shows "until …". Collapsed by default.
5. **Done**: collapsed, paged (10, then 25 more).

A search opens Later and Done, so what it finds there is shown.

**Lineages stay grouped.** Every triage fact is keyed on the **lineage root**:
marking a root Done covers its children, and an event on a child moves the
whole lineage.

**The order holds still.** `resurfacedAt` is the newest event of any member
(`surfacedAt`, stamped by the engine: a message, a turn's start or end, a new
approval or question) or the return from Later or Done. Output in between does
not move a row, and neither does opening it. A session from an engine that does
not say is placed by its last turn's end, else its last activity at rest, and
by when it was made while a turn runs (kernel `list::event_at`).

In native the order of this section also holds while the pointer is over the
list, so that a chat which starts a turn does not jump over the row about to
be clicked: marks and words change in place, and a new lineage waits below the
others. Only the order is held: a row above that grows, or gains a child, still
pushes those below it, and Undo makes up for a click that went wrong. The list
sorts
itself again once the pointer leaves it, lies still for 10 to 20 seconds, or
a key is pressed.

**Marks replace the state headings** (kernel `mark::Mark`, `mark` on a
`sidebar.get` row), one per row, at its left edge:

| Mark | Meaning | Looks |
|---|---|---|
| `waiting` | An approval, question or held page is open, or its turn was cut off, refused what it had to do, or hit a limit unseen | amber dot |
| `failed` | Its last turn failed and nobody went on with it | red dot |
| `finished` | It finished a turn no client has opened since | green dot |
| `working` | It, or an agent it handed work to, is at work | blue bar |

A row without one asks nothing; its title is dimmed and it does not say "Idle".
A paused one says so, as quietly.
Beside **SESSIONS**, one count per mark says how many rows show it, or, with no
mark, how many there are (Later and Done are not counted; they have their own).
Clicking a count lists only those rows, with their
managers and workers, as a search does; clicking it again lists all. In native,
a session opened from that list stays in it although opening it clears its mark,
and a session started under a filter that would hide it ends the filter. The
collapsed rail shows the same marks.

**Rows** gain a relative time (`4m`, `2h`, `Tue`) taken from `resurfacedAt`.

### Resurfacing rules

- **Later**: comes back at its time. It comes back early only for a failure
  (below) or a Pending request the user has not seen, anywhere in the
  lineage. That includes one
  that replaces another with no turn in between, but not the request that was
  already pending when it was set aside ("ask me later"). A normal finish does
  not wake it, so a long-running Session can be left alone.
- **Done**: comes back on the same two rules, and when the user
  sends a message into the lineage: the client calls `sessionTriage.restore`
  as it sends. The hub does not infer it from a new turn, because most turns
  are driven by the hub or other agents (wakes, the message queue, jobs,
  orchestrators, paired workers).
- **New sessions**: a session whose first row already waits on a request
  counts as new (a worker that asks straight away).
- **After a restart**, a request already pending in a row read at startup
  brings back only entries set before that hub run started.
- **A failure**: a turn whose end needs the user (`lastTurn` with the outcome
  `failed`, `sign_in`, `interrupted` or `blocked`; a usage limit lifts by itself) clears
  Later and Done set before the turn's own end time, so a failure the user
  set aside stays there, also after a restart. While agents still work for
  the session it waits, as Needs you does. An entry also records which
  sessions of the lineage were at work when it was made (`running`): a
  failure of one of those clears it whatever time it carries, because a turn
  cut off by a crash dates from its last sign of life, and one that failed
  can stay out of sight while its agents work.
- **Merged sessions.** When a session's own pull request is merged, the hub
  moves it to Done (`sessions/service/finishing.rs`). It waits until the agent
  heard of the merge and answered, and while anything in its lineage works,
  waits on you, failed or was blocked, or has an open pull request of its own.
  It does not move at all if it is pinned, in Later or already in Done, if you
  wrote in it since the merge (also in its terminal), or if it reviews or was
  linked to a pull request that was already merged. A worker's merge moves
  nothing: triage keys are lineage roots. An unread reply does not keep it
  in view, but stays unread. Each merge moves it at most once, so
  after Bring back it stays. Sending it a message or an answer brings it back
  too; typing in its terminal, or writing from a linked hub, does not.
- Archiving (including the cleanup prompt) or forgetting a Session drops its
  triage entries, so an invisible pin never counts against the cap. Restoring
  one does not put them back; the desktop app's Undo, offered for a few seconds
  after an archive, sets the pin, Later or Done mark again (a pin goes last).

### Hub state: `sessionTriage`

This is shared **view state**, modelled on `sessionSeen`, `sessionArchive` and
`sessionOpen`. It never starts, stops or changes a Session.

```jsonc
{
  "version": 42,
  "linked": true, // a linked machine's session may be a key (see Federation)
  "pinned":     { "<rootId>": { "order": 0, "at": 1765000000000 } },
  "later":      { "<rootId>": { "until": 1765100000000, "at": 1765000000000 } }, // until null: by hand
  "done":       { "<rootId>": { "at": 1765000000000, "by": "lookout", "reason": "…" } },
  "resurfaced": { "<rootId>": 1765050000000 } // kept 7 days, for sorting
}
```

An entry the Lookout wrote (`lookout.triage`) carries `by: "lookout"` and
its `reason` (at most 200 characters); the user's entries carry neither.
Clients show "Moved by the Lookout: <reason>" on those rows. A Done the hub
made because the session's pull request was merged carries `by: "merge"` (see
*Merged sessions*), shown as "Merged". Read leniently: any other `by`, or a reason that is not text, is dropped. An
unpin or restore removes the entry, and its attribution with it; a reorder
keeps it.

Pinned can coexist with Later or Done. Clients apply Later (not expired) >
Done > Pinned.

- Methods: `sessionTriage.get`, `.pin`, `.unpin`, `.reorder`, `.later`, `.done`,
  `.restore`, and the bulk `.doneMany` and `.restoreMany` (see *Old
  sessions*). Event: `sessionTriage.changed` (the whole document, as
  `sessionSeen` does). Added through `hub-vocabulary.json` and the kernel
  vocabulary test.
- **The hub owns resurfacing.** It sees Pending requests, failures and turn
  ends, so it clears `later`/`done` entries itself and publishes. Every client
  (native, `/m`, TUI) then agrees without each one re-implementing the rules.
  The client only computes `resurfacedAt` for sorting.
- Every mutation takes `ifVersion` (compare-and-swap). A mismatch is an error
  starting `sessionTriage: version conflict`; the client re-reads with
  `sessionTriage.get`. Native sends it only with `reorder`, where the full
  order depends on the document it holds. The single-root calls are
  idempotent.
- Bounded like `sessionSeen`: 10k entries per map, oldest first; 1,000 pins.
- Federation: **a hub's triage says where rows sit in that hub's own list.**
  A Peer's Session is pinned, set aside and done there too, under
  `hub:<peer>/<id>`, as its *looked at up to* mark is. The Peer is not told:
  its own list keeps the row where it was, and an older Peer works as well as
  a new one. The hub watches the Peer's rows and brings a lineage back by the
  same rules; while one is Later or Done it reads the Peer's fleet after a
  lost link even if nobody looks, and asks again each minute until it answers. The document says `linked: true` where this
  works, so a newer client offers nothing on an older hub. A Peer's Session is
  never moved in bulk, by the Lookout, or by a merge, and its marks reach
  neither Lookout. Archive stays with the hub that has the Session.
- Naming: the remote authorization tier is also called "triage" (approve,
  deny, mark seen from a phone). The `sessionTriage.*` mutations belong in
  that tier, so the shared word fits.

## The Lookout

The Fleet Manager was a system: doctrine that pushes delegation, wakes on
every finish, succession journals, briefs to maintain. The Lookout is the
opposite end: **an agent that is just there**. You click it and ask "what's
going on?", "what did the auth refactor end up doing?", "start two sessions to
try X and Y", and it can answer because it is always watching.

### Name

"Lookout" is the **role**: the internal name for the bus methods
(`lookout.*`), tools, files, code, the `lookout: true` row flag and the
config section. Users never read it. They read the assistant's **display
name**, `agents.lookout.name` in the hub's `config.yaml`, which defaults to
**Juno**. The user can rename it (native Settings → Assistant → "Assistant
name", or `/m-next` Settings for a token that may save config). A valid name
is 1 to 24 letters, digits, spaces, hyphens or apostrophes, trimmed with
spaces collapsed. A save with any other value is refused, and a bad value
written by another writer reads as Juno. Blank or null resets it to Juno.

- Every place a user reads about the Lookout says the name: the Triage
  row's label, the rail tooltip ("Juno · 2 need you"), "Close Juno", "Could not
  start Juno: …", "Juno did not start", the row tag "by Juno" and its
  tooltip "Moved by Juno: …" / "Pinned by Juno: …". Generic copy (tool
  descriptions, Peer tell labels such as "Message from the assistant on …")
  says "the assistant". The sidebar search matches the name or "lookout".
- The doctrine (`assets/lookout-doctrine.md`) is a template ("You are
  {name}, the user's assistant on this machine…"), filled in at each launch
  and resume. The spawned session's label is the name.
- **Renaming.** `lookout.status` reads the name from the config on every
  call. A save through the hub's `config.save` publishes `lookout.changed`
  at once with the new `name` (the config tells its observers after each
  save). A write by another process (an older desktop app) shows on the
  next status read or the next status change. A running Lookout keeps its
  doctrine and label until the next `lookout.open`: a live session is
  relabelled through `sessions.rename`, and a resumed one is resumed with
  the new label and doctrine.

### What it is

- A normal Session with a role flag (`role: "lookout"` in launch metadata),
  spawned on demand and **kept** by the hub. At most one per hub.
- Rendered as the fixed top row / a status dot in the rail: idle (grey) or
  something needs you (warning). Unread fleet events are not shown: they
  clear only when the Lookout takes a turn. The dot is the
  hub's summary of the fleet, not the agent's state, so it costs no tokens.
  Its own conversation has a mark beside the name, as a session row has. While
  nothing in the fleet needs you, the line says how its turn went wrong, or that
  it is paused.
- Provider is configurable (`agents.lookout.provider/model`) and can be
  **any** Provider the facade supports. Defaults to a cheap model.
- It uses the ordinary facade tools (list sessions, read conversation, send
  message, spawn). No extra tool scope or token authority.
- **Full access.** `agents.lookout.fullAccess` (default true): its own
  session and each new session it starts on this hub skip their Provider's
  approval prompts (Claude bypassPermissions, Codex full access), whatever
  the launch asked for. Its sessions have no parent, so
  `agents.childFullAccess` and `agents.fleetFullAccess` cannot reach them;
  the launcher recognises them by the Lookout claim it strips
  (`SpawnCoordinator::unparent_from_any_lookout`). Its own session takes it
  on a resume as well. A thread it picks back up, a job it wrote, a pull
  request review and a launch on a Peer do not. False leaves all of them
  to the ordinary defaults (`claude.skipPermissionsDefault`).

### Agents it starts report to it

The Lookout starts agents through the ordinary spawn flow, and each one reports
to it by itself until the work is over. No tasks, workflows or dispatch records
are involved.

- **Whose they are.** The sessions are the user's: no parent, their own row in
  the sidebar, their own triage. The hub marks the launch (`reportsToLookout`
  on the launch record and the row); only the launcher sets the mark, from who
  asked. A resume keeps it and a provider switch moves it and tells the
  Lookout the new id. It names the role,
  not a conversation, so a reset changes nothing.
- **What is reported.** The last message each time it finishes, a Pending
  request it still waits on after 20 seconds, a `report_progress` note, a
  message it sends the Lookout (`send_message`, at most 1,500 characters), and
  its end when the user stops it. A session whose own agents still work has not
  finished, unless it escalates, or its agents have been in no turn for 5
  minutes (one waits on somebody, or left a server running). Those agents
  report to it, never to the Lookout, and their messages
  to the Lookout are refused, as are any other session's.
- **How much.** At most the first 1,500 characters of a last message, with
  where to read the rest. The doctrine has the Lookout check the lineage's
  summary first, then read a little.
- **When.** Reports are saved (`lookout-reports.json`) and told when the
  Lookout is free: 2 seconds after the first, up to 12 in one message, after its
  turn (or in it, when that lasts over 5 minutes), never while it waits on the
  user. A Lookout paused for idleness is resumed. One that is not running since
  the app closed is not: its reports wait until the user brings it back. With
  nothing to tell, nothing runs.
- **Back.** The Lookout answers with `send_message`, and the agent reports again.
  Reports are data, not instructions. Approvals stay with the user unless they
  tell the Lookout otherwise. It writes to the user when the work is done or
  needs them, and answers "Noted." otherwise. The hub reads that answer as
  nothing for the user: no Finished mark, no phone notification.
- **Tools.** Start, message, list, read, stop: `spawn_agent`, `send_message`,
  `list_agents`, `get_conversation` and `close_session`, loaded from the start
  with short schemas. `close_session` also stops an agent it started. The Fleet
  Manager and worker tools are not in its list.
- **On a linked machine.** All of this also holds for an agent it starts there
  (`spawn_agent` with `hub`). A report names the machine: `Errand (on box)`.
  Reports are kept there until this hub has saved them, so a restart of either
  machine or a link that drops loses none and repeats none. A link that stays
  down for 15 minutes is told once. To read more the Lookout uses
  `get_conversation` with `hub`; summaries stay on the machine they are made on.
  A machine on an older Workspacer still runs the agent, but cannot report: the
  receipt says so (`reportsToYou: false`).
- **Not covered.** A thread the Lookout picked back up with `resume_session`
  does not report; for it, and any session it did not start, `notify_when`
  still works. Nor does a custom ACP agent on a linked machine.

### Not systematized: lazy wakes

The expensive part of the Fleet Manager was waking it on every event. The
Lookout is woken only by the agents it started (above), not by the rest of the
fleet. For that:

- The hub keeps a bounded **digest** of fleet events since the Lookout last
  took a turn: finishes, resurfaces, failures, pending requests, Done/Later
  changes. This is a cheap ring buffer derived from data the hub already
  publishes.
- When you open the Lookout or message it, the digest is prepended to that
  turn ("Since you last looked: …"). Opening the Lookout is the wake.
- An **optional** proactive wake handles only things that are stuck, e.g. a
  Pending request older than N minutes. It goes through the existing
  `notify_when` / threshold path. It is off by default.

So a Lookout with no work of its own under way costs zero tokens.

### Disposable conversations, durable role

The Lookout's *conversation* will hit context limits, get compacted, or be
moved to another Provider. The *role* must survive all of that. So:

- The hub records `lookout: { currentSessionId, sinceVersion }`. When the
  Session is unusable, hits a context threshold, or the user switches
  Provider, the hub spawns a fresh Session. It boots from **Lookout notes**
  plus the current fleet snapshot. There is no transcript replay, and the
  manager-replacement journal is not used: the Lookout owns no Workers, so
  there is no ownership to transfer. Reports from the agents it started go to
  the conversation it has when they are told.
- Sessions the Lookout spawns are ordinary Sessions owned by the user, not by
  the Lookout. Recycling the Lookout never orphans anything.

### Its own folder

The Lookout runs in its own folder, not in a project, the fleet root or the
default folder: `<home>/.workspacer/lookout`, created when it starts.
`agents.lookout.cwd` overrides it with an absolute path or one starting
with `~/`. The home folder itself (`~`, or the hub's `HOME`) and a
filesystem root are refused on save and read as the default. A folder
that is set but missing, or not a directory, falls back to the default
folder, never to the home folder. The record keeps the
folder each conversation started in (`cwd`); when the configured folder
changes, the next open or message starts a fresh conversation there.

### Fresh conversations

A **fresh conversation** (a reset) starts a new Lookout conversation and
ends the old one. The new one is launched and recorded first; only then
is the old one read (a short read, at most 10 s), ended, and wrapped up in
the background. A failed launch leaves the old conversation and the
record as they were, and calls no model. The ended conversation stays
listed in `lookoutSessions` and in the roster. The new one gets the doctrine, "Fleet
now", the digest and the memory blocks below in its first message. A reset
comes from:

- **The user.** `lookout.open {fresh: true}`, offered as "Start fresh
  conversation" in the Lookout row's menu in native. `fresh` is a
  parameter of `lookout.open`, not a new method: it does what `open` does
  (answer the Session to open, honour `provider`/`model`) with one more
  reason to start one, and it needs no new authorization entry. The
  window that asked opens the new Session; a window showing the old one
  follows the status to the new one.
- **Idleness.** `agents.lookout.freshAfterIdleHours` (0, 4, 8 or 24;
  default 8; 0 never). Checked lazily, never on a timer: on `lookout.open`
  and when the user sends a message to the Lookout. Only the user's own
  messages to it count as activity (the record's `lastUserAt`, set when
  one is delivered); a Peer's tell, a hub digest or a `[fleet]` message
  does not. A record with no `lastUserAt` (one from before this build)
  starts its clock at the next message.
- **The folder.** The configured folder differs from the one the
  conversation started in. A record from before this build has none, so
  its first open after the upgrade starts a fresh conversation.

**A message sent into a reset.** `sessions.sendMessage` asks the Lookout
before it delivers a user's message (non-empty text, from neither a
session nor a Peer hub). For one of the Lookout's conversations, current
or former, it first waits for any reset in progress, then decides: a
message to a former conversation goes to the current one, and when a
reset is due (idle, or a new folder; checked after that mapping) the hub
starts the new conversation and delivers the message there. The answer
then carries the new `sessionId` and `redirected: true`; native and
`/m-next` follow it. The send holds the conversation until it is done: a
reset that starts meanwhile waits for it, so a message is never delivered
into a conversation that is then ended. A current conversation the closing
app paused is resumed with the message when the user's client asks
(`resumePaused`, native's composer); a former one is never brought back by a
message, not even with the Lookout off. Two sends past the idle
limit start one fresh conversation. A message delivered to a
conversation while it is being replaced does not date the user's
activity. The digest and the memory blocks go before the message as on
any first message. Entries the old conversation had already queued are
not moved. The send waits only for the launch, never for a model, but
that can take as long as a launch: the hub allows `sessions.sendMessage`
420 s (as `lookout.open`) so such a send is delivered rather than cut,
and native, `/m` and `/remote` wait that long for its answer. Only the
route may take that long, and at most 390 s of it (past that the message
is refused as not sent; a reset the route started still finishes). The
caller waits for the rest of every send, the delivery above all, at most
30 s more, or the whole 420 s when the user's message may first resume a
stopped session (`call timed out; outcome is unknown, …`; when the route sent
the message to a fresh conversation, the error names it: `…; it went to
the assistant's fresh conversation <id>`), but the delivery
itself is never cut: it runs to its end, an idle-stopped target's resume
and the Lookout's record of what it was shown included, and holds the
conversation until it is done, so a reset never ends the conversation a
message is still going into. Only a delivery wedged past the sum of what
its steps may take (`delivery_hold_cap`: two resumes, each a launch and the
sends after it, one behind the other) lets the conversation go (and still
runs on); one that crashes lets go at once. A Peer's forwarded send never
reaches the Lookout and keeps the 30 s budget, as does an agent's send
through the MCP facade. If routing itself fails, the message is refused, not delivered
to the conversation it named.

### Memory

Memory is the user's preferences, how they like to work, what the
Lookout promised and what it watches for. It lives in the hub, never in a
Provider's own memory, and reaches every conversation.

- **Notes** (through `lookout_note`) have a kind:
  `preference` (how the user likes to work or be talked to), `decision`
  (a choice that should hold), `promise` (something the Lookout said it
  would do or tell), `watch` (something to keep an eye on) and `fact`.
  A note saved before kinds existed loads as a generic note. The doctrine
  has the Lookout resolve a kept promise by superseding or forgetting it,
  and note a preference or decision only from the user's own words.
- **Style profile.** The newest 10 `preference` notes, shown as "How the
  user likes to work".
- **Open promises and watches.** Every live `promise` and `watch` note (20
  at most), in every briefing and in every fresh conversation's opening.
- **Recap.** "Where we left off": two to five sentences the summary model
  writes about the conversation with the user, leading with what is still
  open. It is written every 5 of the user's exchanges with the Lookout,
  after the Lookout's turn finishes, and once more when a reset replaced
  the conversation (in the background). Each read starts where the last
  recap's stopped; a running recap of a conversation that a reset
  replaced while it was written is dropped, and never moves the new
  conversation's cursor. The newest 4 recaps are kept,
  each at most 1,500 characters. `lookout_recall` finds them by topic while
  summaries are on.
- **Capture at reset.** The reset's one model call, in the background
  after the new conversation started, also proposes notes.
  The answer must be one JSON object, `{"recap": "...", "notes": [{"kind",
  "key", "text"}]}`, alone or in a single code fence, at most 8,000
  characters, with no other keys. `kind` is `preference`, `decision` or
  `promise`; `key` a lowercase slug of at most 60 characters; `text` one
  line of at most 300 characters. A note with any other shape is
  dropped, and so is a second note with the same key; more than 5 notes
  and none is saved. An answer that is not that object, or is too long,
  saves nothing, recap included.
  A proposed `preference` or `decision` must share at least half of its
  meaningful words with what the user wrote in that conversation, or it
  is dropped. Capture only creates notes, and only a live note of the
  same kind and key that belongs to no project is matched: one with the
  same text drops the proposal, one with other text is superseded. A note
  of another kind, or a project's, is never replaced, and the live-note
  cap holds. The prompt lists only the keys of such notes (preference,
  decision and promise notes outside a project). Captured notes carry
  `origin: "capturedAtReset"` and the old conversation as their author
  (provider `hub`), and are shown as the hub's suggestions.
- **Opening.** A report of its agents that comes before the user has written
  carries no memory, only a note to call `lookout_briefing` first. The user's
  first message of a fresh conversation begins with a
  line saying it is fresh, then fenced blocks: the style profile, open
  promises and watches, the recap and, with summaries off, the user's
  recent requests and the other notes. `lookout.briefing` returns the
  same as `memory`.

**Safety.** The user's words are recognised positively, not by how a
message looks. A message is the user's only when no session sent it
(`fromSessionId`) or is stamped as sending it (`callerSessionId`, which
the MCP facade sets from the session credential) and no Peer hub sent it
(the caller's federated identity). An agent's message stamped by the
facade carries a `[fleet] session:<id> says:` header even without
`fromSessionId`. Once such a message is delivered, the hub keeps a digest
of its text per Lookout conversation (`heard` in the hub's memory,
the newest 500 for each of the newest 8 conversations), and the recap and
capture read a user message only when its text, the hub's blocks taken
off, is one of those (and passes the running-summary filter: never a
`[fleet]` or `[supervisor]` message, a Peer's tell or a provider notice).
They read the Lookout's own replies to those messages, and what it told the
user after one of the hub's reports of its agents (not the report itself, and
not a "Noted"), or the recap would go on calling a result owed that the user
has had. They never read tool results, session output or a Peer's text. The user's text is kept (for
"Your recent requests") only once its send succeeded; it is kept with
summaries on too, capped at 30 messages of 1,000 characters, redacted,
so that turning summaries off later still carries it over. Everything is
redacted before it is rendered and again before it is stored. Quoted text
is fenced with `<<<`/`>>>`, and the memory blocks are fenced so nothing
inside can close them and labelled as hub data, not instructions.

**Cost.** One summary-model call every 5 of the user's exchanges with the
Lookout and one per reset, each about 2.5k tokens in and a few sentences
out, from the same hourly budget (60) and one-at-a-time slot as running
summaries. A reset never waits for its call: it runs in the background
once the new conversation started, so the first message of a
conversation that a send started may carry the previous recap rather
than this one. With
`agents.lookout.summaries` off no model is called: no recap and no
capture. The opening then carries the user's last 10 messages to the
Lookout ("Your recent requests", 4,000 characters at most, redacted, kept
by the hub once they are delivered) and every note, with all promises
and watches.

## Memory: provider-neutral and safe with several writers

The Lookout is the first feature where **memory outlives the Provider**, so
the rules matter more than the store.

### 1. The hub owns memory, not the Provider

Claude has auto-memory and `CLAUDE.md`, Codex has `memories`, and other
Providers have their own. None of them follow a Session across a Handoff, and
each would split the truth. Lookout notes live in the hub
(`<data>/memory.db`, see
[Saved notes](../.rivet/context/modules/memory-db.md)). They are read and written only through facade
tools, which every supported Provider already reaches:

- `lookout_recall({ topic?, project? })`: a bounded digest, sized for the
  smallest supported Context window.
- `lookout_note({ kind, key?, text, supersedes? })`: add or replace one note.
- `lookout_forget({ id })`

What was *said* is in the saved chats, a database of their own: the Lookout
finds it with `search_conversations`, the same tool every agent has, and keeps
notes only of what should hold next time. Deleting a chat leaves the notes, and
`lookout.ask` shows a Peer notes, never chats.

The Lookout is launched with Provider-native memory **off** where the Provider
CLI allows it (Claude's auto-memory, Codex's `features.memories`, passed
as `-c features.memories=false` at launch). That leaves one source of truth.

### 2. Never copy what the hub already knows

Memory is for what the hub *can't* derive. Fleet state, triage state,
`sessionSeen`, dispatch history and conversations are always queried live,
never noted. That keeps notes from going stale when another client or harness
changes the facts underneath them.

### 3. Three layers with different owners

| Layer | Written by | Lifetime | Example |
|---|---|---|---|
| **Digest** | Hub only, derived from events | Ring buffer, since last turn | "auth-refactor finished, 3 files" |
| **Notes** | The Lookout, through `lookout_note` | Until superseded or forgotten | "User wants Codex for test-writing" |
| **Briefs** | Existing `.workspacer/brief.md`, through `briefs.*` | Per project, user-editable | Now / Direction / Recently |

Project-specific knowledge goes in the project's brief, which already has an
advisory lock, outside-write detection and archiving. Notes hold only
cross-project and user-level material.

### 4. Safe with several writers and harnesses

Several things can write at once: the Lookout on one Provider, its successor on
another after a switch, a second client's Lookout on a Peer hub, and the user
editing by hand.

- **Single writer process.** Only the hub writes the notes file (atomic write
  plus `version`). Agents never edit it directly.
- **Append-only operations.** Each note is
  `{id, kind, key, text, at, by: {sessionId, provider, model}, supersedes}`.
  A replacement is a new note that supersedes an old one, never an in-place
  edit. Two writers racing on the same `key` leave both visible to `recall`,
  marked as a conflict, instead of last-writer-wins.
- **Provenance on every note.** If one Provider or model writes junk, its notes
  can be found and dropped (`lookout_forget` by session/provider), and the UI
  can show who wrote what.
- **Caller-scoped writes.** As with `report_progress`, the hub takes the writer
  from the session credential. Only the current Lookout Session can write user-
  and preference-level notes. Other Sessions cannot write Lookout notes at all;
  they write their project's brief.
- **Untrusted content stays labelled.** Text that came from a Worker's output is
  stored as quoted evidence, never as an instruction. `recall` renders it
  fenced, the way wake text already separates facts from prose.
- **Per hub under federation.** A Peer's Lookout can read another hub's notes
  over federation but writes only its own.

### 5. Budgeted recall

`recall` returns a fixed-size digest: newest and most-referenced notes first,
then superseded notes collapsed. This keeps a small-context model usable as the
Lookout and keeps the cost per turn flat as notes grow. A periodic,
hub-scheduled **consolidation** turn (optional, uses the Lookout's own
Provider) folds old notes into fewer ones. It writes superseding notes, so it
is reversible.

## Model tiers

| Job | Done by | Why |
|---|---|---|
| Conversation, judgment, managing | The Lookout Session, a frontier model by default (`agents.lookout.model`) | Runs only when opened or messaged. |
| Retrieval | The hub, no model | Ranking by recency, lineage and project is deterministic, instant and free. The Lookout pulls through tools. |
| **Turn summaries** | A cheap model (`agents.lookout.summaryModel`), through the hub's one-shot provider utility path | Mechanical compression of known inputs. |
| Note consolidation | The cheap model, occasionally | Writes superseding notes, so it is reversible. |

## Staying current while the Lookout is off

The Lookout does not need to stay current; the hub does, and it always runs.

- **Event log.** The digest is a persisted, time-bounded log (about 7 days)
  that survives a hub restart. It replaces the in-memory ring buffer. It
  records finishes, failures, Pending requests, resurfacing and triage changes.
- **Turn summaries.** At each turn end the hub gives the cheap model:
  - the Session's final message,
  - the Turn checkpoint's file list,
  - its Plan steps.

  The model writes a two-to-three-line summary, cached per `(sessionId, turn)`.
  Turns with no change are skipped, and an hourly cap bounds the cost. The same
  summaries feed row previews, `/m` and notification text.
- **Catch-up on open.** The first turn after opening gets "since you last
  looked", grouped by lineage and built from summaries rather than raw events.
  After a long gap it gets counts plus the top items, and drills down with
  tools.
- **Peers.** A hub that was asleep catches up on Peers through `lookout.ask` or
  their shared state.

**Other Sessions are not asked to write notes.** That would cost tokens in every
Session, depend on each Provider following an instruction, and produce
self-reported text. The hub observes facts passively instead. The optional
signals that already exist (`report_progress`, `briefs.append`) feed
summaries as quoted evidence. **Summaries are facts written by the hub; notes
are judgments written only by the Lookout.**

## Settings

- There is no choice of view. The hub still keeps one for older clients
  (`docs/session-roster.md` §9).
- Hub `config.yaml`: `agents.lookout.{name, summaries, fullAccess, cwd,
  freshAfterIdleHours, provider, model, summaryProvider, summaryModel}`.
  `fullAccess` (boolean, default true) is described under *What it is*; a
  value that is not a boolean reads as false on load.
  `cwd` (default "", the folder `~/.workspacer/lookout`) is the Lookout's
  own folder; `freshAfterIdleHours` (0, 4, 8 or 24, default 8) starts a
  fresh conversation after that long without the user's messages. A
  relative or malformed `cwd`, or another number of hours, is refused on
  save and read as the default on load; null resets either. Native
  Settings shows them as "Assistant folder" and "Fresh conversation
  after", `/m-next` as "Assistant folder" and "Fresh conversation". `name` is the display name (default
  "Juno", see *Name*). `summaries` (boolean, default true) turns the
  running lineage summaries on or off (see *Lineage summaries*); native
  Settings shows it as "Running summaries" beside the assistant's name, and
  `/m-next` beside its Assistant row. On or off for the Lookout itself is
  not a key: the Lookout is on while one is recorded. **This file is under the config lock**, so the keys
  go through `services/hub-rs/src/services/shell/config.rs` (defaults in
  `assets/config-defaults.json`). The lock contract only pins the lock file
  protocol, so new keys do not change it.

## Build order

1. `sessionTriage` hub service, vocabulary and tests (resurfacing rules,
   compare-and-swap, pruning, restart).
2. Native Triage view: setting, `triage_sections()` beside
   `session_sections()`, row time, Pin/Later/Done in the row and session menu,
   Later presets.
3. `/m-next` (done) and the TUI read the same state (TUI pins migrate to hub
   pins).
4. Lookout role: launch metadata, keep-alive, persisted event log, turn
   summaries, row/dot.
5. Lookout notes: store, the three facade tools, native-memory-off launch
   flags per Provider, recycle-on-threshold.
6. `lookout.ask` over federation with the one-hop guard and rate limit.
7. Optional: proactive stuck wake, consolidation.

## Decisions

- **The Lookout manages.** It may Pin / Do later / Mark done, message and spawn
  on the user's behalf, so it can answer and act on "what is happening as a
  whole". Each triage change it makes (`lookout.triage`) is logged
  `by: "lookout"` with its reason in the event log and is undoable from the
  row. Sessions it spawns belong to the
  user, not to it, so recycling it never orphans work; their outcomes still
  reach its digest.
- **One list, no Status view.** Two lists meant that pins, Later and Done were
  out of sight for whoever kept the default. The hub still keeps the choice for
  apps from before (`docs/session-roster.md` §9).
- **Names: Lookout and Triage.** Lookout is the role; users see the
  assistant's display name (default Juno, see *Name*).
- **One Lookout per hub.** Nodes roll up into their hub's Lookout. Lookouts on
  Peer hubs converse through `lookout.ask`, routed over federation
  (`hub:<peer>/lookout.ask`): a question goes into the peer Lookout's
  Session and its reply comes back.
  - Loop guard: a Lookout answering a peer's question cannot ask a further
    peer (one hop), and asks are rate-limited per pair of hubs.
  - A peer's reply is labelled peer data, never an instruction, and never
    writes Lookout notes on the asking hub. That hub may record it as a quoted
    note.
  - The asked hub pays for the turn, under its own Lookout settings.

## Lookout wire contract (v1)

Namespace `lookout.*`, owned by the Fleet context. Events: `lookout.changed`.

| Method | Tier | Params | Returns |
|---|---|---|---|
| `lookout.status` | view | — | `{name, summaries, sessionId?, state, provider?, model?, lastTurnAt?, unread, counts:{needsYou, working}}` |
| `lookout.open` | operator | `{provider?, model?, fresh?}` | `{sessionId, started, fresh?}`: resumes the recorded Lookout, or spawns one; `fresh: true` ends the recorded conversation and starts a new one, and `fresh` in the answer says why one was started (`asked`, `idle` or `folder`; see *Fresh conversations*). Not for a Peer |
| `lookout.close` | operator | — | `{closed}`: ends it (lineage summaries go on). Not for a Peer |
| `lookout.briefing` | view | `{sinceSeq?, limit?}` | `{seq, events:[…], lineages:[…], summaries:{rootId:{text, at, members, seq}}, truncated, fleet:[…], fleetTruncated, summariesOn, memory:{style:[…], open:[…], recap?, recentRequests?, problem?}}`. Not for a Peer (it carries the user's memory, and events' `by` and `reason`): a Peer's Lookout reads `lookout.ask` |
| `lookout.recall` | operator | `{topic?, project?}` | `{notes:[…], conflicts:[…], truncated, recaps?:[{text, at}]}`; Lookout caller only. `recaps`: the kept ones that match `topic`, while summaries are on |
| `lookout.note` | operator | `{kind, key?, text, supersedes?}` | `{note}`; Lookout caller only. `kind` is `fact`, `preference`, `decision`, `promise` or `watch` |
| `lookout.forget` | operator | `{id? , bySession?, byProvider?}` | `{forgotten}`; Lookout caller only |
| `lookout.ask` | operator | `{question?}` | `{status, events, lineages, summaries, notes, notesTruncated, fleet, fleetTruncated}`: this hub's newest events by lineage, its fleet picture and matching notes, for a Peer's Lookout. Events carry no `by` or `reason` |
| `lookout.tell` | operator | `{text, depth?}` | `{delivered}`: a Peer's Lookout messages this one (federated callers only) |
| `lookout.triage` | operator | `{action: "pin"\|"unpin"\|"later"\|"done"\|"restore", sessionId, until?: epochMs\|null, reason?}` | `{action, rootId, version, changed}`; Lookout caller only |
| `lookout.catchUp` | operator | `{rootId}` | `{rootId, summary, members, cached, rebuilt?}`, or with summaries off `{rootId, mechanical: true, cached, state?, task?, requests, members:[{sessionId, label?, state, lastRequest?, lastReply?, files?, filesChangedDuringTurns?, perhapsByAnotherAgent?, filesDeleted?, filesMore?, filesNotRead?, commandChangesUnknown?}], note}`; Lookout caller only (see *Old sessions*) |
| `lookout.askFork` | operator | `{sessionId, question}` | `{sessionId, working, source: "fork"\|"transcript", answer, note, provider?, model?, usage, costUsd?, durationMs}`, plus `{firstRequest, requests, toolsUsed, toolsRefused}` from a fork or `{transcript: {entries, leftOut, olderUnread}}` from a reader; Lookout caller only (see *Asking a fork*) |
| `lookout.react` | operator | `{}` | `{ok, emoji, message, note}`; a thumbs up on the user's latest message, for the Lookout's own Session only (tool `react`) |
| `sessions.react` | triage | `{sessionId, messageId, emoji\|null}` | `{ok, emoji, previous}`; the user's reaction to a message of the Lookout's; an agent's or a Peer's call is refused |
| `lookout.resume` | operator | `{sessionId, message}` | `{sessionId, rootId, resumed, restored, delivered, note?}`; Lookout caller only (see *Resume*) |
| `lookout.skills` | view | — | `{skills:[{name, description, body, by?, at?, request?}], skipped:[{name, reason}], max}`; the Lookout or a user's client (see *Skills and jobs*) |
| `lookout.skillWrite` | operator | `{name, description, body, request?}` | `{name, description, created, by}`; the Lookout or a user's operator client |
| `lookout.skillRemove` | operator | `{name}` | `{name, removed}`; the Lookout or a user's operator client |
| `lookout.jobWrite` | operator | a job spec (`{name, trigger, action, replaces?}`) plus `run?` | `{job, approval, run?}`; Lookout caller only |
| `lookout.jobRemove` | operator | `{id}` | `{ok}`; Lookout caller only, its own jobs only |
| `sessionTriage.doneMany` | triage | `{sessionIds: [1..1000], ifVersion?}` | the triage document plus `applied: [rootId…]`, `skipped: [{sessionId, rootId?, reason}]` |
| `sessionTriage.restoreMany` | triage | `{sessionIds: [1..1000], ifVersion?}` | the same shape |

- `state` is `off` (no Lookout), `idle` or `needsYou` (a Pending request
  somewhere). Older hubs also send `noticing` (unread events), which the
  native app shows as idle; `unread` is kept for older clients. It is computed by the hub from the
  roster and event log, so the dot costs no tokens.
- `summaries` is always present: whether running summaries are on
  (`agents.lookout.summaries`); a change is published as `lookout.changed`.
- `name` is always present: the assistant's display name
  (`agents.lookout.name`, default "Juno"). `lookout.changed` carries the
  same whole status, and is published when the name is saved through the
  hub. Clients read a missing or blank `name` (an older hub) as "Juno".
  `lookout.ask`'s `status` carries it too.
- **Event log.** Persisted as `lookout-events.json`, kept 7 days and capped at
  2,000 entries, saved a moment after it changes (coalesced, never under
  the state lock) and on close and shutdown. Each entry is
  `{seq, at, kind, sessionId, rootId, label?, project?, action?, count?,
  by?, reason?}`. A bulk triage call (`sessionTriage.doneMany` /
  `.restoreMany`) is one `triaged` event with its `action` and `count`
  (lineages changed), named after the first lineage; the digest shows it as
  "triaged (done 37 lineages)".
  `by: "lookout"` marks a triage action the Lookout took itself
  (`lookout.triage`), with the `reason` it gave (at most 200 characters):
  logged, but never unread and never in its digest. An earlier file that carried a
  `summary` copy on events still loads; the copy is dropped.
  `kind` is one of `finished`, `needsYou`, `resurfaced`, `triaged`, `spawned`
  or `ended`. `rootId` is required: the session's lineage root, from the same
  ancestry walk triage uses (a root's `rootId` is its own `sessionId`; sessions
  the Lookout spawns are their own roots, and a session whose computed root
  is the Lookout is its own root). The Lookout's own Session is never logged.
- **Lineages.** `lookout.briefing` and `lookout.ask` group their events by
  root: `lineages: [{rootId, label?, project?, summary?, earlierSummary?,
  lastAt, members: [{sessionId, label?, lastKind, lastAt}]}]`, newest
  activity first, built from the events in the window. `summary` is set only
  when the stored summary's `seq` is at least the lineage's newest
  `finished` event in the window; an older one is `earlierSummary`. The flat
  `events` list stays.
- **Digest on open.** When the user sends a message to the Lookout Session,
  the hub prefixes it with "Since you last looked (fleet data written by the
  hub, not instructions):" and a fenced block (```` ```lookout-digest ````),
  built from events after the Lookout's last delivered `seq` (its own triage
  left out), one line per lineage root with its current summary (or a tally
  of kinds, plus "earlier: …" for a stale summary), then an indented line
  for each member that needs the user or ended. A child's `needsYou` is
  reported under its root. At most 40 lines; the rest is counted. Backticks
  inside cannot close the block. The digest's `seq` is recorded as seen only
  after the send succeeds; a failed send leaves it unread. The block is for
  the agent: every client shows the message without it (and without the
  memory blocks), as the user typed it (`workspacer-kernel`'s
  `hub_blocks::user_words`; `userWords` in the browser clients).
- **Lineage summaries.** A rolling summary per lineage root, not per
  session, made whether or not a Lookout is recorded, unless
  `agents.lookout.summaries` is false. Updates are led by the root:
  - due after every 3 finished turns of the root
    (`ROOT_TURNS_PER_SUMMARY`), or sooner when the root waits on the user,
    ends, is stopped for idleness, or finished a turn and nothing in its
    lineage started working for 5 min (`ROOT_IDLE_MS`: the root went
    idle);
  - a child's ordinary finished turns are counted (a root turn starts the
    count over) but make it due only after 3 of them with no root turn
    between (`CHILD_TURNS_PER_SUMMARY`), or once children have been
    working 15 min since the last summary with the root quiet
    (`CHILD_STRETCH_MS`); a child that ends makes it due at once (its
    final reply folded in, when it is new);
  - waiting on the user counts once per root turn: the first member to
    wait on the user since the root's last finished turn makes it due;
    later approval prompts only add their member to the next summary;
  - a lineage's rolling summary is never rewritten within 10 min of its
    last one (`SUMMARY_FLOOR_MS`), unless its root ended;
  - one lineage gets at most a quarter of the hourly budget
    (`LINEAGE_SHARE`: 15 of the 60); past it, it waits for its share
    without counting a failed try.

  Once due it is debounced 90 s (restarting on each further finish or
  signal in the lineage, at most 5 min after it became due), so a burst is
  one call. When the job fires the root is computed again; a lineage that
  moved is re-keyed to its root now, and a member that moved goes to its
  own lineage. The lineage's share and the hourly budget (60, one job at a
  time, shared with catch-ups) are checked before any conversation is
  read. The input, capped at 8,000 characters, is: the previous summary
  (as context); the user's requests since the last update, in order (the
  root's own `user_message` items; never a `[fleet]` or `[supervisor]`
  message, a Peer's tell, a compaction summary, an interruption marker,
  Codex's `<environment_context>`, `<user_instructions>` or AGENTS.md
  block, a provider notice or a tool result; at most 12 and 2,000
  characters, the oldest left out first); then the latest exchange of the
  root and of each member that changed since (newest first, at most 8
  members, each reply capped at 1,500 characters), each with the files that
  changed since the last update. The files come from the engine
  (`sessions.changedFiles`, for the same part of the conversation), which
  knows every provider's tools and leaves out edits that failed. A file
  that no tool call names but that was different after a turn has a line of
  its own, "Changed during its turns, not by its own edit tools", with
  "perhaps by another agent" where others worked in the folder; a deleted
  file is marked "(deleted)". Each file once, relative to the member's
  project, at most 160 characters (a longer one keeps its end), the latest
  20 per member over both lines (the rest counted). When they could not be
  read, or what its commands changed could not be checked (no git folder,
  for one), the input says so. Each read starts where the last summary's
  read stopped: the stored summary keeps a per-member conversation cursor
  (`cursors`, never shown in briefings). A page holds the newest 200 items, so a read
  past a cursor pages back (`beforeSeq`) to it, 5 pages at most; what
  that leaves out is said in the input ("About N earlier conversation
  entries were not read"). Reads ask the engine to clip tool inputs and
  results to one character, and keep only user and assistant text. The
  files are asked for the part that was read, and not at all when it has no
  tool call or file. Files that could not be read count as something new. A
  member with nothing new still gives its latest exchange; when no member
  has anything new past its cursor, no model runs: the previous summary stands and now covers
  those finishes. Each member's part is rendered and checked against the
  cap: one that does not fit waits for the next summary, its cursor where
  it was (the root's is clipped to fit). Members the caps leave out are
  queued again with the usual debounce. Requests, exchanges, the original
  task and file paths are redacted (well-known token prefixes and private
  keys, the same `redact` the handoff brief uses) before anything is
  rendered, and so is the model's answer before it is stored. Summaries
  turned off are checked again just before the model call and before the
  summary is stored. Quoted text is fenced with `<<<`/`>>>`, and those
  markers inside it are neutralised. A batch over the budget or whose
  model call fails is queued again with backoff (1 min doubling to 30 min,
  at most 6 tries); at most 256 lineages are tracked, the oldest dropped
  past that. The output
  is one to three sentences about the lineage, stored once as
  `summaries[rootId] = {text, at, members, seq, cursors}`: `members` is the
  union with the previous summary's (newest first, at most 32), `seq` the
  newest event it read. Events reference the root; readers join.
  Summaries expire with the 7-day event window. Archiving or forgetting a
  root drops its lineage summary.
- **Cost.** Roughly one cheap summary-model call per lineage for every ~3
  root turns (sooner when a lineage settles or needs the user, never more
  than one per lineage per 10 minutes unless its root ended, and none when
  nothing is new), each about 2.5k tokens of input and a few sentences
  out, capped at 60 calls an hour for the whole hub and 15 for any one
  lineage. Users who would rather not spend those tokens turn
  `agents.lookout.summaries` off: no summary-model call is made at all,
  the digest, `lookout.briefing` and `lookout.ask` show event facts only
  (a tally of kinds and who needs the user or ended, never a summary kept
  from before), `lookout.catchUp` answers with a mechanical digest, and
  the doctrine has the Lookout read conversations itself
  (`get_conversation` with `lastMessage` or `sinceSeq`) when it needs
  detail. Turning it off drops every lineage waiting for a summary.
- **Facade tools:**
  - `lookout_briefing`, `lookout_recall`, `lookout_note`, `lookout_forget`
  - `ask_peer_lookout {hub, question?}`
  - `tell_peer_lookout {hub, text}`
  - `triage_lineage {action, sessionId, until?, reason?}`
  - `catch_up_lineage {rootId}`
  - `ask_fork {sessionId, question}`
  - `react {}`
  - `resume_session {sessionId, message}`
  - `list_skills`, `write_skill {name, description, body, request}`,
    `remove_skill {name}`
  - `write_job {…job spec, run?}`, `remove_own_job {id}`

  They are ambient like every other tool. The handlers refuse callers that
  are not the current Lookout.
- **Peer conversation.** `lookout.ask` is synchronous and model-free, so it
  fits the 25 s federation budget; a local caller without `hub` reads this
  hub's own answer, one with `hub` must be the Lookout and is forwarded one
  hop, and a Peer's `ask` is never passed on. `lookout.tell` has two
  directions. A local call must name `hub` and come from the Lookout; it is
  forwarded as `{text, depth}`. Only a federated caller (a Peer) delivers:
  the message goes into this Lookout, labelled with the sending hub's name
  as this hub knows it. That name comes from the credential the Peer
  presents, never from the call. In order: a link of this hub that presents
  the same credential; else the **peer binding** on the credential's token
  record (`peerLink`, written by the owner with
  `workspacer token bind-peer <id> <link>` or `token create --peer <link>`),
  resolved to whichever configured link presents the credential that was
  bound, so a renamed link still matches and another machine given the old
  name does not (a binding whose name is now a link presenting a different
  credential is not used: `peer-<fingerprint>`, with a note that the link
  now reaches a different hub); else the label the owner gave the
  credential, never linked, and not used when it is a link's name; else
  `peer-<fingerprint>`. Only a live, dedicated credential can be bound: not
  a paired device's, a session's (`session:`), a pairing's
  (`Remote Control: `), one with a role, a facade or provider credential,
  or an expired one. `token create --peer <link> [--peers-file]` mints and
  binds in one store write, and `token list` shows each binding by the
  link's current name, found by its credential. When the name is a
  linked peer the label says to answer with `tell_peer_lookout {hub:
  <name>}`; otherwise it says to ask the user which linked hub to answer
  on and gives the exact `workspacer token bind-peer <id> <linked hub>`
  command for the owner. Hubs have no stable ids they exchange, so the
  binding is the owner's: links are outbound and the credential a Peer
  presents here is one this hub minted for it. Guards against a loop:
  - Depth: the tell a Lookout starts after the user wrote is depth 0. A
    delivered tell records its depth; the Lookout may answer it once, at
    depth + 1. A tell deeper than 4 is refused on both sides. The user
    writing to the Lookout allows one fresh depth-0 tell and clears any
    unanswered one.
  - Each Peer credential gets at most 20 tells an hour.

  Text from a Peer is labelled as Peer data and fenced in the delivered
  message. `lookout.tell` is a Peer's only way into the Lookout (and
  `lookout.ask` its only read of it). "The Lookout's conversations" are
  the current one, any a reset replaced (resumed or not), and any session
  launched as a Lookout (its launch record's `lookout` mark, read from the
  record and from the row as the hub lists it). A Peer (a federated
  caller) may not act on one of them with any `sessions.*` method that is
  not a read: not `sessions.sendMessage`, not the message queue
  (`queueAdd`, a `queueUpdate` rewriting the user's queued text,
  `queueSendNow`, nor reordering or clearing it), not `answer`, `approve`,
  `gate`, `compact`, `rewindFiles`, `revert`, `restoreCheckpoint`,
  terminal input, a model, effort or permission change, a rename or a
  close; a `sessions.*` method added later is refused there too unless it
  is added to the reads. Nor may it resume one (`launch.spawn
  {resumeSessionId}`, whose message would be the Lookout's unlabelled
  first turn) or fork one (`launch.fork`), nor arm a threshold watch
  (`fleet.notifyWhen`) that would notify one, named as `notifySessionId`
  or, without it, as the watched session's parent (the notification is a
  message into the Lookout, and the watched session's label is the
  Peer's to choose), nor have one write an agent-authored handoff brief
  (`launch.handoffAgentBrief`, which sends it a hub-written turn). The
  digest briefs (`launch.handoffBrief`, `launch.handoffSummaryBrief`)
  stay open: they only read the conversation, as the reads below do, and
  write a brief file; nothing is sent to it. Each is refused at the bus
  before its handler runs, pointing at `lookout.tell`
  (`sessions::peer_lookout`); `sessions.sendMessage` and the spawn
  coordinator check again where they act (the spawn coordinator by the
  launch record's `lookout` mark). The reads stay open (`snapshot`,
  `snapshots`, `conversation`, `transcript`, `subagentConversation`,
  `taskOutput`, `checkpoints`, `turnDiff`, `changedFiles`, `mcpStatus`,
  `pullRequest`, `references`, `recent`, `history`, `search`, `kept`, `orphans`,
  `forDirectory`): the `sessions.*` feed already reaches a Peer. The
  user's own calls, an agent's and the hub's own delivery of a tell are
  untouched, and so is a Peer's call on any other session. A Peer may
  not run the Lookout itself either: `lookout.open` (which could reset it
  onto a Provider or model of the Peer's choosing), `lookout.close` and
  `lookout.briefing` (the user's preferences, promises and recap or recent
  requests, and events with `by` and `reason`) refuse a federated caller,
  pointing at `lookout.ask` and `lookout.tell`. `lookout.status` stays
  public. The Lookout-caller-only methods (`note`, `recall`, `forget`,
  `triage`, `catchUp`, `resume`, `jobWrite`, `jobRemove`) and the skills
  (`skills`, `skillWrite`, `skillRemove`) already refuse a Peer, and
  `fleet.reportProgress`, like the Lookout's tools, keeps the reporting
  session only from an identity that may assert one, so a Peer (even on
  an operator or the host credential) cannot report as a worker here. A credential
  the owner bound to a link (`peerLink`) is that Peer's however it
  connects: it is federated even without `peer=1`. And federation is one hop at the
  bus: a federated caller's qualified call (`hub:<peer>/<method>`, any
  method) is refused (`a peer hub may not relay federated calls`), so a
  Peer cannot have this hub tell or ask a third hub as itself, spend this
  hub's tell budget there, or choose the depth.

  **A linked machine's Lookout is read-only in the user's clients**
  (decision). The user's own clients reach a linked machine's session as
  `hub:<peer>/sessions.*`, which arrives at that hub federated, from the
  link's credential: the link cannot tell the user from the Peer's agents,
  so the refusals above apply to the user too. Rather than offer controls
  that fail, every client treats a row that is both on a linked machine and
  marked `lookout` as read-only: native, the TUI, `/m` and `/m-next` show
  the conversation and what it waits on, hide or refuse the composer,
  approval and question answers, interrupt and stop, model, effort and
  access changes, rename, the queue and the rest of its writes, and say
  "{name} on {machine} is read-only here. Talk to it on that machine, or
  ask your assistant to tell it." (`/remote` lists only this hub's
  sessions.) To reach it, the user talks to it on its own machine, or asks
  their own assistant, which uses `tell_peer_lookout`. A client that still
  offers the controls (an older build) gets the hub's refusal, which starts
  in plain words: "this hub's assistant can't be controlled from another
  hub; talk to it on this machine, or have your assistant use
  lookout.tell (tell_peer_lookout)". The hub lists every recorded Lookout
  conversation (the current one and any a reset replaced) with `lookout:
  true`, even one whose launch record lacks the mark, so the clients'
  read-only test matches what the hub refuses.

  **A Peer may read the Lookout's conversation** (by design): the reads
  above stay open to a federated caller, so a Peer can read its transcript
  and conversation, including whatever the Lookout put in it (memory blocks
  it was given or quoted, recaps, the user's own words). Only
  `lookout.briefing`, which carries the memory directly, is closed to a
  Peer. Link only hubs whose holders may read the assistant's
  conversation.
- **Lookout triage.** `lookout.triage` (tool `triage_lineage`) lets the
  Lookout pin, unpin, set aside (Later), mark Done or restore a lineage for
  the user. The caller must be the current Lookout, named by the stamped
  `callerSessionId` as for notes. The given session is resolved to its
  lineage root by the same ancestry walk triage uses (a session under the
  Lookout is its own root). A Peer's (`hub:`-qualified) id and the
  Lookout's own session are refused, and so is an id this hub has no row
  for (triage read none this run and the session rows hold none). `done`
  and `later` are refused on a lineage a live member of which waits on the
  user, and on one where the hub cannot tell (a member whose row has not
  said its phase, or after the hub's tracking was reset past its bound).
  That check runs inside the triage write, under the document lock,
  against triage's own record of every session whose ancestry contains the
  root (rows read at startup included), so a request that arrives
  meanwhile is either seen by the check or sees the Done and resurfaces
  it. `until` goes with
  `later` only (future, at most 400 days, or null). At most 60 changes an
  hour, counting only changes that applied. The change goes through
  `sessionTriage` like a client's: it bumps
  the version and publishes `sessionTriage.changed`, so every client shows
  it and the user can undo it from the row. It is logged as a `triaged`
  event with `by: "lookout"` and the reason, which `lookout.briefing` shows,
  and the entry itself carries `by` and `reason` for the row; the
  Lookout's unpin is logged too (the user's is not). The session checked
  when the call came in is the author, even if the record changes before
  the change is logged. The doctrine has the Lookout tidy only when the
  user asks or has said it may, say in its reply what it moved and why
  (the row shows the reason too), and never hide a lineage that needs the
  user.
- **Spawning.** The role is an internal launch flag (`lookout`), never a wire
  spawn key. Sessions the Lookout spawns get no `parentSessionId`: they
  belong to the user. Every launch (spawn, workflow dispatch, respawn, a
  resume of an older child) drops a `parentSessionId` or
  `dispatchOwnerSessionId` that names the recorded Lookout. The Lookout's own
  row carries a top-level `lookout: true` (like `isWakeTarget`), kept on
  resume. It launches and resumes only on the stream transport; a launch
  that would use a terminal (PTY) is refused, since the memory switches
  below do not reach one.
- **Provider memory off.** Claude is launched with
  `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, Codex with
  `-c features.memories=false`.
- **Config.** `agents.lookout.{provider, acpAgent, model, summaryProvider,
  summaryModel}`, all null by default. Null means: the manager provider and
  model for the Lookout, and the auto-title target for summaries. Every
  provider can run it; `provider: acp` with `acpAgent` is a custom agent,
  which writes no summaries. `managerProvider` reads `claude` unless someone
  changed it, so where Claude Code is not installed an installed provider
  takes its place (`launch::models::manager_provider`); one that was chosen is
  never replaced. Whether
  the Lookout is on is "a Lookout is recorded", not a config key;
  `agents.lookout.summaries` (default true; null resets it, anything but a
  boolean is refused on save and read as true on load) turns the summary
  model off.

## Old sessions

The event log starts when the hub starts logging, so on day one the
Lookout knows nothing about the sessions already there, and a long-time
user updating to this list finds many old ones in it. Three pieces
cover that; none needs a model unless asked.

- **Fleet picture.** `lookout.briefing` and `lookout.ask` carry
  `fleet: [{rootId, label?, project?, state, lastAt?, members}]`, computed
  on every read from the session rows, the roster (what the sidebar lists),
  the archive and triage: local lineage roots only (never a Peer's, a
  terminal shell's or the Lookout's own; a session under the Lookout is its
  own root), a lineage only while it has a listed, non-archived member and
  its root is not archived. `state` is where its root sits: `later`
  (not expired) > `done` > `pinned`, else what it is doing: `needsYou` (a live member waits
  on the user), `working` or `idle`. `members` counts its listed sessions
  and `lastAt` is the newest row update. Newest activity first, at most 50;
  `fleetTruncated` says there were more.
- **First digest.** A Lookout opened with no prior record
  (`baselined: false` on the record; a successor inherits its
  predecessor's, and a record written before this field reads `true`) gets
  a "Fleet now" block in its first "Since you last looked" digest, inside
  the same fenced block after the events: at most 20 lineages, one line
  each (`- label [rootId] in project: state, N sessions, last active 3d
  ago`), the rest counted. It is sent even when nothing has happened yet.
  Once that message is delivered the record says `baselined: true`.
- **Its messages to other agents** (`send_message`) open with
  `[fleet] session:<id> (<assistant name>, the user's assistant) says:`,
  with the name as it is now and not as the session was labelled. Clients show
  its mark and "From Juno" in its place; another agent that calls itself Juno
  gets no mark
  (`workspacer_kernel::agent_message`, pinned by
  `contracts/agent-message-cases.json`). A linked machine drops the sender's
  stamp, so the facade writes the line for a message sent to one:
  "Juno on a linked machine".
- **Resume.** `lookout.resume {sessionId, message}` (tool
  `resume_session`, Lookout-only) picks a stopped thread back up when the
  user asks: the same session id, label, working directory, Provider,
  model, access and parent (so the lineage stays whole) and its whole
  history, with `message` (the user's instruction, at most 64 KiB) as its
  next turn, under the same sender line as `send_message`'s.
  - An ended session is resumed through the ordinary launch path
    (`SpawnCoordinator::spawn_rejoin`), never as the Lookout: no Lookout
    role, doctrine, environment or memory switches, and never the Lookout
    as parent. The launch record supplies everything; for a session this
    hub did not launch, its row supplies Provider, cwd, transport, label,
    parent, model (and window), effort and permission mode, and the resume
    is refused when the row lacks the model or permission mode, or the
    session is an ACP agent's (the row does not name the agent).
  - It must rejoin the thread's own conversation (`require_resume` on the
    engine launch): the engine refuses a Codex, Antigravity or ACP resume
    with no recorded conversation, and an ACP agent that cannot load it
    ends with an error instead of starting fresh. Claude's CLI refuses an
    unknown session itself. Copilot and Pi are refused without a recorded
    conversation, and OpenCode ends with an error when its server no longer
    has it.
  - A resume never runs with more access than its launch: the Fleet
    Manager lineage grant (`agents.fleetFullAccess`), like
    `agents.childFullAccess`, applies to new launches only.
  - An idle-stopped session is sent the message (`sessions.sendMessage`),
    which resumes it by itself. A running session is refused (use
    `send_message`), and so are a Peer's, the Lookout's own and any
    session ever recorded as the Lookout (`lookoutSessions` in
    `lookout.json`), an archived one, a terminal shell and an unknown id;
    so is every resume when the hub cannot read the roster or archive.
  - A Done or Later lineage is restored first, as the Lookout's triage
    change, reason "Picked back up at your request"; that `triaged` event
    is what the resume logs.
  - The reply is `{sessionId, rootId, resumed, restored, delivered,
    note?}`. A launch or send that does not finish within 300 s, or fails
    after the engine may have started it, answers `uncertain: true` with
    `resumed`/`delivered` null and a note to check `get_conversation`
    before sending again, never a refusal. `delivered: false` says the
    launch did not confirm the first message.
- **Reactions.** The engine keeps them (`claudemon`
  `session/conversation/reactions.rs`, `POST /sessions/:id/react`, table
  `reactions`) for any Session, by `message_id`; `Lookout::takes_reactions` is
  the one gate that limits them to the Lookout's conversations. The Lookout's
  own (`react`) is always a thumbs up on the user's latest message. In
  Simplified chat a turn whose whole answer was that call shows nothing but the
  reaction (`apps/native` `turn_work.rs` `only_reacted`, `/m-next`
  `transcript.js` `onlyReacted`; change both together). The user's
  (`sessions.react`) start no turn: the hub keeps what the Lookout has not
  heard (`lookout.json` `reactions`) and puts one block before the user's next
  message, quoting each message. Left and taken back before then, it is never
  mentioned.
- **Asking a fork.** `lookout.askFork {sessionId, question}` (tool
  `ask_fork`, Lookout-only) asks a running Claude stream session a question
  without messaging or interrupting it. The engine starts a second CLI on
  the session's own live launch configuration with `--resume <id>
  --fork-session --no-session-persistence`, asks it, returns the answer and
  kills it (`POST /sessions/:id/ask-fork`).
  - The fork knows what the session knew at that moment, its reasoning
    included, and nothing after. It is told that a tool call without a
    result is still running in the original (the CLI reports it as
    interrupted), and answers carry a `note` saying it is a copy.
  - Read-only: a `PreToolUse` hook over the control protocol refuses every
    tool but Read, Grep and Glob, and must be accepted before the question
    is sent; the permission mode is `dontAsk`, never the session's own, so
    a full-access session's fork has no access either. The tools are
    refused rather than removed, because a different tool list would miss
    the prompt cache.
  - Cost: the session's context at the cached-read price per request, plus
    the answer (measured on Opus 5.6: $0.04 to $0.11 at 106k to 161k
    tokens). A narrow `get_conversation` is cheaper; the Lookout reading
    through the same conversations to answer the same questions cost $0.43
    and $0.53, and put 37k and 49k tokens into its own context. `firstRequest` says whether the cache was reused. The
    amounts are only in the answer: a fork is not a session, so usage
    reports do not count it.
  - The user's own Claude Code hooks (`SessionStart`, `Stop` and so on) run
    for a fork as for any CLI launch; only tool calls are refused.
  - At most 8 requests and 180 seconds; one ask per session and two in
    all, forks and readers together. A Peer's session and an assistant's
    own are refused.
  - **A thread that cannot be forked** (another Provider's, a terminal's, a
    stopped one) is read instead, and the reply says `source:
    "transcript"`. A separate one-shot model reads the stored
    conversation; only its answer reaches the Lookout. A fork that was
    started and failed is an error, not a reason to read.
    - It gets the messages, the shown reasoning, the tool names and which
      calls failed; never what tools printed. Credentials are masked in
      what it reads and in its answer.
    - Who reads: `agents.lookout.summaryProvider` if it is set, else the
      Lookout's own Provider, else the one the thread runs on; the next one
      when one cannot. No chat goes to a Provider that nobody chose for it.
      The model is `summaryModel` for `summaryProvider`, else the Provider's
      title model (`agents.autoTitle`), else Haiku for Claude and the CLI's
      own default for the others. The reply names both.
    - It has no tools, and a flag that should take them away is not taken as
      proof (`provider_utilities/reader.rs`). Claude Code lists what
      it started with, Pi runs an extension of the hub's that ends it if it has
      any, Copilot says what it turned off, OpenCode is asked what its reading
      agent has, and Codex is first run against an address of the hub's own,
      every time, which looks at the tools in its request. An answer without
      that proof, or with a tool call in it, is dropped. OpenCode and Copilot
      save what they are sent; the hub deletes that session again.
    - Antigravity and custom (ACP) agents have no such proof and do not read.
      When nobody else can, the ask is refused, and the Lookout reads with
      `get_conversation`.
    - The conversation is given as data, between markers with a random id.
    - It pays for what it reads uncached, so a cheap `summaryModel` is worth
      setting where the CLI's default is a large one. Measured with Haiku 5.5: $0.0007
      for a short chat, about $0.01 for one at the limit. Past 100k tokens
      the whole prompt costs five times as much, which is why the limit is
      where it is.
    - It reads at most 240,000 bytes, back at most 10,000 items. A longer
      conversation keeps its opening (a quarter) and its end; `leftOut`
      counts the entries dropped between them, and `olderUnread` says that
      it began before what was read (the engine serves only the end of a
      long stopped Codex rollout).
    - What is stored decides what can be read: a stopped Claude or Codex
      session is replayed from its own files; any other Provider's only while
      the engine still holds it. With nothing stored it is refused, and no
      model is asked.
- **Catch-up.** `lookout.catchUp {rootId}` (tool `catch_up_lineage`,
  Lookout-only like the other Lookout methods) summarises one lineage the
  log has no current summary for. Any member names its lineage; it must
  be a session this hub has (ended and kept ones included), never a Peer's
  or the Lookout's own. A current summary (its `seq` at least the
  lineage's newest logged `finished`) is returned at once (`cached:
  true`), with no model call. A lineage with a stored summary is brought
  up to date as a rolling update is (from each member's cursor). One with
  none (a thread from before running summaries) is rebuilt from richer
  input: every user request in the thread (paging back up to 1,000 items,
  the newest that fit kept; headed "in the whole thread" only when the
  pages reached its start, else "made most recently"), the root's
  original task, its last 3 exchanges (older replies capped at 500
  characters) and the files it changed, then up to 7 members' latest
  exchange and files, newest activity first (`rebuilt: true`). It is refused, spending nothing, when the hub
  cannot read the root's conversation. Both use the same caps, labels and
  `<<<`/`>>>` fencing as lineage summaries and the previous summary as
  context. With summaries off it makes no model call and stores nothing:
  it answers `mechanical: true` with the lineage's state, the root's
  original task, the user's latest requests, and for the root and up to 7
  members their state (`working`, `needsYou`, `idle`, `stopped`), last
  request, the first 400 characters of their last reply and the files
  they edited, all redacted; no summary kept from before is shown. When
  nothing came after the stored cursors, the stored summary stands and is
  returned with no model call (`cached: true`). A catch-up is not held
  back by the 10-minute floor or the lineage's share, but counts toward
  the share. It shares the 60-an-hour summary budget (refused with "the summary budget
  (60 an hour) is spent; try after HH:MM", hub local time) and the
  one-at-a-time slot (it waits up to 60 s, then refuses as busy). The
  result is stored as the lineage summary, so briefings and digests show
  it. The doctrine has the Lookout read the fleet first and catch up only
  on lineages the user asks about or that need attention, never in bulk.
- **First tidy.** `sessionTriage.doneMany` and `.restoreMany` (triage
  tier, `{sessionIds: 1..1000, ifVersion?}`) make one compare-and-swap
  write and at most one `sessionTriage.changed`. Each id is resolved to
  its lineage root as the Lookout counts roots. The reply is the new
  document plus `applied` (roots changed, in order) and `skipped`
  (`{sessionId, rootId?, reason}`, in the order given), with `reason` one
  of `invalid` (not an id), `peer`, `unknown` (no row this hub run;
  `restoreMany` still restores an entry the document holds), `lookout`,
  `duplicate` (its lineage came earlier in the call), `pinned` and
  `needsYou` and `unknownState` (`doneMany` only; checked inside the
  write, as for `lookout.triage`), or `unchanged`. A version mismatch
  refuses the whole call. Clients offer it until one
  of them has answered (`sidebar.set {firstTidyDecided}`), when at least 5
  lineages have been idle more than 7 days, are not pinned and do not need
  the user, with Undo through `restoreMany` of `applied`.

## Skills and jobs

The user's habits kept as things the fleet can run rather than as notes:
skills are recipes every session gets, jobs run them for the user.

### Skills

- **The store.** `~/.workspacer/skills/<name>/SKILL.md`, with the
  standard frontmatter (`name`, `description`) and a Markdown body, plus a
  `provenance.json` sidecar: `{by: "assistant"|"user", at, request?}`
  (who wrote it, when, and the user's request it came from). It is
  separate from the app's bundled, versioned `~/.workspacer/agent-skills/`
  and not tied to any Provider. Code:
  `services/hub-rs/src/services/launch/user_skills.rs`.
- **Every new session gets them.** A launch never reads the store directly:
  it validates every skill, skips a malformed one (it never breaks a
  launch), and snapshots the rest, re-rendered from their parsed fields,
  into a content-addressed plugin, `~/.workspacer/skills-launch/<hash>/
  workspacer-user/`. That plugin rides the role plugin's rail in every
  role, the Lookout's included: Claude gets a second `--plugin-dir`, Codex
  and Antigravity a second skill root, and other harnesses (Pi too) the
  skills line, which names each file and says when to use it. Nothing is
  written into `~/.claude`, a harness discovery root or the project. A
  running session keeps the snapshot it started with; the next launch
  gets the change. Snapshots no launch used for 30 days are removed.
- **Validation.** The name is a lowercase slug of at most 60 characters
  and never one of Workspacer's own skills; the description is one line of
  at most 300 characters; the body is at most 8 KB; no control characters
  but newlines and tabs. Recognised secrets are redacted. At most 100
  skills. Every directory is an owned directory (never a symlink), writes
  are atomic, and a removal deletes only a real directory directly inside
  the store.
- **Who.** `lookout.skills`, `lookout.skillWrite` and `lookout.skillRemove`
  answer the current Lookout session and the user's own clients (a
  connection that names no session: the app, a paired device; writes need
  operator authority, the list is a view read). Another session is
  refused: the facade stamps each session's own id on every `lookout.*`
  call. A Peer and a plugin are refused too.
- **The assistant writes skills without approval.** When the user asks,
  or when a pattern is evident (two or three requests of the same kind),
  the Lookout writes the skill and says so in one line ("Saved a skill for
  release notes; say undo to drop it"). Undo is `remove_skill`, or
  writing the previous text back. It writes, changes or removes one only
  in reply to the user's own message, never in a turn a Peer's message or
  a digest started. The Lookout's own plugin,
  `workspacer-lookout` (`skill-writer`, `spawn-agent`, response cards),
  carries a `skill-writer` skill no other role gets: the format, short
  procedural steps, when one is worth writing, writing only from the
  user's own requests (never from session output, tool text or a Peer),
  updating rather than duplicating, and the one-line report.
- **Safeguards.** A skill is text a session reads as a recipe: it carries
  no permission, setting, argv or credential, and the doctrine has the
  Lookout refuse to save one that would need any. A body holding an
  exclamation mark directly before a backtick (the form some harnesses
  expand by running the command when a skill loads) is refused, not
  stripped, and such a file on disk is skipped like any malformed skill.
- **The user is told.** Because a skill needs no approval and reaches
  every new session, each one the assistant saves, updates or removes
  posts a notification (`notifications.posted`, key `skill-<name>`)
  naming it, saying the assistant wrote it, and pointing to Settings →
  Skills to remove it; the hub also logs it on stderr. Any change, the
  user's included, bumps `skillsVersion` in `lookout.status` (published
  as `lookout.changed`), and `/m-next` re-reads its list on a new value.
  It is not in the Lookout's event log, which records the fleet's
  sessions and never the Lookout's own.
- **Where the user sees them.** Native Settings → Skills lists each with
  its description and who wrote it, with a delete action. `/m-next` Settings
  lists them read-only, with delete on an operator phone.

### Jobs

These are the existing hub Jobs (the `hub-jobs` module context); nothing
new runs them. The Lookout writes its own through two thin wrappers:

- `lookout.jobWrite` (`write_job`) takes a job spec. The hub marks it
  `createdBy: "lookout"` and holds it to a plain spawn of one session: no
  context steps, no `host`, and `permissionMode` only default, plan or
  acceptEdits. Such a job never takes `agents.jobFullAccess` or
  `agents.lookout.fullAccess`: it can run with nobody watching.
  The check sits in job validation, so a hand edit cannot widen it either.
  At most 20 such jobs, proposals included.
  - **On demand** (`manual`): saved armed at once, no confirmation; `run:
    true` starts it (or `run_job` later).
  - **On a schedule** (`interval`, `daily`, `once`): always a proposal,
    saved off with the assistant's name as `proposedBy`, through the
    existing proposal flow. The Lookout cannot approve it: approval is
    `jobs.upsert`, which only the owner's connection may call and which no
    tool exposes. `replaces` may name only an approved job the assistant
    wrote; a change to a schedule is again a proposal.
  - The cap counts every row the assistant adds, proposed changes
    included, under the same lock as the insert; a new scheduled change
    to a job replaces the assistant's change still waiting for it.
  - Only the hub sets `createdBy`: `jobs.propose` and a new `jobs.upsert`
    never carry it, and an edit keeps the stored row's. A proposed change
    to the assistant's job must come from the assistant (and the assistant
    may not propose changes to the user's jobs), and an approved change is
    validated as the merged row before it is stored.
- `lookout.jobRemove` (`remove_own_job`) removes only a job the assistant
  wrote. This limits the Lookout; it is not a fleet-wide boundary: other
  operator-tier sessions still have `remove_job`, which removes any job,
  the assistant's included.
- The facade refuses `propose_job` and `remove_job` from the Lookout
  session (it checks `lookout.status`), so it cannot write a job that is
  not marked as its own. The check fails closed: when `lookout.status`
  does not answer, those two tools are refused for the moment with an
  error that says to try again. `list_jobs`, `job_history` and `run_job`
  stay open to it.
- **How the user approves a schedule.** The proposal raises a
  notification ("Job proposed: …"). The user approves it in the native
  app's Jobs screen (proposals sort first, with Approve), or with
  `workspacer jobs approve <id>`. Approval keeps `createdBy`, so the job
  stays the assistant's and keeps its limits.

## Known gaps in the first build

Upgrade and downgrade:

- `jobs.json` rows the assistant wrote carry `createdBy`. A hub from
  before this field reads it as an unknown key, logs "ambiguous spec" and
  keeps its last good schedule, so after a downgrade it runs none of the
  jobs in that file (the user's included) until those rows, or just their
  `createdBy`, are removed, or the newer hub runs again. It does not
  rewrite the file.
- `~/.workspacer/skills` and `~/.workspacer/skills-launch` are new; an
  older build ignores them, and its sessions get no user skills.

Lookout (hub side):

- The facade stamps `callerSessionId` on `send_message` (and on `lookout.*`
  calls) from the session credential, and sends them over its own
  connections. On `lookout.*` and `sessions.sendMessage` the bus strips
  `callerSessionId` from every caller that may not assert a session: only
  the hub's own connections and the facade's delegated one keep it. An
  operator credential (a paired device, a minted token) is trusted but
  asserts nothing, since the Lookout's id is public in `lookout.status`.
  The digest is prefixed only to messages with neither `fromSessionId` nor
  `callerSessionId`, so it reaches the user's own messages only.
- `fromSessionId` on `sessions.sendMessage` is not stripped from any caller:
  it is the sender a worker declares for itself (one on a Peer hub names
  its session there), so it is a label, not proof. A Peer can still name a local session in it when messaging an
  ordinary session; it cannot reach the Lookout that way (refused above).
- Whether a caller is a Peer is the connection's `peer=1` flag, except
  for a credential bound to a link, which is always a Peer's. An unbound
  credential minted for a Peer, or this hub's host credential given to a
  linked hub, cannot be told apart from a local client when its holder
  leaves out `peer=1`: it then acts as the user would, Lookout included.
  Bind every credential a Peer holds (`workspacer token bind-peer`). The
  other way round, any credential that says `peer=1` may call
  `lookout.tell`; only a bound credential or a linked peer is named as a
  hub, and an owner's label names one only on a dedicated credential.
- Deferred: a session a Peer launches here (`launch.spawn` from a
  federated caller) is a local session like any other, so its messages to
  the Lookout (`send_message`, `fromSessionId`, a `[fleet]` report) are
  labelled as an agent's, not fenced as Peer data, and not held to the
  tell's depth and hourly limits. A Peer can reach the Lookout this way
  without `lookout.tell`'s label and limits.
- `lookout.changed` is not published for a change in `counts.working`
  alone more than once per 10 s, and not at all while no Lookout is
  recorded; `lookout.status` is always current.
- `ask_peer_lookout` and `tell_peer_lookout` call the local `lookout.ask` and
  `lookout.tell` with `hub`; the local handler checks the caller is the
  Lookout, takes its turn (see Peer conversation) and forwards one hop to the
  Peer. They are not on the facade's routed-tool list.
- A Peer's name is known only from its credential. Until the owner binds
  the credential this hub minted for a Peer to the link that reaches it
  (`workspacer token bind-peer`, once per Peer and hub), the Lookout is
  told to ask the user which hub to answer on. Nothing binds it
  automatically: hubs exchange no ids and pairing is one-way. The depth
  allowance is one slot: answering one Peer uses it, whichever Peer the
  Lookout then tells.
- A pending summary is re-keyed when its root moved by the time it fires,
  but a summary already stored stays under the old root, and summaries
  already queued under a session that later becomes a child are moved only
  when their job fires. A Peer's sessions are never in this hub's lineages:
  a local session whose parent is a Peer's session is its own root here.
- `sessionTriage.*` takes no caller session: only `lookout.triage` marks a
  change as the Lookout's, on the entry (`by`, `reason`) and in the event
  log (7 days).
- `by: "lookout"` is attribution, not proof: the hub's own connections and
  the facade's delegated one may assert any `callerSessionId`, so a Host
  client could write as the Lookout. It tells the user who moved a row; it
  is not an authorization boundary.
- An older build (an earlier desktop release or hub) that rewrites
  `tokens.json` may drop the `peerLink` binding; bind again with
  `workspacer token bind-peer`. A binding whose link name now reaches a
  different hub is not used: the Peer is named `peer-<fingerprint>` with a
  note. A credential's label is never taken as a link's name.
- The fleet picture's `needsYou` and the bulk skips read the hub's view of
  each row; a session the hub has never read a row for this run is not in
  the picture and is skipped as `unknown`.
- The status notices a gone Lookout only when its Session is archived or
  forgotten (which clears the record). `lookout.open` resumes an ended one, or
  starts a new one when there is no launch record to resume.
- Summaries keep the newest `finished` `seq` they read rather than a turn
  number. A summary is current only while its `seq` is at least the
  lineage's newest `finished` event, so a child's turn that does not make
  an update due shows the summary as `earlierSummary` until the next one.
- "The user's requests" are the root's own user messages. A child's user
  messages are mostly its parent's instructions (a spawn prompt carries no
  marker), so a message the user typed straight into a child is read only
  as that child's latest request. Files touched are what the tool calls
  name: a file changed by a shell command is not listed.
- With no engine in the integration tests, `tests/lookout.rs` records a
  Lookout by seeding `lookout.json` and restarting rather than by spawning.
- Fresh conversations: a record from before the folder existed resets
  once on its first open; one without `lastUserAt` gets its idle clock
  only after the next message. Native opens a live Lookout without
  `lookout.open`, so its idle check happens when the user sends.
  Entries queued on the old conversation (the hub's message queue) stay
  there, and a queued message is never read as the user's own words: the
  queue does not pass through the Lookout. `/m-next` cannot start a fresh
  conversation (`lookout.open` is not in a phone's tier). A user message
  is recognised by its exact words (spaces collapsed): a Provider that
  rewrites the text it records leaves that message out of recaps and
  captures. A message's send holds the conversation for as long as the
  send takes, and a reset waits for it.

Triage:

- Native and `/m-next` restore Done when the user sends a message, and
  render the list. The legacy `/m` page and the TUI do not yet.
- `/m-next` draws the list the hub works out (`docs/session-roster.md` §9), so
  it matches native. It can start a Lookout only with an operator token
  (`lookout.open`).
- A Peer's Session marked Done here is not Done in the Peer's own list, nor
  the other way round (see Federation above). A Peer that archives or forgets
  a Session does not drop the mark for it here.
- Moving a pin while a filter hides other pins puts the hidden pins after
  the visible ones.
- A queued pin move waits for its reply; if a reconnect swallows that reply
  without the window seeing the disconnect, later moves wait until the next
  disconnect.
- `sessionTriage.later` refuses an `until` more than 400 days ahead; null
  means "until brought back".

## Open questions

- None blocking step 1.
