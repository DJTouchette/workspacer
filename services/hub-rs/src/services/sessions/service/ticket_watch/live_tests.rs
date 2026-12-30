//! The watch over issues on a real GitLab and Gitea (see
//! `pull_requests/live_tests.rs` for how to run it).
use super::*;
use crate::services::{
    sessions::{
        service::{pull_request_watch::watch_tests::Rig, watch::Watch},
        session_references::{Draft, Source, admit},
    },
    workspace::{
        pull_requests::{live_tests::Live, remote::Kind},
        tickets::write::{Outcome, Write},
    },
};
use serde_json::{Value, json};

/// One after the other: a process has one engine for its sessions.
#[tokio::test]
#[ignore = "needs a real server"]
async fn live_watch() -> Result<()> {
    watch(Live::new(Kind::Gitlab), TrackerId::Gitlab).await?;
    watch(Live::new(Kind::Gitea), TrackerId::Gitea).await
}

async fn watch(live: Live, on: TrackerId) -> Result<()> {
    let gitlab = on == TrackerId::Gitlab;
    let made = live
        .api("dj", "POST", "/issues", json!({"title": "Watched"}))
        .await;
    let number = made[if gitlab { "iid" } else { "number" }]
        .as_u64()
        .unwrap();
    let key = format!("{}#{number}", live.project);
    let service = Arc::new(Service::new(
        live.config("dj"),
        None,
        live.dir(),
        crate::services::workspace::tickets::forge_tests::signed_in(""),
    ));
    let references: Arc<SessionReferences> = Default::default();
    // As the user pastes it from the browser.
    let draft = Draft {
        url: made[if gitlab { "web_url" } else { "html_url" }]
            .as_str()
            .map(str::to_owned),
        ..Default::default()
    };
    references.attach("a", admit(draft, Source::User, 1)?)?;
    let rig = Rig::new(&["a"], "/nowhere").await?;
    let pass = async |on: TrackerId| {
        let record = live.dir().join(format!("watch-{}.json", on.id()));
        let (service, references) = (service.clone(), references.clone());
        let mut tickets = Tickets::new(on, &rig.sessions, service, references, Some(record));
        tickets.look().await;
        Watch::default().pass(&rig, &tickets).await;
        std::mem::take(&mut *rig.sent.lock().unwrap())
    };
    assert!(pass(on).await.is_empty(), "what is there is known");
    // Gitea's times have no fraction of a second.
    let settle = || tokio::time::sleep(Duration::from_millis(1_100));
    settle().await;

    // The user's own changes through the hub are not news.
    let comment = Write::Comment {
        key: key.clone(),
        body: "Mine\n/close".into(),
    };
    let done = service.apply("live-watch-1", comment).await?;
    assert!(matches!(done, Outcome::Done { .. }), "{done:?}");
    assert_eq!(pass(on).await, vec![]);
    settle().await;

    // Somebody else's are, once.
    let say = |body: &str| json!({"body": body});
    let notes = if gitlab { "notes" } else { "comments" };
    let path = format!("/issues/{number}");
    live.api(
        "rev",
        "POST",
        &format!("{path}/{notes}"),
        say("Use the new API"),
    )
    .await;
    let (method, text, close): (_, _, Value) = if gitlab {
        ("PUT", "description", json!({"state_event": "close"}))
    } else {
        ("PATCH", "body", json!({"state": "closed"}))
    };
    live.api("rev", method, &path, json!({text: "The better plan"}))
        .await;
    live.api("rev", method, &path, close).await;
    let told = pass(on).await;
    assert_eq!(told.len(), 1, "{told:?}");
    let text = &told[0].1;
    let head = format!("[ticket] Updates on {key} Watched {}", live.site);
    assert!(text.starts_with(&head), "{text}");
    for part in [
        "(3 new)",
        "Status changed from Open to Closed by rev (event ticket-done)",
        "The better plan",
        "Use the new API",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert_eq!(
        text.contains("Description changed by rev"),
        gitlab,
        "{text}"
    );
    assert!(!text.contains("Mine"), "{text}");
    assert_eq!(pass(on).await, vec![], "told once");
    // No other tracker's watch takes it for its own.
    for other in TrackerId::ALL.into_iter().filter(|other| *other != on) {
        assert_eq!(pass(other).await, vec![]);
    }
    rig.close().await
}
