//! Claude Code hooks: the deferred-hook gate (parked PreToolUse decisions),
//! hook ingest, and the statusLine / API-request telemetry they carry.

use super::*;
use crate::session::pasted::without_marks;
use crate::session::unsent::Prompt;

impl SessionStore {
    pub fn set_gate(&self, session_id: &str, on: bool) {
        if on {
            self.gates.insert(session_id.to_string(), true);
        } else {
            self.gates.remove(session_id);
            // If we're disabling the gate while a decision is parked, drop the
            // sender so the hook handler falls through to passthrough.
            self.decisions.remove(session_id);
        }
    }

    pub fn gate_enabled(&self, session_id: &str) -> bool {
        self.gates.get(session_id).map(|e| *e).unwrap_or(false)
    }

    /// Park a decision channel for this session and flip mode to Approval.
    /// Returns a receiver the caller awaits; another caller (typically
    /// `/decide` or `/approve`) resolves it via `resolve_decision`.
    pub fn park_decision(
        &self,
        session_id: &str,
        tool: Option<String>,
        raw: Value,
    ) -> oneshot::Receiver<Value> {
        let (tx, rx) = oneshot::channel();
        // If there's already a pending decision, drop the old sender so
        // its waiter falls through. Shouldn't happen in practice because
        // Claude blocks on the hook, but keeps us safe under re-entrancy.
        self.decisions.insert(session_id.to_string(), tx);

        // Flip the observable state to Approval and surface the tool info
        // in `pending` so clients can render the right picker.
        let updated = {
            if let Some(mut state) = self.states.get_mut(session_id) {
                let summary = raw
                    .get("tool_input")
                    .and_then(|ti| ti.get("command").or_else(|| ti.get("description")))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                // The PTY hook gateway is this session's primary feed — the
                // same feed `SessionState::apply` speaks for — so it parks
                // through the same funnel rather than writing the slot behind
                // it. (No `mcp_ask` shim is registered for a PTY session, so
                // this park has never had a rival; going through the funnel is
                // what keeps that true rather than merely observed.)
                let before = state.mode;
                state.park_pending(
                    SessionMode::Approval,
                    Pending::Approval {
                        tool: tool.clone(),
                        summary,
                        raw,
                    },
                );
                state.note_rest(before);
                Some(state.clone())
            } else {
                None
            }
        };
        if let Some(state) = updated {
            let _ = self.update_tx.send(SessionUpdate {
                session_id: session_id.to_string(),
                event: "PreToolUse".to_string(),
                state,
            });
        }
        rx
    }

    pub fn resolve_decision(&self, session_id: &str, decision: Value) -> bool {
        if let Some(engine) = self.engines.bound(session_id) {
            return engine.resolve(self, session_id, decision);
        }
        self.native_resolve_decision(session_id, decision)
    }
    pub(crate) fn native_resolve_decision(&self, session_id: &str, decision: Value) -> bool {
        match self.decisions.remove(session_id) {
            Some((_, tx)) => tx.send(decision).is_ok(),
            None => false,
        }
    }

    pub fn has_pending_decision(&self, session_id: &str) -> bool {
        self.decisions.contains_key(session_id)
    }

    pub fn clear_pending_decision(&self, session_id: &str) {
        self.decisions.remove(session_id);
    }

    /// The session that a Claude launched for `terminal` speaks of, when it
    /// says so of its conversation `id`. That terminal goes on in other
    /// conversations after a `/clear` or a `/resume`, one of them maybe
    /// another session's. `started` is the source of a SessionStart.
    pub fn session_in(&self, terminal: &str, id: &str, started: Option<&str>) -> String {
        // Its latest hook named the file of its conversation.
        let now = self.states.get(terminal).and_then(|row| {
            let id = crate::session::state::transcript_id(row.transcript_path.as_deref()?)?;
            Some(id.to_owned())
        });
        if id == terminal || now.is_none() || now.as_deref() == Some(id) {
            return terminal.to_owned();
        }
        // A Claude hands its settings on to the teammates it starts. Each is a
        // new session, and its row is not one of a session launched here.
        let is_another = match started {
            Some(source) => source == "startup",
            None => self
                .states
                .get(id)
                .is_some_and(|row| row.config_root.is_none()),
        };
        if is_another { id } else { terminal }.to_owned()
    }

    /// The terminal that `event` is of, where the hook does not say: an
    /// earlier engine launched it. Its last hook named this conversation, or
    /// it begins its next one: the last has just ended in the same folder, and
    /// nothing else has, also none that was begun by hand.
    fn terminal_of(&self, event: &HookEvent) -> Option<String> {
        if self.states.contains_key(&event.session_id) {
            return None;
        }
        let is_in = |row: &SessionState| {
            let id = crate::session::state::transcript_id(row.transcript_path.as_deref()?);
            let is_it = id? == event.session_id && !row.may_be_anothers;
            Some(is_it && self.wrapper(&row.session_id).is_some())
        };
        if let [one] = &self.list_where(|row| is_in(row).unwrap_or(false))[..] {
            return Some(one.session_id.clone());
        }
        let source = event.payload.get("source").and_then(Value::as_str);
        if event.event != "SessionStart" || source == Some("startup") {
            return None;
        }
        let cwd = event.cwd.as_ref()?;
        let is_open = |row: &SessionState| self.wrapper(&row.session_id).is_some();
        let just_now = OffsetDateTime::now_utc() - std::time::Duration::from_secs(10);
        let ended = self.list_where(|row| {
            row.cwd.as_ref() == Some(cwd)
                && row.last_event.as_deref() == Some("SessionEnd")
                && row.updated_at > just_now
        });
        match &ended[..] {
            [one] if is_open(one) => Some(one.session_id.clone()),
            _ => None,
        }
    }

    pub fn ingest(&self, mut event: HookEvent) -> SessionState {
        // Keep-warm pings run a real headless `claude`, so Claude Code fires the
        // user's hooks (SessionStart/Stop/…) against our `/hook` endpoint just
        // like any session. Drop them wholesale — no state row, no `hook_tx` /
        // `update_tx` broadcast — so a warm can never surface in the sidebar,
        // recent list, or fleet. The ping is recorded in the `heartbeats` table
        // instead (see `daemon::heartbeat`). The id is pinned via
        // `claude --session-id`, so it arrives verbatim with no alias to resolve.
        if self.heartbeat_ids.contains(&event.session_id) {
            return SessionState::new(event.session_id.clone(), event.cwd.clone());
        }

        if let Some(canonical) = self.aliases.get(&event.session_id).map(|e| e.clone()) {
            event.session_id = canonical;
        } else if let Some(canonical) = self.terminal_of(&event) {
            self.aliases
                .insert(event.session_id.clone(), canonical.clone());
            event.session_id = canonical;
        }

        self.note_sign(&event.session_id);

        if event.event == "UserPromptSubmit" {
            if let Some(Value::String(prompt)) = event.payload.get_mut("prompt") {
                *prompt = without_marks(prompt).into_owned();
            }
        }

        // Broadcast the *post-aliasing* event so subscribers see the canonical
        // session_id Workspacer (and other clients) already know about, with
        // the time it arrived: whoever records it does so later.
        let mut arrived = event.clone();
        arrived
            .timestamp
            .get_or_insert_with(OffsetDateTime::now_utc);
        let _ = self.hook_tx.send(arrived);

        // Managed sessions own their mode state machine in the driver (the
        // stream driver via the control protocol; codex/opencode/pi via their
        // native events) — a hook must not fight it, and the PTY flush
        // pipeline it feeds has no PTY here. Claude Code still runs the user's
        // hooks for headless stream sessions, so this path is hit routinely:
        // keep the hooks as enrichment only — capture `transcript_path` (the
        // `/transcript` endpoint needs it) and rely on the rebroadcast above.
        let managed = self.channels.inputs.contains_key(&event.session_id)
            || self
                .states
                .get(&event.session_id)
                .is_some_and(|s| s.transport == Transport::Stream);
        if managed {
            if let Some(mut entry) = self.states.get_mut(&event.session_id) {
                if let Some(tp) = event
                    .payload
                    .get("transcript_path")
                    .and_then(Value::as_str)
                    .filter(|_| {
                        event.payload.get("agent_id").is_none()
                            || matches!(event.event.as_str(), "SubagentStart" | "SubagentStop")
                    })
                {
                    entry.goes_on_in(tp);
                }
                entry.updated_at = OffsetDateTime::now_utc();
                let changed = crate::session::claude_subagents::hook(&mut entry, &event);
                let state = entry.clone();
                drop(entry);
                if changed {
                    let _ = self.update_tx.send(SessionUpdate {
                        session_id: event.session_id.clone(),
                        event: event.event.clone(),
                        state: state.clone(),
                    });
                }
                return state;
            }
            // Managed input registered but no state row (teardown race) —
            // fall through to the normal path, which creates one.
        }

        let (state, became_input, became_stopped) = {
            let fresh_epoch = self.fresh_context_telemetry_epoch();
            let mut entry = self
                .states
                .entry(event.session_id.clone())
                .or_insert_with(|| SessionState::new(event.session_id.clone(), event.cwd.clone()));
            // Hook-adopted Claude sessions have no spawn registration to stamp
            // them. Hydrated rows also deserialize this process-local field as
            // zero. Assign exactly once for this live process before telemetry.
            if entry.context_telemetry_epoch == 0 {
                entry.context_telemetry_epoch = fresh_epoch;
                entry.status_line = None;
            }
            let prev_mode = entry.mode;
            entry.apply(&event);
            let became_input = entry.mode == SessionMode::Input && prev_mode != SessionMode::Input;
            let became_stopped = entry.mode == SessionMode::Stopped;
            (entry.clone(), became_input, became_stopped)
        };
        let text = |key| event.payload.get(key).and_then(Value::as_str);
        match event.event.as_str() {
            "UserPromptSubmit" => {
                let prompt = text("prompt").unwrap_or_default();
                let way = self.unsent.of(&event.session_id);
                let last = way.begun(&Prompt {
                    text: prompt,
                    nth: state.user_prompts,
                    is_ours: self.composer_is_ours(&event.session_id),
                    rested_at: state.previous_turn_ended_at,
                });
                self.composer_sent(&event.session_id, last.as_deref().unwrap_or(prompt));
            }
            "PreCompact" if text("trigger") == Some("manual") => {
                let what = text("custom_instructions").unwrap_or_default();
                self.composer_sent(&event.session_id, &format!("/compact {what}"));
            }
            _ => {}
        }
        // After a `/clear` or `/resume` the same terminal goes on.
        let reason = event.payload.get("reason").and_then(Value::as_str);
        let goes_on = event.event == "SessionEnd" && matches!(reason, Some("clear" | "resume"));
        // Drain or drop any queued chat messages — done outside the `states`
        // entry lock above (flush touches `pty.wrappers`, not `states`).
        if became_input {
            // Stamp the transition so the scheduled flush can settle relative
            // to it: a send into a long-idle prompt injects immediately, a send
            // racing this very transition waits out the composer redraw.
            self.input_since
                .insert(event.session_id.clone(), tokio::time::Instant::now());
            self.schedule_pending_flush(&event.session_id);
        } else if became_stopped && !goes_on {
            self.clear_pending_messages(&event.session_id);
        }
        if matches!(event.event.as_str(), "SessionStart" | "SessionEnd" | "Stop") {
            self.wake_held_asks(&event.session_id, &state);
        }
        let _ = self.update_tx.send(SessionUpdate {
            session_id: event.session_id.clone(),
            event: event.event.clone(),
            state: state.clone(),
        });
        state
    }

    /// Apply a Claude Code statusLine payload to its session.
    ///
    /// The statusLine JSON carries the same session id as the hooks, and it is
    /// told the same way whose it is. No-op if the session isn't registered:
    /// the statusLine command fires repeatedly. Returns
    /// the updated state (and broadcasts a `StatusLine` update) when matched.
    pub fn ingest_status_line(&self, raw: &Value) -> Option<SessionState> {
        let sid = raw.get("session_id").and_then(Value::as_str)?;
        let canonical = self
            .aliases
            .get(sid)
            .map(|e| e.clone())
            .unwrap_or_else(|| sid.to_string());

        let mut status = StatusLine::from_claude_json(raw);
        let state = {
            let mut entry = self.states.get_mut(&canonical)?;
            let session = entry.value_mut();
            if session.provider.is_claude() {
                let root = session.claude_config_root();
                self.patch_rate_limits(&mut status, &root);
            }
            reconcile_model_telemetry(session, &mut status);
            reconcile_context_health(session, &mut status);
            session.status_line = Some(status.clone());
            session.updated_at = OffsetDateTime::now_utc();
            session.clone()
        };
        let _ = self.status_tx.send(StatusLineUpdate {
            session_id: canonical,
            cwd: state.cwd.clone(),
            status_line: status,
        });
        Some(state)
    }

    /// Attach model/usage/cost telemetry to a managed session (the adapter's
    /// equivalent of Claude's statusLine). Broadcasts on the status channel.
    pub fn apply_status_line(
        &self,
        session_id: &str,
        mut status: StatusLine,
    ) -> Option<SessionState> {
        let state = {
            let mut entry = self.states.get_mut(session_id)?;
            if entry.provider.is_claude() {
                let root = entry.claude_config_root();
                self.patch_rate_limits(&mut status, &root);
            } else if entry.provider == Provider::Antigravity {
                self.patch_antigravity_rate_limits(&mut status);
            }
            reconcile_model_telemetry(&mut entry, &mut status);
            reconcile_context_health(&mut entry, &mut status);
            entry.status_line = Some(status.clone());
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        };
        let _ = self.status_tx.send(StatusLineUpdate {
            session_id: session_id.to_string(),
            cwd: state.cwd.clone(),
            status_line: status,
        });
        Some(state)
    }

    /// Record one API request a live provider frame reported, for the
    /// session's prompt-cache warmth (see [`crate::session::prompt_cache`]). Quiet: no
    /// broadcast of its own, because the request belongs to a turn whose
    /// mode transitions already publish the row.
    pub fn note_api_request(
        &self,
        session_id: &str,
        request: crate::session::prompt_cache::RequestObservation,
    ) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            let next = request.after(entry.last_api_request.as_ref());
            entry.last_api_request = Some(next);
        }
    }

    /// Record the agent's current plan and surface it to clients.
    ///
    /// Two effects, one call so there's a single emission path: (1) store the
    /// plan on the session state (auto-serialized in `GET /sessions/:id`), and
    /// (2) push a `plan` conversation item onto `conv` so the live SSE delta and
    /// any resync replay both deliver it. Last-write-wins: each call fully
    /// replaces the prior plan. Storing on the state is skipped (but the item is
    /// still pushed) if the session isn't registered — the conversation log is
    /// keyed independently, so a plan never gets lost on a timing edge.
    pub fn set_plan(
        &self,
        conv: &ConversationStore,
        session_id: &str,
        plan: Plan,
    ) -> Option<SessionState> {
        // A plan read again as it was says nothing new.
        let item = (!conv.shows_plan(session_id, &plan.steps)).then(|| ConversationItem::Plan {
            steps: plan.steps.clone(),
            updated_at: plan.updated_at.clone(),
        });
        let state = self.states.get_mut(session_id).map(|mut entry| {
            entry.plan = Some(plan);
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        });
        conv.push(session_id, item.into_iter().collect());
        if let Some(state) = &state {
            let _ = self.update_tx.send(SessionUpdate {
                session_id: session_id.to_string(),
                event: "Plan".to_string(),
                state: state.clone(),
            });
        }
        state
    }
}
