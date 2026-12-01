---
title: Claude spawn binary escape hatch is separate from provider detection
date: 2026-09-29
related_paths:
  - services/hub-rs/src/services/launch/spawn_plan.rs
  - services/hub-rs/src/services/launch/models.rs
promoted: false
---

# Claude spawn binary escape hatch is separate from provider detection

## Observation
Go resolveSpawnBin honored configured agents.binaries.claude, then WKS_CLAUDE_BIN, then PATH/bare claude. Rust spawn_plan previously called ordinary resolve_binary and lost the environment fallback. resolve_spawn_binary restores it only on actual spawn plans; providers.checkAll and provider model discovery keep their prior config/PATH semantics. An isolated child test exercises precedence without mutating the parent process environment or executing a provider binary.

## Superseded (2026-11-29)
The split is gone: `resolve_binary` was removed. Every launch, probe and `providers.checkAll` row now resolves through `claudemon::harness_bin` (override with `~/` expanded, then `WKS_<PROVIDER>_BIN` for every provider, then `PATH`, then the bare name), and checkAll reports that spawn resolution with a `source` tier, so the native Settings tab shows and updates the binary sessions actually run. The isolated child test in `services/hub-rs/tests/models.rs` now pins that agreement.
