#![cfg(feature = "rust-hub")]
//! A linked machine's conversation, which is polled for what came after the
//! rows held: also when that machine's engine is another one by then.
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use wks_native::{
    controller::{Command, Controller, View},
    embedded::{EmbeddedBackend, Mode, RustOptions},
    requests::TopologyRequest,
    topology::federation::{self, PeerAction},
};

async fn until(controller: &Controller, what: &str, holds: impl Fn(&View) -> bool) {
    let mut views = controller.views.clone();
    let found = tokio::time::timeout(Duration::from_secs(30), async {
        while !holds(&views.borrow_and_update().clone()) {
            views.changed().await.unwrap();
        }
    });
    if found.await.is_err() {
        let rows = texts(&controller.views.borrow());
        panic!("never: {what}; {rows:?}");
    }
}

fn texts(view: &View) -> Vec<String> {
    let rows = &view.conversation.transcript.rows;
    rows.iter().map(|row| row.text.clone()).collect()
}

/// An engine's log: its epoch, and what it says under which sequence.
type Log = (u64, Vec<(u64, &'static str)>);

#[tokio::test]
async fn a_linked_conversation_is_read_anew_when_its_engine_began_anew() {
    let root = std::env::temp_dir().join(format!("wks-linked-chat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("home")).unwrap();

    // The other machine, where a session works.
    let log: Arc<Mutex<Log>> = Arc::new(Mutex::new((1, vec![(1, "one"), (2, "half a")])));
    let read = log.clone();
    let mut options = workspacer_hub::Options::default()
        .handler("sessions.snapshots", |_, _| async {
            Ok(json!([{
                "sessionId": "s1", "provider": "claude", "transport": "stream",
                "mode": "responding", "cwd": "/repo",
            }]))
        })
        .handler("sessions.conversation", move |_, params| {
            let (epoch, said) = read.lock().unwrap().clone();
            let since = params["sinceSeq"].as_u64().unwrap_or(0);
            let new = said.iter().filter(|(seq, _)| *seq > since);
            let items: Vec<Value> = new
                .map(|(seq, text)| json!({"kind": "assistant_text", "text": text, "message_id": seq.to_string()}))
                .collect();
            let seq = said.last().unwrap().0;
            async move { Ok(json!({"seq": seq, "first_seq": 1, "epoch": epoch, "items": items})) }
        });
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "studio-owner".into();
    let studio = workspacer_hub::Hub::start(options).unwrap();
    let address = studio.ready().await.unwrap().unwrap();

    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    options.usage_poll_on_boot = Some(false);
    options.claude_hooks = false;
    let config = options.config_dir.clone();
    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    until(&controller, "connected", |view| view.shell.connected).await;
    std::fs::write(config.join("studio.token"), "studio-owner").unwrap();
    let add = PeerAction::Add {
        name: "studio".into(),
        url: format!("http://{address}"),
        token_file: "studio.token".into(),
        dispatch: false,
    };
    let add = TopologyRequest::PeerAction(add);
    controller.command(Command::Request(add.into())).unwrap();
    let key = federation::qualify("studio", "s1");
    until(&controller, "listed", |view| {
        view.sessions.roster.iter().any(|s| s.id == key)
    })
    .await;
    controller.command(Command::Select(key)).unwrap();
    until(&controller, "read", |view| texts(view) == ["one", "half a"]).await;

    // Polled for what came after, in the same log.
    log.lock().unwrap().1.push((3, "three"));
    until(&controller, "the next item", |view| {
        texts(view) == ["one", "half a", "three"]
    })
    .await;

    // Killed before it wrote all it had told. The next engine has that whole,
    // under another number, and its numbers go on further up.
    *log.lock().unwrap() = (2, vec![(1, "one"), (900, "half a word"), (901, "four")]);
    until(&controller, "what the next engine says", |view| {
        texts(view) == ["one", "half a word", "four"]
    })
    .await;
    drop(controller);
    drop(host);
    studio.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(root);
}
