//! The Lookout's fleet event log: what happened on this hub, kept while the
//! Lookout is off so it is current the moment it is opened.
//!
//! Persisted as `lookout-events.json`:
//! `{version, seq, events: [{seq, at, kind, sessionId, rootId, label?,
//! project?, action?, by?, reason?}], summaries: {rootId: {text, at, members,
//! seq, cursors?}}}`. `cursors` maps a member to the conversation sequence
//! number its last summary read up to, so the next one reads only what is
//! new; it never leaves the hub.
//! Every event names its lineage root (`rootId`, the session itself for a
//! root), and summaries are per lineage: one text about the root and the
//! members that finished, stored once under the root (events reference the
//! root; readers join). A summary is current while its `seq` is at least the
//! lineage's newest `finished` event; an older one is shown only as earlier.
//! `by: "lookout"` marks what the Lookout did itself: logged, never unread;
//! `reason` is what the Lookout said it did that for (at most
//! [`MAX_REASON`] characters).
//! `seq` is monotonic and survives a restart (and the expiry of every
//! event). Events and summaries are kept [`KEEP_MS`]; events at most
//! [`MAX_EVENTS`], summaries at most [`MAX_SUMMARIES`], the oldest going
//! first. A file written by an earlier build loads: unknown fields (an
//! event's old `summary` copy) are ignored.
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
/// Longest reason the Lookout gives for a triage change, in characters.
pub const MAX_REASON: usize = 200;
pub const MAX_SUMMARY: usize = 1_000;
/// Members a lineage summary names at most.
const MAX_SUMMARY_MEMBERS: usize = 32;
/// Members a lineage in a briefing lists at most.
const MAX_LINEAGE_MEMBERS: usize = 50;
/// Largest bulk `count` an event carries.
const MAX_COUNT: i64 = 100_000;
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
    /// For `triaged`: what was done (`pin`, `unpin`, `later`, `done`,
    /// `restore`).
    pub action: Option<String>,
    /// `Some("lookout")` when the Lookout did it itself: logged, but never
    /// unread and never in its digest.
    pub by: Option<String>,
    /// Why the Lookout did it, in its own words (only with `by`).
    pub reason: Option<String>,
    /// For a bulk `triaged` (one `sessionTriage.doneMany` or `.restoreMany`
    /// call): how many lineages it changed. The event names the first.
    pub count: Option<usize>,
}

/// The `by` of what the Lookout did itself.
pub const BY_LOOKOUT: &str = "lookout";

/// Whether `event` is the Lookout's own doing.
pub fn by_lookout(event: &Value) -> bool {
    event["by"] == BY_LOOKOUT
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_owned(),
    }
}

/// Where a stored summary keeps its read cursors. Those an older hub kept,
/// under `cursors`, count a Claude or Codex conversation as its engine did
/// before it saved them: they are not read, so the next summary reads the
/// conversation from its start.
const CURSORS: &str = "read_to";

/// A stored summary's read cursors, well-formed only, at most
/// [`MAX_SUMMARY_MEMBERS`].
fn read_cursors(value: &Value) -> BTreeMap<String, u64> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| valid_id(id))
        .filter_map(|(id, seq)| Some((id.clone(), seq.as_u64()?)))
        .take(MAX_SUMMARY_MEMBERS)
        .collect()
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
                    ("action", 16),
                ] {
                    if let Some(text) = event[key].as_str().filter(|t| !t.trim().is_empty()) {
                        kept[key] = json!(clip(text, max));
                    }
                }
                if let Some(count) = event["count"].as_i64().filter(|n| (1..=MAX_COUNT).contains(n)) {
                    kept["count"] = json!(count);
                }
                if by_lookout(event) {
                    kept["by"] = json!(BY_LOOKOUT);
                    if let Some(reason) = event["reason"].as_str().filter(|t| !t.trim().is_empty())
                    {
                        kept["reason"] = json!(clip(reason, MAX_REASON));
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
                let mut kept = json!({
                    "text": clip(text, MAX_SUMMARY),
                    "at": entry["at"].as_i64()?,
                    "members": members,
                    "seq": entry["seq"].as_i64().unwrap_or(0),
                });
                let cursors = read_cursors(&entry[CURSORS]);
                if !cursors.is_empty() {
                    kept[CURSORS] = json!(cursors);
                }
                Some((root.clone(), kept))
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
        if let Some(count) = facts.count {
            event["count"] = json!(count.min(MAX_COUNT as usize));
        }
        if facts.by.as_deref() == Some(BY_LOOKOUT) {
            event["by"] = json!(BY_LOOKOUT);
            if let Some(reason) = facts.reason.as_deref().filter(|r| !r.trim().is_empty()) {
                event["reason"] = json!(clip(reason, MAX_REASON));
            }
        }
        self.events.push(event);
        self.prune(now);
        self.seq
    }

    /// Drop events and summaries older than [`KEEP_MS`], and past their caps.
    pub fn prune(&mut self, now: i64) {
        self.events
            .retain(|event| now - event["at"].as_i64().unwrap_or(0) < KEEP_MS);
        self.summaries
            .retain(|_, summary| now - summary["at"].as_i64().unwrap_or(0) < KEEP_MS);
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

    /// How many events came after `seq`, the Lookout's own left out.
    pub fn unread(&self, seq: i64) -> usize {
        self.events
            .iter()
            .rev()
            .take_while(|event| event["seq"].as_i64().unwrap_or(0) > seq)
            .filter(|event| !by_lookout(event))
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

    /// The cached summaries of the lineages `events` belong to, by root
    /// (without their read cursors, which are the hub's own).
    pub fn summaries_for(&self, events: &[Value]) -> Map<String, Value> {
        let mut out = Map::new();
        for event in events {
            if let Some(root) = event["rootId"].as_str()
                && let Some(summary) = self.summaries.get(root)
            {
                let mut summary = summary.clone();
                if let Some(summary) = summary.as_object_mut() {
                    summary.remove(CURSORS);
                }
                out.insert(root.to_owned(), summary);
            }
        }
        out
    }

    /// Where `root`'s last summary read each member's conversation up to.
    pub fn cursors(&self, root: &str) -> BTreeMap<String, u64> {
        self.summaries
            .get(root)
            .map(|s| read_cursors(&s[CURSORS]))
            .unwrap_or_default()
    }

    /// Record where a summary of `root`'s lineage read up to: `cursors`
    /// replaces those members' and keeps the others', at most
    /// [`MAX_SUMMARY_MEMBERS`] (the new ones first). Needs a stored summary.
    pub fn set_cursors(&mut self, root: &str, cursors: &BTreeMap<String, u64>) {
        let Some(summary) = self.summaries.get_mut(root) else {
            return;
        };
        let mut merged: BTreeMap<String, u64> = BTreeMap::new();
        for (member, seq) in cursors {
            if merged.len() < MAX_SUMMARY_MEMBERS && valid_id(member) {
                merged.insert(member.clone(), *seq);
            }
        }
        for (member, seq) in read_cursors(&summary[CURSORS]) {
            if merged.len() >= MAX_SUMMARY_MEMBERS {
                break;
            }
            merged.entry(member).or_insert(seq);
        }
        summary[CURSORS] = json!(merged);
        self.version += 1;
    }

    /// `root`'s lineage summary, if one is kept.
    pub fn summary(&self, root: &str) -> Option<&Value> {
        self.summaries.get(root)
    }

    /// The seq of the newest `finished` event in `root`'s lineage still
    /// logged (0: none).
    pub fn newest_finished(&self, root: &str) -> i64 {
        self.events
            .iter()
            .filter(|e| e["rootId"] == root && e["kind"] == Kind::Finished.wire())
            .filter_map(|e| e["seq"].as_i64())
            .max()
            .unwrap_or(0)
    }

    /// The text of `root`'s lineage summary, if one is kept.
    pub fn summary_text(&self, root: &str) -> Option<String> {
        self.summaries
            .get(root)
            .and_then(|s| s["text"].as_str())
            .map(str::to_owned)
    }

    /// Make `root`'s summary `by` milliseconds older (tests).
    #[cfg(test)]
    pub fn age_summary(&mut self, root: &str, by: i64) {
        if let Some(summary) = self.summaries.get_mut(root) {
            summary["at"] = json!(summary["at"].as_i64().unwrap_or(0) - by);
        }
    }

    /// `root`'s summary stands, unchanged, for the lineage's `finished`
    /// events up to `seq` too (nothing new was said since it).
    pub fn cover_summary(&mut self, root: &str, seq: i64) {
        let Some(summary) = self.summaries.get_mut(root) else {
            return;
        };
        if seq > summary["seq"].as_i64().unwrap_or(0) {
            summary["seq"] = json!(seq);
            self.version += 1;
        }
    }

    /// Store a lineage summary under its root, covering the lineage's
    /// `finished` events up to `seq`. Its members are `members` (newest
    /// first) and then the previous summary's, at most
    /// [`MAX_SUMMARY_MEMBERS`].
    pub fn set_summary(&mut self, root: &str, text: &str, members: &[String], seq: i64, now: i64) {
        let text = clip(text, MAX_SUMMARY);
        if text.is_empty() || !valid_id(root) {
            return;
        }
        let previous: Vec<String> = self
            .summaries
            .get(root)
            .and_then(|s| s["members"].as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let mut union: Vec<&str> = Vec::new();
        for member in members.iter().chain(previous.iter()) {
            if union.len() >= MAX_SUMMARY_MEMBERS {
                break;
            }
            if valid_id(member) && !union.contains(&member.as_str()) {
                union.push(member);
            }
        }
        let seq = seq.max(
            self.summaries
                .get(root)
                .and_then(|s| s["seq"].as_i64())
                .unwrap_or(0),
        );
        let cursors = self.cursors(root);
        let mut entry = json!({"text": text, "at": now, "members": union, "seq": seq});
        if !cursors.is_empty() {
            entry[CURSORS] = json!(cursors);
        }
        self.summaries.insert(root.to_owned(), entry);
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
    /// of those that are roots.
    pub fn forget(&mut self, ids: &[String]) -> bool {
        let mut changed = false;
        for id in ids {
            changed |= self.summaries.remove(id).is_some();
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
        /// A member's newest event: label, kind, when, and the event
        /// itself when it is a bulk triage.
        type Last<'a> = (Option<&'a str>, &'a str, i64, Option<&'a Value>);
        struct Group<'a> {
            last_at: i64,
            /// The newest `finished` event's seq.
            finished: i64,
            label: Option<&'a str>,
            project: Option<&'a str>,
            members: BTreeMap<&'a str, Last<'a>>,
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
                finished: 0,
                label: None,
                project: None,
                members: BTreeMap::new(),
            });
            group.last_at = group.last_at.max(at);
            if kind == Kind::Finished.wire() {
                group.finished = group.finished.max(event["seq"].as_i64().unwrap_or(0));
            }
            let label = event["label"].as_str();
            if id == root {
                group.label = label.or(group.label);
                group.project = event["project"].as_str().or(group.project);
            } else if group.project.is_none() {
                group.project = event["project"].as_str();
            }
            // A bulk triage carries how many lineages it changed.
            let bulk = event.get("count").filter(|n| n.is_i64()).map(|_| event);
            let member = group.members.entry(id).or_insert((label, kind, at, bulk));
            if at >= member.2 {
                *member = (label.or(member.0), kind, at, bulk);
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
                type Member<'a> = (&'a str, Last<'a>);
                let mut members: Vec<Member> = group.members.into_iter().collect();
                members.sort_by_key(|(_, (_, _, at, _))| std::cmp::Reverse(*at));
                members.truncate(MAX_LINEAGE_MEMBERS);
                let members: Vec<Value> = members
                    .into_iter()
                    .map(|(id, (label, kind, at, bulk))| {
                        let mut member = json!({"sessionId": id, "lastKind": kind, "lastAt": at});
                        if let Some(label) = label {
                            member["label"] = json!(label);
                        }
                        if let Some(event) = bulk {
                            member["count"] = event["count"].clone();
                            if let Some(action) = event["action"].as_str() {
                                member["action"] = json!(action);
                            }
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
                // A summary that predates the lineage's newest finish no
                // longer describes it: shown only as earlier.
                if let Some(summary) = self.summaries.get(root)
                    && let Some(text) = summary["text"].as_str()
                {
                    let key = if summary["seq"].as_i64().unwrap_or(0) >= group.finished {
                        "summary"
                    } else {
                        "earlierSummary"
                    };
                    lineage[key] = json!(text);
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
    fn a_lineage_summary_is_kept_once_under_its_root_and_goes_with_it() {
        let mut log = EventLog::default();
        log.append(DAY, Kind::Finished, "w1", &under("r"));
        let latest = log.append(DAY + 1, Kind::Finished, "w2", &under("r"));
        log.set_summary(
            "r",
            "  Root is refactoring auth; both workers finished.  ",
            &["w2".into(), "w1".into()],
            latest,
            DAY + 2,
        );
        let (events, _) = log.since(0, 10);
        // Events reference the root; the text is stored once.
        assert!(events.iter().all(|e| e.get("summary").is_none()));
        let summaries = log.summaries_for(&events);
        assert_eq!(
            summaries["r"]["text"],
            "Root is refactoring auth; both workers finished."
        );
        assert_eq!(summaries["r"]["members"], json!(["w2", "w1"]));
        assert_eq!(summaries["r"]["seq"], latest);
        // The next summary unions its members with the previous one's.
        log.set_summary(
            "r",
            "Root merged.",
            &["r".into(), "w1".into()],
            latest,
            DAY + 3,
        );
        assert_eq!(
            log.summaries_for(&events)["r"]["members"],
            json!(["r", "w1", "w2"])
        );
        // Forgetting a worker keeps the lineage's summary; forgetting the
        // root drops it.
        log.forget(&["w1".into()]);
        assert!(log.summaries_for(&events).contains_key("r"));
        assert!(log.forget(&["r".into()]));
        assert!(log.summaries_for(&events).is_empty());
    }

    #[test]
    fn read_cursors_are_kept_with_the_summary_but_never_shown() {
        let mut log = EventLog::default();
        // No summary yet: nothing to attach them to.
        log.set_cursors("r", &BTreeMap::from([("r".to_owned(), 5)]));
        assert!(log.cursors("r").is_empty());
        let seq = log.append(DAY, Kind::Finished, "r", &under("r"));
        log.set_summary("r", "Started.", &["r".into()], seq, DAY);
        log.set_cursors(
            "r",
            &BTreeMap::from([("r".to_owned(), 5), ("w".to_owned(), 9)]),
        );
        // A newer summary keeps them; a later read moves only its own.
        log.set_summary("r", "Going.", &["r".into()], seq, DAY + 1);
        log.set_cursors("r", &BTreeMap::from([("r".to_owned(), 7)]));
        let want = BTreeMap::from([("r".to_owned(), 7), ("w".to_owned(), 9)]);
        assert_eq!(log.cursors("r"), want);
        let (events, _) = log.since(0, 10);
        assert!(log.summaries_for(&events)["r"].get(CURSORS).is_none());
        // Saved and loaded, malformed entries dropped.
        let mut value = log.to_value();
        value["summaries"]["r"][CURSORS][""] = json!(1);
        value["summaries"]["r"][CURSORS]["x"] = json!(-1);
        assert_eq!(EventLog::load(&value, DAY).cursors("r"), want);
        // One an older hub wrote is of other numbers.
        let kept = value["summaries"]["r"].as_object_mut().unwrap();
        let old = kept.remove(CURSORS).unwrap();
        kept.insert("cursors".into(), old);
        let old = EventLog::load(&value, DAY);
        assert!(old.cursors("r").is_empty());
        assert_eq!(old.summary("r").unwrap()["text"], "Going.");
    }

    #[test]
    fn summary_members_are_capped() {
        let mut log = EventLog::default();
        let many: Vec<String> = (0..40).map(|i| format!("m{i}")).collect();
        log.set_summary("r", "busy", &many, 1, DAY);
        let more: Vec<String> = (40..50).map(|i| format!("m{i}")).collect();
        log.set_summary("r", "busier", &more, 2, DAY);
        let members = log.summaries["r"]["members"].as_array().unwrap().clone();
        assert_eq!(members.len(), MAX_SUMMARY_MEMBERS);
        assert_eq!(members[0], "m40", "the newest come first");
    }

    #[test]
    fn a_stale_summary_is_shown_only_as_earlier_and_expires() {
        let mut log = EventLog::default();
        let first = log.append(DAY, Kind::Finished, "w1", &under("r"));
        log.set_summary(
            "r",
            "Worker 1 fixed the parser.",
            &["w1".into()],
            first,
            DAY,
        );
        let (events, _) = log.since(0, 10);
        let lineages = log.lineages(&events, |_| (None, None));
        assert_eq!(lineages[0]["summary"], "Worker 1 fixed the parser.");
        // Another member finishes: the summary no longer covers the lineage.
        log.append(DAY + 1, Kind::Finished, "w2", &under("r"));
        let (events, _) = log.since(0, 10);
        let lineages = log.lineages(&events, |_| (None, None));
        assert!(lineages[0].get("summary").is_none());
        assert_eq!(lineages[0]["earlierSummary"], "Worker 1 fixed the parser.");
        // A needsYou alone does not make it stale.
        let mut quiet = EventLog::default();
        let seq = quiet.append(DAY, Kind::Finished, "w1", &under("r"));
        quiet.set_summary("r", "Done.", &[], seq, DAY);
        quiet.append(DAY + 1, Kind::NeedsYou, "w1", &under("r"));
        let (events, _) = quiet.since(0, 10);
        assert_eq!(
            quiet.lineages(&events, |_| (None, None))[0]["summary"],
            "Done."
        );
        // Summaries expire with the events.
        quiet.prune(DAY + KEEP_MS + 1);
        assert!(quiet.summary_text("r").is_none());
    }

    #[test]
    fn the_lookouts_own_doing_is_logged_but_never_unread() {
        let mut log = EventLog::default();
        log.append(DAY, Kind::Finished, "a", &under("a"));
        let mine = Facts {
            root_id: "a".into(),
            action: Some("done".into()),
            by: Some(BY_LOOKOUT.into()),
            reason: Some("The user said the docs lineage is finished.".into()),
            ..Default::default()
        };
        log.append(DAY, Kind::Triaged, "a", &mine);
        assert_eq!(log.unread(0), 1);
        let reloaded = EventLog::load(&log.to_value(), DAY);
        let (events, _) = reloaded.since(0, 10);
        assert_eq!(events[1]["by"], "lookout");
        assert_eq!(
            events[1]["reason"],
            "The user said the docs lineage is finished."
        );
        assert_eq!(reloaded.unread(0), 1);
    }

    #[test]
    fn an_earlier_builds_file_loads_and_drops_event_summary_copies() {
        let old = json!({"seq": 2, "version": 5, "extra": true, "events": [
            {"seq": 2, "at": DAY, "kind": "finished", "sessionId": "w", "rootId": "r", "summary": "old copy", "unknown": 1}
        ], "summaries": {"r": {"text": "Lineage text", "at": DAY, "members": ["w"], "seq": 2}}});
        let log = EventLog::load(&old, DAY);
        let (events, _) = log.since(0, 10);
        assert!(events[0].get("summary").is_none());
        assert_eq!(log.summary_text("r").as_deref(), Some("Lineage text"));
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
