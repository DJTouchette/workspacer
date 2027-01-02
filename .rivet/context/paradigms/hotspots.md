---
tags: [risk, refactoring, hotspots, dependencies]
related_paths:
  - "services/claudemon/src/session/state.rs"
owner: Damien Touchette
last_reviewed: 2026-09-26
---

# Hotspots and change risk

## Get current evidence

Hotspot scores depend on the indexed checkout and recent history. A frozen
fan-in/churn table is not a current risk assessment. From the repository root:

```bash
rivet recon refresh
rivet recon hotspots --max 10 --human
rivet recon related services/hub-rs/src/services/shell/config.rs --human
rivet recon context services/hub-rs/src/services/shell/config.rs --human
```

Use the file relevant to the task for the last two commands. `related` and
`context` expect files, not directories. Check unresolved imports, parse status,
and analysis caveats before interpreting fan-in as complete. A root such as
`apps/native/src/main.rs` can have low fan-in and still coordinate many critical
behaviors.

## Clusters to inspect together

- **Configuration:** the Rust config service persists configuration (an
  installed Electron 0.170.0 can too). Writers refresh and merge under the
  cross-process lock pinned by `contracts/config-lock.json`; mtime refresh alone
  does not prevent competing writes. See [configuration](../domains/config.md).
- **Sessions:** Rust `SessionState`, the hub's session projections and client
  snapshots are related but distinct models. Changes affect pending approvals, model and
  context provenance, aliveness, managed transports, and federation. A stopped
  daemon row can remain resumable even when omitted from a live client view.
  See [session lifecycle](../domains/session-lifecycle.md).
- **Bus authority:** router, capability registrations, token store and facade
  tool schemas jointly determine behavior. Ambient agent/plugin
  access does not remove host-owner administration gates or remote view/triage
  policy. See [the control plane](../modules/hub-bus-control-plane.md).
- **Federation:** session IDs and cwd values must retain their owning hub.
  Per-session methods that bypass qualification can act on the wrong machine.
  Check the hub's federation handling and every client that qualifies calls.

## Validation scope

Use `rivet witness select` to help find tests, then verify its selection against
the behavior being changed. No selected tests does not prove coverage. Include
cross-language contract and backend-parity tests when touching shared shapes,
and the headless companion suite when shared services change.

`make test` runs the component test suites. It does not substitute for formatting,
typechecking, linting, generation checks, or browser flows. Consult
`.github/workflows/ci.yml`, the component manifests, and the Makefile for the
current gates rather than copying an old command list. In particular, the
Makefile's hub test target uses `-race -count=1` because cross-repository test
inputs can be missed by Go's ordinary cache key.

Documentation-only changes use `rivet context lint` and
`python3 scripts/check-rivet-docs.py`, plus focused implementation checks for
behavioral claims. Neither checker establishes semantic accuracy by itself.

## Runtime cost (machine load, not change risk)

The native app embeds the hub and claudemon, so their background loops share
the GUI process. `logs/perf.jsonl` (see `apps/native/src/shell/perf.rs`) samples app
CPU by thread, the agents it spawned, system load, renders/s, controller steps
and hub-call latency; check it before guessing.

Background cadences after the 2026-10 cost pass (keep them event-driven or
change-detected; regressions here slow the whole machine, not just the app):
- Analytics watcher (`hub-rs/src/services/usage/analytics/watcher.rs`): a background
  pass at most every 5 s while engine updates arrive, else every 60 s; archived
  sessions every 5 min; one transaction per pass, `synchronous=NORMAL`, rows
  written only when changed (`store::unchanged`); a live transcript re-folds at
  most every 30 s, an ended one is re-checked every 5 min; the fold skips lines
  without `"usage"`. Explicit `analytics.*` queries still fold everything that
  changed. Passes over 200 ms log.
- Library watcher: 5 s; `Library::list` seeds starters once per process (it
  used to take a lock file on every read).
- Workflow artifacts: unfound transcripts back off 5 s doubling to 60 s.
- Provider settings poll 1 s, wake scan 500 ms, live-stream visibility only
  while a stream is wanted.
- Native: looping indicators redraw the whole Workspace at 12.5 fps (2 fps
  while the window is inactive); views publish at 20 Hz. Reduced motion stops
  the loop redraws.
- claudemon: the search for a Codex terminal's rollout backs off 250 ms to 2 s,
  off the async workers, and goes on until the first message. It looks at what
  that terminal's processes have open (`lsof` on macOS, about 20 ms a pass); on
  Windows it lists the plausible UTC day dirs, and all every 30 s. Subagent
  summaries fold incrementally;
  `claudemon wrap` polls child exit every 100 ms.
