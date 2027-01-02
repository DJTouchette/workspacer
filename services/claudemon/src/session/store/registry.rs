//! The session registry: the `SessionState` rows themselves, their spawn
//! generations, hydrate at startup, the hook-id ↔ canonical-id aliasing of
//! in-daemon spawns, teardown and the ghost sweep.

use super::*;
use crate::session::state::{TurnEnd, TurnOutcome, Used};

impl SessionStore {
    /// Mark a session id as a keep-warm ping so its Claude Code hooks are
    /// dropped by `ingest` (never registered or broadcast as a session). Called
    /// by `daemon::heartbeat` before it spawns the pinned `claude --session-id`.
    pub fn mark_heartbeat(&self, session_id: &str) {
        self.heartbeat_ids.insert(session_id.to_string());
    }

    /// Stop suppressing a session id's hooks. Called once the warm ping's child
    /// has exited (all its hooks have fired) so the set can't grow unbounded.
    pub fn unmark_heartbeat(&self, session_id: &str) {
        self.heartbeat_ids.remove(session_id);
    }

    /// Claim the next spawn generation for a session id.
    ///
    /// Every spawn path calls this and hands the token to whatever will tear the
    /// session down. See [`SessionStore::generations`] for why teardown cannot
    /// key on the id alone.
    pub fn claim_generation(&self, session_id: &str) -> u64 {
        self.claim_generation_with(session_id, |generation| generation)
    }

    /// Publish a new lifetime under the same exclusive lock used by its drivers.
    /// Lock order: generation -> store registries -> conversation. The closure
    /// must be synchronous and must not call another generation-locking method.
    pub(crate) fn claim_generation_with<T>(
        &self,
        session_id: &str,
        publish: impl FnOnce(u64) -> T,
    ) -> T {
        let mut entry = self.generations.entry(session_id.to_string()).or_insert(0);
        *entry += 1;
        publish(*entry)
    }

    /// Check and mutate one lifetime atomically, including against its teardown.
    /// A closure cannot carry this lock across an await. Do not nest generation
    /// operations (DashMap shards can also contain other session ids).
    pub(crate) fn with_generation<T>(
        &self,
        session_id: &str,
        generation: u64,
        mutate: impl FnOnce() -> T,
    ) -> Option<T> {
        let entry = self
            .generations
            .entry(session_id.to_string())
            .or_insert(generation);
        if *entry != generation {
            return None;
        }
        Some(mutate())
    }

    pub(super) fn fresh_context_telemetry_epoch(&self) -> u64 {
        self.context_telemetry_epochs
            .fetch_add(1, Ordering::Relaxed)
    }

    /// The latest spawn generation claimed for `session_id`, 0 for none.
    pub fn spawn_generation(&self, session_id: &str) -> u64 {
        self.generations.get(session_id).map_or(0, |g| *g)
    }

    /// Whether `generation` is still the live one for this session. False once a
    /// restart has claimed a newer one — the caller is a previous lifetime and
    /// must not touch shared state.
    ///
    /// An id nobody has claimed answers **true**: there is no successor to
    /// protect, and the alternative default would silently skip teardown and
    /// leak the session's plumbing. The guard exists to stop one lifetime
    /// clobbering another, not to gate teardown in general.
    pub fn owns_generation(&self, session_id: &str, generation: u64) -> bool {
        match self.generations.get(session_id) {
            Some(live) => *live == generation,
            None => true,
        }
    }

    /// Repopulate the in-memory session list from persisted rows at startup,
    /// marking each as [`SessionMode::Stopped`]. The processes themselves are
    /// gone (they were the previous daemon's children), but the rows let clients
    /// see prior agents again and resume them — a respawn launches
    /// `claude --resume <id>`, and because we pin `--session-id` at spawn the row
    /// id doubles as claude's transcript uuid, so the conversation reopens rather
    /// than starting blank. A live entry (none exist at boot) always wins.
    pub fn hydrate_execution(&self, db: &crate::store::Db) {
        for mut state in self.states.iter_mut() {
            let mut lease = match db.execution_lease(&state.session_id) {
                Ok(Some(lease)) => lease,
                Ok(None) => crate::execution::EngineLease {
                    engine: Default::default(),
                    generation: 0,
                    readiness: "ready".into(),
                },
                Err(_) => crate::execution::EngineLease {
                    engine: crate::execution::EngineRef {
                        id: "invalid".into(),
                        api_version: 0,
                        implementation_version: "unknown".into(),
                    },
                    generation: 0,
                    readiness: "unavailable".into(),
                },
            };
            self.engines.readiness(&mut lease);
            state.execution_engine = Some(lease);
        }
    }

    /// The agent of a hydrated session still runs. Nobody will say again that
    /// the agents of its workflow runs do; should one have ended meanwhile, its
    /// files tell.
    pub fn is_still_running(&self, session_id: &str) {
        let Some(mut state) = self.states.get_mut(session_id) else {
            return;
        };
        let (cut_off, _) = std::mem::take(&mut state.cut_off_agents);
        for sub in &mut state.subagents {
            if cut_off.contains(&sub.id) {
                sub.status = SubagentStatus::Running;
                sub.completed_at = None;
            }
        }
    }

    pub fn hydrate(&self, sessions: Vec<crate::store::RestoredSession>) {
        for s in sessions {
            self.states.entry(s.id.clone()).or_insert_with(|| {
                let mut st = SessionState::new(s.id.clone(), s.cwd.clone());
                st.mode = SessionMode::Stopped;
                st.tool_calls = s.tool_calls;
                st.user_prompts = s.user_prompt_count;
                st.conversation_on_record = s.conversation_on_record;
                st.last_turn = s.last_turn.clone();
                st.subagents = s.subagents.clone();
                let cut_off = { st.subagents.iter() }
                    .filter(|sub| sub.workflow_run.is_some())
                    .filter(|sub| sub.status == SubagentStatus::Running)
                    .map(|sub| sub.id.clone());
                st.cut_off_agents = (cut_off.collect(), now_millis());
                // Of one whose agent still works its driver says so again.
                st.close_subagents(s.last_event_at.saturating_mul(1000));
                // The context-window signals. `hydrate` used to drop BOTH of these on
                // the floor — `RestoredSession` carried neither, and the
                // `sessions.model` column it could have read was ignored — so a
                // restarted daemon rebuilt a 1M session with no idea it was
                // one. `requested_model` is the load-bearing half: Claude Code
                // strips the `[1m]` marker from the id it writes into the
                // transcript, so nothing else can ever tell a resumed 1M
                // session from a 200k one until its provider speaks again.
                //
                // `s.model` (the concrete id the transcript reported) is
                // deliberately NOT restored onto the state: the transcript is
                // re-read on resume and is its own authority for that. It is
                // carried on `RestoredSession` because the resolver's fallback
                // rank takes a model id, and a caller that has the row already
                // has it.
                st.requested_selection = s.requested_selection.clone();
                if let Some(selection) = s.requested_selection.clone() {
                    // A restarted daemon has durable owner truth but no proof
                    // that a newly arriving status frame belongs to it. Re-arm
                    // the same FINITE confirmation fence used by a live
                    // acceptance; hydration never extends its bound.
                    st.model_selection_epoch = 1;
                    st.pending_model_confirmation = Some(selection);
                    st.model_confirmation_suppressions_remaining =
                        MODEL_CONFIRMATION_MAX_SUPPRESSIONS;
                }
                // Preserve an exact stored companion: equality with the
                // canonical identity is the provider-neutral proof that an
                // opaque id such as `vendor/model-1m` must stay untouched. If
                // restore normalized a historical Claude spelling (for example
                // `sonnet-1m` -> identity `sonnet` + 1M), derive the current
                // executable `[1m]` projection so the next event heals SQLite.
                st.requested_model = s.requested_selection.as_ref().map_or_else(
                    || s.requested_model.clone(),
                    |selection| {
                        Some(
                            s.requested_model
                                .as_ref()
                                .filter(|legacy| legacy.trim() == selection.model)
                                .cloned()
                                .unwrap_or_else(|| {
                                    crate::session::windows::PersistedModelSelection::from_selection(
                                        selection.clone(),
                                    )
                                    .legacy_model
                                }),
                        )
                    },
                );
                // The transcript path, which is what `usage::usage_for_session`
                // folds cost and tokens out of. `hydrate` could not restore it
                // before v6 — the column did not exist — so EVERY rehydrated
                // row folded from `None` and reported $0.00 / 0 tokens / no
                // model for the rest of the daemon's life. It also carries the
                // account attribution (`claude_config_root`), which likewise
                // went blank across a restart.
                st.transcript_path = s.transcript_path.clone();
                st.earlier_transcripts = s.earlier_transcripts.clone();
                st.may_be_anothers = s.may_be_anothers;
                // The ACCOUNT this session billed against, as recorded at
                // spawn. Restored rather than re-derived: re-deriving it from
                // the transcript path is exactly the thing that merges two
                // logins the moment anything resolves that path (see
                // `SessionState::config_root`). `None` here is honest — a row
                // written before v8, or a session the daemon did not spawn.
                st.config_root = s.config_root.clone();
                // Its transcripts stay readable: the spawn that registered
                // this root as a transcript root died with the old process.
                if let Some(root) = s.config_root.as_deref().map(str::trim) {
                    if !root.is_empty() {
                        crate::session::transcript::allow_root(
                            std::path::PathBuf::from(root).join("projects"),
                        );
                    }
                }
                // Managed and stream sessions have history rows too now
                // (`store::history`). Without these a restarted daemon would
                // rebuild a Codex session as a Claude PTY row.
                if let Some(provider) = &s.provider {
                    st.provider = Provider::from(provider.as_str());
                }
                match s.transport.as_deref() {
                    Some("stream") => st.transport = Transport::Stream,
                    Some(_) => {}
                    None => st.transport_assumed = true,
                }
                if let Ok(t) = OffsetDateTime::from_unix_timestamp(s.created_at) {
                    st.started_at = t;
                }
                // A row from before it was recorded: its last turn's end, or
                // the last sign of life of a session that was used. An older
                // engine that ran since kept only the former up to date.
                let used = s.user_prompt_count > 0 || s.conversation_on_record;
                let ended = s
                    .last_turn
                    .as_ref()
                    .filter(|turn| turn.outcome != TurnOutcome::Interrupted)
                    .map(|turn| turn.at);
                st.surfaced_at = s
                    .surfaced_at
                    .map(|at| at.max(ended.unwrap_or(at)))
                    .or(s.last_turn.as_ref().map(|turn| turn.at))
                    .or(used.then(|| s.last_event_at.saturating_mul(1000)))
                    .filter(|at| *at > 0);
                if let Ok(t) = OffsetDateTime::from_unix_timestamp(s.last_event_at) {
                    st.updated_at = t;
                }
                st
            });
        }
    }

    /// Drop archived (Stopped + past [`ARCHIVE_AFTER_SECONDS`]) sessions from the
    /// in-memory `states` map so it doesn't grow without bound across long daemon
    /// uptime with many spawn/stop cycles. Returns the number evicted.
    ///
    /// Safe against resume: an archived session is already hidden from the
    /// default list (`SessionState::is_archived`), and the resume paths
    /// (`register_spawn` / `register_managed`, both `states.entry().or_insert`)
    /// re-create the state row from the session id regardless of whether it's
    /// resident — the conversation is re-derived from Claude's on-disk transcript
    /// (`--resume <id>`) or the codex rollout sidecar. Its SQLite row is
    /// untouched here (it keeps an idle shutdown's `stop_reason`, so a hub can
    /// still resume the session on its next message), so a daemon restart also rehydrates it via
    /// `load_recent_sessions`. Only live and recently-stopped sessions are kept.
    pub fn evict_stale_stopped(&self) -> usize {
        self.evict_stale_stopped_at(OffsetDateTime::now_utc().unix_timestamp())
    }

    /// [`evict_stale_stopped`](Self::evict_stale_stopped) with an injected clock,
    /// so tests can force the archive threshold without waiting a real week.
    pub(crate) fn evict_stale_stopped_at(&self, now_unix: i64) -> usize {
        let mut removed = std::collections::HashSet::new();
        self.states.retain(|id, st| {
            let archived = st.is_archived(now_unix);
            if archived {
                removed.insert(id.clone());
            }
            !archived
        });
        if removed.is_empty() {
            return 0;
        }
        // EOF teardown keeps hook-id aliases with the row, and hook-only
        // sessions never run that teardown at all. Once the row is gone its
        // per-session bookkeeping has nothing left to serve.
        self.aliases
            .retain(|alias, canonical| !removed.contains(canonical) && !removed.contains(alias));
        for id in &removed {
            self.pending_messages.remove(id);
            self.first_messages.remove(id);
            self.pty.paste_modes.remove(id);
            self.client_input_at.remove(id);
            self.input_since.remove(id);
            self.flush_epochs.remove(id);
            self.pty.term_sizes.remove(id);
        }
        removed.len()
    }

    pub fn list(&self) -> Vec<SessionState> {
        self.states.iter().map(|e| e.value().clone()).collect()
    }

    /// [`list`](Self::list), cloning only the sessions `keep` accepts.
    pub fn list_where(&self, keep: impl Fn(&SessionState) -> bool) -> Vec<SessionState> {
        self.states
            .iter()
            .filter(|e| keep(e.value()))
            .map(|e| e.value().clone())
            .collect()
    }

    pub fn get(&self, session_id: &str) -> Option<SessionState> {
        if let Some(engine) = self.engines.bound(session_id) {
            return engine.snapshot(self, session_id);
        }
        self.native_get(session_id)
    }
    pub(crate) fn native_get(&self, session_id: &str) -> Option<SessionState> {
        self.states.get(session_id).map(|e| e.clone())
    }

    #[cfg(test)]
    pub(crate) fn edit_state(&self, session_id: &str, edit: impl FnOnce(&mut SessionState)) {
        edit(&mut self.states.get_mut(session_id).unwrap());
    }

    /// Without a copy of the whole state, for who asks again and again.
    pub(crate) fn earlier_transcripts(&self, session_id: &str) -> Vec<String> {
        let state = self.states.get(session_id);
        state.map_or_else(Vec::new, |state| state.earlier_transcripts.clone())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SessionUpdate> {
        self.update_tx.subscribe()
    }

    pub fn subscribe_hooks(&self) -> broadcast::Receiver<HookEvent> {
        self.hook_tx.subscribe()
    }

    pub fn subscribe_status_lines(&self) -> broadcast::Receiver<StatusLineUpdate> {
        self.status_tx.subscribe()
    }

    /// Register an in-daemon spawn before claude's SessionStart hook fires.
    /// The session is created upfront with our chosen session_id so clients
    /// can immediately subscribe to bytes, send input, etc. Claude's hooks
    /// name it ([`Self::session_in`]).
    pub fn register_spawn(
        &self,
        session_id: &str,
        cwd: &str,
        handle: WrapperHandle,
    ) -> SessionState {
        let fresh_epoch = self.fresh_context_telemetry_epoch();
        let state = {
            let mut entry = self
                .states
                .entry(session_id.to_string())
                .or_insert_with(|| {
                    SessionState::new(session_id.to_string(), Some(cwd.to_string()))
                });
            // A resume reuses the Stopped row from the id's previous life, but a
            // fresh child is now attached — leave Stopped immediately. Clients
            // treat a stopped attach target as dead and tear their viewers down,
            // so waiting for SessionStart to flip the mode loses the race.
            if entry.mode == SessionMode::Stopped {
                entry.mode = SessionMode::Unknown;
                entry.clear_pending();
                entry.updated_at = OffsetDateTime::now_utc();
            }
            // A new life: whatever ended the last one no longer describes it.
            entry.stop_reason = None;
            entry.turn = Default::default();
            entry.never_written = false;
            entry.looked_at = None;
            entry.transport_assumed = false;
            // A spawn onto an existing id is a new telemetry life (resume or
            // restart). The prior process' context evidence cannot cross it.
            entry.execution_engine = self.engines.metadata(session_id);
            entry.context_telemetry_epoch = fresh_epoch;
            entry.status_line = None;
            entry.clone()
        };
        self.pty.wrappers.insert(session_id.to_string(), handle);
        self.pty.ensure_output(session_id);
        // Fresh child — drop any paste-mode reading from a previous life of
        // this session id (resume reuses it).
        self.pty.paste_modes.remove(session_id);
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Spawn".to_string(),
            state: state.clone(),
        });
        state
    }

    /// Rebuild a reattached terminal agent's live state (mode, open picker,
    /// background subagents) from the hooks it fired under a previous engine,
    /// oldest first. Its counters and its transcripts already came back with
    /// the row, so they are kept as they are: an earlier engine recorded hooks
    /// of another Claude in the folder as its. The agent is running, so it
    /// never reads as stopped.
    pub fn restore_hook_state(&self, session_id: &str, events: &[HookEvent]) {
        if events.is_empty() {
            return;
        }
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return;
            };
            let (tool_calls, user_prompts) = (entry.tool_calls, entry.user_prompts);
            let now = entry.transcript_path.clone();
            let earlier = entry.earlier_transcripts.clone();
            let may_be_anothers = entry.may_be_anothers;
            let anothers = entry.anothers_transcript.clone();
            for event in events {
                entry.apply(event);
            }
            if now.is_some() {
                entry.transcript_path = now;
                entry.earlier_transcripts = earlier;
                entry.may_be_anothers = may_be_anothers;
                entry.anothers_transcript = anothers;
            }
            entry.tool_calls = tool_calls;
            entry.user_prompts = user_prompts;
            if entry.mode == SessionMode::Stopped {
                entry.mode = SessionMode::Unknown;
                entry.clear_pending();
            }
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Reattach".to_string(),
            state,
        });
    }

    /// The session's past is about to be read back through the live paths.
    /// Until the answer is dropped, nothing in it counts as happening now.
    pub(crate) fn replaying(&self, session_id: &str) -> Replay {
        let recorded = self.states.get_mut(session_id).and_then(|mut entry| {
            entry.replaying = true;
            entry.last_turn.clone()
        });
        Replay {
            store: self.clone(),
            session_id: session_id.to_owned(),
            recorded,
        }
    }

    /// The replay is over, and dated its last turn's end now. Where that is
    /// the end already on `recorded`, put it back: the time it had tells what
    /// was decided about it since from what was not. Another end happened
    /// while nobody watched, which is news.
    fn replayed(&self, session_id: &str, recorded: Option<TurnEnd>) {
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return;
            };
            entry.replaying = false;
            // Its file is being read back meanwhile, which says more.
            if entry.reading_back.is_some() {
                return;
            }
            let works = crate::session::checkpoints::is_working(entry.mode);
            let ran = recorded
                .as_ref()
                .is_some_and(|turn| turn.outcome == TurnOutcome::Interrupted);
            entry.turn_continues = ran && !works;
            let before = (entry.surfaced_at, entry.last_turn.clone());
            let now = crate::session::prompt_cache::now_ms();
            match (recorded, entry.last_turn.clone()) {
                (Some(recorded), Some(ended)) => {
                    let same = ended.outcome == recorded.outcome
                        && ended.reason == recorded.reason
                        && (ended.reply.is_none() || ended.reply == recorded.reply);
                    if same {
                        entry.last_turn = Some(recorded);
                    } else {
                        entry.surfaced_at = Some(ended.at);
                    }
                }
                (Some(_), None) if works && !ran => entry.surfaced_at = Some(now),
                (_, ended) if entry.surfaced_at.is_none() => {
                    entry.surfaced_at = ended.map(|turn| turn.at).or(works.then_some(now));
                }
                _ => {}
            }
            if before == (entry.surfaced_at, entry.last_turn.clone()) {
                return;
            }
            entry.clone()
        };
        // The replay may have put its own time on record.
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Reattach".to_string(),
            state,
        });
    }

    /// What the session's own file held before a tailer came to it is about to
    /// be read back through the live paths. Until the answer is dropped,
    /// everything counts as happening when its entry was written
    /// ([`ReadBack::entry`]).
    pub(crate) fn reading_back(&self, session_id: &str) -> ReadBack {
        let recorded = self.states.get_mut(session_id).and_then(|mut entry| {
            entry.reading_back = Some(0);
            entry.last_turn.clone()
        });
        ReadBack {
            store: self.clone(),
            session_id: session_id.to_owned(),
            recorded,
        }
    }

    /// Whether the end of a turn at `at` is on record, or a later one.
    pub(crate) fn knows_end(&self, session_id: &str, at: i64) -> bool {
        self.states.get(session_id).is_some_and(|entry| {
            let known = entry.last_turn.as_ref();
            known.is_some_and(|turn| {
                turn.outcome != TurnOutcome::Interrupted && at <= turn.at + READ_BACK_SLACK_MS
            })
        })
    }

    /// Mark which transport drives this session. Set at spawn time (before the
    /// driver task starts) so `ingest`'s hooks guard and every snapshot see it
    /// from the session's first instant. No-op for unknown ids.
    pub fn set_transport(&self, session_id: &str, transport: Transport) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.transport = transport;
            entry.transport_assumed = false;
        }
    }

    /// Record the Claude config root this session was SPAWNED with — the
    /// spawn env's `CLAUDE_CONFIG_DIR`, or the daemon's own default when the
    /// spawn set none. Stored normalized (`""` = the default account).
    ///
    /// This is the ATTRIBUTION KEY, and it is recorded here rather than
    /// derived later because deriving it is a correctness hazard. See
    /// [`SessionState::config_root`] — a profile's `projects` dir is a SYMLINK
    /// at the shared `~/.claude/projects`, so the transcript path only tells
    /// the two logins apart while nothing has resolved it.
    ///
    /// [`SessionState::config_root`]: crate::session::state::SessionState::config_root
    pub fn set_config_root(&self, session_id: &str, root: &str) {
        let root = crate::session::account_usage::normalize_root(root);
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.config_root = Some(root);
        }
    }

    /// Claude goes on with the session in the conversation `to`: after a
    /// `/clear` in one with another id, whose transcript is beside the last.
    pub fn goes_on_as(&self, session_id: &str, to: &str) {
        use crate::session::state::transcript_id;
        let changed = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return;
            };
            let now = entry.transcript_path.as_deref().and_then(transcript_id);
            if now.unwrap_or(session_id) == to || !crate::daemon::api::valid_session_id(to) {
                return;
            }
            let folder = match entry.transcript_path.as_deref() {
                Some(path) => std::path::Path::new(path).parent().map(Into::into),
                // Not written yet, or not looked for.
                None => entry.cwd.as_deref().and_then(|cwd| {
                    let name = crate::session::transcript::claude_project_dir_name(cwd)?;
                    let root = entry.config_root.as_deref().unwrap_or_default();
                    Some(crate::session::account_usage::root_projects_dir(root).join(name))
                }),
            };
            let Some(folder) = folder.filter(|folder: &std::path::PathBuf| folder.is_dir()) else {
                return;
            };
            let file = |id: &str| {
                folder
                    .join(format!("{id}.jsonl"))
                    .to_string_lossy()
                    .into_owned()
            };
            entry
                .transcript_path
                .get_or_insert_with(|| file(session_id));
            entry.goes_on_in(&file(to));
            entry.clone()
        };
        tracing::info!(session = %session_id, conversation = %to, "claude goes on in a new conversation");
        self.publish_settled(changed);
    }

    /// A stopped session is about to go on in its transcript at `path`.
    pub fn resumes_in(&self, session_id: &str, path: &str) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            if entry.mode == SessionMode::Stopped {
                entry.goes_on_in(path);
            }
        }
    }

    /// The transcript the session may be in is its own.
    pub fn is_in_its_own(&self, session_id: &str) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.may_be_anothers = false;
        }
    }

    /// Something says that the transcript the session may be in is another's.
    pub fn is_in_anothers(&self, session_id: &str) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.anothers_transcript = entry.transcript_path.clone();
        }
    }

    /// An earlier engine had begun to take the words of the transcript at
    /// `path`, which is another's, out of the chat.
    pub fn leaves_anothers(&self, session_id: &str, path: String) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.anothers_transcript = Some(path);
        }
    }

    /// An earlier engine had put the session in the transcript at `path`, and
    /// nothing says yet whose it is.
    pub fn was_put_in(&self, session_id: &str, path: String) {
        if let Some(conversation) = crate::session::state::transcript_id(&path) {
            let conversation = conversation.to_owned();
            self.put_in
                .insert(conversation, (session_id.to_owned(), path));
        }
    }

    /// A hook of the session names the transcript at `path`: who was put in it
    /// leaves.
    pub fn is_named_by(&self, session_id: &str, path: &str) {
        let is_anothers = |_: &String, (put, _): &(String, String)| put != session_id;
        let named = crate::session::state::transcript_id(path);
        let put = named.and_then(|named| self.put_in.remove_if(named, is_anothers));
        if let Some((_, (session_id, path))) = put {
            self.leaves_anothers(&session_id, path);
        }
    }

    /// The session goes on on the account of config root key `root`, from the
    /// copy of its transcript at `path`.
    pub fn set_account(&self, session_id: &str, root: &str, path: &str) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.config_root = Some(root.to_owned());
            entry.goes_on_in(path);
        }
    }

    /// The config root recorded for a session, if the daemon spawned it.
    ///
    /// Three-valued on purpose, and the values must stay apart all the way to
    /// the wire: `Some("")` is the DEFAULT account (a known answer), `Some(p)`
    /// is a named profile, and `None` means the daemon genuinely does not know
    /// — a session it did not spawn. Collapsing `None` into `Some("")` would
    /// bill every unattributable session to the default account.
    ///
    /// Alias-aware: hook events arrive under Claude's own session id, which is
    /// the spawn id only because the daemon pins `--session-id`. A session the
    /// daemon adopted rather than pinned is reachable only through the alias.
    pub fn config_root(&self, session_id: &str) -> Option<String> {
        let canonical = self
            .aliases
            .get(session_id)
            .map(|e| e.clone())
            .unwrap_or_else(|| session_id.to_string());
        self.states
            .get(&canonical)
            .and_then(|s| s.config_root.clone())
    }

    /// Mutate one session row in place and publish it as a `Managed` update;
    /// `change` reports whether anything a client can see changed, and only
    /// then is `updated_at` bumped and the row broadcast. Returns whether it
    /// was.
    ///
    /// This is deliberately private to `session::store`: providers and other
    /// callers write rows through the intention-named methods built on it
    /// (`set_goal`, `set_thread_name`, `set_windows_sandbox`, …), so every
    /// field a driver may touch is named here and none of them can reach the
    /// mode or the pending card, which have their own funnel
    /// ([`Self::set_managed_mode`]).
    pub(super) fn mutate_row(
        &self,
        session_id: &str,
        change: impl FnOnce(&mut SessionState) -> bool,
    ) -> bool {
        let state = {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return false;
            };
            if !change(&mut entry) {
                return false;
            }
            entry.updated_at = OffsetDateTime::now_utc();
            entry.clone()
        };
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "Managed".to_string(),
            state,
        });
        true
    }

    /// Flip sessions whose process can no longer exist to `Stopped`.
    ///
    /// Every daemon-owned session has live plumbing while it runs — a PTY
    /// wrapper (`pty.wrappers`, in-daemon and `claudemon wrap` alike) or a managed
    /// driver input (`channels.inputs`) — and its teardown path marks the row
    /// Stopped. But teardowns have escape hatches (a superseded generation, a
    /// crash between spawn and register), and an escaped row then advertises
    /// `unknown`/`input`/`responding` forever for a process that is gone: a
    /// live-looking ghost in every client. This sweep is the belt: no plumbing
    /// and no state change for `max_idle` → Stopped, broadcast as a SessionEnd
    /// like the regular teardown so clients run their ended pipeline.
    ///
    /// Hook-adopted sessions (a bare `claude` in a terminal — hooks POST here
    /// but nothing registers plumbing) can be swept while merely quiet; that is
    /// accepted and self-healing — their next hook event revives the row (the
    /// state machine sets mode on every event), while a wrongly-live ghost
    /// never corrects itself.
    pub fn sweep_ghost_sessions(&self, max_idle: time::Duration) -> Vec<String> {
        let now = OffsetDateTime::now_utc();
        let mut swept = Vec::new();
        for entry in self.states.iter() {
            let id = entry.key().clone();
            if entry.mode == SessionMode::Stopped {
                continue;
            }
            if now - entry.updated_at < max_idle {
                continue;
            }
            if self.pty.wrappers.contains_key(&id) || self.channels.inputs.contains_key(&id) {
                continue;
            }
            swept.push(id);
        }
        let mut stopped = Vec::new();
        for id in swept {
            let state = {
                let Some(mut entry) = self.states.get_mut(&id) else {
                    continue;
                };
                // Re-check under the write lock — a hook/spawn may have raced us.
                if entry.mode == SessionMode::Stopped || now - entry.updated_at < max_idle {
                    continue;
                }
                entry.mode = SessionMode::Stopped;
                entry.clear_pending();
                entry.background_tasks = 0;
                crate::session::background_tasks::end_all(
                    &mut entry.background_task_list,
                    now_millis(),
                );
                entry.updated_at = OffsetDateTime::now_utc();
                entry.clone()
            };
            tracing::info!(session = %id, "sweeping ghost session (no plumbing, stale) to Stopped");
            self.wake_held_asks(&id, &state);
            let _ = self.update_tx.send(SessionUpdate {
                session_id: id.clone(),
                event: "SessionEnd".to_string(),
                state,
            });
            stopped.push(id);
        }
        stopped
    }

    /// Drop a previously-registered spawn that has not yet bound to a claude
    /// hook session. Used when /sessions/spawn fails after partial setup or
    /// the child exits before SessionStart fires.
    pub fn drop_pending_spawn(&self, session_id: &str, generation: u64) {
        if !self.owns_generation(session_id, generation) {
            tracing::debug!(
                session = %session_id,
                generation,
                "skipping drop from a superseded generation"
            );
            return;
        }
        // A closed byte stream makes viewers inspect canonical state. Publish
        // that state first; otherwise EOF can race a still-live row forever.
        let removed = self.states.remove(session_id);
        self.release_spawn_plumbing(session_id);
        if let Some((_, mut state)) = removed {
            // A plain shell never sends SessionEnd hooks. Publish authoritative
            // removal after deleting the row so observers re-fetch/reseed rather
            // than retain its original active snapshot forever.
            state.mode = SessionMode::Stopped;
            state.updated_at = OffsetDateTime::now_utc();
            let _ = self.update_tx.send(SessionUpdate {
                session_id: session_id.to_string(),
                event: "SessionRemoved".to_string(),
                state,
            });
        }
        // Drop any hook-id → canonical-id aliases pointing at this session, so the
        // alias map doesn't accrue a permanent entry per spawn across churn.
        self.aliases.retain(|_, canonical| canonical != session_id);
    }

    /// Remove a STOPPED session's in-memory row for a delete from History.
    /// A live session (anything but Stopped) is never forgotten. Publishes
    /// `SessionRemoved`, like `drop_pending_spawn`, so observers reseed instead
    /// of keeping the stopped snapshot.
    pub fn forget_stopped(&self, session_id: &str) -> Forget {
        let removed = self
            .states
            .remove_if(session_id, |_, state| state.mode == SessionMode::Stopped);
        let Some((_, mut state)) = removed else {
            if self.states.contains_key(session_id) {
                return Forget::Live;
            }
            self.engines.forget(session_id);
            return Forget::NotResident;
        };
        self.aliases
            .retain(|alias, canonical| canonical != session_id && alias != session_id);
        self.pending_messages.remove(session_id);
        self.first_messages.remove(session_id);
        self.pty.paste_modes.remove(session_id);
        self.client_input_at.remove(session_id);
        self.input_since.remove(session_id);
        self.flush_epochs.remove(session_id);
        self.pty.term_sizes.remove(session_id);
        self.engines.forget(session_id);
        state.updated_at = OffsetDateTime::now_utc();
        let _ = self.update_tx.send(SessionUpdate {
            session_id: session_id.to_string(),
            event: "SessionRemoved".to_string(),
            state,
        });
        Forget::Removed
    }

    /// Tear down everything a live spawn owns *except* the session's state row.
    ///
    /// This is what a PTY reader hitting EOF should do for a session that was
    /// actually used: the process is gone, so all the live plumbing must go,
    /// but the row is what makes the session resumable and what the desktop's
    /// Recent/History lists read. Removing it (as `drop_pending_spawn` does)
    /// made an agent the user quit vanish from the UI entirely instead of
    /// appearing as a stopped, resumable session.
    ///
    /// Leaves the row marked [`SessionMode::Stopped`], since by definition
    /// nothing is driving it any more — `SessionEnd` usually got there first,
    /// but the two are racing and this must hold either way.
    pub fn release_spawn(&self, session_id: &str, generation: u64) {
        if !self.owns_generation(session_id, generation) {
            tracing::debug!(
                session = %session_id,
                generation,
                "skipping release from a superseded generation"
            );
            return;
        }
        let ended = self.states.get_mut(session_id).and_then(|mut st| {
            if st.mode == SessionMode::Stopped {
                return None;
            }
            let before = std::mem::replace(&mut st.mode, SessionMode::Stopped);
            if !st.turn.cut {
                st.turn.exited("its process ended");
            }
            st.note_rest(before);
            st.updated_at = OffsetDateTime::now_utc();
            Some(st.clone())
        });
        // Closing bytes is the viewer's EOF notification; it must never race
        // an authoritative live state left behind by this same teardown.
        self.release_spawn_plumbing(session_id);
        // No SessionEnd hook said so (it did not arrive, or there are no
        // hooks): the row's end is published, and recorded, from here.
        if let Some(state) = ended {
            let _ = self.update_tx.send(SessionUpdate {
                session_id: session_id.to_string(),
                event: "SessionEnd".to_string(),
                state,
            });
        }
    }

    /// The live-process plumbing shared by both teardown paths. Deliberately
    /// does not touch `states`/`aliases` — that's what distinguishes them.
    pub(super) fn release_spawn_plumbing(&self, session_id: &str) {
        self.pty.release_io(session_id);
        self.pending_messages.remove(session_id);
        self.first_messages.remove(session_id);
        self.input_since.remove(session_id);
        self.flush_epochs.remove(session_id);
        self.client_input_at.remove(session_id);
        self.pty.paste_modes.remove(session_id);
        self.pty.term_sizes.remove(session_id);
    }

    /// Whether a session's row is worth keeping once its process exits:
    /// everything not proven unused ([`SessionState::is_unused`], settled by
    /// [`Self::prove_unused`], which the caller runs first).
    pub fn is_resumable(&self, session_id: &str) -> bool {
        self.states
            .get(session_id)
            .is_some_and(|st| !st.is_unused())
    }

    /// Whether anything shows an agent ran in this terminal: another
    /// provider's row, a recorded use, or a transcript a hook named or
    /// [`Self::prove_unused`] found.
    pub fn agent_seen(&self, session_id: &str) -> bool {
        self.states.get(session_id).is_some_and(|st| {
            !st.provider.is_claude() || st.conversation_recorded() || st.transcript_path.is_some()
        })
    }

    /// Look, off the runtime, for the transcripts of `ids` that nothing on
    /// record says were used, and remember the answer on their rows (see
    /// [`crate::session::evidence`]); a row whose answer changed is published.
    /// Returns the ids proven unused now.
    ///
    /// `closing` is a terminal agent whose process is gone but whose row its
    /// teardown has yet to stop; a transcript found for one is recorded on
    /// its row, since without hooks nothing else would.
    async fn settle_use(&self, ids: Vec<String>, closing: bool) -> Vec<String> {
        use crate::session::evidence::{look, Trace};
        let open = |state: &SessionState| {
            state.provider.is_claude()
                && !state.conversation_recorded()
                && (closing || state.mode == SessionMode::Stopped)
        };
        let asked: Vec<(SessionState, u64)> = ids
            .iter()
            .filter_map(|id| self.native_get(id))
            .filter(|state| open(state))
            .map(|state| {
                let generation = self.spawn_generation(&state.session_id);
                (state, generation)
            })
            .collect();
        if asked.is_empty() {
            return Vec::new();
        }
        let states: Vec<SessionState> = asked.iter().map(|(state, _)| state.clone()).collect();
        let Ok(traces) = tokio::task::spawn_blocking(move || look(&states)).await else {
            return Vec::new();
        };
        let mut unused = Vec::new();
        for ((asked, generation), trace) in asked.into_iter().zip(traces) {
            let id = asked.session_id;
            // A new life started meanwhile: the answer is about the last one.
            // (Read before the row is locked: generation locks come first.)
            if self.spawn_generation(&id) != generation {
                continue;
            }
            let changed = {
                let Some(mut entry) = self.states.get_mut(&id).filter(|entry| open(entry)) else {
                    continue;
                };
                let hidden = entry.is_empty_stopped();
                entry.never_written = trace == Trace::Absent;
                entry.looked_at = Some(std::time::Instant::now());
                if let Trace::Found(path) = &trace {
                    entry.conversation_on_record = true;
                    if closing && entry.transcript_path.is_none() {
                        entry.transcript_path = Some(path.to_string_lossy().into_owned());
                    }
                }
                if entry.never_written {
                    unused.push(id.clone());
                }
                (hidden != entry.is_empty_stopped()).then(|| entry.clone())
            };
            if let Some(state) = changed {
                self.publish_settled(state);
            }
        }
        unused
    }

    fn publish_settled(&self, state: SessionState) {
        let _ = self.update_tx.send(SessionUpdate {
            session_id: state.session_id.clone(),
            event: "Managed".to_string(),
            state,
        });
    }

    /// Settle whether one stopped session was ever used, looking anew.
    pub async fn settle_stopped(&self, session_id: &str) {
        self.settle_use(vec![session_id.to_owned()], false).await;
    }

    /// Settle, in one look, every stopped row no recent look answered: all
    /// the restored ones at boot, and later what a timeout or a lag left, or
    /// an answer older than [`crate::session::evidence::LOOK_AGAIN`].
    pub async fn settle_restored(&self) {
        let ids = self
            .states
            .iter()
            .filter(|state| {
                state.mode == SessionMode::Stopped
                    && state
                        .looked_at
                        .is_none_or(|at| at.elapsed() >= crate::session::evidence::LOOK_AGAIN)
            })
            .map(|state| state.key().clone())
            .collect();
        self.settle_use(ids, false).await;
    }

    /// Whether a terminal agent whose process just exited was never used.
    pub async fn prove_unused(&self, session_id: &str) -> bool {
        !self
            .settle_use(vec![session_id.to_owned()], true)
            .await
            .is_empty()
    }

    /// History holds a copy of this session's transcript: it was used. A row
    /// that said otherwise takes it back.
    pub(crate) fn note_conversation_on_record(&self, session_id: &str) {
        let withdrawn = self.states.get_mut(session_id).and_then(|mut entry| {
            let hidden = entry.is_empty_stopped();
            entry.conversation_on_record = true;
            entry.never_written = false;
            hidden.then(|| entry.clone())
        });
        if let Some(state) = withdrawn {
            self.publish_settled(state);
        }
    }

    /// Bring a row's use up to at least `used`, never down, so telling it the
    /// same thing twice (a replayed journal, a restored row) counts once.
    /// Published coalesced, like provider status: tool calls come in bursts.
    pub fn raise_use(&self, session_id: &str, used: &crate::session::evidence::SessionUse) {
        {
            let Some(mut entry) = self.states.get_mut(session_id) else {
                return;
            };
            let first = entry.first_prompt.is_none() && used.first_prompt.is_some();
            if used.prompts <= entry.user_prompts && used.tool_calls <= entry.tool_calls && !first {
                return;
            }
            entry.user_prompts = entry.user_prompts.max(used.prompts);
            entry.tool_calls = entry.tool_calls.max(used.tool_calls);
            if first {
                entry.first_prompt.clone_from(&used.first_prompt);
            }
            entry.never_written = false;
        }
        self.publish_soon(session_id);
    }

    /// [`Self::raise_use`] by what the session's chat was counted to hold.
    /// Claude's driver and hooks count for themselves. `false` when there is no
    /// such row.
    pub fn counted_in_chat(
        &self,
        session_id: &str,
        used: &crate::session::evidence::SessionUse,
    ) -> bool {
        let provider = self
            .states
            .get(session_id)
            .map(|state| state.provider.clone());
        if provider
            .as_ref()
            .is_some_and(|provider| !provider.is_claude())
        {
            self.raise_use(session_id, used);
        }
        provider.is_some()
    }

    /// The CLI of this life of `session_id` exited before it wrote anything
    /// of a new conversation, and why. Said with the row's stop, which the
    /// caller publishes next.
    pub(crate) fn note_start_failed(&self, session_id: &str, generation: u64, why: String) {
        self.with_generation(session_id, generation, || {
            if let Some(mut entry) = self.states.get_mut(session_id) {
                entry.provider_status.start_failed = Some(why);
                entry.never_written = true;
                entry.looked_at = Some(std::time::Instant::now());
            }
        });
    }

    /// Somebody asked for the running turn to stop, or for the session to
    /// end. How the turn ends next is that, whatever the provider calls it.
    pub fn note_stop_asked(&self, session_id: &str) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            if crate::session::checkpoints::is_working(entry.mode) {
                entry.turn.stopped = true;
            }
        }
    }

    /// The agent's last message, as the turn ends.
    pub(crate) fn note_reply(&self, session_id: &str, reply: Option<String>) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.turn.reply = reply;
        }
    }

    /// The session's agent outlived the engine that recorded its turn as cut
    /// off: it was not. Its own state is read again next.
    pub(crate) fn note_found_running(&self, session_id: &str) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            if entry.is_interrupted() {
                entry.last_turn = None;
                entry.turn_continues = true;
            }
        }
    }

    /// Workspacer is taking the session's process down for reasons of its
    /// own: a turn that ends with it was cut off, not stopped by anybody.
    pub(crate) fn note_cut(&self, session_id: &str) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.turn.cut = true;
        }
    }

    /// The provider's word on the running turn: an error that will be its
    /// end unless more output follows it (`None`).
    pub(crate) fn note_turn_fault(&self, session_id: &str, fault: Option<&str>) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.turn.fault = fault.map(str::to_owned);
        }
    }

    pub(crate) fn turn_fault(&self, session_id: &str) -> Option<String> {
        self.states.get(session_id)?.turn.fault.clone()
    }

    /// The tool call the running turn was refused and has not got past, or
    /// `None` once it has.
    pub(crate) fn note_turn_blocked(&self, session_id: &str, blocked: Option<String>) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.turn.blocked = blocked;
        }
    }

    /// How the provider of this life ended, when Workspacer did not stop it.
    /// Said with the row's stop, which the caller publishes next.
    pub(crate) fn note_exit(&self, session_id: &str, generation: u64, how: String) {
        self.with_generation(session_id, generation, || {
            if let Some(mut entry) = self.states.get_mut(session_id) {
                entry.provider_status.exit_reason = Some(how);
            }
        });
    }

    /// Whether `session_id` stopped as its start failed: it has no
    /// conversation, so the next launch of it begins one.
    pub fn start_failed(&self, session_id: &str) -> bool {
        self.states.get(session_id).is_some_and(|state| {
            state.is_empty_stopped() && state.provider_status.start_failed.is_some()
        })
    }

    /// How much this row was used so far.
    pub fn session_use(&self, session_id: &str) -> crate::session::evidence::SessionUse {
        self.states
            .get(session_id)
            .map(|state| crate::session::evidence::SessionUse {
                prompts: state.user_prompts,
                tool_calls: state.tool_calls,
                first_prompt: state.first_prompt.clone(),
            })
            .unwrap_or_default()
    }

    /// A row built from the history shows again what it used and its plan.
    pub fn restore_shown(&self, session_id: &str, shown: crate::store::history::Shown) {
        if let Some(mut entry) = self.states.get_mut(session_id) {
            entry.status_line = shown.used.map(StatusLine::from);
            entry.plan = shown.plan;
        }
    }

    /// What the session used up to now, for a new life that counts on.
    pub fn used(&self, db: &crate::store::Db, session_id: &str) -> Used {
        let here = self
            .states
            .get(session_id)
            .and_then(|state| state.status_line.as_ref().map(Used::from));
        here.or_else(|| db.shown(session_id).ok()?.used)
            .unwrap_or_default()
    }

    /// A row made anew for a session whose old one was evicted from memory
    /// continues the counts its history kept.
    pub fn restore_use(&self, db: &crate::store::Db, session_id: &str) {
        let known = self
            .states
            .get(session_id)
            .is_none_or(|state| state.conversation_recorded());
        if known {
            return;
        }
        let Ok(Some(row)) = db.history_row(session_id) else {
            return;
        };
        if row.first_prompt.is_some() || row.copy.is_some() {
            self.note_conversation_on_record(session_id);
        }
        if let Some(mut entry) = self.states.get_mut(session_id) {
            if entry.transcript_path.is_none() && !row.earlier_transcripts.is_empty() {
                entry.transcript_path = row.transcript_path;
                entry.earlier_transcripts = row.earlier_transcripts;
                entry.may_be_anothers = row.may_be_anothers;
            }
        }
        self.raise_use(
            session_id,
            &crate::session::evidence::SessionUse {
                prompts: row.user_prompts,
                tool_calls: row.tool_calls,
                first_prompt: None,
            },
        );
    }
}

/// A session's past is being replayed; see [`SessionStore::replaying`].
pub(crate) struct Replay {
    store: SessionStore,
    session_id: String,
    recorded: Option<TurnEnd>,
}

impl Drop for Replay {
    fn drop(&mut self) {
        let recorded = self.recorded.take();
        self.store.replayed(&self.session_id, recorded);
    }
}

/// A tailer reads its file's past back; see [`SessionStore::reading_back`].
pub(crate) struct ReadBack {
    store: SessionStore,
    session_id: String,
    recorded: Option<TurnEnd>,
}

impl ReadBack {
    /// The entry read next, by its own `timestamp`.
    pub(crate) fn entry(&self, value: &Value) {
        self.happened_at(crate::session::prompt_cache::row_timestamp_ms(value).unwrap_or(0));
    }

    /// What is read next happened `at` (epoch ms).
    pub(crate) fn happened_at(&self, at: i64) {
        if let Some(mut entry) = self.store.states.get_mut(&self.session_id) {
            entry.reading_back = Some(at.max(0));
        }
    }
}

impl Drop for ReadBack {
    fn drop(&mut self) {
        let state = {
            let Some(mut entry) = self.store.states.get_mut(&self.session_id) else {
                return;
            };
            entry.reading_back = None;
            // The file said whether its turn still runs.
            entry.turn_continues = false;
            // The end on record was seen as it happened: it knows a stop from
            // a finish, which the file does not. (Seen a moment after its
            // entry was written, too.) A turn cut off has no such end.
            let known = self
                .recorded
                .take()
                .filter(|turn| turn.outcome != TurnOutcome::Interrupted);
            if let (Some(known), Some(ended)) = (known, &entry.last_turn) {
                if ended.at <= known.at + READ_BACK_SLACK_MS {
                    entry.last_turn = Some(known);
                }
            }
            entry.clone()
        };
        let _ = self.store.update_tx.send(SessionUpdate {
            session_id: self.session_id.clone(),
            event: "Reattach".to_string(),
            state,
        });
    }
}

/// The clocks of an entry and of the engine that saw it may differ this much.
const READ_BACK_SLACK_MS: i64 = 2000;
