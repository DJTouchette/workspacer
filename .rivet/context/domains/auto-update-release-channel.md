---
title: Updates and release channels (native updater, stable vs nightly)
tags: [auto-update, native, release, nightly, distribution, windows, signing]
related_paths:
  - "VERSION"
  - "scripts/check-version.mjs"
  - "apps/native/src/shell/updates.rs"
  - "apps/native/src/shell/update_helper.ps1"
  - "apps/native/src/shell/updates/kind.rs"
  - "apps/native/src/shell/updates/stage.rs"
  - "apps/native/src/shell/updates/swap.rs"
  - "apps/native/src/shell/updates/trial.rs"
  - "apps/native/src/shell/updates/relaunch.rs"
  - "apps/native/packaging/linux/uninstall.sh"
  - "apps/native/src/ui/shell/updater.rs"
  - "apps/native/src/shell/data_dir.rs"
  - "apps/native/packaging/windows/installer.nsi"
  - "apps/native/scripts/package-windows.mjs"
  - "apps/native/scripts/resolve-nsis.mjs"
  - "apps/native/scripts/sign-windows.ps1"
  - "apps/native/scripts/windows-payload.mjs"
  - "apps/native/scripts/test-windows-installer.ps1"
  - "apps/native/scripts/package-macos.sh"
  - "scripts/build-input.py"
  - "apps/native/scripts/package-linux.sh"
  - "apps/native/scripts/package-appimage.sh"
  - "apps/native/packaging/linux/AppRun"
  - "apps/native/packaging/macos/entitlements.plist"
  - "packaging/aur/workspacer-bin/PKGBUILD"
  - "scripts/aur-update.py"
  - "docs/macos-notarization.md"
  - ".github/workflows/release.yml"
  - ".github/workflows/rust-native-preview.yml"
  - "scripts/electron-feed-bridge.py"
  - "scripts/finalize-nightly.py"
  - "scripts/check-nightly-preview.py"
  - "scripts/smoke-server-bundle.py"
  - "scripts/hub-migration.py"
  - "services/hub-rs/migration.json"
owner: Damien Touchette
last_reviewed: 2026-11-14
---

# Updates and release channels

The released product is the native app. Its updater is
`apps/native/src/shell/updates.rs` with the Windows helper
`apps/native/src/shell/update_helper.ps1` and, on macOS and Linux, the modules
under `apps/native/src/shell/updates/`. The Electron updater is covered only by
the short note at the end.

## Version source

The release version is the root `VERSION` file (one line). Native packaging
scripts, `release.yml` and build stamps read it; `scripts/check-version.mjs`
fails CI and the release gate when it is not a single release version.
Nightly builds rewrite it to `<version>-nightly.<stamp>` in the runner.

## Native updater

Channel follows the installed version: a version containing `-nightly` checks
the rolling `nightly` tag, anything else checks `/releases/latest` (which
excludes prereleases). There is no channel selector.

`check_result` resolves the latest version from this platform's package name
(`Workspacer-<v>-macos-<arch>.dmg`, `workspacer-<v>-linux-<arch>.tar.gz`, or
`Workspacer-<v>-linux-<arch>.AppImage` when the running install is an
AppImage; `package_asset_for`), on
Windows from the installer name, then from any other platform's package, then
from the release tag. An update is offered only when that version compares
newer. A development build (unparseable version) reports no comparison.

`check_result_with` also reports the install kind (`install`), a
package-manager hint, a reason the install is manual, and a version this
machine rolled back from (`skipped`, from `updates/skipped-version.json`;
that version is not offered again, a newer one is). `installable` is true on
Windows with an installer asset, and on macOS and Linux for a self-updating
kind (below) whose package carries a SHA-256 (GitHub's asset digest, or a
`.sha256` sidecar URL on the release-download prefix) and whose version
matches. Otherwise the Download button opens `download_url`, this platform's
package on the release, offered only when its URL starts with this
repository's `releases/download/` prefix; with no package it opens the release
page.

Windows download (`download`): the asset name must match
`Workspacer-Setup-<v>-x64.exe` or the pre-0.170
`Workspacer-Native-Rust-Preview-Setup-<v>-x64.exe`, with no path separator;
the URL must start with the repository's release-download prefix; size must be
1 byte to 256 MiB and match exactly; when the API supplies GitHub's
`sha256:` asset digest it must match. Without a digest there is no checksum
check on Windows. The file goes into a new random folder under the per-user
`%TEMP%`.

Windows install: the constant PowerShell helper is run by the system
`powershell.exe` with a JSON plan file. It must report `waiting` before the
app quits. After the app exits and nothing else runs from the install folder,
it records `verifying` and runs `Test-Signature`: when the running exe has a
`Valid` Authenticode signature, the installer must be `Valid` with the same
signer subject and the same issuer organization (`O=` from
`IssuerName.Format($true)`, OrdinalIgnoreCase; the intermediate CA may differ
between releases), else the state is `failed`, the
app is relaunched and the helper exits 9. Only a running build whose status is
`NotSigned` records `signature: unsigned` and continues; any other non-`Valid`
status of the running build fails closed (`invalid build`). The app treats a `verifying` state older
than `VERIFY_GRACE` (120 s) as failed (`take_outcome`). Then
it runs the installer silently in place (`/S /D=<install folder>`), requires
exit code 0 and the expected version in `build-stamp.json`, and relaunches the
app with its original arguments either way. State and log are in
`<data folder>/updates/last-update.{json,log}`; `state_dir` uses the preview
folder name until the data folder has been renamed. There is no rollback on
Windows.

### macOS and Linux install (`updates/*.rs`)

- **Kind** (`kind.rs`, cached in `kind::current()`): `Archive` when an
  `installed-files` line canonicalises to the running exe (the
  `install.sh` layout `<prefix>/lib/workspacer-native`); `AppImage` only when
  the canonical `current_exe` is under the canonical `$APPDIR` and `$APPIMAGE`
  is a `workspacer*.appimage` file (case-insensitive), so an inherited
  `APPIMAGE` is ignored; `MacApp` for a `.app` outside AppTranslocation;
  `PackageManager` for anything under `/usr` but not `/usr/local`, or a
  pacman/dpkg-owned `workspacer*` package (`AUR_HINT` =
  `yay -Syu workspacer-bin`); `Manual` otherwise, with a reason.
  `tree_writable` checks `access(W_OK)` on every folder of the install and on
  its parent; a root-owned tree is `Manual`.
- **Download** (`download_package`): asset at most 1 GiB, checksum required,
  sidecar capped at 4 KiB of bytes actually read. Each download goes in a new
  random 0700 folder under `<state>/downloads/` (`create_dir`, file
  `create_new`); a `PREPARING` pid file marks the folder in use so
  housekeeping leaves it.
- **Stage** (`stage.rs`): reopen with `O_NOFOLLOW`, re-hash on that handle and
  unpack from it into `.<name>.staged`. Tar: only `lib/workspacer-native/*`,
  regular files and folders only, `set_preserve_permissions(false)`,
  `set_mask(0o022)`, 10,000 entries / 2 GiB, build stamp must equal the
  release version; `installed-files` and `uninstall.sh` (the archive's, mode
  0755, else the installed one) are carried over. AppImage: ELF with the
  `AI\x02` magic. dmg (macOS only, not compiled or run on Linux CI):
  `hdiutil attach -nobrowse -readonly`, `codesign --verify --deep --strict`,
  plus `-R=anchor apple generic and certificate leaf[subject.OU] = "<team>"`
  when the running app has a Developer ID team (validated as 10
  alphanumerics); always detached.
- **Swap** (`swap.rs`): `renameat2(RENAME_EXCHANGE)` / `renamex_np(RENAME_SWAP)`;
  EPERM is a failure. Fallback: three renames through `.<name>.exchanging` for
  a folder, a hard link aside for a file. The parent folder is fsynced after
  each rename. Journal `update-swap.json` (identity = inode + build-stamp
  version, never `st_dev`) is written durably before every swap (update,
  automatic and manual rollback); `trial::recover` runs first thing in `main`
  and finishes the swap if the new side is in place, else undoes it. A failed
  `perform` whose own undo also fails keeps the journal. While one exists,
  `swap::ensure_no_journal` refuses download, `stage`, `arm`, install and
  rollback; a journal `resolve` cannot settle is never auto-deleted, and the
  launch notice and refusals carry `swap::stuck_help` (what to check, rename
  `.<name>.exchanging` back, delete `update-swap.json`). `clear_previous`
  sets an undeletable copy aside as `.<name>.stale-<n>`.
- **Relaunch** (`relaunch.rs`): Install and restart arms a watcher (the
  current exe, or the `$APPIMAGE` file, run with `WKS_UPDATE_WATCH`) which
  reads a close-on-exec stdin pipe. The arm lapses after 13 minutes and Keep
  editing disarms it (`ReadyHelper::cancel`). Save after the arm lapsed
  re-runs Install and restart, whose probe no longer confirms: the UI
  withdraws the arm and stays open with a notice. A lapsed arm reached by
  any other quit is not run; the watcher gets end-of-file (no relaunch) and
  an update records a `failed` outcome for the next launch. The quit hook (`after_quit`,
  after `backend.stop()`) performs the swap and writes `go` or `fail`; the
  watcher relaunches with the same args and cwd without `APPIMAGE`, `APPDIR`
  or `WKS_UPDATE_WATCH`. Failed starts: non-zero exits other than 130 and
  crash signals; exit 0 and TERM/HUP/INT/KILL/PIPE end the watch. Three
  failures within 45 s each roll back once.
- **Trial** (`trial.rs`, `update-trial.json`): healthy after the window stays
  up 15 s or on a normal quit after it came up; two unhealthy starts roll back
  at the next launch (`on_launch`, which then execs the kept version via
  `restart_as`). A rollback only exchanges; the version rolled back from
  stays as `.previous`, is skipped, and is pruned after 14 days. Every launch
  of the new version records the database it opened (`RustOptions.database`)
  in the trial, in any state and before the other-copy-alive return. Before
  any rollback those databases and `trial::database()` (this process's) are
  read (`user_version`, SQLite with a file-header
  fallback); newer than `previous_formats` (claudemon
  `store::schema::USER_VERSION` at install time) means `blocked`, About
  explains, both copies stay. A rollback does not undo config or other data
  upgrades. The kept copy is pruned 14 days after healthy or replaced by the
  next update. Housekeeping does nothing while a journal exists.
- **UI**: Settings → About shows Roll back (hidden with an explanation when
  blocked), the package-manager hint, an install caption and the notices
  (`ui/shell/updater.rs`).

## Release pipeline

`.github/workflows/release.yml` runs for `v*` tags, PRs, manual dispatches and
a daily 08:00 UTC schedule. The gate checks `VERSION`, chooses nightly mode
for schedule or the nightly input, skips an unchanged nightly SHA, and emits
one timestamp for all legs. When `services/hub-rs/migration.json` exists,
nightly mode also runs `python3 scripts/hub-migration.py ready`; failure
defers the nightly unless a manual dispatch sets both `nightly=true` and
`migration_preview=true`, which `scripts/check-nightly-preview.py` allows only
on the default branch with a successful `ci.yml` push run for that exact SHA.

`cut-release.yml` is the web button for a stable release (manual, `main` only).
`scripts/cut-release.py` checks the notes, that the tag and release are new and
that the newest `ci` and `native-client` runs on that exact commit passed, then
creates the tag and dispatches `release.yml` with the tag as its ref: a tag
created with `GITHUB_TOKEN` starts no `push` run. `github.event_name` is then
`workflow_dispatch`, so tag conditions must test `github.ref`, never the event.
`native-client` runs on `CHANGELOG.md` pushes so that the commit that prepares a
release, usually text only, has a run to check.

Jobs and what they publish:

- `build` (macOS arm64, Linux x64) and `build-windows` (the same steps, as a job
  of its own so that the Windows installer does not wait for the Mac): the web client, the Rust
  backend and claudemon; `workspacer-server-<os>-<arch>` and
  `workspacer-claudemon-<os>-<arch>` bundles. The server bundle holds
  `workspacer-rust` (and a `workspacer` copy), `claudemon`, `wks-tui`, `wks-shim`,
  `examples/`, a README and a build stamp. No Electron installer is built.
- `native-windows-build` and `native-windows-tools`, then `native-windows-package`:
  `Workspacer-Setup-<v>-x64.exe` and its `.sha256`, written to
  `apps/native/target/package/`.
- `native-macos-build`, `native-macos-x64-tools`, then `native-macos` (arm64 and
  x64 legs, all on Apple silicon; x64 is cross-compiled and smoked with Rosetta): `Workspacer-<v>-macos-arm64.dmg` and
  `Workspacer-<v>-macos-x64.dmg`, each with a `.sha256`. Ad-hoc signed and not
  notarized, except on a stable tag when the gate's `macos_signing` output is
  `developer-id` (see "macOS signing" below).
- `native-linux` (x64 and arm64 legs): `workspacer-<v>-linux-x64.tar.gz` and
  `workspacer-<v>-linux-arm64.tar.gz`, and AppImages made from those same
  archives, `Workspacer-<v>-linux-x64.AppImage` and
  `Workspacer-<v>-linux-arm64.AppImage`, each with a `.sha256`. No `.deb`.
- `aur` (only on the `release: published` event, see "AUR" below).

Version-tag attachment uses a **draft** GitHub release with notes cut from
`CHANGELOG.md`; a missing tagged section fails the notes step. Building a tag
is not publishing: a draft is invisible to `/releases/latest`.

### Windows signing

Signing is conditional. Three steps (Azure login, sign `wks-native.exe` and
`workspacer-rust.exe` before packaging, sign the installer) run only when the
ref is a `v*` tag, the run is not a nightly, and the `AZURE_CODESIGN_PROFILE`
repository variable is non-empty (`apps/native/scripts/sign-windows.ps1`).
Otherwise the installer is unsigned, as before. Do not assert that a given
Windows artifact is signed without checking it.

### macOS signing

The gate decides `macos_signing` once: `developer-id` when the ref is a `v*`
tag, the run is not a nightly, `APPLE_CERTIFICATE_P12_BASE64`,
`APPLE_CERTIFICATE_PASSWORD` and `APPLE_TEAM_ID` are set, and either
`APPLE_API_KEY_P8_BASE64` + `APPLE_API_KEY_ID` + `APPLE_API_ISSUER_ID` or
`APPLE_ID` + `APPLE_APP_PASSWORD` are set; otherwise `adhoc` (certificate
without notary credentials warns). In `developer-id` mode each macOS leg
imports the certificate into a temporary keychain, stores a notarytool
profile there, and `package-macos.sh` (via `WKS_MACOS_SIGN_IDENTITY`,
`WKS_MACOS_KEYCHAIN`, `WKS_MACOS_NOTARY_PROFILE`) signs each program and the app
with the hardened runtime and `packaging/macos/entitlements.plist`, notarizes
and staples the app, then signs, notarizes and staples the `.dmg`, and
requires `spctl` acceptance; the smoke step re-checks tickets and flags, and
an `always()` step deletes the keychain. `adhoc` mode is byte-for-byte the
previous behaviour (same codesign calls, same Info.plist). None of these
secrets were configured as of this review, so no notarized build has been
produced yet. Setup: `docs/macos-notarization.md`.

### Linux AppImage

`apps/native/scripts/package-appimage.sh` runs after `package-linux.sh` in
each Linux leg and builds from the archive, not a rebuild. It pins
appimagetool 1.9.1 and type2-runtime 20251108 by SHA-256 per arch (static
runtime: no libfuse2 needed to run). `AppRun` adds `--local` when started
without arguments. No update information is embedded (`-u`/`-g` are not
passed, and the smoke step asserts `--appimage-updateinformation` is empty).
`AppRun` starts `workspacer` or `wks-tui` when that is the first argument or the
name of the link used (`$ARGV0`). The smoke compares the programs and `build-stamp.json` with the
archive's byte for byte and launches `--help` with
`APPIMAGE_EXTRACT_AND_RUN=1`. At run time the AppImage runtime sets
`$APPIMAGE` (the `.AppImage` file's path) and `$APPDIR` (its temporary mount);
`current_exe()` points inside the mount, so anything that replaces or
relaunches an AppImage install must use `$APPIMAGE`.

### AUR

`packaging/aur/workspacer-bin/PKGBUILD` (committed with placeholder
`pkgver` and `SKIP` sums; `.SRCINFO` beside it) installs the release archive
into `/usr/lib/workspacer-native` with `/usr/bin` links to `wks-native`,
`workspacer` and `wks-tui`. `scripts/test-aur-package.sh` builds and installs it
in an Arch container (run by the x64 Linux leg, nightlies excepted). The
`aur` job runs only on `release: published` (the `gate` job is skipped for
that event, so nothing builds), only for a non-prerelease `vX.Y.Z` tag, and
only when `AUR_SSH_PRIVATE_KEY` is set (otherwise a notice and success). It
downloads both Linux archives from their public URLs, runs
`scripts/aur-update.py` (fills version/sums, cross-checks `.sha256`), runs
`makepkg --verifysource` and `--printsrcinfo` in `archlinux:base-devel`
(makepkg's `.SRCINFO` is published; a difference from the script's own is a
warning), checks the AUR host key against its published Ed25519 fingerprint,
and pushes to `aur@aur.archlinux.org/workspacer-bin.git` (no commit when
unchanged). Tag builds cannot do this: their release is a draft and the
PKGBUILD's URLs would 404 until it is published by hand.

### Electron feed files on native releases

v0.170.0 was the last Electron release. Installed copies still poll for
`latest*.yml`.

- Stable tags other than `v0.170.0` download v0.170.0's `latest*.yml` and
  attach them **unchanged** to the new draft, so an Electron 0.170.0 install
  asking `/releases/latest` reads "version 0.170.0" and reports up to date.
- The nightly publishes copies rewritten by `scripts/electron-feed-bridge.py`
  so each `url`/`path` is an absolute link to the v0.170.0 asset; the last
  Electron nightly then updates itself to 0.170.0.

Both are best effort: a missing v0.170.0 feed warns and the release proceeds.

## Nightly rollout failure boundary

The publish job waits for all matrix build legs and the native Windows, macOS
and Linux packaging/smoke jobs, serializes on a shared nightly lock,
and checks expected assets before changing the live release. It removes stray
drafts, uploads a new draft, deletes the old live release, deletes/polls the tag
up to six times, then publishes the new draft. A build or pre-deletion upload
failure leaves the old release in place.

`scripts/finalize-nightly.py` validates the uploaded draft against the local asset
names/sizes and exact built commit, publishes with an explicit JSON boolean, then
independently verifies non-draft release state, assets and the actual tag target.
A successful PATCH exit code or a `published_at` timestamp alone is insufficient:
an observed release remained draft with public download URLs returning 404. The
fake-GitHub publication regressions run in primary CI and before release mutation.

This sequence is **not atomic**. After old-release deletion, failed tag cleanup
or failed draft publication can leave no live nightly. The tag check retries
propagation delays, but a failed lookup is not independently distinguished from
an absent tag by that shell condition. Avoid promising uninterrupted feed
availability or automatic rollback. The workflow's own comments use stronger
language than its executable sequence supports.

## Native Windows installer

`native-windows-build` compiles `wks-native` in release mode and uploads it
with the x64 CRT DLLs from that runner, with file SHA-256s and provenance.
`native-windows-tools` does the same for `wks-shim`, `wks-tui` and the unshipped
`native-harness`. `native-windows-package` downloads those and the
Windows backend executable from `build-windows`, verifies every hash against
the receipts, optionally signs, packages and smoke-tests. It does not compile
Rust.

Windows release builds of the app and its probe compile the hub, claudemon and
`wks-native` crates with `codegen-units = 4`, and `workspacer-rust` only the hub (`OWN_CODEGEN_UNITS`, passed with `--config`);
everything else keeps the profile's 1. Measured on 2026-12-31 on one CPU model
(EPYC 9V45): app build 21:26 to 15:26, exe +6.3%, no difference in
`native-harness` benchmarks. LTO off ran up to 9% slower with 1 unit and
up to 29% slower with 16. Defender is
already off on GitHub's Windows images. The same job varies by 60% with the
CPU GitHub hands out: compare runs only after checking the model.

`apps/native/scripts/resolve-nsis.mjs` finds `makensis`: `MAKENSIS`, then
`PATH`, then the standard Program Files folders. The release job uses the
runner's NSIS. Icons come from `apps/native/packaging/icons`.

`windows-payload.mjs` stages `wks-native.exe`, standalone
`workspacer-rust.exe`, Visual C++ runtime DLLs, licence/icon/README, optional
examples and build stamp. It includes no Go services, `desktop-host.cjs` or
Node runtime.

The NSIS product and identity are **"Workspacer Native"** / `Workspacer.Native`
(`installer.nsi`). The earlier preview identity ("Workspacer Native Rust
Preview", `Workspacer.Native.RustPreview`) is handled as legacy: with no
`/D=`, the installer installs over this product's recorded folder, else a
preview install's folder, else the default; a preview registration replaced in
place is retired (uninstall key, registry key, shortcuts) so Windows lists one
app; a preview in a different folder is left alone. The installer never
touches `%LOCALAPPDATA%\Workspacer Native` or the preview data folder. The app
itself renames the data folder on first launch (`apps/native/src/shell/data_dir.rs`)
when that is safe; device-local settings keep their preview-path scope key
(`RustOptions::settings_scope`).

Start menu and finish-page launches pass `--local`. Uninstall removes owned
package files and preserves user data and unknown files.

The Windows smoke (`test-windows-installer.ps1`) covers install, upgrade from
a preview, payload hashes, shortcuts, registrations, the installed CLI's
`--help`, and `native-harness rust-probe` with Node absent from PATH. The
harness is not the installed GUI executable: this is backend/installer
evidence, not visual launch verification.

`.github/workflows/rust-native-preview.yml` separately builds and smokes a
preview installer of any branch on manual dispatch. It publishes nothing and is
not a `needs` dependency of `release.yml`. `release.yml` itself runs on a pull
request only when it changes the packaging; the nightly packages everything
else that merged.

## Native macOS packages

`native-macos-build` compiles `wks-native` per architecture.
The `.dmg`'s other programs (`workspacer-rust`, `wks-tui`, `wks-shim`) come from
the `build` job's macOS leg for arm64, the same files the server bundle ships,
and from `native-macos-x64-tools` for x64. `native-macos` verifies them with
`scripts/build-input.py` (hash, commit, run, version, exact file list, same
compiler), then packages, signs and smoke-tests. It compiles nothing.

These builds use `OWN_CODEGEN_UNITS` like Windows. GitHub's Mac machines have 3
cores and 7 GB: with 1 unit per crate the arm64 app build swapped (0.8 GB) and
then sat on one core for most of ten minutes. Measured on 2026-12-31 on the
same machine type: 30:58 with 1 unit, 17:20 with 4, 19:36 with 16. An account
gets 5 Mac machines at once; a release uses 4, so another run can delay it.

## Extracted standalone archive smoke

After creating each platform's standalone server archive, the release matrix runs
`scripts/smoke-server-bundle.py` against the extracted archive. It validates the
source/platform stamp and CLI alias, starts with isolated home/config/data/database,
empty PATH and hook initialization disabled, then checks authenticated hub and
brain service readiness, the engine/hook listeners, MCP identity/catalog health and
the bundled web entry. MCP coverage also makes actual `tools/list` requests for
legacy `2025-11-25` and modern `2026-07-28` protocol shapes, including complete-result
and private zero-TTL cache hints for modern discovery. Parent-pipe EOF must yield a
successful joined process exit and closure of all four listeners.

This guard exercises packaged binaries, including actual MCP catalog responses;
it does not establish GUI behavior or every provider/tool operation. No production
state, provider credentials or active daemon is used by the smoke.

## Electron (final 0.170.0)

The Electron app has been deleted from the repository; no release builds an
Electron installer. Installed Electron copies stay on 0.170.0: stable installs
read the carried-forward `latest*.yml`; nightly installs are bridged to 0.170.0
as above.

## Validation scope

Packaging additions (AppImage, AUR, macOS notarization) reviewed 2026-12-05:
the AppImage script was run locally on x86_64 against a stand-in binary
(reproducible output, extract/launch/update-info checks); `package-macos.sh`
was dry-run with stub macOS tools in both modes (ad-hoc calls and
`Info.plist` identical to before); the PKGBUILD's `package()` and
`.SRCINFO` are covered by `scripts/test_aur_update.py`. No real macOS signing,
notarization, makepkg run, AUR push or workflow run has been exercised.

The macOS/Linux installer (2026-12-05) is covered by unit tests in
`shell::updates` (kind detection, tar adversarial entries including PAX and
GNU headers and a PAX size over the cap, swap and journal
recovery at each crash point, schema-blocked rollback against real SQLite,
watcher classification with `/bin/sh`) and an About UI test. It has not been
exercised end to end against a real release, and the dmg path has not been
compiled or run on macOS in this review.

Reviewed 2026-11-14 by reading `updates.rs`, `update_helper.ps1`,
`installer.nsi`, the packaging scripts and `release.yml` in the working tree.
No workflow run, signing, publication or installed update was exercised for
this review. `scripts/write-build-stamp.sh` defines the artifact stamp; see
[server mode and Railway](../modules/server-mode-railway.md) for the cloud host image and [serve CLI](../modules/workspacer-serve-cli.md) for
headless bundle ownership.
