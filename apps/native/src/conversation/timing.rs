//! Server message timestamps and observed turn durations; never infer a finish
//! from the timestamp on the first streamed assistant fragment.
use crate::{conversation::transcript::Transcript, sessions::session::Session};
use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

pub fn history_path(settings: &Path, scope: &str, session: &str) -> PathBuf {
    settings
        .with_file_name("native-turn-timings")
        .join(format!("{:x}", Sha256::digest(scope.as_bytes())))
        .join(format!("{:x}.json", Sha256::digest(session.as_bytes())))
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn parse_timestamp(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// The day a time falls on in `zone`.
pub fn day_in(zone: &impl TimeZone, at: i64) -> Option<NaiveDate> {
    DateTime::<Utc>::from_timestamp_millis(at).map(|t| t.with_timezone(zone).date_naive())
}

/// The reader's own day a time falls on.
pub fn local_day(at: i64) -> Option<NaiveDate> {
    day_in(&Local, at)
}

/// When the day after `now`'s begins in `zone` (ms). A day may be 23 or 25
/// hours long, and one that starts by skipping midnight starts at 1:00.
pub fn next_midnight(zone: &impl TimeZone, now: i64) -> Option<i64> {
    let next = day_in(zone, now)?.succ_opt()?;
    (0..=1)
        .filter_map(|hour| next.and_hms_opt(hour, 0, 0))
        .find_map(|start| zone.from_local_datetime(&start).earliest())
        .map(|t| t.timestamp_millis())
}

/// A day as people name it: `"Today"`, `"Yesterday"`, `"Monday"` for the rest
/// of the last week, then `"Mon, Oct 14"` (with the year once it differs).
pub fn day_name(day: NaiveDate, today: NaiveDate) -> String {
    use chrono::Datelike;
    match today.signed_duration_since(day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => day.format("%A").to_string(),
        _ if day.year() == today.year() => day.format("%a, %b %-d").to_string(),
        _ => day.format("%a, %b %-d, %Y").to_string(),
    }
}

/// [`day_name`] of the local day a time falls on.
pub fn day_label(at: i64, now: i64) -> String {
    match (local_day(at), local_day(now)) {
        (Some(day), Some(today)) => day_name(day, today),
        _ => String::new(),
    }
}

pub fn timestamp_label(timestamp: Option<i64>, now: i64, twelve_hour: bool) -> String {
    let Some(time) = timestamp.and_then(DateTime::<Utc>::from_timestamp_millis) else {
        return "Time unavailable".into();
    };
    let time = time.with_timezone(&Local);
    let today =
        DateTime::<Utc>::from_timestamp_millis(now).map(|t| t.with_timezone(&Local).date_naive());
    time.format(match (today == Some(time.date_naive()), twelve_hour) {
        (true, false) => "%H:%M:%S",
        (false, false) => "%b %d · %H:%M:%S",
        (true, true) => "%-I:%M:%S %p",
        (false, true) => "%b %d · %-I:%M:%S %p",
    })
    .to_string()
}

pub fn duration_label(milliseconds: i64) -> String {
    if milliseconds < 1000 {
        return format!("{}ms", milliseconds.max(0));
    }
    let seconds = milliseconds / 1000;
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        // Hours keep long-lived agents readable ("64h 42m", not "3882m 11s").
        format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompletedTurn {
    pub started_ms: i64,
    pub ended_ms: i64,
    pub stopped: bool,
}

impl CompletedTurn {
    pub fn label(&self) -> String {
        format!(
            "{} {}",
            if self.stopped {
                "Stopped after"
            } else {
                "Took"
            },
            duration_label(self.ended_ms - self.started_ms)
        )
    }
}

#[derive(Clone, Debug)]
struct ActiveTurn {
    started_ms: i64,
    resolved_start: bool,
    interrupted: bool,
    uncertain: bool,
    /// The session's `previous_turn_ended_at` when this turn was first seen.
    previous_end: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct TurnClock {
    active: Option<ActiveTurn>,
    pub completed: VecDeque<CompletedTurn>,
    last_idle_ms: Option<i64>,
    uncertain_completion: bool,
}

impl TurnClock {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        anyhow::ensure!(
            path.metadata()?.len() <= 1024 * 1024,
            "Timing history is too large"
        );
        let mut completed: VecDeque<CompletedTurn> = serde_json::from_slice(&std::fs::read(path)?)?;
        completed.retain(|turn| turn.ended_ms >= turn.started_ms);
        while completed.len() > 64 {
            completed.pop_front();
        }
        Ok(Self {
            completed,
            ..Self::default()
        })
    }

    /// Take in the saved history, read after this clock was already in
    /// use: its turns go in around the ones seen since, which win for a
    /// turn both hold. Says whether anything was added.
    pub fn adopt_history(&mut self, saved: VecDeque<CompletedTurn>) -> bool {
        let before = self.completed.len();
        for turn in saved {
            if !self
                .completed
                .iter()
                .any(|held| held.started_ms == turn.started_ms)
            {
                self.completed.push_back(turn);
            }
        }
        if self.completed.len() == before {
            return false;
        }
        self.completed
            .make_contiguous()
            .sort_by_key(|turn| turn.started_ms);
        while self.completed.len() > 64 {
            self.completed.pop_front();
        }
        true
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let mut completed = Self::load(path)?.completed;
        for turn in &self.completed {
            if let Some(old) = completed
                .iter_mut()
                .find(|old| old.started_ms == turn.started_ms)
            {
                *old = turn.clone();
            } else {
                completed.push_back(turn.clone());
            }
        }
        completed
            .make_contiguous()
            .sort_by_key(|turn| turn.started_ms);
        while completed.len() > 64 {
            completed.pop_front();
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temp, serde_json::to_vec(&completed)?)?;
        if let Err(error) = std::fs::rename(&temp, path) {
            let _ = std::fs::remove_file(&temp);
            return Err(error.into());
        }
        Ok(())
    }

    pub fn update(
        &mut self,
        session: &Session,
        transcript: Option<&Transcript>,
        connected: bool,
        now: i64,
    ) {
        if !connected {
            if let Some(active) = &mut self.active {
                active.uncertain = true;
            }
            return;
        }
        if session.working() || session.blocked() {
            // A queued message begins the next turn as soon as one ends, so
            // the session may never be seen at rest: the engine says when.
            if let Some(ended) = session.previous_turn_ended_at
                && let Some(active) = &self.active
                && active.previous_end != Some(ended)
            {
                let ended = ended.min(now).max(active.started_ms);
                self.finish(ended, false);
            }
            let active = self.active.get_or_insert(ActiveTurn {
                started_ms: now,
                resolved_start: false,
                interrupted: false,
                uncertain: false,
                previous_end: session.previous_turn_ended_at,
            });
            if !active.resolved_start
                && let Some(transcript) = transcript
            {
                let eligible = |row: &&std::sync::Arc<crate::conversation::transcript::Row>| {
                    row.role == "You"
                        && row.timestamp_ms.is_some_and(|t| {
                            t <= now && self.last_idle_ms.is_none_or(|idle| t >= idle)
                        })
                };
                let candidate = if self.last_idle_ms.is_some() {
                    transcript.rows.iter().find(eligible)
                } else {
                    transcript.rows.iter().rev().find(eligible)
                };
                // Some provider histories omit user timestamps. A recorded
                // assistant/tool event after that user message is still valid
                // evidence of when work was underway; never assign that time
                // to the user message itself.
                let timestamp = candidate.and_then(|row| row.timestamp_ms).or_else(|| {
                    let ix = transcript.rows.iter().rposition(|row| row.role == "You")?;
                    if transcript.rows[ix].timestamp_ms.is_some() {
                        return None;
                    }
                    transcript
                        .rows
                        .iter()
                        .skip(ix + 1)
                        .filter_map(|row| row.timestamp_ms)
                        .find(|t| *t <= now && self.last_idle_ms.is_none_or(|idle| *t >= idle))
                });
                if let Some(timestamp) = timestamp {
                    active.started_ms = active.started_ms.min(timestamp);
                }
                active.resolved_start = timestamp.is_some();
            }
        } else if session.stopped() || session.at_rest() {
            self.finish(now, session.stopped());
        }
    }

    /// The session came to rest at `at`, ending the active turn if there is one.
    fn finish(&mut self, at: i64, stopped: bool) {
        if let Some(active) = self.active.take() {
            self.uncertain_completion = active.uncertain;
            if !active.uncertain {
                self.completed.push_back(CompletedTurn {
                    started_ms: active.started_ms,
                    ended_ms: at.max(active.started_ms),
                    stopped: active.interrupted || stopped,
                });
                while self.completed.len() > 64 {
                    self.completed.pop_front();
                }
            }
        }
        self.last_idle_ms = Some(at);
    }

    pub fn interrupt(&mut self) {
        if let Some(active) = &mut self.active {
            active.interrupted = true;
        }
    }

    pub fn elapsed_label(&self, now: i64) -> Option<String> {
        self.active
            .as_ref()
            .map(|active| duration_label(now - active.started_ms))
    }

    /// When the turn under way began, as far as this client knows.
    pub fn active_since(&self) -> Option<i64> {
        self.active.as_ref().map(|active| active.started_ms)
    }

    pub fn latest_completion(&self) -> Option<String> {
        (!self.uncertain_completion)
            .then(|| self.completed.back().map(CompletedTurn::label))
            .flatten()
    }

    pub fn latest_completion_for(&self, transcript: &Transcript) -> Option<String> {
        let turn = self.completed.back()?;
        let latest_user = transcript
            .rows
            .iter()
            .rev()
            .find(|row| row.role == "You")
            .and_then(|row| row.timestamp_ms);
        if latest_user.is_some_and(|timestamp| timestamp > turn.ended_ms) {
            return None;
        }
        self.latest_completion()
    }

    pub fn message_labels(&self, transcript: &Transcript) -> HashMap<u64, String> {
        self.completed
            .iter()
            .filter_map(|turn| {
                transcript
                    .rows
                    .iter()
                    .rev()
                    .find(|row| {
                        row.role == "Assistant"
                            && row
                                .timestamp_ms
                                .is_some_and(|t| t >= turn.started_ms && t <= turn.ended_ms)
                    })
                    .map(|row| (row.key, turn.label()))
            })
            .collect()
    }
}

/// Finished turns waiting to be written to their history files, in the
/// order they ended. Written by a background task as they arrive, and by
/// [`Self::flush`] on the way out of the app: a queued save is taken off
/// only by whoever holds the writing lock, so a flush returns with every
/// save queued before it on disk, including one a writer had begun.
#[derive(Clone, Default)]
pub struct SaveQueue(std::sync::Arc<SaveQueueState>);

#[derive(Default)]
struct SaveQueueState {
    pending: std::sync::Mutex<VecDeque<(PathBuf, TurnClock)>>,
    writing: std::sync::Mutex<()>,
}

impl SaveQueue {
    pub fn push(&self, path: PathBuf, clock: TurnClock) {
        self.0
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((path, clock));
    }

    /// Write every queued save, oldest first. Blocks on a write under way.
    /// Every save is attempted; the first failure is what comes back.
    pub fn flush(&self) -> anyhow::Result<()> {
        let _writing = self.0.writing.lock().unwrap_or_else(|e| e.into_inner());
        let mut outcome = Ok(());
        loop {
            let next = self
                .0
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front();
            let Some((path, clock)) = next else {
                return outcome;
            };
            if let Err(error) = clock.save(&path)
                && outcome.is_ok()
            {
                outcome = Err(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{conversation::transcript::ConversationSnapshot, conversation::transcript::Item};
    fn transcript() -> Transcript {
        let mut t = Transcript::default();
        t.snapshot(ConversationSnapshot {
            seq: 2,
            first_seq: 1,
            items: vec![
                Item {
                    kind: "user_message".into(),
                    text: "Work".into(),
                    timestamp: Some("2026-09-27T12:00:00Z".into()),
                    ..Default::default()
                },
                Item {
                    kind: "assistant_text".into(),
                    text: "Done".into(),
                    timestamp: Some("2026-09-27T12:01:12Z".into()),
                    ..Default::default()
                },
            ],
        });
        t
    }

    #[test]
    fn a_history_read_late_goes_in_around_the_turns_seen_since() {
        let turn = |started_ms, ended_ms| CompletedTurn {
            started_ms,
            ended_ms,
            stopped: false,
        };
        let mut clock = TurnClock::default();
        clock.completed.push_back(turn(300, 450));
        assert!(clock.adopt_history([turn(100, 150), turn(300, 999), turn(200, 250)].into()));
        let held = clock
            .completed
            .iter()
            .map(|t| (t.started_ms, t.ended_ms))
            .collect::<Vec<_>>();
        assert_eq!(
            held,
            [(100, 150), (200, 250), (300, 450)],
            "in order, and the turn seen since keeps its own end"
        );
        assert!(!clock.adopt_history([turn(100, 150)].into()), "nothing new");
        assert!(!clock.adopt_history(VecDeque::new()));
        assert!(clock.adopt_history((1000..1100).map(|n| turn(n, n + 1)).collect()));
        assert_eq!(clock.completed.len(), 64);
        assert_eq!(clock.completed.back().unwrap().started_ms, 1099);
    }

    #[test]
    fn timestamps_parse_offsets_and_durations_scale_to_hours() {
        assert_eq!(
            parse_timestamp("2026-09-27T06:00:00-06:00"),
            parse_timestamp("2026-09-27T12:00:00Z")
        );
        assert_eq!(parse_timestamp("invalid"), None);
        assert_eq!(duration_label(72_999), "1m 12s");
        assert_eq!(duration_label(-100), "0ms");
        assert_eq!(duration_label(999), "999ms");
        assert_eq!(duration_label(1000), "1s");
        let now = now_ms();
        assert!(
            timestamp_label(Some(now), now, true).ends_with("AM")
                || timestamp_label(Some(now), now, true).ends_with("PM")
        );
        assert!(!timestamp_label(Some(now), now, false).contains("AM"));
        assert!(timestamp_label(Some(now - 172_800_000), now, true).contains(" · "));
        assert_eq!(timestamp_label(None, now, true), "Time unavailable");
        assert_eq!(duration_label(3_599_000), "59m 59s");
        assert_eq!(duration_label(3_661_000), "1h 01m");
        assert_eq!(duration_label(232_931_000), "64h 42m");
    }

    #[test]
    fn timer_does_not_restart_for_queued_messages_or_approval_and_freezes_on_done() {
        let base = parse_timestamp("2026-09-27T12:00:00Z").unwrap();
        let mut t = transcript();
        let mut clock = TurnClock::default();
        let mut session = Session {
            mode: Some("responding".into()),
            ..Default::default()
        };
        clock.update(&session, Some(&t), true, base + 20_000);
        assert_eq!(clock.elapsed_label(base + 25_000).as_deref(), Some("25s"));
        t.delta(
            crate::conversation::transcript::Delta {
                seq: 3,
                items: vec![Item {
                    kind: "user_message".into(),
                    text: "Queued".into(),
                    timestamp: Some("2026-09-27T12:00:30Z".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            false,
        );
        session.mode = Some("approval".into());
        clock.update(&session, Some(&t), true, base + 30_000);
        session.mode = Some("responding".into());
        clock.update(&session, Some(&t), true, base + 40_000);
        session.mode = Some("input".into());
        clock.update(&session, Some(&t), true, base + 73_000);
        clock.update(&session, Some(&t), true, base + 100_000);
        assert_eq!(clock.latest_completion().as_deref(), Some("Took 1m 13s"));
        assert!(clock.elapsed_label(base + 200_000).is_none());
        assert_eq!(clock.message_labels(&t).len(), 1);
    }

    #[test]
    fn a_queued_message_sent_as_a_turn_ends_is_timed_on_its_own() {
        let base = parse_timestamp("2026-09-27T12:00:00Z").unwrap();
        let mut t = transcript();
        let mut clock = TurnClock::default();
        let mut session = Session {
            mode: Some("responding".into()),
            previous_turn_ended_at: Some(base - 500_000),
            ..Default::default()
        };
        clock.update(&session, Some(&t), true, base + 20_000);
        // Never seen at rest: the next snapshot is already the next turn.
        let item = |kind: &str, at: &str| Item {
            kind: kind.into(),
            text: "Next".into(),
            timestamp: Some(at.into()),
            ..Default::default()
        };
        t.delta(
            crate::conversation::transcript::Delta {
                seq: 4,
                items: vec![
                    item("user_message", "2026-09-27T12:01:13.200Z"),
                    item("assistant_text", "2026-09-27T12:01:15Z"),
                ],
                ..Default::default()
            },
            false,
        );
        session.previous_turn_ended_at = Some(base + 73_000);
        clock.update(&session, Some(&t), true, base + 73_500);
        assert_eq!(clock.latest_completion().as_deref(), Some("Took 1m 13s"));
        assert_eq!(clock.elapsed_label(base + 74_200).as_deref(), Some("1s"));
        session.mode = Some("input".into());
        clock.update(&session, Some(&t), true, base + 75_200);
        assert_eq!(clock.latest_completion().as_deref(), Some("Took 2s"));
        assert_eq!(clock.completed.len(), 2);
        assert_eq!(clock.message_labels(&t).len(), 2);
    }

    #[test]
    fn attaching_with_an_unstamped_prompt_uses_recorded_work_without_faking_message_time() {
        let base = parse_timestamp("2026-09-27T12:00:00Z").unwrap();
        let mut t = transcript();
        std::sync::Arc::make_mut(&mut t.rows[0]).timestamp_ms = None;
        let mut clock = TurnClock::default();
        let session = Session {
            mode: Some("working".into()),
            ..Default::default()
        };
        clock.update(&session, None, true, base + 100_000);
        clock.update(&session, Some(&t), true, base + 101_000);
        assert_eq!(clock.elapsed_label(base + 102_000).as_deref(), Some("30s"));
        assert!(t.rows[0].timestamp_ms.is_none());
    }

    #[test]
    fn completed_durations_survive_reload_and_are_scoped_to_the_hub() {
        let root = std::env::temp_dir().join(format!(
            "native-timing-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = history_path(
            &root.join("settings.json"),
            "ws://localhost:7895/bus",
            "../session",
        );
        assert_ne!(
            path,
            history_path(
                &root.join("settings.json"),
                "ws://other:7895/bus",
                "../session"
            )
        );
        let mut clock = TurnClock::default();
        clock.completed.push_back(CompletedTurn {
            started_ms: 1000,
            ended_ms: 73_000,
            stopped: false,
        });
        clock.save(&path).unwrap();
        let loaded = TurnClock::load(&path).unwrap();
        assert_eq!(loaded.latest_completion().as_deref(), Some("Took 1m 12s"));
        assert!(loaded.active.is_none());
        loaded.save(&path).unwrap();
        assert_eq!(TurnClock::load(&path).unwrap().completed.len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn old_idle_history_and_disconnects_do_not_invent_completion_durations() {
        let base = parse_timestamp("2026-09-27T12:00:00Z").unwrap();
        let t = transcript();
        let mut clock = TurnClock::default();
        let mut session = Session {
            mode: Some("input".into()),
            ..Default::default()
        };
        clock.update(&session, Some(&t), true, base + 100_000);
        assert!(clock.latest_completion().is_none());
        session.mode = Some("working".into());
        clock.update(&session, Some(&t), true, base + 110_000);
        assert_eq!(clock.elapsed_label(base + 112_000).as_deref(), Some("2s"));
        clock.update(&session, None, false, base + 120_000);
        session.mode = Some("idle".into());
        clock.update(&session, Some(&t), true, base + 200_000);
        assert!(clock.latest_completion().is_none());
    }
    #[test]
    fn queued_saves_are_written_in_order_and_a_flush_leaves_none_behind() {
        let dir = std::env::temp_dir().join(format!("native-save-queue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("a.json");
        let clock = |ended_ms| {
            let mut clock = TurnClock::default();
            clock.completed.push_back(CompletedTurn {
                started_ms: 100,
                ended_ms,
                stopped: false,
            });
            clock
        };
        let queue = SaveQueue::default();
        queue.push(path.clone(), clock(150));
        queue.push(path.clone(), clock(170));
        queue.push(dir.join("b.json"), clock(900));
        queue.push(path.clone(), clock(190));
        assert!(!path.exists(), "nothing is written by queueing");
        queue.clone().flush().unwrap();
        let saved = TurnClock::load(&path).unwrap().completed;
        assert_eq!(saved.len(), 1);
        assert_eq!(
            saved[0].ended_ms, 190,
            "the last save queued is the last written"
        );
        assert!(dir.join("b.json").exists());
        assert!(queue.0.pending.lock().unwrap().is_empty());

        // One that cannot be written does not stop the ones behind it.
        std::fs::write(dir.join("blocked"), b"").unwrap();
        queue.push(dir.join("blocked").join("c.json"), clock(1));
        queue.push(path.clone(), clock(210));
        assert!(queue.flush().is_err());
        assert_eq!(TurnClock::load(&path).unwrap().completed[0].ended_ms, 210);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
