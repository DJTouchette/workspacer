# Capability caller-parameter source guard

This isolated, source-only Rust tool parses production capability registrations
and traces their caller payloads through local helpers, typed serde targets,
receiver fields, closures and map reads. It runs no providers and changes no
runtime permission policy. The decisions are in
`capability-parameter-policy.json` beside this README; the dangerous-name
vocabulary (`capability-parameter-vocabulary.json`) remains independent and
carries its own reviewed seal (`VOCABULARY_SEAL` in `src/reference.rs`).

From the repository root:

```sh
cargo fmt --manifest-path tools/capability-source-check/Cargo.toml --check
cargo test --locked --manifest-path tools/capability-source-check/Cargo.toml
cargo run --locked --manifest-path tools/capability-source-check/Cargo.toml -- --root . --check
# Diagnostics:
cargo run --locked --manifest-path tools/capability-source-check/Cargo.toml -- --root . --method launch.spawn
cargo run --locked --manifest-path tools/capability-source-check/Cargo.toml -- --root . --summary
```

`--check` requires every current full/catalog method to be registered and
classified, every detected dangerous binding to have a decision, every opaque
caller path to have an explicit `opaqueDecisions` review, and every traced
unsupported flow to remain visible as an error. An opaque review applies to
its exact path and descendants; `$` explicitly reviews the whole method payload.
A decision on an unrelated field cannot excuse it. Novel suspicious spellings
need a per-method `sourceParameterDecisions` entry rather than automatic admission to the vocabulary. These source-specific entries must match an actual traced field; the older cross-plane `parameterDecisions` retain their vocabulary-only invariant.

Local function declarations use their lexical declaration scope, including
forward declarations and shadowing. Known empty key arrays perform no reads;
unknown conditional arrays retain every possible key. `inspectionDecisions`
separately permits reviewed map-key validation at a caller path, only when the
trace actually observes key inspection and no payload transformation there.
It cannot authorize serialization, value inspection, storage, or forwarding;
those still require a full opaque review or fail as unsupported flows.

Registrations are followed the way the hub writes them today: method names
may be the kernel's generated consts (`methods::GIT_STATUS`), resolved through
`crates/workspacer-kernel/src/vocabulary.rs` (only the kernel's `lib.rs` and
that file are indexed, and kernel wire types such as `SessionId` read as
strings); `Registrar::typed` deserializes the call into the handler's declared
parameter type; and a registration helper (a function taking the `Registrar`,
or calling `handler`/`typed` with its own parameter) is traced once per call
site with that site's method name and handler, so its generic `P` takes the
named handler's parameter type. `runtime::params::{lenient, present}` fields
bind as their declared type, and a typed struct's `Value` field is followed
like the raw read it replaces.

`go-reference.json` captures all original Go dispatch bindings, including its
84 dangerous method/field pairs and byte hashes for the original scanner,
production inputs and vocabulary. `go-reference-provenance.json` explicitly selects
version1 captured-provenance mode and pins the original Git commit/tree plus the
SHA256 of the unchanged capture. Its own digest is pinned in `reference.rs`.
The Rust check verifies both seals and requires each original dangerous binding
independently. Only historical source paths listed in that exact sealed capture
may be absent; any originals still present must match their captured hashes.
The current vocabulary, production Rust sources and all 84 original dangerous
bindings remain required. The capture recorded the vocabulary at its old path in
the retired Electron app's test fixtures; that path is read only by
`--verify-go-reference`, from the pinned checkout. The live copy had already
drifted from the captured digest when it moved here, so it is sealed separately. This caught a hidden
MCP branch that an aggregate field-count check would have missed. Go is needed
only to recapture this optional reference, never for routine checking:

```sh
go run ./tools/go-capability-reference/main.go --root . > tools/capability-source-check/go-reference.json
go run ./tools/go-capability-reference/main.go --root . --check tools/capability-source-check/go-reference.json
```

Historical verification is an explicit operation, separate from normal portable
checks. Supply a checkout at the exact reference commit (including its original
source bytes); HEAD and tree identity and every original hash are checked:

```sh
cargo run --locked --manifest-path tools/capability-source-check/Cargo.toml -- \
  --root . --verify-go-reference /absolute/path/to/pinned-reference-checkout
```

`--verify-go-reference` does not run the old Go tests or claim their execution.
The optional Go recapture commands above must use that historical checkout as
`--root` after deletion. To change a capture deliberately: verify the old seal,
choose and review the new immutable commit/tree, reproduce capture against that
checkout, review all source/binding differences (never lower the84 floor), update
the provenance capture hash and commit/tree, then update the explicit manifest
seal constant in `reference.rs` after review. Preserve LF bytes. Run both strict
historical verification and normal `--check` and the mutation tests.
A missing/corrupt seal or an unknown source path never enables a fallback.
This preparation does not authorize source deletion or satisfy release gates.

This is a bounded source guard, not general Rust type inference or runtime
security verification. Test-only module ancestry is excluded, while unknown
platform cfg branches remain included. Map/recursive transformations are
explicit opaque evidence, with separate reviewed policy; unknown external
input receivers, dynamic untyped indexes and unsupported serde shapes fail.
Known scalar conversions stop JSON-key provenance. The helper depth limit
still fails rather than silently declaring an input inert. Runtime boundary
and behavior tests remain necessary.

The surface contract (`contracts/backend-capabilities.json`) records these kinds
of intentional change. `droppedMethods` names original methods deleted with
their feature: each needs a reason, no surface entry and no handler, and only
then are its original bindings no longer required. A method merged into
another says so with `mergedInto`, which must name a method on the surface. `renamedMethods` maps an old
bus name to its new one (domain model, section 5a): the old name has no handler
and no surface entry, the new one is on the surface, two old names never share
one new name, and the policy decisions and original Go bindings recorded under
the old name are required of the new one. The policy file keeps the old names.
`droppedParameters` names, by current method, a parameter it no longer takes, with
the reason: its original binding is then not required, and the check fails if the
handler reads it again.
`droppedEvents` names bus events retired with the only thing that published
them: each needs a reason and must be gone from the topic registry in
`services/hub-rs/assets/hub-vocabulary.json`, and a `mergedInto` must name a
live topic there (`sessions.stateChanged` went this way into
`sessions.snapshot`).

Spawn-key closure is checked separately from dangerous-parameter policy.
`contracts/spawn-parameter-keys.json` is the runtime's authoritative spelling
registry: it preserves all46 historical keys plus5 reviewed reservations and
must cover every source-traced `launch.spawn` root. The historical Go vocabulary
is unchanged. Membership only reserves spelling; it does not authorize a
parameter or enable an operation. `contracts/spawn-parameter-support.json`
records each Rust root's reviewed disposition with production source anchors.

Optional full historical Go suite, cross-stack parity, routing harness and
vocabulary comparison commands now share `scripts/hub-reference.py` and require
`WKS_HUB_REFERENCE_ROOT`. See [historical commands](../../scripts/reference/README.md).
Those commands require a clean pinned checkout; routine source checking remains
independent of Git and Go.
