//! Live switches and handoff/history adapters over the owned daemon.
mod confirmation;
mod deletes;
mod handoff;
mod linked;
pub(crate) mod summary;
use crate::runtime::params::lenient;
use crate::services::launch::agent_lifecycle::{Forgotten, Lifecycle, Phase};
use crate::services::launch::agent_task;
use crate::services::sessions::forget::Forgetters;
use crate::services::sessions::row::SessionRow;
use crate::services::sessions::wanted::Holds;
use crate::{Handle, federation::Routes, protocol::Event, runtime::Caller};
use anyhow::{Result, bail};
use claudemon::daemon::embedded::{Command, EmbeddedClient};
pub(crate) use confirmation::ConfirmedControls;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};
use workspacer_kernel::{MODEL_NEXT_START as NEXT_START, SessionId, methods, search_text::Words};
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn segment(id: &str) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
        "invalid sessionId"
    );
    Ok(())
}
/// The session a method names, `""` when absent or not text.
fn session(id: &Option<SessionId>) -> &str {
    id.as_ref().map_or("", SessionId::as_str)
}
/// No parameters (anything sent is ignored).
#[derive(Deserialize)]
struct NoParams {}
/// `{ sessionId }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Target {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
}
/// `sessions.history { cursor?, limit?, query?, cwd?, linked? }`, checked by
/// [`history_query`].
#[derive(Deserialize, Default)]
#[serde(default)]
struct History {
    cursor: Value,
    limit: Value,
    query: Value,
    cwd: Value,
    linked: Value,
}
/// `sessions.search { query, limit?, cursor?, linked? }`, checked by
/// [`search_query`].
#[derive(Deserialize, Default)]
#[serde(default)]
struct Search {
    query: Value,
    limit: Value,
    cursor: Value,
    linked: Value,
}
/// `sessions.find { sessionId, query, item? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Find {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    query: Value,
    /// The item of a search's match, which is named wherever it is.
    #[serde(deserialize_with = "lenient")]
    item: Option<u64>,
}
/// `sessions.setPermissionMode { sessionId, mode }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SetPermissionMode {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    mode: Option<String>,
}
/// `sessions.setEffort { sessionId, effort }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SetEffort {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    effort: Option<String>,
}
/// `sessions.setModel { sessionId, model?, modelIdentity?, contextWindow?, effort? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SetModel {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    model: Option<String>,
    #[serde(deserialize_with = "lenient")]
    model_identity: Option<String>,
    /// A positive integer, checked by [`model_payload`].
    context_window: Value,
    #[serde(deserialize_with = "lenient")]
    effort: Option<String>,
}
impl SetModel {
    fn model(&self) -> &str {
        self.model.as_deref().unwrap_or("")
    }
    fn model_identity(&self) -> &str {
        self.model_identity.as_deref().unwrap_or("")
    }
    /// The effort level, trimmed.
    fn effort(&self) -> &str {
        self.effort.as_deref().unwrap_or("").trim()
    }
}
/// The sessions `id` continues through `continuesFrom`, oldest first. A loop
/// or an id that cannot name a session ends the walk.
fn earlier_sessions(id: &str, continues: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut chain = vec![id.to_owned()];
    while let Some(previous) = continues(&chain[chain.len() - 1])
        .filter(|previous| segment(previous).is_ok() && !chain.contains(previous))
    {
        chain.push(previous);
    }
    chain.remove(0);
    chain.reverse();
    chain
}
fn failed(error: impl std::fmt::Display) -> Value {
    json!({"ok":false,"error":error.to_string()})
}
fn acknowledged(mut receipt: Value, bookkeeping: Result<()>) -> Value {
    if let Err(error) = bookkeeping {
        eprintln!("live control was accepted but local bookkeeping failed: {error}");
        receipt["warning"]="The setting change was accepted, but its local metadata or notification update was not confirmed. Do not repeat the change solely for this warning.".into();
    }
    receipt
}
struct Controls {
    engine: EmbeddedClient,
    confirmed: Arc<ConfirmedControls>,
    lifecycle: Option<Arc<Lifecycle>>,
    rows: crate::services::Rows,
    /// Sessions that run on a paired machine, which the engine never has.
    proxies: crate::services::Rows,
    /// The shared sidebar set (and through it the archive), for history rows.
    open: Option<Arc<crate::services::sessions::session_open::SessionOpen>>,
    hub: Handle,
    home: PathBuf,
    config: PathBuf,
    utilities: Option<Arc<crate::services::shell::provider_utilities::Service>>,
    /// Tickets, pull requests and links attached to sessions, which
    /// `sessions.search` also finds.
    references: Option<Arc<crate::services::sessions::session_references::SessionReferences>>,
    /// What the hub keeps about a session, dropped with it.
    forgetters: Forgetters,
    deletes: deletes::Deletes,
    /// Keeps a session from expiring while its handoff is written.
    holds: Holds,
    /// The linked machines, for a search or History that asks them too.
    linked: Arc<OnceLock<Routes>>,
}

/// What came of deleting a session for its age.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Expired {
    Deleted,
    /// It runs, or somebody needs it; nothing was touched.
    Kept,
}
/// Asked last before the engine deletes it: whether it may still go.
pub(super) type MayGo = futures_util::future::BoxFuture<'static, Result<bool>>;
/// Deletes a session for its age (`super::retention`).
pub(super) type Expire = Arc<
    dyn Fn(String, MayGo) -> futures_util::future::BoxFuture<'static, Result<Expired>>
        + Send
        + Sync,
>;
impl Controls {
    async fn request(&self, method: &str, path: String, payload: Option<Value>) -> Result<Value> {
        self.engine
            .request(Command::Request {
                method: method.into(),
                path,
                payload,
            })
            .await
    }
    fn generation(&self, id: &str) -> String {
        self.lifecycle
            .as_ref()
            .and_then(|l| l.generation(id))
            .unwrap_or_default()
    }
    async fn note(
        &self,
        id: &str,
        generation: &str,
        stamp: Option<u64>,
        patch: Value,
    ) -> Result<()> {
        if let Some(lifecycle) = &self.lifecycle {
            if !generation.is_empty() {
                if !lifecycle.note_live_control(id, generation, &patch).await? {
                    return Ok(());
                }
            } else if lifecycle.contains(id) {
                return Ok(());
            }
        }
        let snapshot = {
            let mut rows = self.rows.write().unwrap();
            let Some(row) = rows.get_mut(id) else {
                return Ok(());
            };
            if SessionRow::new(row).status_ended() || SessionRow::new(row).is_remote() {
                return Ok(());
            }
            if !self.confirmed.confirm(row, stamp, &patch) {
                return Ok(());
            }
            row.clone()
        };
        self.hub
            .publish(Event::new("sessions.snapshot", "brain", snapshot))?;
        Ok(())
    }
    /// The launch generation of a session whose process has ended and which
    /// this hub launched: a model or effort picked now is kept for its next
    /// start. `None` for a live session, and for one with no launch here.
    fn stopped_launch(&self, id: &str) -> Option<String> {
        let record = self.lifecycle.as_ref()?.record(id)?;
        if record.forgotten() {
            return None;
        }
        let ended = match self.rows.read().unwrap().get(id) {
            Some(row) => SessionRow::new(row).ended(),
            None => matches!(record.phase, Phase::Stopped),
        };
        ended.then_some(record.generation)
    }
    /// Keep `patch` as what the stopped session `id` starts with next, and
    /// show it on its row now.
    async fn note_next_start(
        &self,
        id: &str,
        generation: &str,
        patch: Value,
        mut receipt: Value,
    ) -> Result<Value> {
        let kept = match &self.lifecycle {
            Some(lifecycle) => lifecycle.note_next_start(id, generation, &patch).await,
            None => Ok(false),
        };
        match kept {
            Ok(true) => {}
            Ok(false) => {
                return Ok(failed(
                    "the session is starting again; try once it is running",
                ));
            }
            Err(error) => return Ok(failed(error)),
        }
        receipt["disposition"] = NEXT_START.into();
        let snapshot = {
            let mut rows = self.rows.write().unwrap();
            // Resumed meanwhile: its own row says what it runs.
            rows.get_mut(id)
                .filter(|row| SessionRow::new(row).ended())
                .map(|row| {
                    confirmation::apply(row, &patch);
                    row.clone()
                })
        };
        let published = match snapshot {
            Some(row) => self
                .hub
                .publish(Event::new("sessions.snapshot", "brain", row))
                .map(|_| ()),
            None => Ok(()),
        };
        Ok(acknowledged(receipt, published))
    }
    async fn provider(&self, id: &str) -> String {
        self.provider_transport(id).await.0
    }
    /// `(provider, transport)` for a session: the live row first, then the
    /// daemon's own row. Unknown provider reads as Claude and unknown
    /// transport as PTY, the daemon's legacy defaults.
    async fn provider_transport(&self, id: &str) -> (String, String) {
        let field = |row: &Value, key: &str| {
            row[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let cached = self
            .rows
            .read()
            .unwrap()
            .get(id)
            .map(|row| (field(row, "provider"), field(row, "transport")));
        let (provider, transport) = match cached {
            Some((Some(provider), Some(transport))) => (Some(provider), Some(transport)),
            cached => {
                let fetched = self
                    .request("GET", format!("/sessions/{id}"), None)
                    .await
                    .ok();
                let (cached_provider, cached_transport) = cached.unwrap_or_default();
                (
                    cached_provider.or_else(|| fetched.as_ref().and_then(|r| field(r, "provider"))),
                    cached_transport
                        .or_else(|| fetched.as_ref().and_then(|r| field(r, "transport"))),
                )
            }
        };
        (
            provider.unwrap_or_else(|| "claude".into()),
            transport.unwrap_or_else(|| "pty".into()),
        )
    }
    /// Names each row's parent session (`parentSessionId`) where the hub
    /// knows the lineage: the launch record it kept, else the live row.
    /// History itself stores none, so rows without either stay unmarked.
    fn stamp_parents<'a>(&self, rows: impl Iterator<Item = &'a mut Value>) {
        let records = self
            .lifecycle
            .as_ref()
            .map(|l| l.records())
            .unwrap_or_default();
        let live = self.rows.read().unwrap();
        for row in rows {
            let Some(id) = SessionRow::new(row).id_wire() else {
                continue;
            };
            let parent = [
                records.get(id).map(|r| &r.metadata["parentSessionId"]),
                live.get(id).map(|r| &r["parentSessionId"]),
            ]
            .into_iter()
            .flatten()
            .find_map(|v| v.as_str().filter(|p| !p.is_empty() && *p != id))
            .map(str::to_owned);
            if let Some(parent) = parent {
                row["parentSessionId"] = parent.into();
            }
        }
    }
    /// The display name precedence shared by recents and history: launch
    /// label, then the user's cwd rename, then the hub's automatic title.
    fn namer(&self) -> impl Fn(&str, &str) -> String + use<> {
        let names = if self.config.is_absolute() {
            crate::services::accounts::profile_accounts::read(&self.config.join("tui-names.json"))
        } else {
            Value::Null
        };
        let records = self
            .lifecycle
            .as_ref()
            .map(|l| l.records())
            .unwrap_or_default();
        move |id, cwd| {
            let named = |value: &Value| {
                value
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
            };
            let record = records.get(id);
            record
                .and_then(|r| named(&r.metadata["label"]))
                .or_else(|| named(&names[cwd]))
                .or_else(|| record.and_then(|r| named(&r.metadata["autoTitle"]["title"])))
                .unwrap_or_default()
        }
    }
    /// `sessions.recent`: the daemon's rows, then older ones from History.
    async fn recent(&self, _: NoParams) -> Result<Value> {
        let mut raw = self
            .request(
                "GET",
                "/sessions?state_only=true&include_archived=true&include_empty=true".into(),
                None,
            )
            .await
            .unwrap_or(json!([]));
        // Older sessions come from the permanent history store: claudemon
        // drops stopped rows from memory after seven days, History keeps
        // them. In-memory rows win (they carry live state).
        if let (Some(rows), Ok(page)) = (
            raw.as_array_mut(),
            self.request("GET", format!("/history?limit={RECENT_HISTORY_PAGE}"), None)
                .await,
        ) {
            let known: std::collections::BTreeSet<String> = rows
                .iter()
                .filter_map(|row| row["session_id"].as_str().map(str::to_owned))
                .collect();
            rows.extend(
                page["sessions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|row| {
                        row["session_id"]
                            .as_str()
                            .is_some_and(|id| !known.contains(id))
                    })
                    .map(recent_history_row),
            );
        }
        // One proven never used is nothing to go back to. Asked for above so
        // that its history row does not bring it in.
        if let Some(rows) = raw.as_array_mut() {
            rows.retain(|row| row["never_written"] != true);
        }
        let name = self.namer();
        let mut rows = recent(&raw, |id, cwd| name(id, cwd));
        self.stamp_parents(rows.as_array_mut().into_iter().flatten());
        Ok(rows)
    }
    /// The other machines `caller` may ask through this hub.
    fn machines(&self, caller: &Caller) -> Option<&Routes> {
        self.linked.get().filter(|_| linked::may_ask(caller))
    }
    /// `sessions.history`: one page of the permanent history store, and with
    /// `linked` of those of the linked machines.
    async fn history_of(&self, caller: Caller, params: History) -> Result<Value> {
        let routes = self.machines(&caller);
        if !linked::asked(methods::SESSIONS_HISTORY, &params.linked)? {
            let mut reply = self.history(params).await?;
            reply["machines"] = linked::unasked(routes).into();
            return Ok(reply);
        }
        let from = linked::Cursors::parse(methods::SESSIONS_HISTORY, &params.cursor)?;
        // What no machine takes is not sent to one.
        let first = History {
            cursor: Value::Null,
            ..params
        };
        history_query(&first)?;
        let limit = first
            .limit
            .as_u64()
            .map_or(usize::MAX, |limit| limit as usize);
        let mut asked = json!({});
        for (key, value) in [
            ("limit", &first.limit),
            ("query", &first.query),
            ("cwd", &first.cwd),
        ] {
            if !value.is_null() {
                asked[key] = value.clone();
            }
        }
        let home = |cursor: String| {
            self.history(History {
                cursor: cursor.into(),
                ..first
            })
        };
        linked::history(routes, asked, limit, from, home).await
    }
    /// One page of this machine's history store.
    async fn history(&self, params: History) -> Result<Value> {
        let query = history_query(&params)?;
        let page = self
            .request("GET", format!("/history{query}"), None)
            .await?;
        let name = self.namer();
        let (hidden, sidebar) = match &self.open {
            Some(open) => (open.hidden_ids(), open.ids()),
            None => Default::default(),
        };
        let live = self.rows.read().unwrap().clone();
        let mut sessions: Vec<Value> = page["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| history_row(row, &name, &hidden, &sidebar, &live))
            .collect();
        self.stamp_parents(sessions.iter_mut());
        let mut reply = json!({ "sessions": sessions });
        if let Some(next) = page["next"].as_str().filter(|s| !s.is_empty()) {
            reply["next"] = next.into();
        }
        Ok(reply)
    }
    /// `sessions.search`: what was said in any session, the best matches first,
    /// and with `linked` on the linked machines too.
    async fn search_of(&self, caller: Caller, params: Search) -> Result<Value> {
        let routes = self.machines(&caller);
        if !linked::asked(methods::SESSIONS_SEARCH, &params.linked)? {
            let mut reply = self.search(params).await?;
            reply["machines"] = linked::unasked(routes).into();
            return Ok(reply);
        }
        let from = linked::Cursors::parse(methods::SESSIONS_SEARCH, &params.cursor)?;
        let first = Search {
            cursor: Value::Null,
            ..params
        };
        search_query(&first)?;
        let limit = search_limit(&first);
        let asked = json!({"query": first.query, "limit": limit});
        let home = |cursor: String| {
            self.search(Search {
                cursor: cursor.into(),
                ..first
            })
        };
        linked::search(routes, asked, limit, from, home).await
    }
    /// What was said here, with this hub's own session names applied.
    async fn search(&self, mut params: Search) -> Result<Value> {
        let references = references_from(&mut params)?;
        let query = search_query(&params)?;
        let mut reply = if params.cursor == SAID_ALL {
            json!({"query": params.query, "results": [], "truncated": false})
        } else {
            self.request("GET", format!("/search{query}"), None).await?
        };
        if let Some(from) = references {
            self.search_references(&params, from, &mut reply);
        }
        linked::cut(&mut reply, search_limit(&params));
        let name = self.namer();
        let records = self.lifecycle.as_ref().map(|l| l.records());
        let records = records.unwrap_or_default();
        for hit in reply["results"].as_array_mut().into_iter().flatten() {
            let (Some(id), cwd) = (
                hit["session_id"].as_str().map(str::to_owned),
                hit["cwd"].as_str().unwrap_or_default().to_owned(),
            ) else {
                continue;
            };
            // The task another agent gave it.
            let opening = hit.as_object_mut().and_then(|hit| hit.remove("opening"));
            if let (Some(opening), Some(record)) = (opening, records.get(&id))
                && opening
                    .as_str()
                    .is_some_and(|text| record.metadata[agent_task::KEY] == agent_task::mark(text))
            {
                hit["kind"] = "assistant".into();
            }
            let named = name(&id, &cwd);
            if !named.is_empty() {
                hit["title"] = named.into();
            }
        }
        Ok(reply)
    }
    /// `sessions.find`: every place one session's conversation says something,
    /// oldest first, as claudemon's `/sessions/:id/find` answers it.
    async fn find(&self, params: Find) -> Result<Value> {
        let id = session(&params.session_id);
        segment(id)?;
        let text = query_text(methods::SESSIONS_FIND, &params.query)?;
        let text: String = url::form_urlencoded::byte_serialize(text.as_bytes()).collect();
        let item = params.item.map(|item| format!("&item={item}"));
        let path = format!("/sessions/{id}/find?q={text}{}", item.unwrap_or_default());
        self.request("GET", path, None).await
    }
    /// Put the sessions whose attached tickets, pull requests or links match
    /// first in a search reply, one `reference` hit each, `from` that one on.
    /// What does not fit comes with the next page.
    fn search_references(&self, params: &Search, from: usize, reply: &mut Value) {
        let (Some(store), Some(text)) = (&self.references, params.query.as_str()) else {
            return;
        };
        let words = Words::new(text);
        let number = |word: &str| word.starts_with(|c: char| c.is_ascii_digit());
        if !words.is_enough() && !words.iter().any(number) {
            return;
        }
        let found = store.search(&words);
        if found.len() <= from {
            return;
        }
        let all = found.len();
        // They leave room for what was said.
        let fit = MAX_REFERENCE_HITS.min(search_limit(params).div_ceil(2));
        let to = all.min(from + fit);
        // The place after `shown` of them, and after `said` of what was said.
        let after = |shown: usize, said: &Value| match said.as_str() {
            said if shown < all => json!(format!("{REFERENCES}{shown}.{}", said.unwrap_or(""))),
            said => said.into(),
        };
        let start = [&reply["from"], &params.cursor]
            .into_iter()
            .find(|at| at.is_string());
        let start = start.cloned().unwrap_or_default();
        let results = reply["results"].as_array().cloned().unwrap_or_default();
        let rows = self.rows.read().unwrap();
        let mut hits: Vec<Value> = { found.into_iter().enumerate() }
            .take(to)
            .skip(from)
            .map(|(nth, (id, refs))| {
                let cwd = rows
                    .get(id.as_str())
                    .and_then(|row| row["cwd"].as_str().map(str::to_owned))
                    .or_else(|| {
                        results
                            .iter()
                            .find(|hit| hit["session_id"] == id.as_str())
                            .and_then(|hit| hit["cwd"].as_str().map(str::to_owned))
                    });
                let snippet = refs
                    .iter()
                    .map(|r| r.line())
                    .collect::<Vec<_>>()
                    .join("  ·  ");
                let at = refs.iter().map(|r| r.added_at).max().unwrap_or(0);
                json!({
                    "session_id": id,
                    "cwd": cwd,
                    "kind": "reference",
                    "snippet": snippet,
                    "timestamp": chrono::DateTime::from_timestamp_millis(at)
                        .map(|at| at.to_rfc3339()),
                    // What was said comes after these.
                    "cursor": after(nth + 1, &start),
                })
            })
            .collect();
        drop(rows);
        hits.extend(results.into_iter().map(|mut hit| {
            hit["cursor"] = after(to, &hit["cursor"]);
            hit
        }));
        if to < all {
            // Nothing more was said, but there are more of these.
            let end = match &reply["next"] {
                Value::Null => SAID_ALL.into(),
                next => next.clone(),
            };
            reply["next"] = after(to, &end);
            reply["truncated"] = true.into();
        }
        reply["results"] = Value::Array(hits);
    }
    /// What a live switch acts from: the session's launch generation and
    /// the confirmation stamp of its current row. The id must be one safe
    /// path segment.
    fn live(&self, id: &str) -> Result<(String, Option<u64>)> {
        segment(id)?;
        let generation = self.generation(id);
        let stamp = self
            .rows
            .read()
            .unwrap()
            .get(id)
            .and_then(|row| self.confirmed.observe(row));
        Ok((generation, stamp))
    }
    /// `sessions.setPermissionMode`.
    async fn set_permission_mode(&self, params: SetPermissionMode) -> Result<Value> {
        let id = session(&params.session_id);
        let (generation, stamp) = self.live(id)?;
        let mode = params.mode.as_deref().unwrap_or("");
        anyhow::ensure!(
            !mode.is_empty(),
            "sessions.setPermissionMode requires {{ sessionId, mode }}"
        );
        match self
            .request(
                "POST",
                format!("/sessions/{id}/permission-mode"),
                Some(json!({"mode":mode})),
            )
            .await
        {
            Err(error) => Ok(failed(error)),
            Ok(reply) => {
                let mode = reply["mode"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(mode);
                let bookkeeping = self
                    .note(
                        id,
                        &generation,
                        stamp,
                        json!({"settings":{"permissionMode":mode},"livePermissionMode":mode}),
                    )
                    .await;
                Ok(acknowledged(json!({"ok":true,"mode":mode}), bookkeeping))
            }
        }
    }
    /// `sessions.setEffort`.
    async fn set_effort(&self, params: SetEffort) -> Result<Value> {
        let id = session(&params.session_id);
        let effort = params.effort.as_deref().unwrap_or("").trim();
        if id.is_empty() || effort.is_empty() {
            return Ok(failed("requires a session and an effort level"));
        }
        let (generation, stamp) = self.live(id)?;
        if let Some(generation) = self.stopped_launch(id) {
            return self
                .note_next_start(
                    id,
                    &generation,
                    json!({"settings":{"effort":effort}}),
                    json!({"ok":true,"effort":effort}),
                )
                .await;
        }
        let (provider, transport) = self.provider_transport(id).await;
        let response = self
            .engine
            .request(effort_command(&provider, &transport, id, effort))
            .await;
        match response {
            Err(error) => Ok(failed(error)),
            Ok(value) if value["ok"] == false => {
                Ok(failed("this session can't take input right now (ended)"))
            }
            Ok(_) => {
                let bookkeeping = self
                    .note(
                        id,
                        &generation,
                        stamp,
                        json!({"settings":{"effort":effort}}),
                    )
                    .await;
                Ok(acknowledged(
                    json!({"ok":true,"effort":effort}),
                    bookkeeping,
                ))
            }
        }
    }
    /// `sessions.setModel`.
    async fn set_model(&self, params: SetModel) -> Result<Value> {
        let id = session(&params.session_id);
        if params.model().is_empty()
            && params.model_identity().is_empty()
            && params.context_window.is_null()
            && params.effort().is_empty()
        {
            bail!("sessions.setModel requires {{ sessionId, model and/or effort }}");
        }
        let (generation, stamp) = self.live(id)?;
        let provider = self.provider(id).await;
        let payload = match model_payload(&provider, &params) {
            Ok(payload) => payload,
            Err(error) => return Ok(failed(error)),
        };
        if let Some(generation) = self.stopped_launch(id) {
            let (receipt, patch) = model_receipt(&json!({}), &payload, params.effort());
            return self
                .note_next_start(id, &generation, patch.unwrap_or_default(), receipt)
                .await;
        }
        if self
            .rows
            .read()
            .unwrap()
            .get(id)
            .is_some_and(|row| SessionRow::new(row).ended())
        {
            return Ok(failed(
                "this session has ended and this hub did not start it; resume it, then change its model",
            ));
        }
        match self
            .request(
                "POST",
                format!("/sessions/{id}/model"),
                Some(payload.clone()),
            )
            .await
        {
            Err(error) => Ok(failed(error)),
            Ok(reply) => {
                let (result, patch) = model_receipt(&reply, &payload, params.effort());
                Ok(match patch {
                    Some(patch) => {
                        acknowledged(result, self.note(id, &generation, stamp, patch).await)
                    }
                    None => result,
                })
            }
        }
    }
    /// What the daemon digests: the session and, when the conversation came
    /// to it from other providers, the sessions it continues.
    fn handoff_payload(&self, id: &str, no_persist: bool) -> Value {
        json!({"no_persist":no_persist,"earlier":self.earlier(id)})
    }
    fn earlier(&self, id: &str) -> Vec<String> {
        earlier_sessions(id, |id| {
            let record = self.lifecycle.as_ref()?.record(id)?;
            record.metadata["continuesFrom"].as_str().map(str::to_owned)
        })
    }
    /// Keep what a handoff of `id` is written from.
    fn hold_chain(&self, id: &str) -> Result<super::wanted::Hold> {
        let earlier = self.earlier(id);
        let mut chain: Vec<&str> = earlier.iter().map(String::as_str).collect();
        chain.push(id);
        self.holds.hold(&chain)
    }
    /// `launch.handoffBrief`: the daemon's own digest of the session.
    async fn handoff_brief(&self, params: Target) -> Result<Value> {
        let id = session(&params.session_id);
        let _held = self.hold_chain(id)?;
        self.live(id)?;
        Ok(
            match self
                .request(
                    "POST",
                    format!("/sessions/{id}/handoff"),
                    Some(self.handoff_payload(id, false)),
                )
                .await
            {
                Ok(reply) => {
                    json!({"ok":true,"markdown":reply["markdown"],"path":reply["path"]})
                }
                Err(error) => failed(error),
            },
        )
    }
    /// `launch.handoffAgentBrief`.
    async fn handoff_agent_brief(&self, params: Target) -> Result<Value> {
        let id = session(&params.session_id);
        let _held = self.hold_chain(id)?;
        self.live(id)?;
        self.agent_brief(id).await
    }
    /// `launch.handoffSummaryBrief`.
    async fn handoff_summary_brief(&self, params: Target) -> Result<Value> {
        let id = session(&params.session_id);
        let _held = self.hold_chain(id)?;
        self.live(id)?;
        self.summary_brief(id).await
    }
    /// Why `id`'s agent does nothing more for what it was asked at `asked`:
    /// a turn since then ended in an error, or its session did. A turn that
    /// finished says nothing: the request may be the next one.
    async fn failed_since(&self, id: &str, asked: i64) -> Option<String> {
        use workspacer_kernel::turn::{TurnEnd, TurnOutcome};
        let row = self.request("GET", format!("/sessions/{id}"), None).await;
        let row = crate::services::sessions::snapshots::compat(row.ok()?);
        let turn = TurnEnd::read(&row["lastTurn"])
            .filter(|turn| turn.at >= asked && turn.outcome != TurnOutcome::Finished);
        if let Some(turn) = turn {
            return Some(turn.why().to_owned());
        }
        crate::services::sessions::agent_ops::ended(&row).then(|| "its session ended".into())
    }
    async fn agent_brief(&self, id: &str) -> Result<Value> {
        let asked = chrono::Utc::now().timestamp_millis();
        handoff::authored(
            &self.home,
            id,
            Duration::from_secs(150),
            Duration::from_secs(1),
            |instruction| async move {
                self.engine
                    .request(Command::Message {
                        id: id.into(),
                        text: instruction,
                        delivery: Default::default(),
                        sender: Default::default(),
                        images: Vec::new(),
                    })
                    .await
                    .map(|value| value["ok"] != false)
            },
            || async move { self.failed_since(id, asked).await },
            || async move {
                self.request(
                    "POST",
                    format!("/sessions/{id}/handoff"),
                    Some(self.handoff_payload(id, false)),
                )
                .await
            },
        )
        .await
    }
    /// A cheap model writes the brief from the digest and the conversation's
    /// tail; nothing is sent to the source, so its cold context stays cold.
    async fn summary_brief(&self, id: &str) -> Result<Value> {
        let digest = match self
            .request(
                "POST",
                format!("/sessions/{id}/handoff"),
                Some(self.handoff_payload(id, true)),
            )
            .await
        {
            Ok(reply) => text(&reply, "markdown").to_owned(),
            Err(error) => return Ok(failed(error)),
        };
        // The tail is an enrichment: the digest alone still makes a brief.
        let items = self
            .request(
                "GET",
                format!("/sessions/{id}/conversation?limit={}", summary::TAIL_ITEMS),
                None,
            )
            .await
            .ok()
            .and_then(|reply| reply["items"].as_array().cloned())
            .unwrap_or_default();
        let provider = self.provider(id).await;
        summary::summarized(
            &self.home,
            id,
            &digest,
            &items,
            summary::DEADLINE,
            |prompt| async move {
                match &self.utilities {
                    Some(utilities) => {
                        let outcome = utilities.summarize_handoff(&provider, &prompt).await;
                        summary::Attempt {
                            provider: outcome.provider,
                            model: outcome.model,
                            text: outcome.text,
                        }
                    }
                    None => summary::Attempt {
                        provider,
                        model: None,
                        text: Err("unsupported"),
                    },
                }
            },
            || async move {
                self.request(
                    "POST",
                    format!("/sessions/{id}/handoff"),
                    Some(self.handoff_payload(id, false)),
                )
                .await
            },
        )
        .await
    }
}
/// The live effort switch. Only a Claude PTY session takes the interactive
/// `/effort <level>` command, typed into its TUI. Every managed session —
/// Claude stream included — switches through the daemon's settings endpoint:
/// the Claude stream driver turns it into the CLI's `apply_flag_settings
/// {effortLevel}` control request (applied from the next turn) instead of a
/// chat message. A `/effort` chat message on a stream session queues behind a
/// running turn, echoes a command card, and its only confirmation is a
/// synthetic local-command reply the stream view drops — so it was neither
/// prompt nor observable.
fn effort_command(provider: &str, transport: &str, id: &str, effort: &str) -> Command {
    if provider == "claude" && transport != "stream" {
        Command::Message {
            id: id.into(),
            text: format!("/effort {effort}"),
            delivery: Default::default(),
            sender: Default::default(),
            images: Vec::new(),
        }
    } else {
        Command::Request {
            method: "POST".into(),
            path: format!("/sessions/{id}/model"),
            payload: Some(json!({"effort":effort})),
        }
    }
}
fn model_receipt(reply: &Value, payload: &Value, effort: &str) -> (Value, Option<Value>) {
    let model = reply["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| text(payload, "model"));
    let selection = owner_selection(reply, payload);
    let mut result = json!({"ok":true});
    if !model.is_empty() {
        result["model"] = model.into();
    }
    if let Some(selection) = &selection {
        result["requestedSelection"] = selection.clone();
    }
    let patch = if reply["queued"] == true {
        result["queued"] = true.into();
        None
    } else {
        let mut patch = json!({"settings":{}});
        if !model.is_empty() {
            patch["settings"]["model"] = model.into();
        }
        if !effort.is_empty() {
            patch["settings"]["effort"] = effort.into();
        }
        if let Some(selection) = selection {
            patch["requestedSelection"] = selection;
        }
        Some(patch)
    };
    if !text(reply, "disposition").is_empty() {
        result["disposition"] = reply["disposition"].clone();
    }
    (result, patch)
}
fn owner_selection(reply: &Value, payload: &Value) -> Option<Value> {
    let (source, model_key) = match reply.get("requested_selection").filter(|v| v.is_object()) {
        Some(source) => (source, "model"),
        None if payload["model_identity"].is_string() => (payload, "model_identity"),
        None => return None,
    };
    let mut selection = json!({});
    if let Some(model) = source.get(model_key) {
        selection["model"] = model.clone();
    }
    if let Some(window) = source.get("context_window") {
        selection["contextWindow"] = window.clone();
    }
    Some(selection)
}
fn model_payload(provider: &str, p: &SetModel) -> Result<Value> {
    let model = p.model();
    let identity = p.model_identity();
    let effort = p.effort();
    if model.trim().is_empty()
        && identity.trim().is_empty()
        && p.context_window.is_null()
        && effort.is_empty()
    {
        bail!("empty-model")
    }
    let window = if p.context_window.is_null() {
        None
    } else {
        Some(
            p.context_window
                .as_u64()
                .filter(|v| *v > 0)
                .ok_or_else(|| anyhow::anyhow!("invalid-context-window"))?,
        )
    };
    let selection = crate::model_selection::normalize_model_input(
        provider,
        (!model.is_empty()).then_some(model),
        (!identity.is_empty()).then_some(identity),
        window,
    )
    .map_err(|e| anyhow::anyhow!(e.code()))?;
    let mut result = json!({});
    if !effort.is_empty() {
        result["effort"] = effort.into();
    }
    if let Some(selection) = selection {
        result["model"] = selection.legacy_model.into();
        result["model_identity"] = selection.selection.model.into();
        if let Some(window) = selection.selection.context_window {
            result["context_window"] = window.into();
        }
    } else if let Some(window) = window {
        result["context_window"] = window.into();
    }
    Ok(result)
}
/// History rows merged into `sessions.recent` (beyond claudemon's memory).
const RECENT_HISTORY_PAGE: usize = 200;
const MAX_HISTORY_LIMIT: u64 = 200;

/// A history row in the in-memory row shape `recent` reads.
fn recent_history_row(row: &Value) -> Value {
    let mut out = json!({});
    for key in [
        "session_id",
        "cwd",
        "mode",
        "provider",
        "transport",
        "updated_at",
        "started_at",
    ] {
        if row[key].is_string() {
            out[key] = row[key].clone();
        }
    }
    out
}

/// `sessions.history` params as claudemon's `/history` query string.
fn history_query(p: &History) -> Result<String> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    fn optional<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>> {
        match value {
            Value::Null => Ok(None),
            Value::String(value) => Ok(Some(value.as_str())),
            _ => bail!("sessions.history: {key} must be text"),
        }
    }
    if let Some(cursor) = optional(&p.cursor, "cursor")?.filter(|s| !s.is_empty()) {
        let (at, id) = cursor
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("sessions.history: invalid cursor"))?;
        anyhow::ensure!(
            cursor.len() <= 160
                && !at.is_empty()
                && at.bytes().all(|b| b.is_ascii_digit() || b == b'-')
                && segment(id).is_ok(),
            "sessions.history: invalid cursor"
        );
        query.append_pair("before", cursor);
    }
    match &p.limit {
        Value::Null => {}
        value => {
            let limit = value
                .as_u64()
                .filter(|n| (1..=MAX_HISTORY_LIMIT).contains(n))
                .ok_or_else(|| {
                    anyhow::anyhow!("sessions.history: limit must be 1-{MAX_HISTORY_LIMIT}")
                })?;
            query.append_pair("limit", &limit.to_string());
        }
    }
    for (value, key, wire, max) in [(&p.query, "query", "q", 200), (&p.cwd, "cwd", "cwd", 4096)] {
        if let Some(value) = optional(value, key)?.filter(|s| !s.is_empty()) {
            anyhow::ensure!(
                value.len() <= max && !value.chars().any(char::is_control),
                "sessions.history: invalid {key}"
            );
            query.append_pair(wire, value);
        }
    }
    let query = query.finish();
    Ok(if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    })
}

const MAX_SEARCH_LIMIT: u64 = 100;
/// Matches when nobody says how many, as the engine has it.
const DEFAULT_SEARCH_LIMIT: u64 = 30;

fn search_limit(p: &Search) -> usize {
    p.limit.as_u64().unwrap_or(DEFAULT_SEARCH_LIMIT) as usize
}

/// Sessions a page of a search lists for their attached references.
const MAX_REFERENCE_HITS: usize = 10;
/// Before the engine's cursor while there are more of them: how many were
/// listed.
const REFERENCES: char = 'r';
/// In the place of the engine's cursor when it has no more.
const SAID_ALL: &str = "-";

/// Which attached reference a page of a search begins at, taken out of its
/// cursor; `None` when all were listed.
fn references_from(params: &mut Search) -> Result<Option<usize>> {
    let Some(cursor) = params.cursor.as_str().filter(|cursor| !cursor.is_empty()) else {
        return Ok(Some(0));
    };
    let Some(rest) = cursor.strip_prefix(REFERENCES) else {
        return Ok(None);
    };
    let (from, said) = rest.split_once('.').unwrap_or((rest, ""));
    let from = { from.parse() }.map_err(|_| anyhow::anyhow!("sessions.search: invalid cursor"))?;
    params.cursor = said.into();
    Ok(Some(from))
}

/// What `method` is to look for, trimmed.
fn query_text<'a>(method: &str, query: &'a Value) -> Result<&'a str> {
    let text = query
        .as_str()
        .map(str::trim)
        .ok_or_else(|| anyhow::anyhow!("{method}: query must be text"))?;
    anyhow::ensure!(
        text.len() <= 200 && !text.chars().any(char::is_control),
        "{method}: invalid query"
    );
    Ok(text)
}

/// `sessions.search` params as claudemon's `/search` query string.
fn search_query(p: &Search) -> Result<String> {
    let text = query_text(methods::SESSIONS_SEARCH, &p.query)?;
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("q", text);
    match &p.cursor {
        Value::Null => {}
        Value::String(cursor) if cursor.is_empty() => {}
        Value::String(cursor) if cursor.len() <= 200 => {
            query.append_pair("cursor", cursor);
        }
        _ => bail!("sessions.search: invalid cursor"),
    }
    match &p.limit {
        Value::Null => {}
        value => {
            let limit = value
                .as_u64()
                .filter(|n| (1..=MAX_SEARCH_LIMIT).contains(n))
                .ok_or_else(|| {
                    anyhow::anyhow!("sessions.search: limit must be 1-{MAX_SEARCH_LIMIT}")
                })?;
            query.append_pair("limit", &limit.to_string());
        }
    }
    Ok(format!("?{}", query.finish()))
}

/// One claudemon history row as a `sessions.history` row: the recent-row
/// shape plus Hide/sidebar state and the permanent record's fields. A live
/// session reports its live mode (the store only records it as stopped).
fn history_row(
    row: &Value,
    name: &impl Fn(&str, &str) -> String,
    hidden: &std::collections::BTreeSet<String>,
    sidebar: &std::collections::BTreeSet<String>,
    live: &crate::services::sessions::row::SessionRows,
) -> Option<Value> {
    let id = row["session_id"].as_str().filter(|id| !id.is_empty())?;
    let field = |key: &str, fallback: &str| {
        row[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback)
            .to_owned()
    };
    let millis = |key: &str| {
        row[key]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.timestamp_millis())
    };
    let seconds = |key: &str| row[key].as_i64().map(|s| s.saturating_mul(1000));
    let mode = live
        .get(id)
        .and_then(|row| row.get("mode").and_then(Value::as_str))
        .filter(|mode| !mode.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| field("mode", "stopped"));
    let model = row["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| row["requested_model"].as_str())
        .unwrap_or("");
    let mut out = json!({
        "sessionId": id,
        "provider": field("provider", "claude"),
        "cwd": text(row, "cwd"),
        "mode": mode,
        "transport": field("transport", "pty"),
        "archived": row["archived"] == true,
        "updatedAt": millis("updated_at").or_else(|| seconds("last_event_at")).unwrap_or(0),
        "startedAt": millis("started_at").or_else(|| seconds("created_at")).unwrap_or(0),
        "name": name(id, text(row, "cwd")),
        "title": text(row, "title"),
        "model": model,
        "hidden": hidden.contains(id),
        "onSidebar": sidebar.contains(id),
        "transcriptCopy": row["transcript_copy"] == true,
    });
    if let Some(ended) = seconds("ended_at") {
        out["endedAt"] = ended.into();
    }
    if let Some(prompt) = row["first_prompt"].as_str().filter(|s| !s.is_empty()) {
        out["firstPrompt"] = prompt.into();
    }
    for (wire, key) in [("userPrompts", "user_prompts"), ("toolCalls", "tool_calls")] {
        if let Some(count) = row[key].as_u64() {
            out[wire] = count.into();
        }
    }
    Some(out)
}
fn recent(raw: &Value, name: impl Fn(&str, &str) -> String) -> Value {
    let Some(source) = raw.as_array() else {
        return json!([]);
    };
    // The legacy typed daemon decoder rejects the whole malformed response;
    // do not manufacture resumable rows by coercing known scalar fields.
    if source.iter().any(|row| {
        !row.is_null()
            && (!row.is_object()
                || [
                    "session_id",
                    "cwd",
                    "mode",
                    "provider",
                    "transport",
                    "updated_at",
                    "started_at",
                ]
                .iter()
                .any(|key| !row[*key].is_null() && !row[*key].is_string())
                || (!row["archived"].is_null() && !row["archived"].is_boolean()))
    }) {
        return json!([]);
    }
    let millis = |value: &Value| {
        value
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.timestamp_millis())
            .unwrap_or(0)
    };
    let mut rows=raw.as_array().into_iter().flatten().filter(|r|!text(r,"session_id").is_empty()&&!text(r,"session_id").starts_with("agent-")).map(|r|{
        let default=|key:&str,fallback:&str|r[key].as_str().filter(|s|!s.is_empty()).unwrap_or(fallback).to_owned();
        json!({"sessionId":r["session_id"],"provider":default("provider","claude"),"cwd":text(r,"cwd"),"mode":default("mode","unknown"),"transport":default("transport","pty"),"archived":r["archived"]==true,"updatedAt":millis(&r["updated_at"]),"startedAt":millis(&r["started_at"]),"name":name(text(r,"session_id"),text(r,"cwd")),"title":"","model":""})
    }).collect::<Vec<_>>();
    rows.sort_by_key(|r| std::cmp::Reverse(r["updatedAt"].as_i64().unwrap_or(0)));
    json!(rows)
}
/// Register one live-control method as a typed handler.
#[track_caller]
fn route<P, F, Fut>(
    registrar: &mut crate::Registrar,
    method: &'static str,
    service: &Arc<Controls>,
    handler: F,
) where
    P: DeserializeOwned + Send + 'static,
    F: Fn(Arc<Controls>, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    let service = service.clone();
    registrar.typed(method, move |_, params| handler(service.clone(), params));
}
/// The live controls over the shared services, on a hub with an engine.
fn controls(services: &crate::services::Services) -> Option<Controls> {
    let engine = services.host.engine.clone()?;
    Some(Controls {
        engine,
        confirmed: services.confirmed_controls.clone(),
        lifecycle: services.lifecycle.clone(),
        rows: services.session_snapshots.clone(),
        proxies: services.remote_proxy_snapshots.clone(),
        open: services.session_open(),
        hub: services.handle.clone(),
        home: services.host.home_dir.clone().unwrap_or_default(),
        config: services.host.config_dir.clone().unwrap_or_default(),
        utilities: services.provider_utilities.clone(),
        references: services.session_references(),
        forgetters: services.forgetters.clone(),
        deletes: Default::default(),
        holds: services.wanted.holds.clone(),
        linked: services.linked_machines.clone(),
    })
}
/// Registers the handoff briefs, which are Launch's (`launch::install`
/// calls this inside its context) but composed here from the live session.
pub(crate) fn install_handoff_briefs(
    registrar: &mut crate::Registrar,
    services: &crate::services::Services,
) {
    let Some(service) = controls(services).map(Arc::new) else {
        return;
    };
    route(
        registrar,
        methods::LAUNCH_HANDOFF_BRIEF,
        &service,
        |s, p| async move { s.handoff_brief(p).await },
    );
    route(
        registrar,
        methods::LAUNCH_HANDOFF_AGENT_BRIEF,
        &service,
        |s, p| async move { s.handoff_agent_brief(p).await },
    );
    route(
        registrar,
        methods::LAUNCH_HANDOFF_SUMMARY_BRIEF,
        &service,
        |s, p| async move { s.handoff_summary_brief(p).await },
    );
}
/// Registers the live controls, and with them what deletes old chats.
pub(crate) fn install(registrar: &mut crate::Registrar, services: &crate::services::Services) {
    let Some(mut service) = controls(services) else {
        return;
    };
    let unfinished = services.host.data_dir.as_ref();
    service.deletes = deletes::Deletes::open(unfinished.map(|d| d.join("session-deletes.json")));
    if service.home.is_absolute() {
        let home = Arc::new(service.home.clone());
        services
            .forgetters
            .add_blocking("its handoff briefs", &home, |home, id| {
                handoff::forget(home, id)
            });
    }
    let service = Arc::new(service);
    let expiring = service.clone();
    super::retention::install(
        registrar,
        services,
        Arc::new(move |id, may_go| {
            let controls = expiring.clone();
            Box::pin(async move { controls.expire(&id, may_go).await })
        }),
    );
    let (finishing, hub) = (Arc::downgrade(&service), services.handle.clone());
    tokio::spawn(async move {
        if let Err(error) = deletes::finish(finishing, hub).await {
            eprintln!("unfinished deletes are not tried again: {error:#}");
        }
    });
    route(
        registrar,
        methods::SESSIONS_SET_MODEL,
        &service,
        |s, p| async move { s.set_model(p).await },
    );
    route(
        registrar,
        methods::SESSIONS_SET_EFFORT,
        &service,
        |s, p| async move { s.set_effort(p).await },
    );
    route(
        registrar,
        methods::SESSIONS_SET_PERMISSION_MODE,
        &service,
        |s, p| async move { s.set_permission_mode(p).await },
    );
    route(
        registrar,
        methods::SESSIONS_RECENT,
        &service,
        |s, p| async move { s.recent(p).await },
    );
    let of = service.clone();
    registrar.typed(methods::SESSIONS_HISTORY, move |caller, params| {
        let of = of.clone();
        async move { of.history_of(caller, params).await }
    });
    let of = service.clone();
    registrar.typed(methods::SESSIONS_SEARCH, move |caller, params| {
        let of = of.clone();
        async move { of.search_of(caller, params).await }
    });
    route(
        registrar,
        methods::SESSIONS_FIND,
        &service,
        |s, p| async move { s.find(p).await },
    );
    route(
        registrar,
        methods::SESSIONS_FORGET,
        &service,
        |s, p| async move { s.forget(p).await },
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Options;
    use crate::runtime::params::parse;
    #[test]
    fn canonical_live_selection_does_not_default_codex_window_or_send_empty_model() {
        assert_eq!(
            model_payload("codex", &parse(json!({"effort":" high "})).unwrap()).unwrap(),
            json!({"effort":"high"})
        );
        assert_eq!(
            model_payload("claude", &parse(json!({"model":"opus[1m]"})).unwrap()).unwrap(),
            json!({"model":"opus[1m]","model_identity":"opus","context_window":1_000_000})
        );
        assert!(model_payload("claude", &parse(json!({"model":" "})).unwrap()).is_err());
        assert!(
            model_payload(
                "claude",
                &parse(json!({"model":"opus","modelIdentity":"sonnet"})).unwrap()
            )
            .is_err()
        );
    }
    #[test]
    fn accepted_owner_selection_preserves_unknown_window_absence_and_explicit_null() {
        assert_eq!(
            owner_selection(
                &json!({"requested_selection":{"model":"owner"}}),
                &json!({"model_identity":"request","context_window":1000000})
            ),
            Some(json!({"model":"owner"}))
        );
        assert_eq!(
            owner_selection(
                &json!({"requested_selection":{"model":"owner","context_window":null}}),
                &json!({})
            ),
            Some(json!({"model":"owner","contextWindow":null}))
        );
        assert_eq!(
            owner_selection(&json!({}), &json!({"model_identity":"request"})),
            Some(json!({"model":"request"}))
        );
        for invalid in ["opus\n/help", "opus\u{001b}[201~/help"] {
            assert!(model_payload("claude", &parse(json!({"model":invalid})).unwrap()).is_err());
        }
        assert_eq!(
            model_payload(
                "claude",
                &parse(json!({"model":"opus","effort":"  \t "})).unwrap()
            )
            .unwrap(),
            json!({"model":"opus","model_identity":"opus"})
        );
    }
    #[test]
    fn effort_uses_provider_route_and_queued_model_ack_cannot_become_live_metadata() {
        match effort_command("claude", "pty", "s1", "high") {
            Command::Message { id, text, .. } => {
                assert_eq!(id, "s1");
                assert_eq!(text, "/effort high");
            }
            _ => panic!("Claude PTY effort must be a normal queued slash message"),
        }
        for (provider, transport) in [("codex", "stream"), ("claude", "stream")] {
            match effort_command(provider, transport, "s2", "xhigh") {
                Command::Request {
                    method,
                    path,
                    payload,
                } => {
                    assert_eq!(method, "POST");
                    assert_eq!(path, "/sessions/s2/model");
                    assert_eq!(payload, Some(json!({"effort":"xhigh"})));
                }
                _ => panic!("{provider} {transport} effort must use the settings endpoint"),
            }
        }
        let payload = json!({"model":"opus","model_identity":"opus","effort":"high"});
        let owner = json!({"model":"accepted","requested_selection":{"model":"accepted","context_window":1000000},"queued":true,"disposition":"queued"});
        let (result, patch) = model_receipt(&owner, &payload, "high");
        assert_eq!(
            result,
            json!({"ok":true,"model":"accepted","requestedSelection":{"model":"accepted","contextWindow":1000000},"queued":true,"disposition":"queued"})
        );
        assert!(
            patch.is_none(),
            "queued acknowledgment must never note a live switch"
        );
        let mut owner = owner;
        owner["queued"] = false.into();
        let (_, patch) = model_receipt(&owner, &payload, "high");
        assert_eq!(
            patch.unwrap(),
            json!({"settings":{"model":"accepted","effort":"high"},"requestedSelection":{"model":"accepted","contextWindow":1000000}})
        );
    }
    #[test]
    fn recents_preserve_archived_history_and_unknown_cost() {
        let rows = recent(
            &json!([{"session_id":"old","archived":true},{"session_id":"new","updated_at":"2026-09-28T12:00:00Z","cwd":"/repo"},{"session_id":"agent-pending"}]),
            |id, _| id.into(),
        );
        assert_eq!(rows.as_array().unwrap().len(), 2);
        assert_eq!(rows[0]["sessionId"], "new");
        assert_eq!(rows[0]["provider"], "claude");
        assert_eq!(rows[1]["archived"], true);
        assert!(rows[0].get("costUSD").is_none());
        assert_eq!(rows[0]["title"], "");
    }
    #[test]
    fn recent_response_types_defaults_and_stable_timestamp_order_match_daemon_contract() {
        let raw = json!([
            {"session_id":"first-tie","updated_at":"2026-09-29T00:00:00.123456789Z","started_at":"2026-09-28T00:00:00Z","cwd":"/work","provider":"codex","transport":"stream","mode":"stopped","archived":true},
            {"session_id":"second-tie","updated_at":"2026-09-29T00:00:00.123999999Z"},
            {"session_id":"invalid-time","updated_at":"bad"},
            {"session_id":"missing-time"},
            {"session_id":"agent-synthetic"}, null, {}
        ]);
        let rows = recent(&raw, |id, cwd| {
            if id == "first-tie" {
                format!("Label {cwd}")
            } else {
                String::new()
            }
        });
        let ids: Vec<_> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            ["first-tie", "second-tie", "invalid-time", "missing-time"]
        );
        assert_eq!(rows[0]["provider"], "codex");
        assert_eq!(rows[0]["transport"], "stream");
        assert_eq!(rows[0]["name"], "Label /work");
        assert_eq!(rows[0]["updatedAt"], rows[1]["updatedAt"]);
        assert_eq!(rows[1]["mode"], "unknown");
        assert_eq!(rows[1]["transport"], "pty");
        assert_eq!(rows[1]["startedAt"], 0);
        for row in rows.as_array().unwrap() {
            assert!(row.get("costUSD").is_none() && row.get("billedTokens").is_none());
            assert_eq!(row["model"], "");
            assert_eq!(row["title"], "");
        }
        for key in [
            "session_id",
            "cwd",
            "mode",
            "provider",
            "transport",
            "updated_at",
            "started_at",
            "archived",
        ] {
            let mut malformed = raw.clone();
            malformed[1][key] = json!(42);
            assert_eq!(recent(&malformed, |_, _| String::new()), json!([]), "{key}");
        }
        assert_eq!(recent(&json!({}), |_, _| String::new()), json!([]));
    }
    #[test]
    fn earlier_sessions_walk_the_whole_switch_chain_oldest_first() {
        let links = |pairs: &'static [(&str, &str)]| {
            move |id: &str| {
                pairs
                    .iter()
                    .find(|(from, _)| *from == id)
                    .map(|(_, to)| to.to_string())
            }
        };
        assert_eq!(
            earlier_sessions("c", links(&[("c", "b"), ("b", "a")])),
            ["a", "b"]
        );
        assert!(earlier_sessions("a", links(&[])).is_empty());
        // A loop, an empty link and a path-shaped id each end the walk.
        assert_eq!(
            earlier_sessions("b", links(&[("b", "a"), ("a", "b")])),
            ["a"]
        );
        assert!(earlier_sessions("a", links(&[("a", "")])).is_empty());
        assert!(earlier_sessions("a", links(&[("a", "../x")])).is_empty());
    }
    #[tokio::test]
    async fn manual_hook_rows_keep_confirmed_controls_until_the_observed_life_ends() -> Result<()> {
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        let _single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )?;
        let ready = engine.ready().await?;
        let mut options = Options::default();
        options.engine = Some(engine.client());
        let confirmed = options.confirmed_controls.clone();
        let rows = options.session_snapshots.clone();
        let hub = crate::Hub::start(options)?;
        hub.ready().await?;
        let client = crate::client::Client::connect(&hub.handle()).await?;
        let mut events = client.events();
        client.topics(["sessions.snapshot".into()].into()).await?;
        let controls = Controls {
            engine: engine.client(),
            confirmed,
            lifecycle: None,
            rows: rows.clone(),
            proxies: Default::default(),
            open: None,
            hub: hub.handle(),
            home: dir.path().into(),
            config: dir.path().into(),
            utilities: None,
            references: None,
            forgetters: Default::default(),
            deletes: Default::default(),
            holds: Default::default(),
            linked: Default::default(),
        };
        for invalid in ["../../outside".to_owned(), String::new(), "a".repeat(129)] {
            let target = || parse(json!({"sessionId":invalid.clone()}));
            assert!(controls.handoff_agent_brief(target()?).await.is_err());
            assert!(controls.handoff_summary_brief(target()?).await.is_err());
        }
        // No conversation: nothing to summarize, and no model is asked.
        let unknown = controls
            .handoff_summary_brief(parse(json!({"sessionId":"unknown"}))?)
            .await?;
        assert_eq!(unknown["ok"], false, "{unknown}");
        assert!(
            !dir.path().join(".workspacer/handoffs").exists(),
            "invalid session identity must be refused before preparing a target"
        );
        assert_eq!(controls.set_effort(parse(json!({}))?).await?["ok"], false);
        assert!(
            controls
                .set_model(parse(json!({"sessionId":"manual"}))?)
                .await
                .is_err()
        );
        let http = reqwest::Client::new();
        for event in ["SessionStart", "Stop"] {
            http.post(format!("http://{}/hook", ready.hook_addr))
                .json(&json!({"hook_event_name":event,"session_id":"manual","cwd":dir.path()}))
                .send()
                .await?
                .error_for_status()?;
        }
        // Wait for the projection of the LAST hook: SessionStart alone already
        // reads idle, and the Stop refresh landing after the lineage below is
        // written would replace the row and drop it.
        tokio::time::timeout(Duration::from_secs(3), async {
            while rows
                .read()
                .unwrap()
                .get("manual")
                .is_none_or(|r| r["ambientState"] != "idle" || r["last_event"] != "Stop")
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        // Lineage the hub knows rides on the row; a self-parent never does.
        let parented = |parent: &str| {
            if let Some(row) = rows.write().unwrap().get_mut("manual") {
                row["parentSessionId"] = json!(parent);
            }
        };
        parented("manual");
        let own = controls.recent(parse(json!({}))?).await?;
        assert!(
            own.as_array()
                .unwrap()
                .iter()
                .all(|row| row.get("parentSessionId").is_none()),
            "{own}"
        );
        parented("boss");
        let history = controls
            .recent(parse(json!({"limit":0,"cwd":"ignored-caller-path"}))?)
            .await?;
        let manual = history
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["sessionId"] == "manual")
            .unwrap();
        assert_eq!(manual["provider"], "claude");
        assert_eq!(manual["parentSessionId"], "boss");
        assert!(manual.get("costUSD").is_none() && manual.get("billedTokens").is_none());
        let cwd = manual["cwd"].as_str().unwrap();
        std::fs::write(
            dir.path().join("tui-names.json"),
            serde_json::to_vec(&json!({cwd:"Renamed project"}))?,
        )?;
        let history = controls.recent(parse(json!({}))?).await?;
        assert_eq!(
            history
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["sessionId"] == "manual")
                .unwrap()["name"],
            "Renamed project"
        );
        // The engine has no paid provider. Exercise the exact bookkeeping seam
        // reached after an accepted control ACK against its real manual row.
        let stamp = controls.confirmed.observe(&rows.read().unwrap()["manual"]);
        controls
            .note(
                "manual",
                "",
                stamp,
                json!({"settings":{"effort":"high","model":"opus"},"livePermissionMode":"plan"}),
            )
            .await?;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if events
                    .recv()
                    .await?
                    .data
                    .is_some_and(|r| r["liveEffort"] == "high")
                {
                    return Ok::<_, anyhow::Error>(());
                }
            }
        })
        .await??;
        let previous_update = rows.read().unwrap()["manual"]["updated_at"].clone();
        for event in ["UserPromptSubmit", "Stop"] {
            http.post(format!("http://{}/hook", ready.hook_addr))
                .json(&json!({"hook_event_name":event,"session_id":"manual","cwd":dir.path()}))
                .send()
                .await?
                .error_for_status()?;
        }
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let row = client
                    .call("sessions.snapshot", json!({"sessionId":"manual"}))
                    .await?;
                if row["ambientState"] == "idle"
                    && row["liveEffort"] == "high"
                    && row["updated_at"] != previous_update
                {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await??;
        http.post(format!("http://{}/hook", ready.hook_addr))
            .json(&json!({"hook_event_name":"SessionStart","session_id":"manual","cwd":dir.path()}))
            .send()
            .await?
            .error_for_status()?;
        tokio::time::timeout(Duration::from_secs(3), async {
            while rows
                .read()
                .unwrap()
                .get("manual")
                .is_none_or(|r| r.get("liveEffort").is_some())
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        controls
            .note("manual", "", stamp, json!({"settings":{"effort":"low"}}))
            .await?;
        assert!(
            rows.read().unwrap()["manual"].get("liveEffort").is_none(),
            "late ACK cannot bind a restarted manual session"
        );
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;
    use crate::Options;
    use crate::runtime::params::parse;

    #[test]
    fn search_params_map_to_the_daemon_query_and_reject_bad_input() {
        assert_eq!(
            search_query(&parse(json!({"query":"  flaky test ","limit":20})).unwrap()).unwrap(),
            "?q=flaky+test&limit=20"
        );
        for bad in [
            json!({}),
            json!({"query":7}),
            json!({"query":"a\nb"}),
            json!({"query":"x".repeat(201)}),
            json!({"query":"ok","limit":0}),
            json!({"query":"ok","limit":101}),
            json!({"query":"ok","limit":"5"}),
        ] {
            assert!(search_query(&parse(bad.clone()).unwrap()).is_err(), "{bad}");
        }
    }

    #[test]
    fn history_params_map_to_the_daemon_query_and_reject_bad_input() {
        assert_eq!(history_query(&parse(json!({})).unwrap()).unwrap(), "");
        assert_eq!(
            history_query(
                &parse(
                    json!({"cursor":"1700000000:abc-1","limit":25,"query":"fix bug","cwd":"/w/x"})
                )
                .unwrap()
            )
            .unwrap(),
            "?before=1700000000%3Aabc-1&limit=25&q=fix+bug&cwd=%2Fw%2Fx"
        );
        assert_eq!(
            history_query(&parse(json!({"cursor":"","query":"","cwd":null})).unwrap()).unwrap(),
            ""
        );
        for bad in [
            json!({"limit":0}),
            json!({"limit":201}),
            json!({"limit":"5"}),
            json!({"cursor":"nocolon"}),
            json!({"cursor":"12:../x"}),
            json!({"cursor":"ab:id"}),
            json!({"query":"a\nb"}),
            json!({"query":"x".repeat(201)}),
            json!({"cwd":7}),
        ] {
            assert!(
                history_query(&parse(bad.clone()).unwrap()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn history_rows_carry_hide_sidebar_live_mode_and_record_fields() {
        let hidden = ["h".to_owned()].into();
        let sidebar = ["h".to_owned(), "l".to_owned()].into();
        let live = std::collections::BTreeMap::from([("l".into(), json!({"mode":"responding"}))]);
        let name = |id: &str, _: &str| {
            if id == "h" {
                "Label".into()
            } else {
                String::new()
            }
        };
        let row = history_row(
            &json!({"session_id":"h","cwd":"/w","mode":"stopped","provider":"codex","transport":"stream",
                    "updated_at":"2026-11-01T00:00:00Z","started_at":"2026-10-31T00:00:00Z","title":"Thread",
                    "requested_model":"gpt-5","ended_at":1_700_000_000,"first_prompt":"fix it",
                    "user_prompts":3,"tool_calls":9,"transcript_copy":true,"history":true}),
            &name,
            &hidden,
            &sidebar,
            &live,
        )
        .unwrap();
        assert_eq!(
            row,
            json!({"sessionId":"h","provider":"codex","cwd":"/w","mode":"stopped","transport":"stream",
                   "archived":false,"updatedAt":1_793_491_200_000_i64,"startedAt":1_793_404_800_000_i64,
                   "name":"Label","title":"Thread","model":"gpt-5","hidden":true,"onSidebar":true,
                   "transcriptCopy":true,"endedAt":1_700_000_000_000_i64,"firstPrompt":"fix it",
                   "userPrompts":3,"toolCalls":9})
        );
        // A live session reports its live mode; seconds-only rows still date.
        let row = history_row(
            &json!({"session_id":"l","mode":"stopped","last_event_at":10,"created_at":5}),
            &name,
            &hidden,
            &sidebar,
            &live,
        )
        .unwrap();
        assert_eq!(row["mode"], "responding");
        assert_eq!(row["provider"], "claude");
        assert_eq!(row["transport"], "pty");
        assert_eq!(row["updatedAt"], 10_000);
        assert_eq!(row["startedAt"], 5_000);
        assert_eq!(
            (row["hidden"].clone(), row["onSidebar"].clone()),
            (json!(false), json!(true))
        );
        assert!(row.get("endedAt").is_none() && row.get("firstPrompt").is_none());
        assert!(history_row(&json!({"cwd":"/w"}), &name, &hidden, &sidebar, &live).is_none());
    }

    /// The real engine: hook-recorded sessions reach `sessions.history`
    /// (paged, searchable, labelled), `sessions.recent` still lists live rows,
    /// and `sessions.forget` refuses a live session and deletes a stopped one
    /// from History, the sidebar and the archive.
    #[tokio::test]
    async fn history_and_forget_over_the_embedded_engine() -> Result<()> {
        use claudemon::daemon::{
            ServeConfig,
            embedded::{EmbeddedDaemon, Options as EngineOptions},
        };
        let _single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        let start = || {
            EmbeddedDaemon::start_with_options(
                ServeConfig {
                    host: "127.0.0.1".into(),
                    hook_port: 0,
                    api_port: 0,
                    db_path: dir.path().join("state.db"),
                },
                EngineOptions {
                    usage_poll_on_boot: Some(false),
                },
            )
        };
        let mut engine = start()?;
        let ready = engine.ready().await?;
        let mut options = Options::default();
        options.engine = Some(engine.client());
        let rows = options.session_snapshots.clone();
        let hub = crate::Hub::start(options)?;
        hub.ready().await?;
        let archive =
            Arc::new(crate::services::sessions::session_archive::SessionArchive::open(None, None));
        let open = Arc::new(crate::services::sessions::session_open::SessionOpen::open(
            None,
            None,
            Some(archive.clone()),
            None,
        ));
        let unfinished = dir.path().join("session-deletes.json");
        let forgetters = Forgetters::default();
        // What it used is counted first, while the engine still has it.
        let uncounted = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let count = uncounted.clone();
        forgetters.count_with(move |row| {
            let fails = count.load(std::sync::atomic::Ordering::SeqCst);
            async move {
                anyhow::ensure!(!fails || row["session_id"] != "done", "database is locked");
                Ok(())
            }
        });
        forgetters.add_blocking("the sidebar", &open, |open, id| open.forget_history(id));
        forgetters.add_blocking("the archive", &archive, |archive, id| archive.forget(id));
        let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
        forgetters.add_blocking("the usage", &failing, |failing, id| {
            use std::sync::atomic::Ordering;
            assert_ne!(id, "live", "nothing is asked about a live session");
            anyhow::ensure!(!failing.swap(false, Ordering::SeqCst), "disk full");
            Ok(false)
        });
        let controls = Controls {
            engine: engine.client(),
            confirmed: Default::default(),
            lifecycle: None,
            rows: rows.clone(),
            proxies: Default::default(),
            open: Some(open.clone()),
            hub: hub.handle(),
            home: dir.path().into(),
            config: dir.path().into(),
            utilities: None,
            references: None,
            forgetters,
            deletes: deletes::Deletes::open(Some(unfinished.clone())),
            holds: Default::default(),
            linked: Default::default(),
        };
        let http = reqwest::Client::new();
        let hook = |event: &str, id: &str| {
            http.post(format!("http://{}/hook", ready.hook_addr))
                .json(&json!({"hook_event_name":event,"session_id":id,"cwd":dir.path(),"prompt":"history probe"}))
                .send()
        };
        for (event, id) in [
            ("SessionStart", "done"),
            ("UserPromptSubmit", "done"),
            ("SessionEnd", "done"),
            ("SessionStart", "live"),
        ] {
            hook(event, id).await?.error_for_status()?;
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let page = controls.history(parse(json!({}))?).await?;
                let ids: Vec<&str> = page["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|r| r["sessionId"].as_str())
                    .collect();
                if ids.contains(&"done")
                    && ids.contains(&"live")
                    && rows.read().unwrap().contains_key("live")
                {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await??;
        let cwd = dir.path().to_string_lossy().into_owned();
        std::fs::write(
            dir.path().join("tui-names.json"),
            serde_json::to_vec(&json!({&cwd:"Probe project"}))?,
        )?;
        archive.set(crate::services::sessions::session_archive::Set::new(
            "done", true,
        ))?;
        open.set(json!({"sessionId":"live","open":true}))?;
        let page = controls.history(parse(json!({}))?).await?;
        let row = |id: &str| {
            page["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["sessionId"] == id)
                .cloned()
                .unwrap()
        };
        let (done, live) = (row("done"), row("live"));
        assert_eq!(done["hidden"], true);
        assert_eq!(done["onSidebar"], false);
        assert_eq!(done["name"], "Probe project");
        assert_eq!(done["mode"], "stopped");
        assert_eq!(live["hidden"], false);
        assert_eq!(live["onSidebar"], true);
        assert_ne!(
            live["mode"], "stopped",
            "a live session reports its live mode"
        );

        // Paging: one row per page, then the cursor reaches the other.
        let first = controls.history(parse(json!({"limit":1}))?).await?;
        assert_eq!(first["sessions"].as_array().unwrap().len(), 1);
        let cursor = first["next"].as_str().unwrap().to_owned();
        let second = controls
            .history(parse(json!({"limit":1,"cursor":cursor}))?)
            .await?;
        assert_eq!(second["sessions"].as_array().unwrap().len(), 1);
        assert_ne!(
            first["sessions"][0]["sessionId"],
            second["sessions"][0]["sessionId"]
        );
        // Search passes through to the store.
        let found = controls.history(parse(json!({"query":"don"}))?).await?;
        let found: Vec<&Value> = found["sessions"].as_array().unwrap().iter().collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["sessionId"], "done");
        assert!(controls.history(parse(json!({"limit":0}))?).await.is_err());
        // Transcript search reaches the engine; these hook-only sessions
        // wrote no transcript, so nothing is said to match.
        let searched = controls
            .search(parse(json!({"query":"history probe"}))?)
            .await?;
        assert_eq!(searched["query"], "history probe");
        assert_eq!(searched["results"], json!([]));
        assert!(
            controls
                .search(parse(json!({"query":"x","limit":0}))?)
                .await
                .is_err()
        );
        // So does finding in one of them.
        let found = controls
            .find(parse(
                json!({"sessionId":"live","query":" history probe "}),
            )?)
            .await?;
        assert_eq!(found["query"], "history probe");
        assert_eq!(
            (&found["matches"], &found["total"]),
            (&json!([]), &json!(0))
        );
        for bad in [
            json!({"query":"x"}),
            json!({"sessionId":"../x","query":"x"}),
            json!({"sessionId":"live"}),
            json!({"sessionId":"live","query":"a\nb"}),
            json!({"sessionId":"live","query":"x".repeat(201)}),
        ] {
            assert!(controls.find(parse(bad.clone())?).await.is_err(), "{bad}");
        }
        // A session is found by what is attached to it, first, by name.
        let references =
            Arc::new(crate::services::sessions::session_references::SessionReferences::default());
        use crate::services::sessions::session_references::{Draft, Source, admit};
        references.attach(
            "done",
            admit(
                Draft {
                    key: Some("PROJ-12".into()),
                    title: Some("Fix login".into()),
                    ..Default::default()
                },
                Source::User,
                1,
            )?,
        )?;
        let controls = Arc::new(Controls {
            references: Some(references),
            ..controls
        });
        let searched = controls.search(parse(json!({"query":"proj-12"}))?).await?;
        let hit = &searched["results"][0];
        assert_eq!(hit["session_id"], "done");
        assert_eq!(hit["kind"], "reference");
        assert_eq!(hit["snippet"], "PROJ-12 · Fix login");
        assert_eq!(hit["title"], "Probe project");
        let searched = controls.search(parse(json!({"query":"proj-1"}))?).await?;
        assert_eq!(searched["results"], json!([]));
        // More of them than a page has room for come with the next ones.
        let all: Vec<String> = (10..22).map(|n| format!("s{n}")).collect();
        let references = controls.references.clone().unwrap();
        for id in &all {
            let ticket = Draft {
                key: Some("PROJ-77".into()),
                ..Default::default()
            };
            references.attach(id, admit(ticket, Source::User, 1)?)?;
        }
        let caller = crate::runtime::Caller {
            call_id: 1,
            activity_seq: 1,
            federated: false,
            connection_id: 1,
            authenticated_host: true,
            trusted: true,
            scope: String::new(),
            plugin_id: String::new(),
            token_id: String::new(),
            relay_scope: None,
            shows_browsers: false,
            decider: None,
            hub_service: false,
        };
        for (limit, linked) in [(1, false), (3, false), (3, true), (5, true), (30, true)] {
            let (mut seen, mut cursor) = (Vec::new(), Value::Null);
            loop {
                let asked =
                    json!({"query":"proj-77","limit":limit,"linked":linked,"cursor":cursor});
                let page = controls.search_of(caller.clone(), parse(asked)?).await?;
                let hits = page["results"].as_array().unwrap();
                assert!(hits.len() <= limit);
                seen.extend(
                    hits.iter()
                        .map(|hit| hit["session_id"].as_str().unwrap().to_owned()),
                );
                assert_eq!(page["truncated"], page["next"].is_string(), "{page}");
                cursor = page["next"].clone();
                if cursor.is_null() {
                    break;
                }
            }
            seen.sort();
            assert_eq!(seen, all, "{limit} a page");
        }

        // Recents still list the live in-memory row.
        let recent = controls.recent(parse(json!({}))?).await?;
        assert!(
            recent
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["sessionId"] == "live")
        );

        // Forget: a live session is refused with a clear reason, and keeps
        // its explicit unlink.
        use crate::services::workspace::pull_requests::links::{Link, Links};
        let links = Arc::new(Links::memory());
        links.set("live", Link::unlinked())?;
        links.set("done", Link::unlinked())?;
        controls
            .forgetters
            .add_blocking("the links", &links, |links, id| links.forget(id));
        let refused = controls
            .forget(parse(json!({"sessionId":"live"}))?)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("still running"), "{refused}");
        // Nor does it go for its age, and that is not tried again either.
        let may_go = |may: bool| -> MayGo { Box::pin(async move { Ok(may) }) };
        assert_eq!(controls.expire("live", may_go(true)).await?, Expired::Kept);
        assert_eq!(std::fs::read_to_string(&unfinished)?.trim(), "{}");
        assert!(open.ids().contains("live"));
        assert!(links.get("live").is_some());
        // A stopped one is deleted from History, the sidebar and the archive,
        // and its pull request link goes too.
        open.set(json!({"sessionId":"done","open":true}))?;
        let forget = async |controls: &Arc<Controls>, id: &str| {
            let answer = controls.forget(parse(json!({"sessionId":id})).unwrap());
            answer.await.map_err(|error| error.to_string())
        };
        let listed = async |controls: &Controls, id: &str| {
            let page = controls.history(parse(json!({})).unwrap()).await.unwrap();
            let rows = page["sessions"].as_array().unwrap().clone();
            rows.iter().any(|row| row["sessionId"] == id)
        };
        // What it used could not be counted: nothing is deleted.
        let refused = forget(&controls, "done").await.unwrap_err();
        assert!(
            refused.contains("not deleted") && refused.contains("database is locked"),
            "{refused}"
        );
        assert!(listed(&controls, "done").await && open.ids().contains("done"));
        assert_eq!(std::fs::read_to_string(&unfinished)?.trim(), "{}");
        uncounted.store(false, std::sync::atomic::Ordering::SeqCst);
        // One store cannot be written at first: the others are cleared, and
        // the hub finishes it by itself, also one that starts later.
        let left = forget(&controls, "done").await.unwrap_err();
        assert!(
            left.contains("the usage (disk full)") && left.contains("by itself"),
            "{left}"
        );
        assert!(!listed(&controls, "done").await);
        assert!(!open.ids().contains("done") && links.get("done").is_none());
        let noted = std::fs::read_to_string(&unfinished)?;
        assert_eq!(noted.trim(), r#"{"done":{"known":true}}"#);
        links.set("done", Link::unlinked())?;
        let controls = Arc::try_unwrap(controls).ok().expect("one owner");
        let restarted = |controls: Controls| {
            Arc::new(Controls {
                deletes: deletes::Deletes::open(Some(unfinished.clone())),
                ..controls
            })
        };
        let controls = restarted(controls);
        let finishing = tokio::spawn(deletes::finish(Arc::downgrade(&controls), hub.handle()));
        let finished = async || {
            tokio::time::timeout(Duration::from_secs(5), async {
                while std::fs::read_to_string(&unfinished).unwrap().trim() != "{}" {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the hub finishes it")
        };
        finished().await;
        finishing.abort();
        assert!(links.get("done").is_none());
        // One that was noted before the hub died is finished only when the
        // engine has it no more: the user may have gone on with the others.
        for (event, id) in [
            ("SessionStart", "asked"),
            ("UserPromptSubmit", "asked"),
            ("SessionEnd", "asked"),
            ("SessionStart", "again"),
            ("UserPromptSubmit", "again"),
            ("SessionEnd", "again"),
        ] {
            hook(event, id).await?.error_for_status()?;
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while !(listed(&controls, "asked").await && listed(&controls, "again").await) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        let noted = json!({"asked":{"known":true},"live":{"known":true},
            "again":{"known":true},"nothing":{"known":true}});
        std::fs::write(&unfinished, noted.to_string())?;
        for id in ["asked", "again", "nothing"] {
            links.set(id, Link::unlinked())?;
        }
        let _ = finishing.await;
        let controls = restarted(Arc::try_unwrap(controls).ok().expect("one owner"));
        let finishing = tokio::spawn(deletes::finish(Arc::downgrade(&controls), hub.handle()));
        finished().await;
        finishing.abort();
        for id in ["asked", "live", "again"] {
            assert!(listed(&controls, id).await, "{id}");
        }
        let kept = ["asked", "nothing", "live", "again"].map(|id| links.get(id).is_some());
        assert_eq!(kept, [true, false, true, true]);
        // One that is old goes the same way.
        // Not when somebody began to need it while the delete waited.
        assert_eq!(
            controls.expire("asked", may_go(false)).await?,
            Expired::Kept
        );
        let unknown: MayGo = Box::pin(async { bail!("the drafts cannot be read") });
        controls.expire("asked", unknown).await.unwrap_err();
        assert!(listed(&controls, "asked").await && links.get("asked").is_some());
        assert_eq!(std::fs::read_to_string(&unfinished)?.trim(), "{}");
        assert_eq!(
            controls.expire("asked", may_go(true)).await?,
            Expired::Deleted
        );
        assert!(!listed(&controls, "asked").await && links.get("asked").is_none());
        // Asked by somebody, that one is deleted.
        let receipt = forget(&controls, "again").await.unwrap();
        assert!(links.get("again").is_none());
        assert_eq!(receipt["sessionId"], "again");
        assert_eq!(std::fs::read_to_string(&unfinished)?.trim(), "{}");
        // The next one finds something left by hand.
        links.set("done", Link::unlinked())?;
        let receipt = controls.forget(parse(json!({"sessionId":"done"}))?).await?;
        assert_eq!(receipt["ok"], true);
        assert_eq!(receipt["sessionId"], "done");
        assert!(archive.get()["archived"].get("done").is_none());
        assert!(!open.ids().contains("done"));
        assert!(links.get("done").is_none());
        assert!(links.get("live").is_some());
        let page = controls.history(parse(json!({}))?).await?;
        assert!(
            page["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["sessionId"] != "done")
        );
        let unknown = controls
            .forget(parse(json!({"sessionId":"done"}))?)
            .await
            .unwrap_err()
            .to_string();
        assert!(unknown.contains("no session"), "{unknown}");
        // Of an agent whose chat is saved, in a file that cannot be opened.
        hub.shutdown()?;
        engine.shutdown().await?;
        std::fs::write(dir.path().join("chats.db"), "damaged")?;
        let mut engine = start()?;
        engine.ready().await?;
        let controls = restarted(Controls {
            engine: engine.client(),
            ..Arc::try_unwrap(controls).ok().expect("one owner")
        });
        rusqlite::Connection::open(dir.path().join("state.db"))?.execute(
            "INSERT INTO sessions (id, name, project, cwd, worktree_path, state, created_at,
                                   last_event_at, ended_at, provider)
             VALUES ('saved', 'w', 'w', '/w', '/w', 'working', 1, 2, 2, 'opencode')",
            [],
        )?;
        let left = forget(&controls, "saved").await.unwrap_err();
        assert!(left.contains("the text of its chat is still"), "{left}");
        assert!(!listed(&controls, "saved").await);
        assert_eq!(std::fs::read_to_string(&unfinished)?.trim(), "{}");
        assert!(
            controls
                .forget(parse(json!({"sessionId":"../x"}))?)
                .await
                .is_err()
        );
        engine.shutdown().await?;
        Ok(())
    }
}
