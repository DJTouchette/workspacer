# Remote Sharing — Threat Model & Security Notes

Workspacer can optionally expose its control plane (the hub bus + a mobile/web
client) beyond the local machine so you can drive your agents from your phone or
another PC. This document describes what that feature does, how it is meant to
be deployed, and its honest limitations.

**Scope and audience.** Workspacer is a personal / small-team tool, not a public
SaaS. The design below is calibrated to that: the protection model assumes a
trusted private network (a Tailscale tailnet) rather than a hardened public
endpoint. If your threat model is broader than "me and people I trust on my own
tailnet," read the [If you ever want to expose this beyond a
tailnet](#if-you-ever-want-to-expose-this-beyond-a-tailnet) section first —
the current feature does not meet that bar.

Relevant code (the Rust hub; the Go hub named in older notes below is retired):

- `services/hub-rs/src/server.rs`, `server/web.rs` — the bus, the pages and
  which routes are guarded.
- `services/hub-rs/src/server/session.rs` — browser device sessions: the
  `/auth/pair` exchange, the session cookie, legacy `?token=` links.
- `services/hub-rs/src/server/device.rs` — phones that use this hub from
  another hub's page, with a key of their own.
- `services/hub-rs/src/pairing.rs` — single-use pairing codes and the
  failed-attempt limiter.
- `services/hub-rs/src/auth.rs` — the token store: scopes, hashed expiring
  device sessions, revocation.
- `services/hub-rs/src/server/tls.rs` — `serve --tls-cert/--tls-key`.
- `services/hub-rs/src/mcp.rs` — the MCP facade (loopback-only).

---

## 1. Default posture: loopback only

With remote sharing **off** (the default), the hub binds `127.0.0.1:7895`. It is
reachable only from the local machine — there is no network exposure. This is
the entire footprint until you explicitly opt in.

A bus token is still created and required even in this default mode (see §4), but
its job there is internal: it lets the bus distinguish the trusted host process
from authenticated plugin sidecars and webviews, each of which carries its own
revocable plugin identity. Loopback binding, not the token, is what keeps the default
posture closed to the network.

The **MCP facade** (`services/hub-rs/src/mcp.rs`, `127.0.0.1:7897`) is always
loopback-only and is *not* affected by the remote-sharing toggle. It is intended
for a local MCP client (e.g. Claude Code via `--mcp-config`) on the same
machine.

Loopback is not an identity, though: every local process and every local user
account can reach it, as can a container sharing the host network namespace. So
the facade **refuses credential-less callers** — `-untokened deny` is the
shipped default, and `/mcp` and `/sse` answer 401 to a request presenting no
token (`/health` stays open). Sessions workspacer spawns are unaffected: each
carries a per-session bearer minted at spawn (`remoteTokens.ts` /
`cmd/brain/facade.go`), presented as an `Authorization` header on its generated
`--mcp-config` or as `?t=` on the URL. A hand-configured client mints its own
with `workspacer token create --scope operator`.

The `facade.untokenedAccess` config key (`operator` | `view` | `deny`) dials
this. `operator` restores the pre-0.160 behaviour — an uncredentialed local
process gets the full fleet-driving tool set — and is an explicit opt-in for
clients that cannot carry a token. `view` is the halfway house: read-only tools,
but that still includes every agent list and every transcript.

Two guards are independent of the dial and were always on: a `Host`-header check
refusing DNS-rebinding requests from a browser, and a bind policy that refuses
at startup to bind a non-loopback address without a token or `-untokened deny`.

**claudemon's session API (`127.0.0.1:7891`) has no such credential check.** It
is loopback-bound with the same `Host` guard, so a web page cannot reach it, but
any local process can `POST /sessions/:id/message` or `/sessions/spawn` with no
token. That is a known gap, tracked separately from the facade: closing it means
distributing a credential to clients in three languages (the desktop, the hub
brain, `wks-tui --direct`, the PTY wrapper inside every agent process), which
the facade did not need because every one of its clients already carries a
token.

---

## 2. What enabling remote sharing does

Turning sharing on in the native app (Settings → Remote) runs
`tailscale serve --bg <port>`: the hub stays bound to loopback, and Tailscale
publishes it over HTTPS at `https://<node>.<tailnet>.ts.net`, reachable only
from your tailnet. A standalone `workspacer serve --host <address>` binds
another address directly instead, subject to the plain-HTTP rule in §3. Either
way, sharing means:

- **Other devices can reach the hub**: through Tailscale Serve, or on the
  address `serve` was told to bind.
- **Requires a credential on `/bus`** and on the sensitive routes: a bearer
  header for native and command-line clients, a device session cookie for
  browsers (below).
- **Serves the client pages**: `/m-next/` (the phone client, which pairing links
  open), the older `/m` and `/remote` (lightweight client). (The full React renderer it once
  served at `/app/` was deleted with the Electron app.)

### How clients authenticate

| Client | Credential | Where it travels |
|---|---|---|
| Native app, TUI, CLI, federation peers, worker nodes | Host token or a scoped token | `Authorization: Bearer` header on the `/bus` handshake |
| Phone (`/m`, `/m-next`) and browser (`/remote`) | A **device session** | An HttpOnly, `SameSite=Strict` cookie, sent with the `/bus` handshake |
| A phone page (`/m-next`) that another hub served | A **device session** held by a key | A signature over this hub's challenge, on the `/bus` handshake |
| Plugin webviews and sidecars | Per-plugin tokens | `?busToken=` / `?token=` on their own URLs (unchanged; see §5) |
| Agents' MCP facade | Per-session bearer | Header, or `?t=` on the loopback facade URL (see §5) |

A browser cannot set headers on a WebSocket handshake, which is why the phone
used to put the token in the URL. It now uses a cookie instead:

1. The owner creates a **pairing link** (Settings → Remote, `remote.pairingCode`,
   or `workspacer token pair --scope triage --url https://<node>`). The link is
   `https://<node>/m-next/#pair=<code>`: the code sits in the URL **fragment**, which
   browsers never send to a server, a proxy or an access log.
2. The page reads the code, removes it from the address bar and history with
   `history.replaceState`, and POSTs it once to `/auth/pair`.
3. The hub redeems the code (single use, ten minutes, stored only as a SHA-256)
   and answers with a new **device session**: a 256-bit secret, stored only as
   its hash, in a cookie marked `HttpOnly` (no script can read it),
   `SameSite=Strict`, `Path=/`, `Secure` with the `__Host-` prefix whenever the
   page came over HTTPS. The session lives 30 days and slides forward with use.
4. `/bus` accepts that cookie **only** with an `Origin` header naming exactly
   the origin the request was sent to: the same host and port as `Host`, and
   the same scheme as the request. The request is HTTPS on the hub's own TLS
   listener or behind a proxy that sends `X-Forwarded-Proto: https`
   (Tailscale Serve and Railway's proxy do), so an `http://` page of the same
   host and port is refused there. `Origin: null` and a missing `Origin` are
   refused. `SameSite=Strict` alone is not enough: another port on the same
   machine (`localhost:5173`) is the same "site". Only a device session is
   accepted from a cookie, never the host token or a long-lived scoped token.

`/auth/pair` refuses a browser request from another origin, never echoes a
secret, and answers `Cache-Control: no-store`. It refuses a client after ten
failed attempts in a minute (`429` with `Retry-After`). Clients are counted
by address: behind a proxy on the same machine, such as Tailscale Serve, by
the address the proxy appends last to `X-Forwarded-For`; behind a remote TLS
proxy (a listener started with `--allow-insecure-remote`, such as the Railway
deployment) by the last `X-Forwarded-For` hop;
otherwise by the connection's own address. An IPv6 client counts as its /64.
A ceiling of 200 failures a minute applies to all clients together. A client
that can reach the port without going through the proxy can forge those
headers, but only to spread its own attempts under that ceiling. `GET /auth/pair` tells a page
whether its own cookie is a live session; if the token store cannot be read
at that moment it answers `503` and leaves the cookie alone.

A TLS-terminating proxy of your own in front of `serve --allow-insecure-remote`
must send `X-Forwarded-Proto: https`, or browsers' cookies are refused. The
last value of that header counts, so a proxy that appends to it rather than
overwriting it still decides.

Every device session is listed (with a non-secret id and its expiry) and
revocable in Settings → Remote → Paired devices, `remote.tokensList` /
`remote.tokenRevoke {id}`, and `workspacer token list` / `token revoke <id>`.
Revoking takes effect on the open connection within seconds (the broker's
revalidation sweep). A device session exchanged from an old long-lived link
is that link's child: revoking the link signs those devices out too.

### A phone page that uses several machines

The cookie belongs to the one origin that set it, and no hub accepts it from a
page of another origin. A phone page that connects to a second machine
therefore never uses it there. It pairs a key instead:

1. The page makes an ECDSA P-256 key pair with WebCrypto, one per machine. The
   private key is **not extractable**: the browser keeps it, scripts can ask
   for a signature but never read the key. (WebCrypto needs a secure context,
   so this works over HTTPS or on `localhost` only.)
2. `POST /auth/device {code, key}` redeems a pairing code made on that
   machine. The hub stores a device session like any other (same access
   levels, 30 day sliding expiry, listed and revoked in the same places), with
   the public key and the origin of the page in place of a cookie. The answer
   holds its id, which is not a secret.
3. To connect, the page asks `GET /auth/device?id=` for a challenge and opens
   `/bus?device=<id>&challenge=…&proof=…`. The proof is a signature over the
   purpose, the page's origin, the host it dialled, the id and the challenge.
   A challenge works once and for 60 seconds, so what an access log keeps of
   that URL opens nothing.
4. `POST /auth/device/forget` takes a proof made for that purpose and revokes
   the record.

On these routes, and on `/bus` with `device=`, cookies are ignored: machines
of one tailnet are the same "site" to a browser, so it may send one. Answers
name the asking origin in `Access-Control-Allow-Origin` and never allow
credentials. The `Origin` must be `https` (or `http` on loopback) and, once
paired, exactly the one the key was paired from. Failed attempts have the
limits of `/auth/pair`, counted apart from it: any site a browser shows can
make them, and must not lock the hub's own page out.

What this costs: the machine that serves the page decides what the page does.
While the page is open it can act on every machine paired in it, at the access
level each one gave. It cannot take the keys away and use them later. Pair a
page you open from a machine you trust, and give a lower level where that is
enough. Revoking the phone on one machine does not touch the others.

**Ticket changes.** Approving what agents propose to change in Jira or an issue tracker is one of
two owner decisions a device can be given. `remote.setTicketApprovals {id, enabled}`
(owner only; Settings → Remote → Paired devices) sets it on one device session
of operator scope; every device starts without it. The broker reads the stored
record for each call, so turning it off or revoking the device acts on open
connections at once. It covers `tickets.proposals`, `tickets.approveProposal`,
`tickets.rejectProposal` and `tickets.resolveProposal`, not editing and not the
direct ticket writes. Session tokens, plugins, providers, federated peers and
view or triage devices never have it, whatever their record says, and nothing
a device starts inherits it. A provider node relies on the central hub for the
name of the device, as it does for the owner's connection. Without the right a
device can read `tickets.proposalStatus`: how many wait and in which sessions.

**Sites for agents.** The other is answering "Allow this site?" for an agent's
browser. `remote.setSiteApprovals {id, enabled}` sets it, separately and under
the same rules: owner only, one Full control device at a time, off until then,
read from the stored record for each call. It covers `browser.decideSite` and
nothing else of `browser.*`, whose other methods and topics stay the owner's:
such a device never sees the page. It answers for one browser until that
closes: `remember: true` and the owner's own browser (`_you`) are refused, so a
lost phone cannot leave a site allowed for good. Ids of questions are random,
so an answer never lands on a later one. A device learns whether it has the
right from `decidesSites` in `remote.pairingInfo`. A linked hub's sessions are
answered on that hub's computer.

**Pull requests.** Full control itself lets a paired device review, merge and end a
draft (`pr.submitReview`, `pr.merge`, `pr.markReady`), with no switch of its own: it
can already push and start agents as you. The broker reads the stored record for each
call, as above. These three stay closed to session tokens, other tokens of operator
scope, plugins, jobs, federated peers, and view or triage devices. The page reads
`finishesPullRequests` in `remote.pairingInfo`.

**Browsers for a linked hub.** A link does not see the browsers of this
machine's agents, whatever its scope. `workspacer token browsers <id>` lets the
hub that holds that Full control credential watch them, click, type and open
pages; `--off` takes it away at once, from calls and from what an open connection
is sent.
What it gives is what the pages show, sites the agent is signed in to included,
and typing an address, clicking a link or pressing Enter there counts as the
user's own act, as it does here: a new site it leads to opens without a question. It never
covers your own browser (`_you`), answering for a site, the list, recordings or
ending one.

**Old links.** A `?token=` link (from before pairing codes, or `serve`'s old
banner) still works by default: the hub logs a warning that names the route
but never the token, trades the token for a device session cookie, and
answers `303` to the same URL without the token. Set `remote.legacyTokenLinks:
reject` in `config.yaml` to refuse them (the redirect still strips the token).
On `/bus`, a `?token=` is accepted (with the warning) or ignored by the same
setting. Header authentication is never affected by it.

### What is guarded vs. not

| Route | Guarded? | Note |
|---|---|---|
| `/bus` (WebSocket) | **Yes** | The real security boundary. Bearer header, a device session cookie from this exact origin, or a paired page's signed challenge. |
| `/remote` | **Yes** | Served to an operator only (bearer header, or an operator device session cookie on a same-origin navigation). Anyone else gets a small "Pair this browser" page with a `401`. |
| `/auth/pair` | Rate limited | POST redeems a pairing code (or a bearer a page still holds) for a cookie; same origin only for browsers. GET reports this browser's own session. DELETE signs this browser out: same origin only, it revokes the session its cookie names and clears the cookie. |
| `/auth/device`, `/auth/device/forget` | Code or signature | POST redeems a pairing code for a page's key (rate limited, counted apart from `/auth/pair`). GET answers a challenge for a paired id to the page it was paired from. `forget` revokes with a signature. Readable by the asking HTTPS page, never with credentials; cookies are ignored. |
| `/plugins/remove`, `/inspect`, `/updates`, `/setEnabled`, `/settings`, `/plugins/tokens`, `/plugins/pane-token[/revoke]` | **Yes** | Mutating / sensitive plugin routes (bearer header). |
| `/plugins/install`, `/plugins/examples/install`, `/plugins/reload` | **Yes — the HOST token specifically** | These run code on the hub's machine, so an operator-tier scoped token is not enough. |
| `/m`, `/m-next/` | No | An installed PWA launches with no credential; the HTML carries no secrets and pairs by cookie. |
| `/health` | No | Liveness only; counts only for authorized callers. |
| `/plugins`, `/plugins/examples`, `/plugins/ui/<id>/…`, static assets | No | No secrets; `/bus` is where authorization happens. |

Every HTML page is served with `Referrer-Policy: no-referrer`.

---

## 3. Intended deployment: over a Tailscale tailnet

The supported way to reach the hub from a phone is **Tailscale Serve**
(Settings → Remote → Tailscale HTTPS). The hub keeps listening on loopback;
Tailscale terminates HTTPS with a real certificate for `https://<node>.ts.net`
and forwards to it. That gives:

- **Transport encryption** end to end (HTTPS to the node, WireGuard between
  devices), which also lets pages hold a `Secure` cookie, register a service
  worker and receive Web Push.
- **Network-level access control**: only devices in your tailnet reach the
  name.

`workspacer serve` can also terminate TLS itself: `--tls-cert` and `--tls-key`
(or `remote.tlsCert` / `remote.tlsKey` in `config.yaml`) serve HTTPS and WSS
with a PEM certificate you provide, and print its SHA-256 fingerprint. On that
port, plain HTTP is still answered for connections from the same machine
(plugin sidecars, the TUI, the CLI) and dropped for everyone else. There is no
`--tls-self-signed`: generating a certificate needs a crate the hub does not
ship, and a self-signed certificate is one every phone warns about.

**Plain HTTP off this machine is refused.** `serve` will not start on a
non-loopback address without TLS unless you pass `--allow-insecure-remote`.
Addresses in `100.64.0.0/10` and `fd7a:115c:a1e0::/48` are exempt, because on
a tailnet WireGuard already encrypts them. `100.64.0.0/10` is the shared CGNAT
range (RFC 6598): it includes every Tailscale address, but some carriers and
VPNs use it too, and on such a network the exemption covers more than your
tailnet. The low-level `wks-hub` binary, which has no TLS, applies the same
refusal. The Railway deployment passes the flag because
its container is reached only through Railway's proxy (TLS).
Refusing, rather than warning, is deliberate: a warning scrolls past, and the
cost of the mistake is every credential and transcript in cleartext.

**Explicit guidance:**

- **Do** use Tailscale Serve, or `--tls-cert/--tls-key` behind your own name.
- **Do NOT** port-forward the hub or put it on the public internet.
- **Do NOT** use `--allow-insecure-remote` unless a TLS-terminating proxy sits
  in front of that port.

---

## 4. The host token

- **Strength & storage.** A random token stored at `<config>/remote-token`
  with `0o600` permissions, created once and reused. The native app, TUI and
  CLI present it as a bearer header.
- **It no longer goes in links.** Pairing links carry a one-time code. The
  `serve` banner prints the bare `/m-next/` and `/remote` addresses and two
  single-use, full-control pairing links (`/m-next/#pair=…`, `/remote#pair=…`), each
  working once within ten minutes. Even a fragment lands in browser history
  (and history sync) before a page can strip it, so the host token is in no
  printed URL. The banner still prints the token itself on its own line, for
  the native app and the CLI, as before.
- **Rotation.** Delete `<config>/remote-token` and restart; every client that
  held the old token must be given the new one. Device sessions are separate
  credentials and keep working until they expire or are revoked.

---

## 5. Honest caveats

What this hardening fixed, and what it did not:

**Fixed**

- **Credentials in the phone and browser clients' URLs.** Pairing links, and
  the `serve` banner's links, carry a single-use, ten-minute code in the
  fragment. The phone and browser clients hold an HttpOnly cookie, not a token
  in a URL, history entry, `Referer` or access log. The native app and TUI
  send headers. This is not true of every URL yet: plugin tokens, the MCP
  facade's `?t=` and old `?token=` links (while accepted) remain, below.
- **Long-lived shared links.** Device sessions are per device, hashed at rest,
  expire after 30 days without use, and are listed and revocable one by one.
- **The default share is no longer full control.** A new link defaults to
  **triage** (see §6); full control has to be chosen and the native app warns
  before minting one. Existing links keep the scope they were created with.
- **Guessing.** `/auth/pair` locks a client out after ten failures a minute,
  without locking out other clients, under a global ceiling.
- **Cross-site use of the cookie.** `SameSite=Strict` plus a strict
  same-origin check, scheme included, on `/bus` and `/auth/pair`.
- **Unbounded session records.** Minting a device session prunes sessions that
  can never authenticate again (expired, or their link revoked or expired). A
  prefetch or subresource request for an old `?token=` link is redirected
  without minting one.
- **Plain HTTP off the machine.** `serve` refuses it without TLS or an explicit
  flag, and can terminate TLS itself.

**Remaining**

- **Old `?token=` links still work by default**, with a logged warning, so
  phones paired before this change keep connecting. Set
  `remote.legacyTokenLinks: reject` once they have re-paired. Until then, an old
  link that leaks still grants its scope.
- **Plugin webviews and sidecars** still carry their plugin token in a URL
  (`?busToken=` / `?token=`). Those tokens are per plugin, revocable, and the
  URLs stay on this machine or inside the app's webview, but they are visible
  in that process's URL. `remote.legacyTokenLinks` applies only to the host
  token and `tokens.json` records in a `?token=`, so `reject` does not break
  plugins, and a plugin's query token is not logged as a legacy link.
- **The MCP facade's `?t=`** URL form is kept for Codex sessions, whose MCP
  configuration is a URL. The facade listens on loopback only and the token is
  per session, but it can appear in a local process list.
- **The `serve` banner prints the host token** on its own line (not in a
  URL) for the native app and the CLI, and `/remote` accepts it as a bearer
  header.
- **A Home Screen app on iPhone keeps its own cookies.** Pairing in Safari
  does not pair the installed app; open the app and paste a fresh link.
- **Login CSRF on old links.** A page that knows a valid old link could make a
  browser follow it and so pair that browser to that link's scope. It cannot
  read anything back, and the link must already be valid for this hub.
- **No TLS without a certificate.** The hub does not mint one; use Tailscale
  Serve or bring your own.
- **Driving an agent is code execution on the host.** An operator session can
  spawn agents and terminals, send input, approve permission prompts and read
  and write files. Treat full-control pairing like SSH access.
- **Enabled plugins run as the Workspacer user.** Workspacer does not sandbox
  sidecar filesystem or network access.

---

## 6. Scopes and the default share

Three fixed tiers (`services/hub-rs/assets/hub-vocabulary.json`, pinned by
`services/hub-rs/tests/fixtures/authorization-compositions.json`):

- `view` — read-only: snapshots, transcripts, listings.
- `triage` — view, plus approving tool use (`sessions.approve`), replying in
  chat (`sessions.sendMessage`), interrupting (`sessions.signal`), the work
  queue, archive/seen/open marks, uploads and `push.subscribe`. Not messages
  to an agent that runs with permission checks off, unless the owner allows it
  (below).
- `operator` — everything.

**Triage is the default share** (`remote.pairingCode` with no scope, `token
pair`, and the native Settings): it is the lowest tier that lets a phone
approve and reply. One gap is deliberate: `sessions.answer` (answering an
agent's multiple-choice question) is **operator only**, because its answer is
written into the agent's terminal as keystrokes. A triage phone can reply in
chat instead. `launch.spawn`, `terminals.create`, `git.push` and `config.save`
are operator only too.

**A message is as strong as the agent that reads it.** An agent does what a
message says, files and commands included. One that asks for permission still
asks, so Triage can message it. One that runs with permission checks off (Full
access, `bypassPermissions`, a flag in its arguments, and Juno unless
`agents.lookout.fullAccess: false`) would do it unasked, which is full control
of the machine by another name. The hub refuses a Triage caller's
`sessions.sendMessage`, `queueAdd`, `queueUpdate`, `queueSendNow`,
`queueResume`, `continueAtReset`, `endAndResume`, and an `approve` that
carries a note, to such a session, and to one whose access it cannot tell
(`services/hub-rs/src/services/sessions/full_access.rs`). Approving, denying,
interrupting and emptying the queue still work.

- The owner can allow it when pairing: "Can message agents that don't ask for
  permission" in Settings → Remote, `remote.pairingCode {scope: "triage",
  drivesFullAccess: true}`, or `workspacer token pair --drives-full-access`. It
  is off by default, is set for one device, and is off for every phone and
  Triage token from before it: pair again to allow it. It applies to Triage only.
- It is read from the stored record for each call, and a paired device is listed
  with it.
- On a linked machine's session the hub the device is paired with checks it. For
  a session on a Node, the central hub tells the Node whether the caller may; a
  Node must run this release for Triage devices to message its sessions, and an
  older one is not asked.

Scoped tokens are still tiered **by verb only**: there is no per-path or
per-session confinement.

---

## If you ever want to expose this beyond a tailnet

Still not a supported configuration. What would remain:

- **Per-argument least privilege.** Scopes are per verb; there is no
  per-session or per-path confinement.
- **Rate limiting beyond pairing.** Only `/auth/pair` is rate limited; the
  bus and the plugin routes are not.
- **Route review under a hostile-network assumption** for the unguarded
  routes (assets, `/m`, `/plugins`, `/plugins/ui/…`, `/health`).
- **Retiring old links** (`remote.legacyTokenLinks: reject` by default) and
  the remaining URL tokens listed in §5.

Until those exist, keep remote sharing on a trusted tailnet.
