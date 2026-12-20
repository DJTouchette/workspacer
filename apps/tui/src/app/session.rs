//! One session's conversation: transcript folds, delta application, the
//! optimistic echo, and which transport it runs on.

use super::*;

impl App {
    /// Apply one delta frame to its session's fold.
    ///
    /// Only sessions we have a fold for are tracked — the feed is global, so
    /// most frames belong to some other agent and are dropped here rather than
    /// growing state for a chat nobody opened. A frame that can't be sequenced
    /// onto what we have (`false` from `apply_delta`) means we missed one, so we
    /// resync from the snapshot endpoint instead of rendering a hole.
    pub(in crate::app) fn apply_conv_delta(&mut self, delta: crate::claudemon::ConvDelta) {
        let sid = delta.session_id;
        let Some(fold) = self.folds.get_mut(sid.as_str()) else {
            return;
        };
        let sequenced = fold.apply_delta(delta.seq, delta.reset, &delta.items);
        fold.note_epoch(delta.reset, delta.epoch);
        if delta.reset {
            // A rebuilt log: what the user scrolled up through is gone, so
            // reads start again from one page.
            self.reset_read_limits(sid.as_str());
        }
        if !sequenced {
            // At most one resync in flight per session — see `resyncing`.
            if self.begin_resync(sid.as_str()) {
                self.load_transcript(sid.into_string());
            }
            return;
        }
        if self.chat_session_id().as_deref() == Some(sid.as_str()) {
            self.retire_echo();
            // Deliberately no invalidate: the render memo keys on the fold's
            // commit counter, so a committed change rebuilds and a streamed
            // token does not.
        }
    }

    /// Drop the optimistic send echo once the real conversation carries it, so
    /// the message isn't shown twice for a beat.
    pub(in crate::app) fn retire_echo(&mut self) {
        let Some(echo) = self.pending_echo.as_deref() else {
            return;
        };
        let landed = self
            .turns()
            .iter()
            .rev()
            .find(|t| t.role == crate::types::Role::User)
            .is_some_and(|t| {
                t.parts
                    .iter()
                    .any(|p| matches!(p, crate::types::Part::Text(s) if s == echo))
            });
        if landed {
            self.pending_echo = None;
        }
    }

    /// The folded turns of the open chat, or empty when there is no chat.
    pub fn turns(&self) -> &[Turn] {
        self.chat_session_id()
            .and_then(|sid| self.folds.get(sid.as_str()))
            .map(|f| f.turns())
            .unwrap_or(&[])
    }

    /// Structural-change counter for the open chat's committed turns. The
    /// transcript render memo keys off this, so a streamed token (which only
    /// moves `pending_text`) doesn't invalidate the wrapped render of the whole
    /// conversation. Distinct from a session switch, which changes which fold
    /// answers here — hence the session id in the cache key too.
    pub fn commits(&self) -> u64 {
        self.chat_session_id()
            .and_then(|sid| self.folds.get(sid.as_str()))
            .map(|f| f.commits())
            .unwrap_or(0)
    }

    /// The open chat's uncommitted assistant text — the live tail of a message
    /// still streaming in. Rendered after the committed turns.
    pub fn pending_text(&self) -> Option<&str> {
        self.chat_session_id()
            .and_then(|sid| self.folds.get(sid.as_str()))
            .and_then(|f| f.pending_text())
    }

    /// A session's current plan, if it has published one. Rides the conversation
    /// stream as last-write-wins session state, so it's whatever the fold last
    /// saw — no separate fetch.
    pub fn plan_for(&self, sid: &str) -> Option<&crate::types::Plan> {
        self.folds.get(sid).and_then(|f| f.plan())
    }

    /// Adopt a full snapshot into a session's fold (open, or a delta gap).
    pub(in crate::app) fn adopt_snapshot(&mut self, sid: &str, snapshot: &serde_json::Value) {
        let stream = self.transport_for(sid).is_stream();
        self.folds
            .entry(SessionId::from(sid))
            .or_insert_with(|| crate::types::ConvFold::new(stream))
            .adopt_snapshot(snapshot);
    }

    /// Seed a session's fold from a wire snapshot. Test-only: the app itself
    /// only ever gets one from the daemon, but a renderer test needs a transcript
    /// without standing up an HTTP server for it.
    #[cfg(test)]
    pub fn seed_fold(&mut self, sid: &str, snapshot: &serde_json::Value) {
        self.adopt_snapshot(sid, snapshot);
    }

    /// A session's wire transport (`"pty"`/`"stream"`), defaulting to PTY for
    /// sessions not (yet) in the live list.
    pub(in crate::app) fn transport_for(&self, sid: &str) -> crate::types::Transport {
        self.all_agents
            .iter()
            .find(|a| a.session_id == sid)
            .map(|a| a.transport.clone())
            .unwrap_or_default()
    }

    /// Which transport to respawn an EXISTING session on.
    ///
    /// Its own, whenever we know it. A conversation resumes fine on either
    /// transport, but flipping one under the user is a behaviour change, not a
    /// detail: a PTY session would lose the terminal view it had, and a stream
    /// session would be handed a terminal that doesn't exist. The configured
    /// transport decides *fresh* spawns only — for a row we've never seen (not in
    /// the live list) that's also the best guess available.
    pub(in crate::app) fn respawn_transport(&self, sid: &str) -> crate::config::Transport {
        match self.all_agents.iter().find(|a| a.session_id == sid) {
            Some(a) if a.is_stream() => crate::config::Transport::Stream,
            Some(_) => crate::config::Transport::Pty,
            None => self.transport,
        }
    }

    /// A driver pinned to a specific spawn transport (see `respawn_transport`).
    /// Spawns are local-only, so this never hub-qualifies.
    pub(in crate::app) fn driver_on(
        &self,
        transport: crate::config::Transport,
    ) -> crate::bus::Driver {
        crate::bus::Driver {
            claudemon: self.claudemon.clone(),
            bus: self.bus.clone(),
            transport,
            hub: None,
        }
    }

    /// True for headless stream-transport sessions — no PTY to warm or attach.
    pub fn is_stream_session(&self, sid: &str) -> bool {
        self.all_agents
            .iter()
            .find(|a| a.session_id == sid)
            .is_some_and(|a| a.is_stream())
    }

    /// Pull a full snapshot for a session's fold. Needed on open and after a
    /// delta gap; the delta feed covers everything in between. A remote
    /// session's conversation comes over its federation link
    /// (`hub:<peer>/sessions.conversation` — same `{items, seq}` shape the
    /// fold adopts); local ones keep the claudemon path untouched.
    pub(in crate::app) fn load_transcript(&self, session_id: String) {
        let limit = self.conv_limit(&session_id);
        self.load_transcript_with(session_id, limit);
    }

    /// [`App::load_transcript`] with an explicit item limit.
    fn load_transcript_with(&self, session_id: String, limit: usize) {
        // A launch still being answered: the daemon may not know the id, or
        // may confirm it under another. Read once it is confirmed.
        if self.launching.contains(session_id.as_str()) {
            return;
        }
        if let Some(hub) = self.hub_of(&session_id) {
            let Some(bus) = self.bus.clone() else { return };
            let tx = self.tx.clone();
            tokio::spawn(crate::federation::fetch_remote_conversation(
                bus, hub, session_id, tx,
            ));
            return;
        }
        let cm = self.claudemon.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move { fetch_transcript(&cm, &tx, session_id, limit).await });
    }

    /// Show a launch before the daemon answers it: a Starting row under an id
    /// minted here, focused like any agent. Returns the id to propose.
    ///
    /// The row is this client's alone until the launch is confirmed
    /// ([`App::launch_confirmed`]) or refused ([`App::launch_refused`]).
    pub(in crate::app) fn show_starting(
        &mut self,
        cwd: &str,
        provider: &Provider,
        stream: bool,
    ) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let row = serde_json::json!({
            "session_id": id,
            "cwd": cwd,
            "provider": provider.as_str(),
            "transport": if stream { "stream" } else { "pty" },
            "mode": "unknown",
            "starting": true,
        });
        if let Ok(row) = serde_json::from_value::<Agent>(row) {
            self.starting.push(row);
            self.launching.insert(id.clone());
            self.fold_fleet();
            self.tiles = vec![id.clone()];
            self.tile_focus = 0;
            self.focus_agent(id.clone());
        }
        id
    }

    /// The daemon accepted a launch shown under `proposed`, as `actual`.
    pub(in crate::app) fn launch_confirmed(&mut self, proposed: &str, actual: SessionId) {
        if !self.launching.remove(proposed) {
            return;
        }
        self.launch_forms.remove(proposed);
        let shown = self.open_agent_id() == Some(proposed);
        let held = self.launch_held.remove(proposed);
        if actual.as_str() != proposed {
            // The hub minted its own id: everything moves to the real one —
            // its row, its tile in a split (focused or not), and what was
            // typed into its composer.
            for row in &mut self.starting {
                if row.session_id.as_str() == proposed {
                    row.session_id = actual.clone();
                }
            }
            for tile in &mut self.tiles {
                if tile == proposed {
                    *tile = actual.to_string();
                }
            }
            if let Some(draft) = self.drafts.remove(proposed) {
                self.drafts.insert(actual.to_string(), draft);
            }
            if self.composer_for.as_deref() == Some(proposed) {
                self.composer_for = Some(actual.to_string());
            }
            self.forget_launch_view(proposed);
        }
        self.fold_fleet();
        if shown {
            // The user may be mid-word in this chat: the confirmation moves or
            // warms it without leaving insert mode or the terminal, scrolling
            // or dropping the echo of a held message.
            let kept = (
                self.insert_mode,
                self.term_attached,
                self.chat_scroll,
                self.chat_follow,
                self.pending_echo.take(),
            );
            if actual.as_str() != proposed {
                self.focus_agent_inner(actual.to_string(), false);
            } else {
                // Now that the session exists: warm its terminal, or read its
                // transcript, as opening it would have.
                self.enter_active_tab();
            }
            (
                self.insert_mode,
                self.term_attached,
                self.chat_scroll,
                self.chat_follow,
                self.pending_echo,
            ) = kept;
        }
        if let Some(text) = held {
            self.send_chat(actual, text);
        }
    }

    /// A launch shown under `proposed` was refused, or not answered in time:
    /// its row goes, and nothing the user meant for it is lost. Its form comes
    /// back holding its prompt and anything typed or held for its chat,
    /// marked as a recovery. A user looking at the launch gets the form at
    /// once, in a state where typing neither edits, relaunches nor closes it
    /// until they acknowledge the failure, so the rest of a message on its
    /// way cannot run as commands in the list underneath. Otherwise (or when
    /// another form is open) it waits for the next "new agent".
    ///
    /// A timeout is no refusal: the daemon may have started the agent. If it
    /// already lists the proposed id, nothing comes back but the text, into
    /// that chat; a form that does come back relaunches only on Ctrl-R, and
    /// is put away should the agent turn up later (see
    /// [`App::settle_recovered_launches`]).
    pub(in crate::app) fn launch_refused(&mut self, proposed: &str, error: &str, timed_out: bool) {
        if !self.launching.remove(proposed) {
            return;
        }
        let up = timed_out
            && self
                .local_agents
                .iter()
                .any(|agent| agent.session_id.as_str() == proposed);
        if up {
            // Answered late after all: the row is the daemon's now.
            self.launch_confirmed_late(proposed);
            return;
        }
        self.starting
            .retain(|row| row.session_id.as_str() != proposed);
        let shown = self.open_agent_id() == Some(proposed);
        let typed = if self.composer_for.as_deref() == Some(proposed) {
            std::mem::take(&mut self.input)
        } else {
            String::new()
        };
        let parts = [
            self.launch_forms
                .get(proposed)
                .and_then(|form| form.initial_prompt.clone()),
            self.launch_held.remove(proposed),
            self.drafts.remove(proposed),
            Some(typed),
        ];
        let kept: Vec<String> = parts
            .into_iter()
            .flatten()
            .filter(|part| !part.trim().is_empty())
            .collect();
        let prompt = (!kept.is_empty()).then(|| kept.join("\n\n"));
        let form = self.launch_forms.remove(proposed).map(|form| SpawnForm {
            initial_prompt: prompt.clone(),
            completions: Vec::new(),
            failed: Some(error.to_string()),
            recovered: Some(Recovered {
                proposed: proposed.to_string(),
                reason: error.to_string(),
                timed_out,
            }),
            ..form
        });
        if shown {
            self.close_chat();
        }
        self.forget_launch_view(proposed);
        self.fold_fleet();
        if timed_out {
            // The roster may name it any moment: read it now.
            let cm = self.claudemon.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move { tasks::fetch_agents(&cm, &tx).await });
        }
        let what = if timed_out {
            format!("Launch not confirmed: {error} — it may still start")
        } else {
            format!("Spawn failed: {error}")
        };
        let Some(form) = form else {
            self.set_toast(what);
            return;
        };
        if shown && self.spawn_form.is_none() {
            self.spawn_form = Some(form);
            self.set_toast(what);
        } else if form.initial_prompt.is_some() || shown {
            // Another form is open (the user is filling it in for another
            // agent), or the user is elsewhere: it waits its turn.
            self.park_recovered(form);
            self.set_toast(format!("{what} — its form is kept for the next new agent"));
        } else {
            // Nothing typed or prompted for it: nothing to give back.
            self.set_toast(what);
        }
    }

    /// Put a recovered form away for the next new agent, oldest first. Past
    /// [`RETRY_LAUNCHES_KEPT`] the oldest is dropped, and the user is told.
    pub(in crate::app) fn park_recovered(&mut self, form: SpawnForm) {
        self.retry_launch.push_back(SpawnForm {
            failed: None,
            completions: Vec::new(),
            ..form
        });
        if self.retry_launch.len() > RETRY_LAUNCHES_KEPT {
            if let Some(dropped) = self.retry_launch.pop_front() {
                self.set_toast(format!(
                    "Too many recovered launches: dropped the oldest, in {}",
                    dropped.cwd
                ));
            }
        }
    }

    /// A launch that timed out turned out to have started: the daemon lists
    /// its id. Whatever was typed or held for it goes to its chat's
    /// composer, and its Starting row gives way to the daemon's.
    fn launch_confirmed_late(&mut self, proposed: &str) {
        self.launch_forms.remove(proposed);
        if let Some(held) = self.launch_held.remove(proposed) {
            self.hand_back(proposed, held);
        }
        self.starting
            .retain(|row| row.session_id.as_str() != proposed);
        self.fold_fleet();
        self.set_toast("The launch was slow to answer, but the agent is up");
    }

    /// The roster now lists `live`: a recovered form of a launch that timed
    /// out and whose agent turned up after all is no recovery. Its text goes
    /// to that agent's composer, and the form is put away (closed if open),
    /// so it can never relaunch a running agent.
    pub(in crate::app) fn settle_recovered_launches(&mut self, live: &HashSet<SessionId>) {
        let started = |form: &SpawnForm| {
            form.recovered
                .as_ref()
                .is_some_and(|r| r.timed_out && live.contains(r.proposed.as_str()))
        };
        let mut settled: Vec<SpawnForm> = Vec::new();
        if self.spawn_form.as_ref().is_some_and(started) {
            settled.extend(self.spawn_form.take());
        }
        let (gone, waiting): (Vec<_>, Vec<_>) =
            self.retry_launch.drain(..).partition(|form| started(form));
        self.retry_launch = waiting.into();
        settled.extend(gone);
        for form in settled {
            let proposed = form.recovered.map(|r| r.proposed).unwrap_or_default();
            if let Some(text) = form.initial_prompt {
                self.hand_back(&proposed, text);
            }
            self.set_toast("The launch that timed out is up after all; its form was put away");
        }
    }

    /// The form a launch is given back with, should it fail: what it was
    /// launched from.
    pub(in crate::app) fn remember_launch_form(
        &mut self,
        proposed: &str,
        cwd: &str,
        provider: &Provider,
        profile: Option<&Profile>,
        initial_prompt: Option<String>,
    ) {
        let provider_idx = self
            .spawn_provider_choices()
            .iter()
            .position(|p| p == provider)
            .unwrap_or(0);
        let profile_idx = profile
            .and_then(|profile| self.profiles.iter().position(|p| p.name == profile.name))
            .unwrap_or(0);
        self.launch_forms.insert(
            proposed.to_string(),
            SpawnForm {
                cwd: cwd.to_string(),
                profile_idx,
                provider_idx,
                completions: Vec::new(),
                initial_prompt,
                failed: None,
                recovered: None,
            },
        );
    }

    /// Drop what focusing a proposed id left behind: its workspace, fold and
    /// places in the jump history.
    fn forget_launch_view(&mut self, proposed: &str) {
        self.workspaces.remove(proposed);
        self.folds.remove(proposed);
        self.read_limits.remove(proposed);
        self.drafts.remove(proposed);
        if self.composer_for.as_deref() == Some(proposed) {
            self.composer_for = None;
        }
        self.jumplist.retain(|id| id != proposed);
        self.jump_idx = self.jump_idx.min(self.jumplist.len().saturating_sub(1));
        if self.prev_focus.as_deref() == Some(proposed) {
            self.prev_focus = None;
        }
        self.tiles.retain(|id| id != proposed);
    }

    /// Make `input` the composer of the chat now shown: what was typed into
    /// the one left is kept as its draft, and the one shown gets its own
    /// back. Every chat has its own composer, so text never follows the user
    /// into another agent's chat, and leaving a chat loses nothing.
    pub(in crate::app) fn switch_composer(&mut self) {
        let now = self.open_agent_id().map(str::to_string);
        if now == self.composer_for {
            return;
        }
        if let Some(left) = self.composer_for.take() {
            let typed = std::mem::take(&mut self.input);
            if typed.is_empty() {
                self.drafts.remove(&left);
            } else {
                self.drafts.insert(left, typed);
            }
        }
        self.input = now
            .as_deref()
            .and_then(|id| self.drafts.remove(id))
            .unwrap_or_default();
        self.composer_for = now;
    }

    /// Give `text` (a first message not known to be delivered) back to its
    /// chat's composer, ahead of anything typed there. Returns whether that
    /// chat is the one shown; otherwise it waits as the chat's draft.
    pub(in crate::app) fn hand_back(&mut self, session_id: &str, text: String) -> bool {
        let join = |text: String, typed: String| {
            if typed.is_empty() {
                text
            } else {
                format!("{text}\n\n{typed}")
            }
        };
        if self.composer_for.as_deref() == Some(session_id) {
            let typed = std::mem::take(&mut self.input);
            self.input = join(text, typed);
            true
        } else {
            let typed = self.drafts.remove(session_id).unwrap_or_default();
            self.drafts
                .insert(session_id.to_string(), join(text, typed));
            false
        }
    }

    /// Back to one page for `session_id`'s reads: its chat was closed or its
    /// log rebuilt. Limits only grow while the chat is read, so without this
    /// one deep scroll would make every later read of it as large.
    pub(in crate::app) fn reset_read_limits(&mut self, session_id: &str) {
        self.conv_limits.remove(session_id);
        self.read_limits.remove(session_id);
        self.wide_reads.remove(session_id);
        if self
            .older_loading
            .as_ref()
            .is_some_and(|(sid, _)| sid == session_id)
        {
            self.older_loading = None;
        }
    }

    /// How many of a session's newest items its transcript reads ask for:
    /// one page, until the user has scrolled up for more.
    pub(in crate::app) fn conv_limit(&self, session_id: &str) -> usize {
        self.conv_limits
            .get(session_id)
            .copied()
            .unwrap_or(CONVERSATION_PAGE)
    }

    /// Whether the open chat's daemon holds history above what is shown.
    pub fn chat_has_older(&self) -> bool {
        self.chat_session_id()
            .and_then(|sid| self.folds.get(sid.as_str()))
            .is_some_and(|f| f.has_older())
    }

    /// Read the history above the open chat's window: the same read with twice
    /// the limit (up to [`CONVERSATION_LIMIT_MAX`]), so the fold is rebuilt in
    /// order (a tool result attaches to a call that may sit in the older
    /// page). The session's limit is raised only once that read lands; a
    /// failed one says so and leaves it. The view stays on the lines it
    /// showed: the distance from the bottom is restored once the wider
    /// snapshot lands (see `chat_restore`).
    pub(in crate::app) fn load_older(&mut self) {
        let Some(sid) = self.chat_session_id() else {
            return;
        };
        // A peer's conversation arrives whole over its federation link.
        if self.chat_mode != ChatMode::Transcript
            || self.is_remote_session(&sid)
            || !self.chat_has_older()
        {
            return;
        }
        let held = self.conv_limit(&sid);
        let limit = held.saturating_mul(2).min(CONVERSATION_LIMIT_MAX);
        if limit <= held {
            self.set_toast("the earliest messages are past what this view reads");
            return;
        }
        // One read in flight per session, shared with the gap resync.
        if !self.begin_resync(&sid) {
            return;
        }
        self.older_loading = Some((sid.clone(), limit));
        self.wide_reads.insert(SessionId::from(sid.as_str()), limit);
        self.load_transcript_with(sid, limit);
    }

    pub(in crate::app) fn maybe_load_transcript(&self) {
        if self.chat_mode == ChatMode::Transcript {
            if let Some(sid) = self.chat_session_id() {
                self.load_transcript(sid);
            }
        }
    }

    /// Drop the memoized transcript render. Must be called whenever `turns`
    /// or `pending_echo` change; the renderer rebuilds it on the next draw.
    pub(in crate::app) fn invalidate_transcript_cache(&mut self) {
        self.transcript_cache = None;
    }

    // ── inbound messages ──────────────────────────────────────────────────

    /// Fold a live statusLine tick into the per-session map (the renderer reads
    /// it via `derive_stats`).
    pub fn apply_status_line(&mut self, session_id: SessionId, status_line: StatusLine) {
        self.status_lines.insert(session_id, status_line);
    }

    /// The session the active tab shows (its content). May be a shell.
    pub fn chat_session_id(&self) -> Option<String> {
        self.active_tab().map(|t| t.session_id.clone())
    }
}
