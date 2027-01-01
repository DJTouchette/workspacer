---
title: Hub Web Push (VAPID + agent-needs-you PWA alerts)
tags: [hub, rust, web-push, vapid, mobile-pwa, notifications]
related_paths:
  - "services/hub-rs/src/services/topology/push/mod.rs"
  - "services/hub-rs/src/services/topology/push/crypto.rs"
  - "services/hub-rs/src/services/topology/push/delivery.rs"
  - "services/hub-rs/src/services/topology/push/watch.rs"
  - "services/hub-rs/src/services/topology/push/tickets.rs"
  - "services/hub-rs/src/services/topology/push/tests.rs"
  - "services/hub-rs/src/services/topology/push/delivery_tests.rs"
  - "services/hub-rs/assets/web/sw.js"
  - "services/hub-rs/assets/web/m-next/sw.js"
  - "services/hub-rs/assets/web/m-next/js/push.js"
  - "apps/native/src/topology/push.rs"
  - "apps/native/src/ui/topology/push.rs"
owner: Damien Touchette
last_reviewed: 2026-12-22
---

# Hub Web Push

## Ownership

The Rust hub owns Web Push in `services/hub-rs/src/services/topology/push/`:

- `mod.rs`: the VAPID identity, persisted subscriptions, the RPCs, the
  delivery loop (permits, retries, history, pruning) and the snapshot
  observer task.
- `crypto.rs`: endpoint validation, RFC 8291 encryption (web-push-native),
  the VAPID JWT and the TTL/Urgency/Topic headers.
- `delivery.rs`: pure rules: what an attempt's answer means, backoff and
  `Retry-After`, TTL/Urgency/Topic per kind, the 3072-byte payload and the
  per-subscription delivery history.
- `watch.rs`: turns `sessions.snapshot` rows into notifications, plus label
  and preview hygiene (`inert`, `redact`).

The phone side is `/m` (`assets/web/mobile.html` + `assets/web/sw.js`) and
`/m-next` (`assets/web/m-next/js/push.js` + `assets/web/m-next/sw.js`). The
native app lists devices under Settings → Remote → Phone notifications
(`apps/native/src/topology/push.rs`, `apps/native/src/ui/topology/push.rs`).
The hub must be running to send; an installed phone client can be closed,
because its service worker receives pushes on its own.

The retired Go `services/hub/internal/push` is historical only (see
`scripts/reference/README.md`).

## RPCs

`push.key`, `push.subscribe`, `push.test`, `push.list`, `push.revoke`.

- `push.subscribe` takes the browser's `PushSubscription.toJSON()` plus
  `prefs`, `client` (a label like `/m · iPhone`, made inert and clipped) and
  `device` (a random id the browser keeps in `localStorage.pushDevice`,
  shared by `/m` and `/m-next`). The stored row's `tokenId`/`scope` are the
  caller's credential, and its delivery history is the hub's; neither is
  taken from params. Re-sending the same subscription (every page connect
  does) keeps its history and creation time; new keys at the same endpoint
  start a fresh history. A subscription from the same `device` under the
  same token replaces that browser's older rows, so a phone that enabled
  notifications in both `/m` and `/m-next` gets each notification once
  (whichever client subscribed last delivers). Separate iOS home-screen
  installs have separate storage, so they count as separate devices.
- `prefs.sound`, `prefs.muted` (session ids, at most 200, oldest dropped) and
  `prefs.quiet` (`from`/`to` in minutes of the day, `tz`, `offsetMin`; the same
  times mean never) come from `/m-next` only. `/m` shares the device's row and
  leaves them out, so an absent one keeps the row's old value
  (`Preferences::over`); `/m-next` always sends all three, also to switch them
  off. Nothing is held back for later: what a phone misses in its quiet hours
  is in the app. `push.test` ignores quiet hours and mutes. `sound: false` puts
  `silent: true` in the payload.
- `prefs.skipHosts` (this hub's names for linked machines, at most 32): a hub
  observes linked machines' sessions too, so a phone paired with both would be
  told twice. `m-next/js/push.js` names those it has a subscription at itself,
  and those switched off under Settings → Machines,
  once `store.js` `linkedAs` saw a session come both ways.
- Another machine the phone is paired with gets a service worker registration
  of its own (`sw.js?m=<key>&n=<name>`, scope `/m-next/machine/<id>/`): one
  registration holds one subscription, under one VAPID key. That worker shows
  notifications only; no page is in its scope and it leaves the shell cache
  alone.
- `push.list` (operator only) returns each row's `endpoint`, `tokenId`,
  `scope`, `host` (subscribed with the hub's own host token, not a pairing;
  the native list shows it as "This machine's token"), `created`, `revoked`, `service` (the push service host),
  `client`, `prefs` and `delivery`
  (`lastSuccess`, `lastFailure`, `lastError`, `lastStatus`, `failures` since
  the last success, `delivered` in total).
- `push.test {endpoint?}` (triage tier) sends a canned notification. With
  `endpoint` it tests only that stored device (any caller but the host may
  name only a row recorded under its own, non-empty token fingerprint; a
  caller without one, such as a provider relay, reaches no row) and the reply adds
  `results: [{service, delivered, status, reason}]`; without it, the reply
  is counts only (`devices`, `delivered`, `gone`, `failed`, `superseded`), so
  a triage caller never sees every device's detail. It uses its own permit
  pools (4 tests, 4 sends), so an outage that fills the broadcast pool cannot
  make it answer "queue full", and it retries once after 2 s.
- `push.revoke {endpoint? | tokenId?}` (operator only) removes rows.

## Notification triggers

The observer subscribes to `sessions.snapshot` and feeds every row to the
watcher. When the event stream lags it re-reads `sessions.snapshots` and feeds
every row, so a missed transition still notifies (tested by
`a_lagged_observer_re_reads_sessions_and_notifies`).

- **Needs you**: entering `waiting_approval`/`waiting_input`, and also a
  NEW request while still blocked (approval A replaced by B, an approval
  followed by a question). The request key is `pendingRequestId` /
  `pendingApproval.requestId`, else a digest of `{toolName, toolInput}` or
  of the questions; republishing the same request does not notify again.
  Questions are read from `pendingQuestions` as an array (the older
  `{questions: [...]}` shape is still accepted), with "+N more". MCP server
  elicitations read "<server> asks for input".
- **Landed**: idle after a tracked run. The run counts from its real start
  (the first working or blocked row after idle); an approval in the middle
  does not restart it. Default per-device threshold 60 s.
- **Ended**: a session this watcher tracked ends.
- **Still in flight** (default off): checkpoints at 10 and 30 minutes,
  evaluated when snapshots arrive.
- **Ticket change** (kind `ticket`, pref `tickets`, default on): a new pending
  proposal, read from the proposals file on `tickets.proposalsChanged`
  (`push/tickets.rs`). Sent only to subscriptions whose credential may decide
  it at that moment (`auth::Record::decides`), so a revoked
  right ends the pushes too. Text is the session and the ticket key, never the
  title, comment or reason. The payload adds `proposalId`; the workers give it
  its own tag (`ticket-<id>`), no action button, and a tap opens
  `/m-next/#/tickets/<id>`. Pages close notifications whose proposal no longer
  waits.

A row without `ambientState` (a sparse peer update, a metadata change)
changes nothing. Titles prefer the label, then cwd, then live cwd, then
"Worker".

The preview of a "landed" is the first words of the turn's last reply, from the
row's `lastTurn.reply`; rows carry no conversation.

Labels and previews go through `inert()` (control characters become spaces;
bidi and format characters such as U+202A–202E and U+2066–2069 are dropped)
and previews through `redact()`, which makes its input inert first (a
zero-width or bidi character inside a name, `PASS<U+200B>WORD=`, would hide
the name from every rule and be stripped afterwards), then applies the
shared token redaction (known key prefixes, PEM private keys) plus
`KEY=value`-style assignments (names with `-`, and the
`_KEY`/`_PASS`/`SECRET`/`TOKEN`/`PASSWORD`/`PASSPHRASE` families), JSON keys,
`"name" => value`, hyphenated headers (`X-API-Key: …`),
`Authorization:`/`Bearer …`, `Cookie:`/`Set-Cookie:` values, URL passwords,
`--password x`/`--token=x`/`--passphrase x`/`--cookie x`, `mysql -pVALUE`,
`sshpass -p VALUE`, `curl -u user:pass` (also combined flags such as `-su`),
`docker`/`podman`/`nerdctl login -p VALUE`, `redis-cli -a VALUE`,
`htpasswd -b file user VALUE` and snake_case secret names followed by a value
(`aws configure set aws_secret_access_key …`). It is pattern masking, not a
guarantee: turn previews off per device for sensitive work.

## Delivery

Each notification carries `{title, body, sessionId, kind, at, id}` (`at` is
the hub's time in ms, `id` is shared by every device's copy), capped at 3072
bytes of plaintext: the preview goes first, then the title and body are
shortened.

| Kind | TTL | Urgency | Topic |
|---|---|---|---|
| needs | 6 h | high | none |
| finished / ended | 1 h | normal | per session |
| checkpoint | 15 m | normal | per session |
| test | 10 m | high | none |

Topic trade-off: a push service keeps only the newest message per Topic for
an offline device, which is right for status updates (only the latest
"landed"/"still running" matters) but wrong for needs-you: FCM keeps only
about four collapse keys per device, so per-session topics on needs-you could
silently drop requests for a phone that is offline while several sessions
wait. Needs-you therefore has no Topic; the service worker collapses it on
screen by session tag instead. Topics are `s` + 24 URL-safe base64
characters of a SHA-256 of the session id (at most 32 characters, as RFC 8030
requires).

The VAPID JWT has `aud` = the endpoint's origin (with a non-default port),
`exp` = 12 h and `sub` = the project URL; no `iat`/`nbf`, which push services
do not need and which a fast hub clock would make look future-dated.

Attempts: each is bounded by a 10 s timeout and holds one of 8 send permits
only while the request is out, never during a backoff. Up to 64 notifications
are delivered at once (the observer drops more, with a log line), each to
every device concurrently.

| Answer | Action |
|---|---|
| 2xx | delivered |
| 404, 410 | the subscription is gone: pruned at once |
| 429, 500, 502, 503, 504, timeout, connection error | retried: up to 4 attempts, waiting 2 s, 8 s, 30 s, or longer if `Retry-After` (seconds or HTTP date) asks; a `Retry-After` over 120 s gives up at once with that reason |
| 400, 401, 403, 413, other statuses, request-build errors | not retried |

Five 401/403 answers in a row prune the row (the device subscribed under
another key, or the service revoked it); a single 403 does not. The phone
subscribes again the next time its page connects. Every failure is logged
with the push service host, status and reason, and recorded in the row's
history.

Before each retry of a needs-you notification the manager checks that the
session is still blocked on the same request and has produced nothing newer;
otherwise the retry is dropped (`superseded`), so a stale "needs you" never
lands after the "landed" it was overtaken by. Checkpoint retries are dropped
the same way. A retry after an ambiguous timeout (the service may have taken
the first attempt) can deliver a duplicate; the service worker shows a copy
with an `id` it already shows silently.

## Persistence

`vapid.json` and `push-subscriptions.json` live in the push directory
(`Options.push_dir`, else the config dir). Rows change in memory under a std
mutex that is never held across I/O; writes go through `spawn_blocking`, in
order, behind an async mutex. RPC changes (`subscribe`, `revoke`) wait for
their write and fail if it fails; delivery history is written in batches
about 2 s later and on observer stop. Missing or invalid keys regenerate the
identity and drop subscriptions made under the old key (logged); a failure
opening the manager logs "push: disabled" and the hub starts without push.

Endpoint validation requires HTTPS without credentials or fragment and
rejects literal non-public IPs; hostnames are not resolved and redirects are
not followed. It is not a complete network sandbox.

## Service workers and clients

Both workers always call `showNotification` (iOS revokes a subscription whose
worker stays silent), falling back to a plain notification if the rich one
throws. Needs-you uses `requireInteraction` and the hub's `at` as its
timestamp. A push older than the one shown for the same session (a delayed
retry) re-shows the newer one instead of replacing it.
`pushsubscriptionchange` re-subscribes with the old subscription's key, or
the key the page saved in Cache Storage (`wks-push` → `/__wks-push-key`) when
`oldSubscription` is null, and asks open pages (`push-resubscribe`) to send
it to the hub; a page that opens later sends it on connect. `/m`'s
notification click focuses only a window whose path is exactly `/m`.

On connect each page reads `push.key`, replaces a subscription whose
`applicationServerKey` differs from it, and re-sends the subscription with
its label, device id and prefs. "Send me a test notification" calls
`push.test {endpoint}` for this device and shows the push service's reason.
Serve the phone UI over HTTPS (Tailscale Serve) for browser push support.

## Verification

- `cargo test --lib services::topology::push` in `services/hub-rs`: watcher
  transitions, redaction shapes, payload cap, TTL/Urgency/Topic, JWT claims,
  persistence and dedupe with a fake transport, and, through the real HTTP
  transport against a local fake push service, status handling,
  `Retry-After`, 403 not pruned until repeated, a hung service not delaying
  other devices, headers, the stale needs-you retry drop and `push.test`.
- `node --no-warnings scripts/test-mobile-next-push.mjs` (in
  `make check-hub-rust-assets`): the `/m-next` client and both workers in a
  sandbox.
- The native UI test `remote_settings_read_push_devices_and_send_a_test`.

None of this proves delivery through a real phone's push service or its OS
notification settings; that still needs a check on real devices.
