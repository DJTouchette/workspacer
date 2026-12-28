Workspacer Native (Linux)

The native Workspacer client: one binary that owns its Rust hub, engine and MCP
services in process when started with --local, or connects to a hub that is
already running when started without it.

Install for your user (no root needed):

    ./install.sh

That copies the application under ~/.local (set PREFIX to choose another
place, for example PREFIX=/usr/local with sudo), adds a launcher that starts
it with --local, and writes the list of what it installed so ./uninstall.sh
(also installed as wks-native-uninstall) removes exactly those files. Your
sessions, settings and logs are kept.

Run it without installing:

    ./lib/workspacer-native/wks-native --local

Command line tools, on your PATH once ~/.local/bin is:

    workspacer --help     start, follow and answer agents; run a hub
    wks-tui               the terminal client

Completions for bash and fish are found by themselves; for zsh, add
~/.local/share/zsh/site-functions to fpath before compinit.

Requirements: a Vulkan-capable graphics driver, and X11 or Wayland with
libxkbcommon. Agent providers (Claude Code, Codex) are separate installs.

Updates: once installed with ./install.sh, Workspacer updates itself from
Settings > About > Install and restart. It downloads the new archive, checks
it against the release's SHA-256, unpacks lib/workspacer-native beside the
install as .workspacer-native.staged, and swaps it in when the app closes.
The version it replaced is kept as .workspacer-native.previous for 14 days,
so Settings > About can roll back to it (a rollback does not undo data or
config upgrades). Only lib/workspacer-native is replaced; the launcher, icon,
completions, README and links in bin are the ones this install.sh wrote. An
older install therefore gets workspacer and wks-tui there but no links to
them: run ./install.sh from the new archive once, or
lib/workspacer-native/workspacer install-cli for the first of them. An install this user cannot
write (made with sudo, say) is updated by unpacking the new archive and
running ./install.sh again the same way. wks-native-uninstall also removes
the kept, staged and stale copies.

If the app does not start after an update was interrupted and
lib/workspacer-native is missing, put the previous version back by hand
(PREFIX is where you installed, ~/.local by default):

    cd "${PREFIX:-$HOME/.local}/lib" && mv .workspacer-native.exchanging workspacer-native

The AppImage updates itself the same way, replacing the .AppImage file in
place when its folder is writable. The AUR package (workspacer-bin) is
updated by pacman, for example with: yay -Syu workspacer-bin
