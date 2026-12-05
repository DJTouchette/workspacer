# Limit-aware agent routing

**Status:** built and wired. The hub reads each provider's remaining
subscription capacity, resolves the work role a caller names into a concrete
`(provider, model, effort)`, and clamps every bus `launch.spawn` to a
per-directory ceiling. Settings → Routing edits safe model-policy preferences
on the connected hub. Host security policy remains in the trusted matrix file.

Current Rust owners:

- `services/hub-rs/src/services/usage/routing.default.yaml` is the embedded matrix.
- `services/hub-rs/src/services/usage/routing.rs` owns matrix loading, validation,
  route selection, model/effort stepping and ceilings.
- `services/hub-rs/src/services/usage/routing/sampler.rs` owns the daemon adapter,
  bounded shared fetch lifetime and registered routing/usage capabilities.
- `services/hub-rs/src/services/usage/routing/preferences.rs`, `raw.rs` and
  `preview.rs` own safe preference mutation and read-only preview.
- `services/hub-rs/src/services/usage/routing/audit.rs` records admission outcomes.
- `services/hub-rs/src/services/usage/limits.rs` owns window validity and pacing.
- `services/hub-rs/src/runtime.rs` and `src/services/topology/remote_dispatch/origin.rs`
  enforce local and qualified source-side spawn admission.

The policy/wire descriptions below are retained across the Rust migration.
Current evidence is in `services/hub-rs/CMD_HUB_ROUTING_REVIEW.md` and its linked
tests. `make test-routing-harness` is an optional **historical Go oracle**, not
an invocation of the shipped Rust runtime; it requires the separate pinned
checkout described in `scripts/reference/README.md`.

## What it does

Workflow logic names a **role**. The matrix resolves that role to a
**capability**, and a **profile** resolves the capability to a real provider,
model and reasoning effort. Between those two steps the hub reads claudemon's
`GET /usage/report`, judges how much of each metered provider's allowance is
left right now, and picks a **routing mode** that can move the capability up or
down before it is resolved.

The result is that work moves away from a provider whose allowance is tight, and
that model selection lives in one file rather than in every dispatch site. Model
vendors rename things; the matrix is the only place that has to know.

A routing mode has **three moves**, and they are easy to conflate because two of
them end with a dispatch on a provider nobody named:

| | What moves | Configured by |
|---|---|---|
| **Mode shift** | The ROLE moves to a **different capability** — a conserving scout drops from `balanced` to `cheap`. Which provider that lands on is a consequence, not the aim. | `mode_shifts:` |
| **Effort step** | Nothing moves at all: the **same model** is asked to think one notch less (or more) along its own reasoning ladder. | `mode_shifts.<mode>.effort_step` |
| **Fallover** | The capability stays **exactly the same** and only the **provider** serving it changes, because the primary one cannot be used. | `alternatives:` |

They compose, in that order: the mode arms the effort step and moves the
capability, the ceiling caps the result, the fallover picks who runs it, and the
step is applied last, to the row that actually won. A decision reports the first
through `capability` versus `baseCapability`, and the second through
`fellOverFrom` and a reason sentence naming the primary it passed over.

`capacity` (and the `routing.decision` event's `health`, `pace`, `paceRatio` and
`paceWindow`) is always read for the SUBJECT — the provider step 4 judged the
mode against — because that reading has to exist before either mechanism can
decide whether to move anything. When a mode shift or a fallover lands the
answer on a different provider, `shiftCapacity`/`shiftMode` carry that landing
provider's own reading, and the published `health`/`pace` fields are drawn from
whichever of the two actually describes `provider` (`Decision.EffectiveCapacity`
in `services/hub-rs/src/services/usage/routing.rs`). Both readings are kept on the wire rather than
only the second, because "we looked at claude before sending claude the work"
is the claim a decision that never moved is making, and a field that appeared
only after a shift would not support it.

One bus method exposes it on request, `routing.select`, and it is read-only.
Agents holding the workspacer tools at the operator tier see it as
`select_model`. A caller passes the answer's provider, model and effort to
`launch.spawn` itself. The hub also routes a local spawn on the caller's behalf
when the spawn declares a role or capability and names no model; see
[Automatic selection on spawn](#automatic-selection-on-spawn). A dispatch that
declares neither gets no decision and appears in the decision log only as its
`spawn` row.

## Automatic selection on spawn

`routing.autoSelect` (hub config, default `true`) turns it on. The launch
coordinator (`services/hub-rs/src/services/launch/auto_routing.rs`) runs it for
a **local, non-fork** `launch.spawn` that declares a `role` or `capability` and
pins no model. It is the same `select()` as `routing.select`, run through
`RoutingService::auto_select` (`routing/auto.rs`) over the sampler's usage
report (an answer up to 60 seconds old is reused) and the host's provider
readiness. The caller's `difficulty`, `risk`, `decisionDensity`, `profileId`
and `ticketId` go into the decision request too.

**Usage wait.** A spawn waits at most 2 seconds for the usage report
(`SPAWN_USAGE_WAIT`; the shared fetch itself keeps running and fills the cache
for later callers). When the report does not arrive in time, or the fetch
fails, the spawn routes on the last cached reading if it is younger than 5
minutes (`SPAWN_READING_LIMIT` in `sampler.rs`). With no reading, or an older
one, it routes with capacity unknown (each provider's `when_unknown`
assumption), as `routing.select` does when usage is unavailable. An older
reading is never used, because the poller idles for 15 minutes after its last
use and neither capacity nor pacing ages a report. Either way the decision's
`reason` says so. This matches the existing rule that a routing problem never
blocks a launch.

Only what the caller sent counts as a pin. The MCP facade's own model defaults
are not filled for a local `spawn_agent` call that names a role or capability
with no model, so the host sees the spawn unpinned. The facade still fills its
defaults for a spawn routing would skip anyway: a paired (`executionTarget`),
remote (`remoteCwd`, `targetHub`), resumed, workflow-step or manager spawn.
A spawn is **never** routed when:

- it names `model`, `modelIdentity` or any `contextWindow`, or sets `exactModel`;
- the launch plan applies its selected profile and that profile pins `--model`
  in its extra arguments (the plan applies a profile's `--model` only to a
  Claude launch);
- it resumes a session, is a workflow step (`workflowStepId`) or launches the
  Fleet Manager (`manager: true`);
- it is a remote (peer) or forked launch;
- `routing.autoSelect` is `false`.

**Routing never silently changes the provider.** In order: a provider the caller
named keeps the decision on that provider; else the selected profile's provider
does, when the launch plan applies that profile; else library MCP servers (`mcpItemIds`) keep it on Claude; else it stays
on the default provider (`claude`) unless `routing.crossProvider` (default
`false`) is on, when the matrix may choose any provider. Copilot, OpenCode,
Antigravity and ACP agents are outside the matrix and are never routed.

A profile is judged exactly as the launch plan (`spawn_plan::resolve`) judges
it: a Claude profile (no `provider`) applies to a Claude launch, any other
profile only to a launch on its own provider. With no provider named the plan
starts the default provider, so a Codex profile is ignored there, and routing
ignores it too, whether `routing.autoSelect` is on or off. Only with
`routing.crossProvider` on can the matrix itself choose that provider; the
profile then applies to the routed launch as the plan would apply it.

**Readiness.** A provider whose CLI the host cannot find (the `launch.providers`
rule, `models::check_all`) is not ready, and Pi is never ready. Unready
alternatives are skipped; when the first choice is unready the first ready
candidate is used; a pinned provider that is not ready makes the decision
ineligible. `routing.preview` and `routing.select` see the same readiness.

**Effort.** One ladder per provider (`effort_ladder` in `routing.rs`) serves
mode effort steps, the `min_effort` floor and the spawn. A caller's explicit
effort is kept and only raised to the row's `min_effort`; mode effort steps
apply only when the caller pinned no effort. A caller's effort that the routed
provider's ladder does not have (Claude's `max` when `crossProvider` lands the
spawn on Codex) gives way to the routed effort, and `effortClampedFrom` names
what the caller sent.

Routing never proposes an effort the directory ceiling would scrub at launch.
It uses the scrub's own test (`within_ceiling`, the named provider/model/effort
rank against the ceiling's `max_capability`). A mode effort step that would
cross the ceiling is not taken: `select()` keeps the row's effort, and
`effortStep` and `reason` say so. This holds for `routing.select` and
`routing.preview` too. A caller's effort that would cross it (Claude `max` on
opus under the shipped `frontier` ceiling) gives way to the decision's effort,
with `effortClampedFrom`. When the route lands on Claude the configured
`claude.contextWindow` is kept, as "Provider default" gets it.

An effort no matrix row names for its model is ranked by the provider's effort
ladder (see [Ceilings](#ceilings)). So Claude opus at `xhigh` ranks like opus at
`max` and is held to `high` under a `frontier` ceiling, for routed and explicit
spawns alike.

**The record.** Each routed spawn writes exactly one `kind:"decision"` row with
`auto:true` and a fresh `decisionId`, and that id is ALWAYS written onto the
spawn (a caller-supplied `decisionId` is replaced), so the spawn's `kind:"spawn"`
row joins it. Automatic selection does **not** publish the `routing.decision`
bus event; that event reports explicit `routing.select` answers. The spawn
result carries `routing.auto`: `applied`, `decisionId`, `constraint` (which rule
held the provider), `mode`, `capability`, `reason`, and when applied the
`provider`, `model`, `effort` and `contextWindow` that actually launched, read
from the final launch plan after the ceiling scrub, plus `effortClampedFrom`.
If the scrub still changed anything, `escalationScrubbed` lists the fields,
and `proposed` keeps the provider, model and effort routing chose (the
decision row records the proposal). A skipped spawn says why
in `skipped`. An ineligible decision does not block the launch: the spawn
starts unrouted with the provider's defaults and `applied: false` says why.

**What does not route.** Jobs and the work queue (`queue.submit`, including New
Agent's queued and peer launches) build their spawn specs from typed fields that
carry no role, so they never route. Workflow steps run their own pinned
selection.

**Native.** New Agent's model menu offers "Auto (routing)" for a direct local
launch on Claude or Codex: it sends no model and `role: implementer`, disables
effort, and shows the `routing.preview` answer (provider, model, effort, mode,
reasons) for the chosen provider and folder. The Usage modal's "Routing mode"
row reads and saves the global mode through `routing.preferences.get/save`
(read only when the connection may not configure routing). Settings → Providers
holds "Route new agents automatically" (`routing.autoSelect`) and "Routing may
change provider" (`routing.crossProvider`).

## The file

```
<user config dir>/workspacer-hub/routing.yaml
```

On Linux that is `~/.config/workspacer-hub/routing.yaml`, on macOS
`~/Library/Application Support/workspacer-hub/routing.yaml`, on Windows
`%AppData%\workspacer-hub\routing.yaml`. It is a sibling of `jobs.json` in the
hub's own state directory, mode `0600`, and it is refused to `fs.write`. Point
the hub somewhere else with `--routing-file`, or pass `--routing-file ""` to run
on the compiled-in defaults and write nothing.

Four properties are worth knowing before you edit it.

**The shipped defaults are compiled into the binary and written to disk once.**
The bytes that land on disk are the same bytes the binary carries, comments
included, so the file you open explains itself. A seed marker
(`routing.yaml.seeded`) records that the offer was made, so a file you delete on
purpose stays deleted and the hub keeps running on the compiled-in copy.

**Your file is deep merged over those defaults, key by key.** No block is
replaced wholesale. Anything you omit still resolves, and a release that adds a
role, a capability or a profile works against a file written before that name
existed. The merge cannot delete: to take something out of service, write
`enabled: false` rather than removing the entry.

**Saving applies on the next tick.** The service hashes the file's contents
every 30 seconds. A changed threshold, a switched profile or a new ceiling takes
effect without a restart and without any window open, and the spawn gate reads
the same live matrix.

**A file that cannot be read or does not parse changes nothing.** The running
matrix stays exactly as it was and the hub logs why. A half-typed save, or an
editor unlinking the file during its own atomic write, cannot disarm routing.
Every key your file carries that differs from a shipped default is named in the
load log, and so is every key that matches nothing in the defaults, which is
usually a typo.

Model ids are checked against the live provider catalogs (claudemon's
`GET /providers/:provider/models` and `launch.models`), so an id your
installed CLI no longer serves is reported rather than discovered at spawn
time. That check runs DEFERRED from the load itself, on the routing service's
own tick, rather than inside the load: the hub does not bind its HTTP listener
until the matrix has loaded, and the catalog's Claude half is answered over the
bus that listener serves — a check made part of the load could never be
answered, and used to cost every boot the bus client's full readiness window.
The first check now fires a few seconds after the service starts (short enough
that a fallover is not judging candidates on no catalog information at all for
a whole tick), and `Matrix.CatalogChecked` says whether it has run yet, so "no
findings" and "not asked yet" are never confused with each other. A provider
that cannot be reached is skipped, not condemned, and is retried on its own
cadence until it answers.

## active_profile and the three profiles

`active_profile` names which profile resolves capabilities right now. Three ship.

| Profile | For |
|---|---|
| `mixed` | Both a Codex and a Claude subscription. Codex builds and diagnoses, Anthropic reviews and adjudicates. |
| `codex_only` | One Codex subscription. |
| `anthropic_only` | One Claude subscription. |

`mixed` is the recommended default when both subscriptions exist, for two
reasons. It draws two allowances down in parallel instead of exhausting one, and
it **prefers a different model family for review**: a reviewer from a different
family does not carry the implementer's blind spots. That second reason is the
one that survives even when capacity is not scarce.

That preference is not a guarantee, and the matrix says so rather than letting
you find out. Every capability under `mixed` names **both families** — one as
the primary pairing and the other in an ordered `alternatives:` list — and when
the primary cannot be used the router takes the first alternative that can be,
and names the fallover in the decision's reasons:

```yaml
frontier:
  provider: codex
  model: gpt-5.6-sol
  effort: high
  alternatives:
    - { provider: claude, model: opus, effort: high }
```

A candidate is unusable when its provider's allowance is **RED or EXHAUSTED**,
when that provider's own routing mode is **CONSERVE**, when the provider or the
entry carries **`enabled: false`**, or when the loader **flagged that row** (an
unknown provider id, a model the installed CLI does not serve, an effort it does
not take). Every one of those is judged against the **candidate's own** capacity,
never the primary's: "codex is red, so use claude" is only an argument if
somebody read claude. If nothing in the list is usable, the primary stands and
the answer says the walk was tried and found nothing.

Two consequences worth being explicit about. A codex outage can legitimately
land a `mixed` reviewer back on codex, so `mixed` no longer buys family
diversity by construction — the matrix prefers a different family for review and
says so when it could not. And a caller that pins `provider:` gets **no**
fallover: it asked about that provider, and a model on one it did not ask for is
not an answer to that question. Its alternatives are still read, to find that
provider inside the active profile before borrowing another profile's pairing.

`alternatives:` is a YAML **list**, so the deep merge replaces it wholesale:
mention it for a capability and you own the whole list for that capability. The
primary's own `provider`/`model`/`effort`/`fresh`/`enabled` keys are siblings of
it and stay individually editable. An alternative may not carry alternatives of
its own; the loader reports nesting as an issue.

An alternative's own `fresh:` is **advisory only**. The spawn gate's freshness
check resolves `fresh` through the active profile's **primary** entry for a
capability — it never reads an alternative's row — so what actually governs a
resume refusal after a fallover is the primary's flag, whichever candidate the
walk landed on. The loader flags a mismatch (an alternative whose `fresh:`
disagrees with its primary's) as an issue at load time, because reaching that
asymmetry silently is how a same-family reviewer stops being independent on
the one day the primary is down. The shipped default always agrees on both
sides.

What IS guaranteed, in every profile, always, is freshness. Every profile sets
`fresh: true` on its review capabilities
(`reviewer`, `deep_reviewer`, `frontier_plus`), and in a single-family profile —
or in `mixed` after a fallover — it is the only thing making the reviewer
independent at all. `fresh` means the
worker must **not** inherit the previous agent's conversation: the reviewer gets
the ticket, the acceptance criteria, the diff, the relevant source and the test
results, and does not get the implementer's reasoning history. A reviewer that
inherits the implementer's reasoning is not reviewing it.

`fresh` is reported on the decision (`fresh: true` in the answer) and it is
**enforced**. A bus `launch.spawn` that declares a `role` or a `capability`
whose entry in the active profile carries `fresh: true` may not also carry a
`resumeSessionId`. The hub refuses the call, and the error names the session the
spawn would have inherited. It refuses rather than clamping because there is no
weaker value of "continue that session": dropping the field would start a new
session while the caller went on believing it had continued one, which is the
quieter failure of the two.

Three things follow from how the check reads a spawn.

- A spawn that declares no role and no capability makes no freshness claim, so
  it resumes normally. A role or capability the matrix does not name is the same
  answer, because the matrix expresses no opinion about it.
- A role is read at its strongest. The resume is refused if the capability under
  `roles:` is fresh, or if any capability a `mode_shifts:` entry would move that
  role onto is fresh. The gate cannot know which mode the caller decided under,
  and being wrong in this direction costs only continuity.
- The active profile decides. Writing `fresh: false` on its reviewer entry is
  honoured, and a flag in a profile you have not selected refuses nothing.

Which callers can reach the rule today, plainly. The MCP facade's `spawn_agent`
is the only wire that carries `role` and `capability`, and it has no
`resumeSessionId` field at all, so a Fleet Manager cannot ask for a resume and
can never be refused one. The wires that do carry `resumeSessionId` are the
desktop provider's `launch.spawn` (reached by the web `/app` and `/m` clients
over the bus) and the renderer's resume-a-recent-session path, and none of them
declares a role or a capability, which the check correctly reads as no freshness
claim. So the refusal is live code on a path nothing currently walks. It starts
biting when a caller both declares a review role and asks to resume, which is
what the Fleet Manager doctrine now teaches it never to do.

The rule is keyed off what the spawn declares rather than off the `decisionId`
it quotes, which is safe here in a way it would not be for the ceiling. Refusing
a resume only ever gives a caller less, so a caller who lies about its role gains
nothing it could not have had by declaring no role at all. The same rule binds on
a federated spawn: enforcement lives in `sanitizeSpawnParams`, the one spawn-path
function both the local and the federated call paths share, so the peer applies
it to what arrives.

Choosing what to hand a fresh worker instead still belongs to whatever dispatches
the review: the ticket, the acceptance criteria, the diff, the relevant source
and the test results.

## The blocks

Read `routing.default.yaml` for the per-key detail. This is what each block is
for and when you would touch it.

**`capabilities:`** is the vocabulary workflow logic may use: `cheap`,
`balanced`, `frontier`, `frontier_max`, `reviewer`, `deep_reviewer`,
`frontier_plus`. Adding a name here does nothing on its own, because every
profile then has to resolve it. Edit it if you are introducing a genuinely new
tier of work.

**`capability_ranks:`** says how strong each capability is. The list above is a
vocabulary and its order is documentation, not a ladder: `reviewer` is listed
after `frontier` and is cheaper than it. Only the `ceilings:` block reads these
ranks, and a capability with no rank cannot be compared, so a ceiling clamps it
rather than waving it through. Edit this whenever you add a capability.

**`roles:`** maps each kind of worker to a capability: `supervisor`, `scout`,
`mechanical`, `implementer`, `reviewer`, `deep_reviewer`, `fixer`,
`complex_fixer`, `validator`, `diagnostician`, `judge`. These names are the
vocabulary `routing.select` and the `select_model` tool accept. Edit it to change
what a kind of work is worth, without touching any model name.

`roles.supervisor` does not choose the Fleet Manager's launch. The Fleet
Manager's own model is chosen before there is a manager to ask, from Settings,
Fleet Manager (`agents.managerProvider`, `managerModels`, `managerEfforts`), and
a manager launch is never routed automatically. The row exists so the vocabulary
is complete, and a decision made for it says so in its reasons.

**`profiles:`** resolves each capability to `{ provider, model, effort,
min_effort, fresh, enabled, alternatives }`. `provider` is a workspacer provider id (`claude`, `codex`,
`copilot`, `opencode`, `pi`); `openai` and `anthropic` are accepted as aliases
and folded at load. Effort ladders differ per provider and are not
interchangeable: Claude takes `low|medium|high|xhigh|max`, Codex takes
`minimal|low|medium|high|xhigh`. `min_effort` is the floor a mode's effort step
may not push that row below (see *Effort stepping*), and `alternatives:` is the
ordered list of other pairings that serve the same capability when the primary
cannot be used. Edit this when a vendor renames a model or you want a different
model behind an existing capability.

**`providers:`** describes what is known about each provider's capacity, not what
it can do. `metered: true` means the provider publishes an allowance worth
routing around; only `claude` and `codex` do. `when_unknown` is the health to
assume when nothing trustworthy can be read: `yellow` is the conservative answer
for a metered provider, `unmetered` means the question does not apply.
`enabled: false` here takes a provider out of service entirely, and routing
refuses rather than substituting another one. Edit it if you add a provider or
want one held out.

**`thresholds:`** holds the numbers that pick a routing mode, as configuration
rather than as constants in Go.

- `health.yellow_at_used_pct: 70` and `health.red_at_used_pct: 90` are the bands
  a used-percentage is folded into. Health is taken from the **worst** applicable
  bucket, so a provider is not green because its five-hour window is healthy
  while its weekly one is not. Only red and exhausted force `conserve`; yellow on
  its own does not, and it does block `spend_down`.
- `spend_down.time_to_reset_minutes: 90`, `min_remaining_pct: 50` and
  `max_forecast_pct_of_remaining: 30` are the three arms of the spend-down rule,
  all of which must hold. Unused subscription capacity is worth nothing after the
  reset, so near one, with capacity left and little demand coming, it buys
  confidence instead of expiring.
- `pacing:` is the same allowance judged against the clock rather than as a
  level. It has its own section below.

**`forecast_weights:`** weights how much premium demand a ticket in each phase
implies: `scouting: 1`, `implementation: 4`, `review: 2`, `fixing: 2`,
`validation: 1`. Be clear about what these do today. A caller that supplies
`expectedWork` phase counts gets them weighted, and the answer reports the
arithmetic (`demand.units`, `demand.phases`), but weighted units do **not**
become a percentage of an allowance, because there is no cost model behind that
conversion yet. A work-only forecast therefore leaves demand UNKNOWN for the mode
rules, which cannot promote and cannot conserve on it. The only form the mode
rules act on is `forecastDemandBeforeResetPct`, a share the caller measured or
asserts. Editing the weights changes the reported arithmetic, not the mode.

**`modes:`** is the manual override: `auto | conserve | normal | spend_down`,
globally and per provider. A per-provider entry wins over the global one, except
`auto`, which is a deferral rather than a verdict and falls through to the
global. To hold one provider out of a global `conserve`, say `normal`, which is a
verdict and wins. Edit it when you want to conserve a provider for a few hours
regardless of what the thresholds think.

**`mode_shifts:`** is what a mode does, keyed by mode and then by role. `normal`
has no block, because the `roles:` table already is the normal answer. A role
with no entry under a mode keeps its usual capability, and that absence is
meaningful: under `conserve` the scout drops to `cheap` while the fixer stays on
`balanced`, because demoting the role that repairs broken work is the demotion
most likely to cost more than it saves. Edit it to change how aggressively a mode
moves work.

A shift is allowed to cross providers, which is the point of the feature. When it
does, the landing provider's own capacity is read and judged before the move is
applied, and the move is refused if that provider is itself conserving. Moving
work onto a constrained provider because a different one was constrained is worse
than not moving it.

Each mode block also carries `effort_step` and `effort_step_capabilities`, which
are the mode's *other* lever — the same model, thinking less. They have their own
section below, as does the per-row `min_effort` floor that bounds them.

**`ceilings:`** is the per-directory cap. It has its own section below.

**`signal_floors:`** maps the caller's own classification — `difficulty`,
`risk` and `decisionDensity` — to a capability FLOOR:

```yaml
signal_floors:
  difficulty: { low: cheap, medium: balanced, high: frontier, extreme: frontier_max }
  risk: { low: cheap, medium: balanced, high: frontier, critical: frontier_max }
  decisionDensity: { low: cheap, medium: balanced, high: frontier }
```

A signal only ever RAISES the capability, never lowers it, and the highest
floor among the three wins. It applies after the role's mode shift and before
the ceiling, so a directory ceiling still caps it. A fresh (review)
capability stays fresh: it rises to the lowest fresh capability at or above the
floor. Risk levels are `low`,
`medium`, `high` and `critical`; `extreme` is accepted as an alias of
`critical`. A level the table does not name is ignored and named in the reasons.
Validation rejects a `signal_floors` that is not a mapping.

An explicit `capability` is the starting point: the role's mode shifts are
skipped for it, while signals, ceilings, fallover and effort stepping still
apply. Only the bus methods `routing.select` and `routing.preview` (and a
`launch.spawn` routed automatically) accept a capability instead of a role; the
MCP tools `select_model` and `routing_preview` still require `role` and have no
`capability` field.

Where the signals reach a decision: `routing.select`/`routing.preview` and
their MCP tools take all three, and so does a bus `launch.spawn` routed
automatically. The MCP `spawn_agent` tool has no `difficulty`, `risk` or
`decisionDensity` field, so spawn-time signal floors are reachable only by
calling `launch.spawn` directly.

## The window-currency rule

This is the heart of the feature, and it is one sentence:

> A usage reading is used only when its reset time is in the future **at the
> moment of the decision**. A window that has already reset yields UNKNOWN, never
> a percentage, never a remaining capacity, and never a time-to-reset.

The reason is that a stale reading is wrong in two directions at once, and both
of them are expensive.

A window that closed two days ago at 67% used still reports 67% used. Believed,
that makes a provider with a completely fresh allowance look two-thirds spent, so
the router conserves premium capability nobody needed to conserve. At the same
time the reset time it carries is in the past, and a rule written as
`time_to_reset < 90 minutes` is trivially true of a negative number, so the same
stale row also looks like a window about to roll over. That is the spend-down arm
firing against an allowance whose reset already happened.

The guard is structural rather than a sign check somebody has to remember. The
only time-to-reset available to the policy layer is
`limits.BucketReport.ResetsInSeconds`, which is populated solely from
`Reading.TimeToReset`, and that accessor is reachable only on a current window,
so it cannot return a non-positive duration. There is no comparison in
`routing.rs` that a stale reading can reach.

Two consequences to expect when reading an answer:

- **UNKNOWN is a real answer and does not quietly become healthy.** Three of the
  five providers have no readable quota at all: Copilot answers 403 to the only
  endpoint that would say, and OpenCode and Pi never appear in the usage document.
  What to do about an unknown provider is read from `providers[].when_unknown`
  rather than assumed, which is why a decision reports the **observed** health and
  the **assumed** health as two separate fields. Collapsing them is how "we could
  not read Codex" becomes "Codex is fine" three layers downstream.
- **Document staleness and window currency are different questions.** The hub may
  hold a two-second-old usage document that contains a window which lapsed two
  days ago. The document is re-judged against the caller's clock on every
  decision, so nothing caches a verdict.

The usage poller is dormant until something asks for a routing decision, and it
winds down again 15 minutes after the last ask. An ordinary install that never
consults routing takes no readings at all.

## Pacing: the allowance against the clock

`health:` answers **how much** of an allowance is gone. It cannot answer whether
that is a lot for a Tuesday morning, and it is the same 40% that is comfortable
six days into a seven-day window and is a fleet about to run dry six hours into
one. Pacing supplies the missing term.

The arithmetic is one division:

```
elapsed  = (window_length - time_to_reset) / window_length
expected = the curve's share of the allowance that should be gone by now
ratio    = (used_percent / 100) / expected
```

`window_length` is what makes this possible and is the piece that was missing.
Codex has always reported one per window (300 and 10080 minutes); claudemon now
reports the two Anthropic lengths as well, because the window names
(`five_hour`, `seven_day`) assert them and the OAuth endpoint never states them.
The **monthly** overage window deliberately keeps no length: a calendar month is
not a fixed number of minutes and the endpoint does not say which month a
reading belongs to, so it is never paced.

Everything above is read through the same currency guard as everything else. A
window that has rolled over has no length, no reset and no percentage available
to it, so it cannot be paced at all — the pace ratio is one more thing a stale
reading must not be able to reach, whether "stale" means the window itself has
closed or the daemon's own reading of a still-open window is old. A window can
be current — resets_at strictly in the future — while its account row carries
`fresh: false`; a reading like that is judged exactly as a rolled-over one is,
PaceUnknown, so an old observation cannot license a spend-down or a conserve
either. `health:` does not consult the same flag today, so a stale reading can
still set a provider's health while leaving its pace unknown — the two answers
are allowed to disagree, and the pace explanation says "stale" by name so the
disagreement is never silent.

### What pace may do

- It may **add** `conserve` to a provider whose window is being drained faster
  than it refills. That is the case `health:` cannot see: 80% of a five-hour
  window gone with half the window left is only YELLOW on the ladder.
- It may **block** a `spend_down` without conserving. Spend-down converts
  allowance that would expire unused into confidence, and allowance already
  running ahead of the curve is not going to expire unused.
- It may **never** override RED or EXHAUSTED health. The pace arms sit after the
  health arms, so a flattering ratio can never talk a nearly-spent allowance
  back down to normal.
- It **never promotes anything.** There is no pace state that unlocks a stronger
  model.

For a provider with more than one readable window, the **worse** (highest) ratio
binds, and the answer names which window it came from. That is what makes an
Anthropic decision "the worse of the five-hour and the seven-day pace" with no
per-provider rule anywhere: both Anthropic windows carry a length now, so both
are judged. Codex's five-hour reading is frequently stale, so in practice its
seven-day pace is what answers for it — by the currency guard, not by a special
case. A provider whose windows carry no length at all (Copilot, anything absent
from the report) is UNKNOWN, which conserves nothing and unlocks nothing.

### The knobs

```yaml
thresholds:
  pacing:
    enabled: true
    conserve_at_ratio: 1.25
    block_spend_down_at_ratio: 1.0
    bootstrap:
      min_elapsed_pct: 5
      expected_offset_pct: 2
    seven_day:
      curve: calendar
      timezone: local
      weekend_weight: 0.5
      weekend: spend_tail
      weekend_reserve_pct: 0
```

**`enabled: false` reproduces the pre-pacing answers exactly**, including the
absence of the `pace` fields on the answer and on the `routing.decision` event.
It is the switch to reach for if a fleet's rhythm does not fit a curve.

**The bands** are ratios of consumed-to-expected; 1.0 is exactly on the curve.
`block_spend_down_at_ratio` is never above `conserve_at_ratio` — a band that
conserved without blocking spend-down would be asking for two modes at once, and
the file is reported as an issue if it says so.

**The bootstrap block** is where this arithmetic would otherwise lie. One
percent used against a fifth of a percent elapsed is a ratio of five, so
`min_elapsed_pct` refuses to take a verdict at all in the first stretch of a
window (pace is UNKNOWN there, which conserves nothing), and
`expected_offset_pct` widens the denominator by that many percentage points so
an ordinary opening burst does not divide by nearly zero.

**The seven-day curve** applies to the weekly window only; a five-hour window
has no weekday shape to have an opinion about.

- `curve: calendar` is linear in wall-clock time and is what ships. A fleet that
  works at the weekend would otherwise be told to conserve on Saturday for no
  reason.
- `curve: workdays` budgets a weekend hour at `weekend_weight` of a weekday
  hour, so a week's allowance spent across five working days is **on plan**
  instead of 40% over it. The weight must be strictly positive — at zero, a
  window that ends over a weekend has no expected progress at all and every
  weekend hour reads as infinite overspend — and the load-time validation says
  so, while the arithmetic falls back to the calendar curve and states the
  fallback in the answer rather than dividing by zero.
- `timezone: local` is the host's own zone. A weekend is a local fact and a
  curve computed in UTC for a fleet in UTC+13 is wrong by most of a day. Any
  IANA name works; one this host's tzdata cannot resolve is reported and falls
  back to the calendar curve.
- `weekend: spend_tail` holds nothing back: whatever is left when the working
  week ends may be spent over the weekend. `weekend: reserve` keeps
  `weekend_reserve_pct` of the allowance against the curve, which makes the
  pacer start saying "overspending" earlier during the week. A reserve written
  under `spend_tail` is ignored, and both the load-time issue and the answer's
  own explanation say so, rather than leaving a number in the file that looks
  like it does something.
- `weekend: reserve` is applied to the seven-day window's expected share
  regardless of which curve produced it — `curve: calendar` included, not only
  the `workdays` curve or its unusable-workdays fallback. A reserve tightens
  the expected-progress line either way, so `weekend: reserve` under
  `curve: calendar` starts saying "overspending" earlier during the week too.

### What pacing does not do yet

Claude's stream transport publishes a rate-limit **status** as well as a
utilization: `status: allowed_warning` on a `rate_limit_event`, which is the
provider's own "you are close to this limit". It is not folded into pace, and
that is deliberate rather than an oversight. The warning arrives session-scoped
and latest-wins (`AgentUpdate::RateLimitStatus`), carrying a rendered sentence
and neither the window it describes nor that window's reset time, and
`/usage/report` does not carry it at all. Associating it with a
currency-guarded window would mean retaining the event's `rateLimitType` and
`resetsAt` through the account store and publishing it per window in the report
— a claudemon data-model change, not a routing one. Attaching it to a window on
a guess is the exact shape of the bug this layer exists to refuse, so it stays
a follow-up.

### Reading a paced answer

`routing.select` returns `capacity.pace` (the window that bound, its ratio, the
terms of the division and a sentence) and `capacity.paceWindows` (every window,
so you can see what the others said). The `reason` list carries the same
sentence in prose, and the `routing.decision` event carries `pace`, `paceRatio`
and `paceWindow` so a fleet display can caption a mode change without reading
the reasons. All of those are absent when pacing is off.

## Effort stepping: the same model, thinking less

A capability shift is a blunt instrument. It changes which model runs the work,
so conserving means a scout stops being a Sol scout and becomes a Luna one.
Between "the same model" and "a different model" there is a move the matrix
could not previously make: **the same model, at a lower reasoning effort**.

```yaml
mode_shifts:
  conserve:
    scout: cheap
    effort_step: -1
    effort_step_capabilities: [frontier, frontier_max, deep_reviewer, frontier_plus]
  spend_down:
    implementer: frontier_max
    effort_step: 1
    effort_step_capabilities: [frontier, frontier_max, deep_reviewer, frontier_plus]

profiles:
  mixed:
    deep_reviewer:
      provider: claude
      model: opus
      effort: high
      min_effort: high      # an effort step may never trim this row below `high`
```

### `effort_step` — a notch count, not a level

`effort_step` is a number of rungs on the **provider's own** ladder, applied to
the row the answer landed on. `-1` steps down one, `+1` steps up one, and `0`
(or the key absent) reproduces the pre-stepping answer exactly, reason list
included.

It is a count rather than a level name because **the ladders are not portable**:
claude runs `low, medium, high, xhigh, max`, codex stops at `xhigh`, and copilot
starts below both at `none`. One notch down means the same thing on all three;
`medium` does not. The ladders live in `services/hub-rs/src/services/usage/routing.rs`, taken from
the adapters that build each CLI's argv.

Three things stop a step:

- **A row with no `effort:`** is not stepped. It runs at the provider's own
  default, which this layer does not know — `frontier_plus: {provider: claude,
  model: fable}` has no rung to count from — so the answer says so instead of
  inventing a level nobody wrote.
- **A provider with no published ladder** (`opencode`, `pi` — BYO key) is not
  stepped, for the same reason.
- **The ends of the ladder.** A step through the floor or the ceiling clamps
  and says which, because "we tried and could not" is a different fact from "we
  did not try".

Under `spend_down` there is one further rule: **one promotion per decision**. If
the mode has already moved the role UP a capability tier, the effort is left at
what that tier's own row declares rather than being raised a second time. The
comparison is on `capability_ranks:`, not on whether a shift fired, because the
ceiling runs between the two and routinely takes the promotion back — under the
shipped `default: {max_capability: frontier}` a spend-down implementer is moved
to `frontier_max` and clamped straight back, and nothing was promoted there.

### `effort_step_capabilities` — where trimming is worth it

Empty means every capability, which is **not** what ships. The default list is
`frontier`, `frontier_max`, `deep_reviewer`, `frontier_plus`: the tiers where
reasoning time is the expensive part. A scout on Sonnet at `medium` is mostly a
worse scout rather than a cheaper one, so `cheap` and `balanced` are left alone.
A capability outside the list is reported as untouched, with the reason, rather
than silently skipped.

### `min_effort` — the floor a row will not go below

A per-row floor, validated at load against that provider's ladder. The shipped
`mixed` and `anthropic_only` profiles set `min_effort: high` on `reviewer`,
`deep_reviewer` and `frontier_plus`: a review that is trimmed is not a review.

It is honoured on **alternatives** as well as primaries, and the shipped file
writes it on both — a fallover takes the alternative's own row, so a floor
written only on the primary stops binding at the exact moment the answer moves.

**A floor ABOVE the row's own `effort:` disables stepping for that row.**
`{effort: low, min_effort: high}` is a contradiction, and the loader reports it
as an issue against that row. At decision time the router does not resolve it in
the floor's favour: a floor holds an effort down and never raises one, so the row
keeps the effort it declares and the answer says the step was skipped and why.
The alternative would be a conserve step that spends more instead of less, with a
reason sentence contradicting itself. The rule is enforced in `applyEffortStep`
rather than in the fallover walk, because the walk's issue filter does not shield
every route to that row: a pinned request never walks, and a capability with no
`alternatives:` returns before the filter runs.

### When a step fires

Two bands, and the order inside `Select` is the feature rather than an
implementation detail:

| Evidence | What happens |
|---|---|
| `conserve` / `spend_down` | that mode's own `effort_step`, alongside the capability shift it already performs |
| `normal`, pace in the **lower** overspend band (at or past `block_spend_down_at_ratio`, below `conserve_at_ratio`) | conserve's step **only** — the capability is not moved |

The lower band already blocked a spend-down and did nothing else. It now also
trims one notch: being slightly ahead of the curve is a reason to spend a little
less, not a reason to change which model does the work. The step is armed from
the SUBJECT provider's reading — the same one the mode came from — and applied
last, to whichever row the shift, the ceiling and the fallover walk finally
chose. After a fallover that is the alternative's own effort and its own
`min_effort`.

**A pace-armed step is per-provider by its own rationale, and a mode-armed step
is not.** The lower band's claim is "THIS provider is spending a little fast",
which is an argument about the provider it was read from and about no other. So
when the answer lands somewhere else, the band is re-derived for the LANDING
provider (the walk has already read that candidate's capacity) and the step
applies only if that provider is itself in the lower band. The reason names the
provider whose pace justified it, and a step that does not carry says so rather
than trimming quietly. Without this, an ahead-of-curve provider that is also
unavailable would trim the healthy provider it fell over to, quoting the first
one's ratio at the second. A CONSERVE or SPEND_DOWN step is left exactly as it
is: the mode owns the whole decision, it is what moved the capability, and it
applies to the answer that decision produced wherever that answer lands.

**Under `conserve` both levers can fire on one decision, and that is the
compound effect to keep in mind when tuning.** A `judge` on `codex_only` is moved
from `frontier_plus` down to `deep_reviewer` by the capability shift AND stepped
from `high` to `medium` by the effort step, in the same answer. The capability
shift is the big move and the step rides on top of the row it landed on.

### What it does not fix

**An effort step trims thinking tokens, not context re-reads.** A worker at
`medium` still reads the same files, still re-reads them after a compaction, and
still carries the same system prompt and tool definitions on every turn. So
stepping degrades gracefully — it buys a real but modest saving for a modest
loss of depth — and it **will not rescue a red window**. The tier shift is still
the tool that bends the curve, and a provider that is actually out of allowance
is routed away from rather than asked to think less.

### Reading a stepped answer

`routing.select` returns `effortStep: {from, to, why}` whenever a step was
ARMED, including when it was armed and then clamped, floored, or refused — the
pair being equal is the answer to "we looked and did not move". The same
sentence is in the `reason` list, the field rides the `routing.decision` event,
and the whole decision (this field included) is written to the decision log.
Nothing is present when no step was armed.

## Live provider availability

The fallover triggers in `alternatives:` were all facts about the **document**:
a row switched off, a load-time issue, a health reading. One live fact was
missing, and this is it: **a provider whose CLI runs and reports that it can
launch no model at all**. Its allowance can look perfectly healthy and there is
still nothing to start there.

The hub already boots each provider's CLI to fetch its model catalog, which is
what `routing.yaml`'s model ids are validated against. That probe's answer is
folded into a small map and **injected into `Select` as an argument**, alongside
the usage snapshot and the clock. `Select` stays pure: it does no I/O, so a fact
about the world outside arrives from the caller or does not arrive at all.

There are **three** states, and the third one is the whole safety argument:

| | Meaning | Effect on routing |
|---|---|---|
| available | the provider answered the catalog probe with at least one launchable model | usable |
| unavailable | the provider's CLI ran and reported **zero** launchable models | unusable; the walk moves on and the reason names it |
| unknown | the probe could not be made or did not succeed: claudemon unreachable, claudemon reachable and answering non-2xx for that provider, no peer to answer `launch.models`, or the provider was never probed | **used as normal**, exactly as before this existed |

Collapsing unknown into unavailable would mean a hub that cannot reach claudemon
for thirty seconds declares every provider dead and routes nowhere. That is
strictly worse than routing to a provider that turns out to be missing: the
second failure is loud, immediate and recoverable, and the first looks like the
router breaking for no reason.

### What it does not detect

The list is short and worth reading before you rely on this.

- **It cannot tell you a CLI is not installed.** A missing binary makes
  claudemon's `list_models` spawn fail, claudemon answers 502, and the hub
  records the probe as unanswered. That is the UNKNOWN row above, and it fails
  open: the provider is routed to exactly as it was before this feature existed.
  The reason text keeps the two apart in words ("claudemon could not be reached"
  against "claudemon answered 502 Bad Gateway for codex's model catalog") so the
  validation issues an operator reads are actionable, and both still fail open.
- **`claude` can never be marked unavailable.** Its catalog comes from
  `launch.models`, which is assembled from alias names and ids seen in
  transcripts rather than reported by a running CLI, so an empty answer there
  means "I do not know" rather than "nothing can be launched". The hub never
  marks that answer as answered, so claude is UNKNOWN or available and never the
  third thing.
- **It is consulted only inside the fallover walk.** A **pinned** provider (the
  request named one), a capability that declares no `alternatives:`, and the
  provider a mode shift lands on are none of them checked against this map. The
  check lives in the walk, so it covers what the walk covers and nothing else.

Availability is also about the PROVIDER rather than a row. A candidate on a
provider that is up, whose own **model** the loader flagged
(`ValidateAgainstCatalog`, "codex does not serve model X"), is still unusable,
and the answer quotes that reason instead.

The map is refreshed on the same cadence as the catalog it comes from, and the
refresh is kicked by a decision rather than by a timer: it runs in the
background, at most one at a time, and no more often than every few seconds, so
nothing boots a provider CLI on a machine where nobody is routing. A decision
acts on the last probe and the next one acts on this one; the first decision
after a hub start therefore routes with an empty map, which is the fail-open
state.

An answer that found models is reused for the catalog TTL. The other two states
are re-probed on the next forced refresh: a daemon that was down comes back, and
a provider somebody has just installed or logged into is precisely the one whose
verdict has changed. Holding an `unavailable` verdict for the full TTL would
leave a working install unroutable for ten minutes after it started working.

## Ceilings

A ceiling is the most a spawn started in a given project directory may be given,
whatever the caller asks for. Stated plainly: **it is what a Fleet Manager may
not raise for itself.**

```yaml
ceilings:
  default: { max_capability: frontier }
  /home/you/Work/some-client-repo: { max_capability: balanced }
```

- `max_capability` is the highest capability a spawn there may resolve to.
- `max_tool_scope`, if present in an older file, is accepted and ignored.
  Workspacer no longer uses spawn-time tool grants; supported agents receive
  the ambient Workspacer and enabled-plugin tool surface.

Keys are absolute directories. An exact match wins, then the **longest matching
ancestor**, then `default`, so one entry covers a whole tree. The match is
lexical over an already-resolved path, and the enforcement sites canonicalize the
spawn's cwd first with the same walk the filesystem guard uses. A symlink into a
capped tree therefore does not walk around its ceiling, and a cwd that cannot be
resolved gets the `default` entry rather than no entry.

The clamp is applied in `sanitizeSpawnParams`, the one piece of spawn-path code
in this repo that is not a twin, and because `methodSanitizers` is the single
dispatch table for both direct and federated calls, it covers the federated hop
too. Every `launch.spawn` that arrives over the bus passes it: the remote
clients, the MCP facade, a hub job, a federated peer. A spawn asking for more is
not refused outright. The excess is clamped, the caller is told what was taken in
the spawn's own answer (`escalationScrubbed`), and the replacement model is
named rather than deleted, because an omitted model is not a weak model, it is
whatever the provider defaults to below where any ceiling can see.

`routing.select` applies the capability ceiling through the same function before it
answers, so it cannot advise a model the gate would then take away. The gate
still clamps independently, because it is the security boundary and must refuse a
caller that ignored routing entirely.

`max_capability` binds three things: the spawn's declared `capability`; the
capability the **model** it names resolves to in the profiles, read at its
strongest (`opus` with no effort could be `frontier`, `deep_reviewer` or
`frontier_max`, so under a `frontier` ceiling it is refused, and naming
`effort: high` narrows the reading and admits it); and the model the clamp leaves
behind. A model the matrix never mentions is not judged at all.

A named effort that no row lists for that model, and that is on the provider's
effort ladder, is ranked by that ladder (`named_rank` in `routing.rs`):

- below every effort named for the model, it ranks as the model's row with no
  effort, if there is one;
- otherwise it takes the rank of the weakest row for the same model whose effort
  is at or above it, or the model's strongest row if none is. A row with no
  effort also counts as matching such an effort.

Examples under the shipped matrix:

- opus `xhigh` ranks like opus `max` (`frontier_max`), so under a `frontier`
  ceiling it is scrubbed to opus `high`;
- opus `medium` ranks like opus `high` (`frontier`);
- sonnet `max` takes sonnet's strongest row (`balanced`/`reviewer`, rank 2) and
  passes;
- sonnet `low` and `medium` are the no-effort `cheap` sonnet (rank 1), so a
  `cheap` ceiling keeps them rather than replacing the effort with the
  provider default;
- fable is listed only without an effort, at `frontier_plus`, so fable with any
  named effort ranks 5.

An effort the provider's ladder does not know, and providers with no ladder,
keep the exact match or rank 0. This changed behaviour: an **explicit** spawn in
a capped directory that names an unlisted effort used to pass and is now
scrubbed, with `escalationScrubbed` naming what was taken. Under the default
`frontier` ceiling, opus `xhigh` becomes opus `high`, and fable with a named
effort becomes the `frontier` entry, opus `high`. The ceiling scrub
(`sanitize`), routing's own check (`within_ceiling`) and `routing.select` all
rank through `named_rank`, so they agree.

A **context-window suffix is not another model**. `opus[1m]` is `opus` with a 1M
window instead of the standard 200K, so it is judged as `opus`, and either
spelling in `profiles:` matches the other. That mattered more than it looks:
`opus[1m]` is the desktop's shipped `claude.defaultModel`, so it was what a spawn
got by leaving `model` out entirely, and while the two strings had to match
exactly it was the one Claude model no ceiling could read. The suffix is
normalized for the **comparison only**. A spawn the ceiling admits reaches the
provider spelled exactly as it was sent, window request included. A spawn the
ceiling clamps to a **different model** is answered with the permitted
capability's profile entry verbatim, so the replacement runs the window **its
own** entry asks for rather than inheriting the refused model's; if that drops a
`[1m]`, the refusal says so. A clamp that keeps the same model (`opus[1m]` at
`xhigh` held to opus `high`) changes only the effort and capability. The spawn
keeps its own spelling and window, and `escalationScrubbed` does not name
`model`, `modelIdentity` or `contextWindow`.

A policy may list a window spelling as its own entry, for example `opus[1m]` at
`frontier_max` above plain `opus` at `frontier`. A request in that exact
spelling (`-1m` and `[1m]` count alike) is then ranked by its own entries, and
plain `opus` at an effort its entries name is ranked by them alone, so plain
`opus` is never pulled up to the window entry. Two rules keep the window
spelling from ranking low:

- A window spelling never ranks below every spelling of its model at the same
  effort. If `opus` at `high` is listed above `opus[1m]` at `high`, the
  window spelling ranks with `opus`.
- An effort that a spelling's own entries do not name is ranked on the ladder
  over every spelling of the model. With `opus[1m]` listed only at `high`,
  `opus[1m]` at `xhigh` or `max` still meets `opus` at `max`.

The spelling is kept through a clamp only if it is itself within the ceiling at
the clamped effort. Otherwise the safe entry replaces it verbatim and the
window is dropped. The scrub compares spellings, so `{model: opus,
contextWindow: 1M}` replaced by plain `opus` counts as a model change. Any
model or provider change also drops `modelIdentity` and `contextWindow` from
the audited request. This applies to a remote dispatch, whose origin audits
the raw request before forwarding it, as well as to a local spawn. A matrix
that lists no window spelling, like the shipped one, ranks every spelling of a
model together, as before.

A `max_capability` value the file cannot rank **denies** the spawn rather than
being skipped. A typo in active model policy must not silently delete it. So
does a ceiling whose replacement entry itself ranks above it. For example, a
policy that lists `opus[1m]` at `high` as `balanced` and plain `opus` at `high`
as `frontier_max` makes the window entry rank as `frontier_max`. Under a
`balanced` ceiling, a Claude spawn is then refused with "the routing policy has
no row within it" rather than launched above the ceiling. The routing decision
refuses the same row. An entry the policy lists exactly at the ceiling and
again higher (Codex `gpt-5.6-sol` at `xhigh`) is not refused, and an entry with
no effort is ranked among entries with no effort. An entry with no effort
launches at the provider CLI's own default effort, so the ceiling trusts the
policy that this default is within it. Every shipped entry stays within its own
ceiling. When the routing decision is refused this way, an auto-routed spawn
goes on without routing, and its receipt says "routing refused by ceiling …;
launched without routing". The unrouted launch is still checked against the
ceiling and is refused if it is above it.

Two honest limits. The local desktop spawn dialog is deliberately not model-
clamped because that is a person at the machine clicking Spawn. And a model
ceiling is not a permission or filesystem sandbox.

### What the shipped default does and does not cap

`default: { max_capability: frontier }`.

It caps the **model axis at `frontier`** for every directory with no entry of its
own. `frontier_plus` is refused everywhere by default, and so is `frontier_max`,
which matters most under `spend_down`: that mode promotes `implementer`,
`complex_fixer` and `diagnostician` to `frontier_max`, and those promotions land
back on `frontier` under this default. Everything at or below `frontier` is
untouched, so ordinary implementation and review work is unaffected.

It caps **no authority at all**, because `operator` is the top tier. Lower it
here or per directory if a worker in a given tree should never be able to
approve, spawn or write.

## What a judge resolves to

This is the first surprising thing most people hit, so it is worth stating
before you meet it.

`roles.judge` is `frontier_plus`, the reserved escalation tier, which the
shipped `mixed` and `anthropic_only` profiles resolve to Claude's Fable. The
shipped `default` ceiling caps capability at `frontier`. Since `routing.select`
is ceiling-aware, it returns the capped answer rather than advising something the
gate would refuse.

So under the shipped default, a `judge` dispatch resolves to **capability
`frontier`, which under `mixed` is `codex` `gpt-5.6-sol` at `high` effort**. The
answer still records `baseCapability: frontier_plus`, reports the ceiling it was
resolved under, and says so in its reason list, so the cap is visible rather than
an unexplained downgrade.

To get Fable for the judge, raise the ceiling. Either globally:

```yaml
ceilings:
  default: { max_capability: frontier_plus }
```

or, better, for the one tree where you want it:

```yaml
ceilings:
  /home/you/Work/critical-service: { max_capability: frontier_plus }
```

Save the file and the next tick applies it, to both `routing.select` and the
spawn gate.

## The decision log

`routing-decisions.jsonl` sits beside `routing.yaml`, mode `0600`, append only.
It has two row kinds joined by a `decisionId`:

- `kind: "decision"` is one answer from `routing.select`, or one automatic
  selection on spawn (those rows carry `auto: true`): the role, the base and
  final capability, the provider, model and effort, the mode, the capacity
  picture it was judged against, the ceiling it was resolved under, and the
  reason list.
- `kind: "spawn"` is one `launch.spawn` as the gate saw it: the role and
  capability declared, the canonical cwd the ceiling was looked up on, the
  provider, model and effort, plus legacy tool-scope metadata, the caller's tier and credential
  fingerprint (never the token), the ceiling verdict, and what was scrubbed.

It exists for three things. **Audit**: a routing decision commits an hour of a
frontier model's allowance, and a clamp that silently took a model away would be
a downgrade only a server log knew about. **The join**: `decisionId` is what makes
the decision and the worker it produced one row instead of two guesses, including
on a headless node, which writes no analytics at all. **Calibration**:
`forecast_weights` are unitless today, and the honest way to give them units is
measurement, which needs a record of what was decided next to what it cost.

A spawn's first message and its `profileId` are deliberately not in it. Neither
is the caller's cwd in the `routing.decision` bus event, which is open by
decision and reaches a view-tier phone; the directory stays in the 0600 file.

The file rotates rather than being trimmed: past 8 MiB the live file is renamed
to `routing-decisions.jsonl.1` and a fresh one starts, so two generations are
kept. Nothing about the log is fatal. A full disk or an unwritable directory
complains once and routing keeps deciding.

## Checking that it works

**Watch the log fill.** Nothing consults routing on an ordinary desktop install,
so an empty file means nobody has asked, not that the feature is broken. Ask for
a decision (an operator-tier agent calling `select_model` is the easy way), then:

```sh
tail -n 2 ~/.config/workspacer-hub/routing-decisions.jsonl | python3 -m json.tool
```

A `decision` row appears immediately. A `spawn` row appears when something
actually spawns, and if it quoted the decision, the two carry the same
`decisionId`.

**Read the load log.** On boot and on every save the hub prints which file it
loaded, the active profile, and each key of yours that changes a shipped default.
Keys matching nothing in the defaults are printed separately, which is where a
misspelled parent block shows up.

**Run the harness.**

```sh
make test-routing-harness
```

With the pinned historical checkout selected, this optional oracle starts the
historical Go hub against a fake claudemon that serves usage states you cannot
reproduce on demand: a stale Codex window, a window resetting exactly now, a
Copilot 403, providers absent from the document entirely, and two **pacing**
states that are indistinguishable from a healthy one by used-percentage alone.
It asserts that stale readings come back UNKNOWN rather than choosing a mode,
that the Anthropic window lengths arrive end to end and produce a real pace
ratio, that an over-curve window conserves while a YELLOW health alone would
not, that a provider running ahead of the curve blocks a spend-down without
conserving, that the `routing.decision` event carries the pace, that a provider
publishing no window stays pace-UNKNOWN, that the decision and its spawn both
reach the log, that a capped directory caps `routing.select` and the spawn gate
identically, and that a symlink into that directory does not walk around either.

It also runs the fallover and stepping shapes end to end: a RED primary landing
on the other family with the event's `health` and `fellOverFrom` describing the
provider that will actually run the work, a disabled middle alternative that the
walk steps over and NAMES, a pinned provider served from its own profile without
borrowing another's pairing, an independent-family preference honoured and then
honestly reported as lost when capacity will not allow it, conserve trimming a
frontier row's effort while leaving a balanced one alone, spend_down stepping up
and stopping at both the ladder ceiling and the one-promotion rule, a
cross-provider mode shift with a fallover walk running on top of it, and a
provider whose catalog reports no launchable model being routed around while an
unprobeable one is not. `ROUTING_HARNESS_REQUIRE_ROUTING=1` makes a parked
assertion a failure rather than a note.

Current Rust policy and window tests run without that historical checkout:

```sh
cargo test --locked --manifest-path services/hub-rs/Cargo.toml --lib services::usage::routing
cargo test --locked --manifest-path services/hub-rs/Cargo.toml --lib services::usage::limits
```

The full hub suite additionally exercises admission through real registered
handlers, federation source policy and MCP; filtered units alone are not those
integration receipts.

## Routing preferences and Settings

Settings → Agents & AI → Routing is separate from the Fleet Manager’s own model
controls and workflow definitions. First-task guidance links to Routing and Fleet
Manager → Workflows; both policy editors link to each other. The actual Settings
keys are `routing` and `supervisor`. Links are disabled while a policy draft is
being edited. It offers the shipped `mixed`, `codex_only`
and `anthropic_only` presets, work-role mappings, provider/model/effort/minimum
effort assignments and ordered alternatives. Advanced controls cover provider
availability policy, modes, shifts, pacing, thresholds and forecast weights.
All product values come from the hub’s compiled `routing.default.yaml`.

The hub composes three layers: compiled defaults, trusted host `routing.yaml`,
and a versioned sparse `routing-preferences.json` sidecar beside it. The sidecar
is created privately (0600 on Unix, protected DACL on Windows), fsynced and
atomically renamed. Neither Settings nor MCP rewrites host YAML; comments and
unknown trusted fields remain byte-for-byte intact. A successful Apply installs
the composed matrix in the live Service immediately and survives restart.

Every response separates shipped defaults, inherited host/shipped values,
managed overrides and effective policy. Source badges name `shipped`, `host` or
`managed`. An explicit host field remains host-sourced even when its value
equals the shipped value (including an unchanged seeded YAML file). Reset clears **all managed preferences**, revealing the inherited
policy. It does not overwrite a host override to simulate factory defaults.

| Hub API | MCP tool | Contract |
| --- | --- | --- |
| `routing.preferences.get` | `routing_preferences_get` | Safe projection, opaque source revision, cached catalog |
| `routing.preferences.validate` | `routing_preferences_validate` | `{baseRevision, patch}`; validate without candidate installation or disk writes |
| `routing.preferences.save` | `routing_preferences_save` | `{baseRevision, patch}`; validate, CAS, atomic sidecar write, immediate installation |
| `routing.preferences.reset` | `routing_preferences_reset` | `{baseRevision}`; clear managed layer using the same CAS |
| `routing.preview` | `routing_preview` | Applied-policy route choice and reasons, without audit, events, decisionId or spawn |

Patch keys are typed and sparse. Arrays (including alternatives) replace the
whole array. Unknown fields, null, duplicate keys, caller paths, raw YAML, new
profiles/roles/capabilities, ranks, ceilings, legacy tool-scope fields and arbitrary nodes
are rejected. Existing host-defined profiles and roles can be edited. A patch
can map a role only to an existing capability. Unedited fields survive every
save. Manual modes use a closed enum; forecast weights must be between 0 and
1,000,000. See `services/hub-rs/src/services/usage/routing/raw.rs` for the exact schema.

The revision fingerprints both source layers. A concurrent managed save or
human YAML edit invalidates a draft; conflict responses include the current
view and write nothing. Reload explicitly discards the stale UI draft. The
normal service poll recomposes after human edits. Invalid or temporarily
missing host policy and invalid/newer sidecars retain the last valid matrix,
expose a warning and disable managed edits until the source is repaired.

Validation reads only bounded cached provider state. Unknown is not
unavailable. A changed model/effort tuple needs a current catalog answer before
Apply; unrelated unchanged unavailable assignments do not block edits or reset.
Catalog IDs are displayed verbatim when labels are absent; a missing effort
ladder shows the current setting and provider default without inventing levels.
Save and preview never synchronously launch a CLI or initiate a login.

A new model must first be classified by the trusted host policy. Managed edits
cannot relabel a stronger host-classified model as a cheaper capability. A
lower effort on a classified model inherits its nearest trusted upper rung;
an unspecified effort uses the strongest reading. The immutable host model
classification is retained even when managed rows replace every reference to a
strong tuple. Host freshness requirements and minimum effort floors cannot be
lowered. The existing canonical `CheckSpawn` clamp remains authoritative for
capability, provider/model/effort and fresh-context refusal. Legacy tool scope is ignored.

### Authority and ownership

Mutations and validation require an **authenticated host-token connection plus
operator tier**. `IsTrusted()` alone is insufficient: historically it also
accepts scoped operator tokens and untokened loopback connections. The new
handshake-derived `AuthenticatedHost` bit excludes both, as well as federation
links. MCP additionally requires its static authenticated facade credential;
a session’s operator tier cannot borrow the facade’s outbound hub credential.
HTTP requests carry server-stamped identity metadata. SSE host sessions use a
separate session registry so another tier cannot post into a host session.

Each connected hub owns its preferences. Desktop direct IPC, desktop bus mode,
remote desktop and direct connected-hub web use the same API. No replication or
peer-qualified mutation is supported. Connect directly to the owning hub with
host authority to edit it. An older hub shows unavailable; there is no
`config.yaml` fallback. `config.save` cannot address this sidecar, and
`fs.write` continues to refuse the hub state directory.

### Verification

The current Rust routing sampler/preview tests exercise registered handlers,
uncertainty, bounded fetches, safe projection, and no-audit preview. Admission
and MCP integration targets cover actual spawn and tool boundaries. The optional
`make test-routing-harness` retains the historical Go comparison under the
pinned-checkout contract; it does not validate new Rust behavior by itself.

The renderer's copy of the reviewed safe projection bytes was deleted with the
Electron app. Do not regenerate it from a deleted local Go tree. A wire/default change needs a reviewed fixture update and current
Rust/renderer assertions, with historical comparison explicitly selected when
needed.

Renderer tests pin sparse payloads, validation, conflict reload, unavailable
hubs and reset semantics. The `routingSettings` Playwright fixture covers 360px
and desktop widths in light and Dracula themes without real provider calls.
