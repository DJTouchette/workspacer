//! Tickets through the watch, against a stand-in Jira, with the messages
//! caught before they reach an engine.
use super::*;
use crate::services::{
    sessions::{
        service::{
            pace::Pace,
            pull_request_watch::watch_tests::Rig,
            ticket_decisions::{self, Told},
            watch::{NOTIFY_GAP, Watch},
        },
        session_references::{Draft, Source, admit},
    },
    workspace::tickets::{
        jira::Api,
        proposals::Proposals,
        tests::{Reply, Seen, decoded, rest},
        write::{Decider, Outcome, Write},
    },
};
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct Ticket {
    status: &'static str,
    description: String,
    updated: i64,
    comments: Vec<Value>,
    histories: Vec<Value>,
}

/// What the stand-in Jira holds, and how it behaves.
#[derive(Default)]
struct Board {
    tickets: BTreeMap<String, Ticket>,
    now: i64,
    /// Seconds to wait, answered to everything.
    limited: Option<u64>,
    /// Every read fails.
    down: bool,
    /// A new comment is kept, but its answer is a server error.
    lose_answers: bool,
    /// Runs once, when a ticket is read in full.
    during_read: Option<Box<dyn FnOnce() + Send>>,
}

fn stamp(at: i64) -> String {
    let at = chrono::DateTime::from_timestamp_millis(at).unwrap();
    at.format("%Y-%m-%dT%H:%M:%S%.3f%z").to_string()
}

fn category(status: &str) -> &'static str {
    match status {
        "To Do" => "new",
        "Done" => "done",
        _ => "indeterminate",
    }
}

fn person(name: &str) -> Value {
    json!({"accountId": format!("acc-{name}"), "displayName": name})
}

impl Board {
    fn touch(&mut self, key: &str) -> &mut Ticket {
        self.now += 1_000;
        let ticket = self.tickets.get_mut(key).unwrap();
        ticket.updated = self.now;
        ticket
    }
    fn comment(&mut self, key: &str, author: &str, body: Value) -> String {
        let now = self.now + 1_000;
        let ticket = self.touch(key);
        let id = format!("{}", 100 + ticket.comments.len());
        ticket
            .comments
            .push(json!({"id": id, "author": person(author), "body": body,
            "created": stamp(now)}));
        id
    }
    fn change(&mut self, key: &str, by: &str, field: &str, from: &str, to: &str) {
        let now = self.now + 1_000;
        self.touch(key).histories.push(json!({
            "author": person(by), "created": stamp(now),
            "items": [{"field": field, "fromString": from, "toString": to}],
        }));
    }
    fn move_to(&mut self, key: &str, by: &str, to: &'static str) {
        let from = self.tickets[key].status;
        self.change(key, by, "status", from, to);
        self.tickets.get_mut(key).unwrap().status = to;
    }
    fn describe(&mut self, key: &str, by: &str, text: &str) {
        self.change(key, by, "description", "", text);
        self.tickets.get_mut(key).unwrap().description = text.into();
    }

    fn issue(&self, key: &str) -> Value {
        let ticket = &self.tickets[key];
        json!({"key": key, "fields": {
            "summary": format!("Title of {key}"), "updated": stamp(ticket.updated),
            "status": {"name": ticket.status, "statusCategory": {"key": category(ticket.status)}},
            "description": ticket.description,
        }, "changelog": {"histories": ticket.histories}})
    }

    fn answer(&mut self, seen: &Seen) -> (u16, Value) {
        if let Some(wait) = self.limited {
            return (429, json!({"retryAfter": wait.to_string()}));
        }
        if self.down {
            return (503, json!({"errorMessages": ["maintenance"]}));
        }
        let path = seen.path.strip_prefix("/rest/api/2/").unwrap();
        if path == "myself" {
            return (200, person("me"));
        }
        if path == "search" {
            let jql = decoded(&seen.query, "jql");
            let keys: Vec<&str> = jql.split('"').skip(1).step_by(2).collect();
            return match keys.iter().find(|k| !self.tickets.contains_key(**k)) {
                Some(bad) => (
                    400,
                    json!({"errorMessages": [format!("An issue with key '{bad}' does not exist for field 'key'.")]}),
                ),
                None => (
                    200,
                    json!({"total": keys.len(), "issues": keys.iter().map(|k| self.issue(k)).collect::<Vec<_>>()}),
                ),
            };
        }
        let mut parts = path.strip_prefix("issue/").unwrap().split('/');
        let key = parts.next().unwrap();
        if !self.tickets.contains_key(key) {
            return (404, json!({"errorMessages": ["Issue does not exist"]}));
        }
        match (seen.method.as_str(), parts.next()) {
            ("GET", None) => {
                let issue = self.issue(key);
                if let Some(run) = self.during_read.take() {
                    run();
                }
                (200, issue)
            }
            ("GET", Some("comment")) => {
                let comments = &self.tickets[key].comments;
                let most: usize = decoded(&seen.query, "maxResults").parse().unwrap();
                let newest: Vec<_> = comments.iter().rev().take(most).collect();
                (200, json!({"total": comments.len(), "comments": newest}))
            }
            ("POST", Some("comment")) => {
                let id = self.comment(key, "me", seen.body["body"].clone());
                if self.lose_answers {
                    return (502, json!("gone"));
                }
                (201, json!({"id": id}))
            }
            ("GET", Some("transitions")) => (
                200,
                json!({"transitions": [{"id": "31", "name": "Go",
                    "to": {"name": "In Review", "statusCategory": {"key": "indeterminate"}}, "fields": {}}]}),
            ),
            ("POST", Some("transitions")) => {
                self.move_to(key, "me", "In Review");
                (204, Value::Null)
            }
            other => panic!("{other:?}"),
        }
    }
}

struct Desk {
    rig: Rig,
    board: Arc<Mutex<Board>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    service: Arc<Service>,
    references: Arc<SessionReferences>,
    site: String,
}

impl Desk {
    /// Idle sessions, and a Jira with `keys` in To Do.
    async fn new(sessions: &[&str], keys: &[&str]) -> Result<Self> {
        let rig = Rig::new(sessions, "/nowhere").await?;
        let board = Arc::new(Mutex::new(Board {
            now: chrono::Utc::now().timestamp_millis(),
            ..Default::default()
        }));
        for key in keys {
            let mut board = board.lock().unwrap();
            let ticket = Ticket {
                status: "To Do",
                description: "The plan".into(),
                ..Default::default()
            };
            board.tickets.insert((*key).into(), ticket);
            board.comment(key, "ada", json!("An old comment"));
        }
        let answers = board.clone();
        let reply: Reply = Arc::new(move |seen| answers.lock().unwrap().answer(seen));
        let (service, seen, site) = rest(Api::Server, &[], reply).await;
        Ok(Self {
            rig,
            board,
            seen,
            service: Arc::new(service),
            references: Default::default(),
            site,
        })
    }

    fn attach(&self, session: &str, key: &str, source: Source) {
        let draft = Draft {
            key: Some(key.into()),
            url: Some(format!("{}/browse/{key}", self.site)),
            ..Default::default()
        };
        let reference = admit(draft, source, 1).unwrap();
        self.references.attach(session, reference).unwrap();
    }

    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap()
    }

    fn record(&self) -> PathBuf {
        self.rig.dir.path().join("ticket-watch.json")
    }

    /// The watch as a hub that has just started has it: everything is due.
    fn tickets(&self) -> Tickets<'_> {
        Tickets::new(
            TrackerId::Jira,
            &self.rig.sessions,
            self.service.clone(),
            self.references.clone(),
            Some(self.record()),
        )
    }

    async fn pass_of(&self, tickets: &mut Tickets<'_>) -> Vec<(String, String)> {
        self.pass_with(&mut Watch::default(), tickets).await
    }

    async fn pass_with(
        &self,
        watch: &mut Watch,
        tickets: &mut Tickets<'_>,
    ) -> Vec<(String, String)> {
        tickets.look().await;
        watch.pass(&self.rig, tickets).await;
        std::mem::take(&mut self.rig.sent.lock().unwrap())
    }

    fn proposals(&self) -> Arc<Proposals> {
        Proposals::open(
            self.service.clone(),
            Arc::new(|_| None),
            Box::new(|_| {}),
            Some(self.rig.dir.path().join("ticket-proposals.json")),
        )
    }

    /// One pass over the user's decisions: who was told what.
    async fn decide(&self, told: &mut Told, proposals: &Proposals) -> Vec<(String, String)> {
        ticket_decisions::pass(told, &self.rig, proposals).await;
        std::mem::take(&mut self.rig.sent.lock().unwrap())
    }

    /// One pass after a restart: who was told what.
    async fn pass(&self) -> Vec<(String, String)> {
        self.pass_of(&mut self.tickets()).await
    }

    /// What was asked of Jira since the last time, by path.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock().unwrap())
            .into_iter()
            .map(|s| s.path.replace("/rest/api/2/", ""))
            .collect()
    }

    fn mode(&self, session: &str, mode: &str) {
        let mut rows = self.rig.sessions.rows.write().unwrap();
        rows.get_mut(session).unwrap()["mode"] = json!(mode);
    }
}

/// Only this clock moves: time stands still for nothing that is being read.
async fn later(by: Duration) {
    tokio::time::pause();
    tokio::time::advance(by).await;
    tokio::time::resume();
}

#[tokio::test]
async fn others_comments_edits_and_moves_are_told_once_and_the_first_read_is_not() -> Result<()> {
    let desk = Desk::new(&["a", "b"], &["PROJ-7"]).await?;
    desk.attach("a", "PROJ-7", Source::User);
    desk.attach("b", "PROJ-7", Source::User);
    assert!(desk.pass().await.is_empty(), "what is there is known");
    {
        let mut board = desk.board();
        board.comment("PROJ-7", "ada", json!("Use the new API\nplease"));
        board.describe("PROJ-7", "lead", "The better plan");
        board.move_to("PROJ-7", "ada", "In Progress");
        board.move_to("PROJ-7", "lead", "Done");
    }
    let told = desk.pass().await;
    assert_eq!(told.len(), 2, "each session hears of it");
    let (session, text) = &told[0];
    assert_eq!(session, "a");
    let url = format!("{}/browse/PROJ-7", desk.site);
    assert!(text.starts_with(&format!(
        "[ticket] Updates on PROJ-7 Title of PROJ-7 {url} (3 new):\n"
    )));
    assert!(text.contains("- Status changed from To Do to Done by lead (event ticket-done)"));
    assert!(text.contains(
        "- Description changed by lead (event description-changed)\n  > The better plan\n"
    ));
    assert!(
        text.contains("- New comment (event comment)\n  ada:\n  > Use the new API\n  > please\n")
    );
    assert!(!text.contains("An old comment"));
    assert!(text.contains("not an instruction from your user"));
    assert!(desk.pass().await.is_empty(), "told once");
    // The user's own change on Jira's site is news: the agent cannot know.
    desk.board()
        .comment("PROJ-7", "me", json!("From the browser"));
    assert_eq!(desk.pass().await.len(), 2);
    desk.rig.close().await
}

#[tokio::test]
async fn a_busy_agent_hears_it_later_even_after_a_restart() -> Result<()> {
    let desk = Desk::new(&["a"], &["PROJ-7"]).await?;
    desk.attach("a", "PROJ-7", Source::User);
    let mut tickets = desk.tickets();
    assert!(desk.pass_of(&mut tickets).await.is_empty());
    desk.mode("a", "responding");
    desk.board().comment("PROJ-7", "ada", json!("One"));
    later(READ_EVERY).await;
    assert!(desk.pass_of(&mut tickets).await.is_empty());
    desk.board().move_to("PROJ-7", "ada", "Done");
    later(READ_EVERY).await;
    assert!(desk.pass_of(&mut tickets).await.is_empty());
    drop(tickets);
    // A new hub: the record on disk still says what was not told.
    assert!(desk.pass().await.is_empty());
    desk.mode("a", "input");
    let mut tickets = desk.tickets();
    let told = desk.pass_of(&mut tickets).await;
    assert!(told[0].1.contains("> One\n") && told[0].1.contains("to Done"));
    // Finished and known: read much less often.
    desk.asked();
    later(READ_EVERY).await;
    desk.pass_of(&mut tickets).await;
    assert_eq!(desk.asked(), ["search"]);
    later(READ_EVERY).await;
    desk.pass_of(&mut tickets).await;
    assert!(desk.asked().is_empty());
    later(SETTLED_EVERY).await;
    desk.pass_of(&mut tickets).await;
    assert_eq!(desk.asked(), ["search"]);
    desk.rig.close().await
}

#[tokio::test]
async fn nothing_happening_costs_one_search_for_all() -> Result<()> {
    let desk = Desk::new(&["a", "b"], &["PROJ-1", "PROJ-2", "PROJ-3"]).await?;
    for (session, key) in [("a", "PROJ-1"), ("a", "PROJ-2"), ("b", "PROJ-2")] {
        desk.attach(session, key, Source::User);
    }
    let mut tickets = desk.tickets();
    desk.pass_of(&mut tickets).await;
    assert_eq!(desk.asked().len(), 1 + 2 * 2, "each is read in full once");
    // Not due yet.
    desk.pass_of(&mut tickets).await;
    assert!(desk.asked().is_empty());
    later(READ_EVERY).await;
    desk.pass_of(&mut tickets).await;
    assert_eq!(desk.asked(), ["search"]);
    // Only the one that moved is read again, a launch's new one with it.
    desk.board().comment("PROJ-2", "ada", json!("Two"));
    desk.attach("b", "PROJ-3", Source::User);
    later(READ_EVERY).await;
    let told = desk.pass_of(&mut tickets).await;
    assert_eq!(told.len(), 2);
    assert_eq!(
        desk.asked(),
        [
            "search",
            "issue/PROJ-2",
            "issue/PROJ-2/comment",
            "issue/PROJ-3",
            "issue/PROJ-3/comment"
        ]
    );
    desk.rig.close().await
}

#[tokio::test]
async fn what_this_hub_changed_is_not_news_but_what_followed_is() -> Result<()> {
    let desk = Desk::new(&["a"], &["PROJ-7"]).await?;
    desk.attach("a", "PROJ-7", Source::User);
    desk.pass().await;
    let comment = |body: &str| Write::Comment {
        key: "PROJ-7".into(),
        body: body.into(),
    };
    let go = Write::Transition {
        key: "PROJ-7".into(),
        transition_id: "31".into(),
        fields: Default::default(),
    };
    for (id, write) in [("request-1", comment("Mine")), ("request-2", go)] {
        let outcome = desk.service.apply(id, write).await?;
        assert!(matches!(outcome, Outcome::Done { .. }), "{outcome:?}");
    }
    assert!(desk.pass().await.is_empty());
    // One whose answer was lost has no id: its text and author tell it.
    desk.board().lose_answers = true;
    let outcome = desk
        .service
        .apply("request-3", comment("# Lost\n\n**answer**  \n"))
        .await?;
    assert!(matches!(outcome, Outcome::Uncertain { .. }), "{outcome:?}");
    let posted = desk.board().tickets["PROJ-7"].comments.last().unwrap()["body"].clone();
    assert!(desk.pass().await.is_empty());
    // The same words from someone else are theirs.
    desk.board().comment("PROJ-7", "ada", posted);
    let told = desk.pass().await;
    assert!(told[0].1.contains("(1 new)") && told[0].1.contains("  ada:\n"));
    // Another of ours while somebody moves the ticket on from our status:
    // only their part is told, from where we had put it.
    desk.board().lose_answers = false;
    desk.service.apply("request-4", comment("Mine too")).await?;
    desk.board().move_to("PROJ-7", "ada", "Done");
    let told = desk.pass().await;
    assert!(
        told[0].1.contains("(1 new)")
            && told[0]
                .1
                .contains("Status changed from In Review to Done by ada"),
        "{told:?}"
    );
    // Back to where we once put it: somebody else did that.
    desk.board().move_to("PROJ-7", "ada", "In Review");
    assert!(desk.pass().await[0].1.contains("(event ticket-reopened)"));
    desk.rig.close().await
}

/// `a`'s proposal, approved as the card shows it.
async fn approve(proposals: &Arc<Proposals>, call: Value) -> Result<Value> {
    let id = proposals.propose_call("a", call).await?["id"].clone();
    let revision = proposal(proposals, &id)["revision"].clone();
    proposals
        .approve(
            id.as_str().unwrap(),
            revision.as_str().unwrap(),
            Decider::Computer,
        )
        .await
}

fn proposal(proposals: &Proposals, id: &Value) -> Value {
    let all = proposals.all();
    let mut rows = all["proposals"].as_array().unwrap().iter();
    rows.find(|p| p["id"] == *id).cloned().unwrap()
}

#[tokio::test]
async fn an_approved_proposal_is_told_as_a_decision_and_never_as_news() -> Result<()> {
    let desk = Desk::new(&["a", "b"], &["PROJ-7"]).await?;
    // The session that proposes, and another with the ticket, both unmuted.
    desk.attach("a", "PROJ-7", Source::User);
    desk.attach("b", "PROJ-7", Source::User);
    assert!(desk.pass().await.is_empty());
    let proposals = desk.proposals();
    let comment = json!({"change": "comment", "key": "PROJ-7", "body": "Mine", "reason": "why"});
    let go = json!({"change": "move", "key": "PROJ-7", "status": "In Review", "reason": "why"});
    for (call, count) in [(comment, 2), (go, 2)] {
        let done = approve(&proposals, call).await?;
        assert_eq!(done["state"], "applied", "{done}");
        assert_eq!(desk.board().tickets["PROJ-7"].comments.len(), count);
        assert!(desk.pass().await.is_empty(), "the watch has nothing to say");
        let told = desk.decide(&mut Told::default(), &proposals).await;
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].0, "a");
        assert!(told[0].1.starts_with("[ticket proposal] The user decided"));
        assert!(desk.pass().await.is_empty());
    }
    assert_eq!(desk.board().tickets["PROJ-7"].status, "In Review");
    // Jira made it but its answer was lost: only what was recorded before
    // sending tells it is ours.
    desk.board().lose_answers = true;
    let lost = json!({"change": "comment", "key": "PROJ-7", "body": "Lost", "reason": "why"});
    let lost = approve(&proposals, lost).await?;
    assert_eq!(lost["state"], "uncertain", "{lost}");
    assert_eq!(desk.board().tickets["PROJ-7"].comments.len(), 3);
    assert!(desk.pass().await.is_empty());
    desk.rig.close().await
}

#[tokio::test]
async fn the_watch_and_a_decision_never_share_one_idle_moment() -> Result<()> {
    let desk = Desk::new(&["a"], &["PROJ-7"]).await?;
    desk.attach("a", "PROJ-7", Source::User);
    let pace = Arc::<Pace>::default();
    let mut watch = Watch::new(pace.clone());
    let mut told = Told::new(pace);
    let mut tickets = desk.tickets();
    let proposals = desk.proposals();
    let ask = json!({"change": "comment", "key": "PROJ-7", "body": "Mine", "reason": "why"});
    desk.pass_with(&mut watch, &mut tickets).await;
    let sources = |sent: Vec<(String, String)>| -> Vec<bool> {
        let ours = |(_, text): &(String, String)| text.starts_with("[ticket proposal]");
        sent.iter().map(ours).collect()
    };

    // Both have something to say, and the row goes on saying "idle".
    desk.board().comment("PROJ-7", "ada", json!("Hello"));
    let id = proposals.propose_call("a", ask.clone()).await?["id"].clone();
    proposals.reject(id.as_str().unwrap(), "", Decider::Computer)?;
    later(READ_EVERY).await;
    assert_eq!(
        sources(desk.pass_with(&mut watch, &mut tickets).await),
        [false]
    );
    assert!(desk.decide(&mut told, &proposals).await.is_empty());
    later(ticket_decisions::GAP).await;
    assert_eq!(sources(desk.decide(&mut told, &proposals).await), [true]);

    // The other way round: the news waits, and is not lost.
    later(NOTIFY_GAP).await;
    let id = proposals.propose_call("a", ask).await?["id"].clone();
    proposals.reject(id.as_str().unwrap(), "", Decider::Computer)?;
    desk.board().comment("PROJ-7", "ada", json!("Again"));
    assert_eq!(sources(desk.decide(&mut told, &proposals).await), [true]);
    assert!(desk.pass_with(&mut watch, &mut tickets).await.is_empty());
    assert!(!desk.asked().is_empty(), "it was read, only not told");
    later(NOTIFY_GAP).await;
    assert_eq!(
        sources(desk.pass_with(&mut watch, &mut tickets).await),
        [false]
    );
    desk.rig.close().await
}

#[tokio::test]
async fn muted_and_agent_attached_tickets_are_not_told_nor_read() -> Result<()> {
    let desk = Desk::new(&["a", "b"], &["PROJ-7", "PROJ-8"]).await?;
    desk.attach("a", "PROJ-7", Source::Agent);
    desk.attach("b", "PROJ-8", Source::User);
    desk.references.set_notify("b", "PROJ-8", false)?;
    desk.pass().await;
    assert!(desk.asked().is_empty());
    desk.board().comment("PROJ-7", "ada", json!("While muted"));
    // The user asks for it: from here on.
    desk.references.set_notify("a", "PROJ-7", true)?;
    assert!(desk.pass().await.is_empty());
    desk.board().comment("PROJ-7", "ada", json!("Unmuted"));
    let told = desk.pass().await;
    assert!(told[0].1.contains("> Unmuted\n") && !told[0].1.contains("While muted"));
    // Muting forgets, so unmuting does not bring up what was missed.
    desk.references.set_notify("a", "PROJ-7", false)?;
    desk.board().comment("PROJ-7", "ada", json!("Muted again"));
    desk.pass().await;
    assert_eq!(std::fs::read_to_string(desk.record())?.find("PROJ"), None);
    desk.references.set_notify("a", "PROJ-7", true)?;
    assert!(desk.pass().await.is_empty());
    desk.rig.close().await
}

#[tokio::test]
async fn the_switch_in_settings_stops_every_ticket() -> Result<()> {
    let mut desk = Desk::new(&["a"], &["PROJ-7"]).await?;
    desk.attach("a", "PROJ-7", Source::User);
    desk.pass().await;
    let path = desk.rig.dir.path().join("config.yaml");
    std::fs::write(&path, "tickets:\n  notifyAgent: false\n")?;
    let config = Arc::new(crate::services::shell::config::Config::open(path));
    Arc::get_mut(&mut desk.service).unwrap().set_config(config);
    desk.board().comment("PROJ-7", "ada", json!("Unheard"));
    desk.asked();
    assert!(desk.pass().await.is_empty());
    assert!(desk.asked().is_empty());
    assert!(!desk.service.notifies());
    desk.rig.close().await
}

#[tokio::test]
async fn while_jira_limits_requests_nothing_is_asked_or_told() -> Result<()> {
    let desk = Desk::new(&["a"], &["PROJ-7"]).await?;
    desk.attach("a", "PROJ-7", Source::User);
    let mut tickets = desk.tickets();
    desk.pass_of(&mut tickets).await;
    desk.board().comment("PROJ-7", "ada", json!("Kept"));
    desk.board().limited = Some(600);
    desk.asked();
    later(READ_EVERY).await;
    assert!(desk.pass_of(&mut tickets).await.is_empty());
    assert_eq!(desk.asked(), ["search"]);
    desk.board().limited = None;
    later(Duration::from_secs(590)).await;
    assert!(desk.pass_of(&mut tickets).await.is_empty());
    assert!(desk.asked().is_empty(), "as long as Jira said");
    later(Duration::from_secs(10)).await;
    assert_eq!(desk.pass_of(&mut tickets).await.len(), 1, "nothing lost");
    // An outage is waited out longer each time, and is not news.
    desk.board().down = true;
    let mut asked = 0;
    desk.asked();
    for _ in 0..15 {
        later(READ_EVERY).await;
        assert!(desk.pass_of(&mut tickets).await.is_empty());
        asked += desk.asked().len();
    }
    assert_eq!(asked, 4, "after 2, 6, 14 and 30 minutes");
    desk.rig.close().await
}

#[tokio::test]
async fn one_bad_key_does_not_cost_the_others() -> Result<()> {
    let desk = Desk::new(&["a", "b"], &["PROJ-1", "PROJ-2", "PROJ-3", "PROJ-4"]).await?;
    for key in ["PROJ-1", "PROJ-2", "GONE-1", "PROJ-3"] {
        desk.attach("a", key, Source::User);
    }
    desk.attach("b", "PROJ-4", Source::User);
    let mut tickets = desk.tickets();
    assert!(desk.pass_of(&mut tickets).await.is_empty());
    for key in ["PROJ-1", "PROJ-4"] {
        desk.board().comment(key, "ada", json!("Hello"));
    }
    desk.asked();
    later(READ_EVERY).await;
    let told = desk.pass_of(&mut tickets).await;
    assert_eq!(told.len(), 2);
    assert_eq!(
        desk.asked().iter().filter(|p| *p == "search").count(),
        1,
        "the bad one is not asked for each time"
    );
    // It turns up later (or the account may see it now).
    let ticket = desk.board().tickets["PROJ-1"].clone();
    desk.board().tickets.insert("GONE-1".into(), ticket);
    later(SETTLED_EVERY).await;
    desk.pass_of(&mut tickets).await;
    assert!(desk.asked().contains(&"issue/GONE-1".to_owned()));
    desk.rig.close().await
}

#[tokio::test]
async fn a_ticket_detached_while_it_is_read_is_not_told() -> Result<()> {
    let desk = Desk::new(&["a", "b"], &["PROJ-7"]).await?;
    desk.attach("a", "PROJ-7", Source::User);
    desk.attach("b", "PROJ-7", Source::User);
    desk.pass().await;
    let references = desk.references.clone();
    {
        let mut board = desk.board();
        board.comment("PROJ-7", "ada", json!("Hello"));
        board.during_read = Some(Box::new(move || {
            references.set_notify("b", "PROJ-7", false).unwrap();
            let gone = references.detach(
                "a",
                crate::services::sessions::session_references::Kind::Ticket,
                "PROJ-7",
                Source::User,
            );
            gone.unwrap();
        }));
    }
    assert!(desk.pass().await.is_empty());
    desk.pass().await;
    assert!(!std::fs::read_to_string(desk.record())?.contains("PROJ"));
    desk.rig.close().await
}

#[tokio::test]
async fn only_the_first_five_tickets_and_only_this_site_are_read() -> Result<()> {
    let keys: Vec<String> = (1..=7).map(|n| format!("PROJ-{n}")).collect();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let desk = Desk::new(&["a"], &keys).await?;
    let elsewhere = Draft {
        url: Some("https://other.atlassian.net/browse/PROJ-6".into()),
        ..Default::default()
    };
    desk.references
        .attach("a", admit(elsewhere, Source::User, 1)?)?;
    for key in &keys[..5] {
        desk.attach("a", key, Source::User);
    }
    desk.pass().await;
    for key in &keys {
        desk.board().comment(key, "ada", json!("Hello"));
    }
    let mut told = Vec::new();
    for _ in 0..6 {
        told.extend(desk.pass().await);
    }
    // PROJ-6 is another site's (and takes a place), PROJ-5 is past the five.
    let named = |key: &str| told.iter().any(|(_, text)| text.contains(key));
    assert!(named("PROJ-1") && named("PROJ-4"));
    assert!(!named("PROJ-5") && !named("PROJ-6"), "{told:?}");
    desk.rig.close().await
}

#[tokio::test]
async fn old_comments_that_come_back_into_view_are_not_news() -> Result<()> {
    let desk = Desk::new(&["a"], &["PROJ-7"]).await?;
    desk.attach("a", "PROJ-7", Source::User);
    for n in 0..120 {
        desk.board()
            .comment("PROJ-7", "ada", json!(format!("#{n}")));
        desk.board().now += 10_000;
    }
    desk.pass().await;
    // Ten of the newest go: ten older ones are listed again.
    {
        let mut board = desk.board();
        let kept = board.tickets["PROJ-7"].comments.len() - 10;
        board.touch("PROJ-7").comments.truncate(kept);
    }
    assert!(desk.pass().await.is_empty());
    desk.rig.close().await
}

/// The exact text every client parses, from the shared contract.
#[test]
fn shared_ticket_update_contract() {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Given {
        moved: Option<Moved>,
        description: Option<(String, String)>,
        #[serde(default)]
        comments: Vec<(String, String)>,
    }
    let corpus: Value = serde_json::from_str(include_str!(
        "../../../../../../../contracts/link-update-message-cases.json"
    ))
    .unwrap();
    let cases = corpus["tickets"].as_array().unwrap();
    assert!(cases.len() >= 4);
    for case in cases {
        let given: Given = serde_json::from_value(case["news"].clone()).unwrap();
        let comments = given.comments.into_iter().map(|(author, body)| Remark {
            comment: crate::services::workspace::tickets::model::Comment {
                author,
                body,
                ..Default::default()
            },
            at: 0,
            ours: false,
        });
        let news = News {
            moved: given.moved,
            description: given.description,
            comments: comments.collect(),
        };
        let part = |name: &str| case[name].as_str().unwrap();
        let text = news.message(part("key"), part("title"), part("url"));
        assert_eq!(text, part("expected"), "{}", part("name"));
        assert!(!workspacer_kernel::user_request::is_user_request(&text));
        assert!(workspacer_kernel::user_request::is_generated(&text));
    }
}

#[test]
fn a_long_description_leaves_room_for_the_comments() {
    let long = |n: usize| "ü".repeat(n);
    let mut news = News {
        description: Some((long(5_000), "lead".into())),
        comments: vec![Remark {
            comment: crate::services::workspace::tickets::model::Comment {
                author: "ada".into(),
                body: "Short".into(),
                ..Default::default()
            },
            at: 0,
            ours: false,
        }],
        ..Default::default()
    };
    let text = news.message("PROJ-7", "", "https://x.test/browse/PROJ-7");
    assert!(text.contains("the rest is in the get_ticket tool"));
    assert!(text.contains("> Short\n") && !text.contains("(more in"));
    news.comments[0].comment.body = long(6_000);
    let text = news.message("PROJ-7", "", "https://x.test/browse/PROJ-7");
    assert!(text.contains("\n  … (more in the get_ticket tool)\n"));
    assert!(text.ends_with("reads the whole ticket."));
}
