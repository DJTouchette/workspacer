//! What agents propose and the user decides, against a local stand-in for
//! Jira's REST API.
use super::{
    Service,
    jira::Api,
    proposals::{Proposals, State},
    tests::{Reply, Seen, issue, rest},
    write::{Decider, Write},
};
use crate::protocol::Event;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU16, Ordering},
    },
};

const COMPUTER: Decider = Decider::Computer;

/// Jira with PROJ-7 (To Do), a Bug that wants a Severity, and a switch for
/// how it answers a write (0: as it should).
fn jira(refuse: Arc<AtomicU16>) -> Reply {
    Arc::new(move |seen| {
        let path = seen.path.trim_start_matches("/rest/api/3/");
        if seen.method == "POST" {
            return match (refuse.load(Ordering::SeqCst), path) {
                (0, "issue/PROJ-7/comment") => (201, json!({"id": "900"})),
                (0, "issue/PROJ-7/transitions") => (204, Value::Null),
                (0, "issue") => (201, json!({"key": "PROJ-99"})),
                (0, _) => (404, json!({"errorMessages": ["no"]})),
                (status, _) => (status, json!({"errorMessages": ["Field is locked"]})),
            };
        }
        match path {
            "issue/PROJ-7" => {
                let mut row = issue("PROJ-7", "Login fails", "new");
                row["fields"]["status"]["name"] = json!("To Do");
                (200, row)
            }
            "issue/PROJ-7/transitions" => (
                200,
                json!({"transitions": [
                    {"id": "21", "name": "Start", "to": {"name": "In Progress"}, "fields": {}},
                    {"id": "31", "name": "Finish", "to": {"name": "Done"}, "fields": {
                        "resolution": {"name": "Resolution", "required": true, "schema": {"type": "resolution"},
                            "allowedValues": [{"id": "10000", "name": "Fixed"}, {"id": "10001", "name": "Duplicate"}]}}},
                    {"id": "41", "name": "Drop", "to": {"name": "Closed"}, "fields": {}},
                    {"id": "42", "name": "Archive", "to": {"name": "Closed"}, "fields": {}},
                ]}),
            ),
            "issue/createmeta/PROJ/issuetypes" => (
                200,
                json!({"total": 2, "issueTypes": [{"id": "1", "name": "Bug"}, {"id": "2", "name": "Epic"}]}),
            ),
            "issue/createmeta/PROJ/issuetypes/1" => (
                200,
                json!({"total": 3, "fields": [
                    {"fieldId": "description", "name": "Description", "schema": {"type": "string"}},
                    {"fieldId": "customfield_1", "name": "Severity", "required": true, "schema": {"type": "option"},
                        "allowedValues": [{"id": "11", "value": "Major"}, {"id": "12", "value": "Minor"}]},
                    {"fieldId": "labels", "name": "Labels", "schema": {"type": "array", "system": "labels"}},
                ]}),
            ),
            "issue/createmeta/PROJ/issuetypes/2" => (
                200,
                json!({"total": 1, "fields": [
                    {"fieldId": "customfield_2", "name": "Team", "required": true, "schema": {"type": "team"}},
                ]}),
            ),
            _ => (
                404,
                json!({"errorMessages": ["Issue does not exist"], "errors": {}}),
            ),
        }
    })
}

struct Desk {
    proposals: Arc<Proposals>,
    tickets: Arc<Service>,
    seen: Arc<Mutex<Vec<Seen>>>,
    refuse: Arc<AtomicU16>,
    events: Arc<Mutex<Vec<Event>>>,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Desk {
    async fn new() -> Self {
        let refuse = Arc::new(AtomicU16::new(0));
        let (service, seen, _) = rest(Api::Cloud, &[], jira(refuse.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ticket-proposals.json");
        let (tickets, events) = (Arc::new(service), Arc::default());
        Self {
            proposals: open(&tickets, &path, &events),
            tickets,
            seen,
            refuse,
            events,
            path,
            _dir: dir,
        }
    }

    /// The hub starts again over the same files.
    fn restart(&mut self) {
        self.proposals = open(&self.tickets, &self.path, &self.events);
    }

    async fn propose(&self, session: &str, call: Value) -> anyhow::Result<String> {
        let answer = self.proposals.propose_call(session, call).await?;
        assert_eq!(answer["state"], "pending");
        Ok(answer["id"].as_str().unwrap().to_owned())
    }

    async fn comment(&self, session: &str, body: &str) -> String {
        self.propose(
            session,
            json!({"change": "comment", "key": "proj-7", "body": body, "reason": "Tell them"}),
        )
        .await
        .unwrap()
    }

    fn read(&self, id: &str) -> Value {
        let all = self.proposals.all();
        let rows = all["proposals"].as_array().unwrap();
        rows.iter().find(|p| p["id"] == id).cloned().unwrap()
    }

    fn revision(&self, id: &str) -> String {
        self.read(id)["revision"].as_str().unwrap().to_owned()
    }

    fn posts(&self) -> Vec<Seen> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|s| s.method == "POST")
            .cloned()
            .collect()
    }

    fn untold(&self) -> Vec<(String, State)> {
        let live = ["a".to_owned(), "b".to_owned()];
        let rows = self.proposals.untold(&live);
        rows.into_iter().map(|p| (p.id, p.state)).collect()
    }
}

fn open(
    tickets: &Arc<Service>,
    path: &std::path::Path,
    events: &Arc<Mutex<Vec<Event>>>,
) -> Arc<Proposals> {
    let log = events.clone();
    Proposals::open(
        tickets.clone(),
        Arc::new(|id| (id == "a").then(|| json!({"label": "Fix\nlogin", "cwd": "/work/shop"}))),
        Box::new(move |event| log.lock().unwrap().push(event)),
        Some(path.to_owned()),
    )
}

#[tokio::test]
async fn a_proposal_shows_the_change_in_words_and_sends_nothing() {
    let desk = Desk::new().await;
    let id = desk
        .propose(
            "a",
            json!({"change": "move", "key": "proj-7", "status": "done",
                "fields": {"resolution": "fixed"}, "reason": " It shipped "}),
        )
        .await
        .unwrap();
    let row = desk.read(&id);
    assert_eq!(
        row["session"],
        json!({"id": "a", "name": "Fix login", "project": "shop"})
    );
    assert_eq!(row["reason"], "It shipped");
    assert_eq!(
        row["write"],
        json!({"op": "transition", "key": "PROJ-7", "transitionId": "31", "fields": {"resolution": "10000"}})
    );
    assert_eq!(row["shown"]["title"], "Login fails");
    assert_eq!(row["shown"]["from"], "To Do");
    assert_eq!(row["shown"]["to"], "Done");
    assert_eq!(
        row["shown"]["fields"],
        json!([{"name": "Resolution", "value": "Fixed"}])
    );
    let id = desk
        .propose(
            "a",
            json!({"change": "create", "project": "proj", "issueType": "bug", "title": "Crash",
                "description": "On **save**", "fields": {"Severity": "Major", "labels": ["web", "ios"]},
                "reason": "Found it"}),
        )
        .await
        .unwrap();
    let row = desk.read(&id);
    assert_eq!(row["write"]["issueType"], "1");
    assert_eq!(row["shown"]["issueType"], "Bug");
    assert_eq!(
        row["shown"]["fields"],
        json!([{"name": "Severity", "value": "Major"}, {"name": "Labels", "value": "web, ios"}])
    );
    assert!(desk.posts().is_empty());

    // Clients are told to look, without being told what is there; the
    // window's notice says who and what.
    let events = desk.events.lock().unwrap();
    let changed: Vec<&Value> = events
        .iter()
        .filter(|e| e.topic == "tickets.proposalsChanged")
        .filter_map(|e| e.data.as_ref())
        .collect();
    assert_eq!(changed, [&json!({"open": 1}), &json!({"open": 2})]);
    let notice = events.iter().find(|e| e.topic == "notifications.posted");
    let notice = notice.unwrap().data.as_ref().unwrap();
    assert_eq!(notice["title"], "Ticket change proposed: PROJ-7");
    assert_eq!(notice["sessionId"], "a");
    assert_eq!(
        notice["body"],
        "Fix login wants to move PROJ-7 to Done. Nothing changes in Jira until you approve it."
    );
}

#[tokio::test]
async fn an_agent_hears_at_once_what_jira_would_not_take() {
    let desk = Desk::new().await;
    for (call, why) in [
        (
            json!({"change": "comment", "key": "PROJ-8", "body": "x"}),
            "no ticket PROJ-8",
        ),
        (
            json!({"change": "comment", "key": "nope", "body": "x"}),
            "not a Jira key",
        ),
        (
            json!({"change": "comment", "key": "PROJ-7", "body": " "}),
            "needs body",
        ),
        (
            json!({"change": "comment", "key": "PROJ-7", "body": "x", "status": "Done"}),
            "takes no status",
        ),
        (
            json!({"change": "move", "key": "PROJ-7", "status": "Shipped"}),
            "it can move to In Progress, Done, Closed",
        ),
        (
            json!({"change": "move", "key": "PROJ-7", "status": "to do"}),
            "already in To Do",
        ),
        (
            json!({"change": "move", "key": "PROJ-7", "status": "closed"}),
            "Drop, Archive",
        ),
        (
            json!({"change": "move", "key": "PROJ-7", "status": "Done"}),
            "Resolution (required, one of Fixed | Duplicate)",
        ),
        (
            json!({"change": "move", "key": "PROJ-7", "status": "Done", "fields": {"resolution": "Maybe"}}),
            "`Maybe` is not one of",
        ),
        (
            json!({"change": "create", "project": "PROJ", "issueType": "Story", "title": "x"}),
            "it has Bug, Epic",
        ),
        (
            json!({"change": "create", "project": "PROJ", "issueType": "Bug", "title": "x"}),
            "Severity: Jira needs a value",
        ),
        (
            json!({"change": "create", "project": "PROJ", "issueType": "Bug", "title": "x", "fields": {"Size": "1"}}),
            "does not take the field `Size`",
        ),
        (
            json!({"change": "create", "project": "PROJ", "issueType": "Epic", "title": "x"}),
            "requires Team",
        ),
    ] {
        let mut call = call;
        call["reason"] = json!("why");
        let error = desk.propose("a", call).await.unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
        assert!(!error.contains("Do it in Jira"), "{error}");
    }
    let unexplained = json!({"change": "comment", "key": "PROJ-7", "body": "x", "reason": " "});
    assert!(desk.propose("a", unexplained).await.is_err());
    assert_eq!(desk.proposals.all(), json!({"proposals": []}));
    assert!(desk.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_revision_shown_is_sent_once_exactly_as_shown() {
    let desk = Desk::new().await;
    let id = desk.comment("a", "Fixed in **#12**").await;
    let shown = desk.revision(&id);
    let edited = desk
        .proposals
        .edit(
            &id,
            &shown,
            Write::Comment {
                key: "PROJ-7".into(),
                body: "Fixed.".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(edited["edited"], true);
    assert_ne!(edited["revision"], json!(shown));
    // What another window still shows cannot be approved, nor edited.
    let stale = desk
        .proposals
        .approve(&id, &shown, COMPUTER)
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("changed since it was shown"));
    let again = Write::Comment {
        key: "PROJ-7".into(),
        body: "x".into(),
    };
    assert!(desk.proposals.edit(&id, &shown, again).await.is_err());
    // An edit stays the same change to the same ticket, and is checked.
    let now = desk.revision(&id);
    for write in [
        Write::Comment {
            key: "PROJ-8".into(),
            body: "x".into(),
        },
        Write::Comment {
            key: "PROJ-7".into(),
            body: "".into(),
        },
        Write::Transition {
            key: "PROJ-7".into(),
            transition_id: "21".into(),
            fields: Default::default(),
        },
    ] {
        assert!(desk.proposals.edit(&id, &now, write).await.is_err());
    }
    assert!(desk.posts().is_empty());

    let (one, two) = tokio::join!(
        desk.proposals.approve(&id, &now, COMPUTER),
        desk.proposals.approve(&id, &now, COMPUTER)
    );
    let states = [one.unwrap()["state"].clone(), two.unwrap()["state"].clone()];
    assert!(states.contains(&json!("applied")), "{states:?}");
    let third = desk.proposals.approve(&id, &now, COMPUTER).await.unwrap();
    assert_eq!(third["state"], "applied");
    assert_eq!(third["outcome"]["commentId"], "900");
    let posts = desk.posts();
    assert_eq!(posts.len(), 1, "one approval, however often it is pressed");
    assert_eq!(posts[0].path, "/rest/api/3/issue/PROJ-7/comment");
    assert_eq!(
        posts[0].body["body"]["content"],
        json!([{"type": "paragraph", "content": [{"type": "text", "text": "Fixed."}]}])
    );
    assert!(
        desk.proposals.reject(&id, "", COMPUTER).is_err(),
        "already decided"
    );
    assert_eq!(desk.untold(), [(id.clone(), State::Applied)]);
    desk.proposals.mark_told(&[id]);
    assert!(desk.untold().is_empty());
}

#[tokio::test]
async fn a_refusal_can_be_edited_and_approved_again() {
    let desk = Desk::new().await;
    let id = desk.comment("a", "One").await;
    desk.refuse.store(400, Ordering::SeqCst);
    let failed = desk
        .proposals
        .approve(&id, &desk.revision(&id), COMPUTER)
        .await
        .unwrap();
    assert_eq!(failed["state"], "failed");
    assert!(
        failed["outcome"]["message"]
            .as_str()
            .unwrap()
            .contains("Field is locked")
    );
    assert!(desk.untold().is_empty(), "the user has not decided yet");
    desk.refuse.store(0, Ordering::SeqCst);
    let write = Write::Comment {
        key: "PROJ-7".into(),
        body: "Two".into(),
    };
    let edited = desk
        .proposals
        .edit(&id, &desk.revision(&id), write)
        .await
        .unwrap();
    assert_eq!(edited["state"], "pending");
    assert!(edited.get("outcome").is_none());
    let done = desk
        .proposals
        .approve(&id, &desk.revision(&id), COMPUTER)
        .await
        .unwrap();
    assert_eq!(done["state"], "applied");
    assert_eq!(desk.posts().len(), 2);
}

#[tokio::test]
async fn an_unanswered_one_is_left_to_the_user_and_never_sent_again() {
    let mut desk = Desk::new().await;
    let (one, two) = (
        desk.comment("a", "One").await,
        desk.comment("a", "Two").await,
    );
    desk.refuse.store(503, Ordering::SeqCst);
    for id in [&one, &two] {
        let row = desk
            .proposals
            .approve(id, &desk.revision(id), COMPUTER)
            .await
            .unwrap();
        assert_eq!(row["state"], "uncertain");
    }
    desk.refuse.store(0, Ordering::SeqCst);
    desk.restart();
    for id in [&one, &two] {
        assert!(
            desk.proposals
                .approve(id, &desk.revision(id), COMPUTER)
                .await
                .is_err()
        );
        assert!(desk.proposals.reject(id, "", COMPUTER).is_err());
    }
    assert_eq!(desk.posts().len(), 2);
    assert!(desk.untold().is_empty());
    assert_eq!(
        desk.proposals.resolve(&one, true, COMPUTER).unwrap()["state"],
        "applied"
    );
    assert_eq!(
        desk.proposals.resolve(&two, false, COMPUTER).unwrap()["state"],
        "dismissed"
    );
    assert!(
        desk.proposals.resolve(&two, true, COMPUTER).is_err(),
        "settled once"
    );
    assert_eq!(
        desk.untold(),
        [(one, State::Applied), (two, State::Dismissed)]
    );
    assert_eq!(desk.posts().len(), 2);
}

#[tokio::test]
async fn one_being_sent_when_the_hub_stopped_is_uncertain() {
    let mut desk = Desk::new().await;
    let (sending, waiting) = (
        desk.comment("a", "One").await,
        desk.comment("gone", "Two").await,
    );
    let mut rows: Value = serde_json::from_slice(&std::fs::read(&desk.path).unwrap()).unwrap();
    rows[0]["state"] = json!("applying");
    std::fs::write(&desk.path, rows.to_string()).unwrap();
    desk.restart();
    let row = desk.read(&sending);
    assert_eq!(row["state"], "uncertain");
    assert!(
        row["outcome"]["message"]
            .as_str()
            .unwrap()
            .contains("may have been done")
    );
    let revision = desk.revision(&sending);
    assert!(
        desk.proposals
            .approve(&sending, &revision, COMPUTER)
            .await
            .is_err()
    );
    assert!(desk.posts().is_empty());
    // One whose session has ended waits for the user all the same.
    let done = desk
        .proposals
        .approve(&waiting, &desk.revision(&waiting), COMPUTER)
        .await
        .unwrap();
    assert_eq!(done["state"], "applied");
    // And the store holds the settled state, not the one it stopped in.
    let stored = std::fs::read_to_string(&desk.path).unwrap();
    assert!(!stored.contains("\"applying\""));
}

#[tokio::test]
async fn a_move_that_leads_elsewhere_now_is_not_made() {
    let desk = Desk::new().await;
    let id = desk
        .propose(
            "a",
            json!({"change": "move", "key": "PROJ-7", "status": "in progress", "reason": "On it"}),
        )
        .await
        .unwrap();
    let mut rows: Value = serde_json::from_slice(&std::fs::read(&desk.path).unwrap()).unwrap();
    // As if the workflow's move 21 had led to another status then.
    rows[0]["shown"]["to"] = json!("Review");
    std::fs::write(&desk.path, rows.to_string()).unwrap();
    let mut desk = desk;
    desk.restart();
    let row = desk
        .proposals
        .approve(&id, &desk.revision(&id), COMPUTER)
        .await
        .unwrap();
    assert_eq!(row["state"], "failed");
    assert!(
        row["outcome"]["message"]
            .as_str()
            .unwrap()
            .contains("now takes PROJ-7 to In Progress")
    );
    assert!(desk.posts().is_empty());
}

#[tokio::test]
async fn a_session_sees_and_withdraws_only_its_own() {
    let desk = Desk::new().await;
    let (mine, theirs) = (
        desk.comment("a", "One").await,
        desk.comment("b", "Two").await,
    );
    let own = desk.proposals.own("a");
    assert_eq!(own["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(own["proposals"][0]["id"], json!(mine));
    let foreign = desk
        .proposals
        .withdraw("a", &theirs)
        .unwrap_err()
        .to_string();
    let unknown = desk
        .proposals
        .withdraw("a", "none")
        .unwrap_err()
        .to_string();
    assert_eq!(foreign.replace(&theirs, "none"), unknown);
    assert_eq!(
        desk.proposals.withdraw("a", &mine).unwrap()["state"],
        "withdrawn"
    );
    let revision = desk.revision(&mine);
    assert!(
        desk.proposals
            .approve(&mine, &revision, COMPUTER)
            .await
            .is_err()
    );
    let rejected = desk
        .proposals
        .reject(&theirs, " Not yet ", COMPUTER)
        .unwrap();
    assert_eq!(rejected["rejection"], "Not yet");
    assert!(desk.proposals.withdraw("b", &theirs).is_err());
    assert_eq!(
        desk.proposals.own("b")["proposals"][0]["userReason"],
        "Not yet"
    );
    assert_eq!(
        desk.untold(),
        [(theirs, State::Rejected)],
        "not its own withdrawal"
    );
    assert!(desk.posts().is_empty());
}

#[tokio::test]
async fn proposals_are_bounded_and_a_repeated_one_is_the_same() {
    let desk = Desk::new().await;
    let first = desk.comment("a", "0").await;
    assert_eq!(desk.comment("a", "0").await, first);
    for n in 1..10 {
        desk.comment("a", &n.to_string()).await;
    }
    let call =
        |body: &str| json!({"change": "comment", "key": "PROJ-7", "body": body, "reason": "r"});
    let full = desk.propose("a", call("10")).await.unwrap_err();
    assert!(full.to_string().contains("10 proposals waiting"), "{full}");
    let long = desk.propose("b", call(&"é".repeat(40_000))).await;
    assert!(long.is_err());
    let mut wordy = call("x");
    wordy["reason"] = json!("x".repeat(1_001));
    assert!(desk.propose("b", wordy).await.is_err());
    for session in ["b", "c", "d"] {
        for n in 0..10 {
            desk.comment(session, &n.to_string()).await;
        }
    }
    let all_full = desk.propose("e", call("1")).await.unwrap_err();
    assert!(all_full.to_string().contains("40 ticket proposals"));

    // Decided ones are kept up to their number and age, those the agent has
    // yet to hear about longest.
    let rows: Vec<Value> = serde_json::from_slice(&std::fs::read(&desk.path).unwrap()).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let decided = |n: i64, told: bool, updated: i64| {
        let mut row = rows[0].clone();
        row["id"] = json!(format!("old-{n}"));
        row["state"] = json!("rejected");
        row["told"] = json!(told);
        row["updated"] = json!(updated);
        row
    };
    let mut stored = vec![
        decided(-1, false, now - 40 * 24 * 3_600_000),
        decided(0, false, now - 1_000),
    ];
    stored.extend((1..60).map(|n| decided(n, true, now + n)));
    stored.push(rows[1].clone());
    std::fs::write(&desk.path, json!(stored).to_string()).unwrap();
    let mut desk = desk;
    desk.restart();
    desk.proposals.mark_told(&[]);
    let all = desk.proposals.all();
    let ids: Vec<&str> = all["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 51);
    assert!(ids.contains(&"old-0") && ids.contains(&"old-59"));
    assert!(!ids.contains(&"old--1") && !ids.contains(&"old-1"));
}

#[tokio::test]
async fn an_approval_that_cannot_be_recorded_sends_nothing() {
    let desk = Desk::new().await;
    let id = desk.comment("a", "One").await;
    let revision = desk.revision(&id);
    // Neither the file nor a new one beside it can be written.
    std::fs::remove_file(&desk.path).unwrap();
    std::fs::create_dir(&desk.path).unwrap();
    std::fs::write(desk.path.join("in-the-way"), "").unwrap();
    let error = desk
        .proposals
        .approve(&id, &revision, COMPUTER)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("could not be saved"), "{error}");
    assert_eq!(desk.read(&id)["state"], "pending");
    assert!(desk.posts().is_empty());
}

#[test]
fn an_unreadable_store_is_kept_aside() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ticket-proposals.json");
    std::fs::write(&path, "{not json").unwrap();
    let proposals = Proposals::for_tests(path.clone());
    assert_eq!(proposals.all(), json!({"proposals": []}));
    let kept = std::fs::read_to_string(dir.path().join("ticket-proposals.json.unreadable"));
    assert_eq!(kept.unwrap(), "{not json");
}

#[tokio::test]
async fn a_deleted_sessions_open_proposal_waits_on_without_its_name() {
    let mut desk = Desk::new().await;
    let decided = desk.comment("a", "one").await;
    let open = desk.comment("a", "two").await;
    let theirs = desk.comment("b", "three").await;
    let alone = desk.comment("c", "four").await;
    desk.proposals.reject(&decided, "no", COMPUTER).unwrap();
    desk.proposals.reject(&alone, "no", COMPUTER).unwrap();
    assert_eq!(
        desk.proposals.proposers(),
        ["a", "b"].map(str::to_owned).into()
    );
    assert!(desk.proposals.forget("c").unwrap());
    assert!(desk.proposals.forget("a").unwrap());
    assert!(!desk.proposals.forget("a").unwrap());
    desk.restart();
    let all = desk.proposals.all();
    let ids: Vec<&Value> = all["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| &row["id"])
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(!ids.contains(&&json!(decided)) && ids.contains(&&json!(theirs)));
    assert_eq!(desk.read(&open)["session"], json!({"id": "a"}));
    assert_eq!(desk.read(&open)["state"], "pending");
}
