//! What the Lookout knows about sessions that predate its event log: a live,
//! model-free **fleet picture** (every local lineage, its triage state and
//! when it was last active), and an on-demand **catch-up** summary of one
//! lineage, read from its conversation (`lookout.catchUp`).
//!
//! The picture is computed on every read from the session rows, the roster
//! (what the sidebar lists), the shared archive and triage; nothing is kept.
//! A catch-up summary is stored as the lineage's summary, exactly as the
//! rolling lineage summaries are, under the same hourly budget and one
//! summary at a time. A lineage with no stored summary (a thread from
//! before summaries) is rebuilt from richer input: every user request in
//! the thread, the root's last few exchanges and the files changed. With
//! summaries off a catch-up is a mechanical digest: no model call.
use super::{
    Lookout, Part, REBUILD_EXCHANGES, SUMMARY_INPUT, SUMMARY_MEMBERS, base, clip, millis, now_ms,
    reading::{self, Read, Reading},
    render_requests, short, summary_prompt, text_of, transcript,
};
use crate::{
    Caller,
    client::Client,
    services::{
        sessions::{
            live_controls::summary::redact,
            roster,
            row::SessionRow,
            session_archive::SessionArchive,
            session_open::idle_stopped,
            session_seen::{Phase, phase, row_id, valid_id},
            snapshots::{SnapshotEnrichers, with_auto_title},
        },
        shell::{config::Config, provider_utilities},
    },
};
use anyhow::{Result, anyhow, bail};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

/// Lineages a fleet picture lists at most (newest activity first).
pub const FLEET_MAX: usize = 50;
/// Lines of "Fleet now" the first digest carries at most.
pub const FLEET_DIGEST_LINES: usize = 20;
/// How long a catch-up waits for the summary in progress.
#[cfg(not(test))]
pub(crate) const CATCH_UP_WAIT: Duration = Duration::from_secs(60);
#[cfg(test)]
pub(crate) const CATCH_UP_WAIT: Duration = Duration::from_millis(200);
/// A catch-up's model call, at most.
const CATCH_UP_MODEL: Duration = Duration::from_secs(120);
/// The characters of a member's last reply in a mechanical catch-up.
const MECHANICAL_REPLY: usize = 400;

/// The roster inputs and the archive the fleet picture reads, and the
/// enrichers that give a stored row the name the sidebar shows.
#[derive(Clone, Default)]
pub(crate) struct FleetView {
    pub archive: Option<Arc<SessionArchive>>,
    pub roster: Option<roster::Sources>,
    pub enrichers: Option<SnapshotEnrichers>,
}

/// What one local session row says, for the picture and catch-ups.
#[derive(Clone, Debug, Default)]
pub(crate) struct RowFacts {
    pub id: String,
    /// Its lineage root, as triage keys it (a session under the Lookout is
    /// its own root).
    pub root: String,
    pub label: Option<String>,
    pub project: Option<String>,
    pub provider: Option<String>,
    pub last_at: Option<i64>,
    pub phase: Option<Phase>,
    pub ended: bool,
    /// The sidebar lists it.
    pub listed: bool,
    pub archived: bool,
}

/// The fleet picture over `rows`: one entry per lineage root with a listed,
/// non-archived member and a non-archived root, `{rootId, label?, project?,
/// state, lastAt?, members, ended?}`, newest activity first. `state` is the
/// Triage view's section: Later (not expired) > Done > Pinned, then
/// `needsYou` (a live member waits on the user), `working` or `idle`. A
/// stopped session never waits on the user nor works, so a lineage whose
/// sessions all stopped (every one, after a hub restart) reads `idle`, and
/// carries `ended: true`: it can be resumed, but nothing runs.
pub(crate) fn picture(rows: &[RowFacts], triage: &Value, now: i64) -> Vec<Value> {
    #[derive(Default)]
    struct Group<'a> {
        members: usize,
        last_at: Option<i64>,
        blocked: bool,
        working: bool,
        /// A member is still running (not stopped).
        live: bool,
        root: Option<&'a RowFacts>,
        first: Option<&'a RowFacts>,
    }
    let archived: BTreeSet<&str> = rows
        .iter()
        .filter(|r| r.archived)
        .map(|r| r.id.as_str())
        .collect();
    let mut groups: BTreeMap<&str, Group> = BTreeMap::new();
    for row in rows.iter().filter(|r| r.listed && !r.archived) {
        if archived.contains(row.root.as_str()) {
            continue;
        }
        let group = groups.entry(row.root.as_str()).or_default();
        group.members += 1;
        group.last_at = group.last_at.max(row.last_at);
        group.blocked |= !row.ended && row.phase == Some(Phase::Blocked);
        group.working |= !row.ended && row.phase == Some(Phase::Working);
        group.live |= !row.ended;
        if row.id == row.root {
            group.root = Some(row);
        }
        group.first.get_or_insert(row);
    }
    // The root's own row names the lineage even when the sidebar hides it.
    for row in rows.iter().filter(|r| r.id == r.root && !r.archived) {
        if let Some(group) = groups.get_mut(row.id.as_str()) {
            group.root.get_or_insert(row);
        }
    }
    let mut out: Vec<(Option<i64>, Value)> = groups
        .into_iter()
        .map(|(root, group)| {
            let later = &triage["later"][root];
            let state =
                if later.is_object() && later["until"].as_i64().is_none_or(|until| until > now) {
                    "later"
                } else if triage["done"][root].is_object() {
                    "done"
                } else if triage["pinned"][root].is_object() {
                    "pinned"
                } else if group.blocked {
                    "needsYou"
                } else if group.working {
                    "working"
                } else {
                    "idle"
                };
            let named = group.root.or(group.first);
            let mut entry = json!({"rootId": root, "state": state, "members": group.members});
            if let Some(label) = named.and_then(|r| r.label.as_deref()) {
                entry["label"] = json!(label);
            }
            if let Some(project) = named.and_then(|r| r.project.as_deref()) {
                entry["project"] = json!(project);
            }
            if let Some(at) = group.last_at {
                entry["lastAt"] = json!(at);
            }
            if !group.live {
                entry["ended"] = json!(true);
            }
            (group.last_at, entry)
        })
        .collect();
    out.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1["rootId"].as_str().cmp(&b.1["rootId"].as_str()))
    });
    out.into_iter().map(|(_, entry)| entry).collect()
}

/// "4m ago", "3h ago", "12d ago".
pub(crate) fn ago(now: i64, at: i64) -> String {
    let minutes = (now - at).max(0) / 60_000;
    match minutes {
        0 => "just now".into(),
        m if m < 60 => format!("{m}m ago"),
        m if m < 48 * 60 => format!("{}h ago", m / 60),
        m => format!("{}d ago", m / (24 * 60)),
    }
}

/// The "Fleet now" lines of the first digest: at most
/// [`FLEET_DIGEST_LINES`] lineages, the rest of `total` counted.
pub(crate) fn fleet_lines(fleet: &[Value], total: usize, now: i64) -> Vec<String> {
    if fleet.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "Fleet now ({total} lineage{} on this hub, newest activity first):",
        if total == 1 { "" } else { "s" }
    )];
    for entry in fleet.iter().take(FLEET_DIGEST_LINES) {
        let root = entry["rootId"].as_str().unwrap_or("");
        let name = entry["label"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| short(root));
        let mut line = format!("- {} [{root}]", clip(&name, 80));
        if let Some(project) = entry["project"].as_str() {
            line.push_str(&format!(" in {}", clip(base(project), 60)));
        }
        let members = entry["members"].as_u64().unwrap_or(1);
        line.push_str(&format!(
            ": {}{}, {members} session{}",
            entry["state"].as_str().unwrap_or("idle"),
            if entry["ended"] == true {
                " (stopped)"
            } else {
                ""
            },
            if members == 1 { "" } else { "s" }
        ));
        if let Some(at) = entry["lastAt"].as_i64() {
            line.push_str(&format!(", last active {}", ago(now, at)));
        }
        lines.push(line);
    }
    let rest = total.saturating_sub(FLEET_DIGEST_LINES.min(fleet.len()));
    if rest > 0 {
        lines.push(format!(
            "(and {rest} more lineages; lookout_briefing has the fleet)"
        ));
    }
    lines
}

/// Where lineage summaries and catch-ups read conversations and have the
/// summary model write: the hub's bus and the summary model, or a fake in
/// tests.
pub(crate) trait SummarySource: Send + Sync {
    /// What `read` asks of `session`'s conversation (see [`Reading`]);
    /// `None` when the hub cannot read it.
    fn read<'a>(&'a self, session: &'a str, read: Read) -> BoxFuture<'a, Option<Reading>>;
    /// The first request of `session`'s conversation: what it was started
    /// to do; `None` when the hub cannot read it.
    fn first_request<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Option<String>>;
    /// The summary model's answer to `prompt`, for a lineage whose agents
    /// run on `provider`.
    fn summarize<'a>(&'a self, provider: &'a str, prompt: &'a str)
    -> BoxFuture<'a, Result<String>>;
    /// The slimmed items of `session`'s conversation after `since` (from
    /// its start when `None`) and its newest sequence number: user and
    /// assistant text and the kind of every other item, never a tool
    /// result. The Lookout's memory reads its own conversation this way.
    /// `None` when the hub cannot read it.
    fn conversation<'a>(
        &'a self,
        session: &'a str,
        since: Option<u64>,
    ) -> BoxFuture<'a, Option<(Vec<Value>, u64)>> {
        let _ = (session, since);
        Box::pin(async { None })
    }
    /// One `sessions.conversation` page of `session` for the reader (the
    /// newest, or the one before `before`), tool results cut away.
    fn page<'a>(&'a self, session: &'a str, before: Option<u64>) -> BoxFuture<'a, Option<Value>> {
        let _ = (session, before);
        Box::pin(async { None })
    }
    /// The reader's answer to `prompt`: `{text, provider, model?, usage,
    /// cost_usd?}`. `summaryProvider` reads, else the first of `providers`
    /// that can.
    fn ask_reader<'a>(
        &'a self,
        providers: &'a [String],
        prompt: &'a str,
    ) -> BoxFuture<'a, Result<Value>> {
        let _ = (providers, prompt);
        Box::pin(async { Err(anyhow!("unsupported")) })
    }
}

/// The hub's own source: `sessions.conversation` over the bus and the
/// configured summary model.
pub(crate) struct HubSource {
    pub hub: crate::Handle,
    pub utilities: Arc<provider_utilities::Service>,
    pub config: Option<Arc<Config>>,
}

impl SummarySource for HubSource {
    fn read<'a>(&'a self, session: &'a str, read: Read) -> BoxFuture<'a, Option<Reading>> {
        Box::pin(async move {
            let client = Client::connect_service(&self.hub).await.ok()?;
            let reading = reading::read(&client, session, read).await;
            client.close();
            reading
        })
    }

    fn first_request<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let client = Client::connect_service(&self.hub).await.ok()?;
            let task = Lookout::first_request(&client, session).await;
            client.close();
            task
        })
    }

    fn summarize<'a>(
        &'a self,
        provider: &'a str,
        prompt: &'a str,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let (summary_provider, summary_model) = summary_target(self.config.as_deref());
            let outcome = self
                .utilities
                .summarize_turn(
                    summary_provider.as_deref(),
                    summary_model.as_deref(),
                    provider,
                    prompt,
                )
                .await;
            outcome.text.map_err(|reason| anyhow!("{reason}"))
        })
    }

    fn conversation<'a>(
        &'a self,
        session: &'a str,
        since: Option<u64>,
    ) -> BoxFuture<'a, Option<(Vec<Value>, u64)>> {
        Box::pin(async move {
            let client = Client::connect_service(&self.hub).await.ok()?;
            let items = reading::items(&client, session, since).await;
            client.close();
            items
        })
    }

    fn page<'a>(&'a self, session: &'a str, before: Option<u64>) -> BoxFuture<'a, Option<Value>> {
        Box::pin(async move {
            let client = Client::connect_service(&self.hub).await.ok()?;
            let page = reading::page(&client, transcript::page_params(session, before)).await;
            client.close();
            page
        })
    }

    fn ask_reader<'a>(
        &'a self,
        providers: &'a [String],
        prompt: &'a str,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let (provider, model) = summary_target(self.config.as_deref());
            let mut order: Vec<String> = Vec::new();
            for next in provider.iter().chain(providers) {
                if !next.is_empty() && !order.contains(next) {
                    order.push(next.clone());
                }
            }
            self.utilities
                .read_conversation(&order, (provider.as_deref(), model.as_deref()), prompt)
                .await
                .map_err(|reason| anyhow!("{reason}"))
        })
    }
}

/// `agents.lookout.{summaryProvider, summaryModel}`.
pub(crate) fn summary_target(config: Option<&Config>) -> (Option<String>, Option<String>) {
    let config = config.map(|c| c.get()).unwrap_or(Value::Null);
    let lookout = &config["agents"]["lookout"];
    let pick = |key: &str| {
        lookout[key]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    (pick("summaryProvider"), pick("summaryModel"))
}

/// `lookout.catchUp` parameters: the lineage by `rootId` or `sessionId`,
/// exactly one.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct CatchUp {
    pub root_id: Option<String>,
    pub session_id: Option<String>,
    pub caller_session_id: Option<String>,
}

fn hh_mm(at: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at)
        .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_else(|| "an hour from now".into())
}

impl Lookout {
    /// Let the fleet picture read the roster and the archive.
    pub(crate) fn attach_fleet_view(&self, view: FleetView) {
        let _ = self.fleet_view.set(view);
    }

    /// Read conversations and write catch-up summaries through `source`
    /// instead of the bus (tests).
    #[cfg(test)]
    pub(crate) fn set_summary_source(&self, source: Arc<dyn SummarySource>) {
        let _ = self.summary_source.set(source);
    }

    pub(crate) fn source(&self) -> Option<Arc<dyn SummarySource>> {
        if let Some(source) = self.summary_source.get() {
            return Some(source.clone());
        }
        Some(Arc::new(HubSource {
            hub: self.hub.clone()?,
            utilities: self.utilities.clone()?,
            config: self.config.clone(),
        }))
    }

    /// Every local session row (never a Peer's, a terminal shell's or the
    /// Lookout's own), with its lineage root and whether the sidebar lists
    /// it. Takes no Lookout lock while the rows are read.
    pub(crate) fn local_rows(&self) -> Vec<RowFacts> {
        let Some(rows) = &self.rows else {
            return Vec::new();
        };
        let lookout = self.session_id();
        // Every former conversation of the Lookout too: a fresh
        // conversation leaves the old one behind, never a user's thread.
        let former = self.state.lock().unwrap().lookouts.clone();
        let view = self.fleet_view.get().cloned().unwrap_or_default();
        let ctx = view.roster.as_ref().map(|r| r.ctx());
        let archived: BTreeSet<String> = view
            .archive
            .as_ref()
            .map(|archive| {
                archive.get()["archived"]
                    .as_object()
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let at = time::OffsetDateTime::now_utc();
        let mut out = Vec::new();
        let mut parents: BTreeMap<String, String> = BTreeMap::new();
        // Rows the projection stores without a name: named below, as the
        // sidebar names them, once the rows' lock is released.
        let mut unnamed: Vec<(usize, Value)> = Vec::new();
        let mut take = |row: &Value| {
            let Some(id) = row_id(row) else { return };
            let view = SessionRow::new(row);
            if view.is_remote()
                || row["lookout"] == true
                || lookout.as_deref() == Some(id)
                || former.contains(id)
            {
                return;
            }
            if ctx.as_ref().is_some_and(|c| c.shells.contains(id)) {
                return;
            }
            if let Some(parent) = view.parent().filter(|p| valid_id(p) && *p != id) {
                parents.insert(id.to_owned(), parent.to_owned());
            }
            let label = text_of(row, &["label", "title", "name"]).map(|l| clip(l, 200));
            if label.is_none() {
                unnamed.push((out.len(), row.clone()));
            }
            out.push(RowFacts {
                id: id.to_owned(),
                root: String::new(),
                label,
                project: text_of(row, &["projectCwd", "cwd"]).map(|p| clip(p, 500)),
                provider: text_of(row, &["provider"]).map(|p| clip(p, 40)),
                last_at: millis(&row["updated_at"]).or_else(|| millis(&row["updatedAt"])),
                phase: phase(row),
                ended: roster::ended(row) && !idle_stopped(row),
                listed: ctx.as_ref().is_none_or(|c| roster::listed(row, c, at)),
                archived: archived.contains(id),
            });
        };
        let resident: BTreeSet<String> = {
            let rows = rows.read().unwrap();
            for row in rows.values() {
                take(row);
            }
            rows.keys().map(ToString::to_string).collect()
        };
        // Sidebar sessions the projection does not hold (stopped sessions
        // read from the engine's history, as after a restart), read with no
        // lock held: the sidebar lists them, so the fleet does too.
        for row in self.retained_rows() {
            if row_id(&row).is_some_and(|id| !resident.contains(id)) {
                take(&row);
            }
        }
        // The stored row carries no launch label or automatic title: those
        // are added as a row is published (which is where the event log
        // learns its names), so name it the same way, else by the name
        // this run last saw published.
        for (index, row) in unnamed {
            let row = match &view.enrichers {
                Some(enrichers) => enrichers.apply(row),
                None => row,
            };
            let row = with_auto_title(row);
            out[index].label = text_of(&row, &["label", "title", "name"]).map(|l| clip(l, 200));
        }
        if out.iter().any(|facts| facts.label.is_none()) {
            let state = self.state.lock().unwrap();
            for facts in out.iter_mut().filter(|facts| facts.label.is_none()) {
                facts.label = state
                    .sessions
                    .get(&facts.id)
                    .and_then(|tracked| tracked.label.clone());
            }
        }
        let triage = self.triage.get();
        for facts in &mut out {
            let walked = match triage {
                Some(triage) => triage.root(&facts.id),
                None => {
                    let mut chain = vec![facts.id.clone()];
                    while chain.len() < 32 {
                        match parents.get(chain.last().unwrap()) {
                            Some(parent) if !chain.contains(parent) => chain.push(parent.clone()),
                            _ => break,
                        }
                    }
                    chain.pop().unwrap()
                }
            };
            facts.root = if valid_id(&walked) && lookout.as_deref() != Some(walked.as_str()) {
                walked
            } else {
                facts.id.clone()
            };
        }
        out
    }

    /// The fleet picture (at most [`FLEET_MAX`] lineages) and how many
    /// lineages there are in all.
    pub(crate) fn fleet(&self) -> (Vec<Value>, usize) {
        let rows = self.local_rows();
        let triage = self.triage.get().map(|t| t.get()).unwrap_or(Value::Null);
        let mut fleet = picture(&rows, &triage, now_ms());
        let total = fleet.len();
        fleet.truncate(FLEET_MAX);
        (fleet, total)
    }

    /// `lookout.catchUp`: summarise a lineage the event log has no current
    /// summary for, from its conversations, and keep it as the lineage
    /// summary. A current summary is returned without a model call; with
    /// summaries off the answer is a mechanical digest (`mechanical: true`).
    pub async fn catch_up(&self, caller: &Caller, params: CatchUp) -> Result<Value> {
        const METHOD: &str = "lookout.catchUp";
        let record = self.require_lookout(caller, params.caller_session_id.as_deref(), METHOD)?;
        let id = super::lineage_param(
            METHOD,
            params.session_id.as_deref(),
            params.root_id.as_deref(),
        )?;
        if id.starts_with("hub:") || id.contains(['/', '\\']) {
            bail!(
                "{METHOD}: a Peer's sessions are summarised on their own hub. Read one you started with get_conversation (its hub, lastMessage:true); for others ask its Lookout with ask_peer_lookout"
            );
        }
        if !valid_id(id) {
            bail!("{METHOD}: invalid session id");
        }
        let rows = self.local_rows();
        let known =
            rows.iter().any(|r| r.id == id) || self.triage.get().is_some_and(|t| t.knows(id));
        if id == record.session_id {
            bail!("{METHOD}: the Lookout does not catch up on its own session");
        }
        if !known {
            bail!("{METHOD}: no session {id} on this hub");
        }
        let walked = self
            .triage
            .get()
            .map_or_else(|| id.to_owned(), |t| t.root(id));
        let root = self
            .state
            .lock()
            .unwrap()
            .lineage_root(id, &walked)
            .to_owned();
        if root == record.session_id {
            bail!("{METHOD}: the Lookout does not catch up on its own session");
        }
        // The root first, then its members, newest activity first.
        let mut members: Vec<&RowFacts> = rows
            .iter()
            .filter(|r| r.root == root && r.id != root && !r.archived)
            .collect();
        members.sort_by(|a, b| b.last_at.cmp(&a.last_at).then_with(|| a.id.cmp(&b.id)));
        let root_row = rows.iter().find(|r| r.id == root);
        if !self.summaries_on() {
            return self
                .mechanical_catch_up(&root, root_row, &members, &rows)
                .await;
        }
        if let Some(current) = self.current_summary(&root) {
            return Ok(current);
        }
        let now = now_ms();
        if let Some(at) = self
            .summary_budget
            .lock()
            .unwrap()
            .next_free(now, super::SUMMARIES_PER_HOUR)
        {
            bail!(
                "{METHOD}: the summary budget ({} an hour) is spent; try after {}",
                super::SUMMARIES_PER_HOUR,
                hh_mm(at)
            );
        }
        let source = self
            .source()
            .ok_or_else(|| anyhow!("{METHOD}: this hub cannot read conversations"))?;
        let Ok(Ok(_permit)) = tokio::time::timeout(CATCH_UP_WAIT, self.summarizing.acquire()).await
        else {
            bail!("{METHOD}: another summary is being written; try again in a minute");
        };
        // Written while this one waited.
        if let Some(current) = self.current_summary(&root) {
            return Ok(current);
        }
        let admitted = now_ms();
        if !self
            .summary_budget
            .lock()
            .unwrap()
            .admit(admitted, super::SUMMARIES_PER_HOUR)
        {
            let at = self
                .summary_budget
                .lock()
                .unwrap()
                .next_free(admitted, super::SUMMARIES_PER_HOUR)
                .unwrap_or(admitted + super::guards::HOUR_MS);
            bail!(
                "{METHOD}: the summary budget ({} an hour) is spent; try after {}",
                super::SUMMARIES_PER_HOUR,
                hh_mm(at)
            );
        }
        let name = |r: &RowFacts| r.label.clone().unwrap_or_else(|| short(&r.id));
        let blocked: Vec<String> = members
            .iter()
            .chain(root_row.iter())
            .filter(|r| !r.ended && r.phase == Some(Phase::Blocked))
            .map(|r| name(r))
            .take(10)
            .collect();
        let provider = root_row
            .and_then(|r| r.provider.clone())
            .or_else(|| members.iter().find_map(|r| r.provider.clone()))
            .unwrap_or_else(|| "claude".into());
        let (previous, cursors) = {
            let state = self.state.lock().unwrap();
            (
                state.events.summary_text(&root),
                state.events.cursors(&root),
            )
        };
        // A lineage with no stored summary (a thread from before them) is
        // rebuilt: every request in the thread, the root's last few
        // exchanges. One that has one is brought up to date from it.
        let rebuild = previous.is_none();
        let mut requests = String::new();
        let mut parts = String::new();
        let mut summarized: Vec<String> = Vec::new();
        let mut read_to: BTreeMap<String, u64> = BTreeMap::new();
        let mut fresh = false;
        // The root first (by id, even without its own row), then members.
        let ids: Vec<(String, String, Option<String>)> = std::iter::once((
            root.clone(),
            root_row.map_or_else(|| short(&root), name),
            root_row.and_then(|r| r.project.clone()),
        ))
        .chain(
            members
                .iter()
                .take(SUMMARY_MEMBERS - 1)
                .map(|r| (r.id.clone(), name(r), r.project.clone())),
        )
        .collect();
        for (index, (member, label, project)) in ids.iter().enumerate() {
            if requests.chars().count() + parts.chars().count() >= SUMMARY_INPUT {
                break;
            }
            let is_root = index == 0;
            let read = if rebuild {
                Read {
                    since: None,
                    exchanges: if is_root { REBUILD_EXCHANGES } else { 1 },
                    whole: is_root,
                }
            } else {
                let since = cursors.get(member).copied();
                Read {
                    since,
                    exchanges: 1,
                    whole: is_root && since.is_none(),
                }
            };
            let reading = source
                .read(member, read)
                .await
                .map(Reading::redacted)
                .filter(|r| !r.exchanges.is_empty() || !r.files.is_empty());
            let Some(reading) = reading else {
                if is_root {
                    // Nothing was summarised: the slot is not spent.
                    self.summary_budget.lock().unwrap().release(admitted);
                    bail!("{METHOD}: the hub cannot read a conversation for {root}");
                }
                continue;
            };
            fresh |= !reading.unchanged;
            // What the lineage is for: an old lineage's last reply alone
            // rarely says.
            let task = if is_root {
                // Only a rebuild that reached the start read the whole
                // thread; otherwise its newest pages.
                let heading = match (read.whole, reading.unread) {
                    (true, 0) => "in the whole thread",
                    (true, _) => "made most recently",
                    (false, _) => "since the last summary",
                };
                requests = render_requests(heading, &reading.requests);
                source.first_request(member).await.map(|task| redact(&task))
            } else {
                None
            };
            let part = Part {
                root: is_root,
                name: label.clone(),
                task,
                files: reading.files.relative(project.as_deref()),
                exchanges: reading.exchanges,
                unread: reading.unread,
            }
            .render();
            // A member whose part does not fit is left out, its cursor where
            // it was; the root's is clipped to fit instead.
            let room =
                SUMMARY_INPUT.saturating_sub(requests.chars().count() + parts.chars().count());
            if part.chars().count() > room {
                if !is_root {
                    continue;
                }
                parts.push_str(&clip(&part, room));
            } else {
                parts.push_str(&part);
            }
            read_to.insert(member.clone(), reading.seq);
            summarized.push(member.clone());
        }
        // Nothing came after the last summary's cursors: it stands, now
        // current, and no model runs.
        if !rebuild && !fresh {
            self.summary_budget.lock().unwrap().release(admitted);
            let stored = {
                let mut state = self.state.lock().unwrap();
                let seq = state.events.newest_finished(&root);
                state.events.cover_summary(&root, seq);
                state.events.set_cursors(&root, &read_to);
                state.events.summary(&root).cloned()
            };
            self.events_changed();
            if let Some(stored) = stored {
                return Ok(json!({
                    "rootId": root,
                    "summary": stored["text"],
                    "members": stored["members"],
                    "cached": true,
                }));
            }
        }
        // Turned off since this began: no model call.
        if !self.summaries_on() {
            self.summary_budget.lock().unwrap().release(admitted);
            return self
                .mechanical_catch_up(&root, root_row, &members, &rows)
                .await;
        }
        let input = clip(&format!("{requests}{parts}"), SUMMARY_INPUT);
        let prompt = summary_prompt(previous.as_deref(), &blocked, &input);
        // A catch-up is asked for and is not held back by the lineage's
        // share, but it counts toward it.
        super::Lookout::marks_of(&mut self.marks.lock().unwrap(), &root, now_ms())
            .share
            .admit(now_ms(), super::SUMMARIES_PER_HOUR / super::LINEAGE_SHARE);
        let text = match tokio::time::timeout(CATCH_UP_MODEL, source.summarize(&provider, &prompt))
            .await
        {
            Ok(Ok(text)) if !text.trim().is_empty() => text,
            Ok(Ok(_)) => bail!("{METHOD}: the summary model wrote nothing"),
            Ok(Err(error)) => bail!("{METHOD}: the summary could not be written: {error:#}"),
            Err(_) => bail!("{METHOD}: the summary model timed out"),
        };
        // Turned off while the model wrote: nothing is kept.
        if !self.summaries_on() {
            return self
                .mechanical_catch_up(&root, root_row, &members, &rows)
                .await;
        }
        let stored = {
            let mut state = self.state.lock().unwrap();
            if state.record.as_ref().map(|r| &r.session_id) != Some(&record.session_id) {
                bail!("{METHOD}: the Lookout changed while the summary was written");
            }
            let seq = state.events.newest_finished(&root);
            state
                .events
                .set_summary(&root, &redact(text.trim()), &summarized, seq, now_ms());
            state.events.set_cursors(&root, &read_to);
            state.events.summary(&root).cloned()
        };
        self.events_changed();
        let stored = stored.ok_or_else(|| anyhow!("{METHOD}: the summary was empty"))?;
        Ok(json!({
            "rootId": root,
            "summary": stored["text"],
            "members": stored["members"],
            "cached": false,
            "rebuilt": rebuild,
        }))
    }

    /// A catch-up with summaries off: what the hub can say about `root`'s
    /// lineage with no model at all. The user's requests (the root's own
    /// messages), each member's state, last request, the start of its last
    /// reply and the files that changed, read from the newest page of each
    /// conversation, credentials masked. No summary kept from before is
    /// shown: with summaries off none is.
    async fn mechanical_catch_up(
        &self,
        root: &str,
        root_row: Option<&RowFacts>,
        members: &[&RowFacts],
        rows: &[RowFacts],
    ) -> Result<Value> {
        let source = self.source();
        let state_of = |r: &RowFacts| {
            if r.ended {
                "stopped"
            } else {
                match r.phase {
                    Some(Phase::Blocked) => "needsYou",
                    Some(Phase::Working) => "working",
                    _ => "idle",
                }
            }
        };
        let mut chosen: Vec<(String, Option<&RowFacts>)> = vec![(root.to_owned(), root_row)];
        chosen.extend(
            members
                .iter()
                .take(SUMMARY_MEMBERS - 1)
                .map(|r| (r.id.clone(), Some(*r))),
        );
        let mut out_members = Vec::new();
        let mut requests: Vec<String> = Vec::new();
        let mut task = None;
        for (index, (id, row)) in chosen.iter().enumerate() {
            let mut member = json!({
                "sessionId": id,
                "state": row.map_or("unknown", |r| state_of(r)),
            });
            if let Some(label) = row.and_then(|r| r.label.as_deref()) {
                member["label"] = json!(label);
            }
            let read = Read {
                since: None,
                exchanges: 1,
                whole: false,
            };
            let reading = match &source {
                Some(source) => source.read(id, read).await.map(Reading::redacted),
                None => None,
            };
            if let Some(reading) = reading {
                if index == 0 {
                    requests = reading::newest_requests(
                        &reading.requests,
                        super::SUMMARY_REQUESTS,
                        super::SUMMARY_REQUESTS_INPUT,
                    )
                    .0;
                }
                if let Some(exchange) = reading.exchanges.last() {
                    if !exchange.request.is_empty() {
                        member["lastRequest"] = json!(clip(&exchange.request, 300));
                    }
                    member["lastReply"] = json!(clip(&exchange.reply, MECHANICAL_REPLY));
                }
                let project = row.and_then(|r| r.project.as_deref());
                reading.files.relative(project).put_into(&mut member);
            }
            if index == 0
                && let Some(source) = &source
            {
                task = source.first_request(id).await.map(|task| redact(&task));
            }
            out_members.push(member);
        }
        let triage = self.triage.get().map(|t| t.get()).unwrap_or(Value::Null);
        let state = picture(rows, &triage, now_ms())
            .into_iter()
            .find(|entry| entry["rootId"] == root)
            .and_then(|entry| entry["state"].as_str().map(str::to_owned));
        let mut out = json!({
            "rootId": root,
            "mechanical": true,
            "cached": false,
            "requests": requests,
            "members": out_members,
            "note": "Running summaries are off on this hub, so this is the hub's mechanical digest, written without a model: the user's requests, each session's state, the start of its last reply, the files it edited and those that changed during its turns. Read the conversation itself with get_conversation (lastMessage, or sinceSeq) when you need more.",
        });
        if let Some(state) = state {
            out["state"] = json!(state);
        }
        if let Some(task) = task {
            out["task"] = json!(task);
        }
        Ok(out)
    }

    /// `root`'s summary when it is current: at least as new as the
    /// lineage's newest `finished` event in the log.
    fn current_summary(&self, root: &str) -> Option<Value> {
        let state = self.state.lock().unwrap();
        let summary = state.events.summary(root)?;
        (summary["seq"].as_i64().unwrap_or(0) >= state.events.newest_finished(root)).then(|| {
            json!({
                "rootId": root,
                "summary": summary["text"],
                "members": summary["members"],
                "cached": true,
            })
        })
    }
}
