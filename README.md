# Workspacer

**Run several coding agents. Let them work together.**

Workspacer is a desktop app for Claude Code, Codex and Antigravity. Your agents
share one list, hand work to each other, and follow you to your phone and the
terminal. It is a native app written in Rust, with no Electron.

<picture>
  <source media="(prefers-color-scheme: light)" srcset="landing/shots/app-light.webp">
  <img src="landing/shots/app-dark.webp" width="1280" alt="The Workspacer window: a list of agents on the left, and on the right a chat where a second agent has finished its review and a card asks for permission to run the tests.">
</picture>

[Website](https://www.workspacer.app) ·
[Docs](https://www.workspacer.app/docs.html) ·
[Download](https://github.com/DJTouchette/workspacer/releases/latest) ·
[Changelog](CHANGELOG.md)

It is an alpha, made by one person. Things break between releases.

## What it does

- **Agents work together.** Any agent can start another one, on a different
  provider if you like, give it one clear task and be woken with the result. One
  writes the change, another reviews it. The second one is a full session: open
  it, read it, message it.
- **Each on its own branch.** An agent can work in its own git worktree, so two
  agents in one repository do not edit the same files.
- **One list.** Every agent you run is in it, sorted, with children under the
  agent that started them. Up to three chats open side by side. Link your other
  machines and their agents join the list, or continue a session on one of them.
- **Answers in the chat.** Approvals, questions and plans are cards in the chat
  they belong to, with the command or the diff in them.
- **A browser and Boards.** Agents open the pages they build and try them, while
  you watch beside the chat or take over. When an answer needs pictures or is
  long, they can make you a page, called a Board. This uses the Chromium, Chrome,
  Brave or Edge on the machine that runs the agents.
- **From branch to pull request.** Read everything a branch changed, commit,
  push and open the pull request. The agent hears about its review comments,
  failed checks, conflicts and the merge. GitHub, GitHub Enterprise and Azure
  DevOps, through your own `gh` or `az` sign-in; GitLab and Gitea, with a token.
- **Tickets and jobs.** Start a session from a Jira ticket, or an issue on
  GitHub, GitLab or Gitea. Ask an agent for a scheduled job, and approve it before it runs.
- **Juno**, an assistant that watches the other agents. Ask what finished and
  what is stuck, or have it start work. Juno and the agents it starts have full
  access unless you change that.
- **Out of Claude for the day?** Continue with Codex in the same folder, from a
  written summary, and go back later.
- **Your phone.** Your own computer serves a page with the same list, over your
  Tailscale network. It is off until you turn it on, and you choose what each
  phone may do.

You bring the agents: their command-line tools, installed and signed in with
your own accounts. New sessions start Claude Code, Codex, Antigravity or any
agent you add that speaks [ACP](docs/acp-agents.md). GitHub Copilot,
OpenCode and Pi can be started by another agent or from the terminal. There is
no Workspacer account, no telemetry and no server of ours.

[`docs/features.md`](docs/features.md) lists every feature and how finished it
is.

## Download

From the [latest release](https://github.com/DJTouchette/workspacer/releases/latest):

| System | File | First start |
| --- | --- | --- |
| Windows x64 | `Workspacer-Setup-<version>-x64.exe` | Windows warns about the unsigned build: More info, then Run anyway |
| macOS, Apple Silicon | `Workspacer-<version>-macos-arm64.dmg` | Drag it to Applications, then run `xattr -cr /Applications/Workspacer.app` once |
| macOS, Intel | `Workspacer-<version>-macos-x64.dmg` | The same |
| Linux x64 or arm64 | `workspacer-<version>-linux-<arch>.tar.gz` | Unpack it and run `./install.sh` |
| Linux x64 or arm64 | `Workspacer-<version>-linux-<arch>.AppImage` | Make it executable and open it |

The app updates itself from Settings → About, and your agents keep running while
it does. Quitting stops them. To close the window and leave them working, turn on
"Keep running when closed" in Settings, or run the hub as a service (below).

A fresh install imports your settings and sessions from the old Electron app,
whose last release was v0.170.0.

## From the terminal

The `workspacer` command and the terminal client `wks-tui` come with every
download. The Linux archive and the AUR package put both on your `PATH`, with
shell completions. For the others:

- **macOS:** `/Applications/Workspacer.app/Contents/MacOS/workspacer install-cli`
- **AppImage:** `./Workspacer-*.AppImage workspacer install-cli`. A link to the
  AppImage named `workspacer` or `wks-tui` starts that tool
- **Windows:** `workspacer-rust.exe install-cli` in the install folder. It makes
  a copy, so run it again after an update
- **No app:** `./workspacer install-cli` in the unpacked server download
  (`workspacer-server-<os>-<arch>`, for Linux x64, Apple Silicon Mac and Windows)

```bash
workspacer run "Fix the flaky login test"        # prints an id and returns
workspacer ps                                    # what runs, and what waits for you
workspacer logs 3f2a91c0 --follow                # or --last for just the reply
workspacer send 3f2a91c0 "Also update the changelog"
workspacer approve 3f2a91c0                      # or deny, or answer
workspacer stop 3f2a91c0

# several at once, each in its own worktree
workspacer run --worktree --name search "Add tests for search"
workspacer run --worktree --name billing "Add tests for billing"
workspacer wait search billing

# in a script: the reply on stdout, an exit code to branch on
git diff main | workspacer run --wait --timeout 10m "Review this diff" - > review.md
```

Your own Claude Code and Codex can start these agents too. Add the tools once, then ask,
for example, "have Codex review this":

```bash
workspacer mcp install         # `workspacer mcp remove` goes back
```

The reply comes back into the conversation, and the agent is in the app like any other.
More in [`docs/agents-as-tools.md`](docs/agents-as-tools.md).

Quitting the app stops its hub, and with it the agents, jobs and phone page. To
keep all of it running, make that hub a service of your own, once:

```bash
workspacer service install      # `workspacer service remove` goes back
```

It is the same hub, with the same sessions and paired phones, and starts when you
log in. It works on Linux (systemd) and macOS. More in
[`docs/hub-service.md`](docs/hub-service.md).

With no hub running, `run` starts one in the background, and `workspacer
shutdown` stops it. While the desktop app is open, its hub is used instead, and
those agents pause when you quit the app. To keep them apart from the app, run
`workspacer serve --detach` first, and `workspacer link-app` once to see them in
the app. More in [`docs/background-agents-cli.md`](docs/background-agents-cli.md).

### On a server

`workspacer serve` runs the whole backend with no window: the session engine,
the hub, the desktop services and the MCP tools. It prints its address, its token
and a pairing link for a phone.

It listens on that machine only. To reach it from other devices, put Tailscale
Serve in front of it, or pass `--host` with `--tls-cert` and `--tls-key`. Do not
put it on the public internet. To use the desktop app with it, start `wks-native`
with `--bus <url>` and `--token-file <path>`.
[`deploy/railway`](deploy/railway/README.md) has a recipe for a server that
sleeps when nothing runs.

## Security

Workspacer is for one person on machines they trust. Agents run as you, with your
files and sign-ins. Worktrees separate branches. They are not a sandbox. Full
control from a phone is as strong as a login to the computer. Read
[the threat model](docs/native-threat-model.md),
[the notes on remote sharing](docs/remote-sharing-security.md) and
[how to report a problem](SECURITY.md).

## Build from source

You need a current stable Rust. On Debian or Ubuntu, install these first:

```bash
sudo apt-get install libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev \
  libwayland-dev libssl-dev libasound2-dev libvulkan1 mesa-vulkan-drivers
```

macOS needs the Xcode command line tools. Windows needs the MSVC toolchain and
the Visual Studio C++ build tools.

```bash
git clone https://github.com/DJTouchette/workspacer
cd workspacer
make run-native-local     # release build of the app, with its own backend
make dev                  # the same as a debug build
```

`./dev` does what `make dev` does and passes its arguments to `wks-native`.
`make dev-native ARGS=--demo` opens the app on made-up sessions, without reading
credentials or starting an agent.

| Command | What it does |
| --- | --- |
| `make dev-native` | The app (debug) against a hub that is already running |
| `make dev-tui`, `make run-tui` | The terminal client `wks-tui`, debug or release |
| `make build` | Build everything |
| `make build-cli` | Build `workspacer-rust`, the backend and the `workspacer` command |
| `make test` | All test suites: hub, claudemon, tui, native and kernel |
| `make install` | Linux: build the app and install it under `~/.local` |
| `make package` | This system's download, into `apps/native/target/package/` |
| `make clean` | Remove build output |

[`mise`](https://mise.jdx.dev) pins Node 22, for the repo scripts and Windows
packaging, and Go 1.25, for optional historical tooling. The release version is in
the root `VERSION` file, checked by `make check-version`.

### Where things are

```
apps/
  native/      the desktop app (wks-native), Rust and GPUI, with the backend built in
  tui/         wks-tui, the terminal client
crates/
  workspacer-kernel/   ids, statuses and the sidebar's rules, shared by the clients and the hub
  workspacer-shim/     wks-shim, the small helper that keeps agents running while the app restarts
services/
  hub-rs/      the hub, MCP tools, desktop services, the phone page and the workspacer command
  claudemon/   the session engine: it runs the agents and keeps their conversations
plugins/       example plugins (not supported in the app yet)
deploy/        the Railway recipe
docs/          design notes, guides and the feature list
landing/       the website and user docs, static HTML
```

The app runs the hub and the session engine in its own process. `workspacer serve`
runs the same code on its own. Every client talks to the hub, so a session looks
the same in the app, on the phone and in the terminal.

Each part has its own README: [`apps/native`](apps/native/README.md),
[`apps/tui`](apps/tui/README.md), [`services/claudemon`](services/claudemon/README.md).

## Contributing

Contributions are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) has the setup, the
layout of the code and what a pull request needs. In short: branch, make the
change with tests, run `make test`, and open a pull request against `main`.

## License

[MIT](LICENSE).
