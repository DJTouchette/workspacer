# Captured Electron (TypeScript) writer output

These three files are exact bytes written by the retired Electron app's real
TypeScript stores (captured by its `persistedWriterCapture.test.ts` through
`scripts/capture-persisted-ts.mjs`, both deleted with the app). They are not
hand-transcribed schemas, Rust serializer output, or files recovered from an old
user installation. The manifest records the writer/capture-source hashes at
capture time and the artifact hashes. Capture provenance includes actual random
UUIDs and capture times. The review's temporary Git repository/worktree paths are
retained exactly, and those directories were removed before the capture
completed. No normalizer has edited the artifacts to fit a Rust reader.

They stay because Electron installs (last release v0.170.0) left files in this
shape on disk, and the Rust stores must keep importing them. They can no longer
be recaptured.

- `dispatch-history.json`: two actual accepted dispatches, one finished with
  observed token/cost metrics and validated result/evidence ID. The other remains
  starting in the stored file; Rust must project it stale/not-live after reopen.
  No requests existed, so the TS writer omitted the optional requests field.
- `fleet-review.json`: actual base/result Git commits in an isolated worktree,
  captured through `reviewAllocation` and `FleetReviewStore.capture`. The Rust hub
  no longer reads it: review evidence capture was deleted with the Electron
  review board. It stays so the manifest's capture remains whole.
- `manager-replacements.json`: actual `rememberLaunch`, `rememberChild` and
  journal `edit` writes. It contains an activating committed operation with a
  sending delivery, retained launch/worker/completion metadata, and an optional
  pending child. Rust-only pendingSignatures is absent.

The Rust owning test target is `services/hub-rs/tests/persisted_ts_imports.rs`.
It reads the task-history and replacement files through TaskStore and
ReplacementState, checks read-time byte preservation and authority controls, then
rewrites/reopens through normal store APIs. It also checks the artifact hashes;
a recorded writer source that exists again must still match its captured hash.

```sh
cargo test --locked --manifest-path services/hub-rs/Cargo.toml --test persisted_ts_imports
```

Existing historical schemas, arbitrary unknown root-envelope fields, and live
process ownership are outside this fixture claim. These captures do not justify
changing production acceptance semantics.
