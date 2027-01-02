---
title: Remote Control & Mobile
tags: [remote, mobile, hub-bus, pwa, push]
related_paths:
  - "services/hub-rs/src/server.rs"
  - "services/hub-rs/src/server/policy.rs"
  - "services/hub-rs/assets/web/**"
  - "apps/native/src/topology/remote.rs"
  - "apps/native/src/ui/topology/remote.rs"
  - "apps/native/src/embedded/rust_local.rs"
  - "services/hub-rs/assets/web/m-next/**"
  - "services/hub-rs/src/server/web.rs"
  - "services/hub-rs/src/server/session.rs"
  - "services/hub-rs/src/server/tls.rs"
  - "services/hub-rs/src/pairing.rs"
  - "services/hub-rs/src/services/sessions/kept_sessions.rs"
owner: Damien Touchette
last_reviewed: 2026-12-05
---

# Remote and mobile clients

## Surfaces and authentication

The Rust hub (`services/hub-rs/src/server.rs`, `server/web.rs`) serves
authenticated `/bus`, HTTP-guarded `/remote`, public `/m` and PWA assets.
`remote.html`, `mobile.html` and `sw.js` under
`services/hub-rs/assets/web/` are compiled into the hub binary; rebuild the hub
(or the native app, which embeds it) to update them. The Go hub that used to
serve these is retired.

The full web client that used to be served at `/app` (the Electron renderer)
has been deleted with the Electron app; `/app` is no longer a route, and the
hub takes no web-directory option.

In the native app, sharing is set up from Settings → Remote: Tailscale Serve
in front of the hub's loopback port, plus pairing links per access level. The
default install's hub prefers port 7895, the Electron app's port, so sharing
and paired devices set up under Electron keep pointing at it.

The mobile shell contains no session data or credentials and can load from
cache without a credential. Data/control requires an authenticated bus
connection.

### Pairing and browser sessions

Browsers never hold a long-lived token any more (`server/session.rs`,
`pairing.rs`):

- A pairing link is `https://<node>/m-next/#pair=<code>`: a single-use code, ten
  minutes, stored hashed in `pairing-codes.json` beside `tokens.json`, minted
  by `remote.pairingCode {scope}` (owner only, defaults to triage) or
  `workspacer token pair`. The page strips the fragment with
  `history.replaceState` and POSTs the code to `/auth/pair`.
- `/auth/pair` answers with a **device session**: a record labelled
  `Remote Control: <scope> device`, `tokenHash` only (no `token`), `expires`
  30 days out and sliding (rewritten at most daily). The secret rides only in
  an HttpOnly `SameSite=Strict` cookie, `__Host-wks-session` (Secure) over
  HTTPS or `wks-session` over plain HTTP.
- `/bus` takes that cookie only with an `Origin` equal to the request's
  origin (`session::same_origin`): host and port from `Host`, scheme from the
  request (`session::request_https`: our TLS listener or
  `X-Forwarded-Proto: https`), never from the Origin itself. Stricter than
  `policy.rs`, because another localhost port is the same site.
- A page served by **another** hub cannot use the cookie and must not:
  `server/device.rs` pairs a non-extractable WebCrypto key
  (`/auth/device`) and `/bus?device=&challenge=&proof=` takes a signature
  over a one-time challenge. The record is a device session with an empty
  `token`, a `tokenHash` whose secret was thrown away and
  `deviceKey: {key, page}` metadata (`auth/device_key.rs`). The broker holds
  `auth::Credential::DeviceKey(id)`, not a string a `?token=` could spell.
  `*.ts.net` machines are same-site with each other, so the browser sends the
  cookie along too: when `device=` is present it is the only credential read.
- The page's side is `m-next/js/machines.js`. To the rest of the page such a
  machine is a linked one named by a key, `@<8 hex>`, and what is linked to
  *it* is `@<8 hex>:<peer>`; `bus.js` `call('hub:@…/method')` routes there.
  Ask `can(method, session)`, `isOperator(session)` and `online(session)`, not
  `bus.connected`/`bus.scope`: those are the serving machine's alone. Show
  `machineName(hub)`, never the key. `store.js` `tells` picks one owner per
  session (its own machine, then this hub's link, then another's), and
  `sidebar.js` `merged` draws all lists as one. Home only: projects, jobs,
  tickets, usage, history, new sessions, the assistant and triage marks.
- Checked against real hubs with a TLS proxy per name in front (what Tailscale
  Serve does). It must send `X-Forwarded-Proto: https` on the WebSocket
  upgrade too, or `/bus` answers 403 "origin not allowed" to the cookie.
- `/auth/pair` failures are limited per client (`session::peer_key`: the
  socket address; the last `X-Forwarded-For` hop behind a loopback proxy
  such as Tailscale Serve; `Fly-Client-IP`, else the last XFF hop, when
  `Options::behind_proxy` is set by `--allow-insecure-remote`; IPv6 by /64)
  under a global ceiling. `request_https` reads the last
  `X-Forwarded-Proto` value. `GET /auth/pair` answers
  503 without clearing the cookie when the store cannot be read.
  `DELETE /auth/pair` (`session::sign_out`) is the only way a page can end its
  own session: the cookie is HttpOnly, so clearing `localStorage` signs nobody
  out. It revokes the record, which closes the socket and stops its push.
- `serve` prints single-use operator `#pair=` links, never the host token in
  a URL. iOS Home Screen apps have their own cookie jar, so the gates accept
  a pasted link or bare code. A cookie holding the host token or a
  non-session record is refused.
- Old `?token=` links: page routes answer 303 to the clean URL and (with
  `remote.legacyTokenLinks: accept`, the default) set a session cookie that
  is a child (`parent`) of the link's record, so revoking the link signs those
  devices out. `/bus?token=` is accepted or ignored by the same key, always
  with a warning that never contains the token. `/m-next`'s service worker
  serves the cached shell for navigations, so `js/bus.js` also strips and
  redeems a `?token=` itself.
- `/remote` stays operator-guarded; a cookie passes on a navigation with no
  foreign `Origin`/`Sec-Fetch-Site`. Everyone else gets `pair.html` (401).
- Native, TUI and CLI keep `Authorization: Bearer`. The TUI used to put the
  token in the bus URL; it now sends the header.
- `remote.tokensList` lists device sessions with an `id`; `remote.tokenRevoke`
  takes `{id}` (or `{token}`) and cascades to child sessions.

`workspacer serve` refuses plain HTTP on a non-loopback, non-tailnet address
unless `--allow-insecure-remote`; `--tls-cert/--tls-key` (or
`remote.tlsCert/tlsKey`) serve HTTPS/WSS while still answering plain HTTP from
the same machine. The whole `remote` config section is host-trusted (dropped
from bus `config.save`).

Triage is the default share. It approves and replies but cannot
`sessions.answer` (AskUserQuestion answers become PTY keystrokes, so that
stays operator-only by design).

The host `remote-token` differs from scoped records in `tokens.json`; revoke a
specific device record rather than deleting the store. Live scoped connections
are revalidated and closed after revocation/change.

Hello supplies scope/method metadata for UI gating. View/triage allowlists are
server-enforced; operator scope does not grant authenticated-host provenance
or owner-only administration. The mobile compatibility helpers treat missing
scope/method metadata permissively for older hubs, so do not describe its UI as
fail-closed before hello. Server authorization is the real boundary. Advertised
methods do not establish a healthy provider or successful action.

## Mobile state and actions

Fleet, Needs You, Chat, Inspector and New surfaces derive from snapshots plus
live events. The client ports its own tool summaries, activity, attention,
provider controls and stats helpers from desktop concepts; these are duplicate
implementations that need parity review when wire shapes change.

Done is an observed working-to-idle edge retained locally, not a session field;
a freshly loaded idle session does not produce a past completion item. Diff
counts are tool-input estimates, unlike desktop's optional git refinement.
Attention priority and 30-minute snoozing are client-side presentation state.
A `stuck` item may carry questions or just a progress-stall title/detail;
`inboxCard` must branch on payload shape as well as kind. Do not render an empty
question picker for a no-progress stall.

Conversation-less sessions use qualified `sessions.conversation` polling, with
a one-second refresh throttle and backwards-sequence rebuild. This mobile code
currently anchors subsequent fetches at the last returned `seq`; the full
renderer instead re-reads the latest held item to handle coalesced growth. Do
not promise equivalent streaming/retention behavior from similarly named
folders or from rich mock snapshots. Per-turn state (answered-question
traces, fleet-card disclosures, id-less work cards) is keyed by the reply's
`item_ids` (each item's first-push sequence, which coalesced fragments never
move) namespaced by `epoch` / `idle_epoch`; never by `seq - items.length`,
since `seq` counts every fragment. A read in another `epoch` than the one held
is a rebuilt log and is read again whole, even at a higher `seq`. Client silence is not proof of no daemon
progress; heartbeat and progress-fingerprint evidence differ by transport.

Mobile node controls treat stopping before offering wake. Wake/pause/reconnect
state, active requests and returned server state must remain separate. Socket
handshake watchdogs, visibility/online recovery and a 25-second visible-page
reconcile restore state after suspension; they do not guarantee background
WebSocket execution on a phone.

## Federation boundaries

`/m` maintains session-to-peer routing from stamps and peer seeds; per-session
calls use `hub:<peer>/<method>`. Sparse peer seed rows are accepted and folded
without discarding known detail. Offline peers leave read-only tombstones;
unlinked peers are a different state. Missing federation capability degrades
to local-only discovery. `/remote` intentionally remains single-hub.

Desktop main and standalone TUI also accept sparse peer rows. The full web
renderer can fold sparse events but currently skips sparse rows in its peer
seed; desktop bridged mode inherits that path. Do not claim universal discovery
parity. See [federation](../modules/hub-federation.md).

## Service worker and push

`sw.js` caches `/m` and an icon on install, activates the new cache and deletes
older `/m` cache names (`wks-m-v*` only: `/m-next`'s caches and the saved push
key share the origin). `/m` GET navigation is network-first, caching the returned
response and falling back on fetch failure; there is no general 24-hour expiry
and no cache of authenticated session RPC data. Other fetches pass through.
External font CSS loads nonblocking, with system font fallback.

Push wakes the worker to show a notification without a running page/socket,
subject to browser support, permission and delivery. Every push shows a
notification (with a plain fallback); needs-you stays on screen
(`requireInteraction`) with the hub's timestamp. Notifications collapse by
session tag, and an older push never replaces a newer one for the same
session. Clicking focuses an existing window whose path is exactly `/m` and
posts its session ID, or opens an agent deep link. This is navigation, not an
automatic approval. `pushsubscriptionchange` re-subscribes and asks open pages
to re-send the subscription.

The hub supports needs-you (including a new request while still blocked) and
configured completion/end/checkpoint preferences, including peer-stamped
events. Delivery uses per-kind TTL/Urgency, retries transient failures with
backoff, keeps a per-device delivery history, and prunes 404/410 (and repeated
401/403). Missing VAPID keys regenerate identity and drop subscriptions tied to
the old key; pages replace a subscription made under a stale key on their next
connect. The owner sees each device, its push service, access level, last
delivery and failure reason under native Settings → Remote → Phone
notifications, with a per-device test. See [push](../modules/hub-web-push.md)
for the contracts. No actual push delivery is claimed by a mock/browser test,
and the fixes have not yet been verified on a real device.

## Desktop and test ownership


Parentwatch is enabled through `WORKSPACER_PARENT_PID`; both parent liveness and
stdin EOF paths matter. Scratch test launchers must set process ownership and
isolate persistent paths deliberately. Shared layout uses its own revision
contract, not config.yaml's writer locking.

The Playwright phone-client suite (`mobileClient.test.ts`, which booted a real
hub and fake capability provider and drove phone-sized Chromium) was deleted
with the Electron app; `/m` has no browser-driven test in the repository now.
Such a suite verifies client UI/actions, not live provider behavior, real phone
OS suspension or Web Push.
Keep sparse/headless fixtures in scope; rich desktop rows alone cannot validate
all conversation fallback behavior. Audit execution evidence lives in
[the review ledger](../../../docs/reviews/workspacer-rivet-audit.md).

## /m-next (native-aligned phone client, phase 2)

`services/hub-rs/assets/web/m-next/` is the rewrite of `/m` that looks and
talks like the native client. It is served beside `/m` (untouched) at
`/m-next/` (`/m-next` 308s there so relative module URLs and the service
worker scope root at `/m-next/`). It is plain ES modules + CSS, bundled
into two committed files and compiled into the hub through the generated `src/server/m_next_assets.rs`
table; `web::m_next` serves it with ETags (a match is a bodyless 304; fonts are
immutable), gzips text over 1 KiB when `Accept-Encoding` allows (with
`Vary: accept-encoding`; ETags and gzip copies are computed once for the
table), and sets a strict CSP on `index.html` (script-src 'self', so no inline
scripts — `js/boot.js` applies the theme before paint). `/m`, `/remote` and the
xterm files go out the same way (`web::asset`).

### Bytes on the bus (`server/wire.rs`)

The WebSocket library has no permessage-deflate, so a client opts in from its
`/bus` URL; a hub that does not know the parameters sends plain text, which
every such client still reads:
- `z=deflate`: frames of 1 KiB or more arrive as binary messages, a raw
  deflate stream of the frame's JSON. `/m-next` asks when the browser has
  `DecompressionStream('deflate-raw')`, and the native app asks of any hub that
  is not on this machine. Inflating is asynchronous in a browser, so frames
  behind a deflated one queue: never handle a later text frame first.
- `rows=fleet`: `sessions.snapshot` events carry the `view: "fleet"` row. Live
  events used to carry the whole row, capability inventory included, however
  slim the list read was. The native app must not ask: it reads
  `slashCommands`, `mcpServers` and the inventory's skills.
- `rows=parts`: only a hub's own link to a peer asks (with `z=deflate`); see
  "What a link carries" in [hub-federation](../modules/hub-federation.md).

`sessions.transcript` answers for every agent: the chat (`sessions.conversation`) as
the messages of a Claude file. It takes `view: "chat"` (no raw rows, tool results or long
inputs) and `known` (`{same: true}` when the held copy is current); no shipped
client asks yet. `/m` and `/remote` ask for none of this: they are to be
deprecated in favour of `/m-next`. The hub reads and writes a socket side by side, so a large
reply on a slow link does not hold back an approval sent meanwhile, and a write
gets time in proportion to its size.

`first=<JSON frames>`: what `/m-next` asks on every open (subscribe, the fleet,
peers, the sidebar set, the archive, the open chat's page) travels in the dial
URL, and the hub (`server.rs` `first_frames`) answers with the handshake, one
round trip sooner. It says `{"op":"first"}` before the hello when it took
them; an older hub says hello first and `bus.js` then sends them as calls.
`call()` hands a matching caller the reply already on its way, so `store.js`
does not know; the pairs come from `setFirstReads`. A URL must not change
anything: only `FIRST_READS` (reads) and `subscribe` are taken, and one other
frame refuses them all. A read asked on every open belongs in both lists.

What a load costs `/m-next` (measured by fitting time against round-trip time):
about 2 round trips plus 40 to 100 ms from a cached shell, over plain HTTP. A
TLS link adds its own. A chat tapped from the list costs one. Tailscale is the
length of a round trip; the count is ours.

Generated, drift-checked in `make check-hub-rust-assets`:
- `tokens.css` + `js/themes.js` from `apps/native/src/shell/appearance.rs` (palettes)
  and `apps/native/src/ui/kit/syntax.rs` (code colours) by
  `scripts/gen-mobile-tokens.py`; `scripts/test-gen-mobile-tokens.py` proves the
  check fails when a native colour changes.
- `app.bundle.js` and `app.bundle.css` (every module; both stylesheets), the
  asset table and the service worker's precache list/cache name (a content
  hash) by `scripts/check-mobile-next-assets.mjs`, which also parses every
  module and checks relative imports. The hub serves the bundles, not the
  sources, so run it with `--write` after ANY edit under `m-next/`; that needs
  `bun`, the check only Node (each bundle's first line hashes its sources). On
  a merge conflict in a generated file, take either side and rerun it.
- Items for what an agent made (`board`, `pull_request`, `ticket`, `agent`,
  `file`) hang on the turn they came after (`t.made` in `js/store.js`), so they
  never split a streamed message. `madeIn` (`js/views/transcript.js`) pairs them
  with the tool call that made them; `js/changes.js` puts a `folder` file, which
  can land behind the next message, in its turn by time.
- `scripts/test-mobile-next-transcript.mjs` covers Simplified chat
  (`js/views/transcript.js`). The choice is the hub's `ui.simpleChat`
  (`js/simple.js`; `localStorage` keeps a copy; on unless switched off). Its
  rules for what folds and for how long a turn worked mirror the native
  `conversation/turn_work.rs`; change both together. While a turn works its line
  carries only a start (`data-worked-from`) and `tickWorked` writes the time, so
  the block's markup, and its spinner, stay put.
  `node scripts/test-mobile-next-simplified.mjs` (needs Playwright, so not in
  `make`) covers it in a browser.
- `js/reactions.js` draws Reactions: the agent's on your message, yours under
  its reply, in the Lookout's chat only (`canReact` in `js/views/chat.js`). Its
  emoji and names are the kernel's (`REACTIONS`; a hub test compares them). A
  read sends the version of the list it holds and gets the list when it is
  another. `node scripts/test-mobile-next-reactions.mjs` (needs Playwright)
  covers it in a browser.
- `js/views/turnnav.js` is the pill that steps through your messages and lists
  them (native's `turn_rail.rs`). It works from `asks`, which `transcriptBlocks`
  fills by block index, so it knows messages the 60-block window has not drawn;
  going to one widens the window first. Numbers show only once the whole chat is
  loaded, since they would shift. Code that sets the transcript's `scrollTop`
  must call `pin.sync()`, or a render before the scroll event pins it back to
  the end. `node scripts/test-mobile-next-turnnav.mjs` (needs Playwright, so not
  in `make`) covers it.
- `js/lines.js` says where the day and unseen lines go, `js/readmark.js` keeps
  the hub's "looked at up to" mark (`sessionRead`, docs/session-roster.md 7a).
  The mark is read before it is moved: marking on open first would clear what is
  new. A phone gets what came while it was hidden only after it is back, so a
  message older than the return was not watched, whatever the page shows by
  then. A streamed reply's `timestamp` moves with each fragment; the lines use
  `begunAt`, its first, as native does. `node scripts/test-mobile-next-unseen.mjs`
  (needs Playwright) covers it in a browser.
- `scripts/test-mobile-next-tickets.mjs` covers proposed ticket changes
  (`js/tickets.js`, `js/views/tickets.js`; docs/tickets.md). `can()` cannot tell
  whether this device may decide them (an operator hello says `*`), so the
  client asks `tickets.proposalStatus` (`{waiting, sessions, mayDecide}`, any
  tier) and reads `tickets.proposals` only when `mayDecide`. A decision is sent
  once; after a lost answer `stale` blocks deciding until a re-read. Decision
  buttons are held for 700 ms after they appear or move (`settler`).
- "Allow this site?" (`js/sites.js`, `siteAsk` in `js/store.js`) is on the row
  as `browserAsk`. It is not in `isBlocked`: the agent's call is answered after
  45 s and it goes on, so the chat keeps Stop and the composer. Whether this
  device may answer is `decidesSites` of `remote.pairingInfo`; a change of
  either device right is told on `tickets.proposalsChanged`. A row is full, and
  so says the question is gone by leaving it out, only when `compacting` is a
  boolean. `scripts/test-mobile-next-pairings.mjs` covers the card.
- `scripts/test-mobile-next-fleet.mjs` runs `js/fleet.js` against
  `contracts/fleet-message-cases.json`.

Reconnect (`js/bus.js`): browsers allow one WebSocket per host in the
connecting state (Chrome and Firefox queue the rest), so extra handshakes
dialled beside a stalled one do not race it, they wait behind it. A handshake
whose SYN left before a phone's tailnet was back sits in the OS's SYN retry
for up to minutes. The client therefore keeps one handshake in flight, aborts
it with `close()` once it misses its budget (3, 5, 8, 12, then 20 s, reset on
open) and dials a fresh one, and on wake replaces handshakes begun before
sleep. Abandoned handshakes are always closed, never left to finish.
`scripts/test-mobile-next-bus.mjs` models the one-connecting-slot rule.

- `scripts/test-mobile-next-bus.mjs` runs `js/bus.js` against scripted sockets
  and a mocked clock (handshake race, resume probe, zombie swap, backoff).

The data layer (bus/store/push) is a port of `/m`'s: the device session
cookie (shared with `/m`; an old `localStorage.hubToken` is redeemed once and
deleted), hello-scope gating, machine-stop
pause/Wake, federation `hub:<peer>/` routing, sparse folds, peer tombstones,
archive ordering, conversation polling. The reconnect is NOT `/m`'s (which
still kills and redials on a watchdog); it is built for reopening the app:
- Handshakes are raced, not abandoned: while none has opened, another is
  dialled beside it (at +1.5s, +3s; each gets 20s) and the first to open wins.
  Losers are left to open and close themselves, because closing a CONNECTING
  socket logs a console error (which fails the e2e suite).
- On foreground (`visibilitychange`/`focus`/`pageshow`/`online`) a socket
  quiet for 4s+ is probed with a repeat `subscribe` (the hub answers
  `subscribed`; idempotent, needs no method scope) while a spare handshake is
  dialled. A reply within 2.5s keeps the socket; otherwise the spare replaces
  it. `bus.connected` stays true meanwhile, so there is no "Reconnecting…"
  flash on a healthy reopen. A hub that does not acknowledge subscribes just
  gets the reconnect.
- In the foreground the 25s reconcile doubles as the heartbeat (30s of silence
  triggers the same probe), as does a call that times out with no frame since
  it was sent. The hub sends no pings of its own.
- Calls pending on a socket that is dropped or replaced reject `offline` at
  once instead of at their 15s timeout (that used to pin a chat's poll).
- `seed` issues the local roster, `federation.peers` (+ peer rosters) and
  `sessionOpen.get` together and applies them in the old order. Push uses
its own worker (`/m-next/sw.js`, scope `/m-next/`), so a phone that enables
notifications in both clients holds two browser subscriptions; both send the
same device id (`localStorage.pushDevice`), and the hub keeps only the newest
row per device and pairing, so each notification arrives once. Push prefs are
shared with `/m` (`pushPrefs`).

Paused sessions come from the host: `sessions.kept` (view/triage, hub-local,
`services/sessions/kept_sessions.rs`) reads the native client's
`<XDG_CONFIG_HOME|~/.config|%APPDATA%>/workspacer/native-settings.json`
`kept_open` (all hub scopes merged; ids that are not this hub's never resolve)
and the client reads aged-out kept rows by id with `sessions.snapshot`. A
missing file is an empty set. Without the method, stopped sessions show as
Ended and are still resumable by sending.

A chat can be opened before the first fleet read (a notification tap:
`main.js` puts it in the hash before the first dial). `fetchConv` then asks
without the row (`st.blind`), and `settleConversation` refolds once the row
says how its items fold, or asks its own hub if it is a linked one. Every bus
`open` rereads the open chat; nothing polls while offline.

Chat loading and scrolling: the first `sessions.conversation` read is a small
page (`limit` 50; native opens on 200); follow-ups poll `sinceSeq`, every
300 ms while each read brings more text, every
second while the agent works (`isWorking`), every 15 s otherwise, at once
(after the 1 s throttle) when the session's snapshot event arrives, and not at
all while the page is hidden. Every read
sends `resultChars` 4000: claudemon clips each tool result and command output
in the reply (the log stays whole) to what the client keeps anyway, so a page
does not weigh what the agent's file reads did. Tool inputs are not clipped
(diffs render from them). An older daemon ignores the param and the
client-side slice still applies.

Older pages come by cursor, in both this client and native: `beforeSeq` set to
the held window's `window_first_seq` returns the `limit` (100 here, 200 in
native) items before
it, each once, and the reply echoes it as `before`. The echo is the feature
test: a hub or daemon without the cursor ignores the param, answers with its
newest page and no echo, and the client then pages that chat the old way, by
re-reading a window 200 larger. Both clients keep the raw items of the held
window (`st.items` here, `Transcript::raw` in native) and fold a landed page
together with them from scratch, so a tool call on one page still takes its
result from the next and streamed text across the seam is one message; do not
"optimise" this into folding the page alone and splicing rows. The live cursor
(`seq`) is never taken from an older-page reply, whose `seq` describes the
log. Older pages are fetched only when the reader nears the top (chat.js
`backfill`); nothing is prefetched behind the first paint. Paging stops
while the reply's `window_first_seq` no longer exceeds `first_seq` (capped at
3000 items / 1500 turns, past which History owns the rest); answered-question
trace anchors shift by the turns prepended. The view renders a window of the newest 60 transcript
blocks and backfills 40 at a time from memory, then a page from the hub, as
you near the top. It holds the first visible block in place when blocks land
above it (`overflow-anchor: none` so Chrome does not correct twice), and waits
for a fling to settle before moving content, since that stops iOS momentum.
`ui.patchBlocks` diffs blocks by their markup, so a live update replaces only
changed elements. The Sessions list uses `ui.patchRows`, which also keeps the
element of a row that did change and edits it in place, so a swipe, focus and
a spinner outlive updates: give it one block per row, never one joined string,
and keep page-made state on `[data-swipe]` and in inline styles, which it
leaves alone. An endless animation may only move `transform` or `opacity`.
Never reset a chat scroller to the top on route (that once
landed reopened chats at their first message). The shell service worker is
cache-first. `push.js` calls `registration.update()` whenever the socket opens
(a browser only checks on navigation, which a resumed PWA may not make for
days); the worker installs only if the whole shell precached, and `main.js`
reloads into it the next time the page is hidden with no draft in progress.

Fleet reads: `sessions.snapshots` is read with `view: "fleet"` (the hub drops
per-session detail this client never renders: slash commands, MCP servers,
hooks, receipts, transcript path, config root, engine, sandbox, goal) and
`known`, the hash the hub returned for each row held. The reply is then
`{rows, same, hashes}`: only rows that changed are sent, `same` names held rows
that are current, and a held row in neither has left the list. The hub keeps no
per-client state (`services/sessions/service/fleet_list.rs`); a call with
neither option still gets the plain array, and the client reads an array
(older hub or peer) as a full list. A row changed by a live event has its hash
dropped, so the next read resends it. The 25 s reconcile stands down while
events arrive (one at least every 2 minutes still runs, to repair dropped
events), and the bus then proves a quiet socket with the one-frame probe alone,
dialling a spare only if it goes unanswered. History (`sessions.history`, 200
rows) is read only while History or the New agent picker shows it. Settings →
the hub row (Refresh) and the session menu's Refresh conversation reread
everything from scratch.

A chat opened for a session in no list (History, a search hit) is a row with
`past: true`, made from `sessions.history` by `store.js` `findPast` and dropped
when another chat is opened. The list never shows it; the first snapshot of a
resumed one takes its place. A resume of it names no access or model: the hub
knows them, the history row does not.

Tests: `scripts/test-mobile-next-list.mjs` (the Sessions list in Chromium,
needs Playwright, not in make), `scripts/check-mobile-next-assets.mjs`, `scripts/test-mobile-next-fleet.mjs`,
`scripts/test-mobile-next-bus.mjs` and `scripts/test-mobile-next-store.mjs` (in
`make check-hub-rust-assets`). The
Playwright suite that drove it in a browser was deleted with the Electron app.

Decisions are bound to their card: `/m-next` sends the `requestId` drawn on
the card that was tapped (`data-card`, from `store.cardId`), and claudemon
answers 409 when another card is up. Every hub row is `sparse` and leaves
`pendingRequestId` out when a card has none (hook approvals, older daemons), so
`fold` drops the held id whenever a row says what is pending; keeping it would
get valid decisions refused. Allow and Deny also take no tap for 700 ms after a
card appears or replaces another. `scripts/test-mobile-next-approvals.mjs`
(Chromium, not in make) covers the taps. A decline is a SIGINT, so
`sessions.signal` takes the `requestId` too: without it a late decline would
interrupt whatever the agent went on to. Answers go as label text and say so
(`answerKinds: "text"`), else the engine reads a typed "3" as the third option.
What a card shows (a plan as markdown, an edit as diff lines) is
`js/views/approval.js`.

What a phone interrupts is kept (`scripts/test-mobile-next-keeps.mjs`,
Chromium, not in make):
- A call whose socket died after it left rejects with `sent: true` (`bus.js`
  `failPending`). `actions.sendUnknown` reads it: never say "not sent" then.
- Sheets and the session menu register with `ui.overlayOpened`, which puts one
  history entry of the same address under them, so Back closes what is on top.
  The entry is reused, not popped, on any other close: `history.back()` there
  would race the navigation the sheet ends in.
- `drafts` (`store.js`) is saved in `localStorage` and cleared by signing out.
- `applyItems` merges two items only when they are the same message (its
  `message_id`, or an echo without a time met by the transcript's), as native
  `transcript.rs` does. Matching on text alone lost a second "yes".
- When the block being read is itself redrawn (one long turn, an earlier page),
  the chat keeps its distance from the bottom instead of an element's place.

The session list is the hub's (`js/sidebar.js`: `sidebar.get`, then
`sidebar.changed`), worked out by the kernel rules native runs itself
(`docs/session-roster.md` §9). The page only filters it (`shownList`, by
lineage), folds Later and Done, and says times by its own clock. A row's swipe
holds native's hover buttons; a long press opens the menu
(`views/sessionmenu.js`), whose rows and words the hub sends. `store.status()`
takes the word from the hub's row while the session is at rest.

What a pairing may not do is said, not offered (`scripts/test-mobile-next-pairings.mjs`
runs the page as Read-only, Triage and Full control with the real scope lists;
Chromium, not in make):
- `actions.cannotSend(s)` is the one answer to "may this phone message it".
  A paused session needs only `sessions.sendMessage` (`resumePaused: true`; the
  hub resumes it); one the user ended needs `launch.spawn`.
- `js/changes.js` reads `sessions.checkpoints` / `sessions.turnDiff`, which only
  Full control may call. Without them the turn card is an estimate from the tool
  calls. `can()` says yes before the hello, so check `bus.scope.methods.length`
  before a first read.
- `js/work.js` stages, commits, pushes and pulls for Changes (`views/commit.js`
  draws it), one thing at a time per folder and outliving the sheet. Commit and
  push stop when the branch, its commit or the list of staged files differs from
  what was shown ([git-review](../modules/git-review.md)). After a lost answer it
  reads the folder again and never resends.
- `js/pulls.js` is the pull request page (`#/pr?u=<address>&s=<session>`) and
  `#/pr/new`. `pr.*` calls that name an address go to the hub the phone is
  connected to, as on the desktop; `pr.draft`, `pr.forBranch` and `pr.create`
  name a folder and go to the session's machine. The text is other people's:
  `.nofiles.nopics` keeps `renderMarkdown`'s file links from opening anything.
- `js/finish.js` (drawn by `views/finish.js`) merges, ends a draft and submits a
  review. It is offered when `remote.pairingInfo` says `finishesPullRequests`
  (an older hub does not), which the hub checks again
  ([git-review](../modules/git-review.md)). A merge's second press holds only
  while commit, target, method and checks are what was asked about. A review
  without an answer keeps its request id in `wks.m-next.reviews-sent`, so
  "Check whether it arrived" still works after the page was closed. `#/prs` is
  `pr.inbox`.
- `launch.progress` is matched by the `sessionId` the phone proposes for a new
  session (a lowercase v4 UUID; the hub refuses any other form).
- `can('jobs.list')` is true for any operator scope; `store.seesJobs` also asks
  that the scope is known. Phones never approve a job (`modules/hub-jobs`).
- Pictures and files (`js/files.js`) need `fs.readImage` / `fs.read`, so only
  Full control. `markdown.js` renders `data-img` / `data-path` buttons for every
  pairing; the `nopics` / `nofiles` class on the transcript makes them words.
  A picture on the web stays a link.
- Boards are served to the computer alone, so the phone draws only a card.

What a row carries, and when it goes away (`store.fold`): rows merge when
`sparse`, so a key the hub drops must be dropped here too. `queuedMessages`
speaks for the whole queue (`queueError`, `queueUncertain`, `continuesAt`, …), but only
a row of a fleet read speaks for `pullRequest` and `references`. A row with
`compacting` is told in full: it speaks for `plan`, `lastTurn`, `quietSince`
and `interruptUnanswered` (`FULL_REST`).
- The stuck card (`views/stuck.js`) reads the spent window as of now, then as of
  the end of the turn the limit cut short, as the hub's `lifts` does: a window
  that reset since still says what stopped it. Without a reading it shows the
  provider's words and lets the hub say whether the reset is known.
- `views/match.js` finds a match again by its time and words, whichever hub it is
  from: it pages back until that time is held and looks for the words from the
  user message before it. Folded work is not in the page: such a match opens at
  the turn. A chat that is in no list has its machine in the address (`on=`). A
  subagent's chat (`#/s/<id>/a/<agent>`) opens at a match the same way. A chat is
  held up to 3,000 items or 1,500 turns back; a match before that is said to be too far.
- `sessions.search` and `sessions.history` answer for one machine and name the
  linked ones (`machines`, state `unasked`). Asked again with `linked: true`, the
  hub asks them all, 2.5 s each at most, and says how each went: `ok`, `off`,
  `slow`, `old`, `failed`, `unlinked` for one that was unlinked since the first
  page, or `partly` for an older release whose search only looks at some of it
  (`live_controls/linked.rs`). Its tool matches are left out.
  Rows from there have `hub`. `next` keeps the cursor of a machine that misses a
  page, so the next three ask it again, and the state of one that missed the first;
  `limit` is for the whole list. Each page's `machines` says how that page went, so
  clients replace their note with it (kernel `linked::Reach`, `js/everywhere.js`).
  Clients show the first answer at once. `js/everywhere.js` also asks the machines
  the phone is paired with itself. A plugin or a linked hub cannot ask onwards.
- No push names a hang. The ten-minute "still in flight" checkpoint is the one
  that leads to the silence card.
- The outbox (`js/outbox.js`, storage key `wks-outbox`) writes a message down
  before it sends it, under a `messageUuid` it keeps for a retry. The hub's
  ledger (`sessions/service/sent.rs`, `sent-messages.json`) answers a repeat
  with `duplicate: true` and its hello says `sendsOnce`; without that, or on a
  linked machine, a lost answer is left to the person. A waiting message holds
  while the agent asks something, and decisions are never kept.
- Every screen mounts into an element of its own (`main.js` `place`): the chat
  listens on its root, and a shared one kept the listeners of every chat left.
- The assistant's sessions have no parent. `transcript.spawnedId` reads the
  session id from the `spawn_agent` receipt, which `MAX_RESULT` may have cut.
- `continuesFrom` parts are read once, when the first message of the current one
  is on screen (`store.earlierOf`). The provider switch's first message is
  dropped by its `TAKEOVER_LEAD`; the divider says it.
- `bus.away` is 20 s of trying in view; a phone that was locked starts anew.
- Only the page can close a settled needs-you notification
  (`push.closeSettled`), so it goes when the app is next open.

`[hidden]` wins over any class's `display` (app.css). A test of what is offered
must ask whether it is drawn, not for the attribute.

Class-name hazard: the CSS is global; generic class names collide (a `.other`
input rule once resized the island's `.mchip.other`). Prefer specific names.

