---
title: Configuration (two writer implementations)
tags: [config, settings, defaults, concurrency, mtime-gate, config-lock, wholesale]
related_paths:
  - "services/hub/cmd/brain/config.go"
  - "services/hub/cmd/brain/config_defaults.json"
owner: Damien Touchette
last_reviewed: 2026-09-26
---

# Configuration: writers, merge semantics, and state loss

## Sources and ownership

`config.yaml` has one writer in this repository: Rust
`services/hub-rs/src/services/shell/config.rs` inside the standalone or embedded
backend. The deleted Electron app had a TypeScript writer (`configService.ts`);
an installed Electron 0.170.0 can still write the same file, which is why the
lock contract (`contracts/config-lock.json`) keeps its parameters.
The private Node companion has been removed. Go
`services/hub/cmd/brain/config.go` remains a reference during the retirement audit;
it is no longer the default backend. “Two writers” does not mean exactly two
running processes.

`services/hub-rs/assets/config-defaults.json` is the defaults source. The desktop
generator emits main/renderer default modules from it; do not independently edit
those outputs. Default keybindings also have a preset representation whose
contract tests must remain aligned. Types do not validate arbitrary YAML.
`ProjectIdentity` is shared through `main/shared/ipcTypes.ts`, with renderer
re-exports rather than another independent project-field definition.

Both writers merge defaults with user configuration and perform explicit
migrations/normalization. Unknown keys are not indiscriminately pruned; retired
keys have a named removal policy. Model/context and manager preferences have
presence-aware normalization, including explicit null context preferences.
A generic deep-merge change must not erase that meaning.

## Read caching and save transaction

Cheap reads compare an mtime/size stamp and reload on inequality. Saves do not
trust that read optimization: they re-read unconditionally under the shared
exclusive lockfile, merge the partial, re-check the stamp and atomically publish.
The bounded stamp retry handles many nonparticipating editor writes; it is not
a filesystem compare-and-swap atomic with the final rename. An outside writer
can still race after the last check.

`contracts/config-lock.json` pins lock filename and the ten-second stale threshold.
TS waits up to 250 ms synchronously; Rust's wait budget is two seconds. The lock
serializes cooperating writers across refresh→merge→write; mtime checking alone
would leave the read/modify/write race open. A timeout never means write anyway.
Read-time migrations and seed helpers have their own paths, so inspect those too
when changing publication rather than assuming every write calls public save.

The Rust writer additionally checks against replacing existing non-default content
with a bare defaults-shaped file (`refuseWipeWithDefaults`). This guard does not
make every arbitrary partial safe or eliminate the wholesale-map rules below.

## Merge and replacement semantics

Ordinary nested partials deep-merge. Null/undefined normally means no replacement,
except where a presence-aware field contract defines explicit null meaning.
Exactly these user maps are replaced wholesale when supplied:

- `ui.customThemes`
- `claude.budgets`
- `projects`

Send the complete desired remaining map, not only the changed entry. `{}` means
empty the map; null, arrays, strings and other non-object values are refused.
The shared TS list is `main/shared/configWholesale.ts`; Rust and the facade are
pinned to it through `contracts/wholesale-config-paths.json` including value cases.
A malformed map must never be coerced into a successful empty replacement.

Renderer `ConfigContext.save` uses `minimalConfigPatch` so stale unchanged
siblings are not resent. That diff must not recurse into wholesale maps: trimming
one to the changed entry would delete the others. A new wholesale path needs
updates to the fixture, validators, facade schema, patch logic and tests.

The ordinary bus `config.save` path strips host-trusted sections/subpaths before
merging, including the currently declared update/script/launcher-sensitive
settings. `projects.<path>.worktreeSetup` is the one guarded key inside a wholesale
map (native edits it in the folder's settings, `Patch::Setup`): `keep_worktree_setup`
puts the stored commands back, because clients resend the whole map, and refuses a
non-owner save that would remove a project that has some. Project commands are
`scripts.<path>` (`[{name, command}]`): the whole section is host-trusted, it is
never read from a repository, and `terminals.run` takes a command's name and looks
its text up here, so a client can run only what the owner saved. Classify every new section that names a host, a file or a command,
or that decides who gets in. Consult the concrete lists and their shared contract before adding a
key. The owner `config.save` service is a separate surface; do not infer
identical filtering merely because both end at configuration storage.

## How long chats are kept: the file is only a wish

`chats.keepDays` (0, the default, keeps them forever), `chats.toolOutputDays` (90
by default, 0 for forever) and `chats.backupFolder` say what the owner would like.
The file alone never removes anything: what was agreed to is stored in `chats.db`,
and while the two differ the longer period is in force. Only `chats.setRetention`
(after `chats.retentionPreview` said how many chats it would affect) shortens it. A
value of the wrong type stays in the file as typed, pauses expiry and blocks no
other save; a missing or unreadable file pauses expiry too. Each machine has its
own. Released versions that do not know the section keep it when they save
(checked with 0.172.0). The rest is in `modules/claudemon-chat-store.md`.

## Telling other clients

A save through the hub that changes the config publishes `config.changed` with
no content (the config can hold secrets), and clients re-read `config.get`. It
is not forwarded to linked hubs. A write by another process is not announced.
`ui.simpleChat` (Simplified chat, native and `/m-next`) is deliberately absent from
`config-defaults.json`: absent means nobody has chosen, and each device then
keeps its own, which is on unless switched off there. Clients that may not call `config.save` always keep their own.

## Failure outcomes

Distinguish malformed existing data from a transient write problem:

| Condition | Current behavior |
| --- | --- |
| Existing file unreadable, unparseable, empty or not a configuration map | Protect it with persistBlocked; use fallback data in memory |
| File disappears after it was loaded | Retain the known in-memory value and block persistence |
| Save while persist-blocked | A merged value may be returned in memory, without writing the protected file |
| Lock timeout, write failure or exhausted stamp retries | Log and retain/return the prior configuration; do not latch persistBlocked |
| Invalid selection or wholesale-map request | Refuse through the relevant validation error path |
| Missing file on first load | Seed defaults; the Rust loader also diagnoses suspected loss of an established install |

A returned object is therefore not always proof a requested change was saved.
`ConfigProvider` warns on a rejected promise, but a host returning the prior value
is a different outcome. Do not claim all persistence failures throw or that every
successful RPC adopted the caller’s partial.

Malformed YAML backup behavior preserves recoverable bytes in a timestamped
.broken file; a backup failure does not authorize overwriting the original.
Correcting the file and reloading can clear persist-blocking. Lock/write failure
must remain retryable rather than becoming a permanent load-failure latch.

## Create-once state and identity

The Rust `state_loss` and TS `stateLoss` helpers look for other state beside a
missing file. Empty pre-created directories are not evidence of previous use;
files, including zero-byte files, and nonempty directories are evidence. This is
a diagnostic heuristic, not a definitive filesystem history.

Different loaders deliberately respond differently:

- Missing host pairing token amid prior state: `workspacer serve` and the
  native app's embedded backend refuse unless supplied a credential or
  explicitly allowed a new identity (`--allow-new-token` or
  `WORKSPACER_ALLOW_NEW_TOKEN=1`); the refusal names the files it found and
  the ways forward the refusing process has (the desktop's names only
  restoring `remote-token` and `WORKSPACER_ALLOW_NEW_TOKEN=1`: `wks-native`
  takes neither `--token` nor `--allow-new-token`). On
  the desktop only, a pre-seeded `config.yaml` (and `config.yaml.lock`) alone
  is not prior state for the token and the first start mints it; serve keeps
  counting it because deployment bootstraps re-seed config on every boot.
  The Electron desktop warned.
- Missing/unreadable VAPID key with subscriptions: push generates a new key,
  warns and drops now-invalid subscriptions. Failure constructing push disables
  push, not the entire hub.
- Missing config at the Rust backend's first read amid prior state: warn and seed
  defaults without persistence-blocking, since other state may predate config.
  Do not confuse this with an existing unreadable file or mid-run disappearance.

A regenerated credential is a new identity; it cannot preserve old pairings.
Read the token/push-specific guide before applying config recovery behavior to a
credential file. Preserve the established diagnostic behavior when changing
either writer.

## Renderer and generated-state maintenance

TS configuration changes are emitted and directory watching survives atomic inode
replacement. Renderer updates and minimal patches reduce stale UI write-back;
they are not a second cross-process lock. High-frequency controls such as sidebar
width update local state while dragging and persist at defined boundaries rather
than synchronously writing YAML on every pointer movement.

Generated defaults, keybinding presets, project identity and manager selections
have distinct shared contracts. Run the relevant loaders rather than assuming
one successful config-service test covers every mirror. From the repository
root, `cargo test --manifest-path services/hub-rs/Cargo.toml --test all config::`
exercises the Rust writer, and the library's
`services::shell::config` tests cover write failure and concurrent-save seams.
Source-changing work also needs generator drift/type checks and
renderer patch/save tests.
