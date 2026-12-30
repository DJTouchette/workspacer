#!/usr/bin/env python3
"""Decide which ci.yml jobs a pull request can affect, from the paths it changes.

  git diff --name-only --no-renames BASE HEAD | python3 scripts/ci-changes.py
  python3 scripts/ci-changes.py --all

Prints one `part=true|false` line per part, for $GITHUB_OUTPUT. A path no rule
names affects EVERY part: a new directory costs time until it gets a rule, and
never skips a check. Pushes to main and manual runs use --all, so whatever a
pull request skipped still runs on main.

native-client.yml and release.yml filter by path in their own `on:` blocks.
"""
import sys

PARTS = {
    'crates',      # kernel, TUI and agent shim on Linux
    'claudemon',   # session engine on Linux
    'hub',         # shared backend on Linux, and the TUI against it
    'hub_os',      # shared backend on Windows and macOS
    'shim_win',    # agent shim and the engine reattaching to it, on Windows
    'capability',  # capability parameter source check
    'latency',     # optimized bus latency budget
}
NONE = set()
BACKEND = {'hub', 'hub_os', 'capability'}

# First match wins, so the narrower path comes first. The repo-checks job
# (scripts, generated assets, conflict markers) has no part: it always runs.
RULES = [
    # Prose, the site, and what other workflows build.
    ('docs/', NONE),
    ('landing/', NONE),
    ('packaging/', NONE),
    ('deploy/', NONE),
    ('changelog.d/', NONE),
    ('.rivet/', NONE),
    ('.claude/', NONE),
    ('.workspacer/', NONE),
    ('CHANGELOG.md', NONE),
    ('CONTRIBUTING.md', NONE),
    ('README.md', NONE),
    ('SECURITY.md', NONE),
    ('CLAUDE.md', NONE),
    ('AGENT.md', NONE),
    ('AGENTS.md', NONE),
    ('LICENSE', NONE),
    ('.github/workflows/native-client.yml', NONE),
    ('.github/workflows/native-windows-quick.yml', NONE),
    ('.github/workflows/railway-image.yml', NONE),
    ('.github/workflows/release.yml', NONE),
    ('.github/workflows/cut-release.yml', NONE),
    ('.github/workflows/pr-closed.yml', NONE),
    ('.github/workflows/rust-native-preview.yml', NONE),
    # native-client.yml tests these on all three systems.
    ('apps/native/', NONE),
    ('vendor/gpui/', NONE),
    ('vendor/gpui-component/', NONE),
    # The hub job also runs the TUI against the real backend.
    ('apps/tui/', {'crates', 'hub'}),
    ('services/claudemon/', {'claudemon', 'shim_win', 'hub', 'hub_os'}),
    ('crates/workspacer-shim/', {'crates', 'claudemon', 'shim_win', 'hub', 'hub_os'}),
    ('vendor/portable-pty/', {'claudemon', 'shim_win', 'hub', 'hub_os'}),
    # The path every bus message takes.
    ('services/hub-rs/src/runtime', BACKEND | {'latency'}),
    ('services/hub-rs/src/server', BACKEND | {'latency'}),
    ('services/hub-rs/src/protocol.rs', BACKEND | {'latency'}),
    ('services/hub-rs/src/socket.rs', BACKEND | {'latency'}),
    ('services/hub-rs/tests/bus_latency.rs', BACKEND | {'latency'}),
    ('services/hub-rs/Cargo.', BACKEND | {'latency'}),
    # The kernel's vocabulary and the TUI's methods are checked against it.
    ('services/hub-rs/assets/hub-vocabulary.json', BACKEND | {'crates'}),
    ('services/hub-rs/', BACKEND),
    ('plugins/', BACKEND),
    ('tools/capability-source-check/', {'capability', 'hub'}),
    ('tools/windows-contract-check/', {'hub_os'}),
]


def affected(paths):
    parts = set()
    for path in paths:
        for prefix, touched in RULES:
            if path == prefix or (prefix[-1] in '/.' or prefix.startswith('services/hub-rs/src/')) \
                    and path.startswith(prefix):
                parts |= touched
                break
        else:
            return set(PARTS)
    return parts


def main():
    if sys.argv[1:] == ['--all']:
        parts = PARTS
    elif sys.argv[1:]:
        sys.exit(__doc__)
    else:
        paths = [line.strip() for line in sys.stdin if line.strip()]
        # An empty list is a failed diff, not a pull request without changes.
        parts = affected(paths) if paths else PARTS
    for part in sorted(PARTS):
        print(f'{part}={"true" if part in parts else "false"}')


if __name__ == '__main__':
    main()
