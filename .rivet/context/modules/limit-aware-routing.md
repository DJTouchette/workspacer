---
title: "Limit-aware routing: roles to capabilities to (provider, model, effort), plus the two things it enforces"
tags: [hub, go, routing, fleet-manager, agent-spawn, model-selection, ceilings, security-invariant, desktop]
related_paths:
  - "services/hub/internal/routing/routing.default.yaml"
  - "services/hub/internal/routing/policy.go"
  - "services/hub/internal/routing/fresh.go"
  - "services/hub/internal/routing/ceiling.go"
  - "services/hub/internal/bus/rpc.go"
  - "services/hub/cmd/hub/main.go"
  - "services/hub/cmd/hub/routingceiling.go"
  - "services/hub/cmd/mcp/main.go"
  - "docs/limit-aware-routing.md"
  - "services/hub-rs/src/services/usage/routing.rs"
  - "services/hub-rs/src/services/usage/routing/auto.rs"
  - "services/hub-rs/src/services/launch/auto_routing.rs"
owner: Damien Touchette
last_reviewed: 2026-12-05
---

# Limit-aware routing

## Policy sources and evidence

The hub composes compiled routing defaults, host routing.yaml and managed
preferences. File-backed policy is content-hash checked on a 30-second schedule;
managed preference changes install immediately. A bad edit retains the last
valid policy. Compiled defaults change with the binary, not by editing the source
YAML beside a running process.

The matrix maps role → capability → provider/model/effort and carries profiles,
ranks, thresholds, directory ceilings, freshness and unknown-provider policy.
Explicit user/model choices and manager preferences also exist; it is not true
that no model can ever be named outside this matrix.

`services/hub/internal/routing/policy.go` is a pure decision layer over
the matrix, current time and `services/hub/internal/limits` evidence. Observed health and
assumed effective health are separate: an unreadable quota bucket must not become
green just because policy permits proceeding. Window currency is checked before
thresholds or spend-down arithmetic, so a reset already in the past cannot look
like an attractive imminent reset.

Forecast weights produce weighted work units, not a quota percentage.
`expectedWork` alone does not establish demand before reset; a genuine
forecastDemandBeforeResetPct is a distinct input. Keep unknown assumptions and
refusal reasons on the decision returned to callers.

## Selection versus spawn enforcement

`routing.select` is a read-only selection RPC. A raw `launch.spawn` does not
need a prior selection receipt; a decisionId is correlation metadata, not an
authorization token. Nevertheless selection can be composed into a dispatch:
`services/hub/cmd/mcp/workflow_dispatch.go` selects locally or through the paired
routing method before spawning. The old “nothing calls selection during a
spawn flow” statement is too broad.

The bus router separately calls its configured ceiling/freshness hook during
spawn sanitization. This shared site protects desktop/headless bus providers
and qualified routing paths; native Electron IPC is a different entry point.
Do not infer all entry points have identical policy merely because they launch
the same provider family.

The binding policy includes:

- **Directory capability ceiling:** canonical cwd is compared against configured
  ancestors, longest applicable path wins. Invalid configured ceiling values
  refuse rather than silently falling through to an uncapped result.
- **Concrete model enforcement:** a refused capability/model can be replaced by
  the permitted matrix tuple. Merely deleting a strong model and allowing a
  strong provider default would not enforce the ceiling. Explicit exactModel
  conflicts refuse instead of silently substituting; an explicitly named harness
  is not casually swapped for another provider.
- **Freshness:** a role/capability requiring fresh context cannot also resume an
  old conversation. That is refused, not converted into an unannounced fresh start.

Legacy max_tool_scope values are parse-compatible but do not restrict the ambient
Workspacer tool surface. Capability/model ceilings and provider permission modes
are different axes.

## Automatic selection on spawn (Rust hub)

`routing.autoSelect` (default true) makes the launch coordinator route a local,
non-fork `launch.spawn` that declares a role or capability and pins no model
(`launch/auto_routing.rs` decides; `RoutingService::auto_select` in
`usage/routing/auto.rs` selects). Only what the caller sent is a pin: the MCP
facade skips its model defaults for such a `spawn_agent` (`mcp/spawn.rs`
`routable`), so do not reintroduce defaults ahead of the coordinator. A caller
`model`/`modelIdentity`/`contextWindow`/`exactModel`, a profile `--model`, a
resume, a workflow step, a manager launch, or autoSelect off are never routed.

The provider is never changed silently: caller provider, then profile provider,
then Claude for `mcpItemIds`, then the default provider unless
`routing.crossProvider`. Readiness (`launch::models::readiness`, Pi never ready)
is injected hub-side, never trusted from the caller. One `decision` row with
`auto:true`; its `decisionId` always overwrites the caller's so the spawn row
joins it. No `routing.decision` event is published for it. An ineligible
decision still launches, unrouted, with `routing.auto.applied:false`. Jobs and
the work queue carry no role, so they do not route.

`signal_floors` (difficulty/risk/decisionDensity) only raise the capability,
after mode shifts and before ceilings; an explicit capability skips the role's
mode shifts. There is one effort ladder per provider (`routing::effort_ladder`)
shared by mode steps, `min_effort` clamping and spawn effort clamping.

Non-obvious rules, learned while fixing review findings:

- The facade's `routable()` must mirror the coordinator's skips. A paired
  (`executionTarget`), remote (`remoteCwd`/`targetHub`), resume, workflow-step
  or manager spawn is never routed, so the facade fills its model defaults for
  those; dropping them there launched paired spawns with no model.
- A profile counts only where `spawn_plan::resolve` applies it (Claude profile
  to a Claude launch, other profiles only to their own provider). With no
  provider named the plan starts Claude, so a Codex profile is ignored by both,
  and the outcome must not depend on `autoSelect`.
- A caller effort off the routed provider's ladder (`max` on Codex) gives way to
  the routed effort, with `effortClampedFrom`.
- The spawn's ceiling scrub (`routing::sanitize`, run in `routed()`) comes
  AFTER `auto_routing::route`. Routing must check `routing::within_ceiling`
  for both the mode `effort_step` (in `select()`) and a kept caller effort, or
  it proposes what the scrub replaces (and the scrub also drops the routed
  Claude window). `routing.auto` is rebuilt from the final plan via
  `auto_routing::launched`; `proposed` and `escalationScrubbed` appear only if
  the launch still differs.
- `named_rank` (the one ranking `sanitize`, `within_ceiling` and `select` share)
  ranks an on-ladder effort that no row names for its model by the provider's
  effort ladder. Below every named effort it is the model's no-effort row, if
  one exists (sonnet `low` is cheap, not balanced). Otherwise it takes the
  weakest row at or above the effort, else the model's strongest row, and a
  no-effort row also counts. So opus `xhigh` ranks like opus `max`, fable
  with any effort ranks 5, and explicit spawns are scrubbed by it too.
  Off-ladder efforts, ladderless providers and unknown models stay
  exact-or-0. Before this, opus `xhigh` ranked 0 and passed every ceiling.
- `sanitize` must compare models through `model()` (via the requested model).
  The plan's legacy spelling is `opus[1m]` while the safe row says `opus`, and
  reporting that as a `model` change makes `routed()` drop `modelIdentity` and
  `contextWindow`, so an effort-only clamp silently lost the 1M window.
- But `model()` normalisation can escalate: a custom policy listing
  `opus[1m]` above `opus` would merge them, or keep the `[1m]` spelling through
  a clamp. `named_rank` therefore ranks by the exact `spelling()` when the
  matrix lists it, and `sanitize` checks the requested spelling
  (`requested_selection`, the legacy model with its marker) against the
  ceiling before keeping it. Matrices with no window-spelled rows are
  unaffected.
- Filtering to the exact spelling alone under-ranks it. With only
  `opus[1m] high` listed, `opus[1m] max` fell back to that row (3) and
  ignored `opus max` (4). So `named_rank` ranks the own-spelling rows by
  `effort_rank`, and takes the max with every spelling's rows in two cases:
  - the effort is not named by the own rows (the ladder sees every spelling);
  - the request is a window spelling (never below plain at the same effort).
  Only a plain spelling at an effort its own rows name is ranked by them
  alone, which keeps `opus high` at 3 when `opus[1m] high` is 4.
- `sanitize` decides a `model` change by `spelling()`, not by `params["model"]`.
  `{model: opus, contextWindow: 1M}` replaced by `opus` would otherwise report
  only `capability`. `sanitize` itself drops `modelIdentity`/`contextWindow` on
  a model/provider change (and reports them), because
  `remote_dispatch/origin.rs` audits raw params, not the resolved plan.
- A ceiling's replacement row can itself rank above the ceiling (Policy D:
  `opus[1m] high` at balanced, `opus high` at frontier_max). `sanitize` and
  `select` both refuse via `replacement_within` / `no_row_within`.
  `replacement_within` cannot be plain `named_rank <= limit`, because two
  shipped rows would then refuse:
  - Codex `sol xhigh` is listed at both frontier_max (4) and frontier_plus (5),
    so `listed_rank` of the exact row excuses it;
  - no-effort `sonnet` under a cheap ceiling ranks 2 under `named_rank("")`,
    so `ranked(.., bare=true)` ranks a no-effort row among no-effort rows.
  `every_shipped_replacement_is_within_its_ceiling` guards this.
- A spawn waits `SPAWN_USAGE_WAIT` (2 s) for usage via
  `Sampler::report_for_spawn`, then uses a cached reading younger than
  `SPAWN_READING_LIMIT` (5 min), else routes with capacity unknown and says so
  in `reason`. The poller idles 15 min and capacity/pacing never age a report,
  so an unbounded fallback could route on an hours-old window.
- The capability-source guard traces every `launch.spawn` root read, including
  the routing request keys. New roots need `contracts/spawn-parameter-keys.json`
  (key, reservation, alias case, count in `policy.rs`) and a
  `spawn-parameter-support.json` case. Write `params[...] = ...`; a
  `Value::insert` on the spawn params is an unresolved receiver to the tracer.
- The MCP `select_model`/`routing_preview` schemas require `role` and have no
  `capability`; `spawn_agent` has no signal fields. Only the bus methods and a
  bus `launch.spawn` take them.

## Wire and caller responsibilities

`role` expresses the work role and participates in selection/freshness.
`capability` is checked against the configured ceiling. `decisionId` joins the
selection to a spawn record. None of those caller-supplied strings proves task
ownership or that a prior result was accepted. Preserve host-owned task/workflow
identities through the dedicated dispatch APIs.

`escalationScrubbed` reports what the router/provider removed or rewrote; callers
must inspect it instead of assuming all requested options were honored. The
router removes caller-authored scrub receipts before constructing its own.

The manager doctrine lives in `main/shared/managerDoctrine.ts`; automatic worker
routing asks for a selection and forwards its result. Composed workflow dispatch
can perform that sequence itself. Paired work uses the selected remote cwd and
remote provider/readiness view rather than guessing from the local machine.
The ordinary spawn dialog and legacy resume paths may supply no role and make
no role-based freshness claim; inspect the exact caller before documenting it.

The manager’s own harness/model/effort/context choices come from
agents.managerProvider/managerModels/managerEfforts/managerContextWindows, with
host launcher resolution. The matrix’s supervisor role entry is not a second
independent selector for the manager’s launch settings.

## Managed preferences and authority

Managed preference operations write a typed private sidecar over host policy;
they do not arbitrarily edit the host YAML. Combined-source stamp checks protect
against racing policy changes, reset reveals inherited values, and protected model
classifications/ranks/ceilings/freshness floors cannot be weakened by a preference
patch. A configured operator scope is not the same as authenticated host identity.
The hub and facade administration paths perform their own stronger owner checks.

The select_model MCP tool belongs to the operator catalog rather than view/triage.
This is tool-catalog policy, separate from enabled-plugin ambient methods and
separate from owner-only preference administration. Do not collapse those three
boundaries into “operator means every administrative action.”

## Decision logs and platform comparisons

The decision log records selection/spawn correlation and reasons, not the whole
prompt or raw credential. Rotation preserves a prior generation. Log creation
and repair are platform-specific: Unix mode 0600; Windows protected owner DACL
with append/write-DACL access. Synthetic Windows mode bits do not prove privacy.

Routing canonicalizes cwd before comparing ceiling paths. Windows comparison uses
CompareStringOrdinal with counted UTF-16 rather than generic Unicode case folding;
component boundaries still reject sibling directories such as client-old for a
client root. Unix has its own comparison path. Build dirty-path fixtures literally:
filepath.Join can normalize away the spelling a test meant to exercise.

Historical CI IDs and old merged fixes are not current test results. Platform
comparison/privacy tests must run on the relevant OS before claiming runtime
Windows verification.

## Verification

From `services/hub`, run routing and limits tests, bus spawn-ceiling/freshness
checks, and MCP selection/preference/composed-dispatch tests. This checkout’s
Unix append-repair fixture assumes creating a 0644 file actually produces that
mode; with umask 0077 it fails before the production operation. A validation run
can use a separate shell with umask 0022; record that condition rather than
hiding the initial fixture failure.

Keep `contracts/usage-window-currency-cases.json` and the context/manager selection
contracts aligned with their other consumers. A green policy test does not
prove current account availability or that a real provider accepted its selected
model; those observations belong to runtime readiness and dispatch results.
