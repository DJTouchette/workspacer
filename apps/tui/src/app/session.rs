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
        if let Some(reactions) = &delta.reactions {
            fold.set_reactions(reactions);
        }
        if delta.reset {
            // A rebuilt log: what the user scrolled up through is gone, so
            // reads start again from one page.
            self.reset_read_limits(sid.as_str());
        }
        // More was said than these items hold: the frame does not say how far
        // back the chat goes, a read's `first_seq` does.
        let partial = delta.reset && delta.seq > delta.items.len() as u64;
        if !sequenced || partial {
            // At most one resync in flight per session — see `resyncing`.
            if self.begin_resync(sid.as_str()) {
                self.load_transcript(sid.to_string());
            }
            if !sequenced {
                return;
            }
        }
        if self.chat_session_id().as_deref() == Some(sid.as_str()) {
            self.retire_echo();
            // Deliberately no invalidate: the render memo keys on the fold's
            // commit counter, so a committed change rebuilds and a streamed
            // token does not.
        }
    }

    /// One event of a conversation this TUI follows on the hub: more items,
    /// or the hub saying from where on it sends them. What was read before
    /// that may lack some, so it is read again unless it stands just there.
    pub(in crate::app) fn apply_bus_conversation(&mut self, sid: &str, data: serde_json::Value) {
        if data["ready"] != true {
            if let Ok(delta) = serde_json::from_value(data) {
                self.apply_conv_delta(delta);
            }
            return;
        }
        let current = self.folds.get(sid).is_some_and(|fold| {
            data["epoch"]
                .as_u64()
                .is_some_and(|epoch| fold.is_at(data["seq"].as_u64(), epoch))
        });
        if !current && self.begin_resync(sid) {
            self.load_transcript(sid.to_string());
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
            .find(|t| t.role == crate::types::Role::User && t.from.is_none())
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

    /// The reactions on a message of the open chat, for the line under it (see
    /// [`crate::types::ConvFold::reactions_on`]).
    pub fn reactions_on(&self, part: Option<(usize, usize)>, agent: &str) -> String {
        self.chat_session_id()
            .and_then(|sid| self.folds.get(sid.as_str()))
            .map(|f| f.reactions_on(part, agent))
            .unwrap_or_default()
    }

    /// The items drawn behind that text until it is committed.
    pub fn held_items(&self) -> &[crate::types::ItemLine] {
        self.chat_session_id()
            .and_then(|sid| self.folds.get(sid.as_str()))
            .map(|f| f.held_items())
            .unwrap_or(&[])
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
    /// the live list), or one whose transport nothing recorded, that's also the
    /// best guess available.
    pub(in crate::app) fn respawn_transport(&self, sid: &str) -> crate::config::Transport {
        match self.all_agents.iter().find(|a| a.session_id == sid) {
            Some(a) if a.transport_assumed => self.transport,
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
            worktree: false,
        }
    }

    /// True for headless stream-transport sessions — no PTY to warm or attach.
    pub fn is_stream_session(&self, sid: &str) -> bool {
        self.all_agents
            .iter()
            .find(|a| a.session_id == sid)
            .is_some_and(|a| a.is_stream())
    }

    /// A session whose agent has ended: it has no terminal, only its chat.
    pub fn is_stopped_session(&self, sid: &str) -> bool {
        self.all_agents
            .iter()
            .find(|a| a.session_id == sid)
            .is_some_and(|a| a.is_stopped())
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
        if self.is_launch_row(&session_id) {
            return;
        }
        if let Some(hub) = self.hub_of(&session_id) {
            let Some(bus) = self.bus.clone() else { return };
            let tx = self.tx.clone();
            tokio::spawn(crate::federation::fetch_remote_conversation(
                bus, hub, session_id, limit, tx,
            ));
            return;
        }
        // What comes after this read. The hub sends a conversation only to who
        // asks for it; without a hub the engine's feed has them all.
        let bus = self.bus.as_ref();
        if let Some(bus) = bus.filter(|_| subagent(&session_id).is_none()) {
            let _ = bus.subscribe(vec![format!(
                "{}{session_id}",
                events::SESSIONS_CONVERSATION_PREFIX
            )]);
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
    ///
    /// Returns a message held for the launch, for the caller to send (after
    /// any first message of its own, see [`AppMsg::Spawned`]).
    #[must_use]
    pub(in crate::app) fn launch_confirmed(
        &mut self,
        proposed: &str,
        actual: SessionId,
    ) -> Option<String> {
        if !self.launching.remove(proposed) {
            return None;
        }
        self.launches.remove(proposed);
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
            // Never over text the real id already holds: appended to it.
            if let Some(draft) = self.drafts.remove(proposed) {
                self.add_draft(actual.as_str(), draft);
            }
            if self.composer_for.as_deref() == Some(proposed) {
                self.composer_for = Some(actual.to_string());
                if let Some(there) = self.drafts.remove(actual.as_str()) {
                    self.input.prepend(&ahead_of(there, &self.input));
                }
            }
            if let Some(first) = self.unconfirmed_first.remove(proposed) {
                self.unconfirmed_first.insert(actual.to_string(), first);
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
        held
    }

    /// A launch shown under `proposed` was refused, or not answered in time.
    ///
    /// Nothing opens over what the user is doing. The launch's row stays in
    /// the list, marked "launch failed" ("may still start" for a timeout),
    /// its chat shows why, and everything meant for it waits in that chat's
    /// composer: its first message (unless that rode the request and may
    /// have been delivered: then it is shown as such, and never put where
    /// Enter would send it again), a message held for it, and what was
    /// typed. A user typing into it stays in insert mode, so the rest of
    /// what they type lands there too. Relaunching (`S`) and dismissing
    /// (`X`) its row are explicit.
    ///
    /// An unknown outcome is no refusal: the row is adopted should the agent
    /// turn up under its proposed id (see [`App::resolve_late_launches`]).
    pub(in crate::app) fn launch_refused(&mut self, proposed: &str, error: &str, timed_out: bool) {
        if !self.launching.remove(proposed) {
            return;
        }
        let Some(launch) = self.launches.get_mut(proposed) else {
            return;
        };
        // A chord half-typed before the failure must not complete into
        // something the user did not mean after it.
        self.pending_keys.clear();
        self.count = None;
        let maybe_sent = timed_out && launch.prompt_rides;
        let prompt = launch.form.initial_prompt.take();
        let (to_composer, prompt_maybe_sent) = if maybe_sent {
            (None, prompt)
        } else {
            (prompt, None)
        };
        launch.failure = Some(LaunchFailure {
            reason: error.to_string(),
            timed_out,
            at: Instant::now(),
            given_up: false,
            first_may_have_arrived: prompt_maybe_sent
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            prompt_maybe_sent,
        });
        let cwd = launch.cwd.clone();
        let held = self.launch_held.remove(proposed);
        let shown = self.open_agent_id() == Some(proposed);
        if shown && held.is_some() {
            // The held message's echo: it is back in the composer instead.
            self.pending_echo = None;
            self.invalidate_transcript_cache();
        }
        let text: Vec<String> = [to_composer, held]
            .into_iter()
            .flatten()
            .filter(|part| !part.trim().is_empty())
            .collect();
        if !text.is_empty() {
            self.hand_back(proposed, text.join("\n\n"));
        }
        if shown {
            // The reason and the composer are in the transcript view; a
            // terminal launch has no terminal to show.
            self.chat_mode = ChatMode::Transcript;
            self.invalidate_transcript_cache();
        }
        self.fold_fleet();
        if timed_out {
            self.set_toast(format!(
                "Launch in {cwd} not confirmed ({error}): it may still start, and its row waits for it"
            ));
            // The roster may already name it, or will soon: read it now.
            self.resolve_late_launches();
            self.refresh();
        } else {
            self.set_toast(format!(
                "Launch in {cwd} failed: {error} — its text is kept in its chat; S relaunches, X dismisses"
            ));
        }
    }

    /// A launch started without its worktree and was stopped again: its row
    /// stays that of a failed launch, whatever the roster lists under its id.
    pub(in crate::app) fn disown(&mut self, proposed: &str) {
        let id = SessionId::from(proposed);
        // Listed already, it had taken the launch's row over.
        if let Some(at) = self.local_agents.iter().position(|a| a.session_id == id) {
            let mut row = self.local_agents.remove(at);
            if !self.starting.iter().any(|a| a.session_id == id) {
                row.starting = true;
                row.mode = crate::types::SessionMode::Unknown;
                self.starting.push(row);
            }
        }
        self.disowned.insert(id);
    }

    /// Match failed launches against the local roster by their proposed id
    /// only: such a launch did start, and its row, chat, composer and tile
    /// become the agent's. Nothing else is taken for it (an agent another
    /// client started in the same place looks just the same). A timeout that
    /// stays unmatched past [`LAUNCH_SETTLE`] reads "not confirmed": it may
    /// have started under an id the hub minted, and the user is told to
    /// check the list before launching again.
    pub(in crate::app) fn resolve_late_launches(&mut self) {
        let listed: Vec<String> = self
            .launches
            .iter()
            .filter(|(id, l)| {
                l.failure.is_some()
                    && self
                        .local_agents
                        .iter()
                        .any(|a| a.session_id == id.as_str())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for proposed in listed {
            self.adopt_late(&proposed);
        }
        let mut changed = false;
        for launch in self.launches.values_mut() {
            if let Some(failure) = launch.failure.as_mut() {
                if failure.timed_out && !failure.given_up && failure.at.elapsed() >= LAUNCH_SETTLE {
                    failure.given_up = true;
                    changed = true;
                }
            }
        }
        if changed {
            self.fold_fleet();
        }
    }

    /// A failed launch turned out to have started under its proposed id: it
    /// is confirmed as if it had been answered (see [`App::launch_confirmed`]).
    /// A relaunch form open for it stays open (keys typed into it must not
    /// turn into commands) and says so; submitting it sends nothing. A first
    /// message that may have gone with the launch stays visible in its chat,
    /// one key from the composer (see [`App::unconfirmed_first`]).
    fn adopt_late(&mut self, proposed: &str) {
        let Some(launch) = self.launches.get(proposed).cloned() else {
            return;
        };
        let failure = launch.failure.clone().expect("only failed launches");
        let actual = SessionId::from(proposed);
        if !launch.provider.is_claude() {
            self.managed_providers
                .insert(actual.clone(), launch.provider.clone());
        }
        let relaunch_form = self
            .spawn_form
            .as_mut()
            .filter(|form| form.relaunch_of.as_deref() == Some(proposed));
        let relaunching = relaunch_form.is_some();
        if let Some(form) = relaunch_form {
            form.warning = Some(
                "That launch started after all: submitting will not relaunch it (Esc closes this)"
                    .to_string(),
            );
        }
        // Nobody saw the answer that would have said so.
        let folder = |cwd: &str| cwd.trim_end_matches('/').to_string();
        let bare = launch.form.worktree
            && self.local_agents.iter().any(|a| {
                a.session_id == actual
                    && a.cwd
                        .as_ref()
                        .is_some_and(|cwd| folder(cwd.as_str()) == folder(&launch.cwd))
            });
        let bare = if bare {
            " WITHOUT a worktree, in the folder itself"
        } else {
            ""
        };
        self.launching.insert(proposed.to_string());
        // Nothing is held for a failed launch: it went to the composer.
        let _ = self.launch_confirmed(proposed, actual.clone());
        if let Some(first) = failure.prompt_maybe_sent.clone() {
            self.unconfirmed_first.insert(proposed.to_string(), first);
        }
        let first = if failure.prompt_maybe_sent.is_some() {
            " — its first message may have arrived: see its chat (p puts it in the composer)"
        } else if failure.first_may_have_arrived {
            " — its first message may have arrived: check its chat before sending what is in its composer"
        } else if self.has_text_for(actual.as_str()) {
            " — what was meant for it is in its composer, not sent"
        } else {
            ""
        };
        let closed = if relaunching {
            "; its relaunch form will not relaunch it"
        } else {
            ""
        };
        self.set_toast(format!(
            "The launch in {} started after all{bare}{first}{closed}",
            launch.cwd
        ));
    }

    /// `p` in a chat: put a first message that may not have arrived (see
    /// [`App::unconfirmed_first`], or a failed launch's) in its composer,
    /// ahead of what is typed there, for the user to send or not.
    pub(in crate::app) fn use_first_message(&mut self) {
        let Some(sid) = self.open_agent_id().map(str::to_string) else {
            return;
        };
        let text = match self.unconfirmed_first.remove(&sid) {
            Some(text) => Some(text),
            None => self
                .launches
                .get_mut(&sid)
                .and_then(|l| l.failure.as_mut())
                .and_then(|f| f.prompt_maybe_sent.take()),
        };
        match text {
            Some(text) => {
                self.hand_back(&sid, text);
                self.invalidate_transcript_cache();
                self.set_toast(
                    "Its first message, which may have arrived, is in the composer: check the chat before sending",
                );
            }
            None => self.set_toast("no unconfirmed first message here"),
        }
    }

    /// Whether `session_id`'s composer holds anything.
    pub(in crate::app) fn has_text_for(&self, session_id: &str) -> bool {
        if self.composer_for.as_deref() == Some(session_id) {
            !self.input.trim().is_empty()
        } else {
            self.drafts
                .get(session_id)
                .is_some_and(|d| !d.trim().is_empty())
        }
    }

    /// `S` on a failed launch's row: the spawn form, opened now because the
    /// user asked, prefilled with what it was launched from and holding its
    /// text. Submitting it replaces the row; Esc leaves the row as it was.
    /// A launch that timed out may still start, and the form says so.
    pub(in crate::app) fn relaunch(&mut self, proposed: &str) {
        let Some((launch, failure)) = self.failed_launch(proposed) else {
            return;
        };
        let typed = if self.composer_for.as_deref() == Some(proposed) {
            Some(self.input.to_string())
        } else {
            self.drafts.get(proposed).cloned()
        };
        let text: Vec<String> = [failure.prompt_maybe_sent.clone(), typed]
            .into_iter()
            .flatten()
            .filter(|part| !part.trim().is_empty())
            .collect();
        let warning = failure.timed_out.then(|| {
            "The earlier launch may still start: launching again may start a duplicate agent"
                .to_string()
        });
        self.spawn_form = Some(SpawnForm {
            initial_prompt: (!text.is_empty()).then(|| text.join("\n\n")),
            relaunch_of: Some(proposed.to_string()),
            warning,
            completions: Vec::new(),
            ..launch.form.clone()
        });
    }

    /// `X` on a failed launch's row: take it and its text away. With text in
    /// its composer the first press only says so (see [`Armed::Dismiss`]).
    /// Returns false when `sid` is no failed launch.
    pub(in crate::app) fn dismiss_launch(&mut self, sid: &str) -> bool {
        if self.failed_launch(sid).is_none() {
            return false;
        }
        let armed = Armed::Dismiss(sid.to_string());
        let holds = self.has_text_for(sid)
            || self
                .failed_launch(sid)
                .is_some_and(|(_, f)| f.prompt_maybe_sent.is_some());
        if holds && self.armed_before.as_ref() != Some(&armed) {
            self.armed = Some(armed);
            self.set_toast("Its composer holds text: X again dismisses it and drops the text");
            return true;
        }
        self.drop_launch_row(sid);
        self.set_toast("Dismissed the failed launch");
        true
    }

    /// Take a launch's row, chat and composer away.
    pub(in crate::app) fn drop_launch_row(&mut self, sid: &str) {
        self.launches.remove(sid);
        self.launching.remove(sid);
        self.launch_held.remove(sid);
        if self.composer_for.as_deref() == Some(sid) {
            self.input.clear();
            self.composer_for = None;
        }
        if self.open_agent_id() == Some(sid) {
            self.close_chat();
        }
        self.starting.retain(|row| row.session_id.as_str() != sid);
        self.forget_launch_view(sid);
        self.fold_fleet();
    }

    /// Record a launch being asked for (see [`App::launches`]).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn remember_launch(
        &mut self,
        proposed: &str,
        cwd: &str,
        provider: &Provider,
        profile: Option<&Profile>,
        worktree: bool,
        initial_prompt: Option<String>,
        prompt_rides: bool,
    ) {
        let provider_idx = self
            .spawn_provider_choices()
            .iter()
            .position(|p| p == provider)
            .unwrap_or(0);
        let profile_idx = profile
            .and_then(|profile| self.profiles.iter().position(|p| p.name == profile.name))
            .unwrap_or(0);
        self.launches.insert(
            proposed.to_string(),
            Launch {
                form: SpawnForm {
                    cwd: cwd.to_string(),
                    profile_idx,
                    provider_idx,
                    worktree,
                    completions: Vec::new(),
                    initial_prompt,
                    relaunch_of: None,
                    warning: None,
                },
                cwd: cwd.to_string(),
                provider: provider.clone(),
                prompt_rides,
                failure: None,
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
            let typed = self.input.take();
            if !typed.is_empty() {
                self.add_draft(&left, typed);
            }
        }
        let draft = now.as_deref().and_then(|id| self.drafts.remove(id));
        self.input.set(draft.unwrap_or_default());
        self.composer_for = now;
    }

    /// Give `text` (a first message not known to be delivered) back to its
    /// chat's composer, ahead of anything typed there. Returns whether that
    /// chat is the one shown; otherwise it waits as the chat's draft.
    pub(in crate::app) fn hand_back(&mut self, session_id: &str, text: String) -> bool {
        if self.composer_for.as_deref() == Some(session_id) {
            self.input.prepend(&ahead_of(text, &self.input));
            true
        } else {
            let typed = self.drafts.remove(session_id).unwrap_or_default();
            self.drafts
                .insert(session_id.to_string(), ahead_of(text, &typed) + &typed);
            false
        }
    }

    /// Add `text` to `session_id`'s draft, after any already there: one
    /// session's text is never put over another's.
    pub(in crate::app) fn add_draft(&mut self, session_id: &str, text: String) {
        let held = self.drafts.remove(session_id).unwrap_or_default();
        self.drafts
            .insert(session_id.to_string(), join_text(held, text));
    }

    /// Back to one page for `session_id`'s reads: its chat was closed or its
    /// log rebuilt. Limits only grow while the chat is read, so without this
    /// one deep scroll would make every later read of it as large.
    pub(in crate::app) fn reset_read_limits(&mut self, session_id: &str) {
        self.conv_limits.remove(session_id);
        self.read_limits.remove(session_id);
        self.wide_reads.remove(session_id);
        // A read out for the old log no longer holds the slot: a scroll-up
        // right after the reset asks again rather than doing nothing.
        self.resyncing.remove(session_id);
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
        if self.chat_mode != ChatMode::Transcript || !self.chat_has_older() {
            return;
        }
        if !self.read_back_to(&sid, self.conv_limit(&sid).saturating_mul(2)) {
            self.set_toast("the earliest messages are past what this view reads");
        }
    }

    /// Read the newest `items` of an open chat, more than it holds. False when
    /// the view holds as many as it reads.
    pub(in crate::app) fn read_back_to(&mut self, session_id: &str, items: usize) -> bool {
        let held = self.conv_limit(session_id);
        let limit = items.min(CONVERSATION_LIMIT_MAX);
        if limit <= held {
            return false;
        }
        let sid = session_id.to_owned();
        // One read in flight per session, shared with the gap resync.
        if !self.begin_resync(&sid) {
            return true;
        }
        self.older_loading = Some((sid.clone(), limit));
        self.wide_reads.insert(SessionId::from(sid.as_str()), limit);
        self.load_transcript_with(sid, limit);
        true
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

/// Two pieces of text as one, a blank line between; either may be empty.
pub(in crate::app) fn join_text(first: String, second: String) -> String {
    match (first.is_empty(), second.is_empty()) {
        (true, _) => second,
        (_, true) => first,
        _ => format!("{first}\n\n{second}"),
    }
}

/// `text` as it goes ahead of what is `typed` in a composer: a blank line
/// between, when both hold something.
fn ahead_of(text: String, typed: &str) -> String {
    if text.is_empty() || typed.is_empty() {
        text
    } else {
        text + "\n\n"
    }
}
