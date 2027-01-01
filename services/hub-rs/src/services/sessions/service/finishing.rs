//! A session whose pull request was merged moves to Done. What was merged is
//! kept on its link (`Link::merged`) until it moved, or never will: it is
//! asked once per merge, so a session the user brings back stays back.
//!
//! It waits for the agent to hear of the merge and answer, and for anything
//! else its lineage does or asks. The user's own message since the merge, a
//! pin or a Later ends the wait: they have other plans for it.
use super::{Sessions, pace::Pace};
use crate::services::{
    sessions::{
        session_archive::SessionArchive,
        session_triage::{Finish, SessionTriage},
    },
    workspace::pull_requests::model::State,
};
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use workspacer_kernel::user_request::is_user_request;

/// Long enough for a session's row to say it works on what it was just told.
const SETTLES: Duration = Duration::from_secs(20);
/// A merge this old is no longer worth moving anything for.
const KEPT_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Items read at a time, and pages of them, to find the user's last message.
const PAGE: usize = 500;
const PAGES: usize = 10;

#[derive(Default)]
pub(super) struct Finishing {
    sets: Option<(Arc<SessionTriage>, Arc<SessionArchive>)>,
    /// When the user last wrote to each session through this hub.
    wrote: Mutex<BTreeMap<String, i64>>,
}

impl Finishing {
    pub(super) fn new(sets: Option<(Arc<SessionTriage>, Arc<SessionArchive>)>) -> Self {
        Self {
            sets,
            ..Self::default()
        }
    }

    fn wrote_since(&self, sessions: &[String], at: i64) -> bool {
        let wrote = self.wrote.lock().unwrap();
        sessions
            .iter()
            .any(|id| wrote.get(id).is_some_and(|wrote| *wrote >= at))
    }
}

/// How many messages the user wrote since `at` one page of a conversation
/// has, and whether it reaches back that far.
fn read_page(items: &[Value], at: i64) -> (usize, bool) {
    let time = |item: &Value| {
        let time = item["timestamp"].as_str()?;
        let time = chrono::DateTime::parse_from_rfc3339(time).ok()?;
        Some(time.timestamp_millis())
    };
    let since = |item: &Value| time(item).is_some_and(|time| time >= at);
    let theirs = |item: &Value| {
        let text = item["text"].as_str().unwrap_or("").trim_start();
        // A command typed in the terminal is theirs, though no request.
        // Leaving it is no work for it.
        let name = item["name"].as_str().unwrap_or("").trim_start_matches('/');
        item["kind"] == "slash_command" && !matches!(name, "exit" | "quit")
            || item["kind"] == "user_message"
                && (text.starts_with("<bash-input") || is_user_request(text))
    };
    (
        items
            .iter()
            .filter(|item| theirs(item) && since(item))
            .count(),
        items.iter().any(|item| time(item).is_some_and(|t| t < at)),
    )
}

impl Sessions {
    /// The user writes to `id`, now.
    pub(super) async fn user_wrote(&self, id: &str) {
        let now = chrono::Utc::now().timestamp_millis();
        self.finishing
            .wrote
            .lock()
            .unwrap()
            .insert(id.to_owned(), now);
        if let Some((triage, _)) = &self.finishing.sets {
            let (triage, id) = (triage.clone(), id.to_owned());
            let links = self.pull_requests.clone();
            let _ = tokio::task::spawn_blocking(move || {
                // Written down, so a restarted hub knows it too.
                let root = triage.root(&id);
                if let Some(service) = links
                    && service.links.get(&root).is_some_and(|l| l.merged.is_some())
                    && let Err(error) = service.links.modify(&root, |link| link.merged = None)
                {
                    tracing::warn!(session = root, %error, "pull request link was not persisted");
                }
                if let Err(error) = triage.user_wrote(&id) {
                    tracing::warn!(session = id, %error, "still Done after the user wrote");
                }
            })
            .await;
        }
    }

    /// Move each session whose pull request was merged to Done, once it is
    /// at rest.
    pub(super) async fn finish_merged(&self, pace: &Pace) {
        let (Some(service), Some((triage, archive))) = (&self.pull_requests, &self.finishing.sets)
        else {
            return;
        };
        let now = chrono::Utc::now().timestamp_millis();
        for (session, at) in service.links.merged() {
            let leave = now - at > KEPT_MS
                || !archive.archived([session.as_str()]).is_empty()
                || self
                    .finishing
                    .wrote_since(std::slice::from_ref(&session), at);
            let finish = match leave {
                true => Finish::Leave,
                false => match self.finish(&session, at, triage, pace).await {
                    Ok(finish) => finish,
                    Err(error) => {
                        tracing::debug!(session, %error, "not moved to Done yet");
                        Finish::Wait
                    }
                },
            };
            if finish == Finish::Wait {
                continue;
            }
            let written = service.links.modify(&session, |link| {
                if link.merged == Some(at) {
                    link.merged = None;
                }
            });
            if let Err(error) = written {
                tracing::warn!(session, %error, "pull request link was not persisted");
            }
        }
    }

    async fn finish(
        &self,
        session: &str,
        at: i64,
        triage: &Arc<SessionTriage>,
        pace: &Pace,
    ) -> Result<Finish> {
        let Some(service) = &self.pull_requests else {
            return Ok(Finish::Leave);
        };
        // Its agent hears of it first, and may have something to say.
        let live = self
            .rows
            .read()
            .unwrap()
            .get(session)
            .is_some_and(super::watch::live);
        let link = service.links.get(session);
        let untold = live
            && service.settings().notify
            && link.is_some_and(|link| link.told.state != Some(State::Merged));
        if untold || !pace.free(session, SETTLES) {
            return Ok(Finish::Wait);
        }
        // Asked first without the conversations, which are read only when
        // nothing else stands in the way.
        let lineage = match triage.may_finish(session) {
            Ok(lineage) => lineage,
            Err(finish) => return Ok(finish),
        };
        if service.links.any_open(&lineage) {
            return Ok(Finish::Wait);
        }
        if self.finishing.wrote_since(&lineage, at) {
            return Ok(Finish::Leave);
        }
        for id in &lineage {
            if self.user_wrote_since(id, id != session, at).await? {
                return Ok(Finish::Leave);
            }
        }
        triage.finish_merged(session, |lineage| {
            !self.finishing.wrote_since(lineage, at) && !service.links.any_open(lineage)
        })
    }

    /// The user wrote in `session` since `at`, wherever they did (its
    /// terminal too), as its conversation says. A `worker`'s first message is
    /// its task, from the agent that started it. True when it cannot be told:
    /// the session then stays in view.
    async fn user_wrote_since(&self, session: &str, worker: bool, at: i64) -> Result<bool> {
        let (mut before, mut wrote) = (None, 0);
        for _ in 0..PAGES {
            let from = before.map_or(String::new(), |seq: u64| format!("&before={seq}"));
            let path = format!(
                "/sessions/{session}/conversation?limit={PAGE}&result_chars=1&input_chars=1{from}"
            );
            let page = self.request("GET", path, None).await?;
            // No chat to read is not a chat the user wrote nothing in.
            if page["seq"].as_u64().unwrap_or(0) == 0 {
                return Ok(page["never_written"] != true);
            }
            let items = page["items"].as_array().map_or(&[][..], Vec::as_slice);
            let (more, reached) = read_page(items, at);
            wrote += more;
            // One as new as the merge has its task among these.
            if wrote > usize::from(worker && !reached) {
                return Ok(true);
            }
            let first = page["window_first_seq"].as_u64().unwrap_or(0);
            if reached || first <= page["first_seq"].as_u64().unwrap_or(0) {
                return Ok(false);
            }
            before = Some(first);
        }
        // Too much happened since to tell.
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{
        sessions::service::pull_request_watch::watch_tests::Rig,
        workspace::pull_requests::{
            Service,
            links::{Link, Role, Source},
            model::PullRequest,
            tests::fake,
        },
    };
    use serde_json::json;

    const HOUR: i64 = 3_600_000;
    const EXIT: &str = "<command-name>/exit</command-name>\n<command-args></command-args>";
    const COMMAND: &str = "<command-name>/fix</command-name>\n<command-args></command-args>";

    fn now() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    fn details(state: &str) -> PullRequest {
        serde_json::from_value(json!({"provider": "github", "url": "u", "repo": "o/r",
            "number": 3, "title": "T", "state": state, "sourceBranch": "b",
            "targetBranch": "main", "author": "me", "mergedAt": "2026-12-01T10:00:00Z"}))
        .unwrap()
    }

    struct Merged {
        rig: Rig,
        triage: Arc<SessionTriage>,
        archive: Arc<SessionArchive>,
        service: Arc<Service>,
    }

    impl Merged {
        /// "a" is idle after some work; its pull request was merged an hour
        /// ago, and it knows.
        async fn new() -> Result<Self> {
            let mut rig = Rig::new(&["a"], "").await?;
            let triage = Arc::new(SessionTriage::open(None, None));
            let archive = Arc::new(SessionArchive::open(None, None));
            let service = Arc::new(fake(Arc::new(|_| (200, json!({})))).await.0);
            let sessions = Arc::get_mut(&mut rig.sessions).unwrap();
            sessions.finishing = Finishing::new(Some((triage.clone(), archive.clone())));
            sessions.pull_requests = Some(service.clone());
            let mut merged = Self {
                rig,
                triage,
                archive,
                service,
            };
            said(&mut merged, "a", &[("fix it", now() - 2 * HOUR)]).await?;
            merged.row(json!({"sessionId": "a", "mode": "input"}));
            merged.merge()?;
            Ok(merged)
        }

        fn merge(&self) -> Result<()> {
            let mut link = Link::new("https://github.com/o/r/pull/3".into(), Source::Agent, None);
            link.read(&details("merged"));
            link.merged = Some(now() - HOUR);
            link.told.state = Some(State::Merged);
            self.service.links.set("a", link)
        }

        fn row(&self, row: Value) {
            self.triage.observe(&row);
        }

        async fn pass(&self) -> bool {
            self.rig.sessions.finish_merged(&Pace::default()).await;
            self.triage.get()["done"]["a"].is_object()
        }

        fn pending(&self) -> bool {
            self.service.links.get("a").unwrap().merged.is_some()
        }
    }

    #[tokio::test]
    async fn it_moves_once_and_stays_where_the_user_puts_it() -> Result<()> {
        let m = Merged::new().await?;
        assert!(m.pass().await && !m.pending());
        assert_eq!(m.triage.get()["done"]["a"]["by"], "merge");
        m.triage
            .restore(serde_json::from_value(json!({"sessionId": "a"}))?)?;
        assert!(!m.pass().await, "brought back");
        // Another merge is another matter; writing to it brings it back.
        m.merge()?;
        assert!(m.pass().await);
        m.rig.sessions.user_wrote("a").await;
        assert!(m.triage.get()["done"].get("a").is_none());
        m.rig.close().await
    }

    #[tokio::test]
    async fn it_waits_while_anything_under_it_goes_on() -> Result<()> {
        let mut m = Merged::new().await?;
        said(&mut m, "w", &[("clean up", now() - 2 * HOUR)]).await?;
        let at = now() - 60_000;
        let ended = |outcome: &str| {
            json!({"sessionId": "a", "mode": "input", "compacting": false,
                "lastTurn": {"outcome": outcome, "at": at}})
        };
        for busy in [
            json!({"sessionId": "a", "mode": "responding"}),
            json!({"sessionId": "a", "mode": "approval"}),
            json!({"sessionId": "a", "mode": "input", "pendingQuestions": []}),
            ended("failed"),
            ended("blocked"),
            json!({"sessionId": "w", "parentSessionId": "a", "mode": "responding"}),
        ] {
            m.row(ended("finished"));
            m.row(busy.clone());
            assert!(!m.pass().await && m.pending(), "{busy}");
        }
        m.row(ended("finished"));
        m.row(json!({"sessionId": "w", "parentSessionId": "a", "mode": "input"}));
        // Its worker's own pull request is still open.
        let open = Link::new("https://github.com/o/r/pull/4".into(), Source::Agent, None);
        m.service.links.set("w", open)?;
        assert!(!m.pass().await && m.pending());
        m.service.links.set("w", Link::unlinked())?;
        // And its agent has not heard of the merge.
        m.service.links.modify("a", |link| link.told.state = None)?;
        assert!(!m.pass().await && m.pending());
        m.service
            .links
            .modify("a", |link| link.told.state = Some(State::Merged))?;
        assert!(m.pass().await);
        m.rig.close().await
    }

    #[tokio::test]
    async fn the_users_own_plans_for_it_stand() -> Result<()> {
        let m = Merged::new().await?;
        let target = || json!({"sessionId": "a"});
        m.triage.pin(serde_json::from_value(target())?)?;
        assert!(!m.pass().await && !m.pending(), "pinned");
        m.triage.unpin(serde_json::from_value(target())?)?;
        m.merge()?;
        m.triage.later(serde_json::from_value(target())?)?;
        assert!(!m.pass().await && !m.pending(), "set aside");
        m.triage.restore(serde_json::from_value(target())?)?;
        m.merge()?;
        m.rig.sessions.user_wrote("a").await;
        assert!(!m.pass().await && !m.pending(), "written to since");
        let m = {
            m.rig.close().await?;
            Merged::new().await?
        };
        m.archive.set_ids(&["a".into()], true)?;
        assert!(!m.pass().await && !m.pending(), "archived");
        m.rig.close().await?;
        // A worker is its parent's to deal with.
        let m = Merged::new().await?;
        m.row(json!({"sessionId": "a", "parentSessionId": "boss", "mode": "input"}));
        assert!(!m.pass().await && !m.pending());
        m.rig.close().await
    }

    /// What `session`'s conversation holds, as its terminal's transcript.
    async fn said(m: &mut Merged, session: &str, rows: &[(&str, i64)]) -> Result<()> {
        let dir = m.rig.dir.path().join(".claude/projects/-work");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{session}.jsonl"));
        let line = |(text, at): &(&str, i64)| {
            let at = chrono::DateTime::from_timestamp_millis(*at).unwrap();
            let row = json!({"type": "user", "timestamp": at.to_rfc3339(),
                "message": {"role": "user", "content": text}});
            format!("{row}\n")
        };
        std::fs::write(&path, rows.iter().map(line).collect::<String>())?;
        // One that ended is read from its transcript.
        for event in ["SessionStart", "SessionEnd"] {
            let more = json!({"transcript_path": path});
            m.rig.hook_with(event, session, more).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn what_the_user_typed_in_a_terminal_since_stops_it() -> Result<()> {
        let (before, after) = (now() - 2 * HOUR, now() - HOUR / 2);
        for (rows, moves) in [
            (
                vec![("fix it", before), ("[fleet] Worker finished:", after)],
                true,
            ),
            (vec![("fix it", before), ("and now this", after)], false),
            (vec![("fix it", before), (COMMAND, after)], false),
            (vec![("fix it", before), (EXIT, after)], true),
        ] {
            let mut m = Merged::new().await?;
            said(&mut m, "a", &rows).await?;
            assert_eq!(m.pass().await, moves, "{rows:?}");
            assert!(!m.pending());
            m.rig.close().await?;
        }
        Ok(())
    }

    /// Nothing says what was written in a session whose chat is not known.
    #[tokio::test]
    async fn a_session_without_a_chat_to_read_stays_in_view() -> Result<()> {
        let m = Merged::new().await?;
        m.row(json!({"sessionId": "w", "parentSessionId": "a", "mode": "input"}));
        assert!(!m.pass().await && !m.pending());
        m.rig.close().await
    }

    #[tokio::test]
    async fn a_workers_task_is_not_the_users_message() -> Result<()> {
        let after = now() - HOUR / 2;
        for (rows, moves) in [
            (vec![("clean up the branch", after)], true),
            (vec![("clean up the branch", after), ("wait", after)], false),
        ] {
            let mut m = Merged::new().await?;
            m.row(json!({"sessionId": "w", "parentSessionId": "a", "mode": "input"}));
            said(&mut m, "w", &rows).await?;
            assert_eq!(m.pass().await, moves, "{rows:?}");
            m.rig.close().await?;
        }
        Ok(())
    }

    fn the_user() -> crate::runtime::Caller {
        crate::runtime::Caller {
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
        }
    }

    /// Whatever became of the message, the user has plans for the session.
    #[tokio::test]
    async fn sending_and_queueing_count_as_writing() -> Result<()> {
        for (method, caller, moves) in [
            ("sessions.sendMessage", "", false),
            ("sessions.sendMessage", "w", true),
            ("sessions.queueAdd", "", false),
        ] {
            let m = Merged::new().await?;
            let mut registrar = crate::runtime::Registrar::default();
            super::super::handlers::install(&mut registrar, &m.rig.sessions);
            let send = registrar.get(method).unwrap();
            let params = json!({"sessionId": "a", "text": "one more thing",
                "callerSessionId": caller});
            let _ = send(the_user(), params).await;
            assert_eq!(m.pass().await, moves, "{method} by {caller:?}");
            drop(registrar);
            m.rig.close().await?;
        }
        Ok(())
    }

    #[test]
    fn only_the_users_words_since_the_merge_count() {
        let said =
            |text: &str, at: &str| json!({"kind": "user_message", "text": text, "timestamp": at});
        let (before, after) = ("2026-12-01T10:00:00Z", "2026-12-01T12:00:00Z");
        let merged = 1_796_122_800_000;
        assert_eq!(read_page(&[said("hi", before)], merged), (0, true));
        assert_eq!(read_page(&[said("next", after)], merged), (1, false));
        assert_eq!(
            read_page(&[said("[fleet] Worker finished:", after)], merged),
            (0, false)
        );
    }

    #[test]
    fn a_merge_is_seen_as_it_happens_and_not_when_it_is_linked_late() {
        let link = || Link::new("u".into(), Source::User, None);
        let mut late = link();
        late.read(&details("merged"));
        assert_eq!(late.merged, None);
        let mut open = link();
        open.read(&details("open"));
        assert_eq!(open.merged, None);
        let mut reviewer = open.clone();
        reviewer.role = Role::Review;
        reviewer.read(&details("merged"));
        assert_eq!(reviewer.merged, None);
        open.read(&details("merged"));
        assert_eq!(open.merged, Some(1_796_119_200_000));
        open.merged = None;
        open.read(&details("merged"));
        assert_eq!(open.merged, None, "once");
        open.read(&details("closed"));
        assert_eq!(open.merged, None);
    }
}
