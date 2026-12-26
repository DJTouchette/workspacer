//! An MCP question on a PTY Claude session, end to end through the real
//! embedded engine, the hub's `sessions.answer` and an inert WS wrapper. Its own
//! test binary: one embedded engine may run per process.
use base64::Engine;
use claudemon::{
    daemon::{
        ServeConfig,
        embedded::{Command, EmbeddedDaemon, Options as EngineOptions},
    },
    protocol::WrapperMessage,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::time::Duration;
use workspacer_hub::{Hub, Options, client::Client};

/// An MCP server's question on a PTY Claude session reaches the engine as the
/// CLI's `Elicitation` hook, which the engine holds open while the question
/// card is up. `sessions.answer` must answer that card structurally — the hook
/// returns the answer to the CLI — and type nothing into the terminal: the old
/// PTY path typed `prod⏎3⏎Submit⏎` as prompts (seen live against claude
/// 2.1.332) and left the MCP server waiting.
#[tokio::test]
async fn an_mcp_question_on_a_pty_session_is_answered_through_its_hook() {
    let _engine = crate::ENGINE.lock().await;
    let root = tempfile::tempdir().unwrap();
    let mut engine = EmbeddedDaemon::start_with_options(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: root.path().join("engine.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
    )
    .unwrap();
    let ready = engine.ready().await.unwrap();
    let owned = engine.client();
    let (mut wrapper, _) = tokio_tungstenite::connect_async_with_config(
        format!("ws://{}/wrapper/elicit-fixture", ready.api_addr),
        None,
        true,
    )
    .await
    .unwrap();
    wrapper
        .send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::to_string(&WrapperMessage::Register {
                session_id: "elicit-fixture".into(),
                cwd: root.path().to_string_lossy().into_owned(),
                argv: vec!["inert-fixture".into()],
                cols: 80,
                rows: 24,
            })
            .unwrap(),
        ))
        .await
        .unwrap();
    let get = || {
        owned.request(Command::Request {
            method: "GET".into(),
            path: "/sessions/elicit-fixture".into(),
            payload: None,
        })
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        while get().await.is_err() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut options = Options::default();
    options.engine = Some(owned.clone());
    options.data_dir = Some(root.path().join("hub"));
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let bus = Client::connect(&hub.handle()).await.unwrap();

    // The hook payload claude 2.1.332 posted (session id and paths changed).
    let hook = json!({"session_id":"elicit-fixture","cwd":root.path(),"hook_event_name":"Elicitation",
        "mcp_server_name":"demo","message":"Pick deployment settings","mode":"form",
        "requested_schema":{"type":"object","properties":{
            "env":{"type":"string","title":"Environment","enum":["staging","prod"]},
            "replicas":{"type":"integer","title":"Replicas","minimum":1,"maximum":9},
            "dry_run":{"type":"boolean","title":"Dry run"},
            "note":{"type":"string","title":"Note"}},"required":["env","replicas"]}});
    let url = format!("http://{}/hook", ready.hook_addr);
    let held = tokio::task::spawn_blocking(move || {
        reqwest::blocking::Client::new()
            .post(url)
            .json(&hook)
            .timeout(Duration::from_secs(20))
            .send()
            .unwrap()
            .json::<serde_json::Value>()
            .unwrap()
    });
    let card = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let row = get().await.unwrap();
            if row["mode"] == "question" {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(card["transport"], "pty");
    let request_id = card["pending"]["raw"]["pending_id"].as_str().unwrap();
    bus.call(
        "sessions.answer",
        json!({"sessionId":"elicit-fixture","requestId":request_id,
            "answers":["prod","3","","","Submit"],
            "answerKinds":["option","text","text","text","option"]}),
    )
    .await
    .unwrap();
    assert_eq!(
        held.await.unwrap(),
        json!({"hookSpecificOutput":{"hookEventName":"Elicitation","action":"accept",
            "content":{"env":"prod","replicas":3}}})
    );
    // Nothing was typed into the terminal before this marker.
    bus.call(
        "sessions.answer",
        json!({"sessionId":"elicit-fixture","text":"delivery-marker"}),
    )
    .await
    .unwrap();
    let typed = tokio::time::timeout(Duration::from_secs(3), async {
        let mut typed = Vec::new();
        loop {
            let frame = wrapper.next().await.unwrap().unwrap();
            if let Ok(WrapperMessage::Input { bytes }) =
                serde_json::from_str::<WrapperMessage>(frame.to_text().unwrap_or(""))
            {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(bytes)
                    .unwrap();
                if bytes == b"delivery-marker\r" {
                    break typed;
                }
                typed.push(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    })
    .await
    .unwrap();
    assert!(typed.is_empty(), "typed into the PTY: {typed:?}");
    bus.close();
    wrapper.close(None).await.unwrap();
    hub.shutdown().unwrap();
    engine.shutdown().await.unwrap();
}
