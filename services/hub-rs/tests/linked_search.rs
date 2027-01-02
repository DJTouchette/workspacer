//! `sessions.search` and `sessions.history` over the linked machines: one that
//! is slow, off or of an older release neither holds up nor breaks the rest.
use claudemon::daemon::{ServeConfig, embedded::Options as EngineOptions};
use claudemon::session::conversation::{ConversationItem, ConversationStore};
use claudemon::session::{Provider, SessionMode, SessionState};
use claudemon::store::{Db, chats, history::HistoryFacts};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{path::Path, sync::Arc, time::Duration};
use workspacer_hub::{
    Hub, Options, Status,
    auth::{self, Scope},
    backend::Backend,
    client::Client,
    federation::Peer,
};

const LONG: Duration = Duration::from_secs(30);

/// Stopped sessions with a saved chat of one message, as an engine leaves them.
fn saved(state: &Path, sessions: &[(&str, &str, i64)]) {
    let db = Db::open(state).unwrap();
    let conv = ConversationStore::new();
    conv.save_chats_in(&chats::beside(state), &db);
    for (id, text, at) in sessions {
        let at = time::OffsetDateTime::from_unix_timestamp(*at).unwrap();
        let mut row = SessionState::new((*id).into(), Some("/work".into()));
        row.mode = SessionMode::Stopped;
        row.provider = Provider::OpenCode;
        row.updated_at = at;
        db.record_history(&[(HistoryFacts::from_state(&row), true)])
            .unwrap();
        conv.open_chat(id, "opencode", Some("/work"), None);
        conv.push(
            id,
            vec![ConversationItem::UserMessage {
                text: (*text).into(),
                uuid: None,
                receipt_uuid: None,
                message_id: None,
                timestamp: at
                    .format(&time::format_description::well_known::Rfc3339)
                    .ok(),
            }],
        );
    }
    conv.close_chats(false, LONG);
}

fn rfc(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .unwrap()
        .to_rfc3339()
}

async fn machine(options: Options) -> (Hub, String) {
    let mut options = options;
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "linked".into();
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    (hub, format!("ws://{address}/bus"))
}

fn link(name: &str, url: &str) -> Peer {
    Peer {
        name: name.into(),
        url: url.into(),
        token: "linked".into(),
        dispatch: false,
    }
}

/// History of a machine: a row every ten seconds from `newest` down.
fn rows(newest: i64, count: i64, params: &Value) -> Value {
    let from = params["cursor"].as_str().map(|cursor| {
        let (at, _) = cursor.split_once(':').unwrap();
        at.parse::<i64>().unwrap()
    });
    let limit = params["limit"].as_u64().unwrap() as usize;
    let all = (0..count).map(|n| newest - 10 * n);
    let mut left = all.filter(|at| from.is_none_or(|from| *at < from));
    let page: Vec<i64> = left.by_ref().take(limit).collect();
    let mut reply = json!({"sessions": page.iter().map(|at| json!({
        "sessionId": format!("far-{at}"), "updatedAt": at * 1000})).collect::<Vec<_>>()});
    if left.next().is_some() {
        let at = page.last().unwrap();
        reply["next"] = format!("{at}:far-{at}").into();
    }
    reply
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_linked_machine_is_asked_and_named_and_none_holds_up_the_rest() {
    let _engine = crate::ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["home", "config"] {
        std::fs::create_dir(root.join(folder)).unwrap();
    }
    let now = chrono::Utc::now().timestamp();
    saved(
        &root.join("state.db"),
        &[
            ("home-new", "the walrus here", now - 60),
            ("home-old", "nothing much", now - 95),
        ],
    );

    // A machine of this release, with more than one page of each. It
    // does not always answer for its second one.
    let is_busy = Arc::new(AtomicBool::new(true));
    let studio_is_busy = is_busy.clone();
    let (studio, studio_url) = machine(
        Options::default()
            .handler("sessions.search", move |caller, params| { let is_busy = studio_is_busy.clone(); async move {
                anyhow::ensure!(caller.federated, "it is asked as a linked machine");
                if params["cursor"] == "studio-2" {
                    anyhow::ensure!(!is_busy.load(Ordering::Relaxed), "it is busy");
                    return Ok(
                        json!({"results": [{"session_id": "far-2", "kind": "assistant",
                        "snippet": "a walrus", "rank": 1.0}], "machines": []}),
                    );
                }
                let limit = &params["limit"];
                anyhow::ensure!(
                    params == json!({"query": "walrus", "limit": limit}),
                    "{params}"
                );
                Ok(
                    json!({"results": [{"session_id": "far-1", "kind": "user", "snippet": "walrus",
                    "rank": 99.0, "hub": "somebody else"}], "next": "studio-2",
                    "truncated": true, "machines": [],
                    "incomplete": {"chats": 3, "importing": false}}),
                )
            }})
            .handler("sessions.history", move |_, params| async move {
                Ok(rows(now, 25, &params))
            }),
    )
    .await;
    // An older one: it finds what tools answered too, and does not say how good
    // a match is.
    let (attic, attic_url) = machine(
        Options::default()
            .handler("sessions.search", move |_, _| async move {
                Ok(json!({"results": [
                    {"session_id": "attic-1", "kind": "user", "snippet": "a walrus of old",
                    "timestamp": rfc(now - 400 * 86_400)},
                    {"session_id": "attic-2", "kind": "result", "snippet": "walrus.txt",
                    "timestamp": rfc(now)}], "truncated": true}))
            })
            .handler("sessions.history", move |_, params| async move {
                Ok(rows(now - 5, 2, &params))
            }),
    )
    .await;
    // One from before there was a search.
    let (cellar, cellar_url) = machine(Options::default()).await;
    // One that never answers.
    let (snail, snail_url) = machine(
        Options::default()
            .handler("sessions.search", |_, _| std::future::pending())
            .handler("sessions.history", |_, _| std::future::pending()),
    )
    .await;

    let mut options = Options::default();
    options.token = "owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.config_dir = Some(root.join("config"));
    options.peers_file = Some(root.join("config/peers.json"));
    options.data_dir = Some(root.join("data"));
    options.home_dir = Some(root.join("home"));
    options.federation_peers = vec![
        link("studio", &studio_url),
        link("attic", &attic_url),
        link("cellar", &cellar_url),
        link("snail", &snail_url),
        link("barn", "ws://127.0.0.1:1/bus"),
    ];
    let backend = Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: root.join("state.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap();
    let address = backend.handle().ready().await.unwrap().unwrap();
    let bus = format!("ws://{address}/bus");
    let client = Client::connect_remote(&bus, "owner").await.unwrap();
    let call = async |method: &str, params: Value| client.call(method, params).await.unwrap();
    tokio::time::timeout(LONG, async {
        loop {
            let peers = call("federation.peers", json!({})).await;
            let on = |peer: &&Value| peer["connected"] == true;
            if peers.as_array().unwrap().iter().filter(on).count() == 4 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    let state = |reply: &Value, hub: &str| {
        let machines = reply["machines"].as_array().unwrap();
        let machine = machines.iter().find(|machine| machine["hub"] == hub);
        machine.unwrap_or_else(|| panic!("{hub}: {reply}"))["state"].clone()
    };
    let ids = |reply: &Value, list: &str, id: &str| -> Vec<(String, Option<String>)> {
        let rows = reply[list].as_array().unwrap().iter();
        rows.map(|row| {
            let hub = row["hub"].as_str().map(str::to_owned);
            (row[id].as_str().unwrap().to_owned(), hub)
        })
        .collect()
    };
    let of = |id: &str, hub: &str| (id.to_owned(), Some(hub.to_owned()));

    // Asked for itself, this machine answers at once, and names the others.
    let asked = std::time::Instant::now();
    let here = call("sessions.search", json!({"query": "walrus", "limit": 5})).await;
    assert!(asked.elapsed() < Duration::from_secs(2));
    let home = ("home-new".to_owned(), None);
    assert_eq!(ids(&here, "results", "session_id"), [home.clone()]);
    for hub in ["studio", "attic", "cellar", "snail", "barn"] {
        assert_eq!(state(&here, hub), "unasked");
    }

    let everywhere = json!({"query": "walrus", "limit": 5, "linked": true});
    let asked = std::time::Instant::now();
    let all = call("sessions.search", everywhere.clone()).await;
    assert!(
        asked.elapsed() < Duration::from_secs(8),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(
        ids(&all, "results", "session_id"),
        [of("far-1", "studio"), home, of("attic-1", "attic")]
    );
    let states = ["studio", "attic", "cellar", "snail", "barn"].map(|hub| state(&all, hub));
    assert_eq!(states, ["ok", "partly", "old", "slow", "off"]);
    assert_eq!(all["truncated"], true);
    assert_eq!(all["machines"][0]["incomplete"]["chats"], 3, "{all}");
    let mut second = everywhere.clone();
    second["cursor"] = all["next"].clone();
    // Asked again and again, but not for ever.
    for misses in 1..=3 {
        let missed = call("sessions.search", second.clone()).await;
        assert_eq!(state(&missed, "studio"), "failed");
        assert_eq!(missed["results"], json!([]));
        second["cursor"] = missed["next"].clone();
        assert_eq!(second["cursor"].is_null(), misses == 3);
    }
    second["cursor"] = all["next"].clone();
    let missed = call("sessions.search", second.clone()).await;
    is_busy.store(false, Ordering::Relaxed);
    second["cursor"] = missed["next"].clone();
    let asked = std::time::Instant::now();
    let second = call("sessions.search", second).await;
    assert_eq!(
        state(&second, "studio"),
        "ok",
        "asked again for what it missed"
    );
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "the snail had its time"
    );
    assert_eq!(state(&second, "barn"), "off", "said with each page");
    assert_eq!(
        ids(&second, "results", "session_id"),
        [of("far-2", "studio")]
    );
    assert_eq!(
        (&second["truncated"], second.get("next")),
        (&json!(false), None)
    );

    // One at a time, the best of all machines.
    let (mut one_by_one, mut cursor) = (Vec::new(), Value::Null);
    while one_by_one.is_empty() || !cursor.is_null() {
        let params = json!({"query": "walrus", "limit": 1, "linked": true, "cursor": cursor});
        let page = call("sessions.search", params).await;
        assert_eq!(page["results"].as_array().unwrap().len(), 1, "{page}");
        one_by_one.extend(ids(&page, "results", "session_id"));
        cursor = page["next"].clone();
        if one_by_one.len() == 1 {
            let at: Value = serde_json::from_str(cursor.as_str().unwrap()).unwrap();
            let home = at[""].as_str().unwrap();
            assert!(
                !home.is_empty(),
                "nothing of it was shown, yet it began: {at}"
            );
        }
    }
    let home = ("home-new".to_owned(), None);
    assert_eq!(
        one_by_one,
        [of("far-1", "studio"), home, of("far-2", "studio")],
        "the older release has no pages"
    );

    // Every row once, the newest first, over the pages.
    let (mut seen, mut cursor) = (Vec::new(), Value::Null);
    let mut pages = 0;
    loop {
        let params = json!({"limit": 4, "linked": true, "cursor": cursor});
        let page = call("sessions.history", params).await;
        for row in page["sessions"].as_array().unwrap() {
            let at = row["updatedAt"].as_i64().unwrap();
            seen.push((at, row["hub"].as_str().unwrap_or_default().to_owned()));
        }
        pages += 1;
        assert!(pages < 20);
        cursor = page["next"].clone();
        if cursor.is_null() {
            break;
        }
    }
    let count = |hub: &str| seen.iter().filter(|(_, of)| of == hub).count();
    assert_eq!([count("studio"), count("attic"), count("")], [25, 2, 2]);
    assert!(seen.is_sorted_by(|a, b| a.0 >= b.0), "{seen:?}");

    // One that is unlinked between two pages is named from then on.
    std::fs::write(root.join("config/shed.token"), "linked").unwrap();
    let shed = json!({"name": "shed", "url": studio_url, "tokenFile": "shed.token"});
    call("federation.addPeer", shed).await;
    let mut params = json!({"query": "walrus", "limit": 2, "linked": true});
    let page = tokio::time::timeout(LONG, async {
        loop {
            let page = call("sessions.search", params.clone()).await;
            if state(&page, "shed") == "ok" {
                return page;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    call("federation.removePeer", json!({"name": "shed"})).await;
    params["cursor"] = page["next"].clone();
    while !params["cursor"].is_null() {
        let page = call("sessions.search", params.clone()).await;
        assert_eq!(state(&page, "shed"), "unlinked");
        params["cursor"] = page["next"].clone();
    }

    for bad in [
        json!({"linked": 1}),
        json!({"linked": true, "cursor": "12:x"}),
    ] {
        let mut params = json!({"query": "walrus"});
        params
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(
            client.call("sessions.search", params).await.is_err(),
            "{bad}"
        );
    }

    // A linked machine gets what is here, and not through here what is
    // elsewhere.
    let mut options = Options::default();
    let mut peer = link("near", &bus);
    peer.token = "owner".into();
    options.federation_peers = vec![peer];
    let other = Hub::start(options).unwrap();
    other.ready().await.unwrap();
    let guest = Arc::new(Client::connect(&other.handle()).await.unwrap());
    let reply = tokio::time::timeout(LONG, async {
        loop {
            let reply = guest.call("hub:near/sessions.search", everywhere.clone());
            if let Ok(reply) = reply.await {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(ids(&reply, "results", "session_id").len(), 1);
    assert_eq!(reply["machines"], json!([]));

    client.close();
    backend.shutdown().await.unwrap();
    for hub in [other, studio, attic, cellar, snail] {
        let _ = hub.shutdown();
    }
}

/// The assistant's tools over a real engine: a chat that is long stopped is
/// found and read, its own from before a reset too. Deleting a chat leaves
/// what it noted, and no other machine's assistant hears what was said.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_assistant_finds_what_was_said_in_saved_chats() {
    let _engine = crate::ENGINE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["home", "config", "data"] {
        std::fs::create_dir(root.join(folder)).unwrap();
    }
    let now = chrono::Utc::now().timestamp();
    let launch = "We launch the walrus on Friday.";
    saved(
        &root.join("state.db"),
        &[
            ("work", launch, now - 400 * 86_400),
            ("juno-before", "Ask me about the walrus tomorrow.", now - 90),
            ("other", "nothing much", now - 95),
        ],
    );
    // The hub knows its assistant's conversation by this record.
    let record = json!({"sessionId": "juno", "provider": "claude"});
    std::fs::write(root.join("data/lookout.json"), record.to_string()).unwrap();
    let tokens = root.join("tokens.json");

    let mut options = Options::default();
    options.token = "owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.scoped_tokens = Some(tokens.clone());
    options.config_dir = Some(root.join("config"));
    options.data_dir = Some(root.join("data"));
    options.home_dir = Some(root.join("home"));
    let hooks = {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        free.local_addr().unwrap().port()
    };
    let backend = Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: hooks,
            api_port: 0,
            db_path: root.join("state.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap();
    // The assistant's session runs: the hub drops the credential of one that
    // does not.
    let began = json!({"hook_event_name": "SessionStart", "session_id": "juno",
        "cwd": root.join("home")});
    let http = reqwest::Client::new();
    let hook = http.post(format!("http://127.0.0.1:{hooks}/hook"));
    let began = hook.json(&began).send().await.unwrap();
    began.error_for_status().unwrap();
    let juno = auth::mint(&tokens, Scope::Operator, "session:juno").unwrap();
    auth::update_records(&tokens, |records| {
        let own = &mut records.last_mut().unwrap().metadata;
        own.insert("lookout".into(), json!(true));
        Ok(())
    })
    .unwrap();
    let bus = backend.handle().ready().await.unwrap().unwrap();
    let Status::Ready {
        mcp_address: Some(mcp),
        ..
    } = *backend.handle().status().borrow()
    else {
        panic!("its tools are not served");
    };
    let client = Client::connect_remote(&format!("ws://{bus}/bus"), "owner")
        .await
        .unwrap();
    let rpc = async |method: &str, params: Value| -> Value {
        let request = http
            .post(format!("http://{mcp}/mcp"))
            .bearer_auth(&juno.token)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
        let answer = request.send().await.unwrap().text().await.unwrap();
        serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"))
    };
    let tool = async |name: &str, arguments: Value| -> Value {
        let answer = rpc("tools/call", json!({"name": name, "arguments": arguments})).await;
        let text = answer["result"]["content"][0]["text"].as_str();
        serde_json::from_str(text.unwrap_or_else(|| panic!("{answer}"))).unwrap_or(answer)
    };
    let found = async || -> Vec<String> {
        let answer = tool("search_conversations", json!({"query": "walrus"})).await;
        let results = answer["results"].as_array();
        let results = results.unwrap_or_else(|| panic!("{answer}")).iter();
        let mut ids: Vec<String> = results
            .map(|hit| hit["session_id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    };

    assert_eq!(found().await, ["juno-before", "work"]);
    let narrow = json!({"sessionId": "work", "textOnly": true, "limit": 3});
    let read = tool("get_conversation", narrow).await;
    assert!(read.to_string().contains(launch), "{read}");

    // What was said is no note, and what is noted outlives the chat.
    let topic = json!({"topic": "walrus"});
    let none = tool("lookout_recall", topic.clone()).await;
    assert_eq!(none["notes"], json!([]), "{none}");
    let note = json!({"kind": "decision", "key": "walrus", "text": "The walrus goes on Friday."});
    tool("lookout_note", note).await;
    let peer = client.call("lookout.ask", json!({"question": "walrus"}));
    let peer = peer.await.unwrap();
    assert_eq!(peer["notes"].as_array().unwrap().len(), 1, "{peer}");
    assert!(!peer.to_string().contains(launch), "{peer}");
    let delete = json!({"sessionId": "work"});
    client.call("sessions.forget", delete).await.unwrap();
    assert_eq!(found().await, ["juno-before"]);
    let kept = tool("lookout_recall", topic).await;
    assert_eq!(kept["notes"].as_array().unwrap().len(), 1, "{kept}");

    backend.shutdown().await.unwrap();
}
