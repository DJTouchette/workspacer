//! The pending funnel (the single guarded write path for a managed
//! session's mode and parked card) and the model-selection epochs that fence
//! provider telemetry across a live model switch.

use super::*;

/// At most this many incompatible provider status frames are allowed to look
/// stale after an accepted model switch. Counting frames rather than time makes
/// the release deterministic in tests and in a suspended process. Three covers
/// repeated status ticks already in flight without letting an unmatchable
/// display name (for example a concrete Haiku label after an alias switch) hide
/// provider truth indefinitely.
pub(super) const MODEL_CONFIRMATION_MAX_SUPPRESSIONS: u8 = 3;
pub(super) fn comparable_model_identity(value: &str) -> String {
    let normalized: String = value
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    normalized
        .strip_prefix("claude")
        .unwrap_or(&normalized)
        .to_string()
}

pub(super) fn status_confirms_selection(
    status: &StatusLine,
    selection: &crate::session::windows::ModelSelection,
) -> bool {
    let model_match = status.model_display.as_deref().map(|reported| {
        let reported = comparable_model_identity(reported);
        let selected = comparable_model_identity(&selection.model);
        !reported.is_empty()
            && !selected.is_empty()
            && (reported.contains(&selected) || selected.contains(&reported))
    });
    match selection.context_window {
        Some(window) => status.context_window_size == Some(window) && model_match.unwrap_or(true),
        None => model_match == Some(true),
    }
}

/// Evidence-backed policies for adapters whose managed telemetry accumulator
/// retains a displayable numerator/context-window pair across a live model switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostSwitchContextConfirmation {
    /// Codex marks a new `last` + runtime context-window update explicitly; that fresh
    /// pair is successor evidence even when provider truth differs from the
    /// requested/catalog context window.
    AnyFreshPair,
    /// Claude stream-json can deliver a late predecessor `result`, so its fresh
    /// pair must also match the accepted successor selection.
    SelectionCompatiblePair,
}

/// Deliberately not provider-neutral: each adapter states its own policy
/// (`ProviderAdapter::post_switch_context_confirmation`). Codex app-server and
/// Claude stream-json have demonstrated the cached-pair ingress; Claude PTY
/// statusLine, OpenCode, Pi, Copilot and Antigravity have not.
pub(super) fn post_switch_context_confirmation_policy(
    provider: &Provider,
    transport: &Transport,
) -> Option<PostSwitchContextConfirmation> {
    crate::providers::adapter::adapter_for(provider, transport).post_switch_context_confirmation()
}

/// Keep asynchronous provider telemetry on the epoch it can prove. A frame
/// with no command id cannot overwrite an accepted owner selection merely by
/// arriving later; incompatible model/context-window fields are withheld while cost,
/// token totals and rate-limit readings continue to flow. A compatible frame
/// advances telemetry to the accepted epoch and releases the fence, after
/// which later provider-driven model changes remain truthful and visible.
pub(super) fn reconcile_model_telemetry(session: &mut SessionState, status: &mut StatusLine) {
    let Some(pending) = session.pending_model_confirmation.as_ref() else {
        return;
    };
    if status_confirms_selection(status, pending) {
        session.model_telemetry_epoch = session.model_selection_epoch;
        session.pending_model_confirmation = None;
        session.model_confirmation_suppressions_remaining = 0;
        return;
    }

    // The frame is incompatible, so it may still have been emitted before the
    // accepted switch reached the provider. Suppress only the bounded stale
    // budget. This frame still counts when model/context-window fields are absent:
    // providers are not required to report a comparable display name or a
    // context window, and waiting for evidence they cannot produce recreates the
    // permanent fence this bound exists to prevent.
    status.model_display = None;
    status.context_window_size = None;
    status.context_used_pct = None;
    status.context_usage_state = None;
    status.context_health = None;
    session.model_confirmation_suppressions_remaining = session
        .model_confirmation_suppressions_remaining
        .saturating_sub(1);
    if session.model_confirmation_suppressions_remaining == 0 {
        session.model_telemetry_epoch = session.model_selection_epoch;
        session.pending_model_confirmation = None;
    }
}

/// Bind the latest received correlated runtime context sample to the session
/// life that owns it, retain it across unrelated status ticks, and drop malformed
/// evidence. `observed_at` is a receipt/freshness clock, not a provider-origin
/// sequence: the supported providers do not all expose such a timestamp, so it
/// must not pretend to reject source-order inversions. Display telemetry remains
/// unaffected.
pub(super) fn reconcile_context_health(session: &mut SessionState, status: &mut StatusLine) {
    let explicitly_updated = status.context_health_updated;
    let previous = session
        .status_line
        .as_ref()
        .and_then(|sl| sl.context_health.clone());
    let mut has_fresh_runtime_pair = false;
    if !explicitly_updated {
        // SessionStore is the sole authority for context-less ticks. UsageAcc
        // intentionally retains its last correlated sample for display ticks,
        // but that cached inbound value may belong to the pre-switch epoch.
        // Always replace it with the store-fenced value — including None — so
        // exhausting a model fence cannot launder old health into a new life.
        status.context_health = previous;
    } else if let Some(sample) = status.context_health.as_mut() {
        let valid = sample.window_source == "runtime"
            && sample.window_tokens > 0
            && sample.used_tokens <= sample.window_tokens
            && sample.used_pct.is_finite()
            && (0.0..=100.0).contains(&sample.used_pct)
            && (sample.used_pct - sample.used_tokens as f64 / sample.window_tokens as f64 * 100.0)
                .abs()
                <= 0.01;
        if !valid {
            status.context_health = None;
        } else {
            sample.provider = session.provider.clone();
            sample.epoch = session.context_telemetry_epoch;
            has_fresh_runtime_pair = true;
        }
    }
    // The model confirmation fence is intentionally finite so an unmatchable
    // model label cannot hide provider truth forever. Context occupancy has a
    // stricter provenance rule: the accumulator's cached numerator/context window may
    // belong to the predecessor, so keep this display fence until a successor
    // runtime pair arrives. Billing counters remain untouched.
    if session.context_display_confirmation_pending {
        let confirms_successor =
            match post_switch_context_confirmation_policy(&session.provider, &session.transport) {
                Some(PostSwitchContextConfirmation::AnyFreshPair) => has_fresh_runtime_pair,
                Some(PostSwitchContextConfirmation::SelectionCompatiblePair) => {
                    has_fresh_runtime_pair
                        && session
                            .requested_selection
                            .as_ref()
                            .is_some_and(|selection| status_confirms_selection(status, selection))
                }
                None => false,
            };
        if confirms_successor {
            session.context_display_confirmation_pending = false;
        } else {
            status.context_window_size = None;
            status.context_used_pct = None;
            status.context_usage_state = Some(ContextUsageState::WaitingForRuntimeUsage);
            status.context_health = None;
        }
    }
    // The marker is meaningful only while reconciling this inbound tick. It is
    // neither durable state nor part of the public status-line contract.
    status.context_health_updated = false;
}

impl SessionStore {
    /// Drive a managed session's mode (and its pending slot) directly, since
    /// managed backends don't emit Claude hooks. Broadcasts a SessionUpdate.
    /// Returns None if the session isn't registered.
    ///
    /// **This is the single guarded place every pending-slot write goes
    /// through.** `write` says what the caller means to do with the slot and
    /// on whose behalf (see [`PendingWrite`] and [`PendingOwner`]); the rules
    /// live in [`SessionState::write_pending`], not here and not at the call
    /// sites. A [`PendingWrite::Keep`] write — liveness or enrichment — is
    /// suppressed outright while an approval or a question is parked, mode
    /// included; a [`PendingWrite::Resolve(PendingOwner::Primary)`] releases only the request its own
    /// feed raised. That is the invariant from
    /// `docs/unresolvable-approval-findings.md` enforced structurally rather
    /// than by a hand-written condition at each of a dozen call sites, four of
    /// which forgot it and wedged real sessions.
    ///
    /// A suppressed write broadcasts nothing and does not bump `updated_at`:
    /// there is no change to announce.
    ///
    /// The returned state is what the store actually holds afterwards, NOT
    /// what was asked for. A driver mirroring the mode locally must take it
    /// from here (see [`crate::providers::set_mode`]) or its mirror drifts
    /// from the store the first time a write is suppressed — or the first time
    /// releasing its own card restores the *other* feed's, which leaves the
    /// session legitimately parked on a request the driver never raised.
    pub fn set_managed_mode(
        &self,
        session_id: &str,
        mode: SessionMode,
        write: PendingWrite,
    ) -> Option<SessionState> {
        let state = {
            let mut entry = self.states.get_mut(session_id)?;
            let before = (entry.mode, entry.pending().is_some());
            if !entry.write_pending(mode, write) {
                return Some(entry.clone());
            }
            entry.note_rest(before.0);
            // A real transition (not a repeated liveness write) restarts the
            // idle clock. Bumped under the row lock so the idle fence, which
            // re-reads the row after the sequence, can never miss it.
            if before != (entry.mode, entry.pending().is_some()) {
                self.note_managed_activity(session_id);
            }
            if entry.mode != SessionMode::Input {
                // It was about the turn that has begun (or a session that
                // now waits on something else).
                entry.provider_status.prompt_suggestion = None;
            }
            if mode == SessionMode::Input {
                // Turn boundary. A subagent row still `Running` now is stale by
                // construction — see `SessionState::close_stale_subagents`. A
                // dead subagent that keeps `background_tasks` above zero holds
                // the parent "working" forever, so this is the one place the
                // parent and its subagents get reconciled.
                entry.close_stale_subagents();
                // Nor is anything resting once its turn is over (some paths
                // reach Input without an `Idle` update).
                entry.resting_until = None;
            }
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Managed".to_string(),
            state: state.clone(),
        });
        Some(state)
    }

    /// Record the model string this session was asked to run (see
    /// [`SessionState::requested_model`]). Called at spawn — before any
    /// telemetry exists, which is the point: it is what makes a 1M context window a
    /// known fact from token zero rather than something inferred once the
    /// session has already overflowed 200k. Also called on a live `/model`
    /// switch, so a session that moves between 200k and 1M mid-flight tracks
    /// it. Blank strings are ignored (an absent `--model` means "the CLI's own
    /// default", which says nothing about the context window). No-op for unknown ids.
    pub fn set_requested_model_selection(
        &self,
        session_id: &str,
        persisted: &crate::session::windows::PersistedModelSelection,
    ) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.requested_model = Some(persisted.legacy_model.clone());
            entry.requested_selection = Some(persisted.selection.clone());
        }
    }

    /// Commit an accepted live model switch to observable session state.
    ///
    /// Provider status is authoritative once it reports the *new* selection,
    /// but the last status frame belongs to the old selection. Clear only the
    /// model/context-window fields at this ownership hand-off so stale telemetry cannot
    /// undo the accepted canonical pair while cost and rate-limit readings stay
    /// available. No-op for unknown ids.
    pub fn accept_requested_model_selection(
        &self,
        session_id: &str,
        persisted: &crate::session::windows::PersistedModelSelection,
    ) {
        let fresh_epoch = self.fresh_context_telemetry_epoch();
        let state = self.states.get_mut(session_id).map(|mut entry| {
            entry.requested_model = Some(persisted.legacy_model.clone());
            entry.requested_selection = Some(persisted.selection.clone());
            entry.model_selection_epoch = entry.model_selection_epoch.saturating_add(1);
            entry.context_telemetry_epoch = fresh_epoch;
            entry.pending_model_confirmation = Some(persisted.selection.clone());
            entry.model_confirmation_suppressions_remaining = MODEL_CONFIRMATION_MAX_SUPPRESSIONS;
            // Only adapters with observed cached-pair behavior get this
            // unbounded DISPLAY fence. See the helper for the explicit policy;
            // the bounded model-label fence above remains provider-neutral.
            entry.context_display_confirmation_pending =
                post_switch_context_confirmation_policy(&entry.provider, &entry.transport)
                    .is_some();
            if let Some(status) = entry.status_line.as_mut() {
                status.model_display = None;
                status.context_window_size = None;
                status.context_used_pct = None;
                status.context_usage_state = Some(ContextUsageState::WaitingForRuntimeUsage);
                status.context_health = None;
            }
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        });
        if let Some(state) = state {
            let _ = self.update_tx.send(SessionUpdate {
                session_id: session_id.to_string(),
                event: "ModelSwitch".to_string(),
                state,
            });
        }
    }

    /// The model a session was ASKED for, if anything recorded one.
    ///
    /// Read by the persistence task so the row SQLite creates for this session
    /// carries it — see `Db::record_event_with_spawn_facts` for why it
    /// cannot simply be UPDATEd at spawn time.
    pub fn requested_model_selection(
        &self,
        session_id: &str,
    ) -> Option<crate::session::windows::PersistedModelSelection> {
        let canonical = self
            .aliases
            .get(session_id)
            .map(|entry| entry.clone())
            .unwrap_or_else(|| session_id.to_string());
        self.states.get(&canonical).and_then(|state| {
            // Always derive the compatibility projection from canonical memory.
            // On restore, a disagreement means the legacy value came from a
            // newer v8 writer and `requested_selection` already reflects it. A
            // raw legacy overwrite here would preserve the stale disagreement;
            // deriving it lets the next ordinary event heal all three columns.
            state.requested_selection.clone().map(|selection| {
                let mut persisted =
                    crate::session::windows::PersistedModelSelection::from_selection(
                        selection.clone(),
                    );
                // Persistence predates provider storage. An exact legacy
                // companion is the only durable evidence that an opaque
                // non-Claude identity such as `vendor/model-1m` must stay
                // byte-for-byte. Invalid bare Claude 1M companions were
                // already resolved to their rollback-safe base selection
                // during restore, so preserving exactness here heals both
                // cases on the next ordinary event.
                if let Some(legacy) = state
                    .requested_model
                    .as_deref()
                    .map(str::trim)
                    .filter(|legacy| *legacy == selection.model)
                {
                    persisted.legacy_model = legacy.to_string();
                }
                persisted
            })
        })
    }
}
