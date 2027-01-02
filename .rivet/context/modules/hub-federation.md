---
title: Hub Federation (hub-of-hubs): peer links, stamped events, qualified calls
tags: [hub, rust, federation, event-bus, remote, multi-machine, security]
related_paths:
  - "services/hub-rs/src/federation.rs"
  - "services/hub-rs/src/federation/config.rs"
  - "services/hub-rs/src/federation/parts.rs"
  - "services/hub-rs/src/federation/link_tests.rs"
  - "services/hub-rs/src/socket.rs"
  - "services/hub-rs/src/client.rs"
  - "services/hub-rs/src/runtime/federation_routing_tests.rs"
  - "services/hub-rs/src/services/sessions/sidebar/mod.rs"
  - "services/hub-rs/tests/federation.rs"
  - "services/hub-rs/tests/linked_workers.rs"
  - "services/hub-rs/src/services/topology/remote_dispatch"
  - "services/hub-rs/assets/web/mobile.html"
  - "apps/tui/src/federation.rs"
  - "apps/native/src/topology/federation.rs"
  - "apps/native/src/sessions/peer_controller.rs"
  - "apps/native/src/ui/topology/federation.rs"
  - "apps/native/tests/federation_hub.rs"
  - "docs/hub-federation.md"
owner: Damien Touchette
last_reviewed: 2026-12-26
---

# Hub federation: peer events and qualified calls

## Current Rust ownership

Peer links/configuration now live in `services/hub-rs/src/federation.rs` and
`src/federation/config.rs`; `src/client.rs` supplies transport and the runtime
owns qualified-call admission. Shipping mobile assets live in
`services/hub-rs/assets/web`. Desktop/TUI owners listed above remain active.
Run the Rust `--test all federation::` tests for current isolated peer behavior.
Go source names and the old federation harness below describe the historical
implementation, not a current launch recipe.

Historical execution, when deliberately requested, uses the separate pinned
checkout described in [scripts/reference/README.md](../../../scripts/reference/README.md).
This crosswalk does not certify platform or release gates.

## One local connection, peer provenance

`services/hub/internal/federation/federation.go` creates outbound bus links to
named peers. Its forwarding list was `agent.*` and `workflow.*`; the Rust
`FORWARD_TOPICS` forwards `sessions.*` (the session feed, renamed from
`agent.*`), `agent.dispatch.*`, `workflow.*`, and `hosts.*` and `queue.*` for
the work queue (see
[hub-work-queue](hub-work-queue.md)). Forwarded events
receive the peer name on the envelope and a fresh local broker identity; already
hub-stamped events are dropped rather than relayed again. This is one-hop event
propagation preventing recursive re-broadcast, not proof the configured peer
connection graph contains no cycles.

Clients merge peer fleets while keeping each row’s owning hub. A remote cwd is
not a path on the local machine. `snapshotIsLocalLiveSession` excludes remote
rows from local directory context; keep-warm and model-recording side effects
must likewise stay with the owning host.

## Peer configuration and authority

The peers file lives in the shared Workspacer config directory. Its array rows
contain name, URL, token and optional dispatch (default false). Dispatch is an
explicit worker-execution opt-in, distinct from linking a peer to view its fleet.
The configured peer credential limits operations at the destination.

The Electron-only editor (`federation.peersConfig` /
`federation.savePeersConfig`) was dropped with the desktop app and stays in
`contracts/backend-capabilities.json`'s dropped methods. Its Rust successor is
`src/federation/config.rs`: `federation.peerConfig`, `federation.addPeer` and
`federation.removePeer`. Every hub registers them (they are in the vocabulary);
one started without a peers file refuses them. `require_owner` admits only the
server owner's own connection: authenticated host credential, trusted, not
federated, operator scope, no plugin id, no provider relay. A scoped operator
token and a peer hub calling `hub:<this>/federation.addPeer` are refused, so a
remote caller can never add a peer.

Rows the editor writes name a `tokenFile` instead of holding the token. The
path is stored as spelled and re-resolved on every load: against the directory
holding `peers.json`, it must canonicalize to a file inside that directory
that is not one of the hub's own files there (`remote-token`,
`hub-trusted-hosts`, `hub-port`, `peers.json`, `tokens.json`,
`pairing-codes.json` and the other stores, dotfiles, and `.json`, `.jsonl`,
`.yaml`, `.yml`, `.db`, `.sqlite` or `.lock` files, in any letter case, also
through a link). The file holds one line of visible ASCII of at most 4096
bytes. Peer names are at most 128 characters.
Token contents are never returned or logged (a row whose token file is
unusable is skipped at load with a warning that names the file, not its
contents). Hand-written rows with an inline `token` still load. URLs are
ws/wss/http/https only (http/https become ws/wss, `/bus` by default); user,
password, query and fragment are refused. The file is replaced atomically at
0600, and the running links are replaced live (`Reloader::replace`: unchanged
links keep their socket, changed or removed ones stop and publish
`hub.peer.disconnected`). If the reload fails, the file stays saved and the
answer carries `applyError` ("restart to apply"). Peers configured outside the
file (options, a paired worker) are listed under `others` and cannot be
removed here.

## Incoming peer credentials

Links are outbound and pairing is not mutual: the credential a Peer presents
here is one this hub minted for it (`workspacer token create`), not the one
this hub's link to that Peer presents (which that Peer minted). Neither hub
has a stable id the other learns, so nothing on the wire says which link
reaches the hub behind an incoming credential. The owner says so instead:
`workspacer token bind-peer <id> <link>` (or `token create --peer <link>`)
stores `peerLink: {name, credential}` on the token record, where
`credential` is the fingerprint of the credential that link presents (read
from `peers.json` and its token file at bind time). The Lookout's sender
naming (`Lookout::sender`) resolves an incoming fingerprint to its record,
then to whichever configured link presents the bound credential, so a
renamed link still matches and a different machine later given the old name
does not. Nothing a caller sends takes part; a Peer can only ever be named by
its own credential's binding. `token list` shows the binding.

## Qualified RPCs

`hub:<peer>/<method>` identifies the destination. The router checks the bare
method against scoped policy; plugin identities cannot use federation to gain
another host’s provenance. Unknown peers fail explicitly. Calls still need a
provider on the destination and remain subject to that connection’s credential.
Ambient filesystem tools do not remove selected-object or parameter-shape checks.

The federation hop has a 25-second budget, inside the bus router’s 30-second
budget. Timeout is not proof a remote side effect did not happen. The facade’s
fleet-list merge uses a shorter ten-second per-peer budget: a failed peer costs
its rows rather than corrupting the local listing, and the tool's answer names it. Per-session facade calls use
the supplied hub routing field; preserve that provenance on follow-up actions.

The hello method surface is not a complete live provider inventory. Do not infer
that an advertised/allowed method necessarily has a healthy registered provider.

## Terminals over a link

A link carries no terminal output until a connection here attaches to one
(`src/federation/shown.rs`). `Routes::forward_for` intercepts
`sessions.attachTerminal`, `terminalKeepalive` and `detachTerminal`: to the peer
the whole link is one viewer, so viewers here are counted here, each with the
lease it would have there. The link's topics are `FORWARD_TOPICS` plus
`pty.bytes.<id>` of what is shown; they are changed before the attach is sent,
because the peer replays the screen as it attaches.

Output arrives here as `pty.bytes.hub:<peer>/<id>`, never as `pty.bytes.<id>`: a
peer cannot write into a terminal of this hub by using its id. Only shown
terminals are passed on (`pty.exit` and `pty.desync` too). Plugins and other
hubs may not subscribe to that topic (`Identity::may_consume`): consent is for
this machine, and federation is one hop. A link's queue at the peer takes
terminal output only while it is less than half full, so noise ends in
`pty.desync` and a fresh attach, not in lost session events. A new link starts
with no viewers; clients attach again on `hub.peer.connected` (not on its
`resync`), or when a keepalive answers `ok: false`.

## Browsers over a link

`auth::LINKED_BROWSER` (`browser.watch`, `unwatch`, `navigate`, `input`) are the
only `browser.*` methods a link may call, and only while its credential on the
peer carries `showsBrowsers` (`workspacer token browsers <id>`, operator
credentials only, off by default). Three places enforce it, all on the peer:
`browser/handlers.rs` (`shown`), the broker's live look at the stored record for
each call, and `Identity::may_receive` for `browser.changed` and
`browser.frame.*`. `_you` and a `hub:` id are never shown. The Lookout's browser
is refused for calls only (`sessions/peer_lookout.rs`): events do not look a
session up, so a client other than a Workspacer hub that holds this right could
still hear of it. Taking the right away
counts for the next call, and closes the open link with the next browser event
(or the sweep), which connects again without it. Here the methods stay owner-only: an agent of this hub with
Full control cannot reach them.

A picture comes only while a connection here watches (`federation/shown.rs`,
like terminals), under `browser.frame.hub:<peer>/<id>`; at most two wait for a
link. A new link starts with none; a client's next `watch` asks again. Sites are
answered on the peer. `pick` stays there too, since its picture would have to
go with a message, and attachments do not cross a link.

## What a link carries

`Peer::link_url` asks the peer for `z=deflate` and `rows=parts`
(`server/wire.rs`), also on a loopback address, which is usually the end of a
tunnel. Existing `peer`, `hubProtocol`, `z` and `rows` parameters in the URL are
replaced, because Go's decoder reads the first value. A hub that knows neither
sends whole rows as text; the link reads both.

`rows=parts` (`federation/parts.rs`) takes the detail that hardly changes
(`FLEET_OMITS`, and the capability inventory in both copies of the status line)
out of `sessions.snapshot` and `sessions.statusline`, sends each distinct value
once per connection and names it by hash after that. The receiving hub puts it
back in `client.rs` before the event reaches anyone, so every consumer of a
peer's rows gets the row the peer published, key for key. Do not switch a link
to `rows=fleet`: native fills a remote session's composer from what that view
leaves out, and `Session::merge` reads a key missing from a full row as cleared.
Each end holds about 4 MB per link; the sender says when to forget. The restore
runs before the event broadcast on purpose: a consumer that lags loses events,
never the values later rows refer to. A deflated frame may inflate to 64 MB,
the limit a text frame has.

Not covered: a Node's provider relay publishes whole rows as text to its
central hub.

`sessions.conversation.*` does not cross. `Peer::takes` (`runtime/broker.rs`)
leaves it out of a federated connection's `sessions.*`; such a connection gets a
conversation only by naming one. `forward_event` drops what an older peer still
sends, but that peer's bytes still cross until it is updated. No client reads a
peer's stamped deltas: they poll the open chat.

## Lost events

A connection's event queue holds `event_buffer` events and the broker drops what
does not fit. To an in-process client and, since 2026-12, to a linked hub
(`/bus?peer=1`), the hub then sends `events.missed` (`EVENTS_MISSED`) behind
every older event that did fit. `run_link` turns it, like its own lagged
broadcast, into `hub.peer.connected {resync: true}`, at most once per
`RESYNC_GAP` (5 s), always once after the last loss. Every fleet client already
reseeds on that event. An older linked hub ignores the topic. Other sockets are
still not told. Answers go ahead of the drained backlog.

A reseed that sends `known` hashes must first forget the hash of every row an
event changed since: the peer's row may be back to what it was when hashed, by
an event that was the one lost, and `same` would then keep the wrong row. The
hub's sidebar (`services/sessions/sidebar`) and `/m-next` (`fold`) both do.

The sidebar service reads a peer (`{view: "fleet", known}`) only while a client
called `sidebar.get` in the last five minutes, or once when `sidebar.clear`
names one of its children. Otherwise it notes the read as due. Native never
calls `sidebar.get`, and does its own whole read of each peer every 30 seconds.

## A dispatched worker reports back

`hub:<peer>/launch.spawn` starts a worker whose parent lives on the calling
hub, so its row on the peer names no parent. How it goes gets back over
`agent.dispatch.update`, kept in a journal at both ends
(`services/topology/remote_dispatch/`):

- The peer's `Receiver` is built in `Services::build` (`remote_receiver`), not in
  `topology`: the wakes and the progress notes have to hold it from the start.
  The wakes hold it weakly (`Wakes::attach_returns`), because it launches
  through the coordinator, which holds them. Without it both are silent.
- The worker's finish, stop, interruption and blocks come from `fleet/wakes.rs`
  like any child's. Its ledger entry (`child-finishes.json`) survives a restart
  of the peer.
- **Two protocols.** A peer whose capabilities say `followUps` reports *every*
  turn (`OriginRecord::follows`, `WorkerRecord::follow`). Its receiver keeps an
  `outbox` of what is not acknowledged; the event is only a nudge, and the
  origin fetches (`Origin::fetch`, `agents.dispatchReplay {follow:true,
  ackedSeq}`) in `seq` order, where each fetch acknowledges the ones before.
  `state` is then `open` while the worker works and `done` while it rests, and
  goes back and forth. `Origin::sweep` (after a reconnect, every 30 seconds)
  asks which dispatches have anything, as an event can get lost. With an older
  peer a dispatch has **one** terminal report, kept in `WorkerRecord::last`, and
  a finish while the worker's own children run is withheld. Paired (workflow)
  dispatches always use that one.
- `WorkerRecord::told` is the last end reported (a hash of the wake's
  signature): a restarted peer does not report it again.
- A followed worker with children at work is held like the Lookout's
  (`Wakes::holds`, 5 minutes of stillness at most).
- **The Lookout's dispatches** have the owner `@lookout` (`reports::PARENT`),
  not a session, so a reset changes nothing. `Delivery::assistant` recognises
  its conversations. They are put in its `lookout-reports.json` by
  `Reports::hear_from_afar`, which remembers the last `seq` of each dispatch, so an
  uncertain delivery can simply be repeated. The peer takes any folder for them
  and the access asked for, as the raw `launch.spawn` did. `prepare` and each
  fetch carry the assistant's name and conversation: the worker's contract
  names it, and a message to it (or to an earlier one) becomes a `sent` report
  (`Wakes::tell_assistant`). A peer without `followUps` gets the raw launch, and
  the receipt says `reportsToYou: false`.
- A call over a link looks like the user's on the peer, so an agent stopped from
  here comes back as "stopped by the user". `Origin::controlling` notes who did
  it, puts that right, and stops the Lookout's own agent before it closes it.
- Nothing waits for ever: a link down for 15 minutes (`OUT_OF_REACH`) and a
  dispatch its peer does not know for 2 minutes (`UNKNOWN_MS`) are told once.
  A launch under way is "running" (`Receiver::starting`), however long it takes.
  Linking a machine anew gives it a new token: to that connection its older
  dispatches are `unknown`, and they end that way. Those of a peer that is no
  longer linked end after the 15 minutes.
- An end that nobody is there to take (`OriginRecord::unclaimed`, its owner was
  closed) stays at the peer and is told if the owner comes back, but makes room
  for new dispatches on both hubs.
- Only the facade's `callerSessionId` says which worker writes to the Lookout of
  the other hub; `fromSessionId` is the writer's own claim.
- The origin's `Delivery` returns `NotDelivered` when the wake certainly did not
  arrive; it is sent again with `fleet::delivery::retry_after`. Any other
  failure may have arrived and is never repeated, but no longer blocks a later
  `seq`.
- `sessions.close` and a provider switch forget the worker's row, so
  `Wakes::report_leaving` reports first. A followed worker that is switched
  keeps its dispatch (`Receiver::moved`), and the new session reports.
- A blocked wake its owner did not take is sent again only while the peer says
  that the worker still waits. A finished record is acknowledged to the peer
  once (`OriginRecord::settled`): every write rewrites a whole journal.
- After a hub is killed in a worker's turn, the engine may call the reattached
  worker idle at once, with an empty chat, while it works on. `State::unsure`
  holds such a report until `lastTurn` is there or the chat stands still.
  `lastActivity` is no sign: the engine may not move it when that turn ends.
- `resultSchema` never leaves the origin: `paired::result_entry` reads the
  worker's reply by it here, and drops a `result` the peer claims.

Which provider a peer starts: `model::Provider::takes_work`. Only `claude auth
status` and `codex login status` can be asked (`asks_login`), so those must
confirm a login; Copilot's and Antigravity's is unknown and they are started.
Codex with an API key prints "API key configured - …", not "Logged in".
Placement (`work_queue/placement.rs`) uses the same rule.

`services/hub-rs/tests/linked_workers.rs` runs two hubs, each with a real engine
in a process of its own, for an ordinary parent and for the Lookout; the pieces
are in `remote_dispatch/{tests,follow_tests}.rs`, `wakes.rs::remote_tests` and
`lookout/reports_tests.rs`.

## Silent peers

A machine that sleeps or loses its network closes nothing. `socket.rs` counts
every byte read from an outgoing hub link (a Peer link, a Node's relay and its
caller link, any `Client::connect_remote`): after 10 seconds of silence it sends
a WebSocket ping, and 35 seconds after the last byte the link is dropped with
`DisconnectReason::Silent`. Calls in flight then fail at once ("outcome is
unknown") and the ordinary redial starts. Part of a large frame counts as
life, a link nobody read for a while is asked before it is dropped, and a ping
queued behind a large send gets the time that send needs at 64 KiB/s (at most
55 seconds more). Any WebSocket peer answers pings, however old its hub.

A ping is not a bus frame. The peer's `/bus` reader skips it, so it moves
neither `activity_seq` nor `idle_active_ms` (quiescence, `machine.stop`), and
only HTTP requests wake `IdleHost`. Answering one is still a packet out, and a
server-mode host is put to sleep by its platform once it sends none: a peer
whose hello says `sleepsWhenIdle` is pinged only while it owes a call's answer.
So a link to one that vanished shows connected until something is asked of it.
A machine stop still closes with 4001 and is not redialled.

`lastSeen` is when the peer last sent anything (at most about 10 seconds old on
a healthy idle link).

The hub does not ping connections made *to* it. The remote-dispatch observer
reconciles peers one after another, and `Origin` holds its delivery lock during
a replay call, so a peer that just went silent can delay other peers' dispatch
updates until its link is dropped, about 35 seconds, once per outage.

## Reconnection, snapshots, and conversations

`busclient` reasserts subscriptions after reconnect. Each fleet client also needs
an explicit seed/reseed of peer snapshots: connection events can happen before
the local client has reconnected, so waiting only for a future agent event leaves
an idle peer undiscovered. Desktop’s federation bridge queries peer state at start
and on reconnection; web, mobile and TUI maintain their own equivalent projections.

A disconnected peer’s rows become offline tombstones rather than proof the agents
ended. Sparse brain snapshots are accepted by the desktop main bridge, mobile and TUI and must not
overwrite richer fields with invented defaults. PeerInfo.lastSeen uses epoch
milliseconds; the disconnected event’s lastSeen uses RFC3339. Keep those decoders
separate.

Desktop remote conversation reads are single-flight and use the main store’s
folded sequence. If the peer sequence moves backward, fetch a full rebuild rather
than continuing from the old watermark. A compact snapshot window must not replace
already-fetched full history or its offsets. Polling pauses for offline peers;
reconnects reseed rather than assuming the missed deltas will replay.

## UI action differences

The desktop can attach a GUI-only viewer to a peer session without creating a
local MessagePort. Its gate housekeeping can no-op for that remote row; explicit
local-only operations remain refused. Remote model switching is now qualified
through `hub:<peer>/sessions.setModel`, with only the accepted canonical result
updating the mirror. Do not repeat the old blanket claim that every remote model
switch is forbidden. Separate permission/effort/handoff/terminal handlers have
their own current routing rules.

The renderer filters local cwd-bound terminal/review/editor pane choices for
peer-session context. This differs from full desktop remote-client mode, where
the selected server’s entire backend is remote. `/remote` remains the smaller
single-hub client; `/m`, full web/desktop and TUI have the merged fleet paths.

### Native client

The native app keys a peer's session as `hub:<peer>/<id>`
(`apps/native/src/topology/federation.rs`), so the same id on two hubs is two
rows and every selection, receipt and view slot is per (host, id). Rows come
from `federation.peers` plus one `hub:<peer>/sessions.snapshots` seed per
connected peer (on connect, every fleet reconciliation, `hub.peer.connected`
including its `resync`), then from stamped `sessions.snapshot` events. A
relayed row (`hub` already set by the peer) is dropped, and so is any row whose
`sessionId`, `session_id`, `parentSessionId` or `parent_session_id` the peer
already spelled `hub:…`: ids from a peer are always its own, so peer B can
never file a row under machine C's key (`qualify_row`). Reply ids keyed back by
`requalify` follow the same rule: one already spelled `hub:…` is removed rather
than kept. `hub.peer.disconnected`
keeps the rows and greys them "Unreachable"; a later stamped snapshot marks the
peer reachable again. A late `hub.peer.disconnected` for a machine the last
`federation.peers` no longer lists (one just removed) is ignored. This hub's
own fleet read replaces only local rows.

Every hub call passes `federation::route` in `HubClient::call`: a call whose
`sessionId`/`parentSessionId`/`resumeSessionId`/`sessionIds`/`ownerId` names a
peer key goes to `hub:<peer>/<method>` with the bare id, and the reply's ids are
keyed back. It refuses mixing machines in one call, a key on an already
qualified method, and any non-`sessions.*` method (plus pull
request link methods). One launch does pass: `launch.spawn` whose
`resumeSessionId` is a peer key, which continues that machine's stopped session
there (a peer does not take our `resumePaused`, so a plain message never wakes
it, and the link needs `dispatch`). Whether such a session is Paused comes from
its row's `paused`, never from this hub's `sessionOpen`. Requests that run on this machine without a
session key (file save, card diffs, uploads, archive, seen marks, fork) are
refused in the controller (`remote_runs_here`), and the UI turns off attachments, archive, pull request and handoff with the
`REMOTE_ONLY_THERE` tooltip.

A peer's **folders and files** are keyed the same way: `federation::place`
spells `/studio/repo` in a session on `studio` as `hub:studio//studio/repo`
(`hub:pc/C:\repo` on Windows). `Session::folder()` is a session's keyed folder;
`Session::cwd` stays the bare path, for showing. Review, the editor, project
search, turn counts and chat image previews hold keyed paths, so their caches
and comparisons never mix two machines, and the path helpers in
`conversation/links.rs` (`normalize`, `parent`, `within`, `join_within`,
`classify`) keep the key. `federation::there` gives the path to show or copy.
Rules `route` enforces:

- only the read-only methods in `reads_a_place` go to the peer, with the bare
  path; any other method with a keyed path is refused, never sent here;
- one call names one machine's files, and never a session key as well;
- full paths in the answer (`root`, `entries[].path`, `results[].file`) are
  keyed back (`keyed_places`), and one the peer already spelled `hub:…` is
  removed.

`remote_runs_here` also refuses a preview whose path is not on its session's
machine, so a chat cannot open a third machine's file by writing its key. The
UI hides everything that writes (`review_elsewhere`, `PreviewPane::elsewhere`)
and sends no `git.fetch`: ahead/behind counts are as last fetched there. Both
hubs check these reads, which are operator methods: this connection against
the bare method, then the link's token on the peer. `explain_refusal` tells the
two apart (our hub names the qualified method in its refusal, the peer the bare
one) and says which side needs Full control. A new method that reads files
goes in `reads_a_place`, and in `keyed_places` when its answer has full paths.

A linked session's **terminal** is a shell there: `terminals.create` is the
one call with a keyed `cwd` that is no read, its answer's id is keyed, and
input, resize and keepalive follow that key. The default shell is read from the
peer's own config. A shell is refused when its folder and its session are not
on the same machine, so none ever starts here for a session there.

When the link goes, what is shown of that machine says so at once
(`terminals_away_on`, `browsers_away_on`, on `hub.peer.disconnected`): a
terminal is `Status::Away`, its screen stands still and nothing typed is kept
for later; a page stays with a notice and takes no input. On
`hub.peer.connected` both are asked for again without waiting for the next
renewal. A shell that is not there any more is started anew, and
`Terminal::replaced` says that the one on screen is a new one, but only when
its predecessor had been shown (`Shell::seen`). The event can be missed, or
overtaken by the last answer over the old link: `retry_terminals_away` asks
again for a terminal that is `Away` on a machine that is linked.

Its agent's **browser** is `BrowserState` under the peer key. `Step::Listed` is
this hub's own list and leaves peer entries alone; one goes when it is hidden.
A refused watch is said even with nothing open (`explain_browser`); one that
says the machine does not show its browsers (`browser_withheld`) also takes the
page off the screen, while any other failed call leaves it. The peer closes the
link when that access changes, so the reconnect is what brings the news. And
`available` is about this machine only.

`Link::no_work` is `dispatch: false` in `federation.peers`: nothing sent from
here resumes a session there, so its composer and its browser do not say so
(`no_work_there`). A link first heard of by an event has no such row yet, so
the list is read then. Refusals name whose access is too narrow
(`explain_terminal`, `explain_access`), and Changes counts nothing it could not
read (`changes_known`).

The peer link subscribes with
wildcards, so a peer's conversation deltas are not streamed to this hub: the
open peer conversation is polled (`remote_pace`) every 2 seconds while that
session is busy (mid-turn, starting, or holding an approval or question card),
every 15 seconds while idle, and not at all while its machine is unreachable.
After the first read, a poll asks `sessions.conversation` with `sinceSeq` =
the cursor held (and `limit` = `CONVERSATION_PAGE`) and folds the answer on
(`Transcript::fold_since`). Sequence numbers count raw events, not items:
claudemon folds streamed assistant text and reasoning into its newest item,
so a page's `seq` minus its item count says nothing about where the page
starts. `sinceSeq` filters by each item's last update instead, so the first
item returned may be the newest row grown; it replaces that row rather than
adding one. A read that does not join (the cursor moved, the counter went
back, or a whole page came back, so older unseen items may be missing) is
dropped and the window is read whole (`conversation_limit`, older pages
included). A log rebuilt past the old cursor (a revert, a resumed
transcript) is invisible to such a poll, so the session's turn ending (busy
to idle) also reads the window whole.


## Moving a session's work over a link

`moves.*` are for a linked hub alone: `admission::move_caller` refuses them to
every caller that is not federated, a client's own `hub:<peer>/moves.*`
included, and `services/topology/session_move` keeps each move to the
credential that opened it. A link needs an operator credential there; sending
work also needs `dispatch` on this side, bringing work here does not. The
mark `continuedOn` names a link only if this hub has one with that same
credential (`Routes::peer_presenting`). See [session move](session-move.md), also
for how the app shows it.

## Credentials, files, and verification

POSIX mode 0600 is not a Windows ACL assertion. The node credential exposure
helper uses a three-state verdict (owner-only, loose, unknown) and actual Windows
DACL inspection; do not reuse a POSIX mode check as proof a Windows credential
is private. Configuration metadata and a successful peer handshake are different
observations.

Use the Go federation/busclient tests, desktop federation bridge/IPC routing tests,
renderer sparse-row tests, and TUI federation tests for changes across this seam.
The scratch federation harness is for controlled ports and identities; inherited
WORKSPACER_PARENT_PID changes parentwatch behavior, so isolate its environment.
A source/unit review is not a claim that a live peer credential or network is
healthy. See [remote clients](../domains/remote-mobile.md) and
[the control plane](hub-bus-control-plane.md).

The web renderer can fold sparse updates, but its current `withPeerFleets` seed
explicitly skips sparse peer rows. That discovery limitation also affects desktop
bridged mode when it uses the web backend; do not claim complete headless-peer
visibility parity from the main bridge's support alone.

A Triage device's message to a session with permission checks off is refused by
the hub the device is paired with, never by the peer, which sees only the link's
credential. The guard (`services/sessions/full_access.rs`, wrapped round the
handler in `runtime/broker.rs`) covers three routes: local handlers, `hub:<peer>/`
(asks the peer for the row first) and Nodes (the proof carries
`drivesFullAccess`). A new method that hands a session words belongs in `guards`.
