# wks-tui

A terminal client for [workspacer](../README.md). It monitors every live Claude
agent and drives it from a terminal with no Electron window open.

By default it's a client of the **hub** alone: the agent list, the chats, the
status lines, the live terminals and everything it drives (message / approve /
answer / signal / spawn / rename) go through it, as in the desktop app and on the
phone, so every client shows the same. It never needs claudemon's own address.
With no hub running on this machine it starts one.

Pass `--direct` to bypass the bus and talk to **claudemon**'s REST + SSE API
directly (the original standalone path) — useful when the hub binary isn't built
or you want one fewer process. `--claudemon-url` without a hub's address does the
same. The TUI also falls back to this by itself if no address was given and no hub
could be reached or started here.

The TUI is a working bus client for monitoring, control, spawning, raw PTY
terminal views, tabs/splits, library insertion, notes, and attention
handling. It is still intentionally narrower than the desktop app around
analytics and rich browser/editor workflows. See
[`docs/features.md`](../../docs/features.md) for the repo-wide maturity catalog.

## What it does today

- **Command palette** — `Ctrl-K` opens a fuzzy launcher over several sources:
  start a new agent, open a terminal, run any `:` **command** (`vsplit`, `pin`,
  `changes`, …), jump to any running agent (findable by its **cwd**, not just its
  name), or insert a **library** item into the focused agent. Type to filter
  (matches label + hint), `↑`/`↓` to move, `enter` to run.
- **Library** — reusable prompts / skills / agents loaded from
  `~/.config/workspacer/library/*.md`, `~/.claude/skills/*/SKILL.md`, and
  `~/.claude/agents/*.md`. From the palette each item offers **Run in new
  agent** (spawn an agent — pick cwd/profile — seeded with the prompt once it's
  ready) or **Insert** (paste it into the focused agent). Both use bracketed
  paste so multi-line prompts stay intact and aren't auto-submitted.
- **Dashboard** — a pinned row at the top of the sidebar showing mission-control
  overview: agent count, how many need you / working / idle, total cost, and a
  compact roster. The TUI is a dashboard over **every** Claude claudemon sees,
  not just ones launched here.
- **Tabs per agent** — open an agent and it has a tab bar. The first tab is the
  Claude session; `T` opens a **terminal tab** (a real shell, spawned via
  claudemon, so it also shows in the system-wide list). `[` / `]` switch tabs,
  `w` closes one.
- **Splits (windows)** — tile several agents at once with vim's `Ctrl-w` prefix:
  `Ctrl-w v` splits the content into columns, `Ctrl-w s` into rows (each split
  brings the next agent into view). `Ctrl-w w` / `Ctrl-w h`/`l` move focus,
  `Ctrl-w o` keeps only the focused pane, `Ctrl-w q`/`c` closes it. The **focused**
  pane is fully interactive (attach, transcript, tabs, approve); the others show
  that agent's **live terminal read-only** (a waiting agent gets an amber border
  so it still draws your eye). Capped at 4 tiles. The `Ctrl-w` menu also appears
  in the which-key popup.
- **Terminal path** — by default the chat view renders the agent's **raw PTY**
  (vt100), exactly like the Electron pane's terminal toggle: you see Claude's
  real terminal, live. Press `i`/`enter` to **attach** (your keystrokes go
  straight to Claude — numbers, `y`/`n`, Esc, arrows, Ctrl-C), `Ctrl-]` to
  detach. `t` toggles to the parsed transcript ("GUI path") with approve/answer
  buttons. The pane resizes claudemon's PTY so Claude reflows to fit. Terminals
  are kept **warm in the background** — leave an agent and come back and it's
  already up to date, no blank re-attach. Sessions claudemon only *observes*
  (started outside the TUI — there's no PTY to stream) automatically show their
  **transcript** instead, so the TUI works as a dashboard over every Claude
  running on the machine, not just ones you launched here.
- **Spawn agents** — `c` opens a modal to pick a working directory and a Claude
  profile; spawns a fresh session via claudemon. Model and skip-permissions ride
  along in the profile's args, as in the desktop app.
- **Leader menu (which-key)** — press the leader (`space` by default; set
  `"leader"` in `tui.json`) to pop a menu of the next keys and what they do:
  `p` palette, `a` new agent, `t` terminal, `n` notes, `r` rename,
  `m` jump-to-attention, `S` respawn, `?` help, `q` quit. Bindings are multi-key
  sequences — remap them in `tui.json` with whitespace-separated chords (e.g.
  `"<leader> x": "quit"`). `esc` cancels a half-typed sequence.
- **Vim counts** — prefix a motion with a number: `3j` / `3k` move three rows,
  `5G` jumps to agent 5, and a count multiplies transcript scroll. Digits become
  a count only when no question is pending (otherwise `1`-`9` still answer it);
  the pending count shows in the footer.
- **Command line (`:`)** — vim's ex line for verbs that don't need a key:
  `:q` quit, `:vsplit`/`:split`/`:only`/`:close` windows, `:spawn` / `:term`,
  `:notes` / `:pin`, `:rename <name>`, `:filter <query>`,
  `:ls` (dashboard), `:help`. `enter` runs, `esc` cancels.
- **Search in chats (`<leader>/`)** — find what was said in any chat, those of
  stopped sessions and of linked machines too. The best matches come first;
  `enter` opens the chat at the message. It says which machines were not
  searched. Also `:search` / `:grep`.
- **Filter the sidebar** — `/` opens a live fuzzy filter (subsequence match over
  name / cwd / state). Type to narrow the list as you go; `enter` keeps the
  filter and returns to `j`/`k` navigation, `esc` clears it. The filter is just a
  view — the open agent, splits, pins and fleet totals all still see the full set.
- **Harpoon (pinned agents) + jumps** — pin the agents you're juggling and
  teleport between them. `<leader>h` pins/unpins the current agent (a `⚓N` badge
  shows its slot in the sidebar); `<leader>1`…`<leader>9` jump straight to a
  pinned slot. `Ctrl-^` toggles to the **alternate** agent (the one you were just
  on), and `Ctrl-o` / `<leader>o` step **back** through your jump history with
  `<leader>i` forward. Pins are **persisted by cwd** (`tui-pins.json`), so they
  survive a restart — each pin re-resolves to whatever agent is live in that
  directory (same stable identity as names/notes).
- **Agent sidebar** — every live session in a stable order (rows stay put across
  polls; new sessions append at the end), with state badge, model, context % and
  cost. Stopped sessions you never saw alive this run are hidden by default —
  claudemon replays up to 100 prior sessions as `stopped` on restart, and that
  history would otherwise flood the list. Ones that stop *while you're watching*
  stay (so you can respawn them); `<leader>x` toggles the full history on/off and
  the title shows how many are hidden (`agents (3 · +12 stopped)`). On a hub
  with the shared sidebar (`sessionOpen`), stopped sessions still on it are
  always shown: **paused** when their app closed under them, **stopped** when
  they were ended on purpose. When the hub says the sidebar has too many ended
  sessions, the footer shows a one-line notice; `<leader>C` opens a chooser
  (`a` hide all ended, `o` hide ended older than a day, `n` not now), and
  `<leader>u` undoes a cleanup for a few seconds. Hidden sessions are archived
  on every device and stay in History. While chats cannot be saved, the footer
  says why; `<leader>k` hides that. TUI-spawned
  **shell tabs** are also kept out of the sidebar (and the dashboard / pickers) —
  they live inside their agent's tab bar, not as standalone rows. These prefer
  Claude's
  authoritative **statusLine** (streamed live from claudemon — same numbers
  Claude shows itself), falling back to transcript-derived usage when it hasn't
  arrived yet. The Dashboard also shows 5h/7d rate-limit windows when Claude
  reports them (Pro/Max).
- **Chat view** — the selected agent's parsed conversation (from claudemon's
  `/conversation`), live as it streams: text, tool calls **with their output**
  (a dimmed `↳` snippet, red on error), and inline diffs' summaries. Long runs of
  consecutive tool calls (e.g. during a workflow) collapse into one compact
  `N tool calls · …` line.
- **Changes pane** — `C` docks a pane listing the files the agent changed,
  grouped by turn: `A`dded, `M`odified, `D`eleted, `R`enamed (`old → new`), or
  `·` where nobody said. It knows every provider's edit tools, and a failed edit
  does not count. `~` marks a file that no tool named but that changed during
  the turn, which is how the changes of shell commands are found; `~*` that
  other agents work in its folder too. `+`/`−` line counts are there where the
  edit itself gives them. Where commands could not be checked (no git folder,
  say), one line says so. This is the agent's account of its own work, which is
  a *different* question from what the work tree looks like now: a file the
  agent edited and then reverted shows up here. With an engine too old to say
  which files changed, the pane reads the edit calls it knows.
- **Docked panes** — the changes (`C`) pane docks beside the conversation instead
  of covering it. The focused pane has the bright border and owns the keys;
  `Ctrl-w` moves focus between it and the chat, and `esc` closes it. From the
  chat, `Ctrl-w l` steps into the dock as the last stop in the pane cycle.
- **Runs overlay** — `W` shows the work an agent spawned: workflow runs with
  their phases and per-agent progress, plain Agent-tool subagents, and the
  agent's own plan. Read from Claude Code's on-disk artifacts and refreshed on a
  tick, so a live run advances while you watch. `r` re-reads now, `esc` closes.
  A live run shows its name and agents; phase groupings appear once the run
  writes its final state file.
- **Plan** — the agent's checklist (`TodoWrite` / `update_plan`) rides the
  conversation feed, so it needs no fetch. The details pane shows the whole
  checklist with the in-flight step highlighted in its present tense, and the
  composer's bottom border always shows that one step plus a done/total count.
- **Git review** — desktop-only. The terminal client has no review pane; use the
  desktop app (or your own git tooling) for staging, diffing, and committing.
- **Approvals** — `y` / `n` / `a` to approve, deny, or always-approve a pending
  permission prompt; `d` denies with a note the agent reads. A waiting plan is
  shown whole in its transcript (`t`, then `j` / `k`), and `n` asks what to
  change before it keeps the agent planning.
- **Questions** — `1`–`9` to pick an `AskUserQuestion` option, or type a free
  answer.
- **Messaging** — send a prompt to an agent that's at an input prompt. The box
  grows with the message; edit anywhere in it, paste into it, and add lines with
  `Alt+Enter` or `Ctrl-J`.
- **Signals** — `x` interrupt (SIGINT), `X` stop (SIGTERM).
- **Needs you** — counts approvals and questions; an agent that finished its turn
  is idle. An agent started by another is listed under it.
- **Rename / respawn** — `e` renames an agent. The hub keeps the name and every
  client shows it; with `--direct` the name is for the directory, persisted to
  `~/.config/workspacer/tui-names.json`. `S` resumes a stopped
  agent, on its own provider and in its working directory.
- **Notes** — `N` opens a per-project markdown scratchpad (`i` to edit, `esc` to
  save), persisted per cwd to `~/.config/workspacer/tui-notes.json`.
- **Reconnect** — survives claudemon restarting; the header shows connection state.

## Keys (vim-first)

**Sidebar** (row 0 is the Dashboard, then agents)

| Key | Action |
|-----|--------|
| `j` / `k` | move down / up |
| `g` / `G` | first (Dashboard) / last |
| `enter` / `l` | open the selected agent (its tabs) |
| `c` | new agent (spawn modal) |
| `Ctrl-K` | command palette (works anywhere) |
| `m` | jump to the next agent needing attention |
| `y` / `n` / `a` | approve / deny / always (if it has a pending approval) |
| `d` | deny with a note (`n` on a waiting plan) |
| `1`–`9` | answer a pending question |
| `e` | rename |
| `S` | resume a stopped agent, on its own provider |
| `Q` | send the messages that are held back |
| `W` | open the runs overlay — workflow runs, subagents + plan |
| `C` | dock the changes pane — files the agent changed |
| `N` | open the notes scratchpad |
| `r` | refresh |
| `q` | quit |

**Agent view — tabs**

| Key | Action |
|-----|--------|
| `[` / `]` (or Shift-Tab/Tab) | previous / next tab |
| `T` | new terminal tab (shell in the agent's cwd) |
| `w` | close the active tab (closing the Claude tab leaves the agent) |

**Agent view — terminal path (default)**

| Key | Action |
|-----|--------|
| `i` / `enter` | attach — keystrokes go to the terminal |
| `Ctrl-]` | detach (back to navigation) |
| `t` | toggle to the transcript (GUI) view (Claude tabs only) |
| `x` / `X` | interrupt (SIGINT) / stop (SIGTERM) |
| `c` | new agent · `esc`/`h` back · `q` quit |

While **attached**, every key (incl. Esc, arrows, Ctrl-C) goes to the agent;
only `Ctrl-]` is intercepted.

**Chat — transcript path (`t`)**

| Key | Action |
|-----|--------|
| `t` | toggle back to the terminal |
| `i` | insert mode (compose a message / answer) · `esc` back to normal · `enter` send |
| `j` / `k` | scroll the transcript |
| `y` / `n` / `a` | approve / deny / always |
| `d` | deny with a note (`n` on a waiting plan) |
| `1`–`9` | answer a pending question |
| `x` / `X` | interrupt / stop |
| `esc`/`h` back · `q` quit |

**Composer** (insert mode)

| Key | Action |
|-----|--------|
| `enter` | send |
| `Alt+Enter` / `Ctrl-J` | new line (also `Shift+Enter`, in a terminal that tells it from `enter`) |
| arrows | move; `↑` / `↓` go by the rows you see |
| `Ctrl`/`Alt` + `←` / `→`, `Alt-b` / `Alt-f` | move by word |
| `Home` / `End`, `Ctrl-A` / `Ctrl-E` | start / end of the line (`Ctrl+Home` / `Ctrl+End`: of the message) |
| `Backspace` / `Delete` | delete a letter; with `Ctrl` or `Alt` a word |
| `Ctrl-W` / `Ctrl-U` | delete the word / the line before the cursor |
| `Ctrl-K` | command palette |
| `esc` | back to normal; the text stays |

Pasted text goes in at the cursor with its line breaks and is never sent or run
as keys, in every text field. Pasting in a transcript outside insert mode opens
the composer. In an attached terminal it reaches the program as a paste. A
console on Windows may hand a paste over as typed keys instead.

**Spawn modal** (`c`)

| Key | Action |
|-----|--------|
| (type) | edit the working directory |
| `tab` | complete the path (longest common prefix; lists candidates when ambiguous) |
| `↑` / `↓` | cycle the Claude profile |
| `ctrl-u` | clear the folder |
| `ctrl-t` | run it in a git worktree of its own: a new branch in a folder apart, so it does not touch your checkout. The hub makes it, so not with `--direct`; a launch it cannot make one for is refused |
| `enter` | spawn |
| `esc` | cancel |

## Configuration

Optional, read from `~/.config/workspacer/tui.json` (the same config dir the
desktop app and Claude profiles use). Everything has a sane default; a missing
or malformed file is ignored (with a warning) rather than blocking startup. Open
the in-app help overlay with `?` to see the active bindings and theme list.

```json
{
  "theme": "nord",
  "colors": { "accent": "#88c0d0", "warn": "yellow" },
  "transport": "stream",
  "alerts": "desktop",
  "keys": {
    "list":             { "x": "quit", "q": "none" },
    "agent_transcript": { "ctrl+r": "refresh" },
    "global":           { "f1": "help" }
  }
}
```

**Theme** — `theme` picks a built-in preset (`default`, `nord`, `gruvbox`,
`ansi`); `ansi` uses your terminal's own 16-color palette. `colors` overrides
individual roles (`accent`, `ok`, `warn`, `bad`, `dim`, `fg`, `selection_bg`) on
top of the preset. A color is `#rrggbb`, a bare `rrggbb`, an ANSI name (`cyan`,
`darkgray`…), or a 256-color index.

**Transport** — `transport` picks how Claude sessions *you spawn from here* run:
`stream` (default) is claudemon's headless stream-json adapter, the same thing
the desktop defaults to; `pty` runs the classic terminal TUI. It only ever
applies to new sessions — an existing one keeps whatever transport it already
has, including when you resume a stopped one, since a running process's
transport can't be reinterpreted after the fact.

A stream session has no PTY, so its chat view is transcript-only and the
terminal toggle reports "headless session — no terminal". Set `"pty"` if you
want the terminal view for sessions you start from the TUI.

**Alerts** — when a session needs an approval or an answer, fails, hits a usage
limit or finishes, the header says so and the terminal's bell rings. While the
terminal is not in front of you it is also asked for a desktop notification.
The chat you are looking at stays quiet, and so do agents that report to another
agent, unless they need you (with `--direct` nothing says who started an agent,
so all of them ring). `alerts` is `desktop` (default), `bell` for the bell
alone, or `off`.

Desktop notifications use OSC 9, which Ghostty, kitty, WezTerm, foot and iTerm2
know. Others, such as Alacritty, only get the bell, which many window managers
show as an urgent window. In tmux, turn on `allow-passthrough` for the
notifications and `focus-events` so the TUI knows whether you are looking.

**Keys** — `keys` remaps bindings per context. Contexts: `global` (checked
everywhere), `list` (sidebar/dashboard), `agent_terminal` (raw PTY / shell
tabs), `agent_transcript` (parsed transcript). A chord is a `key` with optional
`ctrl+` / `alt+` / `shift+` modifiers (e.g. `ctrl+k`, `shift+tab`, `G`, `space`,
`enter`, `esc`). Map a chord to an action name (press `?` for the full list —
`quit`, `select_next`, `attach`, `approve`, `toggle_transcript`, …), or to
`none` to remove a default. The composer, spawn field, palette query, and the
positional `1`–`9` answer keys are not remappable.

## Running

```sh
cargo run --release
```

### Daemons

For a missing loopback bus, the normal bootstrap starts the standalone
`workspacer-rust` backend and owns its parent pipe. Existing services are adopted
and remain externally owned. Build it with `make build-rust-backend`, or set
`WKS_RUST_BACKEND_BIN`; discovery also checks the TUI executable's directory and
PATH. No Go hub or brain is launched.

Nothing is started for an address you give, on this machine or another. The TUI
waits for that hub, and says why it cannot reach it:

```sh
wks-tui --bus wss://hub.example --bus-token TOKEN   # or ws://127.0.0.1:7995
```

`WKS_HUB_BUS` and `hubUrl` in `tui.json` do the same. The `/bus` at the end may be
left out, and `https://` stands for `wss://`.

`--direct` starts only standalone claudemon, on port 7891, when needed. Build
claudemon in-tree or set `WKS_CLAUDEMON_BIN`. `--no-spawn` never starts services.

If an external claudemon already owns the engine without a hub, the TUI leaves it
alone and can use its existing direct-mode fallback. Start a complete Rust backend
through that engine's owner to use shared bus services. Newly created pairing
credentials are reread after bootstrap before connecting.

With no address or token given, it joins the desktop app running on this machine,
read from the app's own data folder, or else the hub at `ws://127.0.0.1:7895/bus`.

If you see a persistent **"reconnecting…"** in the header, the hub (or, with
`--direct`, claudemon) isn't reachable: nothing runs at the address, its token is
another one, or the binary is missing (check the startup diagnostics).

## Testing

The TUI has unit coverage across key parsing/dispatch, app state transitions,
bus calls, claudemon response parsing, terminal attachment state, themes,
config, and rendering helpers. Run it from this package with:

```sh
cargo test
```

Ignored live tests in `src/claudemon.rs` exercise a real daemon when you need to
check PTY/list behavior against a running claudemon.

## Rust backend ownership

Rust is the normal local bus bootstrap; `WORKSPACER_RUST_HUB` is no longer a mode
switch. Explicit remote buses, direct mode, and no-spawn mode retain their
existing connection intent. On exit the TUI first closes its owned Rust service's
parent pipe, waits for graceful shutdown, and resorts to killing only that exact
child if necessary. It does not stop adopted services.
