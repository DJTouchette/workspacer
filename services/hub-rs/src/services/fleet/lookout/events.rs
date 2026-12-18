//! The Lookout's fleet event log: what happened on this hub, kept while the
//! Lookout is off so it is current the moment it is opened.
//!
//! Persisted as `lookout-events.json`:
//! `{version, seq, events: [{seq, at, kind, sessionId, rootId, label?,
//! project?, action?, summary?}], summaries: {rootId: {text, at, members,
//! seq}}}`. Every event names its lineage root (`rootId`, the session itself
//! for a root), and summaries are per lineage: one text about the root and
//! the members that finished since the previous one, also stored on the
//! lineage's latest `finished` event (`seq`). `seq` is monotonic and survives
//! a restart (and the expiry of every event). Events are kept [`KEEP_MS`] and
//! at most [`MAX_EVENTS`]; summaries at most [`MAX_SUMMARIES`], the oldest
//! going first.
use crate::services::sessions::session_seen::valid_id;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// How long an event is kept: seven days.
pub const KEEP_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Upper bound on events; past it the oldest go first.
pub const MAX_EVENTS: usize = 2_000;
/// Upper bound on cached lineage summaries (one per root).
pub const MAX_SUMMARIES: usize = 2_000;
/// Longest label, project or summary kept on an event, in characters.
const MAX_LABEL: usize = 200;
const MAX_PROJECT: usize = 500;
pub const MAX_SUMMARY: usize = 1_000;
/// Members a lineage summary names at most.
const MAX_SUMMARY_MEMBERS: usize = 32;
/// Members a lineage in a briefing lists at most.
const MAX_LINEAGE_MEMBERS: usize = 50;
/// Largest `seq` read from disk, so `+ 1` cannot overflow.
const MAX_SEQ: i64 = 1 << 52;

/// What an event records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A turn ended.
    Finished,
    /// A session started waiting on the user (a Pending request).
    NeedsYou,
    /// Triage brought a Later or Done lineage back.
    Resurfaced,
    /// The user pinned, set aside, marked done or restored a lineage.
    Triaged,
    /// A new session appeared.
    Spawned,
    /// A session ended.
    Ended,
}

impl Kind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::NeedsYou => "needsYou",
            Self::Resurfaced => "resurfaced",
            Self::Triaged => "triaged",
            Self::Spawned => "spawned",
            Self::Ended => "ended",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "finished" => Self::Finished,
            "needsYou" => Self::NeedsYou,
            "resurfaced" => Self::Resurfaced,
            "triaged" => Self::Triaged,
            "spawned" => Self::Spawned,
            "ended" => Self::Ended,
            _ => return None,
        })
    }
}

/// The facts an event carries about its session. `root_id` is required: a
/// root's is its own id (an empty one reads as the session's own).
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub root_id: String,
    pub label: Option<String>,
    pub project: Option<String>,
    /// For `triaged`: what the user did (`pin`, `later`, `done`, `restore`).
    pub action: Option<String>,
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_owned(),
    }
}

#[derive(Debug, Default)]
pub struct EventLog {
    seq: i64,
    version: i64,
    events: Vec<Value>,
    summaries: Map<String, Value>,
}

impl EventLog {
    /// A persisted or hand-edited document, reduced to well-formed entries.
    pub fn load(value: &Value, now: i64) -> Self {
        let mut events: Vec<Value> = value["events"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|event| {
                let seq = event["seq"].as_i64().filter(|s| *s > 0 && *s <= MAX_SEQ)?;
                let at = event["at"].as_i64()?;
                let kind = Kind::parse(event["kind"].as_str()?)?;
                let id = event["sessionId"].as_str().filter(|id| valid_id(id))?;
                let root = event["rootId"]
                    .as_str()
                    .filter(|r| valid_id(r))
                    .unwrap_or(id);
                let mut kept = json!({"seq": seq, "at": at, "kind": kind.wire(), "sessionId": id, "rootId": root});
                for (key, max) in [
                    ("label", MAX_LABEL),
                    ("project", MAX_PROJECT),
                    ("summary", MAX_SUMMARY),
                    ("action", 16),
                ] {
                    if let Some(text) = event[key].as_str().filter(|t| !t.trim().is_empty()) {
                        kept[key] = json!(clip(text, max));
                    }
                }
                Some(kept)
            })
            .collect();
        events.sort_by_key(|event| event["seq"].as_i64().unwrap_or(0));
        events.dedup_by_key(|event| event["seq"].as_i64().unwrap_or(0));
        let summaries = value["summaries"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(id, _)| valid_id(id))
            .filter_map(|(root, entry)| {
                let text = entry["text"].as_str().filter(|t| !t.trim().is_empty())?;
                let members: Vec<&str> = entry["members"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|id| valid_id(id))
                    .take(MAX_SUMMARY_MEMBERS)
                    .collect();
                Some((
                    root.clone(),
                    json!({
                        "text": clip(text, MAX_SUMMARY),
                        "at": entry["at"].as_i64()?,
                        "members": members,
                        "seq": entry["seq"].as_i64().unwrap_or(0),
                    }),
                ))
            })
            .collect();
        let last = events.last().and_then(|e| e["seq"].as_i64()).unwrap_or(0);
        let mut log = Self {
            seq: value["seq"]
                .as_i64()
                .unwrap_or(0)
                .clamp(0, MAX_SEQ)
                .max(last),
            version: value["version"].as_i64().unwrap_or(0).clamp(0, MAX_SEQ),
            events,
            summaries,
        };
        log.prune(now);
        log
    }

    pub fn to_value(&self) -> Value {
        json!({
            "version": self.version,
            "seq": self.seq,
            "events": self.events,
            "summaries": self.summaries,
        })
    }

    /// The newest sequence number handed out.
    pub fn seq(&self) -> i64 {
        self.seq
    }

    /// Record one event; returns its sequence number.
    pub fn append(&mut self, now: i64, kind: Kind, session_id: &str, facts: &Facts) -> i64 {
        self.seq = (self.seq + 1).min(MAX_SEQ);
        self.version += 1;
        let root = if valid_id(&facts.root_id) {
            facts.root_id.as_str()
        } else {
            session_id
        };
        let mut event = json!({"seq": self.seq, "at": now, "kind": kind.wire(), "sessionId": session_id, "rootId": root});
        for (key, value, max) in [
            ("label", &facts.label, MAX_LABEL),
            ("project", &facts.project, MAX_PROJECT),
            ("action", &facts.action, 16),
        ] {
            if let Some(value) = value.as_deref().filter(|v| !v.trim().is_empty()) {
                event[key] = json!(clip(value, max));
            }
        }
        self.events.push(event);
        self.prune(now);
        self.seq
    }

    /// Drop events older than [`KEEP_MS`] and past [`MAX_EVENTS`].
    pub fn prune(&mut self, now: i64) {
        self.events
            .retain(|event| now - event["at"].as_i64().unwrap_or(0) < KEEP_MS);
        if self.events.len() > MAX_EVENTS {
            let excess = self.events.len() - MAX_EVENTS;
            self.events.drain(..excess);
        }
        if self.summaries.len() > MAX_SUMMARIES {
            let mut ats: Vec<(String, i64)> = self
                .summaries
                .iter()
                .map(|(id, v)| (id.clone(), v["at"].as_i64().unwrap_or(0)))
                .collect();
            ats.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
            for (id, _) in ats.into_iter().skip(MAX_SUMMARIES) {
                self.summaries.remove(&id);
            }
        }
    }

    /// How many events came after `seq`.
    pub fn unread(&self, seq: i64) -> usize {
        self.events
            .iter()
            .rev()
            .take_while(|event| event["seq"].as_i64().unwrap_or(0) > seq)
            .count()
    }

    /// The newest `limit` events after `since`, oldest first, and whether
    /// older ones after `since` were left out.
    pub fn since(&self, since: i64, limit: usize) -> (Vec<Value>, bool) {
        let after: Vec<&Value> = self
            .events
            .iter()
            .filter(|event| event["seq"].as_i64().unwrap_or(0) > since)
            .collect();
        let skip = after.len().saturating_sub(limit);
        (
            after[skip..].iter().map(|e| (*e).clone()).collect(),
            skip > 0,
        )
    }

    /// The cached summaries of the lineages `events` belong to, by root.
    pub fn summaries_for(&self, events: &[Value]) -> Map<String, Value> {
        let mut out = Map::new();
        for event in events {
            if let Some(root) = event["rootId"].as_str()
                && let Some(summary) = self.summaries.get(root)
            {
                out.insert(root.to_owned(), summary.clone());
            }
        }
        out
    }

    /// Store a lineage summary under its root, and on the lineage's latest
    /// `finished` event (`seq`) when it is still kept.
    pub fn set_summary(&mut self, root: &str, text: &str, members: &[String], seq: i64, now: i64) {
        let text = clip(text, MAX_SUMMARY);
        if text.is_empty() || !valid_id(root) {
            return;
        }
        if let Some(event) = self
            .events
            .iter_mut()
            .find(|event| event["seq"].as_i64() == Some(seq) && event["rootId"] == root)
        {
            event["summary"] = json!(text);
        }
        let members: Vec<&String> = members.iter().take(MAX_SUMMARY_MEMBERS).collect();
        self.summaries.insert(
            root.to_owned(),
            json!({"text": text, "at": now, "members": members, "seq": seq}),
        );
        self.version += 1;
        self.prune(now);
    }

    /// Drop every event about `id` (it became the Lookout, which is never
    /// logged).
    pub fn remove_session(&mut self, id: &str) -> bool {
        let before = self.events.len();
        self.events.retain(|event| event["sessionId"] != id);
        let changed = self.summaries.remove(id).is_some() || self.events.len() != before;
        if changed {
            self.version += 1;
        }
        changed
    }

    /// The sessions were archived or forgotten: drop the lineage summaries
    /// of those that are roots, and the summary text on their events.
    pub fn forget(&mut self, ids: &[String]) -> bool {
        let mut changed = false;
        for id in ids {
            changed |= self.summaries.remove(id).is_some();
        }
        let gone = |key: &Value| key.as_str().is_some_and(|id| ids.iter().any(|g| g == id));
        for event in &mut self.events {
            let root_gone = gone(&event["rootId"]);
            if root_gone && let Some(map) = event.as_object_mut() {
                changed |= map.remove("summary").is_some();
            }
        }
        if changed {
            self.version += 1;
        }
        changed
    }

    /// `events` grouped by lineage, newest activity first: `[{rootId,
    /// label?, project?, summary?, lastAt, members: [{sessionId, label?,
    /// lastKind, lastAt}]}]`. `root_facts` names a root that has no event of
    /// its own in the window (its label and project).
    pub fn lineages(
        &self,
        events: &[Value],
        root_facts: impl Fn(&str) -> (Option<String>, Option<String>),
    ) -> Vec<Value> {
        struct Group<'a> {
            last_at: i64,
            label: Option<&'a str>,
            project: Option<&'a str>,
            members: BTreeMap<&'a str, (Option<&'a str>, &'a str, i64)>,
        }
        let mut groups: BTreeMap<&str, Group> = BTreeMap::new();
        for event in events {
            let (Some(id), Some(kind)) = (event["sessionId"].as_str(), event["kind"].as_str())
            else {
                continue;
            };
            let root = event["rootId"].as_str().unwrap_or(id);
            let at = event["at"].as_i64().unwrap_or(0);
            let group = groups.entry(root).or_insert(Group {
                last_at: at,
                label: None,
                project: None,
                members: BTreeMap::new(),
            });
            group.last_at = group.last_at.max(at);
            let label = event["label"].as_str();
            if id == root {
                group.label = label.or(group.label);
                group.project = event["project"].as_str().or(group.project);
            } else if group.project.is_none() {
                group.project = event["project"].as_str();
            }
            let member = group.members.entry(id).or_insert((label, kind, at));
            if at >= member.2 {
                *member = (label.or(member.0), kind, at);
            }
        }
        let mut out: Vec<Value> = groups
            .into_iter()
            .map(|(root, group)| {
                let (fallback_label, fallback_project) = if group.label.is_none() {
                    root_facts(root)
                } else {
                    (None, None)
                };
                type Member<'a> = (&'a str, (Option<&'a str>, &'a str, i64));
                let mut members: Vec<Member> = group.members.into_iter().collect();
                members.sort_by_key(|(_, (_, _, at))| std::cmp::Reverse(*at));
                members.truncate(MAX_LINEAGE_MEMBERS);
                let members: Vec<Value> = members
                    .into_iter()
                    .map(|(id, (label, kind, at))| {
                        let mut member = json!({"sessionId": id, "lastKind": kind, "lastAt": at});
                        if let Some(label) = label {
                            member["label"] = json!(label);
                        }
                        member
                    })
                    .collect();
                let mut lineage =
                    json!({"rootId": root, "lastAt": group.last_at, "members": members});
                if let Some(label) = group.label.map(str::to_owned).or(fallback_label) {
                    lineage["label"] = json!(label);
                }
                if let Some(project) = group.project.map(str::to_owned).or(fallback_project) {
                    lineage["project"] = json!(project);
                }
                if let Some(text) = self.summaries.get(root).and_then(|s| s["text"].as_str()) {
                    lineage["summary"] = json!(text);
                }
                lineage
            })
            .collect();
        out.sort_by_key(|l| std::cmp::Reverse(l["lastAt"].as_i64().unwrap_or(0)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 60 * 60 * 1000;

    fn under(root: &str) -> Facts {
        Facts {
            root_id: root.into(),
            ..Default::default()
        }
    }

    #[test]
    fn seq_is_monotonic_and_survives_expiry_and_reload() {
        let mut log = EventLog::default();
        let now = 10 * DAY;
        assert_eq!(log.append(now, Kind::Finished, "a", &under("a")), 1);
        assert_eq!(log.append(now, Kind::Spawned, "b", &under("a")), 2);
        // Eight days later both have expired, but the sequence goes on.
        log.prune(now + 8 * DAY);
        assert_eq!(log.unread(0), 0);
        let mut reloaded = EventLog::load(&log.to_value(), now + 8 * DAY);
        assert_eq!(reloaded.seq(), 2);
        assert_eq!(
            reloaded.append(now + 8 * DAY, Kind::Ended, "a", &under("a")),
            3
        );
    }

    #[test]
    fn every_event_names_its_root() {
        let mut log = EventLog::default();
        log.append(DAY, Kind::Finished, "root", &Facts::default());
        log.append(DAY, Kind::Finished, "child", &under("root"));
        let (events, _) = log.since(0, 10);
        assert_eq!(events[0]["rootId"], "root", "a root is its own");
        assert_eq!(events[1]["rootId"], "root");
        // An old document without rootId reads each session as a root.
        let old = json!({"events": [{"seq": 1, "at": DAY, "kind": "ended", "sessionId": "x"}]});
        let (events, _) = EventLog::load(&old, DAY).since(0, 10);
        assert_eq!(events[0]["rootId"], "x");
    }

    #[test]
    fn the_log_is_capped_and_keeps_the_newest() {
        let mut log = EventLog::default();
        for _ in 0..MAX_EVENTS + 50 {
            log.append(DAY, Kind::Finished, "a", &under("a"));
        }
        let (events, truncated) = log.since(0, usize::MAX);
        assert_eq!(events.len(), MAX_EVENTS);
        assert!(!truncated);
        assert_eq!(events[0]["seq"], 51);
        assert_eq!(log.unread(MAX_EVENTS as i64), 50);
        let (page, truncated) = log.since(0, 10);
        assert!(truncated);
        assert_eq!(page.len(), 10);
        assert_eq!(page[9]["seq"], (MAX_EVENTS + 50) as i64);
    }

    #[test]
    fn a_hand_edited_document_is_reduced_to_well_formed_events() {
        let now = DAY;
        let doc = json!({"seq": 3, "events": [
            {"seq": 2, "at": now, "kind": "finished", "sessionId": "a", "rootId": "a", "label": "x".repeat(500)},
            {"seq": 1, "at": now, "kind": "bogus", "sessionId": "b"},
            {"seq": 3, "at": now, "kind": "ended", "sessionId": ""},
            {"seq": 9, "at": now - 8 * DAY, "kind": "ended", "sessionId": "old"},
        ], "summaries": {"a": {"text": "did it", "members": ["a"], "seq": 2, "at": now}, "": {"text": "x", "at": 1}}});
        let log = EventLog::load(&doc, now);
        let (events, _) = log.since(0, 100);
        assert_eq!(events.len(), 1);
        assert!(events[0]["label"].as_str().unwrap().chars().count() <= MAX_LABEL + 1);
        // The highest seq ever handed out wins, even from an expired event.
        assert_eq!(log.seq(), 9);
        assert_eq!(log.summaries_for(&events)["a"]["text"], "did it");
    }

    #[test]
    fn a_lineage_summary_lands_on_its_latest_finish_and_goes_with_its_root() {
        let mut log = EventLog::default();
        log.append(DAY, Kind::Finished, "w1", &under("r"));
        let latest = log.append(DAY + 1, Kind::Finished, "w2", &under("r"));
        log.set_summary(
            "r",
            "  Root is refactoring auth; both workers finished.  ",
            &["w1".into(), "w2".into()],
            latest,
            DAY + 2,
        );
        let (events, _) = log.since(0, 10);
        assert!(events[0].get("summary").is_none());
        assert_eq!(
            events[1]["summary"],
            "Root is refactoring auth; both workers finished."
        );
        let summaries = log.summaries_for(&events);
        assert_eq!(summaries["r"]["members"], json!(["w1", "w2"]));
        assert_eq!(summaries["r"]["seq"], latest);
        // Forgetting a worker keeps the lineage's summary; forgetting the
        // root drops it.
        log.forget(&["w1".into()]);
        assert!(log.summaries_for(&events).contains_key("r"));
        assert!(log.forget(&["r".into()]));
        let (events, _) = log.since(0, 10);
        assert!(events[1].get("summary").is_none());
        assert!(log.summaries_for(&events).is_empty());
    }

    #[test]
    fn lineages_group_events_by_root_newest_activity_first() {
        let mut log = EventLog::default();
        let named = |root: &str, label: &str| Facts {
            root_id: root.into(),
            label: Some(label.into()),
            ..Default::default()
        };
        log.append(1, Kind::Finished, "old", &named("old", "Old root"));
        log.append(2, Kind::Spawned, "w1", &named("r", "Worker 1"));
        log.append(3, Kind::NeedsYou, "w1", &named("r", "Worker 1"));
        log.append(4, Kind::Finished, "w2", &named("r", "Worker 2"));
        log.set_summary("r", "Two workers on it.", &["w2".into()], 4, 5);
        let (events, _) = log.since(0, 10);
        let lineages = log.lineages(&events, |root| {
            (Some(format!("label of {root}")), Some("/w/app".into()))
        });
        assert_eq!(lineages.len(), 2);
        assert_eq!(lineages[0]["rootId"], "r");
        assert_eq!(lineages[0]["label"], "label of r", "the root had no event");
        assert_eq!(lineages[0]["summary"], "Two workers on it.");
        assert_eq!(lineages[0]["lastAt"], 4);
        let members = lineages[0]["members"].as_array().unwrap();
        assert_eq!(members[0]["sessionId"], "w2");
        assert_eq!(members[1]["lastKind"], "needsYou");
        assert_eq!(lineages[1]["label"], "Old root");
    }
}
