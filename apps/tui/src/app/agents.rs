//! The agent list: folding a fresh roster in, the sidebar filter, harpoon
//! resolution, and the naming/selection accessors.

use super::*;

impl App {
    /// Adopt a fresh LOCAL roster and re-fold the fleet.
    pub(in crate::app) fn set_agents(&mut self, mut list: Vec<Agent>) {
        for agent in &mut list {
            self.seed_status_line(agent);
        }
        list.retain(|agent| !self.disowned.contains(&agent.session_id));
        self.local_agents = list;
        // A launch that failed or timed out may be in it after all.
        self.resolve_late_launches();
        self.fold_fleet();
    }

    /// Adopt one row the hub published: the whole row, so nothing is read.
    pub(in crate::app) fn upsert_local(&mut self, mut agent: Agent) {
        if self.disowned.contains(&agent.session_id) {
            return;
        }
        self.seed_status_line(&mut agent);
        let held = self
            .local_agents
            .iter_mut()
            .find(|a| a.session_id == agent.session_id);
        match held {
            Some(held) => {
                agent.parent = agent.parent.or_else(|| held.parent.take());
                *held = agent;
            }
            None => self.local_agents.push(agent),
        }
        self.resolve_late_launches();
        self.fold_fleet();
    }

    /// The row's status line stands in until the live feed has one.
    fn seed_status_line(&mut self, agent: &mut Agent) {
        if let Some(line) = agent.status_line.take() {
            self.status_lines
                .entry(agent.session_id.clone())
                .or_insert(line);
        }
    }

    /// Rebuild `all_agents` from the local roster + the remote (federated)
    /// store. Called on every claudemon poll and whenever the remote side
    /// changes, so a peer event doesn't wait for the next local poll.
    pub(in crate::app) fn fold_fleet(&mut self) {
        let mut list: Vec<Agent> = self.local_agents.clone();
        // A launch shown early keeps its Starting row until the daemon lists
        // the session, then the daemon's row is the only one.
        self.starting
            .retain(|row| !list.iter().any(|a| a.session_id == row.session_id));
        list.extend(self.starting.iter().cloned().map(|mut row| {
            row.launch_failed = self
                .launches
                .get(row.session_id.as_str())
                .and_then(|launch| launch.failure.as_ref())
                .map(LaunchFailure::label);
            row
        }));
        list.extend(self.remote.agents());
        let past = self.past.iter();
        let unlisted = past.filter(|row| !list.iter().any(|a| a.session_id == row.session_id));
        let unlisted: Vec<Agent> = unlisted.cloned().collect();
        list.extend(unlisted);
        // Keep a stable order, like the Electron app: agents stay where they are
        // across polls and new sessions are appended at the end, rather than
        // re-sorting (e.g. floating waiting agents up) and making rows jump.
        // State changes are still visible via the per-row markers.
        let order: HashMap<&str, usize> = self
            .all_agents
            .iter()
            .enumerate()
            .map(|(i, a)| (a.session_id.as_str(), i))
            .collect();
        let next = self.all_agents.len();
        list.sort_by_key(|a| order.get(a.session_id.as_str()).copied().unwrap_or(next));

        // Drop orphans: on restart, claudemon hydrates up to 100 prior sessions
        // from its db as `stopped`. We want a live dashboard, not that history,
        // so hide stopped sessions we never saw alive this run — while keeping
        // ones that stopped *while we were watching* (still respawnable). The
        // `show_all_sessions` toggle reveals everything (e.g. to resume an old
        // session). Remote rows go through the same rule: a peer's ended
        // session we never saw alive is history, not fleet. (Tombstones are
        // NOT stopped — an offline hub's rows keep their last-known mode, so
        // this filter never eats them.)
        //
        // A stopped LOCAL session on the hub's shared sidebar (`sessionOpen`)
        // stays listed whatever the toggle says, like in every other client:
        // Paused when its app closed under it, stopped when it was ended on
        // purpose. Only archiving takes it off. The set is the local hub's,
        // so it never lists or marks a peer's row.
        let open = self.open_sessions.as_ref();
        let on_sidebar =
            |a: &Agent| !a.is_remote() && open.is_some_and(|o| o.contains(a.session_id.as_str()));
        for a in &mut list {
            if !a.is_stopped() {
                self.seen_live.insert(a.session_id.clone());
            }
            // A linked machine's open set stays there; its row says it.
            a.paused = a.is_stopped()
                && match a.hub {
                    Some(_) => a.paused,
                    None => open.is_some_and(|o| o.is_paused(a.session_id.as_str())),
                };
        }
        let total = list.len();
        // A chat's draft goes only with its session: not when the session is
        // merely hidden below (a stopped one with "show all" turned off).
        let listed: HashSet<&str> = list.iter().map(|a| a.session_id.as_str()).collect();
        self.drafts.retain(|id, _| listed.contains(id.as_str()));
        self.unconfirmed_first
            .retain(|id, _| listed.contains(id.as_str()));
        if !self.show_all_sessions {
            let seen = &self.seen_live;
            list.retain(|a| {
                !a.is_stopped() || on_sidebar(a) || seen.contains(a.session_id.as_str())
            });
        }
        self.hidden_count = total - list.len();
        nest(&mut list);

        // `all_agents` is the live source of truth (lifecycle, by-id lookups);
        // `agents` is the text-filtered view the sidebar/selection use.
        let before = std::mem::replace(&mut self.all_agents, list);
        self.alert_changes(&before);
        self.apply_filter();

        // Drop warm terminals (and no-PTY marks) for sessions that have gone
        // away — keyed off the full live set, NOT the filtered view (a session
        // merely hidden by the `/` filter is still alive).
        let mut live: HashSet<SessionId> = self
            .all_agents
            .iter()
            .map(|a| a.session_id.clone())
            .collect();
        // A hub does not list plain shells: a shell tab is there until closed.
        if self.has_bus() {
            let tabs = self.workspaces.values().flat_map(|ws| &ws.tabs);
            live.extend(
                tabs.filter(|tab| tab.kind == TabKind::Shell)
                    .map(|tab| SessionId::from(tab.session_id.as_str())),
            );
        }
        self.prune_terminals(&live);
        self.no_terminal.retain(|sid| live.contains(sid));
        self.status_lines.retain(|sid, _| live.contains(sid));
        self.managed_providers.retain(|sid, _| live.contains(sid));
        self.perm_modes.retain(|sid, _| live.contains(sid));
        // Drop workspaces whose agent is gone (shell tabs may persist as their
        // own sessions, but the agent grouping is no longer meaningful).
        self.workspaces
            .retain(|agent_id, _| live.contains(agent_id));
        // Drop tiled panes whose session vanished, and keep the focus in range.
        self.tiles.retain(|sid| live.contains(sid.as_str()));
        if self.tile_focus >= self.tiles.len() {
            self.tile_focus = self.tiles.len().saturating_sub(1);
        }
        self.term_resizes.retain(|sid, _| live.contains(sid));
        // Resolve the persisted pins against the live sessions (this also drops
        // pins whose agent isn't currently running).
        self.rebuild_harpoon();
        // Alternate / jump history follow the live session set.
        if self
            .prev_focus
            .as_ref()
            .is_some_and(|s| !live.contains(s.as_str()))
        {
            self.prev_focus = None;
        }
        self.jumplist.retain(|sid| live.contains(sid.as_str()));
        if self.jump_idx >= self.jumplist.len() {
            self.jump_idx = self.jumplist.len().saturating_sub(1);
        }
        // Drop the question stepper once its session's question set is gone
        // (answered, superseded by a different set — even one of the same
        // length — or the session ended).
        if let Some(flow) = &self.question_flow {
            let still_pending = self
                .all_agents
                .iter()
                .find(|a| a.session_id == flow.session_id)
                .and_then(|a| a.questions())
                .is_some_and(|qs| flow.tracks(&flow.session_id, qs));
            if !still_pending {
                self.question_flow = None;
            }
        }
    }

    /// Say what the sessions that were in the list already have come to since
    /// `before`, unless the user is looking at them.
    fn alert_changes(&mut self, before: &[Agent]) {
        if self.alerts == Alerts::Off {
            return;
        }
        // One that has been answered is over.
        let waits = |id| {
            self.all_agents
                .iter()
                .any(|a| a.session_id == id && a.is_waiting())
        };
        if self
            .alerted
            .as_ref()
            .is_some_and(|(_, _, id)| id.clone().is_some_and(|id| !waits(id)))
        {
            self.alerted = None;
        }
        let here = self.presence.here();
        let was: HashMap<_, _> = before.iter().map(|a| (&a.session_id, a)).collect();
        let news: Vec<(String, Option<SessionId>)> = self
            .all_agents
            .iter()
            .filter_map(|new| {
                let alert = alert(was.get(&new.session_id)?, new, &self.all_agents)?;
                let sid = new.session_id.as_str();
                if self.is_shell_session(sid) || (here && self.on_screen(sid)) {
                    return None;
                }
                let name = self.agent_name(new);
                let text = plain(&match alert.about {
                    Some(about) => format!("{}: {name} · {about}", alert.title),
                    None => format!("{}: {name}", alert.title),
                });
                Some((text, new.is_waiting().then(|| new.session_id.clone())))
            })
            .collect();
        let Some(((first, waits), more)) = news.split_first() else {
            return;
        };
        let text = match more.len() {
            0 => first.clone(),
            more => format!("{first} (+{more} more)"),
        };
        self.rings.push(Ring {
            // The header says it to somebody who is here.
            notify: (self.alerts == Alerts::Desktop && !here).then(|| text.clone()),
        });
        self.alerted = Some((text, Instant::now(), waits.clone()));
    }

    /// Whether the content pane shows this session: its chat or terminal, or
    /// beside another one its live terminal (a chat there shows nothing).
    fn on_screen(&self, sid: &str) -> bool {
        let beside = || {
            self.open_agent_id().is_some_and(|open| open != sid)
                && self.tiles.iter().any(|tile| tile == sid)
                && self.terms.contains_key(sid)
        };
        self.runs_open.is_none() && (self.chat_session_id().as_deref() == Some(sid) || beside())
    }

    /// Rebuild the filtered `agents` view from `all_agents`, preserving the
    /// selected agent by id where possible. Called on every poll and on every
    /// `/`-filter keystroke.
    pub(in crate::app) fn apply_filter(&mut self) {
        let sel_id = self.selected_agent().map(|a| a.session_id.clone());
        let needle = self
            .filter
            .as_deref()
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);
        self.agents = self
            .all_agents
            .iter()
            // Hide TUI-spawned shells — they live inside their agent's tab bar,
            // not as their own sidebar rows — and apply the `/` filter.
            .filter(|a| !self.is_shell_session(a.session_id.as_str()))
            .filter(|a| match &needle {
                Some(q) => self.agent_matches(a, q),
                None => true,
            })
            .cloned()
            .collect();
        nest(&mut self.agents);
        self.selected = match sel_id {
            Some(id) => self
                .agents
                .iter()
                .position(|a| a.session_id == id)
                .map(|i| i + 1)
                .unwrap_or(0),
            None => 0,
        };
    }

    /// Whether `sid` is a TUI-spawned shell (a `Shell` tab) rather than an
    /// agent. Such sessions render inside their agent's tab bar, so they're kept
    /// out of the sidebar / dashboard / agent pickers — but stay in `all_agents`
    /// so the tab itself still resolves its title and terminal.
    pub fn is_shell_session(&self, sid: &str) -> bool {
        self.workspaces.values().any(|ws| {
            ws.tabs
                .iter()
                .any(|t| t.kind == TabKind::Shell && t.session_id == sid)
        })
    }

    /// Rebuild the live `harpoon` (running session ids) from the persisted `pinned`,
    /// in pin order: each cwd resolves to whatever live session is in it, and
    /// pins with no running agent are simply absent (so slot numbers stay
    /// gap-free for what's actually reachable).
    pub(in crate::app) fn rebuild_harpoon(&mut self) {
        // Upgrade any legacy cwd values first (and push a pending migration
        // once agents exist to resolve against), then keep the slots that
        // point at a LIVE agent — a pinned-but-stopped session keeps its pin,
        // it just has no reachable slot until it's back.
        self.normalize_pins();
        self.harpoon = self
            .pinned
            .iter()
            .filter(|sid| self.all_agents.iter().any(|a| &a.session_id == *sid))
            .cloned()
            .collect();
    }

    /// Whether an agent matches the sidebar filter `needle` (already lowercase):
    /// a subsequence match against its name, cwd, or state.
    pub(in crate::app) fn agent_matches(&self, a: &Agent, needle: &str) -> bool {
        fuzzy_match(needle, &self.agent_name(a).to_lowercase())
            || fuzzy_match(needle, &a.cwd_str().to_lowercase())
            || fuzzy_match(needle, a.state())
            || fuzzy_match(needle, a.display_state())
    }

    // ── daemon reactions ──────────────────────────────────────────────────

    /// The display name for an agent: its own name, which its hub keeps and
    /// every client shows, else the user's name for its directory, else the
    /// short directory. The last two are the same for all agents in one place.
    pub fn agent_name(&self, a: &Agent) -> String {
        a.label
            .as_ref()
            .or_else(|| self.names.get(a.cwd_str()))
            .filter(|name| !name.is_empty())
            .cloned()
            .unwrap_or_else(|| a.short_cwd())
    }

    /// The project mark for an agent — initials and a colour for its cwd.
    ///
    /// `None` only for a session with no cwd. Independent of [`Self::agent_name`]
    /// on purpose: a renamed agent still belongs to a repo, and the mark is then
    /// the only thing on the row that says which one.
    pub fn project(&self, a: &Agent) -> Option<crate::projects::ResolvedProject> {
        crate::projects::resolve_project(a.cwd_str(), &self.projects)
    }

    pub fn selected_agent(&self) -> Option<&Agent> {
        if self.selected == 0 {
            None
        } else {
            self.agents.get(self.selected - 1)
        }
    }

    /// The agent/session the active tab points at (may be a shell session).
    /// Resolved against the full set so an agent hidden by the `/` filter (but
    /// still open in a pane) keeps rendering.
    pub fn chat_agent(&self) -> Option<&Agent> {
        let sid = self.chat_session_id()?;
        self.all_agents.iter().find(|a| a.session_id == sid)
    }

    /// Resolve a session's provider (`"claude"`/`"codex"`/`"copilot"`/`"opencode"`/`"pi"`).
    ///
    /// Prefers claudemon's authoritative wire field (present for every session,
    /// however it was spawned), and falls back to the local managed-spawn map
    /// for the window between spawning a managed agent here and the first
    /// session-list refresh that carries it — and for daemons too old to emit
    /// `provider`. The map only ever holds non-Claude entries (managed spawns),
    /// so a wire `"claude"` defers to it; anything unknown resolves to
    /// Claude.
    pub fn provider_for(&self, sid: &str) -> Provider {
        self.all_agents
            .iter()
            .find(|a| a.session_id == sid)
            .map(|a| a.provider.clone())
            .filter(|p| !p.is_claude())
            .or_else(|| self.managed_providers.get(sid).cloned())
            .unwrap_or_default()
    }

    // ── async actions (fire-and-forget; results arrive as AppMsg) ───────────

    pub fn dashboard_selected(&self) -> bool {
        self.selected == 0
    }
}

/// Put every agent under the one that started it, where that is listed too,
/// and say how deep it sits. The order is otherwise kept.
fn nest(list: &mut Vec<Agent>) {
    let at: HashMap<(Option<&HostName>, &str), usize> = list
        .iter()
        .enumerate()
        .map(|(i, a)| ((a.hub.as_ref(), a.session_id.as_str()), i))
        .collect();
    let parents: Vec<Option<usize>> = list
        .iter()
        .map(|a| {
            let parent = a.parent.as_ref()?;
            at.get(&(a.hub.as_ref(), parent.as_str())).copied()
        })
        .collect();
    let mut children = vec![Vec::new(); list.len()];
    for (i, parent) in parents.iter().enumerate() {
        if let Some(parent) = parent {
            children[*parent].push(i);
        }
    }
    let mut placed = vec![false; list.len()];
    let mut order = Vec::with_capacity(list.len());
    let roots = (0..list.len()).filter(|i| parents[*i].is_none());
    // The second pass is for rows that name each other as parents.
    for root in roots.chain(0..list.len()) {
        let mut next = vec![(root, 0)];
        while let Some((i, depth)) = next.pop() {
            if !std::mem::replace(&mut placed[i], true) {
                order.push((i, depth));
                next.extend(children[i].iter().rev().map(|child| (*child, depth + 1)));
            }
        }
    }
    let mut rows: Vec<Option<Agent>> = std::mem::take(list).into_iter().map(Some).collect();
    list.extend(order.into_iter().filter_map(|(i, depth)| {
        let mut agent = rows[i].take()?;
        agent.depth = depth;
        Some(agent)
    }));
}
