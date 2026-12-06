---
title: Usage report valid cache and routing uncertainty are separate contracts
date: 2026-09-29
suggested_doc: usage-accounting
related_paths:
  - services/hub-rs/src/services/usage/report.rs
promoted: false
---

# Usage report valid cache and routing uncertainty are separate contracts

## Observation
A full read of Go usageWatcher.runFetch is essential: it sets haveSnap=false on a failed fetch. LatestWithin's fresh-cache fast path therefore does NOT allow a known failed refresh to revive old observations. Rust previously kept cache.report after that failure; it now clears it for the current fetch generation. A cache with no failed refresh remains eligible for 60 seconds. usage.report returns an error on an uncached transport failure. (Limit-aware routing, which turned missing quota into unknown capacity, was removed on 2026-12-06.)

The sampler test in report.rs proves failed-refresh invalidation.

## Impact
Keeping an old cached report after this sampler has observed failure can turn an outage into a successful stale quota observation. The earlier conclusion drawn from LatestWithin alone was incomplete; runFetch owns the validity transition.

## Recommendation
Trace both cache lookup and mutation paths. Preserve valid-cache reuse until a known failure, clear it on failure,.
