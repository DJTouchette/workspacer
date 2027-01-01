//! Hub-owned "finished, not yet looked at" marks: which sessions ended a
//! turn since a client last opened them.
//!
//! Like `sessionArchive` and `sessionOpen` this is shared VIEW state, so
//! opening a session on one client (native, desktop, mobile) clears it on
//! every other. It never starts, stops or changes a session.
//!
//! A mark is added only when this hub run SEES a turn end: a row whose mode
//! was working (`responding`, `thinking`, a tool…) and is now idle, waiting
//! for input, or stopped. Nothing is inferred from a row that is already idle
//! when first seen (an upgrade, a hub restart, a reconnect), so no old session
//! lights up. `sessionSeen.mark` removes a mark; a session that goes back to
//! work keeps its mark until it is opened or ends another turn.
//!
//! Only a turn that finished, or ran into a usage limit, is marked. One that
//! failed or was cut off says so on its row (`lastTurn`), and needs somebody
//! whether or not a client opened it; one that was stopped needs nobody.
//!
//! The document is `{version, unseen: {sessionId: finishedAtMs}}`, a linked
//! machine's session being `hub:<name>/<id>`. Its marks here are this hub's:
//! opening it on a client of its own hub clears the mark there only. Every
//! accepted change bumps `version`, persists, and publishes the whole document
//! as `sessionSeen.changed`, so a client converges from either the event or a
//! `sessionSeen.get` after a reconnect.
use crate::{Handle, protocol::Event, runtime::params::lenient};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Mutex};
use workspacer_kernel::SessionId;
use workspacer_kernel::turn::{TurnEnd, TurnOutcome};

/// `sessionSeen.mark` parameters.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Mark {
    #[serde(deserialize_with = "lenient")]
    pub session_id: Option<SessionId>,
}

/// Upper bound on marks; past it the oldest go first.
pub const MAX_UNSEEN: usize = 10_000;
/// Rows whose last mode this hub run remembers, to spot a turn ending.
const MAX_TRACKED: usize = 20_000;
const MAX_ID_BYTES: usize = 256;

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_BYTES && !id.chars().any(char::is_control)
}

pub(crate) fn row_id(row: &Value) -> Option<&str> {
    crate::services::sessions::row::SessionRow::new(row)
        .id_wire()
        .filter(|id| valid_id(id))
}

/// A row's mode as a turn sees it. `None` when the row does not say, so a
/// partial row never reads as a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Working,
    /// Waiting on the user's decision: the turn is paused, not over.
    Blocked,
    Done,
}

pub(crate) fn phase(row: &Value) -> Option<Phase> {
    let decision = |key: &str| row.get(key).is_some_and(|v| !v.is_null());
    if decision("pendingApproval") || decision("pendingQuestions") {
        return Some(Phase::Blocked);
    }
    let mode = row["mode"].as_str().or_else(|| row["state"].as_str())?;
    Some(match mode {
        "responding" | "working" | "thinking" | "streaming" | "running" | "tool" | "executing"
        | "compacting" => Phase::Working,
        "approval" | "waiting_approval" | "question" | "waiting_input" => Phase::Blocked,
        "input" | "idle" | "done" | "stopped" | "ended" => Phase::Done,
        _ => return None,
    })
}

/// What the Lookout answers when an agent's report changes nothing for the
/// user (its doctrine and the report's tail tell it to).
pub(crate) const NOTED: &str = "Noted";

/// The Lookout's turn ended with nothing for the user to read: no mark, no
/// notification.
pub(crate) fn quiet(row: &Value) -> bool {
    row["lookout"] == true
        && TurnEnd::read(&row["lastTurn"])
            .and_then(|turn| turn.reply)
            .is_some_and(|reply| reply.trim_end_matches('.').eq_ignore_ascii_case(NOTED))
}

pub struct SessionSeen {
    document: Mutex<Value>,
    path: Option<PathBuf>,
    hub: Option<Handle>,
    /// Each tracked session's last phase in this hub run.
    phases: Mutex<BTreeMap<String, Phase>>,
}

fn sanitize(unseen: &Value) -> Map<String, Value> {
    let mut entries: Vec<(String, i64)> = unseen
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| valid_id(id))
        .filter_map(|(id, at)| Some((id.clone(), at.as_i64()?)))
        .collect();
    // Newest kept when a hand-edited file is over the cap.
    entries.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    entries
        .into_iter()
        .take(MAX_UNSEEN)
        .map(|(id, at)| (id, json!(at)))
        .collect()
}

impl SessionSeen {
    pub fn open(path: Option<PathBuf>, hub: Option<Handle>) -> Self {
        let mut document = json!({"version":0,"unseen":{}});
        if let Some(path) = &path {
            match std::fs::read(path) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(value) if value.is_object() => {
                        document = json!({
                            "version": value["version"].as_i64().unwrap_or(0).max(0),
                            "unseen": sanitize(&value["unseen"]),
                        });
                    }
                    _ => eprintln!("session seen: persisted document is invalid; starting empty"),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => eprintln!("session seen: could not read persisted document: {e}"),
            }
        }
        Self {
            document: Mutex::new(document),
            path,
            hub,
            phases: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn get(&self) -> Value {
        self.document.lock().unwrap().clone()
    }

    /// Fold one observed session row in: a working → done transition marks
    /// the session unseen, or drops an older mark when the turn did not
    /// finish. Returns whether the document changed.
    pub fn observe(&self, row: &Value) -> bool {
        row_id(row).is_some_and(|id| self.observe_as(id, row))
    }

    /// [`Self::observe`] for a row the linked machine `host` sent, kept under
    /// the key every client lists it by.
    pub(crate) fn observe_linked(&self, host: &str, row: &Value) -> bool {
        let key = row_id(row).map(|id| super::linked_key(host, id));
        key.is_some_and(|key| valid_id(&key) && self.observe_as(&key, row))
    }

    fn observe_as(&self, id: &str, row: &Value) -> bool {
        let Some(now) = phase(row) else {
            return false;
        };
        let before = {
            let mut phases = self.phases.lock().unwrap();
            if phases.len() >= MAX_TRACKED && !phases.contains_key(id) {
                phases.clear();
            }
            phases.insert(id.to_owned(), now)
        };
        if !(before == Some(Phase::Working) && now == Phase::Done) {
            return false;
        }
        // The provider refused to resume it: no turn ran, so none finished.
        if row["resumeRefused"] == true || quiet(row) {
            return false;
        }
        let turn = TurnEnd::read(&row["lastTurn"]).map(|turn| turn.outcome);
        let at = chrono::Utc::now().timestamp_millis();
        self.change(|unseen| {
            if !matches!(
                turn,
                None | Some(TurnOutcome::Finished | TurnOutcome::Limit)
            ) {
                return unseen.remove(id).is_some();
            }
            if unseen.len() >= MAX_UNSEEN && !unseen.contains_key(id) {
                let oldest = unseen
                    .iter()
                    .min_by_key(|(_, at)| at.as_i64().unwrap_or(0))
                    .map(|(id, _)| id.clone());
                if let Some(oldest) = oldest {
                    unseen.remove(&oldest);
                }
            }
            unseen.insert(id.to_owned(), json!(at));
            true
        })
        .unwrap_or_else(|error| {
            eprintln!("session seen: could not record a finished turn: {error}");
            false
        })
    }

    /// `{sessionId}`: the user looked at this session; clear its mark.
    /// Idempotent: an unmarked session keeps the version and publishes nothing.
    pub fn mark(&self, params: Mark) -> Result<Value> {
        let Some(id) = params.session_id.as_ref().map(SessionId::as_str) else {
            bail!("sessionSeen.mark requires {{ sessionId }}");
        };
        if !valid_id(id) {
            bail!("sessionSeen.mark: invalid sessionId");
        }
        self.change(|unseen| unseen.remove(id).is_some())?;
        Ok(self.get())
    }

    /// The session was deleted for good. Whether it had a mark.
    pub fn forget(&self, id: &str) -> Result<bool> {
        self.phases.lock().unwrap().remove(id);
        self.change(|unseen| unseen.remove(id).is_some())
    }

    /// Apply `edit` to the marks; when it reports a change, bump the version,
    /// persist, then publish.
    fn change(&self, edit: impl FnOnce(&mut Map<String, Value>) -> bool) -> Result<bool> {
        let mut document = self.document.lock().unwrap();
        let mut next = document.clone();
        if !edit(next["unseen"].as_object_mut().expect("unseen map")) {
            return Ok(false);
        }
        next["version"] = json!(document["version"].as_i64().unwrap_or(0) + 1);
        if let Some(path) = &self.path {
            crate::services::platform::atomic_json(path, &next, false)?;
        }
        *document = next;
        if let Some(hub) = &self.hub
            && let Err(error) =
                hub.publish(Event::new("sessionSeen.changed", "hub", document.clone()))
        {
            eprintln!(
                "session seen: version {} is committed but its change event could not be queued: {error}",
                document["version"]
            );
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::params::parse;

    fn row(id: &str, mode: &str) -> Value {
        json!({"sessionId": id, "mode": mode})
    }

    /// Two machines can have a session of one id: each has its own mark, and
    /// opening one leaves the other's.
    #[test]
    fn a_linked_sessions_turn_is_marked_under_the_key_clients_list_it_by() {
        let seen = SessionSeen::open(None, None);
        assert!(!seen.observe(&row("a", "responding")));
        assert!(!seen.observe_linked("studio", &row("a", "input")));
        assert!(!seen.observe_linked("studio", &row("a", "responding")));
        assert!(seen.observe_linked("studio", &row("a", "input")));
        assert!(seen.observe(&row("a", "input")));
        let marked = |id: &str| seen.get()["unseen"].get(id).is_some();
        assert!(marked("a") && marked("hub:studio/a"));
        let key = json!({"sessionId": "hub:studio/a"});
        seen.mark(parse(key).unwrap()).unwrap();
        assert!(marked("a") && !marked("hub:studio/a"));
    }

    #[test]
    fn a_turn_that_did_not_finish_is_not_marked_finished() {
        let ended = |outcome: &str| {
            let mut row = row("a", "input");
            row["lastTurn"] = json!({"outcome": outcome, "at": 1});
            row
        };
        for (outcome, marked) in [
            ("finished", true),
            ("limit", true),
            // A word a later engine says: as if it said nothing.
            ("vaporized", true),
            ("failed", false),
            ("sign_in", false),
            ("stopped", false),
            ("interrupted", false),
            ("blocked", false),
        ] {
            let seen = SessionSeen::open(None, None);
            seen.observe(&row("a", "responding"));
            seen.observe(&row("a", "input"));
            assert!(seen.get()["unseen"]["a"].is_i64());
            // It goes on, and that turn ends like this.
            seen.observe(&row("a", "responding"));
            seen.observe(&ended(outcome));
            assert_eq!(seen.get()["unseen"]["a"].is_i64(), marked, "{outcome}");
        }
    }

    #[test]
    fn only_an_observed_turn_end_marks_and_opening_clears_it() {
        let seen = SessionSeen::open(None, None);
        // Already idle when first seen: nothing is inferred.
        assert!(!seen.observe(&row("a", "input")));
        assert!(!seen.observe(&row("a", "responding")));
        assert!(seen.observe(&row("a", "input")));
        assert!(seen.get()["unseen"]["a"].is_i64());
        assert_eq!(seen.get()["version"], 1);
        // Repeats of the same idle row change nothing.
        assert!(!seen.observe(&row("a", "input")));
        let doc = seen
            .mark(parse(json!({"sessionId": "a"})).unwrap())
            .unwrap();
        assert_eq!(doc, json!({"version": 2, "unseen": {}}));
        // Marking again is a no-op.
        assert_eq!(
            seen.mark(parse(json!({"sessionId": "a"})).unwrap())
                .unwrap()["version"],
            2
        );
    }

    /// The assistant hears every report of the agents it started; the user is
    /// told only of the turns that say something.
    #[test]
    fn a_report_the_assistant_only_noted_marks_nothing() {
        let seen = SessionSeen::open(None, None);
        let end = |lookout: bool, reply: &str| {
            seen.observe(&row("a", "responding"));
            seen.observe(&json!({"sessionId":"a","mode":"input","lookout":lookout,
                "lastTurn":{"outcome":"finished","at":1,"reply":reply}}))
        };
        assert!(!end(true, NOTED) && !end(true, "Noted."));
        assert_eq!(seen.get()["unseen"], json!({}));
        assert!(end(true, "Both agents are done."));
        // What the user has not read yet stays marked.
        assert!(!end(true, NOTED));
        assert!(seen.get()["unseen"]["a"].is_i64());
        assert!(end(false, NOTED), "anybody else's words are for the user");
        for text in [
            include_str!("../../../assets/lookout-doctrine.md"),
            include_str!("../../../assets/fleet-messages.json"),
        ] {
            assert!(text.contains(NOTED));
        }
    }

    #[test]
    fn a_refused_resume_finished_nothing() {
        let seen = SessionSeen::open(None, None);
        seen.observe(&row("a", "responding"));
        for mode in ["input", "stopped"] {
            assert!(
                !seen.observe(&json!({"sessionId":"a","mode":mode,"resumeRefused":true})),
                "{mode}"
            );
        }
        // Its next life's turn counts again.
        seen.observe(&row("a", "responding"));
        assert!(seen.observe(&row("a", "input")));
    }

    #[test]
    fn a_decision_pauses_the_turn_and_partial_rows_are_ignored() {
        let seen = SessionSeen::open(None, None);
        seen.observe(&row("a", "thinking"));
        // An approval is not the end of the turn.
        assert!(!seen.observe(
            &json!({"sessionId":"a","mode":"input","pendingApproval":{"toolName":"Bash"}})
        ));
        // A row without a mode says nothing.
        assert!(!seen.observe(&json!({"sessionId":"a","usage":{}})));
        seen.observe(&row("a", "responding"));
        // Stopping mid-turn also ends it.
        assert!(seen.observe(&row("a", "stopped")));
        // Snake-case ids and states are read too.
        seen.observe(&json!({"session_id":"b","state":"working"}));
        assert!(seen.observe(&json!({"session_id":"b","state":"idle"})));
        assert_eq!(seen.get()["unseen"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn marks_persist_across_reopen_and_bad_input_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-seen.json");
        let seen = SessionSeen::open(Some(path.clone()), None);
        seen.observe(&row("a", "working"));
        seen.observe(&row("a", "done"));
        let reopened = SessionSeen::open(Some(path.clone()), None);
        assert_eq!(reopened.get(), seen.get());
        assert!(reopened.mark(parse(json!({})).unwrap()).is_err());
        assert!(
            reopened
                .mark(parse(json!({"sessionId": ""})).unwrap())
                .is_err()
        );
        std::fs::write(&path, br#"{"version":-3,"unseen":{"ok":5,"bad":"x","":1}}"#).unwrap();
        assert_eq!(
            SessionSeen::open(Some(path), None).get(),
            json!({"version":0,"unseen":{"ok":5}})
        );
    }
}
