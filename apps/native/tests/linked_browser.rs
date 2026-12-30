#![cfg(feature = "rust-hub")]
//! A linked machine's browser, from its hub to the native app's: taking its
//! access away, and giving it back, both show here.
use serde_json::json;
use std::{sync::Arc, time::Duration};
use wks_native::{
    browser::Command as Browser,
    controller::{Command, Controller, View},
    embedded::{EmbeddedBackend, Mode, RustOptions},
    requests::TopologyRequest,
    topology::federation::{self, PeerAction},
};
use workspacer_hub::{auth, protocol::Event};

/// A hub looks at its tokens every five seconds, and links again after.
const SOON: Duration = Duration::from_secs(25);

async fn until(
    controller: &Controller,
    limit: Duration,
    what: &str,
    holds: impl Fn(&View) -> bool,
) {
    let mut views = controller.views.clone();
    let found = tokio::time::timeout(limit, async {
        while !holds(&views.borrow_and_update().clone()) {
            views.changed().await.unwrap();
        }
    });
    if found.await.is_err() {
        let view: Arc<View> = controller.views.borrow().clone();
        panic!("never: {what}; {:?}", view.browser);
    }
}

#[tokio::test]
async fn access_to_a_linked_browser_goes_and_comes_while_it_is_on_screen() {
    let root = std::env::temp_dir().join(format!("wks-linked-browser-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("home")).unwrap();
    let tokens = root.join("tokens.json");
    let link = auth::mint(&tokens, auth::Scope::Operator, "for desk").unwrap();
    auth::let_show_browsers(&tokens, &link.id(), true).unwrap();

    // The other machine: a page at rest, whose picture comes with a watch.
    let mut options =
        workspacer_hub::Options::default().handler("sessions.snapshots", |_, _| async {
            Ok(json!([{"sessionId": "s1", "provider": "claude", "mode": "input", "cwd": "/repo"}]))
        });
    let (watched, mut watches) = tokio::sync::mpsc::unbounded_channel();
    options = options.handler("browser.watch", move |_, _| {
        let _ = watched.send(());
        async { Ok(json!({"sessionId": "s1", "open": true, "tabs": []})) }
    });
    options.scoped_tokens = Some(tokens.clone());
    options.browser.off = true;
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "studio-owner".into();
    let studio = workspacer_hub::Hub::start(options).unwrap();
    let address = studio.ready().await.unwrap().unwrap();
    let hub = studio.handle();
    tokio::spawn(async move {
        while watches.recv().await.is_some() {
            let picture = json!({"seq": 1, "width": 1, "height": 1, "data": "/9j/"});
            let _ = hub.publish(Event::new("browser.frame.s1", "hub", picture));
        }
    });

    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    options.usage_poll_on_boot = Some(false);
    options.claude_hooks = false;
    let config = options.config_dir.clone();
    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    let long = Duration::from_secs(30);
    tokio::time::timeout(long, host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    until(&controller, long, "connected", |view| view.shell.connected).await;
    std::fs::write(config.join("studio.token"), &link.token).unwrap();
    let add = PeerAction::Add {
        name: "studio".into(),
        url: format!("http://{address}"),
        token_file: "studio.token".into(),
        dispatch: false,
    };
    let add = TopologyRequest::PeerAction(add);
    controller.command(Command::Request(add.into())).unwrap();
    let key = federation::qualify("studio", "s1");
    until(&controller, long, "listed", |view| {
        view.sessions.roster.iter().any(|s| s.id == key)
    })
    .await;

    let key = key.to_string();
    let watch = Browser::Watch {
        session: key.clone(),
        size: None,
        scale: 1.,
    };
    controller.command(Command::Browser(watch)).unwrap();
    let open = |view: &View| view.browser.browser(&key).is_some_and(|b| b.open);
    until(&controller, long, "its page", open).await;
    let feed = controller.views.borrow().browser.feed.clone();
    let picture = tokio::time::timeout(long, feed.next_frame(&key));
    picture.await.expect("its picture");

    for _ in 0..2 {
        auth::let_show_browsers(&tokens, &link.id(), false).unwrap();
        until(
            &controller,
            SOON,
            "the page goes, with the reason",
            |view| {
                let said = view.browser.refused.get(&key);
                !open(view) && said.is_some_and(|said| said.contains("does not show its browsers"))
            },
        )
        .await;
        auth::let_show_browsers(&tokens, &link.id(), true).unwrap();
        until(&controller, SOON, "the page is back", |view| {
            open(view) && view.browser.refused.is_empty()
        })
        .await;
        let picture = tokio::time::timeout(SOON, feed.next_frame(&key));
        picture.await.expect("its picture again");
    }
    drop(controller);
    drop(host);
    studio.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(root);
}
