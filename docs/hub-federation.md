# Hub Federation — Hub-of-Hubs

**Status:** shipped through the Rust hub, with desktop ingest/seed/tombstones
and action routing in `federationBridge.ts`. This document retains the original
2026-08 design discussion and phase plan as historical protocol rationale;
Go symbols/snippets inside that plan are not current build instructions.
Current ownership and proof: `services/hub-rs/reviews/federation.json` and
the Rust sources/tests below.

One Workspacer client connects to one hub. That local hub can link
*upstream* to remote hubs and republish their events and
capabilities, so that a single client sees a single fleet spanning several
machines — without any client, plugin, or the Fleet Manager learning to hold N
connections.

**Scope and audience.** This is a personal / small-team tool. Federation here
means "my laptop attaches to my work machine's hub," not multi-tenant service
discovery. The design is calibrated to a handful of named, manually configured
peers on a trusted network (a tailnet), reusing the auth the remote-share
feature already ships. See [remote-sharing-security.md](./remote-sharing-security.md)
for that threat model, which federation inherits unchanged.

Current source and validation:

- `services/hub-rs/src/runtime.rs` — connection policy, provider ownership,
  correlated calls and local/qualified admission.
- `services/hub-rs/src/client.rs` — bus transport and call correlation.
- `services/hub-rs/src/auth.rs` — scoped identities and method grants.
- `services/hub-rs/src/federation.rs` and `src/federation/config.rs` — peer
  links, retained configuration, reconnect and forwarding.
- `services/hub-rs/src/cli/serve.rs` — standalone peer configuration.

```sh
cargo test --locked --manifest-path services/hub-rs/Cargo.toml --test all federation::
cargo test --locked --manifest-path services/hub-rs/Cargo.toml --lib runtime::federation_routing_tests
```

These fixtures use real isolated hubs; they do not claim a live cloud deployment.

## The idea

Every client talks to exactly one bus. That invariant is why the renderer, the
`/m` PWA, the plugins, the Fleet Manager, and the MCP facade all work over the same
wire without knowing where anything runs. Federation keeps it.

The one exception is the phone page (`/m-next`), which can be paired with
several hubs at once, without any link between them. See
[remote-sharing-security.md](remote-sharing-security.md).

The local hub opens an outbound bus connection to each configured peer, using
the same `busclient` a plugin sidecar would. It subscribes to the peer's events,
stamps them with the peer's name, and republishes them onto the local broker.
Peer capabilities become callable under a hub-qualified method name. From a
client's point of view nothing changed except that the fleet got bigger and some
sessions have a hub label.

```
   desktop ─┐
   /m PWA  ─┼─► local hub ──(busclient, outbound)──► work hub ──► claudemon
   plugins ─┘        │                                    (+ its own plugins)
   fleet manager     └──(busclient, outbound)──► sprite hub ──► claudemon
```

### Why not teach clients to hold N connections

It looks cheaper and isn't. Every consumer of the bus would need connection
state, per-connection auth, per-connection reconnect, and a merge policy — the
renderer, the PWA, the TUI, the MCP facade, and every plugin, each solving it
slightly differently. Federating in the hub solves it once in the shared hub, in the
process that already owns a broker and a router. The Fleet Manager gains the
ability to drive remote agents as a side effect, with no Fleet Manager changes.

### Why it stands alone

This is worth building independent of any remote-compute plan. It delivers
"check on my work machine's fleet from my laptop," which is a thing a person
wants stated without reference to a vendor. It also means that *if* a hub ever
runs somewhere else — another box, a VPS, a Fly sprite — attaching to it is
configuration rather than a project. That sequencing is deliberate: build the
general capability, let the deployment target be a footnote.

## What already exists

Federation is unusually cheap here because most of the parts are built and
tested:

- **The outbound client.** `busclient.New(busURL, token)` dials a hub over
  WebSocket with a bearer token appended as `?token=`, maintains the connection
  with backoff, resets that backoff for long-lived links, and fails outstanding
  calls with `ErrConnLost` on drop (`client.go:79-160`). A federation link is
  this client pointed at a peer.
- **Auth.** `authtoken` already mints capability-scoped tokens with
  `view` / `triage` / `operator` tiers, stored in `tokens.json` with mtime-gated
  reload. "My laptop attaches to my work hub read-only" is an existing token
  tier, not new work. The peer hub needs no concept of federation at all — it
  sees an ordinary scoped client.
- **Transport hardening.** Origin pinning, trusted-host exemptions for TLS
  front-ends, and the 64 MiB read limit are all in place from remote sharing.
- **Reconnect semantics on the client side.** `hubClient.ts` already
  re-subscribes and re-registers on every reconnect, so the pattern federation
  needs on the Go side has a working reference.

### The gap

`busclient` is a *caller*, not a subscriber. `connectAndRead` handles only
`result` and `error` frames, with the comment `hello / subscribed / registered /
event: ignored — we only call` (`client.go:163`). There is no `Subscribe`, and
no event callback. That is the first real code.

## Design decisions

### 1. Envelope carries the hub; payloads are never rewritten

The tempting move is to rewrite session IDs at the federation boundary so remote
sessions arrive as `work:abc123`. Don't — it forces the hub to parse and mutate
every event payload it forwards, which means a per-topic field table that goes
stale the moment anyone adds an event.

Instead, add one field to `event.Envelope`:

```go
type Envelope struct {
    ID     string          `json:"id"`
    Type   string          `json:"type"`
    Source string          `json:"source"`
    Hub    string          `json:"hub,omitempty"` // NEW: peer name; empty = local
    Time   time.Time       `json:"time"`
    Data   json.RawMessage `json:"data,omitempty"`
}
```

The hub stays payload-agnostic — it stamps `Hub` and republishes bytes. Clients
key their snapshot stores by `(hub, id)` instead of `id`. `Source` keeps its
current meaning (which *component* emitted: hub, claudemon, a plugin id); `Hub`
answers a different question (which *machine*), and conflating them would break
the existing meaning.

Note this differs from the obvious "namespace the IDs" sketch: the qualification
lives in the envelope and in client-side keying, not in the payload.

### 2. Topics stay unqualified

`event.Matches` is prefix-based, so prefixing remote topics (`remote.work.agent.spawned`)
would neatly hide them from existing `agent.*` subscribers — and thereby destroy
the feature, since a unified fleet is the entire point. Subscribers keep
subscribing to `agent.*` and get local and remote alike, discriminating on
`Hub` when they care.

The cost is honest and should be stated: **every existing subscriber starts
seeing more events than it did.** Anything that assumed "every session I see is
one I can act on locally" is now wrong. Auditing those assumptions is real work
and is called out as a phase below, not hand-waved.

### 3. Methods are hub-qualified; loop prevention is a tree invariant

`router.providers` is `map[string]uint64` — one method, one provider connection
(`rpc.go:69`). Two hubs both providing `launch.spawn` is a genuine collision, and
the existing hijack guard (`rpc.go:179`) will correctly refuse the second
registration rather than silently misroute it. So remote capabilities must be
registered under a qualified name:

```
launch.spawn              → local, unchanged
hub:work/launch.spawn     → routed over the federation link to peer "work"
```

Local methods keep their bare names, so nothing existing changes and the
desktop's drift report (derived from the `registered` ack in `hubClient.ts:212`)
stays meaningful.

**Loop prevention:** forbid mesh topologies in configuration and the problem
disappears. The rule is one flag on the connection — never re-forward an event
that arrived over a federation link. No hop lists, no path vectors. If peers can
link to each other this gets genuinely hard, so make it unrepresentable rather
than solvable.

### 4. Both hubs speak one hub protocol

Federation, remote dispatch and a Node's provider relay exchange bus method
and event names, so both ends must be the same release. Every hub states its
`HUB_PROTOCOL` (`services/hub-rs/src/protocol.rs`) as `hubProtocol` in the
`hello` it sends each connection; a build before the number existed sends
none and reads as 1.

- A federation link asks for its protocol in the URL (`?peer=1&hubProtocol=2`).
  The peer refuses another one (HTTP 409, logged), and the linking hub
  refuses a peer whose `hello` states another one. The reason (for example
  "peer laptop runs an older Workspacer (hub protocol 1, this hub speaks 2);
  update both hubs to the same release") is logged once, shown as `error`
  on that peer in `federation.peers`, and returned by every qualified call
  (`hub:laptop/...`) and remote dispatch to it; the link retries every
  minute.
- A Node's relay refuses an upstream hub of another protocol and shows the
  reason as its `providerRelay.status` detail; the central hub refuses a relay
  registration (its `brain.info` probe) that states another protocol, or none.

Protocol 2 is the bus renames of domain model section 5a (session controls
`sessions.*`, remote dispatch asks for `launch.spawn`, federation forwards
`sessions.*` and `hosts.*`). Bump it with any rename of a name that crosses
between hubs.

### 5. What a link says about itself

`federation.peers` and `federation.peerConfig` carry, for each link:

- `error`: why it is not connected, in words that name the fix: a refused
  token, a certificate this machine does not trust, nothing listening, a name
  that does not resolve, no answer in ten seconds, a different hub protocol. It
  is logged once each time it changes, returned by every qualified call to that
  peer, and cleared when the link connects.
- `version`: the release that hub runs, from its `hello` (`version`). A release
  before it says nothing. `workspacer --version` prints the same text, and
  `/health` carries it only for a caller with a credential. A build without a
  build stamp says "development build".

Settings → Remote → Linked machines shows both.

### 6. A Triage device and agents that don't ask

A peer sees every qualified call as the link's own, so the hub the device is
paired with decides. Before it forwards a Triage device's message it asks the
peer for that session's row, and refuses if the session runs with permission
checks off, or if the row does not say
([remote-sharing-security.md §6](remote-sharing-security.md#6-scopes-and-the-default-share)).

## Continue a session on another machine

In the desktop app, a session's menu has "Continue on another machine…", and a
linked machine's session has "Continue on this computer…". The command palette
has the same. The project must be cloned on both machines, and the agent
installed and logged in on the one that goes on.

The app looks at both machines first and shows what goes: the branch, its commits
and every uncommitted file. It also shows what stays behind, by name where it
can: files Git ignores (such as `.env` and `node_modules`), stashes, other
branches, what is inside submodules, and submodule commits you may not have
pushed. If it is not clear which project the
work belongs to, you pick it. You also choose what the new agent is told: notes
the old agent writes in one more turn, a summary, or a digest made without a
model. Full access is off for the new session unless you turn it on.

A new session then starts in a new worktree and branch there. The original
session stays, with its files and its branch, and both chats link to each other.
You can close the dialog: progress shows beside the original's chat.

The hub you are at does the move. If that is the app's own hub, quitting the app
stops the move. It goes on when you close only the window with "Keep running
when closed" on, or when the hub runs separately, for example as
[a service](hub-service.md).

If the move stops, because the app was quit or a machine went to sleep, the chat
says why, and you can continue or cancel it there.

Sending work to a machine needs "Let this hub send dispatched work to it" on its
link (`dispatch`), under Settings → Remote → Linked machines. Bringing a session
here does not.

## Constraints the existing code imposes

These are the sharp edges found by reading the bus, and each one is a place a
naive implementation breaks:

- **Tier allowlists are exact names, not globs.** `authtoken.go`'s `viewMethods`
  / `triageMethods` are deliberately exact-match so a broadly-named new method
  can't sneak into a low tier. A qualified `hub:work/sessions.snapshots` therefore fails
  closed for every `view` and `triage` token. The fix must be deliberate: strip
  the `hub:<peer>/` prefix, run the existing tier check against the bare method,
  and refuse if the peer name isn't a configured peer. Do *not* relax the
  allowlists to globs.
- **The broker drops, silently.** `broker.Publish` fans out non-blocking with a
  64-event per-subscriber buffer and no backpressure (`Subscription.dropped` is
  the only trace). Federating a busy remote hub multiplies event volume through
  the same buffers. Expect to need a larger buffer on federation links and a
  visible drop counter before this is trustworthy.
- **`callTimeout` is 30s and federated calls take two hops.** An outer call that
  times out at the same deadline as the inner one produces an ambiguous failure.
  The federation hop needs a shorter budget than the local one so the inner
  failure is the one the user sees.
- **Local handlers shadow remote providers.** `rt.local` is consulted before
  `rt.providers`, and `register` refuses any method the hub owns in-process. Any
  method the local hub implements itself can never be federated under its bare
  name — another reason qualification is not optional.
- **The register hijack guard applies to trusted connections too**, on purpose.
  Federation must not add an exemption; qualified names mean it never needs one.

## Original implementation plan (historical Go substrate)

Five phases. Each is independently useful and independently revertible; nothing
after phase 1 is required for phase 1 to be worth having.

### Phase 1 — `busclient` learns to subscribe

`services/hub/internal/busclient/client.go`

Add `Subscribe(patterns ...string)` and an `OnEvent(func(event.Envelope))`
callback. Track subscriptions in the client and re-send them on every
(re)connect, mirroring `hubClient.ts`. Handle the `event` and `subscribed` ops in
`connectAndRead`'s switch instead of ignoring them.

*Done when:* a Go test stands up a hub, connects a `busclient`, publishes an
event, and observes it — including across a forced reconnect.

### Phase 2 — Federation links

New `services/hub/internal/federation/`, wired in `cmd/hub/main.go`.

The original Go component exposed a repeatable `-peer` development flag. The
Rust server uses `workspacer serve --peers-file /absolute/path/peers.json`
(default: the Workspacer configuration directory). The file is a JSON array of
`{ "name": "work", "url": "ws://host:7895/bus", "token": "…", "dispatch": false }`;
omitted `dispatch` means false. The address may be `ws`, `wss`, `http` or `https`,
and `/bus` is added when it has no path. Adding or removing a link in Settings → Remote →
Linked machines (`federation.addPeer` / `federation.removePeer`) writes the file
and changes the running links at once, without a restart. The file is read at
start, so an edit made to it by hand takes effect at the next hub start, or with
the next change made in Settings.
The old credential-in-argv `-peer` parser is not part of the Rust CLI.

In the original implementation plan, each peer gets a
`busclient` running in a goroutine, subscribed to `*`, stamping `Hub` on every
inbound envelope and republishing to the local broker. Mark the connection as a
federation link so its events are never re-forwarded.

*Done when:* two hubs on one machine, one configured as the other's peer, and a
`sessions.snapshot` published on the peer arrives on the local bus with
`hub: "work"`.

### Phase 3 — Qualified capability routing

`services/hub/internal/bus/rpc.go`, `services/hub/internal/authtoken/authtoken.go`

Register each peer's advertised capabilities under `hub:<peer>/<method>`. On
`call`, detect the prefix, validate the peer, strip it for the tier check, and
forward over that peer's `busclient` with a reduced timeout. Relay the result or
error back to the caller unchanged.

*Done when:* `hub:work/sessions.snapshots` returns the peer's agents; a `view` token can
call it and cannot call `hub:work/launch.spawn`; an unknown peer prefix is
refused rather than treated as a literal method name.

### Phase 4 — Reachability and the unreachable-hub problem

`services/hub/internal/federation/`, then the renderer's snapshot store.

Publish `hub.peer.connected` / `hub.peer.disconnected` events with last-seen
timestamps. In the client, a persisted layout, favourite, or snoozed triage item
referencing `work:abc123` while `work` is down must render as a tombstone —
"hub unreachable, last seen 2h ago" — and not silently vanish. Silent
disappearance reads to a user as "my agent died," which is the worst available
failure mode and the reason this phase isn't optional.

*Done when:* killing a peer turns its cards into tombstones and restoring it
brings them back live, with no loss of layout state across the gap.

### Phase 5 — Audit the "every session is local" assumption

Everywhere that consumes `agent.*` events (the session feed is `sessions.*`
today).

Path-bearing capabilities operate on the machine that answers the call. A peer
session's `cwd` is meaningless on the local machine, so
`snapshotIsLocalLiveSession` excludes hub-stamped rows from local-directory UI
and routing context. Authenticated agents still have ambient host-path access;
this is machine provenance, not a filesystem grant. Sweep anything that reads a
session cwd, opens a file, or runs git and route it to the owning hub or hide it.

*Done when:* a remote session is never mistaken for a local directory, and
capabilities that cannot act on its machine are hidden rather than failing.

## Open questions

1. **Capability discovery.** How does the local hub learn what a peer provides?
   Options: a `hub.capabilities` method on the peer, or the `hello` frame's
   `Methods` list. The latter is likely already sufficient and avoids new
   protocol surface — needs checking against what `hello` actually carries for a
   scoped connection.
2. **Event volume.** Is subscribing `*` to a peer defensible, or should
   federation subscribe a curated topic list? Measure against the 64-event
   buffer before deciding.
3. **Nested federation.** A peer that is itself federated would republish its own
   peers' events. The tree invariant permits this; whether the UI can express
   two-level hub labels is a separate question. Suggest forbidding it initially.
4. **Token lifecycle.** Peer tokens live in the local hub's config. Rotation,
   revocation, and what a client shows when a peer token is rejected (currently
   an unauthorized handshake, silently retried with backoff forever) need a
   visible failure state.

## Non-goals

- **Multi-tenant or discovery-based federation.** Peers are named and manually
  configured. No gossip, no registry.
- **Mesh topologies.** Explicitly unsupported; see loop prevention above.
- **Any particular remote-compute vendor.** Federation makes "the hub runs
  somewhere else" a config line. Which somewhere is out of scope here, and the
  case for a specific vendor should be made on its own terms rather than
  smuggled in as a motivating example.
- **Moving the working tree off the local machine.** Federation federates
  *control*, not filesystems. Phase 5 draws that line deliberately; erasing it
  is a much larger project with a much weaker case.

## Known limitation: a peer's remote nodes are invisible

Federation forwards only `sessions.*` (without `sessions.conversation.*`), `agent.dispatch.*`, `workflow.*` and (for the host work
queue, `docs/host-work-queue.md`) `hosts.*` and `queue.*` (`FORWARD_TOPICS` in
`services/hub-rs/src/federation.rs`), and no
client issues a qualified `hub:<peer>/nodes.list` call to a peer hub. A remote
worker node, such as a Fly node registered in a hub's `nodes.json`, is tracked
by the hub that owns it, and its state never rides those two event prefixes,
so it never appears in a federated fleet view. This is silent: there is no
error and no tombstone, the node simply is not there. If you need to see or
wake a specific hub's nodes, do not rely on a federation link for it. Connect
a client to that hub directly instead: on desktop, use remote-client mode
(the "Connect to Server…" entry in the Remote Share dialog) to point the app
at that hub, or open that hub's own `/app` URL from a browser. Either way you
are now looking at that one hub on its own rather than the merged fleet, but
its nodes are visible again.

## Implementation notes (2026-08-15, post-build)

What shipped, and where reality corrected the proposal:

- **Phase 1** (`busclient.Subscribe`/`OnEvent`, re-sent on reconnect) — as
  designed. Proven by `internal/busclient/subscribe_test.go`, including a
  same-port hub restart. One test-harness discovery worth keeping: an
  `http.Server`'s Shutdown/Close never touches hijacked WebSocket conns, so a
  "kill the hub" test must track and sever accepted conns itself.
- **Phase 2** (`internal/federation/`) — as designed, with two corrections:
  - **The curated forward list is design, not an open question** (was open
    question 2). Subscribing `*` is a correctness/security hole, not a volume
    concern: a peer's `layout.changed` would clobber the local shared-layout
    document, its host-only `plugin.*` topics carry manifests and
    secret-bearing stderr, and its `command.*` events would drive THIS
    machine's UI. `ForwardTopics = {agent.*, workflow.*}`; a topic joins the
    list deliberately or not at all.
  - **Peers live in `peers.json` (0600), not flags or config.yaml.** A `-peer`
    flag token rides argv (`/proc` world-readable), and config.yaml is
    credential-free by design — that invariant is what keeps `config.get`
    unguarded. The old Go flag form was for tests/dev and is retired in the
    Rust CLI; use `--peers-file` or the owner configuration capabilities above.
  - Forwarded envelopes get their broker `ID` cleared (per-broker id spaces)
    and `hub.peer.connected`/`disconnected` are classified open-by-decision in
    all four pinned registries (eventtopics.go, the consent fixture,
    EVENT_TOPIC_RULES, the event-plane delivery matrix).
- **Phase 3** (qualified calls) — as designed, with one addition and one
  correction:
  - **Plugin tokens are refused federated calls outright.** Prefix-stripping
    leniency for a plugin would silently extend a consented "this machine"
    grant to every peer; if plugin federation is ever wanted it must be a
    distinct, explicitly-consented grant shape. Scoped user tokens get the
    strip-and-check-bare-method rule as proposed; trusted callers pass.
  - Local argument confinement (`authorize`) is deliberately skipped for
    federated calls — paths name the PEER's filesystem. The peer's own capspec
    plus the link token's scope are the enforcement, and the link token is the
    ceiling on everything forwarded.
  - Forward budget is 25s vs the router's 30s, as proposed.
- **Open question 1 (discovery) resolved the other way:** the `hello` frame's
  `methods` is the caller's grant CEILING, not the peer's provider catalog —
  it cannot drive discovery. v1 does lazy discovery: forward and let an
  unbacked method fail with the peer's own "no provider" error.
- **A gap the proposal underplayed: the call plane doesn't federate for
  free.** Every call-seeded view (the `/m` boot seed via `sessions.snapshots`,
  the MCP facade's `list_agents`) answers with the LOCAL fleet only; events
  alone don't fix restart-blindness. The desktop main process therefore seeds
  remote sessions by calling `hub:<peer>/sessions.snapshots` on
  `hub.peer.connected` and ingesting the results — the client-side phases
  treat this as mandatory, not polish. The facade's tools remain per-hub in
  v1.
- **Client-side keying:** rather than re-keying every renderer store by
  `(hub, id)`, remote sessions are ingested into the desktop MAIN process's
  session store with a `hub` field on the snapshot (session ids are UUIDs;
  cross-hub collision is accepted as negligible). Everything downstream —
  sidebar, Triage Inbox, attention — then works off the existing snapshot
  flow, with action routing branching on `hub`. Remote sessions are excluded
  from local-directory context by `snapshotIsLocalLiveSession`, and their
  cwd-bound panes (terminal, git review, editor) are hidden. (That was the
  Electron client. The native app shows a remote session's changes and files,
  read-only, over `hub:<peer>/git.*` and `fs.*`, and its terminal. It shows the
  browser of an agent there once that machine's owner has run
  `workspacer token browsers <id>` on it, see
  [Remote sharing security](remote-sharing-security.md); for all of it see the native section of
  `.rivet/context/modules/hub-federation.md`.)
- **Current verification:** the Rust federation integration and qualified-routing
  unit commands above cover real isolated peer links. The original
  `services/hub/scripts/federation-harness.sh` is historical tooling, available
  from the retained Git revision rather than the current runtime tree. Do not
  launch it against a live desktop profile or present it as a Rust smoke.
