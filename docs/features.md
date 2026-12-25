# Workspacer — Feature Assessment

> Catalog of what the product does. Most rows were written on 2026-07-12
> against the Electron app (final release v0.170.0), which has since been
> deleted together with its `/app` web client, so rows about panes, the
> sidebar, the palette and settings describe that removed client. The standard client
> is the native app (`apps/native`); what it does is documented in
> [`apps/native/README.md`](../apps/native/README.md). Known differences: native
> New Agent starts Claude, Codex, Antigravity and configured ACP agents (Pi and
> Copilot are not offered), native lists linked
> machines' sessions but keeps their files, terminal and Review on their own
> machine, and it has no plugin, browser, library or board panes. Rows updated on 2026-11-14 say "native"
> where they describe it.

**Maturity legend**

- 🟢 **Solid** — complete, wired end-to-end, has test coverage.
- 🔵 **Working** — complete and wired; lighter or no automated tests.
- 🟡 **Partial** — usable but incomplete (gaps noted).
- 🟣 **Experimental / Parked** — built but not surfaced; kept as future substrate.
- ⚪ **Not built** — referenced/configured but no implementation.

## What Workspacer is

A local-first cockpit for running **many long-lived coding agents side by
side** — Claude Code, Codex, Antigravity, and GitHub Copilot. A native Rust/GPUI
app (`wks-native`) is the standard client and embeds the backend in its own
process; a Rust session engine (`claudemon`) owns the sessions/PTYs and runs
the per-provider managed adapters; a Rust control plane (`services/hub-rs`) is
an event bus + MCP facade that lets plugins, a Rust TUI, and remote/web/phone
clients all view and drive the same fleet. The Go hub and its `brain` provider
are retired. The Electron + React app and its `/app` web client have been
deleted.

---

## 1. Multi-agent workspace (core model)

| Feature | What it does | Maturity |
|---|---|---|
| Agent workspaces | Each agent = one long-lived claudemon session (by cwd) with its own tabs/panes; lives in the daemon independent of the UI | 🟢 Solid |
| Spawn agent | Pick cwd / supported backend (Claude, Codex, Antigravity, Copilot) / model / profile / permission mode / transport, plus resume-in-cwd and git-worktree isolation. Pi is refused because it has no MCP bridge for the required tools, and OpenCode because its adapter does not work with current OpenCode versions. | 🔵 Working |
| Worktree setup hooks | Fresh agent worktrees auto-symlink the source checkout's `node_modules`, then run the project's `projects[<dir>].worktreeSetup` commands in order (cwd = worktree; `$SOURCE`/`$WORKTREE` substituted + exported; `script:<name>` runs a project script; 5 min/command; first failure logged + skips the rest, spawn proceeds). Edited per project in Settings → Projects | 🔵 Working |
| Projects (folder groups) | A project is a named group of folders (e.g. api + web + infra), hub-owned in `project-groups.json` beside the per-folder registry. Native: project cards with sessions, an editor, a sidebar filter for the whole project (worktrees included). Desktop/TUI/mobile still show folders only. See `docs/features/projects.md` | 🔵 Working |
| Auto-adopt | Sessions spawned externally (MCP, another agent) appear as cards automatically | 🔵 Working |
| Juno (the assistant) | One session per hub that watches all the others: ask what finished, what is stuck or what needs you, have it start or pick up work and tell you when it is done, tidy the sidebar, or write jobs and skills. Its row is at the top of the Triage view (Settings → General → Sidebar view → Triage), and its name can be changed. Started from the native app; the phone page can chat with it once it runs. See [triage-view-and-lookout.md](triage-view-and-lookout.md) | 🔵 Working |
| Shared memory | Off by default (Settings → Providers → Shared memory; `agents.sharedMemory`). New Claude and Codex sessions outside a terminal save what they learn where the next one finds it, whichever provider it runs on, instead of in Claude's or Codex's own memory: notes about you, read in every project, and notes about a project. Settings lists the notes and deletes them. A note that looks like it holds a password or key is refused. Not yet run with a real Codex model | 🟡 Partial |
| Parent and child agents | An agent can start others (`spawn_agent`); they are nested under it, and it is woken when one finishes, needs an answer or is stopped | 🔵 Working |
| Respawn / terminate | Restart a stopped agent (re-points its Claude panes); kill an agent's session | 🔵 Working |
| Rename / reorder agents | Per-agent display name, sidebar ordering | 🔵 Working |
| Deterministic agent identity | Cards keyed by a stable id derived from the session, deduped on layout sync — prevents cross-client duplication | 🟢 Solid |

## 2. Agent interaction

| Feature | What it does | Maturity |
|---|---|---|
| Agent pane — terminal mode | Live PTY view of a terminal-transport Claude session | 🔵 Working |
| Agent pane — GUI mode | Rich conversation view: approve/deny, answer questions, inline diffs, work log, per-turn changed-files cards | 🔵 Working |
| Claude stream transport | Headless `--print` stream-json adapter (`claude_stream.rs`) behind `claude.transport` (shipped default `stream`); control-protocol approvals/questions/model/mode | 🔵 Working |
| Managed providers | Codex (`codex app-server`) and Copilot are supported. OpenCode (`opencode serve` + SSE) and Pi adapters exist in the engine but are not admitted through Workspacer spawn: the first does not work with current OpenCode versions, the second has no MCP bridge. | 🔵 Working |
| ACP agents | Any agent that speaks the Agent Client Protocol over stdio, listed under `acp.agents` in `config.yaml` (`id`, `name`, `command`, `args`, `env`; argv only, never a shell). Launched as `provider: "acp"` with `acpAgent`; one shared ACP client (`providers/acp/`) also drives Antigravity. Workspacer tools reach agents that advertise HTTP MCP servers. See [acp-agents.md](acp-agents.md) | 🟡 Partial |
| Codex Persistent mode | On models that offer the `persistent` effort, native and `/m` effort pickers show "∞ Persistent", and `/persistent` (any composer, the TUI included) toggles it, restoring the previous effort. Codex then keeps working toward the goal within the turn; native, TUI and `/m` show "Resting · next check in …" while it waits between checks. Gap: not yet exercised against a live Persistent-capable model; plan-mode turns use the plan preset's effort | 🟡 Partial |
| Codex stream transport | Spawn dialog offers `hybrid` (native Codex TUI + GUI, one thread) or `headless` (`transport:"stream"` — daemon-owned `thread/start`, GUI-only); restart preserves the transport | 🔵 Working |
| Shared context control | A compact Context popover accompanies the model control for supported providers. Claude keeps validated 200K/1M variants; fresh Codex sessions request 1M by default. Copilot and OpenCode are provider-managed. | 🔵 Working |
| Inspector rail | Files / Plan / Workflows / Subagents / Usage (5h / 7d / monthly rate windows) for the active session | 🔵 Working |
| Composer | Send messages with file attach (drag / paste / picker); streaming + cancel; model / effort / permission-mode pills | 🔵 Working |
| Live model & mode switching | Switch model and permission mode mid-session without a respawn (PTY-verified or control-protocol per transport) | 🔵 Working |
| Approvals & questions | One-key approve/deny (`y` / `x` while the card shows and nothing is being typed), AskUserQuestion answering with multi-select and "Decline & stop", persistent answered cards — on every provider (managed providers get `AskUserQuestion` via claudemon's per-session MCP shim) | 🔵 Working |
| Cross-provider handoff | `POST /sessions/:id/handoff` builds a brief in `~/.workspacer/handoffs/`; successor spawns pre-pointed at it | 🔵 Working |
| Subagent & workflow telemetry | Live phases, per-agent tokens/tools surfaced from the daemon's workflow watcher; dedicated watch panes | 🔵 Working |
| Claude profiles | Named profiles (model, config dir, extra args, MCP items) selectable at spawn | 🔵 Working |

## 3. Pane types

| Feature | What it does | Maturity |
|---|---|---|
| Terminal | xterm + PTY shell pane | 🔵 Working |
| Browser | Embedded webview with nav/bookmarks/app-mode + theme injection; backs plugin panes | 🔵 Working |
| Review / diff | Git status + unified diff viewer with file tree; opened from a Claude pane | 🔵 Working |
| Notes | **Per-agent markdown scratchpad** (write/split/preview) that persists with the session | 🔵 Working |
| Library | CRUD for reusable prompts / skills / agents | 🔵 Working |
| Analytics | Cost/token totals, by-project/by-model, recent sessions | 🔵 Working |
| Overview | Cross-agent stats + rate-limit card + recent/favourite dirs to spawn | 🔵 Working |
| Ask ("Ask the fleet") | Spawn a plain agent with the ambient Workspacer + enabled-plugin tool surface, with preset chips | 🔵 Working |
| Editor | CodeMirror plugin (default) or a configured terminal editor in a PTY (`editor.engine`; `editor.terminalCommand`, default `nvim`) | 🔵 Working |
| Agents / agent watch | Fleet monitor of a session's subagents; click-through watch panes for live subagents & workflow runs; pinnable inspector pane | 🔵 Working |
| Markdown preview | Read-only rendered markdown (`mdpreview`), opened from file links in chat | 🔵 Working |
| Plugins Manager | List/install/remove plugins with sidecar health | 🔵 Working |
| Plugin pane | Generic webview host for a plugin's own UI (this is how any tracker/devops/dashboard surface appears) | 🔵 Working |
| Settings | 16 sections (incl. theme maker, updates, Command Line install), all persisted | 🔵 Working |
| Bottom terminal panel | Toggleable drawer terminal | 🔵 Working |

## 4. Navigation & layout

| Feature | What it does | Maturity |
|---|---|---|
| Command palette | Fuzzy launcher for actions, apps, plugins, library | 🔵 Working |
| Keybindings | Direct combos + prefix chords (leader), remap capture, shortcut overlay, which-key hints | 🔵 Working |
| UI modes | `fleet` (every agent carded) / `focus` (this agent + anything blocked on you; the rest fold into one row) lenses via `config.ui.mode` — without remounting live panes | 🔵 Working |
| Fleet Deck | Cross-agent "radar" of live agent cards, a global altitude orthogonal to UI mode | 🔵 Working |
| Layout templates | Save/restore named agent+pane arrangements | 🔵 Working |
| Session save / restore | Auto-resume, crash-recovery picker, legacy migration | 🔵 Working |
| Themes | 18 built-in themes via `--wks-*` CSS tokens, plus a theme maker (`ui.customThemes`) | 🔵 Working |
| Custom app launcher | User-defined external app/site shortcuts | 🔵 Working |

## 5. Attention & notifications

| Feature | What it does | Maturity |
|---|---|---|
| Sidebar status | Expanded sidebar is a live activity feed: per-agent cards with provider-tinted status (waiting/working/done), last tool calls + assistant message, context-fill bar with context %, tokens/cost footer, inline Approve/Reply; finished agents collapse into EARLIER, resumable daemon sessions under RECENT; needs-you count badges the collapsed rail (rail tiles keep the per-agent status dot) | 🔵 Working |
| Triage Inbox | Top-level drawer of attention items (approve/answer/dismiss/snooze) fed by live session snapshots | 🔵 Working |
| Jump-to-next-attention | Ctrl/Cmd+J (or `g n`) opens the next session waiting on you; also in Ctrl+K | 🔵 Working |
| OS notifications | Fire on needs-approval / needs-input and (optionally) done; suppressed for the watched agent; taskbar flash | 🔵 Working |
| Notification config | `enabled` / `notifyDone` / `onlyWhenUnwatched` / `sound` | 🔵 Working |
| Mobile push | Background Web Push to the `/m` and `/m-next` PWAs on needs-approval / needs-input, landed, ended, a proposed ticket change (only to a device that may decide it) and (opt-in) still-running (hub `topology/push`, VAPID, needs HTTPS), also under a headless `workspacer serve`. Per-kind TTL/Urgency, retries with backoff, delivery history per device, re-subscription and stale-key replacement, per-device test; owner device list in native Settings → Remote → Phone notifications. Fixes in place, not yet verified on a real device | 🟡 Partial |
| Per-session budgets | Cost ceiling per session with a one-shot notification when crossed | 🔵 Working |
| Tray / overlay badge | — | ⚪ Not built |

## 6. Git / review

| Feature | What it does | Maturity |
|---|---|---|
| Git status / diff / numstat | Read paths, served by claudemon, rendered in the Review pane | 🔵 Working |
| Stage / unstage / commit / push | Mutating git ops from the Review pane. Push publishes the checked-out branch under its own name (`refs/heads/<b>:refs/heads/<b>`, never forced, never onto an upstream that names another branch such as `main`), to `branch.<b>.pushRemote`, `remote.pushDefault`, the upstream's remote, `origin` or the only remote, with `-u` (and "Now tracking <remote>/<b>") unless the upstream already names the branch; a detached HEAD is refused | 🔵 Working |
| Merge / `review_diff` next-action wiring | Review next-actions route into the Review pane; merge/conflict/no-upstream/push-rejection states surface as actionable Review errors | 🔵 Working |
| Create pull request | Native Review offers "Create pull request" for a branch with commits its base lacks (or "Open pull request #N" when one is open): a form with title and description drafted from the commits (`pr.draft`), "Write with AI" to have the hub's model write both (`generate: true`, with Undo), base (default branch unless changed) and draft. `pr.create` refuses a detached HEAD, the default branch and nothing-ahead before any push, publishes exactly the branch to its remote when the remote itself (`git ls-remote`, not a possibly stale `refs/remotes/...`) lacks the commits (`git push [-u] <remote> refs/heads/<b>:refs/heads/<b>`, never forced), opens it on GitHub or Azure DevOps as the user signed in to `gh` / `az`, returns an already-open one instead of a second (still pushing new commits, `pushError` if that fails), and links the selected session. The push and the remote check use only the credential helpers from the global and system git config (`gh auth setup-git`, Git Credential Manager), never the repository's own `.git/config` (a helper is a command), and none when the repository's own config (or a file it includes, or `config.worktree`) sets `http.*`, `url.*`, `remote.<name>.proxy`, `credential.*` other than helpers, `push.recurseSubmodules` or an include, any of which could route the credential elsewhere; the sign-in error then names the key. This includes a repository-local `credential.useHttpPath` (common for Azure DevOps): set it in the global config instead to keep the saved credential. Pushes never recurse into submodules (`--recurse-submodules=no`). They never prompt (`GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`, `core.askPass` cleared), refuse `ext::` URLs and ignore `remote.<name>.receivepack`/`uploadpack`; `git.push` does the same. Review sends the branch it proposed, and `pr.create` refuses if another one is checked out. Review re-asks for the branch's pull request when it opens or the window regains focus (at most every 30 s), so one merged in the browser shows as merged. Agents use the `create_pull_request` MCP tool. Operator scope only | 🟡 Partial (not yet exercised against live GitHub / Azure DevOps) |
| Pull request inbox and review | Native Pull requests page: pull requests waiting for the user's review and the user's own, across the projects' repositories (`pr.inbox`, read on open and on Refresh); a page for one linked to no session; and the user's review for the commit they read (`pr.submitReview`, owner only, sent once). "Review with an agent" starts an isolated Claude or Codex session in a worktree at the pull request's head, linked as its reviewer (`launch.spawn {reviewPullRequest}`). See [Pull requests](pull-requests.md) | 🟡 Partial (tested against stand-ins for the providers and local git remotes only) |
| Start work on a ticket | "Start work" on a Jira ticket in the native Tickets page opens the New session form filled in from it (name, brief, isolated worktree, the folder last used for that Jira project); the hub checks and attaches the ticket before the session starts (`launch.spawn {references}`). Agents read it with `get_ticket` and `search_tickets`. See [Jira tickets](tickets.md) | 🟡 Partial (UI and wire tests only so far) |
| Change Jira tickets | Comment on, move and create Jira tickets in the native Tickets page; Start work can move the ticket to in progress once the session runs. Only the hub's owner may (`tickets.comment`, `tickets.transition`, `tickets.create`); each change is sent once. See [Jira tickets](tickets.md#change-a-ticket) | 🟡 Partial (tested against a stand-in for Jira only) |
| Ticket updates to the agent | The hub tells an idle agent what others change on the Jira tickets attached to its session (comments, status, description), up to five a session. Tickets the agent attached itself start muted; mute and unmute (`sessions.setReferenceNotify`) are the hub owner's. See [Jira tickets](tickets.md#tell-the-agent-what-changes-on-a-ticket) | 🟡 Partial (tested against a stand-in for Jira only) |
| Agents propose ticket changes | An agent asks for a comment, a move or a new ticket (`propose_ticket_change`, `ticket_proposals`); nothing reaches Jira until the hub's owner approves the exact version shown, in the session or on the Tickets page, after editing it if they like (`tickets.approveProposal` and the other owner methods). A phone paired with Full control can approve and reject in `/m-next` once the owner turns on "Can approve ticket changes" for it (`remote.setTicketApprovals`, off by default). The agent is told the decision. Covers Workspacer's own tools only, not an agent's shell. See [Jira tickets](tickets.md#what-agents-can-do) | 🟡 Partial (tested against a stand-in for Jira only; native app and `/m-next`) |
| Isolated worktree launch | The native New session form's "Isolated worktree" switch (direct local launches into a git repository; remembered per project and hub) sends `launch.spawn {worktree:true}`; the session row shows the worktree folder, and the notice names its branch or why the agent runs in the project folder instead | 🟡 Partial (UI and wire tests only so far) |
| Turn checkpoints (native) | The engine snapshots a session's git work tree when each agent turn starts and ends, for every provider (refs under `refs/workspacer/checkpoints/`, bounded per session, and per repository to 500 turns and 30 days; they do not slow `git fetch` down; a plain branch push does not send them). Native shows a card, "N files changed +a −d", under the turn, opening its files and each file's diff; for providers without a rewind of their own it also offers "Restore files to before this turn" (preview, warning about later edits, a confirm that applies only what was previewed, Undo through a preview; files ignored before the turn are never shown as added or deleted). Bus `sessions.checkpoints`, `sessions.turnDiff`, `sessions.restoreCheckpoint`; config `sessions.checkpoints.*`. Engine, hub bus and native UI tests; not yet exercised against every live provider | 🟢 Solid |

## 7. Library, analytics & profiles

| Feature | What it does | Maturity |
|---|---|---|
| Library (prompts/skills/agents) | Create, edit, scope, and fire reusable items into sessions; variable templating | 🔵 Working |
| Quick-pick panel | Ctrl/Cmd+Shift+L library picker (leader l in the Vim preset; remappable per keymap preset) | 🔵 Working |
| Analytics history | SQLite per-session history (model, cost, tokens, tools, branch); summary + recent | 🔵 Working |

## 8. Remote & multi-client

| Feature | What it does | Maturity |
|---|---|---|
| Hub event bus | WebSocket pub/sub + RPC capability router; bus token auth | 🟢 Solid |
| Layout mirroring (tmux-style) | Hub-owned shared layout doc; desktop ⇄ web/phone mirror cards, tabs, active tab | 🔵 Working |
| Mobile PWA (`/m`) | Phone-first decision client, redesigned 2026-07: Needs You queue, full fleet list (needs-you → working → idle → stopped, same visibility rule as the desktop sidebar), per-agent chat with history (fetched over the bus under headless serve), spawn; installable PWA, the default QR target (push: see §5) | 🔵 Working |
| Terminal-mirror client (`/remote`) | Lightweight client: agent list, chat, approvals, live xterm terminal mirror | 🔵 Working |
| Headless server (`workspacer serve`) | One command runs the session engine, the Rust hub with its desktop services, and the loopback authenticated MCP facade used by spawned agents, in one process (parentwatch); prints the /m + /remote (plus bus + claudemon) URLs and pairing token (`--json` for machines); loopback by default, `--host` is the remote opt-in (plain HTTP off loopback needs `--tls-cert`/`--tls-key` or `--allow-insecure-remote`); `workspacer status` probes the control plane | 🔵 Working |
| Agents from the command line | `workspacer run`, `ps`, `logs`, `send`, `wait`, `approve`, `deny`, `answer`, `stop`: start and steer agents with no window, by short id or name, with `--wait`, `--json` and fixed exit codes. `run` starts a background hub when none runs (`serve --detach`, `shutdown`); `link-app` lists its agents in the desktop app; `--worktree` fails rather than fall back to the checkout; `--hub` reaches another machine; inside an agent the commands act as that session. See [background-agents-cli.md](background-agents-cli.md) | 🔵 Working |
| Headless spawn parity | The Rust hub's `launch.spawn` dispatches every backend like the Electron desktop did (managed providers via spawn-managed, codex stream transport, resume), with a drift guard against the desktop's param surface | 🔵 Working |
| Desktop app as a client | Native: `wks-native` without `--local` attaches to a running hub (`--bus`, `--token-file`). Electron (deprecated): adopt-don't-kill, the app attaches to a healthy already-running `workspacer serve` on the same machine instead of spawning daemons; "Connect to Server…" (palette / Remote Control dialog) points the whole app at a remote server, disconnect relaunches local | 🔵 Working |
| Capability-scoped tokens | `workspacer token create --scope view` / `triage` / `operator` (+ `list` / `revoke`), enforced at the hub's single dispatch path; scoped tokens fail closed on unknown methods; hot-reloaded from `tokens.json`; the commands use the running hub's store, or say when they cannot tell; the legacy remote-token stays implicit operator | 🟢 Solid |
| Pairing links and device sessions | Single-use, ten-minute pairing codes in the link fragment (`/m-next/#pair=`), Settings → Remote or `workspacer token pair`; redeemed at `/auth/pair` for a hashed, 30-day sliding device session in an HttpOnly `SameSite=Strict` cookie; same-origin check (scheme included) on the bus; per-client failure limit; `serve` prints `#pair=` links, never the host token in a URL; listed and revocable per device; triage by default, and a Triage device can message agents that run without asking for permission only if the owner allows it when pairing; old `?token=` links redirected and accepted with a warning unless `remote.legacyTokenLinks: reject` | 🔵 Working |
| TLS for `workspacer serve` | `--tls-cert`/`--tls-key` (or `remote.tlsCert`/`tlsKey`) serve HTTPS/WSS, plain HTTP kept for this machine; plain HTTP off loopback and the tailnet refused (by `serve` and `wks-hub`) without `--allow-insecure-remote` | 🔵 Working |
| Remote sharing | Runtime toggle (Start sharing) or `WORKSPACER_REMOTE_SHARE`; binds off-loopback with a bearer token; QR share dialog | 🔵 Working |
| Tailscale HTTPS | One-tap `tailscale serve` fronting the hub at `https://<node>.ts.net` (secure context for the PWA + push) | 🔵 Working |
| Terminal share / PTY mirror | Lease-gated PTY byte streaming to remote viewers | 🔵 Working |
| Cross-client de-duplication | One card per session across all clients (deterministic ids + dedupe) | 🟢 Solid |

## 9. Plugins & extensibility (hub)

| Feature | What it does | Maturity |
|---|---|---|
| Optional launch integrations | Per-session trusted-sidecar launch preparation for local desktop Claude/Codex, retained on resume; install-on-demand Headroom example with external proxy. [Setup and limits](launch-integrations.md) | 🔵 Working |
| Plugin manifest + loader | `plugin.json` schema (server, panes, hotkeys, capabilities); validated dir scan | 🟢 Solid |
| Plugin manager | Start/stop sidecars, lifecycle events, atomic install/remove | 🟢 Solid |
| Plugin installer | Install from GitHub URL / tarball, zip-slip-guarded, runs build step | 🟢 Solid |
| Process supervisor | Health-polled sidecars with SIGTERM→SIGKILL stop and restart backoff | 🟢 Solid |
| Plugin theming | `--wks-*` CSS token injection into plugin webviews | 🔵 Working |
| Example: rules-engine | Event→action interpreter (notify/sendMessage/command/emit/webhook) with a web editor | 🔵 Working |
| Example: rivet-bridge | Bridges `rivet` MCP tools onto the bus (recon/witness/schema); needs external `rivet` binary | 🔵 Working |
| Example: agent-dashboard | Bus-native agent grid webview | 🔵 Working |
| Example: clock-plugin | Minimal demo webview | 🔵 Working |

## 9b. Hub federation (hub-of-hubs)

| Feature | Notes | Status |
|---|---|---|
| Federation links | peers.json (0600) → outbound busclient per peer; curated forward list (`sessions.*`, `agent.dispatch.*`, `workflow.*`, `hosts.*`, `queue.*`); Envelope.Hub stamp; one hop; hub.peer.* lifecycle | 🔵 Working |
| Peer editor | `federation.peerConfig` / `federation.addPeer` / `federation.removePeer`, the server owner's own connection only (scoped operators, peer links, plugins and relayed callers refused). Rows name a `tokenFile` inside the config folder instead of holding the token; the file is written atomically at 0600 and the running links change without a restart (a failed reload says "restart to apply"). Each link shows why it is not connected, or the release the other hub runs. URLs are ws/wss/http/https only. Native: Settings → Remote → Linked machines | 🔵 Working |
| Qualified calls | `hub:<peer>/<method>` — tier check on bare method, plugins refused, 25s budget, peer-side confinement | 🔵 Working |
| Client coverage | Native: linked machines' sessions in the sidebar with a machine label and an All hosts / This machine / per-machine filter, greyed "Unreachable" while the link is down; conversation, reply, approve/deny, interrupt and stop go to `hub:<peer>/…` with the peer's own id (a peer's conversation is polled for what changed since the last read every 2s while busy, every 15s while idle, not while unreachable, and read whole when its turn ends). Its files, terminal, Review, editor, attachments, archive and handoff are off with a tooltip. /m PWA (incl. cross-machine push) and wks-tui also merge fleets; /remote deliberately local-only. (Desktop and web /app were removed.) | 🔵 Working |
| Security | Remote sessions do not imply local filesystem ownership; authenticated peer identity and host-side provenance gates remain the link boundary | 🔵 Working |
| Known limits | Headless-brain-only peers invisible to desktop/TUI (sparse rows); desktop remote chat renders snapshot window only; no nested federation; a peer's remote worker nodes (e.g. Fly nodes) do not forward and are silently invisible, connect via remote-client mode to see them | 🔵 Working |

## 10. MCP facade ("Ask the fleet" backend)

| Feature | What it does | Maturity |
|---|---|---|
| MCP server | `/mcp` (Streamable HTTP) + `/sse`, exposing the fleet to ephemeral `claude -p` MCP clients | 🟢 Solid |
| MCP tools (~50 core) | Supported spawned agents receive the full driving set plus enabled-plugin tools. View/triage/operator scopes remain for manual and remote pairing credentials, not as spawn-time agent grants. | 🟢 Solid |
| Agent tool surface | Supported agents automatically receive the full Workspacer surface plus every enabled plugin tool. Per-session tokens provide identity and lifecycle revocation, not grants. Legacy `toolScope`, plugin-selection, profile-grant, and yolo-grant fields are inert. Pi is unsupported because it has no MCP bridge. | 🟢 Solid |
| Plugin-contributed tools | Manifest `tools` (bound to the plugin's own-namespace `provides`) → hub-local `plugins.tools` → facade polling → every supported agent while enabled. Server catalogs refresh; MCP clients caching `tools/list` may need reconnect/refresh because no list-changed notification is emitted. | 🟢 Solid |
| Per-method capability tokens | Enforced: view/triage/operator grant sets at the router's dispatch seam (see §8); the facade's own inbound tiers derive from the same allowlists | 🟢 Solid |

## 11. Terminal client — `wks-tui` (Rust)

| Feature | What it does | Maturity |
|---|---|---|
| Dashboard + chat | Agent list, transcript & live-terminal views, per-agent tabs | 🔵 Working |
| Spawn / approve / answer / signal | Full agent control from the terminal | 🔵 Working |
| Command palette, vim nav | Ctrl-K fuzzy palette; leader + which-key, Ctrl-w splits, harpoon pins, `/` filter, `:` cmdline, vim counts | 🔵 Working |
| Daemon bootstrap | Auto-spawns claudemon if not running | 🔵 Working |
| Git review pane | ❌ Removed. It spoke to claudemon `/git/*`, and those routes moved to the desktop host in `37320188`; a live daemon answered 404. The pane, its `R` / `<leader>g` / `:review` bindings and its client methods were deleted rather than rewired — git review is desktop-only. | ⚪ Not built |
| Tests | Behavioral unit coverage for navigation, approval/question handling, direct mode, bus mode, and reconnect behavior | 🟢 Solid |

## 12. Substrate — `claudemon` daemon (Rust)

| Feature | What it does | Maturity |
|---|---|---|
| Hook intake | Terminal-mode Claude only: receives its hook events; deferred-hook approval gate. Normal sessions use no hooks | 🟢 Solid |
| Managed provider adapters | Supported `claude_stream` / `codex` / `copilot` adapters use shared state updates; OpenCode and Pi remain daemon substrate, not supported Workspacer spawns | 🟢 Solid |
| AskUserQuestion shim | `POST /mcp/ask/:session_id` parks a supported managed session in Question until `/answer`; Codex/Copilot mount it through their MCP integrations | 🔵 Working |
| Codex restart durability + resume | Session→thread sidecar under `~/.workspacer/codex-threads`; a restarted daemon lazily replays the thread's rollout into the conversation, and spawn-managed resume rejoins via `thread/resume` | 🔵 Working |
| Session state machine | In-memory per-session mode/state, broadcast over SSE | 🟢 Solid |
| Session/PTY APIs | input/output/stream/message/approve/answer/decide/gate/resize/spawn | 🟢 Solid |
| Transcript + conversation tailer | Parse JSONL, stream deltas with sequence-join | 🟢 Solid |
| Git API | status/diff/numstat/stage/unstage/commit/push | 🔵 Working |
| Signal delivery | SIGINT (Ctrl-C, structural turn-interrupt on managed drivers), **and real SIGTERM/SIGKILL** to sessions | 🟢 Solid |
| Model pricing | Built-in per-model rates (Claude + OpenAI) price every session's cost readout; edit/extend via `~/.workspacer/model-rates.json` (`{"<model-prefix>": {"input": $/M, "output": $/M, "cached_input": $/M}}`, longest prefix wins, hot-reloaded) | 🔵 Working |
| Wrapper protocol | External-process PTY mirroring over WebSocket | 🔵 Working |
| `claudemon watch` TUI | Built-in dashboard + chat TUI | 🔵 Working |
| `claudemon init` | Deprecated. Merges hooks into `~/.claude/settings.json` for a standalone daemon; `--remove` takes them out. Workspacer passes hooks per terminal launch instead | 🔵 Working |
| Summarizer | One-shot Haiku summary endpoint | 🔵 Working |

## 13. Platform, packaging & ops

| Feature | What it does | Maturity |
|---|---|---|
| Backend ownership | Native runs the hub, MCP facade and claudemon engine in its own process (`--local`); one app per data folder, a second launch raises the first window. Electron (deprecated) spawned claudemon + hub as children with auto-restart | 🔵 Working |
| Packaging | Native: Windows x64 NSIS installer (signed only on tagged releases when signing is configured), macOS `.dmg` for Apple Silicon and Intel (ad-hoc signed; Developer ID signed and notarized on stable tags once the Apple secrets are configured), Linux `.tar.gz` for x64 and arm64 with a per-user installer, an AppImage per arch built from the same archive, and the AUR package `workspacer-bin` for stable releases once its publishing key is configured (no deb). Version from the root `VERSION` file. The Electron app has been deleted; v0.170.0 was its last release | 🔵 Working |
| Updates | Native checks the build's channel (stable or nightly). In-app install on Windows (installer signature checked on signed builds), and on macOS and Linux for an `install.sh` archive, an AppImage or a writable `.app` (SHA-256 required, swapped on quit, rollback to the kept version); package-manager copies show their update command, others Download the platform's package | 🟡 Partial |
| Host chores | Keep-warm (`claude.keepWarm`) and worktree artifact cleanup (`agents.artifactCleanup`) run in every Rust backend that owns its engine (native `--local`, `workspacer serve`) | 🔵 Working |
| Bundled `workspacer` CLI | The command-line client and headless-server launcher ship in the app; "Install workspacer Command" (palette / Settings → Command Line) puts it on PATH | 🔵 Working |
| Standalone server bundle | Releases include `workspacer-server-<os>-<arch>.tar.gz` (zip on Windows): the Rust backend executable (`workspacer` / `workspacer-rust`), `claudemon`, example plugins + the web build (served at `/app`) + README — extract, `./workspacer serve` | 🔵 Working |
| GPU escape hatch | `WORKSPACER_DISABLE_GPU` for broken Wayland GPU rendering | 🔵 Working |
| Font discovery | Nerd Font scan + custom protocol serving | 🔵 Working |
| Chrome UA spoofing | Strips Electron UA for webviews | 🔵 Working |
| Chrome cookie import | Windows (CDP + direct); macOS/Linux not implemented | 🟡 Partial |
| Toolchains | cargo for everything that ships; mise pins Node 22 (repo scripts, Windows packaging, the web client) and Go 1.25 (optional historical reference tooling only) | 🔵 Working |

---

## Parked / experimental (built, not surfaced)

Decision: the active product is **per-agent workspaces plus the
snapshot-derived Triage Inbox**. The older persisted `/items` inbox is not a
user-facing direction and has no live UI/API consumer. Revive this stack only if
snapshots cannot satisfy a concrete requirement such as durable cross-device
inbox history or supervisor-authored review actions.

| Feature | Notes | Maturity |
|---|---|---|
| Classifier (Stuck/Error/Done + idle) | Internal experimental reference; the shipped Triage Inbox uses renderer snapshot heuristics instead | 🟣 Parked |
| `/items` inbox API + SQLite items store | Internal experimental v2 inbox store; no live consumer | 🟣 Parked |
| SQLite `pending_decisions` / `asks` / `events_fts` | Internal migration/schema leftovers from the v2 inbox direction | 🟣 Parked |
| Terminal emulator (`emulator.rs`) | vt100 emulator with device-query replies; not wired into the output path | 🟣 Parked |

## Known gaps / not built

- Tray icon / taskbar overlay badge.
- macOS/Linux Chrome cookie import.
- Crash-recovery journal (only a `before-quit` save signal today).
- Browser-pane hibernation is renderer-only (no main-process enforcement).

---

## Overall assessment

The **substrate is strong**: the Rust hub (bus, RPC, plugins, MCP facade,
desktop services) and the Rust claudemon (hooks, sessions, PTY, transcripts, git) are
complete and well-tested. The **Electron desktop app was feature-rich and
cohesive** — ~30 working UI surfaces — and its renderer lives on as the web
client; the native app that replaced it covers the core workflows but not
every one of those surfaces. Recent hardening closed the biggest production risks: daemon
auto-restart, real terminate/kill signals, the cross-client agent-duplication
fix, and — with capability-scoped tokens now enforced at the bus — the last
authorization gap. The app also stands on its own without a desktop: the
`workspacer serve` CLI runs the whole control plane headless, and the native
app can attach to it as a client instead of owning its own backend.

The main *product* ambiguity is resolved: the app is a **per-agent workspace**,
not the abandoned v2 "inbox of decisions" — the leftover classifier/items stack
is now clearly parked as internal experimental substrate with a specific revival
trigger. Remaining work is breadth and platform polish, not core soundness.
