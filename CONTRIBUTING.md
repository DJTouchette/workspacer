# Contributing to Workspacer

Thanks for wanting to help. Workspacer is a monorepo with a native Rust/GPUI
app, a shared Rust backend, a Rust session daemon and a terminal client, so this
guide gets you from a clean checkout to a green build and a mergeable pull
request. (The Electron app and its `/app` web client have been deleted.)

By contributing, you agree to the terms in [Contributor terms](#contributor-terms)
at the bottom of this file.

## Ground rules

- **Be respectful.** Assume good faith, keep discussion technical, and
  remember there's a person on the other end of the review.
- **Small, focused PRs** get reviewed faster than large ones. If a change is
  big or architectural, open an issue first so we can agree on the shape before
  you write it.
- **Don't file security issues as public issues.** See
  [`SECURITY.md`](SECURITY.md) for how those are handled.

## Prerequisites

Toolchains are pinned with [`mise`](https://mise.jdx.dev) via `mise.toml`:

- **Rust** (stable, via `rustup`) — the native app, the shared backend,
  `claudemon` and `wks-tui`. This is all the native app needs; its Linux build
  dependencies are listed in [`apps/native/README.md`](apps/native/README.md#run).
- **Node 22** — repo scripts (`scripts/*.mjs`) and native Windows packaging
- **Go 1.25** — optional historical oracle tooling only; see
  [`scripts/reference/README.md`](scripts/reference/README.md)

If you use `mise`, run `mise install` to get Node and Go at the pinned
versions. Install Rust separately with `rustup`.

## First build

From the repo root:

```bash
make dev              # build and run the native app (debug) with its embedded backend
```

The native app runs the Rust hub, the MCP facade and the `claudemon` engine in
its own process; you don't start them by hand, and there is nothing to
install first.

To build everything:

```bash
make build            # Rust hub, claudemon, TUI and native app
```

`make install` installs no JS dependencies: on Linux it builds the
native app and installs it under `~/.local`. See the [README](README.md#common-tasks-from-the-repo-root)
for the full `make` target list, and the per-component READMEs
(`apps/tui/`, `apps/native/`, `services/claudemon/`) and
[`services/hub-rs/MIGRATION.md`](services/hub-rs/MIGRATION.md) for the shared backend.

## Where things live

| Path                 | What it is                                                        |
| -------------------- | ---------------------------------------------------------------- |
| `apps/native/`       | Native GPUI app (`wks-native`), the standard client; embeds the Rust backend |
| `apps/tui/`          | `wks-tui`, the Rust terminal client                              |
| `services/claudemon/`| Rust session daemon: sessions, PTYs, provider adapters, git      |
| `services/hub-rs/`   | Shared Rust backend: event bus, services, plugins, MCP facade      |
| `docs/`              | design notes, specs, and the feature catalog (`features.md`)     |
| `landing/`           | the static marketing site + user docs                            |

New to the codebase? Good reading order: [`docs/features.md`](docs/features.md)
(what exists and how mature it is), then `landing/docs.html` (the user guide),
then `landing/build.html` (the architecture and hub-bus protocol).

## Making a change

1. **Branch** off `main` (or fork, if you're external):
   `git checkout -b my-change`.
2. **Write the change with tests.** Match the style and structure of the code
   around it. Add or update tests for anything with runtime behavior.
3. **Format and lint** the components you touched (see below).
4. **Run the tests:** `make test` runs the Rust hub, claudemon, TUI, native and kernel suites.
5. **Commit** in logical chunks with clear messages (see below).
6. **Open a PR** against `main` describing what changed and why, with a note
   on how you verified it.

### Formatting & linting

**The format gates are separate CI jobs and no test suite covers them.**
`make test` can be entirely green on a tree that CI rejects on formatting
alone — that is not hypothetical, it has reddened `main`. There is no
`make fmt` target, so run the component checks below for whatever you touched:

| Component | Check CI runs | Fix it with |
| --- | --- | --- |
| `services/claudemon` (Rust) | `cargo fmt --check` | `cargo fmt` |
| `apps/tui` (Rust) | `cargo fmt --check` | `cargo fmt` |
| `services/hub-rs` (Rust) | `cargo fmt --check` | `cargo fmt` |
| `apps/native` (Rust) | `cargo fmt --check` | `cargo fmt` |

Each runs from that component's directory. The Rust crates are separate
workspaces; formatting one does not format the others.

Also gated in CI, and also not covered by the tests:

- `cargo clippy --locked --all-targets -- -D warnings` in `services/claudemon`
  and `apps/tui`; native CI adds `--features ui-tests`.
- `node scripts/check-version.mjs` (`make check-version`): `VERSION` holds a
  single release version.
- `make check-hub-capability-parameters` and `make check-hub-rust-assets` from
  the repository root. Historical Go checks are explicitly pinned optional
  commands, not the shipping backend's CI path.
- **Generated files must be fresh.** `make check-hub-rust-assets` fails when
  `services/hub-rs/assets/launch-instructions.json` no longer matches its
  sources (`assets/skills/`, `assets/manager-doctrine.md`); rerun
  `python3 scripts/generate-rust-launch-assets.py` and commit the result.
- **No unresolved conflict markers**, anywhere in the tree. This job exists
  because `landing/` sits inside no other job's blast radius and once shipped
  conflict markers to the live site.

**What runs when.** A pull request runs the jobs its paths can affect:
`scripts/ci-changes.py` decides for `ci.yml` (a path it does not know runs
everything), and `native-client.yml` and `release.yml` filter in their `on:`
blocks. Main runs every job, plus what is too slow for each pull request:
Windows and macOS lints of the native app, and its optimized build. The nightly
and release tags build and smoke every package. Rust caches are written by main
only, so a red main also leaves pull requests with an old cache.

GitHub runs five Macs at once for this whole repository, so each Mac minute one
job spends is a minute another waits. Hence, for the Mac jobs alone:

- Main skips a suite its pull request already passed on the very same tree
  (`scripts/ci-tested.py`; merge with the latest main in your branch and it
  applies). New dependencies and workflow changes run again.
- When main moves on before a commit's Mac job has started, only the newest
  commit's runs. Closing or merging a pull request stops its jobs.
- Every morning (07:20 UTC) both workflows run everything on main.

There's a `.git-blame-ignore-revs` at the root — bulk-formatting commits are
listed there so `git blame` stays useful. If you do a repo-wide reformat, add
the commit hash to that file.

### Tests

- `make test` runs the hub, claudemon, TUI, native and kernel suites. CI runs the
  first two and native with [`cargo nextest run`](https://nexte.st), which runs
  tests from all binaries at the same time and each in its own process.
- The hub's integration tests are one program, `services/hub-rs/tests/all.rs`:
  linking the backend into one for each file was most of what CI waited for. Add
  `mod <file>;` there for a new file (a test fails if you forget), and run one
  file with `cargo test --test all <file>::`. A test that starts an engine in its
  own process takes `crate::ENGINE` first.
- Prefer testing behavior end-to-end where a change has a runtime surface, not
  just the happy path.
- If you're changing a daemon or the hub bus, exercise the affected flow, not
  only the unit under it.

### Commit messages

- Keep the subject line short and imperative ("Add review-pane push button",
  not "Added" / "Adds").
- Explain the *why* in the body when it isn't obvious from the diff.
- Reference an issue number when there is one.

### Pull requests

- Target `main`.
- Describe the change, the reasoning, and how you verified it.
- Keep the diff scoped to one concern; split unrelated changes into separate PRs.
- Expect review comments — that's the normal path to merge, not a rejection.

## Cutting a release

Releases are cut by hand. **Nothing about the process is automatic on a push
to `main`** — `.github/workflows/release.yml` triggers on `v*` tags,
`pull_request`, `workflow_dispatch` and a nightly `schedule`, and on nothing
else. Pushing to `main` runs CI only, which never publishes a release.

### Versioning

The release version is the root `VERSION` file: one line holding only the
version. Native packaging, `release.yml` and the build stamps read it. The tag
is that version with a `v` prefix (`0.170.1` → `v0.170.1`), and
`scripts/changelog-section.mjs` looks the version up in `CHANGELOG.md` by that
number.

`scripts/check-version.mjs` fails CI and the release gate when it is not a
single release version.

**Those are the only places the product version is declared**: `VERSION`,
which you edit by hand, and the CHANGELOG heading you write by hand. Everything else derives it at
build time and needs no edit: the native packaging scripts and `release.yml`
read `VERSION` (to name the downloads and stamp `WKS_STAMP_VERSION` into the
bundles), and the nightly job appends its `-nightly.<stamp>` tail to it.

**The component versions are deliberately independent and stay put.**
`services/claudemon/Cargo.toml` and `apps/tui/Cargo.toml` have been `0.1.0` for
the life of the project — that is what `claudemon --version` prints, and
`release.yml` says so in as many words where it explains why the build stamp
exists. `services/hub-rs/Cargo.toml` and `apps/native/Cargo.toml` likewise
have independent crate versions. Bumping any of them
to match the release version would be a new claim, not a fix. Version strings in tests
(for example the release-tag fixtures in the hub's tests) are fixtures — arbitrary by design — and
must not be swept along with a bump.

**Do sweep the prose for a version somebody guessed at.** Docs written before
the number was picked tend to name the *next* release, and that guess goes
stale the moment a different number is chosen. Before tagging:

```bash
grep -rnE '\b(pre-)?v?0\.1[0-9]{2}(\.[0-9]+)?\b' \
  docs/ landing/ services/*/README.md README.md
```

and fix anything that names a version that will never exist. Cutting `0.160.0`
turned up four sites reading `pre-0.151` and a `docs/features.md` section
headed `NEXT RELEASE (v0.150)` for something that had already shipped in
`0.150.0`.

### CHANGELOG.md is the single source for release notes

Write each unreleased note as a file in [`changelog.d/`](changelog.d/README.md),
not in `CHANGELOG.md`: two open pull requests then never conflict over it.
Everything else derives from the two:

- the **GitHub release body**, cut at tag time by
  `scripts/changelog-section.mjs`;
- the **nightly** release body, which is the `[Unreleased]` section with the
  notes in `changelog.d/` — because that is exactly what a nightly is.

Write entries by what a *user* notices, not by commit.
`changelog-section.mjs` **exits nonzero when the tagged version has no
section**, which fails the tag build rather than publishing an empty release
page.

### The steps

1. **Get `main` green**, including the format gates above — `make test`
   does not cover them.
2. **Fold the notes** with `node scripts/changelog-section.mjs --fold`, read the
   `[Unreleased]` section of `CHANGELOG.md` through, then promote it by
   renaming the heading to `## [X.Y.Z] - YYYY-MM-DD`. If that version already has
   a section, because it was prepared before and not released, join the two: only
   the first would reach the release page. Do **not** leave an
   empty `[Unreleased]` behind. Start the next one when the first entry exists, directly below
   the file's prose header.
3. **Bump `VERSION`** to `X.Y.Z`, run `make check-version`, and commit it with
   the CHANGELOG edit.
4. **Start the build:** on github.com, open **Actions → Cut release**, press
   **Run workflow** and keep `main`. It tags `main`'s newest commit as `vX.Y.Z`
   and starts `release.yml` on that tag. Merge nothing else until it has: a new
   commit needs its own green checks. It refuses, and says why, unless
   `ci` and `native-client` are green on that commit, every note is in the
   version's section and the tag is new. Do not make the tag on the Releases
   page: that publishes a release before its files exist. By hand, the same is
   `git tag vX.Y.Z && git push origin vX.Y.Z`, without those checks.
5. **Wait for every job.** The `build` legs (Windows, macOS, Linux) attach
   the standalone `workspacer-server-*` / `workspacer-claudemon-*` bundles.
   The native jobs attach `Workspacer-Setup-<v>-x64.exe`,
   `Workspacer-<v>-macos-arm64.dmg`, `Workspacer-<v>-macos-x64.dmg`,
   `workspacer-<v>-linux-x64.tar.gz`, `workspacer-<v>-linux-arm64.tar.gz`,
   `Workspacer-<v>-linux-x64.AppImage` and `Workspacer-<v>-linux-arm64.AppImage`,
   each with a `.sha256` beside it. No Electron installer is built. The
   release also re-attaches v0.170.0's `latest*.yml` unchanged, so installed
   Electron 0.170.0 copies report "up to date" instead of an update error.
6. **Publish the draft by hand.** This is the step that is easy to miss:
   `release.yml` creates the GitHub Release with `draft: true`. A draft is
   invisible to `api.github.com/repos/.../releases/latest`, which is the
   endpoint the landing page's download button reads. Until a human hits
   **Publish release**, the site still offers the previous version and the
   native app's update check sees nothing new.

   Publishing the draft is not the whole story. Flipping `draft` to `false`
   does not by itself reassign `/releases/latest` to the new tag. During the
   `0.160.0` cut, `/releases/latest` still resolved to `0.150.0` after the
   draft was published. A second call, a `PATCH` on the release with
   `make_latest=true`, was required before `/releases/latest` pointed at
   `0.160.0`. On github.com, tick **Set as the latest release** before
   publishing. After publishing, re-query `/releases/latest` yourself and
   confirm it resolves to the new tag. Do not assume the publish step did it.

   Publishing also starts `release.yml` again for the `release` event, which
   runs only the `aur` job: it updates the AUR package `workspacer-bin` from
   the now-public Linux archives, when the `AUR_SSH_PRIVATE_KEY` secret is
   set (see [`apps/native/README.md`](apps/native/README.md#arch-linux-aur)).
   Without the secret it skips with a notice.
7. **Check the release page** actually has every platform's download and its
   `.sha256` before you announce it. The native attach step fails on a missing
   file, but the server-bundle and Electron-feed steps use
   `fail_on_unmatched_files: false`, so a missing bundle does not fail the run.

### Nightlies

The rolling `nightly` prerelease rebuilds `main` on an 08:00 UTC cron, and
the gate job skips the build when nothing has landed since the last one. To
force one, dispatch it manually:

```bash
gh workflow run release.yml -f nightly=true
```

or use **Actions → release → Run workflow** and tick `nightly`. A plain
`workflow_dispatch` of a branch **without** `nightly=true` is only a build
smoke-test: it uploads artifacts and publishes nothing. On a `v*` tag it builds
that tag's draft release, as pushing the tag does.

Nightly is a prerelease on the fixed `nightly` tag, rolled publish-last so a
failed build leaves yesterday's nightly live. A native nightly build (its
version contains `-nightly`) checks the `nightly` tag for updates, and a stable
build checks `/releases/latest`, which excludes prereleases, so neither moves
onto the other channel. Going back to stable means installing a release build
by hand. The nightly also carries a bridged copy of v0.170.0's `latest*.yml`
(`scripts/electron-feed-bridge.py`) so the last Electron nightly updates itself
to the final Electron release.

### Known gaps, so nobody rediscovers them

- **macOS notarization is conditional.** Stable `v*` tag builds are signed
  with a Developer ID certificate (hardened runtime), notarized and stapled
  only when the `APPLE_CERTIFICATE_*`/`APPLE_TEAM_ID` secrets and one set of
  notary credentials are configured (see
  [`docs/macos-notarization.md`](docs/macos-notarization.md)); none are yet.
  Otherwise, and for every nightly and PR build, the `.dmg` is ad-hoc signed
  and a downloaded copy needs `xattr -cr /Applications/Workspacer.app` once.
  Both Apple Silicon and Intel `.dmg` files are built.
- **Windows signing is conditional.** The installer and the executables in it
  are signed with Azure Trusted Signing on `v*` tag builds only when the
  `AZURE_CODESIGN_PROFILE` repository variable is set (see
  [`docs/windows-code-signing.md`](docs/windows-code-signing.md)). Nightlies,
  PR builds and tag builds without that variable are unsigned.
- **In-app install of updates is Windows-only.** On macOS and Linux the app
  reports a newer release and its Download button fetches that platform's
  package; installing it is manual.
- **Linux ships as a `.tar.gz` with a per-user installer, an AppImage made
  from the same archive, and the AUR package `workspacer-bin`** (stable
  releases only, pushed when a release is published and `AUR_SSH_PRIVATE_KEY`
  is set). There is no `.deb`, and the AppImage carries no AppImageUpdate
  information.
- `scripts/check-doc-drift.sh` is informational unless `WKS_DOC_DRIFT_STRICT=1`
  and is **not wired into CI** — it runs via `make docs-drift`. It only greps
  four component READMEs for maturity words; it does not look at `landing/` or
  `docs/`.

## Reporting bugs & requesting features

- **Bugs:** open an issue with what you did, what you expected, what happened,
  and your OS + which agent backend (Claude Code / Codex / OpenCode) you were
  running. Logs or a minimal repro help a lot.
- **Features:** open an issue describing the use case before writing code, so we
  can talk through the design. `docs/features.md` shows what's already built.

## Contributor terms

Workspacer is distributed under the [MIT License](LICENSE).

By submitting a contribution (a pull request, patch, or any other work) you agree
that:

1. You are legally able to make the contribution, and it is your original work
   (or you have the right to submit it).
2. You license your contribution to the project under the MIT License, the same
   terms as the project as a whole.

If your employer has rights to work you create, make sure you have permission to
contribute before you do. If we ever adopt a formal Contributor License Agreement
(CLA), we'll ask you to sign it; until then, this section is the agreement.

This is not legal advice. If any of the above is a problem for your situation,
open an issue or email **djtouchette1993@gmail.com** before contributing.
