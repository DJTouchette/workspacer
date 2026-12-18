---
title: Hub Federation (hub-of-hubs): peer links, stamped events, qualified calls
tags: [hub, rust, federation, event-bus, remote, multi-machine, security]
related_paths:
  - "services/hub-rs/src/federation.rs"
  - "services/hub-rs/src/federation/config.rs"
  - "services/hub-rs/src/client.rs"
  - "services/hub-rs/src/runtime/federation_routing_tests.rs"
  - "services/hub-rs/tests/federation.rs"
  - "services/hub-rs/assets/web/mobile.html"
  - "apps/tui/src/federation.rs"
  - "apps/native/src/topology/federation.rs"
  - "apps/native/src/sessions/peer_controller.rs"
  - "apps/native/src/ui/topology/federation.rs"
  - "apps/native/tests/federation_hub.rs"
  - "docs/hub-federation.md"
owner: Damien Touchette
last_reviewed: 2026-09-30
---

# Hub federation: peer events and qualified calls

## Current Rust ownership

Peer links/configuration now live in `services/hub-rs/src/federation.rs` and
`src/federation/config.rs`; `src/client.rs` supplies transport and the runtime
owns qualified-call admission. Shipping mobile assets live in
`services/hub-rs/assets/web`. Desktop/TUI owners listed above remain active.
Run the Rust `--test federation` target for current isolated peer behavior.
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
its rows rather than corrupting the local listing. Per-session facade calls use
the supplied hub routing field; preserve that provenance on follow-up actions.

The hello method surface is not a complete live provider inventory. Do not infer
that an advertised/allowed method necessarily has a healthy registered provider.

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
qualified method, and any non-`sessions.*` method (plus terminal and pull
request link methods). Requests that run on this machine's files without a
session key (turn changes, file preview/save, card diffs, uploads, archive,
seen marks, fork) are refused in the controller (`remote_runs_here`), and the
UI turns off Changes/Review, editor, terminal, attachments, archive and
handoff with the `REMOTE_ONLY_THERE` tooltip. The peer link subscribes with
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
to idle) also reads the window whole. Inline chat image previews
still resolve paths on this machine.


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
