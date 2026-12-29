//! Turn checkpoints (every provider): the engine snapshots a session's work
//! tree with git when each agent turn starts and ends. This reads the hub's
//! answers (`sessions.checkpoints`, `sessions.turnDiff`,
//! `sessions.restoreCheckpoint`) into typed values, and places each recorded
//! turn on the transcript turn it belongs to.
//!
//! **Placement.** A recorded turn carries `anchorAt`, the timestamp of the
//! turn's last conversation item, read from the conversation itself, so it
//! is on the same clock as the transcript's own timestamps. A turn goes on
//! the last transcript turn that started at or before it. Only a turn
//! without an anchor falls back to the engine's own `startedAt`, with
//! [`CLOCK_SKEW_MS`] of slack for the two clocks. A turn that lands before
//! everything loaded (an older page) is not placed at all.
use serde_json::Value;
use std::collections::BTreeMap;

use crate::conversation::presentation::head;

/// Slack, in milliseconds, for the engine's clock against the transcript's
/// when a turn has no conversation anchor.
pub const CLOCK_SKEW_MS: i64 = 2_000;

/// Whether `id` can be named to the engine as a session with checkpoints
/// (`[A-Za-z0-9._-]`, no `..`, git refname rules); the engine checks again.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.ends_with(".lock")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A digits-only restore id (an Undo).
pub fn valid_restore_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

/// A git object id: the `previewTree` a preview names and its confirm
/// sends back.
pub fn valid_tree_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The sessions a turn or a restore shares its folder with; none from a hub
/// that does not say.
fn session_ids(value: &Value) -> Vec<String> {
    let ids = value.as_array().into_iter().flatten();
    ids.filter_map(Value::as_str)
        .take(20)
        .map(|id| head(id, 128))
        .collect()
}

/// "may include work by writer and tester", from the names those sessions go
/// by here; `None` for one this app does not know.
pub fn shared_note(names: &[Option<String>]) -> Option<String> {
    let mut known: Vec<&str> = names.iter().flatten().map(String::as_str).collect();
    known.dedup();
    let unknown = names.iter().filter(|name| name.is_none()).count();
    let rest = match unknown {
        0 => None,
        1 if known.is_empty() => Some("another session".to_owned()),
        1 => Some("one more session".to_owned()),
        n if known.is_empty() => Some(format!("{n} other sessions")),
        n => Some(format!("{n} more sessions")),
    };
    let all: Vec<&str> = known.into_iter().chain(rest.as_deref()).collect();
    let (last, before) = all.split_last()?;
    Some(if before.is_empty() {
        format!("may include work by {last}")
    } else {
        format!("may include work by {} and {last}", before.join(", "))
    })
}

/// One recorded turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckpointTurn {
    pub turn: u64,
    /// Engine clock, ms.
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    /// Transcript clock, ms: the turn's last conversation item.
    pub anchor_at: Option<i64>,
    pub files: u64,
    pub insertions: u64,
    pub deletions: u64,
    /// HEAD moved during the turn (a commit, a checkout).
    pub head_moved: bool,
    /// Files the turn pulled: left out of its changes.
    pub pulled_files: u64,
    /// Files in which its changes and pulled ones cannot be told apart:
    /// counted whole.
    pub mixed_files: u64,
    /// The engine could not tell pulled code apart, so it is counted.
    pub pulled_unknown: bool,
    /// The other sessions at work in the same folder during the turn: its
    /// changes may be theirs.
    pub shared_with: Vec<String>,
    /// Both snapshots exist (an unfinished turn has only its start).
    pub complete: bool,
}

impl CheckpointTurn {
    fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            turn: value["turn"].as_u64()?,
            started_at: value["startedAt"].as_i64(),
            ended_at: value["endedAt"].as_i64(),
            anchor_at: value["anchorAt"].as_i64(),
            files: value["files"].as_u64().unwrap_or(0),
            insertions: value["insertions"].as_u64().unwrap_or(0),
            deletions: value["deletions"].as_u64().unwrap_or(0),
            head_moved: value["headMoved"].as_bool().unwrap_or(false),
            pulled_files: value["pulledFiles"].as_u64().unwrap_or(0),
            mixed_files: value["mixedFiles"].as_u64().unwrap_or(0),
            pulled_unknown: value["pulledUnknown"].as_bool().unwrap_or(false),
            shared_with: session_ids(&value["sharedWith"]),
            complete: value["complete"].as_bool().unwrap_or(false),
        })
    }

    /// What to know about these changes when commits came or went during the
    /// turn, and whether it is a warning.
    pub fn head_note(&self) -> Option<(String, bool)> {
        let files = |n: u64| format!("{n} file{}", if n == 1 { "" } else { "s" });
        let left_out = (self.pulled_files > 0).then(|| {
            format!(
                "Code pulled during this turn is left out ({}).",
                files(self.pulled_files)
            )
        });
        let warning = if self.pulled_unknown {
            "Any code pulled during this turn could not be told apart, so it is counted here too."
                .into()
        } else if self.mixed_files > 0 {
            format!(
                "In {}, pulled code cannot be told apart, so all of it is shown.",
                files(self.mixed_files)
            )
        } else if left_out.is_some() || !self.head_moved {
            return left_out.map(|text| (text, false));
        } else {
            "HEAD moved during this turn (a commit or a checkout). This shows how the files changed, not the commits.".into()
        };
        let parts: Vec<String> = left_out.into_iter().chain([warning]).collect();
        Some((parts.join(" "), true))
    }
}

/// `sessions.checkpoints`: one session's recorded turns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckpointList {
    pub session: String,
    pub enabled: bool,
    /// The session works in a git work tree.
    pub available: bool,
    /// A turn is running or settling; restoring waits.
    pub working: bool,
    /// The work tree's root, which the changed files' paths hang from.
    pub root: Option<String>,
    /// Why there are none (not a git work tree...).
    pub reason: Option<String>,
    /// Captures keep being skipped: how many in a row, and the last reason.
    pub stalled: Option<(u64, String)>,
    /// Oldest first; only finished turns that changed something.
    pub turns: Vec<CheckpointTurn>,
}

impl CheckpointList {
    pub fn parse(reply: &Value) -> Option<Self> {
        let session = reply["sessionId"].as_str()?.to_owned();
        let mut turns: Vec<CheckpointTurn> = reply["turns"]
            .as_array()?
            .iter()
            .filter_map(CheckpointTurn::parse)
            .filter(|t| t.complete && t.files > 0)
            .collect();
        turns.sort_by_key(|t| t.turn);
        turns.truncate(1_000);
        Some(Self {
            session,
            enabled: reply["enabled"].as_bool().unwrap_or(true),
            available: reply["available"].as_bool().unwrap_or(false),
            working: reply["working"].as_bool().unwrap_or(false),
            root: reply["repo"].as_str().map(str::to_owned),
            reason: reply["reason"].as_str().map(|r| head(r, 300)),
            stalled: reply["stalled"]["count"].as_u64().map(|count| {
                (
                    count,
                    head(
                        reply["stalled"]["reason"].as_str().unwrap_or("unknown"),
                        300,
                    ),
                )
            }),
            turns,
        })
    }

    /// The notice for captures that keep being skipped, so the feature does
    /// not go quietly off.
    pub fn stalled_notice(&self) -> Option<String> {
        let (count, reason) = self.stalled.as_ref()?;
        Some(format!(
            "Turn changes are not being recorded for this chat: the last {count} captures were skipped ({reason})."
        ))
    }

    pub fn turn(&self, turn: u64) -> Option<&CheckpointTurn> {
        self.turns.iter().find(|t| t.turn == turn)
    }
}

/// One file a turn changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub old_path: Option<String>,
    /// `added`, `modified`, `deleted`, `renamed`, `copied`, `typechange`.
    pub status: String,
    pub insertions: u64,
    pub deletions: u64,
    pub binary: bool,
}

impl ChangedFile {
    /// The status as one letter, the way the review list shows it.
    pub fn letter(&self) -> &'static str {
        match self.status.as_str() {
            "added" => "A",
            "deleted" => "D",
            "renamed" => "R",
            "copied" => "C",
            "typechange" => "T",
            _ => "M",
        }
    }
}

/// `sessions.turnDiff`: what one turn changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnDiff {
    pub session: String,
    pub turn: u64,
    pub files: Vec<ChangedFile>,
    /// Unified patch, cut at 1 MiB (`truncated`).
    pub patch: String,
    pub truncated: bool,
    pub head_moved: bool,
}

impl TurnDiff {
    pub fn parse(reply: &Value) -> Option<Self> {
        let files = reply["files"]
            .as_array()?
            .iter()
            .take(5_000)
            .filter_map(|f| {
                Some(ChangedFile {
                    path: head(f["path"].as_str()?, 1_024),
                    old_path: f["oldPath"].as_str().map(|p| head(p, 1_024)),
                    status: f["status"].as_str().unwrap_or("modified").to_owned(),
                    insertions: f["insertions"].as_u64().unwrap_or(0),
                    deletions: f["deletions"].as_u64().unwrap_or(0),
                    binary: f["binary"].as_bool().unwrap_or(false),
                })
            })
            .collect();
        Some(Self {
            session: reply["sessionId"].as_str()?.to_owned(),
            turn: reply["turn"].as_u64()?,
            files,
            patch: reply["patch"].as_str().unwrap_or_default().to_owned(),
            truncated: reply["truncated"].as_bool().unwrap_or(false),
            head_moved: reply["headMoved"].as_bool().unwrap_or(false),
        })
    }
}

/// What a restore names: the turn to go back to before, or a restore to
/// undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreTarget {
    Turn(u64),
    Undo(String),
}

/// `sessions.restoreCheckpoint`: what a restore would do (a preview) or did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestorePlan {
    pub applied: bool,
    /// Files put back to their content before the turn.
    pub restore: Vec<String>,
    /// Files the turn created, removed.
    pub delete: Vec<String>,
    /// Files the turn deleted, written again.
    pub recreate: Vec<String>,
    /// Paths left alone, with the reason.
    pub skipped: Vec<(String, String)>,
    /// Files changed after the turn too: restoring loses those edits.
    pub outside_changes: Vec<String>,
    /// The other sessions at work in the folder since the turn began, whose
    /// changes a restore may take away too.
    pub shared_with: Vec<String>,
    pub head_moved: bool,
    /// Files a pull, a rebase or a merge brought from a remote since: a
    /// restore leaves what they changed alone. 0 from an older engine.
    pub pulled_files: u64,
    /// The branch the folder was on then and the one it is on now, when files
    /// of the first come back into the second.
    pub switched: Option<(String, String)>,
    /// The safety snapshot an applied restore took: what Undo puts back.
    pub undo: Option<String>,
    /// The snapshot a preview compared: its confirm names it, and the
    /// engine refuses the confirm if the files changed since.
    pub preview_tree: Option<String>,
}

impl RestorePlan {
    pub fn parse(reply: &Value) -> Option<Self> {
        let paths = |key: &str| -> Option<Vec<String>> {
            Some(
                reply[key]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .take(10_000)
                    .map(|p| head(p, 1_024))
                    .collect(),
            )
        };
        Some(Self {
            applied: reply["applied"].as_bool()?,
            restore: paths("restore")?,
            delete: paths("delete")?,
            recreate: paths("recreate")?,
            skipped: reply["skipped"]
                .as_array()
                .map(|skipped| {
                    skipped
                        .iter()
                        .take(1_000)
                        .filter_map(|s| {
                            Some((
                                head(s["path"].as_str()?, 1_024),
                                head(s["reason"].as_str().unwrap_or_default(), 300),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            outside_changes: paths("outsideChanges").unwrap_or_default(),
            shared_with: session_ids(&reply["sharedWith"]),
            head_moved: reply["headMoved"].as_bool().unwrap_or(false),
            pulled_files: reply["pulledFiles"].as_u64().unwrap_or(0),
            switched: reply["switched"]["from"]
                .as_str()
                .zip(reply["switched"]["to"].as_str())
                .map(|(from, to)| (head(from, 200), head(to, 200))),
            undo: reply["undo"]
                .as_str()
                .filter(|u| valid_restore_id(u))
                .map(str::to_owned),
            preview_tree: reply["previewTree"]
                .as_str()
                .filter(|t| valid_tree_id(t))
                .map(str::to_owned),
        })
    }

    /// How many files it touches.
    pub fn count(&self) -> usize {
        self.restore.len() + self.delete.len() + self.recreate.len()
    }

    /// That pulled code stays, when there is any.
    pub fn pulled_note(&self) -> Option<String> {
        match self.pulled_files {
            0 => None,
            1 => Some("Code pulled since then stays (1 file).".into()),
            n => Some(format!("Code pulled since then stays ({n} files).")),
        }
    }

    /// The warning for a folder that is on another branch by now.
    pub fn switched_note(&self) -> Option<String> {
        let (from, to) = self.switched.as_ref()?;
        Some(format!(
            "This folder was on {from} then and is on {to} now. Files that only {from} has come back too."
        ))
    }

    /// "2 files restored, 1 removed, 1 recreated" (or "would be").
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        let files = |n: usize| format!("{n} file{}", if n == 1 { "" } else { "s" });
        if !self.restore.is_empty() {
            parts.push(format!("{} put back", files(self.restore.len())));
        }
        if !self.delete.is_empty() {
            parts.push(format!("{} removed", files(self.delete.len())));
        }
        if !self.recreate.is_empty() {
            parts.push(format!("{} recreated", files(self.recreate.len())));
        }
        if parts.is_empty() {
            return "Nothing to restore: the files already match.".into();
        }
        parts.join(", ")
    }
}

/// The Undo id a restore that stopped part way names in its error
/// ("restoring stopped part way: … (undo: 1712345678901)").
pub fn undo_in_error(error: &str) -> Option<String> {
    let at = error.rfind("(undo: ")? + "(undo: ".len();
    let id = error[at..].split(')').next()?;
    valid_restore_id(id).then(|| id.to_owned())
}

/// One transcript turn, for placement: the row it ends on and when it
/// started (its first timestamped row, on the transcript's clock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub end: usize,
    pub started: Option<i64>,
}

/// The transcript turns of `rows`: each runs from a `You` row (or the
/// first row) to the row before the next `You`, and ends on a row that is
/// not `You`. `stamp(row)` is a row's earliest timestamp.
pub fn segments<R>(
    rows: &[R],
    is_you: impl Fn(&R) -> bool,
    stamp: impl Fn(&R) -> Option<i64>,
) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut start = 0;
    for ix in 0..rows.len() {
        let last = ix + 1 == rows.len() || is_you(&rows[ix + 1]);
        if !last {
            continue;
        }
        if !is_you(&rows[ix]) {
            let started = rows[start..=ix].iter().filter_map(&stamp).min();
            out.push(Segment { end: ix, started });
        }
        start = ix + 1;
    }
    out
}

/// Which recorded turns go on which transcript turn: the row index each
/// ends on, and the turn numbers placed there (see the module docs).
pub fn place(turns: &[CheckpointTurn], segments: &[Segment]) -> BTreeMap<usize, Vec<u64>> {
    let mut placed: BTreeMap<usize, Vec<u64>> = BTreeMap::new();
    for turn in turns {
        let at = match (turn.anchor_at, turn.started_at) {
            (Some(anchor), _) => anchor,
            (None, Some(started)) => started + CLOCK_SKEW_MS,
            (None, None) => continue,
        };
        if let Some(segment) = segments
            .iter()
            .filter(|s| s.started.is_some_and(|started| started <= at))
            .max_by_key(|s| (s.started, s.end))
        {
            placed.entry(segment.end).or_default().push(turn.turn);
        }
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn turn(n: u64, anchor: Option<i64>, started: Option<i64>) -> CheckpointTurn {
        CheckpointTurn {
            turn: n,
            anchor_at: anchor,
            started_at: started,
            files: 1,
            complete: true,
            ..Default::default()
        }
    }

    #[test]
    fn session_and_restore_ids_are_validated_before_any_call() {
        for good in ["s1", "a.b_c-9", "0d6f1a2b-uuid"] {
            assert!(valid_session_id(good), "{good}");
        }
        for bad in [
            "",
            "a/b",
            "..",
            "a..b",
            ".a",
            "a.",
            "x.lock",
            "a b",
            "a\0",
            &"x".repeat(129),
        ] {
            assert!(!valid_session_id(bad), "{bad:?}");
        }
        assert!(valid_restore_id("1712345678901"));
        for bad in ["", "-1", "12a", "../x", &"9".repeat(21)] {
            assert!(!valid_restore_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_shared_folder_names_who_else_worked_there() {
        let name = |n: &str| Some(n.to_owned());
        assert_eq!(shared_note(&[]), None);
        assert_eq!(
            shared_note(&[name("writer")]).unwrap(),
            "may include work by writer"
        );
        assert_eq!(
            shared_note(&[name("writer"), None, name("tester")]).unwrap(),
            "may include work by writer, tester and one more session"
        );
        assert_eq!(
            shared_note(&[None]).unwrap(),
            "may include work by another session"
        );
        assert_eq!(
            shared_note(&[None, None]).unwrap(),
            "may include work by 2 other sessions"
        );
    }

    #[test]
    fn the_list_keeps_finished_turns_that_changed_files_in_order() {
        let list = CheckpointList::parse(&json!({
            "sessionId": "s1", "enabled": true, "available": true, "working": false,
            "turns": [
                {"turn": 3, "complete": true, "files": 2, "insertions": 5, "deletions": 1,
                 "startedAt": 100, "endedAt": 200, "anchorAt": 190, "headMoved": true},
                {"turn": 1, "complete": true, "files": 1, "insertions": 1, "deletions": 0},
                {"turn": 2, "complete": true, "files": 0},
                {"turn": 4, "complete": false, "files": 0}
            ]
        }))
        .unwrap();
        assert_eq!(
            list.turns.iter().map(|t| t.turn).collect::<Vec<_>>(),
            [1, 3]
        );
        let three = list.turn(3).unwrap();
        assert!(three.head_moved);
        assert_eq!(three.anchor_at, Some(190));
        assert_eq!((three.files, three.insertions, three.deletions), (2, 5, 1));
        assert!(CheckpointList::parse(&json!({"turns": []})).is_none());
        assert_eq!(list.stalled_notice(), None);
        let stalled = CheckpointList::parse(&json!({
            "sessionId": "s1", "turns": [],
            "stalled": {"count": 4, "reason": "a merge is in progress"}
        }))
        .unwrap();
        assert_eq!(stalled.stalled, Some((4, "a merge is in progress".into())));
        assert_eq!(
            stalled.stalled_notice().as_deref(),
            Some(
                "Turn changes are not being recorded for this chat: the last 4 captures were skipped (a merge is in progress)."
            )
        );
    }

    #[test]
    fn a_turn_says_what_became_of_the_code_it_pulled() {
        let note = |value: Value| {
            let mut whole = json!({"turn": 1, "complete": true, "files": 1, "headMoved": true});
            let all = whole.as_object_mut().unwrap();
            all.extend(value.as_object().unwrap().clone());
            CheckpointTurn::parse(&whole).unwrap().head_note()
        };
        // An older engine only says that HEAD moved.
        let (text, warns) = note(json!({})).unwrap();
        assert!(text.starts_with("HEAD moved") && warns);
        assert_eq!(note(json!({"headMoved": false})), None);
        assert_eq!(
            note(json!({"pulledFiles": 1})).unwrap(),
            (
                "Code pulled during this turn is left out (1 file).".into(),
                false
            )
        );
        let (text, warns) = note(json!({"pulledFiles": 2, "mixedFiles": 1})).unwrap();
        assert_eq!(
            text,
            "Code pulled during this turn is left out (2 files). In 1 file, pulled code cannot be told apart, so all of it is shown."
        );
        assert!(warns);
        let (text, warns) = note(json!({"pulledUnknown": true})).unwrap();
        assert!(text.contains("could not be told apart") && warns);
    }

    #[test]
    fn diffs_and_restore_plans_parse_and_bad_undo_ids_are_dropped() {
        let diff = TurnDiff::parse(&json!({
            "sessionId": "s1", "turn": 2, "patch": "diff --git a/a b/a\n", "truncated": true,
            "files": [{"path": "b.txt", "oldPath": "a.txt", "status": "renamed",
                       "insertions": 1, "deletions": 0, "binary": false}]
        }))
        .unwrap();
        assert_eq!(diff.files[0].letter(), "R");
        assert_eq!(diff.files[0].old_path.as_deref(), Some("a.txt"));
        assert!(diff.truncated);

        let plan = RestorePlan::parse(&json!({
            "applied": true, "restore": ["a.txt"], "delete": ["new.txt"], "recreate": [],
            "skipped": [{"path": "sub", "reason": "a submodule"}],
            "outsideChanges": ["a.txt"], "undo": "1712345678901", "pulledFiles": 3,
            "switched": {"from": "main", "to": "release"}
        }))
        .unwrap();
        assert_eq!(
            plan.pulled_note().as_deref(),
            Some("Code pulled since then stays (3 files).")
        );
        assert_eq!(
            plan.switched_note().as_deref(),
            Some(
                "This folder was on main then and is on release now. Files that only main has come back too."
            )
        );
        assert_eq!(plan.count(), 2);
        assert_eq!(plan.summary(), "1 file put back, 1 file removed");
        assert_eq!(plan.undo.as_deref(), Some("1712345678901"));
        assert_eq!(plan.skipped, [("sub".into(), "a submodule".into())]);
        let odd = RestorePlan::parse(&json!({
            "applied": false, "restore": [], "delete": [], "recreate": [], "undo": "../x"
        }))
        .unwrap();
        assert_eq!(odd.undo, None);
        assert_eq!(odd.pulled_note(), None);
        assert_eq!(odd.switched_note(), None);
        assert_eq!(plan.preview_tree, None);
        let previewed = RestorePlan::parse(&json!({
            "applied": false, "restore": [], "delete": [], "recreate": [],
            "previewTree": "0123456789abcdef0123456789abcdef01234567"
        }))
        .unwrap();
        assert_eq!(
            previewed.preview_tree.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        let bad = RestorePlan::parse(&json!({
            "applied": false, "restore": [], "delete": [], "recreate": [],
            "previewTree": "--upload-pack=x"
        }))
        .unwrap();
        assert_eq!(bad.preview_tree, None);
        assert_eq!(
            odd.summary(),
            "Nothing to restore: the files already match."
        );
        assert_eq!(
            undo_in_error("restoring stopped part way: disk full (undo: 1712345678901)"),
            Some("1712345678901".into())
        );
        assert_eq!(undo_in_error("(undo: ../x)"), None);
        assert_eq!(undo_in_error("the session is working"), None);
    }

    #[test]
    fn segments_end_on_the_last_row_before_each_user_message() {
        // You, Assistant, Tool | You, Assistant | You (no reply yet)
        let rows = [
            (true, Some(10)),
            (false, Some(12)),
            (false, None),
            (true, Some(30)),
            (false, Some(31)),
            (true, Some(50)),
        ];
        let segs = segments(&rows, |r| r.0, |r| r.1);
        assert_eq!(
            segs,
            [
                Segment {
                    end: 2,
                    started: Some(10)
                },
                Segment {
                    end: 4,
                    started: Some(30)
                },
            ]
        );
    }

    #[test]
    fn turns_are_placed_by_their_anchor_and_survive_engine_clock_skew() {
        let segs = [
            Segment {
                end: 2,
                started: Some(1_000),
            },
            Segment {
                end: 5,
                started: Some(5_000),
            },
            Segment {
                end: 9,
                started: Some(9_000),
            },
        ];
        // The anchor is on the transcript's clock, so the engine's own times
        // do not matter even when they are minutes off.
        let placed = place(
            &[
                turn(1, Some(1_500), Some(400_000)),
                turn(2, Some(6_000), Some(-400_000)),
                turn(3, Some(9_000), None),
            ],
            &segs,
        );
        assert_eq!(placed.get(&2), Some(&vec![1]));
        assert_eq!(placed.get(&5), Some(&vec![2]));
        assert_eq!(placed.get(&9), Some(&vec![3]));
        // No anchor: the engine's start, with slack for a slightly fast
        // transcript clock.
        let placed = place(&[turn(4, None, Some(4_000))], &segs);
        assert_eq!(placed.get(&5), Some(&vec![4]));
        // Before everything loaded, or no times at all: not placed.
        assert!(place(&[turn(5, Some(10), None), turn(6, None, None)], &segs).is_empty());
        // A transcript without timestamps places nothing.
        let blind = [Segment {
            end: 3,
            started: None,
        }];
        assert!(place(&[turn(7, Some(9_000), None)], &blind).is_empty());
    }
}
