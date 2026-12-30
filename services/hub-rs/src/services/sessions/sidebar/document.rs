//! The sidebar as a client draws it: every section, row, word and menu,
//! worked out from the shared rules in `workspacer_kernel::sidebar`.
//!
//! Times are left as epoch milliseconds: "until 9:00" and "2h" are read off
//! each client's own clock, as is which Do later choices are still ahead.
use super::row::{Child, Session};
use super::shared::{Document as Settings, View};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use workspacer_kernel::model_name::{model_display_name, model_provider, session_model_name};
use workspacer_kernel::sidebar::list::{
    self, FIRST_TIDY_MIN, SessionSection, TriageLineage, session_cleared, session_sections,
    stale_idle_roots, triage_sections, unseen_since,
};
use workspacer_kernel::sidebar::mark::Mark;
use workspacer_kernel::sidebar::menu::{self, TriageFacts};
use workspacer_kernel::sidebar::status::{self, Word};
use workspacer_kernel::sidebar::triage::{
    Later, LookoutMarks, MERGED_NOTE, Pin, Triage, TriageSet,
};
use workspacer_kernel::sidebar::{
    CHILDREN_CAPPED, ClearMark, Row as _, clear_key_provider, clear_key_session, delegated,
    project_label, session_finished, subagent_title, title,
};
use workspacer_kernel::{Provider, SessionId};

/// Everything besides the sessions that the list depends on.
#[derive(Default)]
pub(super) struct Context {
    pub settings: Settings,
    pub archived: BTreeSet<String>,
    /// Id → when it ended a turn nobody opened since.
    pub unseen: BTreeMap<String, i64>,
    /// Ids the open set lists as stopped without ending on purpose.
    pub paused: BTreeSet<String>,
    pub triage: TriageSet,
    /// The assistant's own session while it is on, and its name.
    pub assistant: Option<String>,
    pub assistant_name: String,
    /// Project folder (as [`project_key`] spells it) → its name.
    pub projects: BTreeMap<String, String>,
    /// Linked machines, and whether each can be reached.
    pub hosts: BTreeMap<String, bool>,
    /// The version each Claude alias was seen running as.
    pub aliases: BTreeMap<&'static str, Vec<u64>>,
    pub now: i64,
}

/// A folder as `config.yaml` keys projects: forward slashes, none trailing.
pub(super) fn project_key(path: &str) -> String {
    let key = path.trim().replace('\\', "/");
    let trimmed = key.trim_end_matches('/');
    let key = if trimmed.is_empty() {
        if key.is_empty() { "" } else { "/" }
    } else if trimmed.len() == 2 && trimmed.ends_with(':') && key.len() > 2 {
        &key[..3]
    } else {
        trimmed
    };
    // Drive-letter and UNC paths name a case-insensitive filesystem.
    let bytes = key.as_bytes();
    if key.starts_with("//")
        || bytes.len() > 1 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()
    {
        key.to_ascii_lowercase()
    } else {
        key.to_owned()
    }
}

/// The hub's own triage document, for the shared rules.
pub(super) fn triage_set(document: &Value) -> TriageSet {
    let entries = |key: &str| {
        document[key]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, entry)| (SessionId::from(id.as_str()), entry))
    };
    let at = |entry: &Value| entry["at"].as_i64().unwrap_or(0);
    let by_lookout = |key: &str| {
        entries(key)
            .filter(|(_, entry)| entry["by"] == super::super::session_triage::BY_LOOKOUT)
            .map(|(id, entry)| {
                let reason = entry["reason"]
                    .as_str()
                    .map(str::trim)
                    .filter(|reason| !reason.is_empty());
                (id, reason.map(str::to_owned))
            })
            .collect()
    };
    TriageSet {
        version: document["version"].as_i64().unwrap_or(0),
        pinned: entries("pinned")
            .map(|(id, entry)| {
                let order = entry["order"].as_i64();
                (
                    id,
                    Pin {
                        order,
                        at: at(entry),
                    },
                )
            })
            .collect(),
        later: entries("later")
            .map(|(id, entry)| {
                let until = entry["until"].as_i64();
                (
                    id,
                    Later {
                        until,
                        at: at(entry),
                    },
                )
            })
            .collect(),
        done: entries("done").map(|(id, entry)| (id, at(entry))).collect(),
        resurfaced: entries("resurfaced")
            .filter_map(|(id, at)| Some((id, at.as_i64()?)))
            .collect(),
        by_lookout: LookoutMarks {
            pinned: by_lookout("pinned"),
            later: by_lookout("later"),
            done: by_lookout("done"),
        },
        by_merge: entries("done")
            .filter(|(_, entry)| entry["by"] == super::super::session_triage::BY_MERGE)
            .map(|(id, _)| id)
            .collect(),
    }
}

/// A session's own facts, worked out once.
struct Facts<'a> {
    unseen_since: Option<i64>,
    word: Word<'a>,
    working: bool,
    mark: Option<Mark>,
}

/// A provider subagent's clear, for the mark that hides it.
pub(super) fn child_mark(child: &Child, now: i64) -> ClearMark {
    ClearMark::of_subagent(child.started, child.completed, now)
}

fn child_cleared(settings: &Settings, parent: &str, child: &Child) -> bool {
    child.settled()
        && settings
            .cleared
            .get(&clear_key_provider(parent, &child.id))
            .is_some_and(|mark| mark.covers(&child_mark(child, 0)))
}

fn cleared(settings: &Settings, session: &Session) -> bool {
    session_cleared(
        session,
        settings.cleared.get(&clear_key_session(&session.key)),
    )
}

/// The finished, shown children of `parent` a clear would hide: sessions it
/// started, and its provider subagents. Running ones never count.
pub(super) fn clearable(
    parent: &Session,
    sessions: &[Session],
    settings: &Settings,
    archived: &BTreeSet<String>,
    now: i64,
) -> Vec<(String, ClearMark)> {
    let own = sessions.iter().filter(|s| {
        s.parent == parent.key
            && s.key != parent.key
            && !archived.contains(&s.key)
            && session_finished(*s)
            && !cleared(settings, s)
    });
    let subagents = parent
        .children
        .iter()
        .filter(|child| child.settled() && !child_cleared(settings, &parent.key, child));
    own.map(|s| (clear_key_session(&s.key), ClearMark::of_session(s, now)))
        .chain(subagents.map(|child| {
            (
                clear_key_provider(&parent.key, &child.id),
                child_mark(child, now),
            )
        }))
        .collect()
}

/// The provider refused to start it, as its engine says.
fn start_failed(session: &Session) -> bool {
    session.start_failed && session.life().stopped() && !session.lookout
}

/// Stopped while open and not ended on purpose, with something to resume (a
/// Claude session that never wrote anything has nothing).
pub(super) fn paused(session: &Session, context: &Context) -> bool {
    let nothing = session.provider == Provider::Claude
        && !start_failed(session)
        && (session.resume_refused || session.never_written);
    session.life().stopped()
        && session.provider.resumable()
        && (context.paused.contains(&session.key) || session.host.is_some() && session.paused)
        && !nothing
}

fn facts<'a>(session: &'a Session, sessions: &'a [Session], context: &Context) -> Facts<'a> {
    let life = session.life();
    let failed = start_failed(session);
    let reachable = session
        .host
        .as_ref()
        .is_none_or(|host| context.hosts.get(host).copied().unwrap_or(false));
    let marked = context.unseen.get(&session.key).copied();
    let unseen = status::finished_unseen(life, marked.is_some(), session.resume_refused, failed);
    let delegated = delegated(session, sessions);
    let unseen_since = unseen_since(session, marked.filter(|_| unseen), delegated);
    let working = reachable && status::shows_working(life, delegated);
    Facts {
        unseen_since,
        word: if reachable {
            status::status(
                life,
                status::Facts {
                    start_failed: failed,
                    finished_unseen: unseen,
                    turn: session.last_turn.as_ref().map(|turn| turn.outcome),
                    delegated,
                    paused: paused(session, context),
                    archived: context.archived.contains(&session.key),
                },
            )
        } else {
            status::UNREACHABLE
        },
        working,
        mark: reachable
            .then(|| Mark::of(session, unseen_since.is_some(), working))
            .flatten(),
    }
}

/// The document's parts: the rows apart from the rest, so an update can carry
/// only the rows that changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Built {
    pub head: Map<String, Value>,
    pub rows: BTreeMap<String, Value>,
}

/// Build the whole list.
pub(super) fn build(sessions: &[Session], context: &Context) -> Built {
    let settings = &context.settings;
    let facts: Vec<_> = sessions
        .iter()
        .map(|session| facts(session, sessions, context))
        .collect();
    let archived = |ix: usize| context.archived.contains(&sessions[ix].key);
    let listed = list::listable(sessions, archived, |ix| cleared(settings, &sessions[ix]));
    // The assistant's row stands for its own session in the Triage view.
    let triaged = |visible: &[usize]| {
        let visible: Vec<usize> = visible
            .iter()
            .copied()
            .filter(|&ix| Some(&sessions[ix].key) != context.assistant.as_ref())
            .collect();
        triage_sections(
            sessions,
            &visible,
            |ix| facts[ix].unseen_since.is_some(),
            &context.triage,
            context.now,
        )
    };
    let triage_view = settings.view == Some(View::Triage);
    let sections: Vec<(SessionSection, Vec<TriageLineage>)> = if triage_view {
        triaged(&listed)
    } else {
        session_sections(sessions, &listed, |ix| facts[ix].unseen_since.is_some())
            .into_iter()
            .map(|(section, rows)| (section, lineages(rows)))
            .collect()
    };
    let pins: Vec<&str> = sections
        .iter()
        .filter(|(section, _)| *section == SessionSection::Pinned)
        .flat_map(|(_, lineages)| lineages)
        .map(|lineage| sessions[lineage.rows[0].0].key.as_str())
        .collect();
    let draw = Draw {
        sessions,
        context,
        facts: &facts,
        pins: &pins,
        triage_view,
    };
    let mut rows = BTreeMap::new();
    for lineage in sections.iter().flat_map(|(_, lineages)| lineages) {
        let root = &sessions[lineage.rows[0].0];
        for &(ix, depth) in &lineage.rows {
            rows.insert(sessions[ix].id.clone(), draw.row(ix, depth, root));
        }
    }
    let mut head = Map::new();
    head.insert(
        "view".into(),
        json!(if triage_view {
            View::Triage
        } else {
            View::Status
        }),
    );
    head.insert(
        "sections".into(),
        sections
            .iter()
            .map(|(section, lineages)| {
                json!({
                    "id": section.id(),
                    "label": section.label(),
                    "collapsible": section.collapsible(),
                    "lineages": lineages.iter().map(|lineage| draw.lineage(lineage)).collect::<Vec<_>>(),
                })
            })
            .collect(),
    );
    // What "shown / total" counts: every session not hidden by hand.
    let total = (0..sessions.len())
        .filter(|&ix| !archived(ix) && !cleared(settings, &sessions[ix]))
        .count();
    head.insert("total".into(), json!(total));
    head.insert(
        "hosts".into(),
        context
            .hosts
            .iter()
            .map(|(name, reachable)| json!({"name": name, "reachable": reachable}))
            .collect(),
    );
    // Listed nowhere else in that view, so its row shows what it is doing.
    if triage_view
        && let Some(ix) = sessions
            .iter()
            .position(|s| Some(&s.key) == context.assistant.as_ref())
    {
        head.insert(
            "assistant".into(),
            json!({
                "working": facts[ix].working,
                "unseen": !facts[ix].working && facts[ix].unseen_since.is_some(),
            }),
        );
    }
    if triage_view && !settings.first_tidy_decided {
        // Whatever was cleared still counts, as it does on native.
        let all = list::listable(sessions, archived, |_| false);
        let roots: Vec<&str> = stale_idle_roots(&triaged(&all), context.now)
            .into_iter()
            .filter(|&ix| sessions[ix].host.is_none())
            .map(|ix| sessions[ix].id.as_str())
            .collect();
        if roots.len() >= FIRST_TIDY_MIN {
            head.insert("tidy".into(), json!(roots));
        }
    }
    Built { head, rows }
}

/// A Status section's rows as lineages: each root starts one.
fn lineages(rows: Vec<(usize, usize)>) -> Vec<TriageLineage> {
    let mut out: Vec<TriageLineage> = Vec::new();
    for (ix, depth) in rows {
        match out.last_mut() {
            Some(last) if depth > 0 => last.rows.push((ix, depth)),
            _ => out.push(TriageLineage {
                rows: vec![(ix, depth)],
                resurfaced: None,
                quiet: false,
                later: None,
            }),
        }
    }
    out
}

struct Draw<'a> {
    sessions: &'a [Session],
    context: &'a Context,
    facts: &'a [Facts<'a>],
    /// The listed pins, in order.
    pins: &'a [&'a str],
    triage_view: bool,
}

impl Draw<'_> {
    fn lineage(&self, lineage: &TriageLineage) -> Value {
        let mut out = json!({
            "rows": lineage.rows.iter()
                .map(|&(ix, depth)| json!({"id": self.sessions[ix].id, "depth": depth}))
                .collect::<Vec<_>>(),
        });
        if let Some(until) = lineage.later {
            out["until"] = json!(until);
        } else if let Some(at) = lineage.resurfaced {
            out["at"] = json!(at);
        }
        out
    }

    fn model(&self, model: &str) -> String {
        model_display_name(model, &|family| self.context.aliases.get(family).cloned())
    }

    fn row(&self, ix: usize, depth: usize, root: &Session) -> Value {
        let session = &self.sessions[ix];
        let facts = &self.facts[ix];
        let life = session.life();
        let project = session.project();
        let project = self
            .context
            .projects
            .get(&project_key(project))
            .map_or_else(|| project_label(project), String::as_str);
        let model = session_model_name(
            &session.model,
            session.observed_model().trim(),
            session.window,
            &|family| self.context.aliases.get(family).cloned(),
        );
        let mut row = json!({
            "root": root.id,
            "title": title(&session.label, &session.cwd, &session.id),
            "cwd": session.cwd,
            "project": project,
            "provider": session.provider.as_str(),
            "model": model,
            "status": facts.word.label,
            "tone": facts.word.tone.as_str(),
            // Its loader says so: the word is left out while it is mid-turn.
            "working": facts.working,
            "midTurn": facts.working && life.working(),
            "asks": life.pending(),
            "menu": self.menu(session, root).iter().map(|item| item.id()).collect::<Vec<_>>(),
        });
        let mut put = |key: &str, value: Value| row[key] = value;
        // What it wants, or how it ended, while it needs somebody.
        if let Some(line) = status::line(
            life,
            facts.unseen_since.is_some(),
            session.last_turn.as_ref(),
            session.asks.as_deref(),
        ) {
            put("line", json!(line));
        }
        // Null says "none"; a client only guesses for a hub that never says.
        put("mark", json!(facts.mark.map(|mark| mark.id())));
        // Each client counts the minutes on its own clock.
        if let Some(since) = session.quiet_since.filter(|_| life.working()) {
            put("quietSince", json!(since));
        }
        if let Some(host) = &session.host {
            put("host", json!(host));
        }
        if session.job {
            put("job", json!(true));
        }
        // Opening it clears this, for every client.
        if self.context.unseen.contains_key(&session.key) {
            put("unseen", json!(true));
        }
        if session.capped() {
            put("note", json!(CHILDREN_CAPPED));
        }
        if let Some(at) = session.cache_expires.filter(|_| !life.working()) {
            put("coldAt", json!(at));
        }
        if !session.parent.is_empty() && session_finished(session) {
            put("clear", json!(clear_key_session(&session.key)));
        }
        let finished: Vec<String> = clearable(
            session,
            self.sessions,
            &self.context.settings,
            &self.context.archived,
            0,
        )
        .into_iter()
        .map(|(key, _)| key)
        .collect();
        if !finished.is_empty() {
            put("clearChildren", json!(finished));
        }
        if root.host.is_none() {
            let state = self.context.triage.state(&root.key, self.context.now);
            let note = self.context.triage.lookout_note(
                &root.key,
                self.context.now,
                &self.context.assistant_name,
            );
            if !self.triage_view {
                match state {
                    Some(Triage::Later(later)) => put("later", json!({"until": later.until})),
                    Some(Triage::Done(_)) => put("done", json!(true)),
                    _ => {}
                }
            }
            if depth == 0 && self.context.triage.merged(&root.key, self.context.now) {
                put("why", json!(MERGED_NOTE));
                put("merged", json!(true));
            }
            if let Some(note) = note.filter(|_| depth == 0) {
                put("why", json!(note));
                if self.triage_view {
                    put("by", json!(self.context.assistant_name));
                }
            }
        }
        let subagents: Vec<Value> = session
            .children
            .iter()
            .filter(|child| !child_cleared(&self.context.settings, &session.key, child))
            .map(|child| self.subagent(session, child))
            .collect();
        if !subagents.is_empty() {
            put("subagents", json!(subagents));
        }
        row
    }

    fn subagent(&self, parent: &Session, child: &Child) -> Value {
        let word = status::subagent(&child.status);
        let provider = model_provider(&child.model).unwrap_or_else(|| parent.provider.clone());
        let mut row = json!({
            "id": child.id,
            "title": subagent_title(&child.description, &child.kind),
            "provider": provider.as_str(),
            "model": self.model(&child.model),
            "status": word.label,
            "tone": word.tone.as_str(),
            "working": workspacer_kernel::sidebar::provider_running(&child.status),
        });
        if child.settled() {
            row["clear"] = json!(clear_key_provider(&parent.key, &child.id));
        }
        row
    }

    fn menu(&self, session: &Session, root: &Session) -> Vec<menu::Item> {
        let life = session.life();
        let triage = &self.context.triage;
        let state = triage.state(&root.key, self.context.now);
        let triage = if session.host.is_some() {
            TriageFacts::Off
        } else if self.triage_view {
            TriageFacts::Triage {
                pinned: triage.pinned.contains_key(root.key.as_str()),
                first: self.pins.first().is_none_or(|id| *id == root.key),
                last: self.pins.last().is_none_or(|id| *id == root.key),
                later: matches!(state, Some(Triage::Later(_))),
                done: matches!(state, Some(Triage::Done(_))),
                // Each client drops the ones its own clock has passed.
                presets: [true; 5],
            }
        } else {
            TriageFacts::Status {
                set_aside: matches!(state, Some(Triage::Later(_) | Triage::Done(_))),
            }
        };
        menu::items(menu::Facts {
            connected: true,
            remote: session.host.is_some(),
            read_only: session.read_only(),
            working: life.working(),
            stopped: life.stopped(),
            resumable: session.provider.resumable(),
            archived: false,
            // One chat at a time on the phone.
            beside: false,
            own_window: false,
            finished_child: !session.parent.is_empty() && session_finished(session),
            has_folder: !session.cwd.is_empty(),
            triage,
            ..menu::Facts::default()
        })
    }
}
