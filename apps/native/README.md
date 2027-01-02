# Workspacer Native

The Workspacer app: a GPUI client with an embedded local backend and an
existing-hub mode. It replaces the Electron app, whose final release was v0.170.0.
Rust renders the interface directly; no Electron, browser, or webview is used. GPUI and
GPUI Component are pinned together; the optional component webview feature is
disabled. Local mode embeds both claudemon and the shared Rust hub/backend library.
The same backend runs independently through `workspacer-rust serve`.

The sidebar groups spawned sessions beneath their parent, including grandchildren,
and shows provider-native Codex/Claude agents under their owning session. Clicking a
native agent opens its conversation preview. Drag the sidebar's right edge to resize
it, or double-click the edge to reset to the 304-pixel default. Width is saved in
device-local preferences and capped in smaller windows to leave room for chat.

Tall windows (a portrait monitor) get a tall layout: the file viewer and background
tasks dock below the conversation (drag the top edge to resize), and the sidebar
starts as its rail. Rail marks show each session's initials in a ring colored by
state (working, waiting on you), with nested children threaded beneath their parent.
Resting the pointer on the rail opens the full list beside it; Ctrl/Cmd+K opens it
with the session search focused (Enter opens the match, Esc closes). Settings →
General → Window layout chooses Auto (follows the window's shape), Wide or Tall.

Chats can stand side by side, up to three where each gets 400 pixels (Settings →
General → Chats side by side). Ctrl/Cmd-click or middle-click a session, choose Open
beside in its menu, or press Ctrl/Cmd+\. Each split is a row in the sidebar and is kept
per hub in `native-splits.json` beside the settings.

A start opens the split or the chat that was open last time, kept in the same file. When
there is none, or it was archived since, none opens: a chat on screen counts as read.

A chat can also have a window of its own: "Open in its own window" in its menu. It
closes with the main window and is not opened again after a restart.

## Windows installer

The release workflow builds `Workspacer-Setup-<version>-x64.exe` (named
`Workspacer-Native-Rust-Preview-Setup-…` before 0.170.0; the updater accepts
both). The installer updates in place from Settings → About and keeps its own
Start menu shortcut, uninstall registration, notification identity and data
directory. It is signed with Azure Trusted Signing only on `v*` tag builds when
the `AZURE_CODESIGN_PROFILE` repository variable is set; nightlies, PR builds
and tag builds without that variable are unsigned. The release workflow writes
a `.sha256` beside it.

The product is registered as "Workspacer Native". It was "Workspacer Native
Rust Preview" before: running this installer over a preview installation
upgrades it in its existing folder and replaces the preview entry in Windows
Settings → Apps, so Windows lists one app. A preview installed in a different
folder is left alone. The installer never touches the data folder.

The package contains the native application, standalone `workspacer-rust.exe`,
plugin examples and Visual C++ runtime DLLs. It does not bundle Go services,
`desktop-host.cjs`, or a private Node runtime. Agent CLIs, Git and any runtimes
required by external providers/plugins remain separate prerequisites.

The shortcut starts `--local`, which owns the backend in process and uses
`%LOCALAPPDATA%\Workspacer Native` (see [Data folder](#data-folder)). `--rust-local-dir` selects
another isolated directory. Bare launches still connect to an existing hub;
`--bus` explicitly selects one. Uninstall preserves application data.

To reproduce on Windows x64:

```powershell
cargo build --locked --release --manifest-path apps/native/Cargo.toml --bin wks-native --bin native-harness
cargo build --locked --release --manifest-path services/hub-rs/Cargo.toml --bin workspacer-rust
# Install NSIS 3 and select Visual Studio's redistributable x64 CRT directory.
$env:NATIVE_CRT_DIR = 'C:\path\to\Microsoft.VC143.CRT'
node apps/native/scripts/package-windows.mjs
$version = (Get-Content VERSION).Trim()
./apps/native/scripts/test-windows-installer.ps1 -Installer "apps/native/target/package/Workspacer-Setup-$version-x64.exe"
```

`make package` (or `make package-native-windows`) runs the same build and
packaging steps. The installer is written to `apps/native/target/package/`,
beside the Linux and macOS packages; the version comes from the root `VERSION`
file and the icons from `packaging/icons/`.

Node 22 is a packaging tool dependency. `scripts/resolve-nsis.mjs` finds the
NSIS compiler: `MAKENSIS` if set, then `makensis` on `PATH`, then the standard
install folders under Program Files. GitHub's Windows runners ship NSIS.
The smoke test requires a disposable Windows user. It checks install/upgrade,
payload hashes, the shortcut, installed standalone CLI, embedded backend readiness,
joined shutdown and uninstall/data retention with Node absent from PATH. It does
not launch a provider or verify GPU rendering. The installed `build-stamp.json`
records the release version and source SHA.

`.github/workflows/rust-native-preview.yml` also builds an isolated artifact on
manual dispatch. That validation workflow does not publish a release or update
the nightly. A successful preview build alone does not establish
complete migration parity.

## Linux package

```sh
make package-native-linux     # apps/native/target/package/workspacer-<version>-linux-<arch>.tar.gz
```

`scripts/package-linux.sh` builds the release binary and packs it with a
checksum beside the archive. Unpacked, it runs in place
(`lib/workspacer-native/wks-native --local`) or installs for the current user
with `./install.sh` (into `~/.local`; set `PREFIX` for another place): the
binary and its `build-stamp.json`, the command line tools `workspacer` and
`wks-tui` with their shell completions, a launcher that starts the app with
`--local`, the icon and the licences. The installer records every file it writes, and
`wks-native-uninstall` removes exactly those; sessions, settings and logs are
kept. `--no-build` packs an existing `target/release/wks-native`, and
`--version` overrides the release version read from the root `VERSION` file.
`make package` runs this script on Linux, and `make install` builds the
archive and runs its `./install.sh`.

The `native-client` workflow builds, installs, runs and uninstalls the archive
on pushes to `main` and manual runs, and uploads it as the
`workspacer-native-linux` artifact; the release workflow builds it for x64
and arm64 and attaches both to tagged releases and the nightly. There is no
`.deb`. An archive installed with `./install.sh` updates itself from
Settings → About (**Install and restart**, see "In-app updates on macOS and
Linux" below); an unpacked archive that was never installed, or one installed
where this user cannot write (for example with `sudo` into `/usr/local`),
gets a **Download** button for the new archive instead: unpack it and run
`./install.sh` again.

### AppImage

```sh
make package-native-appimage  # also apps/native/target/package/Workspacer-<version>-linux-<arch>.AppImage
```

`scripts/package-appimage.sh` turns the archive above into an AppImage, so it
carries the same `wks-native`, `wks-shim`, `workspacer`, `wks-tui`, `build-stamp.json`, launcher, icon
and licences; run `package-linux.sh` first (the make target does). It
downloads appimagetool 1.9.1 and the static type 2 runtime once into
`target/appimage-tools/`, pinned by SHA-256, and refuses any other bytes.
The static runtime means the AppImage needs no `libfuse2`: on a desktop with
FUSE 3 (Arch and its derivatives, current Fedora and Ubuntu) it just runs.
The release workflow builds it for x64 and arm64, checks that its payload is
byte-identical to the archive's, and attaches
`Workspacer-<version>-linux-<arch>.AppImage` with a `.sha256` to tagged
releases and the nightly.

```sh
chmod +x Workspacer-*-linux-x64.AppImage
./Workspacer-*-linux-x64.AppImage           # no arguments: starts with --local
```

Its `AppRun` adds `--local` when started with no arguments (a double-click,
or a launcher made by an AppImage integration tool such as Gear Lever or
AppImageLauncher) and passes any arguments through. `workspacer` or `wks-tui`
as the first argument, or as the name of a link to the AppImage, starts that
tool instead. It installs nothing; to
get a menu entry, use one of those tools or the archive's `./install.sh`.
No update information is embedded: the app updates the AppImage itself from
Settings → About, replacing the file at its own path (so a launcher that
points at it keeps working, though the file name keeps the old version), when
the folder holding it is writable. The AppImage's files are
mounted only while it runs; agent shims run from their own copy in the data
folder, so agents that outlive the app (an update restart,
`WORKSPACER_AGENT_SHIM=detach`) do not depend on the mount. Requirements are
the archive's: a Vulkan driver, and X11 or Wayland with libxkbcommon.

### Arch Linux (AUR)

```sh
yay -S workspacer-bin        # or paru, or: git clone https://aur.archlinux.org/workspacer-bin.git && cd workspacer-bin && makepkg -si
```

`packaging/aur/workspacer-bin/PKGBUILD` installs the release archive's
binaries unchanged, the same ones `./install.sh` installs: `wks-native`,
`wks-shim`, `workspacer`, `wks-tui` and `build-stamp.json` in
`/usr/lib/workspacer-native`, with the app and the two command line tools
linked into `/usr/bin`, plus their shell completions, the launcher, icon and licences, for x86_64 and
aarch64. Its `depends` are what the binary links (libxkbcommon,
libxkbcommon-x11, libxcb, freetype2) and loads at run time (fontconfig,
wayland, vulkan-icd-loader and a `vulkan-driver`). Update it with your AUR
helper like any package (`yay -Syu workspacer-bin`, which Settings → About
shows); the app never replaces a package manager's files. The app's update check may report a release a
little before the AUR has it: the AUR is updated when the release is
published (below).

The AUR package follows stable releases only. When a stable release is
**published** on GitHub (not when its tag builds: that makes a draft whose
downloads are not public yet), `release.yml`'s `aur` job fills the PKGBUILD's
version and checksums from the published archives with
`scripts/aur-update.py`, checks it with `makepkg --verifysource` in an Arch
container, writes `.SRCINFO` with makepkg and pushes both to
`ssh://aur@aur.archlinux.org/workspacer-bin.git`. It needs the
`AUR_SSH_PRIVATE_KEY` repository secret: the private half of an SSH key
whose public half is on the AUR account that owns the package (aur.archlinux.org
→ My Account → SSH Public Key). Without it the job skips with a notice. The
first push creates the package on the AUR. Optional repository variables
`AUR_COMMIT_NAME` and `AUR_COMMIT_EMAIL` set the AUR commit's author.

By hand, from the published archives:

```sh
scripts/aur-update.py --version 0.171.0 --from-dir ~/Downloads --out /tmp/workspacer-bin
# or: --sha256-x86_64 <hex> --sha256-aarch64 <hex>
```

The committed PKGBUILD keeps placeholder `pkgver` and `SKIP` checksums; after
editing anything else in it, run `scripts/aur-update.py --srcinfo` to rewrite
its `.SRCINFO` (`--check` verifies, and runs in CI with
`scripts/test_aur_update.py`). `scripts/test-aur-package.sh` builds the package
from the archive in `target/package/`, then installs, starts and removes it in
an Arch container; the release workflow runs it too.

Started from the desktop launcher (`--local`, no terminal on stdin), the app
takes its `PATH` from your login shell (`$SHELL -ilc`), because a desktop
session's `PATH` usually lacks what a shell profile adds (mise, asdf and nvm
shims, `~/.local/bin`, `~/.cargo/bin`), and `claude`, `codex`, `node` and `git`
would not resolve. A launch from a terminal keeps the `PATH` it has. Set
`WKS_NATIVE_KEEP_PATH` to turn this off (`launcher_path` in `src/main.rs`).

## macOS package

```sh
apps/native/scripts/package-macos.sh   # apps/native/target/package/Workspacer-<version>-macos-<arch>.dmg
```

Builds `Workspacer.app` (binary, `build-stamp.json`, icon, licences), signs it
ad hoc and wraps it in a `.dmg` with an Applications link and a checksum. It
is not notarized: a downloaded copy needs `xattr -cr
/Applications/Workspacer.app` once. With `WKS_MACOS_SIGN_IDENTITY` (and
`WKS_MACOS_NOTARY_PROFILE`) it signs with a Developer ID certificate and the
hardened runtime instead, then notarizes and staples the app and the `.dmg`;
the release workflow does this for stable tags once the Apple secrets are set
([docs/macos-notarization.md](../../docs/macos-notarization.md)), and those
downloads open without the `xattr` step. Nightlies stay ad hoc. Opened from Finder or the Dock (no
arguments), the binary adds `--local` and imports the login shell's PATH
(`macos_bundle_launch` in `src/main.rs`). The release workflow builds it for
Apple Silicon (`-macos-arm64.dmg`) and Intel (`-macos-x64.dmg`) and attaches
both to tagged releases and the nightly. `make package` runs this script on
macOS. A `Workspacer.app` in a folder this user can write updates itself from
Settings → About (below); elsewhere, Download fetches the `.dmg` for this CPU.

## In-app updates on macOS and Linux

Settings → About installs an update itself for three kinds of install
(`src/shell/updates/kind.rs`): the folder `./install.sh` wrote
(`<prefix>/lib/workspacer-native`, recognised by its `installed-files`
record), an AppImage this process really runs from (the executable is inside
`$APPDIR` and `$APPIMAGE` is a `workspacer*.appimage` file; variables
inherited from another AppImage are ignored), and a `.app` bundle. Every
folder involved must be writable by this user; a root-owned install is
updated by hand, and About says which folder stands in the way. Anything
under `/usr` (other than `/usr/local`), or owned by a pacman or dpkg
`workspacer…` package, is the package manager's: About shows
`yay -Syu workspacer-bin` for the AUR package, or a hint to use the package
manager, and the release notes.

**Install and restart**:

1. Downloads this platform's package (the `.tar.gz`, the `.AppImage` for an
   AppImage install, or the `.dmg`) into a new private folder under
   `<data folder>/updates/downloads/`, and refuses it without a SHA-256 from
   GitHub's asset digest or the published `.sha256` file (read up to 4 KiB).
2. Stages it beside the install as `.<name>.staged`, re-hashing the file on
   the handle it unpacks from (`src/shell/updates/stage.rs`). From an archive
   only `lib/workspacer-native/` is taken: plain files and folders only, at
   most 10,000 entries and 2 GiB, no group/other write or setuid bits, and its
   build stamp must name the release version. The install's
   `installed-files` record and `uninstall.sh` are carried over, so
   `wks-native-uninstall` keeps working. A `.dmg` is attached read-only, its
   `Workspacer.app` must pass `codesign --verify --deep --strict` (and come
   from the same Developer ID team when the running app has one; an ad hoc
   build gets this integrity check only), and is copied out with `ditto`.
3. Arms the swap and quits through the unsaved-edits guard. A watcher (the
   running executable started with `WKS_UPDATE_WATCH`) waits for the app to
   exit. Choosing Keep editing withdraws the update; the arm also lapses
   after 13 minutes.
4. After the engine has stopped (agents under shims keep running), the quit
   hook exchanges the install with the staged copy in one step
   (`renameat2(RENAME_EXCHANGE)` on Linux, `renamex_np(RENAME_SWAP)` on
   macOS) and keeps the old version as `.<name>.previous`. A journal
   (`updates/update-swap.json`) records both sides first; the next launch
   finishes or undoes a swap a crash interrupted. Where the file system cannot
   exchange, a folder is swapped with three renames through
   `.<name>.exchanging` and an AppImage is hard-linked aside first.
5. The watcher starts the new version with the same arguments and working
   directory. Three abnormal exits within 45 seconds each (a crash, or an exit
   code other than 0 and 130) roll it back.

The new version is on trial until its window has stayed up 15 seconds (or it
quits normally after its window came up). Two starts that never got there
roll it back at the next launch. A rollback only exchanges the two copies:
the version rolled back from is kept as `.previous` for 14 days and not
offered again (`updates/skipped-version.json`); a newer release is. About also
offers **Roll back to <version>** while the kept copy exists, which restarts
on it the same way. A rollback does not undo data or config upgrades: when a
session database the new version opened (any data folder it was started
with, recorded at each launch) has a newer format than the kept version
reads, the rollback is refused, About explains why, and both copies stay. The kept copy is deleted 14 days after the new version became healthy,
or when the next update replaces it. State: `updates/update-trial.json`,
`updates/relaunch.log`, and `updates/last-update.json` for the outcome About
reports.

While an interrupted swap is unsettled nothing new is downloaded or
installed. If the next launch cannot settle it, About says what to check and
which file to delete (`updates/update-swap.json`); the app never deletes it
itself. If an interrupted three-rename swap ever leaves the install missing
and the app does not start, put it back by hand, for an archive install:

```sh
cd ~/.local/lib && mv .workspacer-native.exchanging workspacer-native
```

## Run

Use a current stable Rust toolchain. On Debian/Ubuntu, install the native build
dependencies first:

```sh
sudo apt-get install libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev libwayland-dev libssl-dev libasound2-dev libvulkan1 mesa-vulkan-drivers
```

macOS needs Xcode command-line tools; Windows needs the MSVC Rust toolchain and
Visual Studio C++ build tools. Linux needs a working X11/Wayland display and
Vulkan driver. The CI workflow builds/tests all three platforms; local validation
results are recorded separately below.

From the repository root, `make dev` (or `./dev`) builds and launches the debug
GUI with its own embedded backend; see
[Embedded local backend](#embedded-local-backend). To attach to a hub that is
already running (`workspacer serve`, or another copy started with `--local`):

```sh
make dev-native     # build and launch the debug GUI against an existing hub
make build-native   # build apps/native/target/release/wks-native
make run-native     # build and launch the release GUI against an existing hub
make test-native    # native UI/protocol and embedded-engine lifecycle tests
```

Without `--bus` or `--local` the app joins a running copy, else the hub on
`127.0.0.1:7895`. While neither answers, the window offers **Start Workspacer on
this computer**, which opens the app again with `--local`, and connects by itself
if a hub starts meanwhile.

Use **New session** (`Ctrl/Cmd+N`). It opens a conversation that has not
started yet, laid out like a live one rather than as a form:

- **Title capsule** (top): the project, then "New session". The project reopens
  the chooser.
- **The page**: where the agent will work — the project's mark and name, its
  pin, and one line with what the hub reports about the folder (branch and
  uncommitted changes, a plain folder, or a folder that does not exist), how
  many agents run there, and its path. When the hub offers other hosts,
  **Run on** sits beneath as one switch (This machine, each peer, Best fit)
  with **Queue if busy**; choosing a peer lists that machine's folders.
- **Composer** (bottom): the first message (optional; an empty one starts the
  agent idle), one **model pill** (the harness's mark, the model and its
  thinking level), a **More options** button, the non-default options as
  chips, and **Start agent** where Send will be. The pill opens the **model
  menu** above it: a rail with **Favorites** and each harness (Claude,
  Codex, Antigravity, then each ACP agent configured under `acp.agents` in
  the hub's `config.yaml`, by name; see
  [docs/acp-agents.md](../../docs/acp-agents.md)); the models, each name with
  its raw ID muted beside it, under a search that covers every harness; the
  chosen model's **Thinking level** and **Context window**; and **access** in the footer, with **Custom ID…** for an
  exact model ID. Every harness's list loads in the background when the menu
  opens. A row on another harness switches to it, resetting effort and
  access to that harness's defaults. The star on a row adds it to
  Favorites, kept on this device in star order; `Ctrl/Cmd+1`–`9` picks
  them. `Enter` in the search picks the first match; `Esc` or a click
  outside closes the menu. The title's model chip opens the same menu on a
  running session, offering only its own harness and applying each pick at
  once: its level (**Default** while it runs at the provider's) and its
  window are marked, and another window is sent as a model change to the
  same model. Each change leaves a divider in the chat ("Switched to Opus
  5.5 · 1M · High thinking"). The menu also offers the other provider
  (Claude ↔ Codex): a model there switches the conversation to it. The hub
  writes its digest of the session, a new agent of that provider starts in
  the same folder with it and continues this session (`continuesFrom`),
  and this one's agent ends. The chat keeps the earlier messages above a
  "Switched to Codex · GPT-6 Astra" divider, the takeover message is not
  shown, and the sidebar lists only the latest session of the thread. The line under it
  reports a short failure, progress or a missing project, and the keys
  (`Ctrl/Cmd+Enter` starts, `Esc` goes back). The message box rests at three
  lines and grows with the draft, up to a third of the window (twelve lines at
  most), then scrolls. With **Send messages with Enter** on, Enter starts the
  agent and Shift+Enter adds a line, as in a chat.

The page answers one question at a time. **More options** swaps it for the
agent's other settings: **effort** (with the model list's reload), context
window, an optional session name and Provider setup;
choosing **Custom model…** opens them on the exact-ID field. The project in
the capsule swaps the page for the chooser, which is also what a draft with no
project opens on, search focused. It lists the hub's pinned and recent
projects, this device's older bookmarks and folders your sessions run in; type
to filter by name or path, use `↑`/`↓` and `Enter`, or paste an absolute folder
path. **Choose folder…** opens the system dialog for a local hub and browses
the hub's own filesystem for a remote one (or when the dialog is unavailable).
`Esc` keeps the current choice.

![New Agent, dark](docs/ui-new-agent-dark.png)

[Model menu](docs/ui-new-agent-model-menu.png) · [Agent settings](docs/ui-new-agent-settings.png) · [Project chooser](docs/ui-new-agent-chooser.png) ·
[A peer and its folders](docs/ui-new-agent-peer.png) · [No other hosts](docs/ui-new-agent-single-machine.png) ·
[Wide](docs/ui-new-agent-wide.png) · [Light, Codex](docs/ui-new-agent-light.png) ·
[Gruvbox at 720 × 480](docs/ui-new-agent-minimum-gruvbox.png) ·
[the previous card stack](docs/ui-new-agent-before-dark.png)

The captures with hosts use `native-harness serve --catalog`, then
`smoke.py --bus … --new-session`.

Custom model accepts an exact ID or alias. **Start session** opens the real agent
conversation. **Settings → Providers** saves separate default access modes for
Claude, Codex and Antigravity, initially Ask to approve. Claude and Antigravity
also offer Accept edits, Auto, Plan mode, and Full access. Codex offers Read
only (asks before it changes a file or goes online), Own folder only (never
asks; changes elsewhere, git commits and going online are refused), Ask to
approve and Full access. The first two are offered for a new session only when
the hub lists them (`codexAccess` on `launch.providers`' Codex row); on an older
hub the session asks and the form says so. A session at one of them keeps it
through a resume, a fresh start and a handoff, and never gets more. An ACP agent offers Claude's modes, mapped onto the
agent's own (see [docs/acp-agents.md](../../docs/acp-agents.md)); its command
must exist on the hub, and it starts only on this hub, right away, never
through the queue or on a peer.
The provider CLI must be installed and signed in on the hub. Failed launches retain the form. If the connection drops
before acknowledgement, refresh the session list before retrying to avoid a
duplicate. An unconfirmed first message is retained as a composer draft.

Claude choices start with the signed-in login's own model list, the rows Claude
Code's `/model` shows (so a model only some accounts get, such as Mythos,
appears), named as the CLI names them. The engine reads that list from each
Claude session's `initialize` reply, or from a zero-token probe of the user's
`claude` when none is fresh. The hub's family-alias catalog follows, grouped
into one row per family with separate context-window choices. Labels do not
infer version numbers from old transcripts, and historical model IDs are not
presented as available models. Codex choices come from the hub's live provider catalog, initially using
the hub's home directory and refreshing when a project is entered. The picker
identifies the reported default and shows the exact launch ID when it differs
from the display label. Catalog discovery errors remain visible instead of
appearing as an empty successful result.
Refresh models retries the query (the hub may serve its cache).
Loading failures leave Provider default and Custom model available; switching
providers clears incompatible model/context choices and applies that provider's
saved default access mode.
These are provider-native permissions, separate from Workspacer plugin access.

**Settings → Providers → Name sessions automatically** and **Title model** are
the hub's shared `agents.autoTitle` (the same fields desktop Settings → Session
edits), read when Settings opens and changed one field at a time with a
readback check. A session you start without a name asks its hub for one
(`autoTitle: true` on `launch.spawn`); after the first answer the owning hub
writes one title with the chosen harness ("Agent's own" by default, or a pinned
Claude/Codex) and that harness's model from its live catalog, records it with
the launch, and the sidebar, title pill and History show it. A name you type at
launch or save under Session details always wins. A model the CLI rejects is
not swapped: the session keeps the first line of your request.

**Settings → Providers → Child sessions start with full access** is different: it
is the hub's shared `agents.childFullAccess` (off unless you turn it on),
read each time Settings opens and changed with a readback check. Children are
launched by the hub, so the choice applies to every client of that hub. When
on, a NEW agent whose parent is one of the hub's own sessions (started
through the spawn skill or Workspacer tools) skips its provider's approval
prompts: Claude in bypass-permissions mode, Codex with full access. Parentless,
unknown- or remote-parent, manager and resumed launches keep their own mode,
running sessions are never changed, and paired/remote dispatch does not take
it. Workspacer's approval gate, tool access and tokens are unaffected. The
Rust hub (`--local`, `workspacer serve`) and the desktop app's launchers both
honor it; Fleet Manager workers follow the separate `agents.fleetFullAccess`.
The assistant (Juno) and the sessions it starts follow
`agents.lookout.fullAccess`, on unless `config.yaml` sets it to `false`.

The launch targets connect to an existing hub by default; use `--local` to own a
local backend.
For a different hub, pass `ARGS="--bus wss://host/bus --token-file /path/to/token"`.
Demo mode remains explicitly opt-in with `ARGS="--demo"`; creation is disabled there.
The native targets are also included in the root `build`, `test`, and `clean` targets.

From `apps/native`:

```sh
# Isolated demo: 100 sessions, 1,000 transcript entries, simulated streaming.
# Does not read credentials, launch agents, or call a model.
cargo run --locked -- --demo

# Connect to an already running desktop hub or workspacer serve.
cargo run --locked --release -- --bus ws://127.0.0.1:7895/bus

# Remote hub. Credentials are carried in an Authorization header.
cargo run --locked --release -- --bus wss://my-host/bus --token-file /path/to/token

# Open a specific session, without falling back to another session if absent.
cargo run --locked -- --session SESSION_ID
```

`WKS_HUB_BUS` can supply the URL. Credentials resolve from `--token-file`, then
`HUB_TOKEN`, then the existing Workspacer `remote-token` file **only for loopback
URLs**. Config directory rules match the existing clients (`APPDATA` on Windows;
`XDG_CONFIG_HOME`, otherwise `~/.config`, on Unix including macOS). Local credentials
are never automatically forwarded to an explicitly remote hub.

The client connects to existing sessions and creates sessions via `launch.spawn`.
Existing-hub mode does not own or stop backend processes on exit. The connected hub needs a provider for `sessions.snapshots`,
`sessions.conversation`, `sessions.sendMessage`, `sessions.approve`, `sessions.answer`,
`sessions.signal`, and `launch.spawn`; background-task logs and stops use
`sessions.taskOutput` and `sessions.taskStop` when the hub offers them.

## Typography

Native appearance uses Dark, Light and Nord semantic palettes plus five ported
from Omarchy's stock themes (Tokyo Night, Catppuccin Mocha, Catppuccin Latte,
Gruvbox, Everforest), selected in **Settings → Appearance** and saved on this
device. **Settings → Custom themes** forks the theme in use so you can change any
palette color and the corner shape; see [DESIGN_SYSTEM.md](DESIGN_SYSTEM.md) for the
tokens and components every screen uses (Settings → Custom themes → Design system shows
them live). Floating composer and approval
surfaces use palette-specific shadows. Native palettes are independent of the
Electron client's custom-theme registry.

The transcript, conversation header and composer share a centered 900 px content
column with matching gutters. Short, narrow windows use a slimmer sidebar and
compact approval controls to retain more conversation space.

Use the sidebar toggle beside the logo and action icons to switch between the session list
and a compact icon rail. The rail keeps session selection and navigation available;
hover a session for its full name, project, provider and status. Search expands the
sidebar and retains your query. Collapse is local to the window and preserves drafts.

Startup and conversation loading have separate progress states. An empty workspace
offers **Start a session** and **Set up an agent**; an empty conversation can focus
your first message. Failed reads offer **Try again** and keep your draft. Ordinary
connection loss reconnects automatically while keeping cached messages visible.
An intentional server pause offers **Reconnect and wake** only when the connection
supports it. Local startup failures explain that the app must be restarted.

Use **Tab / Shift+Tab** to move between enabled native controls, and **Enter or
Space** to activate a focused button. Focus uses the palette accent without
moving the control. Buttons, panels and the composer share softer rounded
corners; hover and pressed colors follow the active palette.

Open **Settings → Appearance** to choose searchable interface and code fonts
from the bundled defaults and fonts installed on your device. Inter and
JetBrains Mono are embedded, so they work on a fresh installation. Text size,
font selections and Reset typography apply immediately and persist locally.
The preview shows both interface text and code; changing palette preserves
your typography choices.

## Embedded local backend

The default Cargo build includes `rust-hub`. These repository targets build and
start the native app with its owned Rust backend:

```sh
make dev                    # same as dev-native-local; ./dev passes arguments through
make dev-native-local       # debug build and launch
make run-native-local       # release build and launch
make build-native-local     # build without launching
make dev-native-local ARGS="--keep-running"
```

`--local` owns the Rust hub, MCP facade and claudemon engine on a dedicated backend
thread. UI commands and events use the in-process hub, including session controls,
launch preparation, configuration and provider projections. There is no separate
Go supervisor or direct-engine bypass in the native backend adapter.

Existing-hub connections remain the no-argument default. `--bus` and `--demo`
do not start a local engine. `--rust-local-dir` selects another isolated owned
backend; both local spellings exclude a remote bus or token file.

Local state is under **Workspacer Native** in the platform's local-data
directory (see [Data folder](#data-folder)). The engine uses allocated loopback
ports. On a first launch of the default install the bus tries port 7895 and
the MCP facade 7897, the ports the Electron app used, so Tailscale sharing and
paired devices set up there keep pointing at the right place; an instance
started with `--rust-local-dir` takes any free port. The port a listener got
is saved (`config/hub-port`, `config/mcp-port`) and reused, so Tailscale Serve
and agents launched earlier keep reaching it after a restart. A stand-in port
taken only because the preferred one was busy (the Electron app is still
running) is not saved: the next launch tries the preferred port again. If a
saved port is busy, the listener takes another one for this run and sharing
does not reach it.
Legacy service-bundle/database overrides and nondefault hub/MCP port flags are
refused; use an isolated directory instead. Cooperating Rust backend owners hold
an exclusive canonical database lease through joined shutdown. An unconfirmed
shutdown retains that reservation until its process exits. The standalone
`claudemon` command does not participate in this sidecar protocol.

Native startup opts into best-effort manual Claude hook installation/retargeting
under the chosen home directory. Managed stream launches retain their driver
telemetry independently. Startup and owned-service failures are shown in the UI.

Closing the window quits by default. `--keep-running` minimizes instead, retaining
the same owner. Explicit Quit shuts down and joins the hub and engine, including
owned provider processes. External/remote services remain externally owned.

For a repeatable startup/catalog/shutdown smoke without launching agents:

```sh
cargo run --locked --manifest-path apps/native/Cargo.toml \
  --no-default-features --features rust-hub --bin native-harness -- \
  rust-probe --directory /tmp/wks-native-smoke
```

Use a fresh directory. The probe uses a fixture home and explicitly disables
account polling, verifies controller/catalog readiness, joins shutdown, and
checks the four actual listener receipts are released. `embedded-probe` is an
alias for this Rust probe and takes the same `--directory` argument. It prints no
credentials, launches no model provider, and does not verify visible GPU output.

### Data folder

The default install keeps everything in one folder under the platform's
local-data directory: `%LOCALAPPDATA%\Workspacer Native` on Windows,
`~/Library/Application Support/Workspacer Native` on macOS and
`~/.local/share/Workspacer Native` on Linux (`$XDG_DATA_HOME` if set).

Preview builds called it `Workspacer Native Rust Preview`. The first launch of
a current build renames that folder (`src/shell/data_dir.rs`):

- If only the preview folder exists, it is renamed with its contents.
- If the new folder exists but is an empty directory, it is removed and the
  preview folder renamed over it.
- If the new folder already holds `state.db` or `config/config.yaml`, or the
  preview folder holds neither, nothing moves and the new folder is used.
- If the new folder holds other files (logs written before the data could
  move) or the rename fails (another copy of the app has the folder open), the
  app keeps using the preview folder for this run.

Nothing is merged and nothing is deleted. Device-local settings (session
names, archives, bookmarks) are filed under a scope key that still contains
the preview path, on purpose, so they stay attached to the same install after
the rename (`RustOptions::settings_scope` in `src/embedded/rust_local.rs`).

### One running copy

One app runs per data folder (`src/shell/instance.rs`). Starting it again brings the
first window forward and exits, instead of failing on the session database's
lock. The running copy listens on a loopback port and records it with a random
token in `instance.json` in the data folder; the only thing a second launch can
ask for is the window. A stale record (after a crash) is replaced.
`--import-electron` refuses to run while another copy is open. Instances with
different `--rust-local-dir` folders do not affect each other.

### Importing from the Electron app

A default install with no data imports the Electron app's `config.yaml`,
profiles, library, jobs, hub state and session database on first launch, plus
its usage history (from Electron's `workspacer.db` into
`config/headless-analytics.sqlite`), so History and Usage keep earlier
records. The Electron app's files are only read.

For an install that already has its own data:

- **Settings → About → Import from the Electron app → Import at next start**
  writes `import-electron.requested` into the data folder. The next launch
  imports and removes the marker first, so a failing import is not retried
  every launch. **Cancel import** removes the marker. The row appears only
  when this machine has Electron data and the app runs as the default
  `--local` install (not `--rust-local-dir`, not attached to another hub).
- `wks-native --local --import-electron` does the same immediately.

Either way the current `config`, `hub`, `state.db` and `chats.db` (the saved
chats) are first moved to a
`…before-electron-import-<time>` folder beside the data folder. If putting the
import in place fails, they are moved back and the app starts with the data it
had. The backup folder is never deleted by the app.

### Phone client

The embedded hub serves the phone client at `/m-next/`; it is compiled into the
app. The older `/remote` and `/m` pages are being retired.

## Remote access over Tailscale

**Settings → Remote** shares the connected hub with your phone over
[Tailscale](https://tailscale.com/download). Both devices must be signed in to
the same tailnet; nothing is published to the internet.

1. **Tailscale HTTPS** runs `tailscale serve --bg <hub port>` on the hub's
   machine, so the hub answers at `https://<node>.ts.net`. HTTPS is what lets
   the phone client install as an app and receive notifications. The hub
   trusts the node's name immediately; no restart is needed. Turning it off
   runs `tailscale serve reset`, which removes **every** Serve handler on that
   machine, so the app asks first.
2. **Pair a phone** makes a pairing link for one access level: Read-only,
   Triage (approve, deny, message agents that ask for permission, interrupt)
   or Full control (also answer questions, start agents and run jobs). Scan
   the QR code or copy the `https://<node>.ts.net/m-next/#pair=…` link. It
   works once, within ten minutes.
3. **Pairing links** lists every link created on that machine. Revoking one
   disconnects that phone immediately.
4. **Phone notifications** lists every device that turned notifications on in
   the phone client: its push service (Apple, Google, Mozilla…), access level
   (or "This machine's token" for a browser using the owner token), last
   delivery and, when deliveries fail, the push service's reason. **Send
   test notification** sends a test to that one device and shows how it went.
   The list is read each time Remote opens (**Refresh** reads it again).

Everything runs on the connected hub as its owner. With `--local` that is this
app. Without it, it is the hub you attached to (for example the desktop app's).
A hub reached with a pairing token, not the owner token, can't change sharing.
If Serve can't be changed yet, the panel shows the one-time fix: the Linux
operator command (`sudo tailscale set --operator=$USER`), or the tailnet opt-in
link Tailscale printed.

A toggled name is saved in `config/hub-trusted-hosts` and trusted again at the
next local start, because Serve keeps running across restarts.

## First slice

Captured during a real Codex round trip through an isolated backend:

![Native client displaying the verified live conversation](docs/live-codex.png)

- Virtualized session sidebar with provider, model, workspace paths and status.
- Selected conversation, selectable Markdown/code, per-message copy.
- Streaming messages, composer drafts per session (kept in the private
  `native-drafts/` folder beside the settings until sent, with half-typed answers), approvals, free-text answers,
  and interrupt controls. Failed/unknown-outcome sends preserve their drafts.
- Reconnection, snapshot reseeding, delta-gap recovery, and stale-response guards.
- `Alt+Up/Down` switches sessions; `Ctrl/Cmd+J` opens the next one that needs
  you (a request, a failure or an unread finish), where `y` allows and `x` denies while no text field has the focus;
  `Ctrl/Cmd+L` focuses the composer;
  `Ctrl/Cmd+Enter` sends; plain Enter inserts a newline; `Ctrl/Cmd+R` refreshes
  (the title bar no longer carries a refresh button; **Retry conversation** and
  **Reconnect and wake** remain where a read failed or the server paused).
  **Settings → Keyboard → Send messages with** switches the composer to Enter
  to send and Shift+Enter for a new line. The choice is saved on this device and
  applies only to the chat composer and New Agent's first message: other
  fields keep their Enter, an open IME composition keeps Enter for the input
  method, and a busy composer neither sends nor adds a line.
- **Sending while the agent works** (a turn running, an approval or question
  open, or a send still in flight): the send key **steers** — the message is
  sent now and the agent reads it at its next step (Claude's next tool
  boundary, Codex's `turn/steer`). **Tab** (with a draft) or **Queue** puts it
  on the hub's message queue for when the turn ends. **Send now**
  (Ctrl/Cmd+Enter when Enter sends, Ctrl/Cmd+Shift+Enter in either mode) has
  the agent read it immediately: Claude sets background work aside, Codex is
  interrupted and takes it as the next turn. The hint line under the composer
  names the keys. While a plan waits, sending keeps the agent planning with
  the draft as the note, and never approves it. Idle, every key is an ordinary
  send and Tab keeps its job.
- **Turn checkpoints.** Under each finished turn that changed files in a git
  work tree, a card says **N files changed +a −d**. It opens to the turn's
  files, and each file opens its own diff (a small turn shows them at once),
  from the snapshots the engine took when the turn started and ended. A turn
  the engine did not record has the same card with the tools' own estimate
  and no diffs. **Restore files to before this turn** first shows what would
  be put back, removed or recreated (and warns about files edited again
  later), then restores on confirm and offers **Undo**. It waits while the
  agent works. A snapshot is of the whole folder: when another session worked
  in it at the time, the card and the restore say **may include work by** it.
  Its diff lines can be picked as in **Changes**.
  The list is read when the session is selected and when its turn ends, then
  again until the last turn is recorded.
- **Slash commands.** Typing `/` at the start of the composer opens a menu of
  the session's commands: Claude's own commands and skills (from its `init`),
  Codex's skills (`skills/list`; they insert Codex's `$name` mention). Typing
  filters it (names starting with the text first, then names containing it).
  `↑`/`↓` move, **Enter** or **Tab** inserts the command and a space, **Esc**
  closes it until the draft changes, and a click inserts too. While the menu
  is open it owns those keys (an IME composition keeps them); once it closes
  (an argument typed, Esc, or no match) Enter sends and Tab queues as usual.
  Enter on a draft that already is the command (`/compact`) sends it.
- The rail at the chat's left edge has a mark for every message you sent; the
  ones in view are brighter. Point at one for a preview, click to go there, drag
  to scrub. Messages the hub sent (fleet wakes, ticket and pull request updates)
  have none, and it covers the messages loaded so far.
- Scrollback retains its position while new text arrives. Jump to latest resumes
  following the conversation.

Sessions on linked machines (hub federation peers) are listed beside the
connected hub's own, keyed `hub:<peer>/<id>` so the same id on two machines
stays two rows. Each carries its machine's name; a filter above the list shows
All hosts, This machine, or one linked machine; a machine that goes offline
keeps its rows, greyed as Unreachable, also when the app starts meanwhile (they
are kept beside the settings: the rows with their titles, no messages). Their controls (conversation, reply,
approve/deny, interrupt, stop, model) are sent as `hub:<peer>/…` with that
machine's own id; anything that would run on this machine's files (Changes,
editor, terminal, attachments, archive, handoff) is off with a tooltip.
Settings → Remote → Linked machines edits the hub's `peers.json` (owner only;
tokens stay in files in the config folder and are never shown). Full theme
parity remains follow-on work.
Transcript rendering is described below.

## Rich conversation display

- Tool calls render as individual expandable cards; expansion follows the call
  ID across refreshes. Results attach to their call IDs, including empty results
  and failures. Expanded calls show syntax-highlighted commands, reads, and
  before/after or unified-patch previews. Copy retains the recorded payload;
  History keeps full pageable input/output when live previews are shortened.
  Skill, subagent and workflow calls have specialized labels and use reported
  inventory/status when the connected backend supplies it.
- User messages preserve literal text. Assistant messages retain Markdown/code.
  Chat links route through one classifier (`src/conversation/links.rs`): `http`/`https` open
  the system browser; any other scheme is refused with a visible notice. File
  links (Markdown, HTML cards, tool file targets, image thumbnails) resolve
  relative paths against the session's cwd, keep `:line[:col]`, `:a-b` and
  `#L12` anchors, and open the file editor: syntax-highlighted, editable,
  searchable (Ctrl+F) source with line numbers (≤1 MiB, ≤50,000 lines), or
  the image (≤2 MiB source, shown at ≤2560 px, read-only). Files are read and
  saved by the connected hub on the machine that runs the session, never on
  this client's disk, so a remote hub's paths are never opened or written
  locally; `~`, foreign `file://` hosts and relative paths without a cwd are
  refused.
  Markdown images render as labels, not client-side loads. HTML cards keep
  only `a href` web/file destinations and `img src` session image files (a
  label, never loaded); other schemes, remote images and every other
  attribute are dropped by the sanitizer.
  Markdown follows the desktop chat (`components/markdown.tsx`): bold/italic in
  the bright text color over dimmer body copy, accent inline code in the mono
  font, accent bullets, underlined h1/h2, and bordered code blocks with a
  language header. Code uses GitHub Dark/Light Default colors (as desktop does)
  and a Nord palette under Nord, and recolors when the appearance changes.
  Image attachment markers and mentioned image paths load host-backed thumbnails.
  Missing/unsupported previews leave the original text visible.
  File paths written in plain chat text (`src/ui/chat.rs:42`, `/etc/x.conf`,
  `./run.sh`) and whole inline code spans (`` `package.json` ``) are links too,
  opening in the file viewer like a written link: Markdown rendered, images
  shown, everything else as source, at the `:line` when one is given. The
  detector (`src/conversation/path_detect.rs`, a port of desktop `lib/filePathDetect.ts`)
  is lexical and conservative: prose needs a separator and a file-like name,
  and URLs, domains, globs, flags and directories never link. Relative paths
  resolve against the session's working directory on click.
  Tool output links the locations tools print, opening at their line:
  `--> src/main.rs:3:5`, `src/a.ts(12,5)`, `Program.cs(7)`,
  `main_test.go:42:`, stack-trace `(src/a.test.ts:9:3)` and search hits
  (`path:line:`), relative to the tool's own working directory when it
  reported one.
  Commit hashes (7–40 lowercase hex with a digit and a letter; in tool output
  only first on a line or after `commit`) open Changes on the commit list
  with that commit's patch. `#123` in chat text opens the issue or pull
  request in the repository of the session's linked pull request (a work
  item on Azure DevOps); without a linked pull request a notice says so.
  Hovering any link shows where it goes in a status line above the
  composer. Right-click offers Open, Copy path, Copy path:line, and for files
  that exist on this computer Open in default app and Show in folder; web
  and reference links offer Copy link, commits Copy hash. Esc, clicking away
  or switching sessions closes the menu.
- The file viewer (`src/ui/workspace/file_viewer.rs`) is one pane per window shown
  three ways, identically for source, images and Markdown and in its
  loading/error states. When the window leaves the conversation at least
  400 px beside it, the viewer slides in from the right as a docked panel and
  the chat stays usable: keys follow focus, so with the viewer focused no
  workspace shortcut (Ctrl+Enter send, session navigation, Ctrl+L) acts and
  typing never reaches the composer, while a focused composer sends normally.
  Content arriving while a draft is being typed does not take the keyboard;
  otherwise new content takes focus. Esc inside the viewer, or ✕, closes it.
  Narrower windows show it as a modal sheet sliding over the conversation:
  focus stays inside it, workspace shortcuts are inert, and keys aimed behind
  it are dropped. Esc, ✕ or the backdrop close it and return focus.
  **Pop out** moves the viewer, with its file, mode and Back history, into a
  separate resizable window that owns its own keyboard and focus (Esc there
  stays with the editor's search). New file links then open in that window,
  which survives switching sessions; its links still read through the owning
  session on the connected hub. **Dock** (or the window's own close button)
  brings it back beside the chat; ✕ closes it. Closing the main window quits
  as before and closes a popped-out viewer with it.
- **Editing and saving.** The source is editable. A dot beside the title and
  "Unsaved changes" mark edits; **Save** (Ctrl/Cmd+S) writes them through the
  owning hub (`fs.compareWrite`) only if the file still holds what the editor
  loaded, then reads the file back to confirm. The host checks and writes under
  an OS file lock shared with ordinary `fs.write` calls, so competing editor
  saves cannot both replace the same base. Older hubs refuse the save; update
  the hub to enable editing. If the file changed, nothing is written:
  **Overwrite**, **Reload from disk** (drops your edits) or **Keep editing**.
  A file that can no longer be read (moved, deleted) offers Overwrite to write it
  there anyway. Opening another file, a new chat link, ✕/Esc/the backdrop,
  main-window close and Quit (Ctrl+Shift+Q / ⌘Q) all ask **Save / Discard changes /
  Keep editing** first. Switching sessions keeps the editor; Pop out and Dock
  carry unsaved edits and in-flight saves. Saves are limited to 4 MiB.
  The host lock coordinates Workspacer writers, including separate hub
  processes; programs that ignore advisory locks can still race a save.
- **Files.** The folder button in the title bar (Ctrl/Cmd+Shift+E, `g f`)
  opens the editor on the selected session's folder with a file explorer
  beside the source; the editor's own folder button shows or hides it. Folders
  are listed lazily by the hub (`fs.listEntries`), one request at a time, and
  cached for the window. Every file is listed, tracked or not, except `.git`;
  git-ignored entries (build output, dependencies) are hidden until **Show
  ignored**, and the tree says so. A hub older than this option keeps hiding
  them. Choosing a file opens it in the same editor, docked, as a sheet or in
  its popped-out window, so the explorer works as a small editor window.
- **Search in files.** The field above the tree (Ctrl/Cmd+Shift+F, or "Search
  in project" in the palette) finds text in the project's files with
  `search.project`; the hub needs nothing installed for it. Matches replace the
  tree, grouped by file; ↑/↓ and Enter, or a click, open one at its line.
  **Aa**, **ab** and **.\*** match case, whole words and a regular expression.
  Dotfiles are searched, git-ignored files only with **Show ignored**, and
  `.git` never.
- `.md`/`.markdown` files (any case) open as a rendered document with a
  **Preview / Source** toggle (Ctrl+Shift+V). The preview uses the chat's
  Markdown renderer at a 760 px reading measure: headings, paragraphs, lists,
  task lists, quotes, tables, syntax-highlighted fences and inline formatting,
  virtualized for scrolling, selectable, with arrow/Page/Home/End/Space
  scrolling. Ctrl+F in the preview switches to the source and searches it. A
  line-anchored link (`README.md:40`, `#L40`) opens the source at that line;
  the toggle still offers the preview. Links inside the document go through
  the same classifier against the *document's* folder on the session's
  machine (not the session cwd): files and images open in the viewer (with
  Back), web links open the browser, other schemes show a notice in the
  viewer, `#heading` links (GitHub slugs, including `name.md#heading` for the
  same file) scroll to the heading, and same-file line links switch to the
  source without re-reading. Documents over 256 KiB open as source with a
  notice, because the renderer's first parse runs on the UI thread.
  A link to a heading of another document (`setup.md#install`) opens that
  document at the heading once it has been parsed, or says the heading is not
  there. YAML front matter shows as a labelled `yaml` block. Footnotes are
  numbered in the order they are first used; each reference links to a
  Footnotes list at the end. The document's own image files (up to 12) are
  read from the session's machine and drawn inline, scaled to the column;
  clicking one opens the image viewer. Images at web addresses stay labels:
  opening a document fetches nothing from the network. The source view,
  saving and line links always use the file as written
  ([capture](docs/ui-document-preview.png)).
  Limitations: math and Mermaid show as their source (there is no typesetter
  or diagram layout to draw them with); raw HTML renders through the
  component's limited HTML subset.
- Sent messages remain visibly provisional — the user's bubble after the
  transcript's last message — until a new authoritative user turn acknowledges
  them. The line under the bubble says how it went: **Sending…**, **Sent · the
  agent reads it at its next step** (steered mid-turn), **Sent now**, or
  **Waiting for this turn to end** only when the daemon itself reports holding
  it; this line never calls a steered message queued (its receipt may, once
  its turn in the transcript has one: **Queued by the agent**, below). Failed
  or uncertain sends preserve the existing draft behavior; acceptance alone
  does not remove the provisional bubble.
- **Message queue.** The hub owns each session's queue (`sessions.queue*`;
  every client edits the same one) and sends the head entry when a turn ends,
  never over an open approval or question. While it holds anything, a panel
  docks above the composer, below the other dock cards: each entry with its
  number and first line (**More** shows it all), **Move up/down**, **Edit**
  (inline; Enter saves, Shift+Enter adds a line, Esc cancels), **Send now**
  and **Remove**, plus **Clear all**. Every control is a Tab stop. A stopped
  session's queue can still be tidied (remove, reorder, clear, dismiss,
  resume); adding, editing and sending need a live session. A paused queue
  shows the hub's reason and **Resume** (`sessions.queueResume`); adding,
  editing or reordering keeps it paused, and only Resume or a Send now lifts
  it. A send whose delivery is unknown shows as **May have been sent** with
  **Dismiss** and **Send again** (queue it anew, then dismiss; the notice
  reads **Queued again**, and a timed-out attempt says its outcome is
  unknown). It is never resent automatically, and when the hub's
  200-character preview may be cut, **Copy to composer** replaces Send again;
  only Dismiss (or Clear all) acknowledges it.
- **Editing a queued message** saves against the text the edit started from
  (`expectedText`), exactly as typed: an untouched edit sends nothing, and the
  editor closes only once the hub accepts the save. If another client changed
  the entry meanwhile, your text stays with theirs shown and **Overwrite** /
  **Discard mine**. A refused save, or an entry sent or removed elsewhere
  while you edit it (worded by which, when the transcript shows it sent),
  keeps your text with **Queue as new**, **Copy to composer** and
  **Discard**. Each session keeps its own edit across switching away.
- **Questions that don't block** (Codex `request_user_input_async`) are a card
  in the transcript where they were asked: each question with its options and
  a typed answer (typing wins over a choice); half-written answers stay with
  their session. The agent keeps working and the composer stays usable.
  **Send answer(s)**, Enter in an answer or Ctrl/Cmd+Enter inside the card
  (never the composer's draft) sends the answered questions as one
  ordinary message (steering a running turn) in Codex's own reply envelope;
  the card then reads **Answered** with the answers. The reply reads as its
  answers in the transcript too, and marks its card answered after a reload
  while it is in the loaded conversation (older replies leave the card
  unanswered). History and child transcripts show the card read-only.
- **Driver notices** (the daemon speaking, not the agent — e.g. an MCP server
  asking for input Workspacer cannot show) are subdued info rows, never merged
  into the agent's text around them.
- **Task list.** The newest plan (TodoWrite, Claude's TaskCreate/TaskUpdate/
  TaskList, Codex's plan tool; or the session row's plan when the transcript
  window holds none) is pinned under the title: **Tasks n/m done** with the
  running step, folding to that one line. It opens while work remains (not in
  short windows) and a finished list starts folded; your choice holds while
  steps tick off and resets when the list itself changes. In the transcript
  each update is a one-line **Task list updated · n/m done** marker that opens
  to the list as it was — history stays, without a full checklist per update.
- Opening or switching to a conversation lands on the latest message and follows
  new output; scrolling up pauses following and **Jump to latest** resumes it.
  Reading positions are not remembered between visits (matching desktop).
- Each turn has a changed-files summary. Observed live turn completion captures
  repository counts; historical turns and unavailable/committed files use clearly
  labelled estimates from successful tool calls. Captures are client-local and
  bounded, like Electron's transient snapshot cache.
- Fleet wakes show worker links, reply prefills and result/escalation blocks,
  with the complete original wake available. Reply actions preserve your draft.
- Closed assistant `wks-html-card` fences render inert native text/tables and
  explicit **Open worker**, **View diff**, and **Prefill** buttons. Worker actions
  validate the parent relationship; diff reads use the existing owner-validated
  service. Prefill never sends. CSS, JavaScript and browser-only HTML are not
  executed; the required fallback text remains readable. Tool output and user
  text never activate response-card actions.

Live chat retains its 2,000-row / 4 MiB budget, including tool payloads. History
uses the same message renderer and retains full server-provided tool inputs and
outputs. Long text is paginated as literal text instead of splitting Markdown
fences into misleading fragments. The server's existing retention/frame limits
still apply.

For a repeatable visual fixture without an agent or model call:

```sh
cargo run --locked --bin native-harness -- serve --bind 127.0.0.1:17996 --sessions 3 --turns 0 --rich-transcript
# In another terminal:
cargo run --locked --bin wks-native -- --bus ws://127.0.0.1:17996/bus
# Linux/X11 automation against that fixture:
python3 scripts/smoke.py --bus ws://127.0.0.1:17996/bus --session demo-0000 --no-input --scroll-pages 10
```

Choose **Dark**, **Light**, **Nord**, **Tokyo Night**, **Catppuccin Mocha**,
**Catppuccin Latte**, **Gruvbox** or **Everforest** under **Settings →
Appearance**. The Omarchy ports take their UI, syntax, diff and selection
colors from `/usr/share/omarchy/themes/<slug>/colors.toml` and each theme's
editor conventions; a few values are darkened or brightened where the
originals fall short of the native contrast checks (see `appearance.rs`).
Omarchy itself is not required and the system theme is never read or changed.
Text selection is translucent and drawn beneath the glyphs, so selected code
keeps its syntax colors in every palette.
Switching applies immediately to the chrome, brand mark, conversation, inputs,
and Markdown/code theme without changing sessions or composer drafts. These
palettes follow the Electron themes (Light uses a darker warning color for
readability). The choice persists in `workspacer/native-theme.json` under
`XDG_CONFIG_HOME` (otherwise `~/.config`) or `APPDATA` on Windows. This is a local
client preference, separate from the hub's `config.yaml`. An unreadable or invalid
preference falls back to Dark with a startup diagnostic; failed saves are shown
in Settings while keeping the selected theme active for the current run.

The brace-and-cursor mark and work{spacer} wordmark follow `components/Brand.tsx`.
Controls retain text labels, and native platform monospace fonts render the mark.
**Settings → Appearance → Match system** follows the system's light or dark
setting, at startup and whenever it changes. It keeps one theme for each: the
theme you pick while the system is light is used for light, and the one you
pick while it is dark for dark (Light and Dark until you pick). Wearing one of
your own themes turns it off, since a custom theme is one look for both. On
Linux the setting comes from the desktop portal's colour scheme. Themes made in
the Electron app are not imported; make them again under Settings → Custom
themes.

## Projects, settings, and keyboard navigation

**Projects** are the connected hub's shared project registry (`config.yaml`
`projects`, the same list the desktop app uses): pinned projects first, then by
when they were last used, plus folders your sessions run in and any older
device-only bookmarks. **Pin project** saves an absolute path to that registry
without creating a folder or launching an agent; pinning needs an operator
connection, and when the hub refuses it you can keep the path on this device
instead. A launch that the hub acknowledges marks its project recently used.
**Forget** removes only projects that hold nothing but a pin or recency stamp;
projects with names, scripts or workflows are managed in Workspacer Settings →
Projects. Paths are interpreted on the hub, not checked against the client's
filesystem. Sessions belong to a project by their working directory.

**Edit name and icon** (the palette button on a project row) sets the
project's identity in that same shared registry, in the desktop's own fields:
`label` (display name), `icon` (an emoji or one or two letters) and an icon URL
(`favicon`). The hub downloads the URL once (`ui.downloadProjectIcon`:
http(s) image types up to 2 MiB) and records its content-addressed copy as
`iconFile`; native reads that copy through `ui.asset` and draws it, scaled to a
small PNG, in place of the emoji/initials. SVG icons keep the emoji/initials
mark here. A failed download saves nothing. The name and icon show on
Projects, in New Agent, in the chat title and on sidebar rows, and in the
desktop, phone and terminal clients that read the same registry. Every alias
of the directory is updated together, colour/workflow/pins are kept, and
**Reset** removes the fields rather than storing empty values. The registry is
read on every connection so names and icons appear without opening Projects.

Opening a project filters the session sidebar to that project's sessions and
opens one of them (or the New Session form when it has none); **All** clears the
project filter. A project can run any number of agents: every project row has
**New session**, the sidebar's project filter has **+**, and `n` on a highlighted
Projects row does the same. Each opens the New Session form on that folder even
when agents already run there; nothing launches until you confirm the form.
The sidebar search matches session names/paths and project paths. Keyboard
navigation follows the filtered list and keeps the highlighted row in view.

**Settings** has a category rail in three groups: this app (General, Appearance,
Custom themes, Chat, Keyboard), agents (Providers, Assistant, Background) and
connections (Integrations, Remote), then About. The rail and the search box (`/`)
stay in view while the cards scroll. Most cards say whether their
settings are kept on this device or in the hub. Search filters every preference across categories by title, description and keywords; `j` / `k`
step through categories in Normal mode. Keyboard preferences, default
provider, and older device-only project bookmarks persist in `workspacer/native-settings.json`
next to `native-theme.json`. These are local client preferences; the shared hub
configuration and running agents are unaffected. Missing settings use defaults;
invalid files produce a startup diagnostic. Save errors are shown in the view.

**Settings → Background → Saved chats** sets how long the connected hub keeps chats
(forever unless you choose a number of days) and their tool output (90 days to start
with), whether chats are backed up before they expire, and backs up or imports chats
now. Keeping less first says how many chats would go and asks. Linked machines keep
their own settings, and a hub from before them shows no such group.

Vim navigation is enabled by default. The sidebar shows **NORMAL** when navigation
has focus and **INSERT** when a text field has focus. Text fields retain ordinary
editing; this is Vim-style app navigation, not a modal text editor.

| Keys | Action |
| --- | --- |
| `Esc` | Leave a text field; press again to return to the conversation |
| `j` / `k` | Next / previous session, project or settings category |
| `gg` / `G` | First / last session or project |
| `i` | Focus composer, the New Agent project search (or task), or saved-project path field |
| `/` | Focus the sidebar filter, or settings search in Settings |
| `g p` / `h` | Projects |
| `Enter` / `l` | Open the highlighted project |
| `g s` | Settings |
| `g c` | Conversation |
| `n` | New session in the highlighted project (Projects) or the filtered/open project |
| `Ctrl+U` / `Ctrl+D` | Scroll conversation by half a window |
| `t` / `v` / `a` in Settings | Cycle theme / toggle Vim / switch default agent |
| `Ctrl/Cmd+P` | Projects, including with Vim disabled |
| `Ctrl/Cmd+,` | Settings, including with Vim disabled |
| `Ctrl/Cmd+Enter` | Send, start the agent, or pin the focused project-path field |
| `Enter` / `Shift+Enter` | With **Send messages with Enter**: send (or start the agent) / new line in the composer |
| `Tab` | While the agent works, with a draft: queue it for the turn's end (not during an IME composition) |
| `/` then `↑`/`↓`, `Enter`/`Tab`, `Esc` | Composer command menu: move, insert, close |
| `Ctrl/Cmd+Shift+Enter` (or `Ctrl/Cmd+Enter` when Enter sends) | While the agent works: send now |
| `Ctrl/Cmd+Shift+E`, `g f` | Files: the editor on the selected session's folder |
| ``Ctrl/Cmd+` ``, `g t` | Show or hide the selected agent's terminal |
| `Ctrl/Cmd+Shift+B`, `g b` | Show or hide the browser |
| `Ctrl/Cmd+S` | Save the file in the editor |

The existing `Ctrl/Cmd+N`, `Ctrl/Cmd+L`, `Ctrl/Cmd+R`, and `Alt+Up/Down` shortcuts
remain available. Settings and Projects never send a hidden composer draft.

[Projects preview](docs/ui-projects.png) · [Settings preview](docs/ui-settings.png)

## Everyday workflows

The conversation stays the main workspace. **Changes**, **History**, **Session…**,
and **Model…** open secondary views without sending or discarding the composer draft.
At short window sizes, the approval command stays visible while full details can
be expanded, and attachment controls share the composer action row.

- **Session history** lists every session the hub knows, grouped by project.
  A session in a subfolder of a saved project counts toward it (the most
  specific saved project wins); a worktree checkout counts toward the repository
  it was made from: the live fleet's lineage when it knows the session, else the
  path (Claude Code's `<repo>/.claude/worktrees/…`, or the hub's
  `<worktreeRoot>/<repo>/…` matched to a project or folder of that name). Other
  folders group by themselves. Groups and their rows are ordered by latest
  activity; each header shows the project's mark, name, path, last activity and
  count, and folds on click (**Collapse all** folds every group). A group shows
  six rows, then **Show more** adds 25 at a time, so nothing is silently cut off.
  The page's own search field (focused on open, or `/`) matches name, project,
  folder, provider, model and id, case-insensitively, every word; groups without
  a match hide and headers read “2 of 9”. A search opens every group with a
  match, and it composes with the **All sessions / Archived** toggle. ↑/↓ (or
  `j`/`k`, `g g`/`G` in Vim mode) move a highlight and Enter opens it; `Esc`
  clears the search, then leaves the page. The logic lives in
  `src/sessions/history.rs`. Open reads an existing conversation; Resume opens a launch
  form with its identity, known model/context, and Ask permissions. Creation is
  explicit. Claude and Codex resumes are supported.
  **From a terminal** lists the conversations started with plain `claude` or
  `codex` outside Workspacer (`sessions.outside`), newest first and found by the
  same search; **All sessions** says how many there are. **Continue** (or Enter)
  goes on in a copy (`launch.continueOutside`) with this device's default access
  for that provider; the original is never written. Shown only when the hub has
  both methods and this connection may call them, and only for the hub's own
  machine, not its linked ones.
  The hub saves the chats of earlier Claude and Codex sessions from their transcripts by
  itself; the page says how far it is (`sessions.chatImport`), names the ones it
  could not read, and has it look again (`sessions.importChats`).
  A message written to a paused session resumes it. For a paused manager or
  Lookout conversation the hub does that, or passes the message to the one that
  took its place, which this window then opens.
  If the session stops before the agent read the message, it comes back to that
  session's composer with what it carried, and the notice says whether it was
  not read or nothing shows it.
  **Session…** renames, archives/restores, and offers a confirmed **End session**;
  Interrupt remains a separate control. Names are saved on this device, scoped
  to the connection; where the hub offers `sessions.rename` the name is also sent
  there, so every client shows it and a Codex session's own thread is renamed
  (a hub without it leaves the device name and says so). Archives are the hub's shared `sessionArchive` document, so a
  session archived here also leaves the web sidebar (and the other way round);
  against an older hub without it they stay on this device, and device-only
  archives move to the hub the first time it offers one. Archiving does not stop
  an agent or delete history.
- **Changes** is a Git-style review: the diff fills the page with old and new
  line numbers, hunk headers, added/removed tints and +/− counts, and the
  repository's files sit on the right. **Branch** lists everything the branch
  changes compared with its base, committed or not (`git.branchChanges`,
  `git.branchDiff`); a dot marks a file with uncommitted changes. The base is
  the open pull request's target, else the closest of the default branches and
  the commit the agent's worktree started from; **vs main ▾** picks another.
  Changes opens here when the branch has commits its base lacks, otherwise on
  Changed, and on the view you picked for that folder after that. A hub that
  cannot compare branches shows no Branch view. A diff read again after a turn
  keeps your place in it. **Changed** lists `git status` with
  status letters (M, A, D, R, ?, U); choosing one shows its diff (the working
  tree when it has unstaged changes, with an Unstaged/Staged switch when it has
  both; untracked files diff against nothing). **Files** shows the whole
  project tree from the repository root (`git.status` reports the root; an
  older hub falls back to the session folder), with changed files and the
  folders holding them marked; choosing any file opens it in the editor, as
  does **Open in editor** on a diff. Paths are joined under the repository root
  and refused if they would leave it; the hub still contains every diff and
  read. This is working-tree state, including edits outside the selected
  session, not an attribution claim. Diffs show up to 20,000 lines, scroll
  sideways for long lines, and say when they are cut short.
  Under **Changed**, each row's **+**/**−** stages or unstages that file
  (`git.stage`/`git.unstage`), **Stage all**/**Unstage all** cover the whole
  repository, and the commit box below commits what is staged (**Commit N
  staged** or Ctrl/Cmd+Enter; `git.commit`). **Push ↑N** appears when the
  branch is ahead of its upstream; a branch with none yet (an agent's fresh
  worktree branch) offers **Publish branch**, which pushes and tracks it.
  `git.push` always publishes the checked-out branch under its own name
  (`git push [-u] <remote> refs/heads/<b>:refs/heads/<b>`, never forced, the
  same path as Create pull request), never to an upstream that names another
  branch (a branch made from `origin/main` does not push onto main); the
  remote is `branch.<b>.pushRemote`, `remote.pushDefault`, the upstream's
  remote, `origin`, then the only remote, and `-u` is added unless the
  upstream already names the branch, so a branch made from `origin/main`
  tracks `origin/<b>` afterwards (the notice says "Now tracking …"). A
  detached HEAD is refused. **Pull ↓N**
  appears when the branch is behind; it only fast-forwards (`git.pull`,
  `--ff-only`), so a branch that moved both ways is told to rebase or merge in
  a terminal. **Discard…** in a diff's header throws away that one file's
  unstaged changes (`git.discard`: a tracked file returns to its staged
  content, an untracked one is deleted, reading **Delete…**); it arms on the
  first click and acts only on **Discard changes**/**Delete file**. Folders
  and path-less discards are refused by both hubs.
  Part of a file: a hunk's heading in an uncommitted diff has **Stage** and
  **Discard** (**Unstage** on the staged side), and lines picked there offer
  **Stage lines**, **Discard lines** or **Unstage lines** (`git.applyLines`).
  They discard at once. Every discard leaves a line above the diff with
  **Undo** (`git.undoDiscard`), the last one first; it says so when the hub kept
  nothing (a file over 64 MB). One that cannot be undone has another file's last
  discard beside it, and **Dismiss** lets go of one line only. The hub refuses a diff that is no longer the file's, and the page
  reads it again. Hidden for a diff that was sent cut short, and on a hub
  without these methods. Every write re-reads the
  status and a landed commit clears the box. When
  the reviewed agent finishes a turn, the status (and an open commit list) is
  read again, so the page never shows what was true before it worked. **Commits** lists the last 50
  commits (`git.log`), marking the ones not pushed yet; choosing one shows its
  whole patch (`git.commitDiff`) in the diff panel. **Hide files** in the header
  gives the diff the full width; the choice is kept on this device. The status
  is parsed once per answer and both lists are virtualized, so a large working
  tree stays responsive, and a refresh keeps the last list on screen until the
  new one arrives.
  Click a line of a diff, or drag (Shift+click) for a range in its hunk, for
  **Quote in message** (its place and text, above the session's draft),
  **Copy** and **Open in editor** at that line.
  **+** beside a line (drag or Shift+click for more) writes a **comment** on it:
  Ctrl/Cmd+Enter saves, Esc closes and asks before losing words. Comments are
  listed by file under the files, belong to the session under review, and are
  kept on this device (`native-review-comments/` beside the settings). **Add to
  message** puts all that wait above the session's draft as one card; once sent
  they stay in the list, dimmed, until **Clear sent**. When a diff changes, a
  comment follows its lines, or reads **Outdated** when they are gone. Without
  a session that can take a message the button is **Copy**.
- **Background tasks.** When the agent runs work beside the conversation
  (a `run_in_background` shell such as a dev server, an async subagent, a
  teammate, a cloud agent or a workflow), a chip with the number still running
  appears in the title capsule. It opens a panel in the same right-side slot as
  the file viewer (docked beside the chat when there is room, a sheet over it
  otherwise; the viewer takes the slot back when it opens a file). Each row
  shows the kind, what it runs, status, elapsed time and, for a running shell,
  its pid. Choosing a shell or workflow opens its log, read by the hub from the
  task's own output file (`sessions.taskOutput`, by task id; no path is ever
  sent): the tail first, then once a second from where the last read stopped,
  keeping the newest line in view until you scroll back up (**Follow** jumps
  back). The client keeps the latest 1 MiB and says when earlier output is not
  shown. Under the log, a proven process shows its pid, liveness, CPU and
  memory for its whole process tree. Choosing a subagent opens its
  conversation as the chat, like the sidebar's child rows. **Stop** asks first,
  then sends Claude Code's own `stop_task` request (`sessions.taskStop`); it
  never signals a process, and the list updates when the CLI reports the task
  ended. Task details come from Claude's stream transport and from Codex,
  whose background terminals list as shells (`codex-<pid>`) with their logs;
  stopping one asks Codex to terminate it, which needs its experimental API
  opt-in (the refusal says so otherwise). A Claude PTY session shows only the
  count, and the panel says so. The panel has no pop-out window.

  A pid is shown only when the daemon proved it on Linux: exactly one direct
  child of the session's own `claude` process has the task's output file as
  its stdout, it started no earlier than shortly before the task appeared,
  and the parent, start time and stdout are re-checked before every use, so a
  recycled pid never matches. On macOS and Windows no pid is shown.
- **Terminal.** The terminal button in the title bar (Ctrl/Cmd+\`, `g t`)
  opens the selected agent's own interactive shell under the conversation:
  the hub starts its login shell in the agent's folder (`terminals.create`)
  and streams it (`sessions.attachTerminal`, `pty.bytes.<id>`); keys,
  paste (Ctrl+Shift+V) and resizes go back to it. Each agent has one shell.
  Hiding the terminal keeps it running; reopening the agent's terminal, or
  selecting that agent again while the panel is open, re-attaches to the same
  shell and replays its screen. A restart of this client re-attaches too (the
  agent → shell pairing is remembered per hub under `native-terminals/`).
  While the terminal has focus every key goes to the shell, except
  Ctrl+\` (hide), Ctrl+Shift+C/V (copy screen / paste), Ctrl+Shift+E
  (files), Ctrl+Shift+F (search) and Quit. **Pop out** moves it into a resizable window of its own (its keys
  are its own); **Dock under the chat** brings it back. Restart ends the shell
  and starts a new one in the same folder. Shell sessions never appear in the
  session list. Scrollback keeps 5,000 lines (mouse wheel; full-screen
  programs get arrow keys). Copy takes the visible screen; there is no mouse
  selection or mouse reporting yet. ANSI colours follow the selected theme.
  Typing costs a redraw of the terminal only: the grid is painted from a
  per-cell glyph cache (no text is shaped or laid out per key), a delivered
  key does not republish the app's view, and the rest of the window is reused
  while only the docked terminal changes (see `MainView` in `src/ui.rs`).
  **Settings → General → Default terminal shell** picks what new agent
  terminals start: the hub's default, or one of the shells installed on the
  hub's host as the hub lists them (`terminals.shells`): PowerShell,
  PowerShell 7, Command Prompt, WSL and Git Bash on Windows; bash, zsh and fish
  elsewhere. It is the hub's shared `terminal.shell`, the same setting desktop
  Settings → Terminal edits, so it follows the hub (a remote hub lists its own
  shells), is saved through `config.save` on the owner's own connection (it
  is argv[0] of a host process, so anyone else's save drops it and the
  readback check reports it) and is checked on readback. The controller reads it fresh before
  every `terminals.create` and sends it as `shell`; the hub still refuses
  anything that is not one of the host's login shells. Shells already running
  keep theirs; Restart starts the new one.
- **Browser.** Agents have a browser of their own (the hub's headless Chromium,
  see [`docs/architecture/browser.md`](../../docs/architecture/browser.md)); the
  pane shows the selected session's, and with no session selected your own.
  Open it with the title bar's action, `Ctrl/Cmd+Shift+B`, `g b`, or
  **Open your own browser** in the palette. It never opens by itself: a session whose
  agent is using a browser gets a small **Browser** entry in its title bar and
  a globe on its row. The pane docks beside the chat, below it in a tall
  window, or in its place in a narrow one, and pops out into its own window.
  - Click the page to give it the keys (it gets a frame in the accent color).
    `Ctrl/Cmd+Shift+B`, ``Ctrl/Cmd+` `` and `Ctrl/Cmd+Shift+E`/`Q` stay the
    app's; `Ctrl/Cmd+L`, `R`, `T`, `W` and `Alt+Left/Right` work the pane.
    Pointing at an agent's page sends nothing; clicking into it takes over.
    Paste sends the text copied on this machine. What the page copies stays on
    the hub's side.
  - Page size: your own browser fits the pane; an agent's keeps the size it
    has until you pick **Fit pane**, **Desktop** or **Phone**.
  - A new site an agent wants is asked over the page (**Allow once**, **Always
    allow**, **Don’t allow**), and by notification while the pane is closed.
  - **Recordings** lists the agents' runs: play at 1×, 2× or 4×, drag the
    scrubber or pick a step to seek (`Space`, `Left`, `Right`), delete one or
    all. **Settings → Integrations → Browser** turns recording off, sets how
    many days they are kept, the Chromium path, and the sites allowed or
    refused for good.
  - Frames reach only the pane: they skip the published view, the newest
    replaces any not yet drawn, decoding is off the UI thread, and each
    replaced picture's texture is freed (`examples/browser_frames.rs` measures
    it). A local web link's menu and an agent's offered page have **Open
    here**.
- **Boards.** A page an agent publishes gets a card in the chat, also in
  Simplified chat; **Open** shows it in your own browser pane (or the system browser
  when the hub has no Chromium). It wears the theme on screen; reload an open
  page after changing it. **Settings → Integrations → Boards** sets font, width and
  spacing, shows a sample, and opens your stylesheet and rules files; the
  palette's **Boards** lists every page, to rename, keep or delete. Boards nobody
  opens or updates expire after 30 days, or as set there. See
  [`docs/architecture/boards.md`](../../docs/architecture/boards.md).
- **Provider setup** is available in Settings, the welcome state and the launch form.
  It reports installed CLIs and allows an explicit connection check (which may use
  provider allowance). A missing CLI's card shows its vendor's install command with
  **Copy**, **Install guide** and **Run in terminal**; a CLI the check finds signed
  out gets **Sign in**, which runs its own login. Both open a terminal window on
  the hub's machine, only on a click, and setup is read again when it ends.
  **Recheck** reads the login shell's `PATH` again and looks in `~/.local/bin`, so a
  CLI installed while the app is open is found. A start refused for a missing CLI
  offers **Provider setup**. While no default provider was chosen in Settings, new
  sessions start with an installed one. A setup detour preserves a
  pending resume. Local mode offers a native project-folder picker; remote paths
  remain paths on the hub machine.
- **History** browses the server’s retained conversation in pages of 50 chunks.
  Long messages are split on UTF-8 boundaries into labeled 32 KiB parts instead of
  silently losing their beginning. The snapshot is independent of live chat.
  Server-trimmed history is labeled; this cannot recover events the server no
  longer retains. History responses use the existing 16 MiB bus frame limit.
- **Usage limits.** When the session's account spends its 5-hour or weekly
  window (status-line `fiveHourPct`/`sevenDayPct` at 99.5% or more), a card
  says which and when it resets, with **Continue with Codex…** (or Claude…),
  the existing handoff, and **Wait for the reset**, which hides it until that
  window or reset changes. Short of the limit, the provider's own warning
  (`rateLimitWarning`) shows as one line. `native-harness serve
  --plan-and-limit` stages this card and a finished plan for captures.
- **A finished plan reads as a plan.** When Claude asks to leave plan mode
  (`ExitPlanMode`), the approval card renders the plan as Markdown in a
  scrollable panel, with **Approve plan** and **Keep planning…**; the latter is
  a deny with your note, so Claude revises the plan from your feedback.
- **Deny with note…** on a Claude or Codex approval card opens a one-line box:
  Enter (or **Deny and tell it**) denies the tool and hands the agent your note
  (`sessions.approve` with a `reason`; Claude's stream deny message or PTY hook
  block reason; Codex declines and then receives the note as a user message,
  `Denied …: note`, which shows in the chat like any other), so it can change
  course. The composer draft is untouched, and the box closes when that
  approval is resolved.
- **Decisions are bound to the card you saw.** Allow, Deny, Approve plan,
  Deny with note (the card it was opened on; the box closes if the card
  changes), the question card's Send (the card the picker was built for; the
  same words on a new card start fresh) and its composer answer carry the card's id
  (`pendingRequestId`, sent as `requestId`). If another card replaced it before
  the decision arrived, the hub refuses it (409); nothing is resent, the notice
  says the request changed, and the current card is read again and shown.
- **Always allow.** When the agent offers session-scoped grants
  (`pendingApproval.alwaysOptions`), the card shows one button per grant in the
  hub's exact words, such as **Always allow Bash(npm test:*) this session** or
  **Allow all edits this session**, beside **Allow once**. Choosing one allows
  this request and grants exactly that option (`sessions.approve` with
  `decision: "yes"`, `alwaysOption` and `requestId`). There is no generic
  "Allow all" button: the hub now treats a bare `"always"` as a plain allow.
  An "Allow all edits" grant changes the CLI's own mode, which the title chip
  and the Access row then show (`observedPermissionMode`).
- **MCP servers asking for information** (MCP elicitations) arrive on the
  question card, headed **MCP server “name” asks for information**. A card
  counts as one only when the hub marks it so (`pendingQuestionSource:
  "elicitation"` and `elicitationServer`, set from a mark claudemon's
  elicitation mapping alone can write); a question the agent words the same
  way stays an ordinary question, with any URL as plain text. The typed fields
  come first (optional ones may stay blank; required ones say so); the last
  step is a separate consent panel: the answers go to that server only on
  **Submit**, and **Decline** sends nothing. Consent is chosen, never typed, and
  the send button names what happens (**Submit to name** or **Send
  decline**). A server asking you to open a link shows the URL on its own line
  with **Open link** and **Decline**. The link opens in the system browser
  only after the hub has accepted the Open answer, once per card, exactly as
  shown; only an `http(s)` link of at most 4,096 characters is offered.
- **Settings → General** includes notifications and a persistent keep-running
  preference. Closing can minimize while local agents continue; explicit Quit
  still stops the owned backend. Completion, approval and question transitions
  notify when the window is inactive, without replaying historical alerts on
  connection. Clicking an alert brings the window forward on that session
  (Linux/BSD notification servers and Windows toasts report clicks; macOS
  alerts do not). A window pinned to another session only comes forward.
  OS settings still govern delivery. The Windows installer registers
  a dedicated Workspacer Native notification identity.
- **Notices from agents and the hub.** An agent's `notify` call, and the hub's
  own notices (a job that is proposed or fails), arrive as `notifications.posted` and
  show as a notice in the window. When the window is in the background they
  also raise an OS notification, unless the notice is `silent` or `inAppOnly`.
  Clicking one opens the session it names, if any. A notice's `url` and pane
  targets are not followed.
- **Attach…** accepts images and PDFs up to 8 MiB. Ordinary Ctrl/Cmd+V in the
  composer accepts clipboard screenshots (there is no separate Paste image
  button). Before sending, image attachments show as thumbnails read back from
  the hub (the same bounded `fs.readImage` cache as chat images, so the preview
  is the uploaded file); clicking one opens it in the viewer, and its corner ✕
  removes it. PDFs, and images whose preview is still loading or unavailable,
  keep a named chip with Remove. TIFF/BMP clipboard images are converted to
  PNG off the UI thread with decode limits. Windows also supports native bitmap
  clipboard fallback. Attachments are uploaded to the connected hub, remain bound
  to their original session, and stay in the draft after failed/uncertain sends.
  Remove discards a draft attachment; uploaded files follow the hub’s retention.
- **Images reach the agent as images** on Claude stream and Codex sessions:
  the send carries the uploads as `images` and the hub hands them over as
  image input (Claude image blocks, Codex `localImage`); the message names
  each one (`[Image attached: name]`) so the transcript shows it went. Up to
  8 images per message, each at most 3.75 MiB (the 5 MB base64 limit); a
  larger image, a PDF, and every attachment on other sessions or on a resume
  is sent as an `[Image: path]` / `[PDF: path]` marker the agent reads the
  file by. Images can't be queued: **Queue** (or Tab) with images attached
  says so and keeps the draft; steer or send now instead. When the hub can
  only pass the images on as file paths (the message is held for a
  manager handoff, or the session has no image input), a notice says so;
  Codex adds a conversation note when its thread was not ready. The daemon
  also refuses an image over 8000 px on a side or a message whose inline
  images exceed 20 MiB encoded.
- **Question choices** dock above the composer as one card: each question
  shows its position, header and whether to choose one or any, then numbered
  (single) or checkbox (multiple) option rows with descriptions and a typed
  answer field. Typing replaces a choice and choosing clears typed text.
  Questions scroll inside the card while its header, progress and **Send**
  stay visible. Nothing is sent until Send, Ctrl/Cmd+Enter inside the card, or
  Enter in a typed answer (which otherwise moves to the next unanswered
  question); all of them need every question answered. Tab and the arrow keys
  move between rows, Enter/Space choose, and 1–9 choose within a question.
  Accepted answers make the card read-only (with **Edit answers**) until the
  question set changes. The composer draft is never touched or sent from the
  card. Labels and typed numbers are sent literally. A secret question (Codex
  `isSecret`) is typed masked, and its answer is wiped from the field once the
  hub accepts it (**Edit answers** asks for it again). **Model and effort** opens from
  the title bar's model chip (which also shows the session's recorded effort) or
  `g m`. It starts on the session's exact model ID — selected in the list only
  when the catalog has that exact ID, never a near match — and its effort, and
  lists the efforts the provider reports for the chosen model (Claude's
  `--effort` ladder; Codex's per-model catalog). **Apply** sends only what
  changed: `sessions.setModel` for the model and context, then `sessions.setEffort`
  for the effort (the hub routes it to Claude's `/effort` or Codex's thread
  settings). An unchanged form sends nothing. Accepted, queued and refused
  changes are reported, including a model change accepted with its effort
  refused; a refusal reads **Model/Effort/Access change refused: …** and the
  title chip keeps the hub's recorded value (Claude stream sessions now refuse
  a live switch the CLI rejects). Drafts are untouched. The same page's **Access** row switches the
  running session's mode live, on one click (`sessions.setPermissionMode`;
  Claude's four modes, Codex's Read only / Own folder only / Ask to approve /
  Full access, from its next turn). The daemon
  drives and verifies it, and its refusal, such as Claude full access for a
  session launched with approvals on, appears as the notice. A mode other than
  Ask to approve also shows on the title bar's model chip. Both show the mode
  the CLI itself reports (`observedPermissionMode`), falling back to the live
  or requested one. A Codex session whose Codex offers plan mode
  (`collaborationMode` on its row) also gets **Plan mode** / **Leave plan
  mode** under Access: plan mode rides beside the access level rather than
  replacing it (`sessions.setPermissionMode` with `plan`, and back with the
  session's own level), a **Plan** chip shows on the title while it is on,
  and a refusal (Codex without the opt-in) is shown as the notice. A handoff
  from a Codex session in plan mode starts the Claude successor in Plan mode.
- **Context and history.** Session details has a **Context and history**
  card: **Compact context** (`sessions.compact`, with optional instructions for
  what the summary keeps) and **Fork session** (`launch.fork`), which opens
  the new session as soon as the hub has made it. At 90% context the title's
  context notice also offers **Compact now**. While the provider compacts, a
  **Compacting…** chip sits in the title capsule; the chat then shows a divider,
  **Context compacted (auto) · 25k → 2.8k tokens**.
- **Your messages' history controls.** Hovering one of your messages that the
  provider can name (it carries a `uuid`; messages steered into a running turn
  never do) shows, beside Copy: **Rewind files to here** on Claude stream
  sessions, which opens the restore of the turn that began there (see **Turn
  checkpoints**). With no recorded turn it is Claude's own rewind, which
  misses what shell commands changed and drops later edits, and says so: it
  first previews what would change (files, +/−) and restores
  files only after **Rewind files**, with any refusal shown in the CLI's words
  (the panel can always be cancelled; a preview for another message replaces
  one still running; a refusal or an answer slower than 35 seconds offers
  **Retry**, which only previews again); **Undo from here** on Codex, which
  after a confirmation drops that message and every later turn
  (`sessions.revert`); and **Fork from here**, a new session with the
  conversation before that message (not on a stopped Codex session, which
  needs its live driver to find the fork point; **Fork session** still works). When the agent reports delivery
  receipts (Claude over the stream transport), the bubble also says **Started**
  or **Completed**, and **Queued by the agent** while the CLI holds a message
  sent straight into its running turn (the send key, or **Send now** until the
  CLI takes it up). Not one that starts a turn, as a resume's does, nor
  one of the hub's queue (**Tab**), which goes out when the turn has ended.
- **Thinking.** The model's shown reasoning is a quiet, collapsed **Thinking**
  line above the reply, opened by a click; it grows in place while it streams
  and is never merged into the reply.
- **Codex extras** on Session details (Codex sessions): **Goal** shows the
  thread's goal, status and usage, with **Pause/Resume goal**, **Mark
  complete**, **Clear goal**, and a field to set or update it with an optional
  token budget (`sessions.setGoal` / `sessions.clearGoal`); a **Goal · Active**
  chip on the title opens it. **Review changes** starts a Codex review of the
  uncommitted changes, against a branch, of one commit, or with your own
  instructions (`sessions.review`); the review runs in the conversation. On
  Windows, a sandbox that is not set up says so in the title capsule with
  **Set up sandbox** (`sessions.windowsSandboxSetup`), also on Session details.
- **Provider status.** When the agent reports them, the title capsule shows
  a running hook (**Hook: lint**), failed MCP servers (**MCP · 1 failed**,
  which opens Session details, where an **MCP servers** card lists each
  server with **Reconnect** for a failed one and **Refresh**; on Codex a
  reconnect reloads every MCP server of the session, and the card says so),
  and fast mode
  (**Fast**, **Fast · cooling down**, **Fast off**; a click toggles it with
  `sessions.setFastMode` unless the CLI says it is unavailable, and the chip
  follows what the CLI reports). After **Stop**, the notice names any of your
  messages that will still run (they are never sent again), and any that were
  cancelled; when the CLI could not say, the notice says that instead. A queued send
  whose delivery was uncertain and that the agent's receipt later confirmed
  shows in the queue panel as **Delivered — confirmed by the agent**, with
  **Dismiss**; a paused queue still waits for its own **Resume**.
- **Access tier.** The hub's hello lists the methods this connection may
  call (exact names, `*`, or a namespace such as `agents.*`). Controls behind
  methods it does not list (compact, rewind, revert,
  fork, goals, review, sandbox setup, MCP reconnect, fast mode, rename) are
  hidden rather than refused after a click. The owner token and the embedded
  backend may call everything.
- **Updates follow the build's channel.** A nightly install (version contains
  `-nightly`) checks the rolling `nightly` prerelease; a stable install checks the
  latest release. The app checks 8 seconds after launch and every 6 hours, shows
  an **Update** pill in the sidebar when a newer build exists, and Settings →
  About shows channel, installed and latest versions. The version is read from this platform's
  package name, and from another platform's package when a nightly lacks this
  one. On Windows **Install and
  restart** downloads the native installer and verifies its size and, when
  GitHub's API supplies one, its SHA-256 digest. Unsaved editor changes are saved or discarded first. A hidden
  Windows PowerShell helper (`src/shell/update_helper.ps1`, parameters from a JSON
  plan, never from script text) must report that it is waiting before the app
  quits; otherwise the app stays open and says why. It is started with
  `CREATE_NO_WINDOW` and must leave the app's job object; if Windows refuses
  independent launch, the app stays open for a manual install. After the
  app exits and nothing else runs from the install folder, it runs the per-user
  installer silently in place (`/S /D=<install folder>`), requires exit code 0
  and the expected version in `build-stamp.json`, and relaunches with the same
  arguments and working directory. Failure is reported, not treated as a
  rollback guarantee. A timed-out installer retains the update lease until it
  exits; the helper does not restart the app while files may be changing.
  Repeated clicks and unsaved-editor decisions recheck the same helper rather
  than starting another. Each step is recorded in
  `%LOCALAPPDATA%\Workspacer Native\updates\last-update.{json,log}` (the
  preview folder until it has been renamed);
  the next launch reports the outcome under Settings → About. Before
  installing, the helper records `verifying`: on a signed build the installer
  must have a `Valid` Authenticode signature from the same signer (same
  subject, and an issuer from the same organization, compared
  case-insensitively), or nothing is installed (exit 9); a
  build with no signature records `unsigned` and continues, and a build whose
  own signature is present but not valid installs nothing. A `verifying`
  state older than 120 seconds is reported as failed. On macOS and Linux an
  `install.sh` archive, an AppImage or a writable `Workspacer.app` installs
  the update itself and can roll back (see "In-app updates on macOS and Linux"); other installs get
  **Download** (this platform's package from the release, or the release page
  when it has none), and a package manager's copy shows its update command.

Normal-mode shortcuts: `g h` session history, `g d` changes, `g a` setup,
`g e` session actions, `g m` model, `g f` files/editor, `g t` terminal and `g b` browser. `Esc` returns from a secondary view;
text inputs retain ordinary editing and paste behavior.

[Changes preview](docs/ui-changes.png) · [Setup at minimum size](docs/ui-setup.png) · [Compact approval](docs/ui-compact-approval.png)

## Visual design and captures

The native workspace uses inset session rows with activity badges, theme preview
swatches, a centered conversation column, and a single composer surface. Short
windows compact the header, approval details, and composer to preserve transcript
space. Without a selected session, the welcome state takes the full content area.
New-session fields and long approval details remain scrollable.

Every non-chat screen (Settings, Projects, New Session, Changes, Session details,
Provider setup, Change model, Session history, Jobs) is built from the same pieces in
`src/ui/kit/chrome.rs`: `page_view` (scrolling body, caption-safe top inset and a
window drag strip where the app draws its own caption), `page_header` (back
action, overline, title and description, trailing actions on the title row),
`card`, `notice_line` with a `Tone` (loading, success, warning, error and info
each have their own color and icon), `danger_button` for actions that stop or
remove something, `provider_mark` brand tiles, and the `scale` type sizes. Use
them for new screens rather than restyling locally.

Current fixture captures (Linux/X11, software Vulkan; synthetic sessions):

![Dark conversation](docs/ui-dark.png)

[Light conversation](docs/ui-light.png) · [Nord at 720 × 480](docs/ui-nord.png) ·
[Welcome state](docs/ui-empty.png)

The visual pass was checked in all three themes, including the minimum window
size and the creation form. All 36 native tests passed, including 13 GPUI tests.
These captures do not establish macOS/Windows appearance or GPU performance.

Repeat the capture with an isolated appearance preference:

```sh
python3 scripts/smoke.py --binary target/debug/wks-native --theme light --output light.png
python3 scripts/smoke.py --binary target/debug/wks-native --theme nord --width 720 --height 480 --output compact.png
# Any palette slug (tokyo-night, catppuccin, catppuccin-latte, gruvbox, everforest);
# --drag x1,y1,x2,y2 drag-selects text before the capture.
python3 scripts/smoke.py --binary target/debug/wks-native --theme everforest --drag 420,476,700,512 --output selected.png
# Against an isolated native-harness serve fixture (no agent/model calls):
python3 scripts/smoke.py --binary target/debug/wks-native --bus ws://127.0.0.1:7896/bus --new-session --output create.png
python3 scripts/smoke.py --binary target/debug/wks-native --screen projects --no-input --output projects.png
python3 scripts/smoke.py --binary target/debug/wks-native --screen settings --theme light --no-input --output settings.png
# (`serve --browser` adds a scripted browser with recordings; no Chromium.)
# Against an isolated embedded Rust backend (real hub services). HOME isolates
# home-derived state; let the backend create its directory on a first run
# before editing its config/config.yaml.
HOME=/tmp/demo-home python3 scripts/smoke.py --binary target/debug/wks-native --rust-local-dir /tmp/demo-backend --screen jobs --no-input --output jobs.png
# --no-input captures the current view without sending a fixture message.
```

## Performance boundaries

- Network/JSON work lives in an owned background Tokio runtime, off the GPUI UI
  thread; local mode also gives the embedded engine its own runtime.
- Subscribe to one selected conversation; release its topic on selection changes.
- UI updates use a single-slot latest-value mailbox, capped at approximately
  30 updates/second during streaming. The controller publishes no unchanged idle
  snapshots; GPUI manages cursor and platform repainting.
- Transcript: at most 2,000 rows / 4 MiB of retained text, with a 64 KiB per-row
  cap. Clipping is labeled. These are text-storage bounds, **not total RSS limits**.
- Immutable rows share allocations across frames. Only changed row measurements
  are invalidated; GPUI lays out visible transcript/sidebar rows.
- Bounded command/event queues, frame-size limits, call deadlines, and reconnect
  backoff. Mutations are never automatically replayed after connection loss.
- A proven push path suppresses fast polling. A 30-second reconciliation catches
  provider restarts and removed sessions; older providers fall back to a
  one-second selected-conversation fetch.

## Feedback loop

```sh
# Fast core/protocol suite: works without a display or GUI libraries.
cargo test --locked --no-default-features

# Optional, read-only check of real hub contracts. Prints only counts.
cargo run --locked --no-default-features --bin native-harness -- probe --token-file /path/to/token

# GPUI's deterministic window/input harness plus all protocol tests.
cargo test --locked --features ui-tests
# The same tests in parallel, as CI runs them (needs cargo-nextest).
cargo nextest run --locked --features ui-tests
cargo clippy --locked --all-targets --features ui-tests -- -D warnings
cargo fmt --check

# Optimized reducer + immutable-frame handoff measurement, JSON output.
cargo run --locked --release --no-default-features --bin native-harness -- bench --events 20000

# Turn-footer parsing/aggregation, JSON output; no GUI, models, or network.
cargo run --locked --release --no-default-features --bin native-harness -- bench-turn-summary --tools 200 --lines 80 --iterations 200

# Separate fixture process for measuring the UI's own RSS/CPU.
cargo run --locked --no-default-features --bin native-harness -- serve --sessions 1000 --turns 5000
cargo run --locked --release -- --bus ws://127.0.0.1:7896/bus

# Linux: real native window + keyboard input + PNG, with RSS/CPU observations.
# Requires xdotool and libX11; xvfb-run can provide a display in CI.
python3 scripts/smoke.py --binary target/release/wks-native
```

Protocol tests use actual loopback WebSockets, including deliberate disconnects,
missing deltas, a snapshot racing an event, and a delayed response after switching
sessions. GPUI tests exercise real key dispatch, Unicode composition, late send
receipts, and the number of rows constructed for a 2,000-entry transcript.
The fixture has no provider side effects. Tests against it do not prove live
Claude/Codex behavior or remote TLS/account configuration.

An explicit live-provider harness is available separately. It launches **one real
agent** in an existing absolute scratch directory, sends two short no-tool prompts,
verifies assistant output through the production controller, verifies a fresh
client can reconstruct the conversation, then sends SIGTERM to that session.
It requires an authorized operator credential and may incur provider usage:

```sh
cargo run --locked --no-default-features --bin native-harness -- live \
  --token-file /path/to/authorized-token --cwd /absolute/scratch-directory
```

`--provider codex` selects Codex; the default is Claude. `--keep-open` deliberately
leaves the disposable session available for window inspection with `--session`;
the caller then owns termination. The harness never retries an uncertain spawn.
An unknown-outcome spawn without an ID requires inspecting the backend before
retrying. Live mode is never invoked by demo, automated tests, or CI.

On Linux, `scripts/live-stack.py` can own the whole disposable stack instead of
using an existing hub. It requires installed `workspacer`, `hub`, `brain`, and
`claudemon` binaries plus an authenticated provider CLI. It chooses unused
loopback ports, uses temporary config/SQLite/plugin directories, skips global
hook installation, explicitly disables the tool facade for these no-tool prompts,
waits for capability registration, and shuts the stack down:

```sh
python3 scripts/live-stack.py --harness target/debug/native-harness --provider codex
# Also capture the real conversation in the native window (DISPLAY + xdotool):
python3 scripts/live-stack.py --harness target/debug/native-harness \
  --provider codex --native target/release/wks-native --output native-live.png
```

These commands make real model calls. Their isolated hub credential is private
to the temporary directory; they do not rotate or broaden the existing hub's
credentials. Provider authentication/history still belongs to the invoking user.

The benchmark reports reducer time, snapshot handoff time, and retained text.
It deliberately does not call those values GPU frame latency or startup time.
For comparisons with Electron, run both clients against the same backend and
workload, measuring client RSS, total-stack RSS, idle CPU, cold startup, and
input/scroll latency separately. Use release binaries on representative hardware.

On Linux, compare already-running clients without restarting them (use Electron's
main PID, not a renderer PID):

```sh
python3 scripts/compare-clients.py --native-pid NATIVE_PID --electron-pid ELECTRON_PID --seconds 20
```

This reports sampled CPU and proportional RAM (PSS, which apportions shared pages).
It includes Chromium child processes and any open DevTools, excludes separate
backend/build processes, and does not measure GPU memory. Electron's in-process
host services remain included. Match builds, displayed conversations and window
visibility before treating the result as a controlled efficiency comparison.

The X11 smoke script drives focus, resize, typing and send, then captures native
pixels and fails on a blank window. It reports window-appearance time (not time
to first usable frame), sampled RSS, and idle CPU. Its default in-process demo
includes fixture memory; `--bus` selects a separately running fixture for cleaner
client-only measurements. Software Vulkan and debug builds are useful correctness
checks, not representative performance results.

Independent review found and corrected oversized string-capacity retention,
snapshot/reset ordering (including separate event/reply queues), the asynchronous
subscription-readiness gap, and virtual-list invalidation when revisions restart.
Each has a regression test. A GUI keyboard test also caught and corrected the
composer's Enter binding taking precedence over the send shortcut.

## Code map

The library and `src/ui/` share one layout by bounded context (see
`docs/architecture/domain-model.md` §4): `sessions/`, `conversation/`, `launch/`,
`fleet/`, `usage/`, `workspace/`, `topology/` and `shell/`, plus `embedded/` and
`dev/` in the library and `kit/` (shared widgets and design tokens) in the UI.
`src/wire/` is the anti-corruption layer to the hub: the socket (`bus.rs`), the
call surface (`backend.rs`) and row parsing (`dto/`); bus method and event
names come from the shared kernel (`crates/workspacer-kernel`, re-exported as
`wks_native::kernel`), as do the id newtypes and the `Provider`, `Transport`
and `SessionMode` enums. `controller.rs` and `features.rs` stay at the top for
now; the Work queue still lives in `src/topology/hosts.rs`.

| File | Responsibility |
| --- | --- |
| `src/wire/bus.rs` | Socket ownership, authentication, subscriptions, deadlines, reconnects |
| `src/wire/dto/session.rs` | Session rows (aliases, partial reconciliations) parsed into the Session read model |
| `src/sessions/session.rs` | Session projection: the sidebar and control fields of a hub row |
| `src/conversation/transcript.rs` | Bounded, sequence-aware transcript reducer (`Item`, `Delta`, `Row`, `Transcript`) |
| `src/launch/model_catalog.rs` | Model naming and the versions Claude's aliases resolve to |
| `src/usage/` | Account usage windows (`accounts.rs`), a session's usage windows, prompt cache and context reading |
| `src/controller.rs` | Selection, RPC lifecycle, snapshot/event reconciliation, UI mailbox |
| `src/ui.rs` | Workspace state, keyboard dispatch, view updates and page routing |
| `src/ui/conversation/mod.rs` | Conversation page: transcript, floating header, dock (approval, questions, composer) |
| `src/ui/shell/features.rs` | Secondary pages: session details, setup, model |
| `src/sessions/history.rs` | Session history grouped by project (worktrees to their repository), ordering and search |
| `src/ui/sessions/history.rs` | Session history page: search field, folding groups, Show more, keyboard cursor |
| `src/sessions/outside.rs`, `src/ui/sessions/outside.rs` | History's From a terminal: conversations started with plain `claude` or `codex`, and continuing one |
| `src/sessions/chat_import.rs`, `src/ui/sessions/chat_import.rs` | History's line about the chats of earlier sessions being saved |
| `src/ui/sessions/questions.rs` | Pending question sets: picker, answers and submission |
| `src/sessions/message_queue.rs` | A session's hub-owned message queue from its row, and the `sessions.queue*` calls |
| `src/ui/sessions/message_queue.rs` | Queue panel above the composer: edit, reorder, remove, send now, paused and may-have-been-sent |
| `src/sessions/questions.rs` | Codex async questions and their reply envelope |
| `src/ui/sessions/async_questions.rs` | Async question cards in the transcript and replies read as answers |
| `src/sessions/session_controls.rs` | Card ids and stale-card refusals, Always allow options, compaction labels, rewind previews |
| `src/sessions/elicitation.rs` | Recognises MCP elicitations (form consent, links) on the question card |
| `src/sessions/codex_extras.rs` | Codex goal, Windows sandbox, review targets and goal changes |
| `src/sessions/provider_status.rs` | Delivery receipts, MCP servers, running hooks, fast mode, interrupt receipts |
| `src/ui/sessions/session_tools.rs` | Thinking rows, per-message rewind/undo/fork, Session page context/Codex/MCP cards, title status chips |
| `src/conversation/plan.rs` | The agent's task list (TodoWrite, Task tools, Codex plans) and which plan is current |
| `src/ui/conversation/plan.rs` | Task list pinned under the title and its transcript markers |
| `src/ui/sessions/attachments.rs` | Draft attachments: picking, pasting, uploads and thumbnails |
| `src/ui/sessions/archive.rs` | Archive and restore, shared through the hub |
| `src/fleet/jobs.rs` | Hub jobs as the Jobs view reads them, and the owner's approve/pause payloads |
| `src/ui/fleet/jobs.rs` | Jobs screen: review, approve, pause, run and remove (agents author jobs) |
| `src/topology/hosts.rs` | Host work queue model (`docs/host-work-queue.md`): `hosts.resources`, `queue.list`/`targets`/`config` replies and `hosts.resources`/`queue.changed` events folded into a live overlay; ten-minute histories read with the snapshot and grown by events; unknown metrics render as "—", never 0; older hubs read as unsupported |
| `src/ui/sessions/servers.rs` | Running servers (`g v`, `sessions.servers`): the page by folder, and the port button of the live rail; the list is read again only while one of them is on screen |
| `src/ui/topology/hosts.rs` | Hosts screen (`g o`, sidebar): a fleet strip, then a card per host (this hub, then peers) with what the machine is, CPU and memory graphs (`src/ui/kit/sparkline.rs`), disk, live agents, whether it accepts or holds work and why, and its queue with Cancel on queued items; the owner's Limits editor; the New Agent host picker's targets |
| `src/ui/topology/overload.rs` | The sidebar's warning while the connected machine is overloaded, and the agents that use most (builds included) with Stop for each, on Hosts for every machine. Fed by `hosts.resources` events on every page (`TopologyState::overloaded`) |
| `src/workspace/project_groups.rs` | Projects as named groups of folders (`projectGroups.list`): membership by longest folder (worktrees and workers resolve to their repository's project), editor drafts |
| `src/ui/workspace/project_groups.rs` | Project cards and editor on Projects, the `group:<id>` sidebar filter and its helpers, pending counts |
| `src/ui/tests.rs`, `src/ui/tests/` | Workspace UI tests, one file per area, with shared fixtures |
| `src/ui/shell/navigation.rs` | Projects view, shared navigation and focus handling |
| `src/conversation/links.rs` | Chat link classification, path/line resolution, preview bounds and errors |
| `src/ui/workspace/file_viewer.rs` | Link routing and the file editor / image / Markdown viewer (docked, sheet, popped-out window), saves and unsaved-edit guards |
| `src/ui/workspace/explorer.rs` | Lazy, cached file tree shared by the editor and the review |
| `src/ui/workspace/project_search.rs` | Text search in the explorer: the field, its results and the shortcut (`src/workspace/search.rs` reads the reply) |
| `src/ui/workspace/review.rs` | Git-style Changes review with the file explorer on the right |
| `src/ui/workspace/review/branch.rs` | Its Branch view: the whole branch against its base |
| `src/conversation/diff.rs` | Unified diff parsing into numbered rows |
| `src/sessions/terminal.rs` | Per-agent shell protocol: output feed, emulator and its background parser, key encoding, remembered shells |
| `src/ui/sessions/terminal.rs` | Terminal panel and popped-out terminal window |
| `src/browser/` | Browser pane model: wire shapes, watch lease, input batching, frame feed and decoding, address rules, player |
| `src/ui/browser/` | Browser pane: toolbar and tabs, page with pointer and keys, site questions, recordings, popped-out window |
| `src/sessions/background_tasks.rs` | A session's background tasks and the bounded, follow-able task log |
| `src/ui/sessions/background_tasks.rs` | Background-task chip, task list and live log panel |
| `src/ui/shell/settings.rs` | Categorized, searchable settings |
| `src/ui/sessions/default_shell.rs` | Settings → General default terminal shell (hub's `terminal.shell`) |
| `src/topology/remote.rs` | Tailscale sharing and pairing state, phone links, QR modules |
| `src/ui/topology/remote.rs` | Settings → Remote panel |
| `src/shell/navigation.rs` | Project grouping and persistent native preferences |
| `src/usage/accounts.rs` | Account usage windows from `usage.report` |
| `src/ui/usage/mod.rs` | Sidebar usage strip, hover card and detail modal |
| `src/dev/fixture_hub.rs`, `src/dev/fixture_hub/catalog.rs` | Isolated protocol fixture hub (also `--demo`) and its feature-page catalog |
| `src/dev/live.rs` | Explicit disposable live-provider exercise |
| `src/bin/native-harness.rs` | Repeatable fixture and benchmark commands |
| `tests/protocol.rs` | Wire-level and controller regressions |

Rivet/Witness may initially report these new files as unmapped. That is not a
test pass; run the complete native-client suites above.

## UI commands from the hub

The controller subscribes to `facade.openTerminal`, `notifications.posted` and the
supported `command.*` topics. It retains up to 32 bounded display requests until a visible workspace
consumes them. A headless controller never turns these events into a process,
agent launch or claim that a pane opened. Foreign-hub commands are excluded;
pending requests are discarded on disconnect rather than replayed on reconnect.

The native equivalents use existing screens:

| Request | Native behavior |
| --- | --- |
| `command.focus_agent` | Focus an available local session; preserve pinned windows. |
| `command.open_spawn_dialog` | Prefill the new-session form with `cwd`; user confirmation still creates the session. |
| `command.open_pane` with `claude` | Open the new-session form with Claude selected. |
| `settings`, `sessions` / `recentagents` | Open Settings or Session history. |
| `review` | Open Changes for the requested project directory. |
| `agents` / `agentwatch` / `overview`, `inspector` | Open the conversation/session list or selected-session details. |
| `terminal` | Show the selected agent's own terminal. |
| `analytics` | Open the usage panel. |
| `browser` with an `http(s)` URL | Offer the page: **Open in browser** opens it in the system browser, **Open here** in the browser pane. Nothing is opened on receipt, and other schemes are refused. |
| `facade.openTerminal` | Offer the command: the notice shows it and where it is for, and **Run in terminal** types it into a session's terminal. Nothing runs on receipt. |
| `notifications.posted` | Show the notice in the window; raise an OS notification when the window is in the background and the notice is not `silent`/`inAppOnly`. Never navigates. |
| `command.run_action` | Apply supported session navigation, new-session form, settings, review and inspector actions. Decision and session-control verbs are refused. |

The `new-terminal` / `toggle-terminal` actions show or toggle the selected
agent's own terminal (no command is run).

A terminal request is run only by the person, from its notice. **Run in
terminal** uses the terminal of the session the request names
(`parentSessionId`) when that session is on this hub, else the selected
session's; a command for another session waits until that session is selected,
and a window pinned to a different session refuses it. In the session's own
folder the command is typed as sent, with Enter only where the request ended a
line. For another folder it changes to it first and runs the command only if
that worked (`cd -- '…' && command`); where that cannot be one safe line
(several lines, or a Windows path, whose shells share no quoting) the text is
typed and left for the person to run. Control characters other than line ends
are dropped, so a request cannot put an escape sequence into the shell behind
the command that was shown. **Copy request** still copies the whole request.

Native has no plugin renderer, guide pane, library, brief board, Ask or context
pane, and no in-app browser or editor pane a request can open. Requests for
those show an explicit unsupported notice; guide requests offer a link to
this document. The hub's MCP catalog no longer has `open_guide` or
`open_plugin` tools, so agents cannot send those two; the client still parses
the topics for hubs that do. These are native UI gaps, not substitutes for the Rust
backend's working terminal or data APIs.

UI commands retain their existing fire-and-forget bus contract. The native
client does not publish a fabricated visible-pane acknowledgement. Protocol and
controller tests cover dispatch and refusal; they do not establish visual
appearance or full browser/desktop pane parity.

A repeatable nonvisual check is:

```sh
cargo run --locked --manifest-path apps/native/Cargo.toml --no-default-features --bin native-harness -- ui-intent-probe
```

It uses a local fixture WebSocket, confirms the native subscriptions and retained
terminal/spawn-dialog intents, and refuses any unexpected backend mutation.

## Intentional server stop

A WebSocket close with code `4001` pauses native reconnection, including when it
arrives before the hub greeting. Calls and background reconciliation cannot wake
the server while paused. **Reconnect and wake** (or the existing Refresh command)
is an explicit user action; pending mutations are never replayed. Reconnect gestures are tied to the pause
the user saw, so a delayed click cannot override a newer stop request. A pause confirms
the server's request to disconnect, not that its cloud stop has completed.

An in-process pause retains the owning backend and reports its typed close reason.
It does not create a replacement hub or stop the embedded engine merely because a
viewer paused. Restarting that connection remains the embedding host's explicit
responsibility; the native library does not infer OS shutdown or restart authority.

## Chat polish

Ordinary native sessions receive the shared Workspacer `spawn-agent` skill
instructions through the Rust launcher. Workspacer children and provider-native
Claude/Codex subagents share compact cards beneath their dispatch, with a bot icon
for Workspacer and a terminal icon for provider-native work. Cards show reported
status, model, tools, tokens, estimated cost, activity and elapsed time; missing
measurements remain blank. Dispatch acknowledgement stays separate from child
completion. Children without a reliable dispatch anchor remain in a small
**Child sessions** section rather than being attached to an unrelated call.

Select a Workspacer child to open its session. Select a provider-native child to
open a bounded, read-only transcript beneath its card; **Refresh** reads its latest
retained messages. Provider IDs never become Workspacer session IDs. Parent
selection and request generations fence late reads, and navigation preserves the
parent draft and reading position.

Standalone Claude child metadata comes from child hooks and exact-session
artifacts under the registered Claude roots, including local mode without global
hook setup. Reads require a known child and remain inside its parent's artifact
directory. Detached children do not finish merely because the parent becomes
idle. Native child transcripts retain at most 2,000 events, with the existing
text budgets, and Claude artifact reads support files up to 4 MiB.

`--session` pins automatic selection until you explicitly choose **New session**
(`Ctrl/Cmd+N`). That opens the creation form and leaves the pin; a successful
creation selects the new session. Opening the form does not launch an agent.
For ordinary browsing and creation, omit `--session`.

The compact title bar and rounded composer float above the full conversation.
Scrollable space at both ends keeps the first and last messages reachable;
the bottom spacing follows the growing composer and approval panels.
The composer and session status show `{ | }` while working: still, muted braces
around a bar that fades.
Assistant replies omit the repeated assistant heading. Pending approval, waiting for input, ready,
and offline remain distinct states. Follow resumes when the painted latest message
reaches the reading area above the composer, including after keyboard scrolling
and virtual-list layout, without requiring another wheel event.

Every run of adjacent regular tool calls renders as one work card, following the
desktop WorkCard: a header with step count, a summary (files changed, commands,
reads, searches), +/− lines, running/failed counts and total duration, above
one-line steps (icon, reported description, session-relative target, duration).
Clicking a step opens its exact input/output in place; the header collapses the
steps. A single call is just its step row. Cards hold at most 12 calls and show
the latest six with an "earlier steps" toggle; skill, child-agent and workflow
calls remain separate but use the same card shell: a step-style header (icon,
title, target, status pill, duration) with the skill description, dispatch brief
(long briefs fold behind "Show full task"), child agents and workflow run inside.

Conversations open on the newest page (200 items) instead of the whole retained
log. Scrolling to the top loads the next page automatically (or use **Earlier
messages**), keeping the reading position; periodic consistency reads re-read
only the current window. Paging stops at the client budget (2,000 rows / 4 MB),
after which History holds the rest. Hubs or daemons without paging still answer
with the full log, and the client then offers no older pages.

The sidebar shows **Usage** for every connected account from the hub's
`usage.report` (refreshed each minute): each Claude login (default and profiles),
Codex and any other provider with a measured window gets one compact line with
its most pressing window (5-hour, else weekly, else monthly). Hovering shows
every window as a card; clicking opens a detail modal (percentages, reset
countdowns, pace verdicts, refresh failures, a refresh button; backdrop, ✕ or
Esc close it). A tick on each meter marks the expected pace. Unavailable, rolled-over and unmeasured windows
are omitted, as on desktop.

Mouse-wheel scrolling in the conversation glides instead of jumping. Wheel
notches arrive as line deltas on Windows, Wayland and X11; the chat takes them
in the capture phase and eases the list (about 96px per notch, most of it within
~150ms) with the same clamping and follow-the-tail rules as keyboard paging.
Touchpad pixel deltas stay immediate. Scrollable panels inside messages (tool
output, subagent transcripts, diffs, file previews) keep native wheel scrolling.

**Settings → Appearance → Interface size** (70–200%, Ctrl/Cmd + / − / 0) scales
the whole app on top of the display scale the OS already applies (Windows DPI,
Wayland output scale). It suits a high-resolution monitor left at 100% or a
laptop at 150%. Every UI size goes through a zoom-aware `px`; gpui-component
widgets follow the rem size, which is set from the theme font size. Stored sizes
such as the sidebar width stay in unzoomed units.

On Windows the app draws its own title bar: there is no system caption strip;
minimize, maximize/restore and close sit at the window's top-right (handled by
the OS through hit-test areas, so snap layouts and the keep-running close
preference still apply), and the sidebar header and the space around the chat
title pill drag the window (double-click maximizes). `WKS_NATIVE_CAPTION=1`
previews the same chrome on other platforms.

Clicking a provider-native subagent (Claude's Task/Agent children) in the
sidebar, or **Open as chat** on its inline panel, opens its conversation as the
chat with the same work cards and Markdown. A back button and the parent's name
lead the title pill, which shows the subagent's model and status. The composer
becomes a read-only notice with **Back to parent**, since these subagents take
no input. Esc and the parent's sidebar row also return. While the subagent runs, its
transcript refreshes every two seconds; parent approvals still surface. Agents
started through Workspacer's spawn skill are real sessions and keep a working
composer.

In the sidebar, a provider-native subagent row stays under its parent while it
runs and after it finishes, through turn ends, focus changes between parent and
siblings, and fleet refreshes, with its reported status. Agents started through
the spawn skill are sessions, nested under their parent. A finished child (a
done or failed subagent, or a spawned session back at its prompt or ended)
offers **Clear** in place of Archive; the parent's card offers **Clear finished
children** while it has any. Clear only hides the row on this device: it is
saved per hub in native settings, sends no stop, close, archive or selection
change, and leaves the session, transcript, inline chat card and Session history
alone. It is not the shared archive. Running children are never cleared. A
cleared child stays hidden through replays of the same finish; one that works
again (seen running, a later finish, or more tool calls) returns and stays.
The child open in the chat stays listed while it is open; History's **Show in
sidebar** undoes a cleared session. A cleared session with a live descendant
stays as that descendant's parent. Archive still covers ordinary sessions and
active children. The sidebar keeps up to 32 provider children per parent,
prioritizing retained unfinished work before recent finishes. At that limit,
**Child list capped** points to the parent conversation for full child activity.

Subagents with no spawning call in view (an untracked dispatch or one whose call
scrolled out) gather in a collapsible **subagents** card pinned where they
started, after the last message before their start, or where they first appeared
when untimed. Later messages arrive below it rather than under it. The card
stays open while any subagent works, showing counts of working, waiting, done
and failed. When all have settled it re-collapses into an "N subagents
finished" summary with tool count and span, which can be reopened.

The composer shows a **context meter** (`ctx`, a thin track and the percentage;
green, amber from 70%, red from 90%) once the runtime reports occupancy, with
tokens held of the window in its tooltip. It follows the TUI/desktop rules: the
status line's percentage and window are one claim, rejected for the daemon's
resolved window when the session demonstrably holds more; a provider that knows
its window but not current usage shows `—` rather than a guess.

**Settings → Chat → Simplified chat** (on by default, shared with every device
on the hub) puts a turn's work behind one line, "Worked for 4 min": tool calls,
subagents, thinking, plan changes and progress notes. The time grows while the
agent works and stands still while it waits on you. Click the line for the work,
drawn as it is without Simplified chat. These stay in view: the reply, denials
with their notes, approvals and questions (waiting or settled), a subagent that
waits on you, any note longer than 280 characters or three lines, one with a code
block or ending in a question, errors and usage limits, and the changed files. A
plain reply has the line too, with no arrow and nothing to open; it has none
where the time is not known. It replaced Simple mode and One card per turn. Saved
settings from before it was the default do not say whether anyone chose "off", so
such a device starts with it on, unless its hub has it switched off.

Markdown tables follow the desktop chat: a rounded frame, a bright bold header
on the code-header tint, hairline row rules, faint zebra stripes, smaller text
and wrapping (never truncated) cells. Columns never break a word that fits
(long URLs and paths still wrap). A table that fits fills the width; one whose
words cannot fit (many columns, a narrow chat or file preview, a large
interface size) scrolls sideways inside its frame, in chat and the Markdown
preview alike: trackpad or Shift+wheel, the scrollbar under its rows, or click
or Tab to it and use Left/Right. Blockquotes get a slim accent rail and muted
italic copy.

Messages and work cards show quiet, right-aligned server timestamps below their content in local time
(with the date for older days). Live tool activity groups share one timestamp
after the group instead of repeating it beneath each call.
**Settings → Chat → 12-hour clock** enables AM/PM
on this device, including History and child previews. Durations below one second
use milliseconds. The composer shows elapsed minutes/seconds while working and a frozen
duration when the turn finishes; completed assistant replies also retain that
duration. Tool durations use their call/result timestamps. Turn timers keep the
same start through queued follow-ups and approval waits, so they measure elapsed
wall time. Observed completed durations are saved under `native-turn-timings/`
beside native settings, scoped by hashed hub and session identifiers. Missing
timestamps and unobserved historical completions are not guessed; a disconnect
during a turn prevents recording an unreliable finish duration.
