# Getting it, what it weighs, what state it is in

Checked 2026-12-25. Paths are relative to the combined tree (main + #68-#72) unless a URL is given.
"Artifact" = I downloaded the v0.171.0 file and inspected it. "CI run" = v0.171.0 tag build 48144692103 and its publish run 48158317166.
#69 and #71 were merged to main on 2026-12-25 01:40 UTC. They are still in no stable release, so they keep their tags here.

## Timing trap
- The latest stable is v0.171.0 (published 2026-12-08). Nothing from #61-#72 is in it. If the page goes live before the next release, its download button hands out an app without what the copy describes. The rolling `nightly` prerelease tracks main. https://github.com/DJTouchette/workspacer/releases
- `VERSION` in the combined tree still says 0.171.0, so the next version number is not decided. VERSION

## Downloads in v0.171.0 (bytes from the GitHub API; MB = 10^6)
| File | Size |
|---|---|
| `Workspacer-Setup-0.171.0-x64.exe` (Windows x64) | 37.2 MB |
| `Workspacer-0.171.0-macos-arm64.dmg` (Apple Silicon) | 33.3 MB |
| `Workspacer-0.171.0-macos-x64.dmg` (Intel) | 36.1 MB |
| `workspacer-0.171.0-linux-x64.tar.gz` (lowercase w) | 36.4 MB |
| `workspacer-0.171.0-linux-arm64.tar.gz` | 34.5 MB |
| `Workspacer-0.171.0-linux-x64.AppImage` (capital W) | 33.8 MB |
| `Workspacer-0.171.0-linux-arm64.AppImage` | 32.0 MB |
| `workspacer-server-{linux-x64.tar.gz, darwin-arm64.tar.gz, windows-x64.zip}` | 42.4 / 38.3 / 44.0 MB |
| `workspacer-claudemon-{linux-x64.tar.gz, darwin-arm64.tar.gz, windows-x64.zip}` | 8.8 / 8.0 / 8.9 MB |
- Every app download has a `.sha256` beside it. The server and claudemon bundles do not. Releases API
- `latest*.yml` in the release are the final Electron app's update feed, carried forward. They are not for the native app. .github/workflows/release.yml:905-933
- Yes: Intel Mac and Linux arm64 downloads exist, since v0.171.0. CHANGELOG.md; release.yml:631-637, 776-782
- Next release attaches the same set and the same name patterns; the open PRs do not change them. release.yml:383-385, 888-901
- Main's nightly of 2026-12-24 is 3 to 5 MB bigger per file (linux-x64 archive 39.9 MB, macOS arm64 36.7, Windows 41.9). Expect the next stable near 37 to 42 MB. Re-measure on the day.
- No Windows arm64 build, no Linux `.deb`/`.rpm`/Flatpak/Snap. No server bundle for Linux arm64 or Intel Mac. release.yml:147-157; apps/native/README.md:103-104
- No Homebrew or winget anywhere in the repo or workflows. (The public Homebrew/winget indexes could not be queried from here.)

## What it weighs
- "A 32 to 37 MB download" is true for every app package of v0.171.0. Table above
- Linux x64 unpacks to a 113 MB `wks-native` plus a 0.5 MB `wks-shim`; arm64 is 104 MB plus 0.5 MB. Artifact
- The last Electron AppImage was 158.5 MB (v0.170.0); the native AppImage is 33.8 MB. Like for like, download size only. Releases API

## Arch / Omarchy (AUR)
- NOT LIVE. The package is written (`packaging/aur/workspacer-bin`, x86_64 + aarch64) and the workflow publishes it on release, but the v0.171.0 publish run logged "AUR_SSH_PRIVATE_KEY is not set; skipping the AUR publish". CI run 48158317166; release.yml:1135-1240
- GitHub's official AUR mirror (github.com/archlinux/aur) has no `workspacer-bin` branch. aur.archlinux.org itself was blocked from here.
- Once the secret is set and a stable release is published: `yay -S workspacer-bin` (or `paru -S workspacer-bin`). Do not print it before then. apps/native/README.md:149-151 already does, wrongly.
- Until then on Omarchy/Arch: the archive with `./install.sh` (adds a launcher entry and self-updates) or the AppImage (no `libfuse2` needed). apps/native/README.md:111-145
- Package dependencies: a Vulkan driver, vulkan-icd-loader, fontconfig, freetype2, libxkbcommon(-x11), libxcb, wayland. packaging/aur/workspacer-bin/PKGBUILD:21-33

## Signing, and what you see at first open
- Windows v0.171.0 is UNSIGNED: the installer has an empty certificate table and all three signing steps were skipped. Artifact; CI run
  - The Azure signing path exists but runs only if the repo variable `AZURE_CODESIGN_PROFILE` is set. release.yml:535-591; docs/windows-code-signing.md
  - What you see: SmartScreen's "Windows protected your PC"; More info, then Run anyway. (Standard Windows behaviour for unsigned files, not tested here.)
- macOS v0.171.0 is signed ad hoc and NOT notarized: the Developer ID step was skipped on both architectures. CI run. "Nothing here is provisioned yet": docs/macos-notarization.md:14
  - The first launch of a downloaded copy is blocked. After dragging it to Applications: `xattr -cr /Applications/Workspacer.app` (once). apps/native/packaging/macos/README.txt:5-13
  - Clears up by itself once Apple secrets are added; stable tags are then notarized and need no command. release.yml:115-137
- Linux: no OS signature, only a SHA-256 file. release.yml:803-867
- Nightlies are never signed on any OS. release.yml:541, 129, 1062

## Install steps
- Windows: run the installer. Per user, no admin rights asked for. Start menu entry "Workspacer Native". Uninstall from Settings > Apps keeps your data. packaging/windows/installer.nsi:18-19; packaging/windows/README.txt
- macOS: open the `.dmg`, drag Workspacer to Applications, run the `xattr` command, open it. Minimum in the bundle is macOS 11. apps/native/scripts/package-macos.sh:160
- Linux archive:
  `tar xzf workspacer-0.171.0-linux-x64.tar.gz && cd workspacer-0.171.0-linux-x64 && ./install.sh`
  Installs into `~/.local`, no root; adds a menu entry that starts it with `--local`. apps/native/packaging/linux/install.sh:1-60
- Started from a terminal, use `wks-native --local`. Bare `wks-native` on Linux looks for a hub that is already running. apps/native/README.md:48-49, apps/native/packaging/linux/workspacer-native.desktop
- `wks-native-uninstall` removes exactly the files the installer recorded (and kept update copies). Sessions and settings stay. packaging/linux/uninstall.sh. Real, Linux archive installs only.
- AppImage: `chmod +x Workspacer-0.171.0-linux-x64.AppImage`, run it. No `libfuse2`. Adds no menu entry. apps/native/README.md:117-138
- The CLI is separate. `workspacer run / ps / logs / ...` [#71] is in the `workspacer-server-*` bundle, not in the Linux or macOS app packages; the Windows installer carries it as `workspacer-rust.exe`. So no packaged CLI for Linux arm64 or Intel Mac. package-linux.sh:51-73; package-macos.sh:104-113; packaging/windows/README.txt:20-28; release.yml:202-264

## Requirements
- Claude Code, Codex etc. are separate installs you sign in to yourself. Git is needed for worktrees and Changes. packaging/linux/README.txt:27; packaging/windows/README.txt
- Linux: a Vulkan driver, X11 or Wayland, libxkbcommon. packaging/linux/README.txt:26
- Linux x64 needs glibc 2.35 or newer (Ubuntu 22.04+, Debian 12+, any current Arch/Fedora). Artifact (hard symbol requirement)
- Linux arm64 needs glibc 2.39 (Ubuntu 24.04+, Debian 13+). Debian 12 based systems, Raspberry Pi OS bookworm included, will NOT run it. Artifact
- Windows draws with DirectX, macOS with Metal, Linux with Vulkan. vendor/gpui/src/platform/{windows/directx_renderer.rs,mac/metal_renderer.rs,blade/}

## Updates
- All three desktop OSes can now update in the app: Settings > About > Install and restart. New in v0.171.0 for macOS and Linux. apps/native/src/shell/updates.rs:6-14; CHANGELOG.md
- Checked at launch (after 8 s) and every 6 hours. The download is checked against its SHA-256. apps/native/src/ui/shell/updater.rs:10,43; apps/native/README.md:236-239
- macOS and Linux keep the old version 14 days, roll back by themselves if the new one does not start, and offer Roll back. Windows has no rollback. updates/trial.rs:33; packaging/windows/README.txt ("There is no rollback on Windows")
- Not self-updating: a folder you cannot write, an archive you never ran `./install.sh` on, a package manager's copy. updates/kind.rs; apps/native/README.md:104-108
- Installing an update leaves running agents running; so does a crash. A plain Quit stops them. services/claudemon/src/agent_shim.rs:17-25
- An agent left with no app to reconnect to is stopped after 30 minutes. agent_shim.rs:42

## "One binary, no webview, no Electron, no Node"
- No Electron: true. The app was deleted from the repo; last release v0.170.0. CHANGELOG.md
- No webview, no browser engine: true. The UI library's optional `webview` (wry) feature is off, neither lockfile resolves wry, CEF or WebKit, and the shipped binary has no such strings. apps/native/Cargo.toml:44; vendor/gpui-component/Cargo.toml:75; Artifact
- No Node: true for the app and hub; CI smoke-tests the server bundle without it. Some agent CLIs and plugins need Node themselves. release.yml:270-272; packaging/windows/README.txt
- "One binary" needs care. The window, hub, MCP tools and session engine ARE one executable and one process (`--local`). But each agent now runs under a small helper, `wks-shim` (0.5 MB, shipped beside it), so agents survive an update or crash. Windows also ships `workspacer-rust.exe`. agent_shim.rs:1-18; package-linux.sh:51-54
  - Safe: "The app, the hub and the session engine are one Rust program." Unsafe: "one binary", "no helper processes", "0 helpers".

## Performance limits in code
- An open conversation keeps at most 2,000 rows and 4 MiB of text; 64 KiB a row. apps/native/src/conversation/transcript.rs:10-12
- Up to 16 other sessions and 8 children are kept ready for a quick return, 16 MiB of text for each group. conversation_controller.rs:27-33. So the 4 MiB is per open chat, not the app.
- A chat opens with its newest 200 items; older ones load as you scroll. apps/native/src/controller.rs:106-108
- Streaming updates reach the window at most 20 times a second (50 ms), NOT 30. controller.rs:103-105 (same in v0.171.0). apps/native/README.md "Performance boundaries" still says 30: stale.
- Network and JSON work run off the UI thread. apps/native/README.md:1511; src/embedded/mod.rs:157

## Measured numbers (apps/native/VALIDATION.md): all on a software GPU or none, Linux only
- Launch to first frame, warm: 218 ms with its own engine, 170 ms for `--demo`; 534 ms cold (`--demo`, file cache dropped). Medians, headless sway, software GPU, 4 cores, non-LTO build, 2026-12-22. "Linux launch and idle cost"
- Idle window with no sessions: UI thread 1.9 ms of work a second (about 0.2% of a core), 8 wakeups a second. Same setup.
- Long chat (809 rows, 4.2 MB): idle frame 3.0 ms, scrolling up 3.7 ms median (22 ms worst), benchmark with no GPU. "Long chats"
- Memory: 92 MB peak after scrolling a 600-turn chat, but that is a bench process, not the app. An old fixture run (2026-09) had 132 MB RSS. No current whole-app memory number.
- Fair quote if any: "First frame in about a fifth of a second on our Linux test box, with a software GPU." No real GPU, macOS or Windows measurement exists. Never compare speed or memory with Electron: the file says this does "not establish ... a speedup over Electron".
- Best left off the home page, download size aside.

## Telemetry
- None in the app, hub, engine or TUI. No analytics or crash-report crate in any Cargo.lock; no analytics host in the Rust source or shipped binary. The hits for "telemetry"/"analytics" are local session stats in a local SQLite file; one "posthog" is an MCP server name in a test (claude_stream/translate.rs:2158). grep
- What it does call by itself: api.github.com for updates (updates.rs:43) and registry.npmjs.org for newer agent CLIs (src/launch/provider_cli.rs:1045), each every 6 hours. Neither sends an identifier; user agent "Workspacer-Native". The rest happens when you use a feature (Jira, GitHub, Azure DevOps, plugin installs, phone push, linked machines).
- So "No telemetry" is safe; "makes no network calls" is not.
- The website itself DOES use PostHog. landing/analytics.js. Say "no telemetry in the app", not on this page.

## License, source, build
- MIT. LICENSE
- Build and run from source: `git clone https://github.com/DJTouchette/workspacer && cd workspacer && make run-native-local`. Still right. Makefile:65-75. One `cargo build`, no Node or Go.
- `make dev` = same, debug build. `make install` (Linux) builds the package and installs it to `~/.local`, shim included. `make run-native-local` does not build the shim, so agents run directly and stop if the app crashes. Makefile:31-75; agent_shim.rs:17
- Needs current stable Rust (edition 2024). Debian/Ubuntu: `sudo apt-get install libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev libwayland-dev libssl-dev libasound2-dev libvulkan1 mesa-vulkan-drivers`. macOS: Xcode command line tools. Windows: MSVC toolchain and VS C++ build tools. apps/native/README.md:292-302
- `wks-native --demo` works: fixture sessions, no credentials read, no model called. `wks-native --help` (Artifact); src/main.rs:65
- Rust throughout: about 590,000 lines incl. tests, excluding vendored code. wc over apps, services, crates
- About 5,500 Rust test functions (native 1,511, hub 1,815, engine 1,601, TUI 540, crates 71). A grep count of `#[test]`-style attributes, not a run.
- CI runs the native app's test suite on Linux, macOS and Windows; other crates mostly on Linux. .github/workflows/native-client.yml:19-41

## Electron app
- Deprecated and deleted; final release v0.170.0, installers still on the releases page. CHANGELOG.md
- First launch of a fresh native install imports settings, sessions, jobs, library and usage history, only reading the Electron app's files. src/embedded/electron_import.rs:1-19; apps/native/README.md:610-631
- Later: Settings > About > Import from the Electron app, or `wks-native --local --import-electron`; your current data is moved to a backup folder first.

## State and honest limits
- Pre-1.0; `--help` still says "Experimental native Workspacer client". "Alpha" is only the landing page's word, but fits.
- 45 stable releases so far; the recent ones came days to weeks apart. Releases API
- No sandbox. Agents run as you, on your files. Worktrees separate branches, not machines; plugins are trusted local code. SECURITY.md:45-57. (Codex and Claude Code have their own approval/sandbox modes; Workspacer adds approvals, not a sandbox.)
- One person per hub: tokens carry access levels, there are no accounts. README.md:183-186
- Quit stops local agents unless "Keep running when closed" is on (that only minimizes) or they run on `workspacer serve`. src/ui/shell/settings.rs:878-886
- Agents that outlive the app without a window: `workspacer serve --detach`. [#71]
- Phone client is `/m-next`; it is served by the hub, over Tailscale, off until enabled. README.md:120-130
- OpenCode does not work and is refused; Pi too. New Agent starts Claude, Codex, Antigravity and any configured ACP agent; Copilot only as a spawned child. services/hub-rs/src/services/launch/spawn_plan.rs:260-268; docs/features.md:9,42; README.md:113-116

## Download matching (tested against v0.170.0, v0.171.0 and nightly names)
The old patterns do not pick a wrong file: x64 and arm64 names never cross-match. The fault is what they miss: Intel Macs always get the Apple Silicon `.dmg`, Linux arm64 always gets x64, and neither new build is even listed.
```js
var PKG = {
  winX64:        /^Workspacer-Setup-\d[\w.-]*-x64\.exe$/,
  macArm64:      /^Workspacer-\d[\w.-]*-macos-arm64\.dmg$/,
  macX64:        /^Workspacer-\d[\w.-]*-macos-x64\.dmg$/,
  linuxX64:      /^workspacer-\d[\w.-]*-linux-x64\.tar\.gz$/,
  linuxArm64:    /^workspacer-\d[\w.-]*-linux-arm64\.tar\.gz$/,
  appimageX64:   /^Workspacer-\d[\w.-]*-linux-x64\.AppImage$/,
  appimageArm64: /^Workspacer-\d[\w.-]*-linux-arm64\.AppImage$/
};
```
- Keep `$` (drops `.sha256`), the `\d` (drops `workspacer-server-*` / `-claudemon-*`) and case sensitivity.
- Mac: every browser's user agent says "Intel Mac OS X". Safari and Firefox give no way to tell. Chrome/Edge do: `navigator.userAgentData.getHighEntropyValues(['architecture'])` gives `arm` or `x86`. Default to arm64, label it "macOS (Apple Silicon)", and ALWAYS show an "Intel Mac" link beside it.
- Linux: arm64 if the UA has `aarch64`/`arm64` (Firefox) or the same call returns `arm` (Chrome's UA always claims x86_64). Otherwise x64, with an arm64 link.
- Windows: the x64 installer always; there is no arm64 build.
- Phones, tablets, iPads posing as Macs, ChromeOS: no direct download.
- Always list all seven. Without the API, link to /releases/latest. A tested `detect()` is in /tmp/claude-0/s/574739601428/scratchpad/dlscript/pick.mjs.

## Top things worth saying on a home page
1. A 32 to 37 MB download for Windows, macOS (Apple Silicon and Intel) and Linux (x64 and arm64).
2. The app, the hub and the session engine are one Rust program. No Electron, no webview, no Node.
3. It updates itself on all three systems, and your agents keep working through the update.
4. On macOS and Linux, an update that will not start rolls itself back.
5. No telemetry in the app. No account. Your CLIs and your subscriptions.
6. MIT, one `cargo build`: `make run-native-local`. Try `wks-native --demo` without an agent or a login.
7. Say plainly: alpha, builds not signed yet (one command on macOS, a SmartScreen click on Windows), not a sandbox.
8. For Arch/Omarchy: the archive or AppImage today. `yay -S workspacer-bin` only after the AUR key is set and a release publishes.

## Things the old page says that are now false
1. "The Mac build is Apple Silicon only ... There is no Intel build." There is, since v0.171.0.
2. Linux listed as x64 only. arm64 archive and AppImage exist.
3. "on macOS and Linux you install the new download yourself". Both install updates in the app now.
4. "1 binary", "one Rust binary", "no helper to keep in step with the app". A `wks-shim` helper ships beside it and runs per agent.
5. "Quit, and everything it started is shut down" is still true of Quit, but updates and crashes now leave agents running.
6. "Screen updates are capped near 30 a second". It is 20.
7. "34 MB linux package", "about 107 MB" unpacked. v0.171.0 is 36.4 MB and 113 MB.
8. OpenCode as a child agent, and "4 agent CLIs" with it in the list. OpenCode is refused; Antigravity and ACP agents are missing.
9. "The app's own New Agent starts Claude Code or Codex." Also Antigravity and configured ACP agents.
10. The download list offers no Intel Mac or Linux arm64 file.
