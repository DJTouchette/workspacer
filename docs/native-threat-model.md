# Native app threat model

Scope: `apps/native` (binary `wks-native`) and the parts of `services/hub-rs`
it embeds when started with `--local`. This describes what the code does today,
with the file each statement comes from. It is not the result of an adversarial
pass: see [What has not been reviewed](#what-has-not-been-reviewed).

For how to report a problem, see [`SECURITY.md`](../SECURITY.md). For the
earlier pass on the Electron app and the Go control plane, see
[`adversarial-hardening.md`](adversarial-hardening.md). For phone sharing, see
[`remote-sharing-security.md`](remote-sharing-security.md).

## What is trusted

- **The user's account on the machine.** Anything that can read or write the
  app's data folder as that user can read its credentials and change its
  state. Nothing below defends against that.
- **Agent CLIs the user installed** (Claude Code, Codex). They run with the
  user's access. Their *output* is not trusted.
- **Installed plugins.** Trusted local code, as in `SECURITY.md`.
- **GitHub's API and release downloads over TLS**, for update checks and
  downloads.

Not trusted: model output, anything arriving on the bus from a session or an
agent's MCP call, web pages the user visits while the app runs, and other
machines.

## Trust boundaries

### Listeners of the embedded backend

`--local` starts the hub, the MCP facade and the claudemon engine inside the
app's process (`apps/native/src/embedded/rust_local.rs`,
`services/hub-rs/src/backend.rs`). It opens loopback TCP listeners:

- the **bus** (`/bus` WebSocket, plus the web routes), on `127.0.0.1`. A first
  launch of the default install tries port 7895, then any free port; the port it
  got is saved in `config/hub-port` and reused. A stand-in port taken because
  7895 was busy is not saved (`keeps_port` in `rust_local.rs`).
- the **MCP facade**, on `127.0.0.1`, preferring 7897, saved in
  `config/mcp-port` under the same rule.
- the engine's API and hook listeners, on allocated loopback ports.

`configure_local_integrations` (`services/hub-rs/src/backend.rs`) defaults both
hub listeners to `127.0.0.1`. The native app has no flag that binds them to
another interface. Reaching the bus from another device goes through Tailscale
Serve, set up from Settings → Remote, which proxies to the loopback port.

### Bus authentication

`services/hub-rs/src/server.rs`:

- Every `/bus` upgrade must pass the Host and Origin checks in
  `services/hub-rs/src/server/policy.rs`. On a loopback socket the Host must be
  a loopback name, the socket's own address, or a name the owner explicitly
  trusted (a Tailscale Serve name, stored in `config/hub-trusted-hosts`). A
  browser Origin must be loopback, or match the Host and be a trusted name.
  This is the defence against a visited web page and DNS rebinding.
- The connection must present a credential: an `Authorization: Bearer`
  header with the host token or a scoped token from `config/tokens.json`
  (`view`, `triage`, `operator`), or, from a browser, a device session cookie
  (`server/session.rs`). A cookie is accepted only with an `Origin` naming
  exactly the origin the request went to (the `Host`, and the request's own
  scheme), and only for a hashed, unexpired
  device session, never the host token. A `token` query parameter is still
  accepted for old links with a logged warning, unless
  `remote.legacyTokenLinks: reject`. An empty credential is refused.
- Phones and browsers pair with a single-use code that expires after ten
  minutes (`services/hub-rs/src/pairing.rs`), redeemed at `/auth/pair`, which
  locks out after ten failures a minute. A phone page served by another hub
  pairs a key at `/auth/device` and signs a one-time challenge instead of
  holding a cookie (`server/device.rs`). Device sessions last 30 days from
  last use and are revoked from Settings → Remote → Paired devices.
- The host token is `config/remote-token` in the data folder, created on first
  start with mode `0600` on Unix (`backend.rs`). On Windows no ACL is set
  beyond what the profile folder gives.

### The native client's own credential

When the app attaches to an existing hub instead of owning one
(`apps/native/src/main.rs`, `apps/native/src/wire/bus.rs`):

- The hub URL must be `ws://` or `wss://` and may not carry credentials, a
  query or a fragment. The token travels only in the `Authorization` header.
- With no `--bus`, `--token-file` or `HUB_TOKEN`, it joins the app running from
  the default data folder with that install's `config/remote-token`, at the port
  in `config/running-ports.json`. Both that hub port and the window port in
  `instance.json` must answer, so a crashed run's files alone never send the
  token anywhere. `wks-tui` does the same.
- Token resolution order: `--token-file`, then `HUB_TOKEN`, then
  `<config dir>/workspacer/remote-token`. The last one is read **only when the
  hub URL's host is `127.0.0.1`, `localhost` or `[::1]`**, so the local
  identity is never sent to a remote endpoint by default.
- `ws://` to a non-loopback host is accepted and sends the token in clear
  text. The code does not refuse it.

### MCP port

`services/hub-rs/src/mcp.rs` (`authenticate`): the same Host and Origin checks,
then a bearer token from the `Authorization` header or the `t` query parameter,
resolved to an identity. Sessions the app launches are given the facade URL and
a bearer in their MCP configuration
(`services/hub-rs/src/services/launch/session_facade.rs`). Request bodies are capped
at 64 MiB. A prompt-injected agent holds a valid MCP credential by design; what
it can do with it is bounded by the tool catalog and its scope, not by this
gate.

## Hub to UI requests

Agents and hub services can ask the window to do things. All of it goes through
`apps/native/src/shell/ui_requests.rs` and `apps/native/src/ui/shell/bus_commands.rs`.

- Only eight topics are parsed (`TOPICS`). Anything else is ignored.
- A request must be a JSON object of at most 64 KiB. Each field is typed and
  length-capped (`command` 64 KiB, `cwd`/`url` 16 KiB, notification `body`
  4 KiB, `action`/`paneType`/`type` 128 bytes, everything else 512). At most
  32 requests wait at once (`MAX_PENDING`, enforced in
  `apps/native/src/controller.rs`).
- Only the documented keys of a request are kept; extra keys are dropped
  before the request reaches the window.
- **Navigation** (`command.focus_agent`, `command.open_pane`,
  `command.run_action`, `command.open_spawn_dialog`) can switch the visible
  view, select a session that exists, or open the New Agent screen. It cannot
  start a session, approve anything or change settings. Unknown pane types and
  actions show a notice and do nothing.
- **Web pages** (`open_pane` with `paneType: browser`, the `open_browser`
  tool): only a URL beginning `http://` or `https://`, with a host and no
  whitespace, is offered (`web_page`). The window shows the URL and opens it in
  the system browser only when the person clicks "Open in browser". A request
  never opens a file, a script or another application's URL scheme.
- **Terminal commands** (`facade.openTerminal`): receiving one runs nothing.
  The window shows a one-line preview and a "Run in terminal" button. If
  accepted, the text is typed into the shell of the session the request names
  (else the selected one) with control
  characters other than newline and tab removed (`TerminalRequest::text`), so a
  request cannot carry an escape sequence behind the text that was shown. A
  multi-line command for another folder, or one for a non-POSIX path, is typed
  but not run.
- **Notifications** (`notifications.posted`, from an agent's `notify` tool or from hub
  services such as a proposed or failed job): the hub forwards only the
  documented string and boolean fields
  (`notification_event` in `services/hub-rs/src/services/shell/mod.rs`). The window
  shows the text as a notice, and as an OS notification when the window is not
  active, the request is not `silent`/`inAppOnly` and the user has neither muted
  that session nor switched off these alerts in Settings. A click can only select
  the named session. The `url`, `paneType` and `paneSection` fields are not
  acted on.

Residual risk: the offer is only as good as the person reading it. The preview
shows the first line and a count of the rest, and a notification's text is
whatever the agent wrote. An agent can phrase either to mislead.

## Built-in browser

The hub runs a headless Chromium for its agents and for the user
(`services/hub-rs/src/services/browser/`; design and wire contract in
[`architecture/browser.md`](architecture/browser.md)). Pages are not trusted,
and neither is the agent that drives them.

- **Control.** Chromium is driven over a pipe only the hub holds, never a
  debugging port, which any local process could use. Its environment is
  scrubbed of the hub's credentials, its profile is a temporary folder, and the
  user's own browser profile is never read. Chromium's background requests to
  its maker are switched off, its spelling dictionary included. Chromium's sandbox is on unless the
  hub runs as root, where Chromium cannot use it.
- **Which browser.** `admission::sanitize` stamps the calling session from its
  token, so an agent reaches its own session's browser and no other. Watching,
  driving, answering for a site and reading recordings are the server owner's
  alone; answering is also refused to the hub's own services
  (`auth::PERSONAL_METHODS`). No agent token may receive or publish a
  `browser.*` topic, so an agent can neither see another's page nor forge one,
  or a question, in the user's pane.
- **Where it may go** (`sites.rs`). Loopback pages open. Any other site is held
  before its request is sent until the user answers, redirects and pop-ups
  included. `file:`, `chrome:` and other schemes, the hub's own ports and
  link-local addresses are never loaded; the last two are also refused in
  Chromium's resolver, which covers scripts, WebSockets and workers.
- **Page text** reaches the model after a line that calls it external
  information. That marks prompt injection; it does not prevent it.
- **Recordings** are pictures of whatever the agent had open, in folders only
  this user can read. Nothing is kept in the user's own browser, or from the user
  taking over a page until the agent acts on it again; what the user left on
  the page shows from then on. `browser.*` settings are host-trusted, so an agent cannot turn the
  recording of its own runs off.

Limits: only top-level pages are asked about, so an allowed or local page can
send data to any host through its images and scripts. A public name that
resolves to a link-local address asks the user rather than being refused. An
agent with a shell can reach the network without this browser; the question
protects what the browser does, not what the agent could do elsewhere.

## Boards

Agents publish HTML pages that the hub serves
(`services/hub-rs/src/services/boards/`; design and wire contract in
[`architecture/boards.md`](architecture/boards.md)). The content is not
trusted: an agent wrote it, and may have copied it from anywhere.

- **What a page can do.** Every board is sent with a `default-src 'none'`
  policy and a `sandbox` without `allow-same-origin`. Its script runs in an
  opaque origin: it cannot load or fetch anything from the network, use
  storage, send a form or read another board. It can still send out what is on
  its own page, without a click: by going to an address or opening a tab, and by
  WebRTC, name lookups and preconnects, which its policy does not stop. The
  built-in browser asks the user before it goes to another site, but not for an
  address on this machine; the system browser never asks.
- **Who can reach it.** The hub serves boards on a loopback port of their
  own, never the bus's and never a remote one. An address holds a random
  128-bit id, which is the access: any process on this machine that learns an
  id can read that page. The list that can keep, rename and delete is behind a
  separate random key that only the server owner's `boards.open` answers. It has no
  script, and no `sandbox`, since its forms must work. The small picture of
  each board in it is the board in a frame (`?preview`), sandboxed, with
  nothing from the network and only the design's own script, named by a nonce:
  the page's scripts do not run there.
- **Who can publish.** `admission::sanitize` stamps the session from its
  token. Any of the user's own agents can list, read and replace
  boards, those of other projects too; none can delete, rename or keep one, change the design, or edit the user's
  stylesheet through the bus. A linked machine and a plugin can do none
  of this.
- **Files.** `path` reads a file as the hub's user, which the agent's own
  shell can do already. Only pictures and text under the size limits are kept.

## Links and files in chat

`apps/native/src/conversation/links.rs` classifies every link from Markdown, HTML cards,
image thumbnails and tool file targets in one place.

- Only `http`/`https` URLs reach the system browser. `file:` URLs are treated
  as file links (below). Every other scheme is refused with a message.
- A file link names a path on the machine that runs the session. It is read
  through the connected hub, not from the client's disk, with size limits (text
  previews 1 MiB kept, images 2 MiB, rendered Markdown 256 KiB).
- Commit and `#123` references open the in-app review view.

The file viewer can also write a file back through the hub (up to 4 MiB). That
is an operator capability of the connected hub, not something a link triggers.

## Terminal

The terminal pane is the selected session's own shell, on the machine that
runs the session. Output is untrusted bytes rendered by the app's terminal
emulator (`apps/native/src/sessions/terminal.rs`, pending output capped at 4 MiB per
session). The emulator's handling of escape sequences (title changes,
clipboard requests, hyperlinks) has not been reviewed adversarially.

## Updates

`apps/native/src/shell/updates.rs`, `apps/native/src/shell/update_helper.ps1`,
and on macOS and Linux `apps/native/src/shell/updates/{kind,stage,swap,trial,relaunch}.rs`.

Check, all platforms:

- One HTTPS request to GitHub's releases API for this repository
  (`/releases/latest` for a stable build, the `nightly` tag for a build whose
  version contains `-nightly`). The response is capped at 4 MiB.
- On macOS and Linux, for an install the app does not update itself (see
  below), the Download button opens this platform's package URL in the system
  browser, and only if that URL begins with this repository's
  `releases/download/` prefix. Otherwise it opens the release page URL from the
  API response. A copy under `/usr` (other than `/usr/local`) or owned by a
  pacman or dpkg `workspacer…` package is never replaced by the app; About
  shows the package manager's command instead.

Download and install, Windows:

- The asset name must match `Workspacer-Setup-<version>-x64.exe` (or the
  pre-0.170 preview name) and contain no path separator. The URL must begin
  with `https://github.com/DJTouchette/workspacer/releases/download/`.
- The published size must be between 1 byte and 256 MiB. The download stops if
  it exceeds that size and fails if it ends short.
- When the API response carries GitHub's per-asset `sha256:` digest, the
  download's SHA-256 must match it. When it does not, there is no checksum
  check. The `.sha256` file published beside the installer is for people; the
  app does not read it.
- The helper is a constant PowerShell script run by the system's
  `powershell.exe` (resolved from `%SystemRoot%`, never `PATH`), with paths
  and arguments passed in a JSON plan file, not interpolated into the script.
- The helper waits for the app to exit and records `verifying`. When the
  running executable has a valid Authenticode signature, the installer must
  have a `Valid` signature (so its chain ends at a trusted root) whose signer
  certificate has the same subject and whose issuer has the same organization
  (`O=`), compared case-insensitively, or nothing is installed, the
  outcome is `failed` and the helper exits 9. The issuing intermediate itself
  may differ between releases (short-lived certificates from more than one
  CA). A running build with no
  signature at all (`NotSigned`) records `unsigned` and continues, so an
  unsigned build gets no signature check; a running build whose signature is
  present but not `Valid` (a hash mismatch, an untrusted, revoked or expired
  certificate, an unknown error) fails closed the same way. The app reports a
  `verifying` state older than 120 seconds as failed.
- It then runs the installer silently in the existing install folder and
  checks that `build-stamp.json` reports the expected version. The app is
  relaunched whether or not the install worked.
- The download goes into a new folder with a random name under the per-user
  `%TEMP%`.

Download and install, macOS and Linux (an `install.sh` archive, an AppImage
the process really runs from, or a `Workspacer.app`, each only when every
folder of the install is writable by this user; `kind.rs`):

- The asset must be this platform's package from this repository's
  `releases/download/` prefix, at most 1 GiB. A SHA-256 is required, from
  GitHub's asset digest or the published `.sha256` file (read from the same
  prefix, capped at 4 KiB of bytes actually read); without one the update is
  not offered.
- The download goes into a new randomly named 0700 folder under
  `<data folder>/updates/downloads/` (`create_dir`, file opened with
  `create_new`). Staging reopens it with `O_NOFOLLOW`, re-hashes on that
  handle and unpacks from the same handle.
- From a `.tar.gz` only `lib/workspacer-native/` is taken: regular files and
  folders only (no links, devices, FIFOs, sparse entries, `..`, absolute paths
  or duplicates), at most 10,000 entries and 2 GiB, archive permissions
  not trusted (folders 0755, files at most 0755 with only the archive's execute
  bits kept, no setuid or group/other write), and the build stamp must name the
  release version.
- A `.dmg` is re-hashed, attached with `hdiutil attach -nobrowse -readonly`,
  and its app must pass `codesign --verify --deep --strict`. When the running
  app is Developer ID signed, the new one must carry the same team
  (`certificate leaf[subject.OU]`). An ad-hoc signed build (every nightly,
  and tags until the Apple signing secrets are configured) has no team, so it
  gets the integrity check only: a `.dmg` whose SHA-256 matches the release
  and whose signature is intact is installed whoever signed it.
- The swap happens in the quit hook after the engine stopped: an atomic
  exchange (`renameat2(RENAME_EXCHANGE)` / `renamex_np(RENAME_SWAP)`), with
  the old copy kept as `.<name>.previous`. A journal
  (`updates/update-swap.json`, fsynced with its folder) is written before
  every swap and resolved at the next launch. Where the file system cannot
  exchange, a folder is swapped with three renames, which leaves a window
  between the first and second rename where the install path does not exist
  (the old copy is at `.<name>.exchanging`); a crash there is repaired at the
  next launch from the journal, or by hand with `mv`. An AppImage file is
  hard-linked aside first, so its path is never missing. While a journal
  exists, nothing new is downloaded, staged, armed or swapped. A journal the
  next launch cannot settle is never deleted by the app: About says which
  copy to check, what to rename back, and which file to delete.
- The new version is on trial; two starts that never stayed up, or three quick
  abnormal exits seen by the relaunch watcher, swap the kept version back. A
  rollback does not undo data or config upgrades. It is refused (and About
  says so) when a session database any copy of the new version opened (each
  launch records its database, whatever state the trial is in) or the one the
  running process opened has a newer format than the kept version supports;
  other stores, including the config file, are not checked.
- The tar size cap counts each entry's effective size (a PAX `size` record
  included), before any of its data is read.

Known limits:

- **Signing is conditional.** Release installers are signed only on `v*` tags
  when the `AZURE_CODESIGN_PROFILE` repository variable is set
  (`.github/workflows/release.yml`); nightlies and unsigned tag builds are not,
  and a running build with no signature skips the signature check. Integrity then
  rests on TLS to GitHub plus the digest above.
- **No rollback on Windows.** A failed install is reported with a log path; the
  previous version is not restored.
- **Rollback (macOS and Linux) does not undo data or config upgrades**, and
  only the session database's format is checked before one.
- **No downgrade protection beyond the version comparison** in `check_result`:
  an update is offered only when the release's version is newer.
- macOS builds are ad-hoc signed and not notarized. Users are told to clear the
  quarantine flag, which removes Gatekeeper's check for that copy.

## Saved notes

`services/hub-rs/src/services/workspace/memory_db.rs`.

`memory.db` in the hub's data folder holds the notes agents share, the
assistant's own notes and recaps, and the user's last 30 messages to it. Like the
saved chats it is plain text with mode `0600` on Unix, and apart from them:
deleting a chat leaves it alone. Text that seems to be a password or key is
refused or masked before it is kept, which is a net, not a proof. A shared note
that is replaced or forgotten is blanked there, and taken out of
`project-memory.json`, where earlier versions kept it. Copies made elsewhere are
not reached. A note the assistant forgets stays as a tombstone, never recalled.

## Saved chats

`services/claudemon/src/store/chats.rs`.

Claude and Codex keep files of their own. The chats of every other agent
(Copilot, OpenCode, Pi, Antigravity, custom ACP agents) are saved in `chats.db`,
beside `state.db`: messages, reasoning, and what tools were given and answered,
which can hold file contents, command output and secrets an agent met.

- It is **plain text on disk, not encrypted**. On Unix the file and its journals
  (`-wal`, `-shm`) have mode `0600`. On Windows no ACL is set beyond the
  folder's own. Anything that runs as the user can read it, and so can whatever
  reads a backup of the data folder.
- Chats are kept until the session is deleted from History, which blanks the
  text in the file and empties the journal. Copies made elsewhere are not
  reached: a backup, a disk snapshot, or the folder an Electron import set
  aside.
- Diagnose reports are made of the notice, screen or task log the user is
  looking at (`apps/native/src/shell/diagnose.rs`) and read no chat.

## Electron import

`apps/native/src/embedded/electron_import.rs`.

- Runs at startup, before the backend opens the store: automatically for a
  default install with no data, with `--import-electron`, or when Settings →
  About left the marker file `import-electron.requested` in the data folder.
  The marker is deleted before the import starts, so a failing import is not
  retried on every launch.
- Sources are only read. SQLite files are copied with `VACUUM INTO` from a
  read-only connection. Symlinks in the source tree are skipped. Chromium
  caches, logs, lock and journal files, and the saved hub/MCP ports are not
  copied.
- Everything else in the Electron config directory is copied, **including its
  hub credentials** (`remote-token`, `tokens.json`) when present. After an
  import the native hub accepts the same pairing links and host token the
  Electron app did.
- Files are staged in a sibling directory and moved into place only when
  staging succeeded. An import over existing data first moves `config`, `hub`,
  `state.db*` and `chats.db*` into a `…before-electron-import-<time>` directory beside the
  store. If placing the import fails, those are moved back. The backup
  directory is never deleted by the app, so chats in it stay readable there,
  also those deleted from History later.
- Usage history is merged from a snapshot of Electron's `workspacer.db` into
  `config/headless-analytics.sqlite`. Table and column names come from the two
  schemas and are restricted to plain identifiers before they are put into SQL.

Anything able to write the marker file can make the next start replace the
store (after the backup). That requires write access to the data folder, which
is already full control.

## Single-instance guard

`apps/native/src/shell/instance.rs`. One running app per data folder.

- The owner listens on `127.0.0.1` on an OS-assigned port and writes the port,
  a random token and its PID to `instance.json` in the data folder.
- A second launch reads that file, connects, and sends `<token> activate`. The
  only effect is that the first window is raised. A request line is read
  through a 256-byte limit with a 750 ms timeout; a wrong token gets no reply.
- A stale or malformed record is replaced. If the listener cannot be created
  the app starts without the guard.

Limits: the token comes from `std::collections::hash_map::RandomState`, which
is seeded by the OS but is not a documented cryptographic generator.
`instance.json` is written with default file permissions. A local process that
can read it can raise the window and nothing else. Connections are answered
one at a time, so a local process can delay a raise request.

## Data folder migration

`apps/native/src/shell/data_dir.rs`. The folder was renamed from
`Workspacer Native Rust Preview` to `Workspacer Native`.

- On start, a preview folder is renamed to the new name when the new name does
  not exist, or exists as an empty directory (removed with `remove_dir`, which
  refuses anything non-empty).
- If the new folder already holds `state.db` or `config/config.yaml`, or the
  rename fails, nothing is moved. The two folders are never merged and neither
  is deleted.
- The Windows installer does not touch either data folder
  (`apps/native/packaging/windows/installer.nsi`).

## Launch environment

On Linux, a `--local` launch with no terminal on stdin runs the user's login
shell (`$SHELL -ilc`, default `/bin/sh`) to read its `PATH`, and uses that
`PATH` for the process (`launcher_path` in `apps/native/src/main.rs`). macOS
does the same when opened from Finder. This executes the user's shell profile
and trusts `$SHELL`. `WKS_NATIVE_KEEP_PATH` disables it on Linux.

## What has not been reviewed

There has been **no adversarial pass on the native app** comparable to
[`adversarial-hardening.md`](adversarial-hardening.md). That document's
findings were made against the Electron app and the Go/TypeScript control
plane, and its guards do not carry over by default. Specifically not reviewed:

- Rendering of untrusted transcript content in GPUI: Markdown, HTML cards,
  images (decoding of attacker-supplied image bytes), diffs, very large or
  malformed input.
- The terminal emulator's escape-sequence handling.
- The Rust hub's capability handlers as a whole (file read/write containment,
  git operations, plugin routes, the job runner) against a prompt-injected
  agent holding an MCP credential.
- Request authentication on the embedded engine's own API and hook listeners.
  This document did not re-read it.
- Scope enforcement for `view` / `triage` tokens across every bus method.
- The Windows installer and update helper under a hostile local user, and
  install-folder permissions.
- Tailscale sharing set up from Settings → Remote, beyond the pairing and
  cookie tests in `services/hub-rs/src/server/session_tests.rs`.
- Keep-warm and worktree artifact cleanup in the Rust hub
  (`services/hub-rs/src/services/usage/keep_warm.rs`,
  `services/hub-rs/src/services/workspace/worktrees/artifact_cleanup.rs`), which are new
  ports. Cleanup deletes directories.

## Known gaps

Collected from the sections above:

1. Windows installer signing is conditional, and an unsigned build does not
   check the downloaded installer's signature; ad-hoc signed macOS builds get
   a codesign integrity check only, no signer check.
2. No checksum check on Windows when GitHub supplies no asset digest.
3. No update rollback on Windows; on macOS and Linux a rollback does not undo
   data or config upgrades.
4. macOS builds are not notarized.
5. `ws://` to a non-loopback hub sends the token unencrypted. (A standalone
   `workspacer serve` refuses to listen off loopback without TLS unless
   `--allow-insecure-remote`; the native client does not refuse to dial one.)
6. `instance.json` and, on Windows, `remote-token` rely on the profile
   folder's permissions.
7. A terminal offer shows only the first line of a multi-line command.
8. An Electron import carries the Electron hub's tokens into the native store.
9. Old `?token=` pairing links keep working by default (with a warning) until
   `remote.legacyTokenLinks: reject` is set.
