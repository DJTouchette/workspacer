# Facts: reaching agents from anywhere

Tree read: main plus #68-#72 merged. Untagged = already on origin/main (but "Unreleased" unless marked [0.171.0]).
Paths are relative to that tree. `M=` services/hub-rs/assets/web/m-next. Public release today: v0.171.0 (GitHub API, checked).

## 1. The phone page (/m-next only)

What it is
- A web app served by the hub inside the app itself. No app store, no account. Manifest: "Workspacer", "Your agents, in your pocket.", standalone, portrait. M/manifest.webmanifest:2-9
- Its session list is the desktop's sidebar: same sections, order, nesting, names, status words, counts and menus, computed once by shared code. [#72] M/js/sidebar.js:1-7, crates/workspacer-kernel/src/sidebar/list.rs:202
- Section headings: Status view "NEEDS YOU", "WORKING", "INACTIVE"; Triage view adds "PINNED", "IDLE", "LATER", "DONE". Switch "Sidebar view": "Status" / "Triage", shared by every client. [#72] list.rs:204-212, M/js/views/settings.js:132-134
- Finished children you clear and the view you pick are shared between desktop and phone. [#72] M/js/sidebar.js:53-60
- Eight themes, same as desktop, plus "Match the phone", text size, reduce motion. M/js/themes.js:4-11, settings.js:126-129
- Fonts and everything else come from your hub, no third-party host. M/index.html:19

What a phone can do ("FC" = needs Full control pairing; else Triage is enough)
- List, search, filter by project or machine; swipe a row for quick actions, hold it for the menu (Pin, Later, Mark done, Archive, Stop current turn, Rename (FC)). [#72 for menu] M/js/views/sessions.js:52-91, sessionmenu.js:14-28
- Read the full conversation; images, code, tables; jump between your own messages with a pill. M/js/views/transcript.js, turnnav.js
- Send a message, steer a working agent, queue messages, interrupt. Placeholders "Ask anything…", "Add to this turn…", "Send a message to resume…". chat.js:649
- Attach a photo or screenshot (images only), or insert a saved prompt. chat.js:55, 240-241
- Approve or deny: "Allow once", "Deny", "Deny with a note…", plus any "always allow" choice the agent offers. chat.js:566-581
- The card shows the actual diff lines of an edit (up to 400), or the command. M/js/views/approval.js:5, 60-76
- Approve a plan, read as a document: "Approve plan" / "Keep planning". chat.js:567-576
- Mis-tap guard: a card that just replaced another ignores the tap: "A new request just appeared. Check it, then tap again." chat.js:527-532
- After one decision, "N more waiting" goes to the next session. chat.js:545-555
- Answer an agent's questions, by option or in your own words. FC ONLY. A Triage phone reads: "This phone can’t answer questions. Pair it again with Full control, or answer on your computer." chat.js:614; hub-vocabulary.json scopes.triage has no sessions.answer
- Start an agent: project, provider, model, effort, task, access, name, or "Continue a conversation". FC. Providers offered: Claude and Codex only. newagent.js:11-14, 100-113
- Changes: file list and each file's uncommitted diff, read-only. FC for the real git diff; Triage sees an estimate from the transcript. M/js/views/island.js:181-231
- "Continue with Codex…" / "Continue with Claude…" and "Start fresh from a summary". FC. island.js:43, 67, 234-309
- Switch model, effort, access on a running session. FC. island.js:100-150
- Subagents and background tasks: list, read output, stop. island.js:150-162, tasks.js
- Jobs: read, approve or reject a proposal, pause, resume, run now. FC. No job editor. jobs.js:1-4, 56, 80-92
- Proposed Jira changes: read the whole change, Approve or "Reject…" (no Edit). Needs FC AND the per-device switch "Can approve ticket changes" (off by default). tickets.js:48, apps/native/src/ui/topology/remote.rs:503
- Session history with resume; project briefs (read-only, FC). history.js, briefs.js, settings.js:167-168
- React to the assistant's messages with 👍 ❤️ 😄 🎉 🤔 👎; it can react to yours. Only in the assistant (Juno) chat. M/js/reactions.js:8-15, chat.js:343
- Usage limits line, and wake or sleep a configured remote machine ("Connect", "Put to sleep"). FC. M/js/views/nodes.js:46-54
- Rename the assistant, list and delete its skills. FC. settings.js:29-120

Caveat that changes copy
- Triage is the DEFAULT pairing, and Juno runs with full access by default (config.rs:424), so a default-paired phone CANNOT message Juno [#70]. "Talk to Juno from your phone" is true only with Full control, or with the switch in section 2.

Push notifications: real
- The hub itself sends standard Web Push (VAPID, encrypted, aes128gcm) to the browser maker's push service (Apple, Google, Mozilla, Microsoft). No Workspacer server is involved. services/hub-rs/src/services/topology/push/crypto.rs:1, 125; apps/native/src/topology/push.rs:103-108
- Arrives with the page closed (service worker). M/sw.js:3-5, 90-140
- Kinds: "Needs you" (approvals and questions), "Finished turns" ("Only when a turn ran": Any length / Over 1 min / 5 / 15, default 1 min), "Session ends", "Still working" (at 10 and 30 minutes, off by default), "Ticket changes", "Show message contents" on/off. settings.js:145-155, push.js:27-46
- Real titles: "{name} needs you" + "Approve a tool use" or "Answer a question"; "{name} landed" + "Ran for 12m". push/watch.rs:363, 392, 398, 422
- Tap opens that session. sw.js:166-185. Credentials that look like secrets are redacted from previews. watch.rs:91
- Kept for an offline phone up to 6 hours for "needs you". push/delivery.rs:179-181
- iPhone/iPad: must be added to the Home Screen first, and needs HTTPS. "Phones only deliver web notifications to installed apps (and over HTTPS)." settings.js:146-147. Android and desktop browsers: any with Web Push.
- You can test it from phone ("Send a test notification") or desktop (Settings, Remote, Phone notifications). push.js:206; ui/topology/push.rs:152
- Honest flag: CHANGELOG 0.171.0 says of the delivery work "Not yet verified on a real device" (CHANGELOG.md, 0.171.0 Fixed). Do not claim lock-screen approve buttons: there are none (sw.js options have no `actions`).

Offline / install
- Installable (PWA). The shell opens from cache without a network; no session data is ever cached, so offline you see the app and "Reconnecting…", not your agents. sw.js:6-14, bus.js:183
- An unsent message survives a reload; unclear sends say so rather than "Not sent". CHANGELOG Unreleased Fixed
- Installed iPhone app keeps its own sign-in: paste a fresh link there. M/js/views/gate.js:12

What a phone can NOT do
- No terminal, no file browser or editor, no commit, push or pull request review, no staging. No view or git/terminal write call exists in M/js.
- No desktop-only settings, no plugin UI, no job creation form (ask an agent).
- No new agent with Copilot, Antigravity or ACP (newagent.js:11).
- No image on a new agent's first message (only in a chat).
- Nothing if the hub is off: the computer must be awake with Workspacer running.

Light
- Loads as two files; session lists leave out what the phone never shows. JS 260 KB + CSS 78 KB, about 102 KB gzipped, plus 164 KB of fonts cached once. Measured on M/app.bundle.*, M/fonts (combined tree).
- "Over thirty files" to two. CHANGELOG Unreleased Changed. Replies being written appear about three times as often (same place; relative claim, unverified by me).

## 2. How a phone gets in

- Off by default: hub listens on 127.0.0.1 only. "Only this computer can reach Workspacer". ui/topology/remote.rs:212
- Turn on "Share over Tailscale HTTPS" (Settings, Remote). It runs Tailscale Serve; the hub still listens only on this computer. States: "Shared with your tailnet over HTTPS". remote.rs:210-221, topology/remote.rs:183. The tailnet is yours, not public internet.
- Tailscale is the only route in the desktop app. No LAN switch in the app (docs/native-threat-model.md "Listeners"). LAN or own domain: only `workspacer serve` with `--tls-cert/--tls-key`; plain HTTP off the machine is refused. cli/serve.rs:112-118
- "Create pairing link" gives a QR code and a link: "Works once, until {time}. The phone stays paired for 30 days after its last use." remote.rs:361-365, 436
- Code: one use, ten minutes, stored hashed, travels after the `#` so no server or log sees it. services/hub-rs/src/pairing.rs:23, docs/remote-sharing-security.md §2. [0.171.0]
- Phone then holds an HttpOnly cookie, never a token in a URL. Session 30 days sliding. auth.rs:84. [0.171.0]
- Ten wrong codes a minute locks that client out; 200 a minute overall. pairing.rs:183-189

Access levels, exact names (apps/native/src/topology/remote.rs:29-46; default "triage" :50)
- "Read-only": "Can watch sessions and transcripts, but cannot control them."
- "Triage" (default): approve or deny tool use, message agents that ask for permission, interrupt, triage the list, upload images. Cannot answer an agent's questions, start sessions, open terminals or change Git. [#70 wording]
- "Full control": everything, including starting sessions. The app warns before making such a link. ui/topology/remote.rs:408
- [#70] Triage rule: a Triage phone's message to an agent that runs without asking for permission is refused by the hub, on this machine, linked machines and Nodes. services/hub-rs/src/services/sessions/full_access.rs:1-20
- [#70] Opt-in per phone: "Can message agents that don't ask for permission" (off by default, set when pairing). remote.rs:541
- "Can approve ticket changes": per device, Full control only, off by default. remote.rs:503
- Every phone is listed under "Paired devices" and can be revoked: "Revoking disconnects that device immediately." remote.rs:656. The phone can end its own access: "Sign out on this phone". settings.js:176

## 3. Linked machines (federation)

- Link your machines and each one's sessions appear in the same sidebar, labelled by machine, with a filter "All hosts · This machine · <machine>". From there: read, reply, approve, interrupt, stop. apps/native/src/ui/topology/federation.rs:112-120; route rules apps/native/src/topology/federation.rs:118-131. [0.171.0]
- The phone and TUI connected to one hub see the linked machines too. M/js/views/sessions.js:51-59, apps/tui/src/federation.rs
- An offline machine keeps its rows, greyed, "Unreachable".
- New sessions can be sent to another machine from New Agent: "This machine", a linked machine, or "Best fit", with a queue ("Queued on gpu-box as …"). Needs "Let this hub send dispatched work to it" on the link. topology/hosts.rs:1057, 1098, 1182-1199; federation.rs:478
- How you link: Settings, Remote, Linked machines, "Link a machine": a name, an address (wss://studio.example.ts.net), and a token FILE you put in the config folder yourself. The token is made on the other machine with `workspacer token create`. ui/topology/federation.rs:40-45, 444-483. This is a manual, power-user setup: no QR, no discovery. Do not call it one-click.
- [#70] Settings says why a link fails (refused token, untrusted certificate, nothing listening, name does not resolve) and shows "Connected · Workspacer {version}". ui/topology/federation.rs:328-334
- Limits: another machine's files, terminal, git review and attachments are not available from here ("Runs on the session's own machine: not available for a session on another machine"). topology/federation.rs:28. One hop only. Another machine's Juno is read-only here. Both ends should run the same release.
- Traffic between linked hubs is compressed and sends only changed fields. services/hub-rs/src/federation.rs:99-117. No measured ratio found: don't quote one.

## 4. Always-on

- Three ways to have agents outlive the window:
  1. "Keep running when closed" (Settings, General): closing minimizes instead of quitting. Off by default. apps/native/src/shell/navigation.rs:193, ui/shell/settings.rs:877-886, main.rs:618-622
  2. Background hub: `workspacer serve --detach`. No window at all. [#71]
  3. A server: `workspacer serve` under systemd, or Railway (below).
- Quit stops the app's agents; sessions read Paused and resume from their transcript. main.rs stop_backend_on_quit.
- Updates and crashes do NOT stop agents: each runs under a small helper (wks-shim) and the restarted app reconnects, pending Claude approval included. If nobody reconnects in 30 minutes the agent stops. .rivet/context/modules/agent-shim.md, services/claudemon/src/agent_shim.rs:41-50. [0.171.0]
- Idle sessions are paused to free memory after 30 minutes by default (Claude and Codex sessions) and resume on the next message. services/hub-rs/src/services/sessions/mod.rs:441
- Jobs survive a restart; one that came due while closed runs once at next start. [#68] ui/fleet/jobs.rs:20-21
- Server mode (`workspacer serve --server-mode`): when nothing runs and no client is attached, it pauses sessions, stops agent processes and goes silent, so a sleep-on-idle host can sleep. The next request wakes it; clients show "Waking remote host…". cli/mod.rs ServeArgs.server_mode, topology/idle_host.rs:683, M/js/bus.js:183
- A Railway recipe is in the repo (Dockerfile, volume, HTTPS). Agent CLIs run in your container on your sign-in. deploy/railway/README.md, railway.toml:11
  - Lost on sleep: background shells the agent started, warm prompt cache; a pending approval is asked again. A scheduled job keeps the host awake. [#70 fixed that hosts never actually slept]
  - Cost figures there ($15/month for ~8 h weekdays) are the author's estimates, labelled so. Avoid on the home page.
- Fly deployment is removed (#70). Do not mention Fly hosting.
- A Node: a machine that lends its agents to a central hub and has no jobs, links or phones of its own; needs two tokens and flags; same release on both. docs/node-relay.md [#70 for the guide]. Docs material, not home page.

## 5. CLI [#71]: needs PR #71, not in v0.171.0

- Commands: `run`, `ps`, `logs`, `send`, `wait`, `approve`, `deny`, `answer`, `stop`, `serve --detach`, `shutdown`, `link-app`. services/hub-rs/src/cli/mod.rs:67-150. Older: `status`, `token`, `jobs`, `fleet`, `plugin`, `install-cli`.
- `run [PROMPT]` flags: --name/-n, --cwd/-C, --worktree, --provider (default claude; also codex, antigravity, copilot, acp:ID), --model/-m, --effort, --profile, --permission-mode ask|accept-edits|plan|auto|full-access, --wait, --follow/-f, --timeout 90s|10m|2h, --no-start. cli/agents.rs:32-76. Codex and Copilot take only ask and full-access (:149).
- `run` starts a background hub if none is running; if the desktop app is open it uses the app's hub (agent shows in the app at once, and pauses when the app quits). agents.rs:511-536
- Exit codes: 0 done, 1 failed, 2 usage, 3 no hub, 4 needs you, 124 timed out. cli/target.rs:23-29
- An agent that needs approval waits; nothing is approved on a timer. docs/background-agents-cli.md "Approvals"; confirmed by tests/background_agents.rs:240-260
- `--worktree` fails rather than falling back to the main checkout. agents.rs:565-583
- `workspacer link-app` lists the background hub's agents in the desktop app under "background". cli/background.rs:408-477
- An agent can use it too: inside a session `run` makes a child session, under that session's own credential. agents.rs:528
- Limits: `ps` lists one hub (not linked machines). No attach; no images.

Exact output (stdout unless noted)
- `workspacer run "…"` stdout is only the 8-character id: `3f2a91c0`. stderr: `3f2a91c0  claude · {model} · ask` and ` · branch {branch}` with --worktree, then the worktree path. agents.rs:590-634; tests/background_agents.rs:212
- First run with no hub, stderr: `No hub is running; starting one in the background…`, `Background hub ready at {url}. \`workspacer shutdown\` stops it`. agents.rs:515-522
- `ps` columns: ID STATE NAME PROVIDER PERMISSIONS ACTIVE DIRECTORY, two spaces between, padded; states: starting, working, needs approval, needs answer, idle, paused, ended, failed (cli/watch.rs:65-75); sorted needs-you first, then working. Requests print under their row. Truthful example, generated with the code's own padding:
```
ID        STATE           NAME     PROVIDER  PERMISSIONS   ACTIVE  DIRECTORY
3f2a91c0  needs approval  ship     claude    ask           12s     ~/code/api
  Bash: make release
  workspacer approve 3f2a91c0   or   workspacer deny 3f2a91c0 REASON
77e01b4d  working         billing  codex     full-access   3s      ~/code/api
b81c5e2f  idle            login    claude    accept-edits  4m      ~/code/web
```
- Question under a row: `  {question}`, `    1. Red`, `    2. Blue`, `  workspacer answer 3f2a91c0 ANSWER`. agents.rs:356-407
- `approve ship` -> `Approved for 3f2a91c0: Bash: make release`. `deny ship not today` -> `Denied for 3f2a91c0: Bash: make release`. `answer poll 2` -> `Answered {id}`. `send x "…"` -> `Sent to {id}`. agents.rs:1173, 1205, 1259, 1023
- `wait login billing` -> one line each: `b81c5e2f  finished` | `needs you` | `failed` | `timed out`. agents.rs wait
- `run --wait` when blocked, stderr: `3f2a91c0 needs approval:` then the two request lines; exit 4. agents.rs:408-416
- `stop slow` -> `{id}  stopped`. `serve --detach` -> `Background hub started at {url} (pid N)`. `shutdown` -> `Background hub stopped`. background.rs:303-325, 377
- `logs`: your messages as `> hello`, replies plain, tool calls as `[Bash: cargo test]`. cli/transcript.rs:100-150

### Packaging: who actually has the `workspacer` command?
- macOS .dmg, Linux .tar.gz, AppImage, AUR: NO CLI. They hold `wks-native` + `wks-shim` only. apps/native/scripts/package-macos.sh:104-111, package-linux.sh:55-59, package-appimage.sh:103-104, packaging/aur/workspacer-bin/PKGBUILD. `wks-native` has no run/ps subcommands: apps/native/src/main.rs:20-66.
- AUR even declares provides=workspacer, but only links /usr/bin/wks-native.
- Windows installer: yes, but as `workspacer-rust.exe` in the install folder, not on PATH. apps/native/scripts/windows-payload.mjs:18, packaging/windows/README.txt. `workspacer-rust.exe install-cli` puts `workspacer.exe` in %LOCALAPPDATA%\workspacer\bin. cli/install.rs:38-60
- Server bundle `workspacer-server-<os>-<arch>`: yes, `workspacer` (same binary as workspacer-rust), plus claudemon and plugin examples. Then `./workspacer install-cli`. .github/workflows/release.yml "Bundle standalone server"
- Server bundles exist only for linux-x64, darwin-arm64, windows-x64. No CLI download for Intel Macs or Linux arm64 (the app has both). release.yml build matrix; v0.171.0 assets confirm.
- No PR changes this (checked #68-#72 packaging diffs: none touch it). A home page terminal needs a line like "The command ships in the server download", or a packaging fix first.

## 6. Terminal client: `wks-tui` (apps/tui)
- A keyboard-driven terminal client on the same hub: list, chat, approve, spawn, live terminals, splits, Ctrl-K palette. apps/tui/README.md, apps/tui/src
- NOT in any download. Only in CI tests and `make build-tui` from source. .github/workflows/release.yml has no wks-tui; ci.yml:198-236. Say "build it from source" or leave it out.

## 7. Privacy
- No telemetry: no analytics or crash-reporting dependency in any crate (searched Cargo.lock and sources). "Analytics" in the code is your own usage page, computed locally. services/hub-rs/src/services/usage/
- What the app contacts by itself: GitHub releases (update check, 8 s after launch then every 6 h; updates.rs:43, ui/shell/updater.rs:10, 43) and the npm registry (newest claude/codex version, every 6 h; launch/provider_cli.rs:1040, ui/launch/provider_cli.rs:15). User agent "Workspacer-Native", no id. No setting found to turn these off: do not say "no network calls".
- When you use them: GitHub / Azure DevOps (pull requests), Jira, Tailscale, plugin installs, Apple/Google/Mozilla push services (encrypted payload).
- The agent CLIs talk to their own vendors, with your account. Workspacer has no server and proxies nothing. "Your code never leaves your machine" is FALSE as phrased: the model provider sees what the agent sends.
- Logs stay local (logs/wks-native.log). apps/native/src/main.rs:219.
- Known gap: any local process can reach the engine's loopback API without a token (docs/remote-sharing-security.md §1). Avoid absolute security claims.

## 8. Numbers that hold
- v0.171.0 downloads (GitHub API, bytes/1e6): macOS arm64 33.3 MB, macOS x64 36.1, Windows 37.2, Linux x64 36.4 (.tar.gz) / 33.8 (AppImage), Linux arm64 34.5 / 32.0. Server linux-x64 42.4 MB. The Unreleased build will differ.
- Pairing code 1 use, 10 minutes; device 30 days from last use; 3 access levels; 10 failures a minute.
- Phone page ~102 KB gzipped of code, 2 files.
- 9 agent commands, 6 exit codes. "Needs you" pushes held 6 hours. Agents survive 30 minutes without the app after a crash.

## Top 10 things worth saying on a home page
1. Your phone shows the same list as your desktop: same order, words and menus. [#72]
2. Approve with the real diff or command in front of you, or say no with a note.
3. Your phone buzzes when an agent needs you, page closed. Your own hub sends it; no Workspacer server.
4. Scan one QR code. It works once, for ten minutes. Revoke any phone from Settings.
5. A phone starts at Triage: it can approve and reply, not start agents, and it can't message an agent that never asks. [#70]
6. Nothing is reachable until you turn sharing on, and then only over your own tailnet.
7. Several machines, one sidebar: link them and reply or approve across all of them.
8. `workspacer run "…"` and close the terminal. `ps`, `wait`, `approve` from any shell, no window. [#71]
9. Updating or crashing the app doesn't kill your agents.
10. Put the hub on a box that sleeps when idle and wakes when you open your phone. (Server mode) [#70 makes sleep work]
Plus one line: no account, no telemetry, no server of ours.

## Things the old page (landing/index.html) says that are now false
- "Triage (approve, answer, chat, interrupt)": Triage cannot answer questions, and cannot message agents that never ask [#70].
- "One QR code per access level": now one single-use code you create at a chosen level.
- "Quit, and everything it started is shut down with it" / "Quitting stops your agents": still true for a plain quit, but incomplete: updates and crashes don't stop them, and `serve --detach` agents are never the window's [#71].
- "The Mac build is Apple Silicon only… There is no Intel build": Intel .dmg ships since 0.171.0.
- "on macOS and Linux you install the new download yourself": in-app updates work on all three since 0.171.0.
- "`workspacer-rust serve`" and `wks-native --bus`: the public command is `workspacer serve`; `workspacer-rust` is only the Windows file name.
- "Or a terminal. wks-tui": never in a download; reads as if it ships.
- "It's for one person on their own machine": it now spans your linked machines and a hosted hub. "No accounts" still true.
- "There is no daemon to install": still true for the app, but there is now an optional background hub [#71].
- "1 binary": Linux and macOS packages hold two (wks-native, wks-shim); Windows three.
- "34 MB linux package": 36.4 MB .tar.gz in v0.171.0 (AppImage 33.8). Re-measure at release.
- Omits entirely: push notifications, linked machines, server mode, the CLI, the phone page's jobs, tickets, diffs.
