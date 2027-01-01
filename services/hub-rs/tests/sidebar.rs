//! The hub's sidebar over the real bus: one list for every client, kept up by
//! `sidebar.changed`, with the view, the first tidy's answer and the cleared
//! children shared between them and kept across a restart.
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use workspacer_hub::{Hub, Options, client::Client, federation::Peer, protocol::Event};

fn options(dir: &std::path::Path) -> Options {
    let mut options = Options::default();
    options.data_dir = Some(dir.join("hub"));
    options.config_dir = Some(dir.join("config"));
    options.handler("sessions.snapshots", |_, _| async { Ok(json!([])) })
}

fn row(id: &str, parent: Option<&str>, mode: &str) -> Value {
    let mut row = json!({"sessionId":id,"mode":mode,"status":"active","cwd":"/w/shop",
        "label":id,"provider":"claude","toolCalls":3});
    if let Some(parent) = parent {
        row["parentSessionId"] = json!(parent);
    }
    row
}

async fn shutdown(hub: Hub) {
    tokio::task::spawn_blocking(move || hub.shutdown())
        .await
        .unwrap()
        .unwrap();
}

/// Read the sidebar until `ready` holds of it.
async fn sidebar(client: &Client, ready: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..200 {
        last = client.call("sidebar.get", json!({})).await.unwrap();
        if ready(&last) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the sidebar never got there: {last}");
}

#[tokio::test]
async fn one_sidebar_for_every_client() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let handle = hub.handle();
    let (client, other) = (
        Client::connect(&handle).await.unwrap(),
        Client::connect(&handle).await.unwrap(),
    );
    let mut events = client.events();
    client
        .topics(["sidebar.changed".into(), "sidebar.settingsChanged".into()].into())
        .await
        .unwrap();
    sidebar(&client, |doc| doc["loading"] != true).await;

    for row in [
        row("lead", None, "responding"),
        row("kid", Some("lead"), "input"),
    ] {
        let event = Event::new("sessions.snapshot", "brain", row);
        handle.publish_wait(event).await.unwrap();
    }
    let doc = sidebar(&client, |doc| doc["rows"].get("kid").is_some()).await;
    assert_eq!(doc["view"], "triage");
    assert_eq!(doc["sections"][0]["id"], "open");
    assert_eq!(
        doc["sections"][0]["lineages"][0]["rows"],
        json!([{"id":"lead","depth":0},{"id":"kid","depth":1}])
    );
    assert_eq!(doc["rows"]["kid"]["clear"], "session:kid");
    assert_eq!(doc["menuItems"]["archive"]["label"], "Archive");
    // Whoever holds this version is told so, not sent it again.
    let known = json!({"known": doc["version"]});
    let same = client.call("sidebar.get", known).await.unwrap();
    assert_eq!(same, json!({"version": doc["version"], "same": true}));

    // One client clears the finished child; both see it. An older app
    // still picks a view: it is kept for it, and the list stays the one.
    let keys = json!({"keys":["session:kid"]});
    other.call("sidebar.clear", keys).await.unwrap();
    let settings = client.call("sidebar.settings", json!({})).await.unwrap();
    assert_eq!(settings["view"], "triage", "what an older app is told");
    let set = json!({"view":"status"});
    other.call("sidebar.set", set).await.unwrap();
    let seen = tokio::time::timeout(Duration::from_secs(5), async {
        let (mut settings, mut list) = (Value::Null, Value::Null);
        while settings["view"] != "status" || list["total"] != 1 {
            let event = events.recv().await.unwrap();
            let data = event.data.unwrap_or_default();
            match event.topic.as_str() {
                "sidebar.settingsChanged" => settings = data,
                "sidebar.changed" => list = data,
                _ => {}
            }
        }
        list
    })
    .await
    .unwrap();
    assert!(seen["base"].as_i64() < seen["version"].as_i64());
    let doc = sidebar(&client, |doc| doc["total"] == 1).await;
    assert_eq!(doc["view"], "triage");
    assert!(doc["rows"].get("kid").is_none(), "{doc}");
    // An older client's own choice does not replace one already made.
    let late = json!({"view":"triage","ifUnset":true});
    client.call("sidebar.set", late).await.unwrap();
    let settings = client.call("sidebar.settings", json!({})).await.unwrap();
    assert_eq!(settings["view"], "status");
    assert!(settings["cleared"].get("session:kid").is_some());

    // The child works again: it comes back, and stays back.
    let mut busy = row("kid", Some("lead"), "responding");
    busy["toolCalls"] = json!(4);
    let event = Event::new("sessions.snapshot", "brain", busy);
    handle.publish_wait(event).await.unwrap();
    sidebar(&client, |doc| doc["rows"].get("kid").is_some()).await;
    let settings = client.call("sidebar.settings", json!({})).await.unwrap();
    assert!(settings["cleared"].get("session:kid").is_none());

    // Another client's bad write is refused, and says why.
    let wrong = json!({"view":"sideways"});
    assert!(other.call("sidebar.set", wrong).await.is_err());

    drop((client, other));
    shutdown(hub).await;
    let hub = Hub::start(options(dir.path())).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    let settings = client.call("sidebar.settings", json!({})).await.unwrap();
    assert_eq!(settings["view"], "status", "kept across a restart");
    drop(client);
    shutdown(hub).await;
}

/// A linked machine: its rows, and the parameters of every read of them.
#[derive(Clone, Default)]
struct Linked {
    rows: Arc<Mutex<Vec<Value>>>,
    reads: Arc<Mutex<Vec<Value>>>,
}
impl Linked {
    /// Its rows now, without an event that says so.
    fn holds(&self, rows: Vec<Value>) {
        *self.rows.lock().unwrap() = rows;
    }
    fn reads(&self) -> Vec<Value> {
        self.reads.lock().unwrap().clone()
    }
    /// The answer of `sessions.snapshots {view, known}`, as the session
    /// service gives it; the hash here is the row's own text.
    fn answer(&self, params: Value) -> Value {
        let (mut rows, mut same, mut hashes) = (vec![], vec![], json!({}));
        for row in self.rows.lock().unwrap().iter() {
            let id = row["sessionId"].as_str().unwrap();
            let hash = json!(row.to_string());
            if params["known"][id] == hash {
                same.push(id.to_owned());
            } else {
                hashes[id] = hash;
                rows.push(row.clone());
            }
        }
        self.reads.lock().unwrap().push(params);
        json!({"rows":rows,"same":same,"hashes":hashes})
    }
    /// It, and a hub linked to it, with a client of that hub.
    async fn linked(&self, dir: &std::path::Path) -> (Hub, Hub, Client) {
        let machine = self.clone();
        let mut remote = Options::default().handler("sessions.snapshots", move |_, params| {
            let reply = machine.answer(params);
            async move { Ok(reply) }
        });
        remote.listen = Some("127.0.0.1:0".parse().unwrap());
        remote.token = "link".into();
        let remote = Hub::start(remote).unwrap();
        let address = remote.ready().await.unwrap().unwrap();
        let mut options = options(dir);
        options.federation_peers = vec![Peer {
            name: "box".into(),
            url: format!("ws://{address}/bus"),
            token: "link".into(),
            dispatch: false,
        }];
        let hub = Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        let client = Client::connect(&hub.handle()).await.unwrap();
        for _ in 0..400 {
            let peers = client.call("federation.peers", json!({})).await.unwrap();
            if peers[0]["connected"] == true {
                // And the sidebar has heard of it.
                tokio::time::sleep(Duration::from_millis(500)).await;
                return (remote, hub, client);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no link");
    }
}

/// What a link publishes when events were lost on it.
async fn lost_events(hub: &Hub) {
    let data = json!({"peer":"box","resync":true});
    let event = Event::new("hub.peer.connected", "federation", data);
    hub.handle().publish_wait(event).await.unwrap();
}

#[tokio::test]
async fn a_linked_machine_is_read_only_for_a_client_that_looks() {
    let dir = tempfile::tempdir().unwrap();
    let machine = Linked::default();
    let (busy, calm) = (row("busy", None, "responding"), row("calm", None, "input"));
    machine.holds(vec![busy, calm.clone()]);
    let (remote, hub, client) = machine.linked(dir.path()).await;
    // Neither a new link nor lost events read it while nobody looks.
    lost_events(&hub).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(machine.reads(), Vec::<Value>::new());

    // Somebody looks: every row once, without the detail no row here shows.
    let works = |doc: &Value, id: &str| doc["rows"][id]["working"] == true;
    let holds = |doc: &Value, id: &str| doc["rows"].get(id).is_some();
    let doc = sidebar(&client, |doc| works(doc, "busy")).await;
    assert!(holds(&doc, "calm") && !works(&doc, "calm"), "{doc}");
    assert_eq!(machine.reads(), [json!({"view":"fleet","known":{}})]);

    // Read again after a loss: what is still held is named, and stays.
    lost_events(&hub).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let reads = machine.reads();
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert_eq!(reads[1]["known"].as_object().unwrap().len(), 2);
    let doc = sidebar(&client, |_| true).await;
    assert!(works(&doc, "busy") && holds(&doc, "calm"), "{doc}");

    // `calm` starts a turn, which an event says, and ends it, which one would
    // have said had there been room. Its row is again what it was when last
    // read: a read that claimed to hold that would leave it working for good.
    let started = Event::new(
        "sessions.snapshot",
        "brain",
        row("calm", None, "responding"),
    );
    remote.handle().publish_wait(started).await.unwrap();
    sidebar(&client, |doc| works(doc, "calm")).await;
    lost_events(&hub).await;
    sidebar(&client, |doc| !works(doc, "calm")).await;
    let last = machine.reads().pop().unwrap();
    assert!(last["known"].get("calm").is_none(), "{last}");
    assert!(last["known"].get("busy").is_some(), "{last}");

    // A row it no longer lists leaves.
    machine.holds(vec![calm]);
    lost_events(&hub).await;
    sidebar(&client, |doc| !holds(doc, "busy") && holds(doc, "calm")).await;
    drop(client);
    shutdown(hub).await;
    shutdown(remote).await;
}

/// A linked machine's session is pinned and set aside in this hub's list, and
/// comes back when it asks, whether or not anybody looks.
#[tokio::test]
async fn a_linked_machines_session_is_placed_here_and_comes_back_when_it_asks() {
    let dir = tempfile::tempdir().unwrap();
    let machine = Linked::default();
    let kid = |mode| {
        let mut row = row("kid", Some("lead"), mode);
        row["pendingApproval"] = Value::Null;
        row
    };
    machine.holds(vec![row("lead", None, "input"), kid("responding")]);
    let (remote, hub, client) = machine.linked(dir.path()).await;
    let lead = || json!({"sessionId":"hub:box/lead"});
    let section = |doc: &Value| doc["sections"][0]["id"].clone();
    let doc = sidebar(&client, |doc| doc["rows"].get("lead").is_some()).await;
    let offers = doc["rows"]["lead"]["menu"].as_array().unwrap();
    assert!(offers.contains(&json!("done")) && offers.contains(&json!("pin")));

    client.call("sessionTriage.pin", lead()).await.unwrap();
    sidebar(&client, |doc| section(doc) == "pinned").await;
    client.call("sessionTriage.unpin", lead()).await.unwrap();
    client.call("sessionTriage.done", lead()).await.unwrap();
    sidebar(&client, |doc| section(doc) == "done").await;

    // Its worker asks, which only a read after a loss says.
    let mut asks = kid("input");
    asks["pendingApproval"] = json!({"toolName":"Bash"});
    machine.holds(vec![row("lead", None, "input"), asks.clone()]);
    lost_events(&hub).await;
    sidebar(&client, |doc| section(doc) == "open").await;

    // And the same when an event says it.
    machine.holds(vec![row("lead", None, "input"), kid("responding")]);
    lost_events(&hub).await;
    sidebar(&client, |doc| doc["rows"]["kid"]["working"] == true).await;
    client.call("sessionTriage.done", lead()).await.unwrap();
    sidebar(&client, |doc| section(doc) == "done").await;
    let event = Event::new("sessions.snapshot", "brain", asks);
    remote.handle().publish_wait(event).await.unwrap();
    sidebar(&client, |doc| section(doc) == "open").await;

    // And when a worker started during the loss asks.
    machine.holds(vec![row("lead", None, "input")]);
    lost_events(&hub).await;
    sidebar(&client, |doc| doc["rows"].get("kid").is_none()).await;
    client.call("sessionTriage.done", lead()).await.unwrap();
    sidebar(&client, |doc| section(doc) == "done").await;
    let mut new = row("new", Some("lead"), "input");
    new["pendingApproval"] = json!({"toolName":"Bash"});
    machine.holds(vec![new, row("lead", None, "input")]);
    lost_events(&hub).await;
    sidebar(&client, |doc| section(doc) == "open").await;
    drop(client);
    shutdown(hub).await;
    shutdown(remote).await;
}

/// A linked turn's end is told though nobody looks: as an event says it, and
/// when that event is lost. What was idle when first seen, or opened since, is
/// not.
#[tokio::test]
async fn a_linked_turn_that_ends_unheard_is_marked_finished() {
    let dir = tempfile::tempdir().unwrap();
    let machine = Linked::default();
    let rows = |mode| vec![row("long", None, mode), row("old", None, "input")];
    machine.holds(rows("responding"));
    let (remote, hub, client) = machine.linked(dir.path()).await;
    let unseen = async || {
        let document = client.call("sessionSeen.get", json!({})).await.unwrap();
        let ids = document["unseen"].as_object().unwrap().keys().cloned();
        ids.collect::<Vec<_>>()
    };
    let publish = async |mode| {
        let row = Event::new("sessions.snapshot", "brain", row("long", None, mode));
        remote.handle().publish_wait(row).await.unwrap();
    };
    publish("responding").await;
    publish("input").await;
    let marked = async || {
        for _ in 0..200 {
            if unseen().await == ["hub:box/long"] {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("marked: {:?}", unseen().await);
    };
    marked().await;
    let opened = json!({"sessionId":"hub:box/long"});
    client
        .call("sessionSeen.mark", opened.clone())
        .await
        .unwrap();

    // Another turn, whose end is lost.
    publish("responding").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    machine.holds(rows("input"));
    lost_events(&hub).await;
    marked().await;
    client.call("sessionSeen.mark", opened).await.unwrap();
    lost_events(&hub).await;
    sidebar(&client, |doc| doc["rows"].get("old").is_some()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(unseen().await, Vec::<String>::new());
    drop(client);
    shutdown(hub).await;
    shutdown(remote).await;
}

/// The native app draws its own list and never reads this one, but clears
/// through it: the clear is judged by rows that must be read first.
#[tokio::test]
async fn a_clear_reads_the_machine_it_names_even_when_nobody_looks() {
    let dir = tempfile::tempdir().unwrap();
    let machine = Linked::default();
    let kid = row("kid", Some("lead"), "input");
    machine.holds(vec![row("lead", None, "responding"), kid]);
    let (remote, hub, client) = machine.linked(dir.path()).await;
    // One of this hub's own leaves the machine alone.
    let own = json!({"keys":["session:kid"]});
    client.call("sidebar.clear", own).await.unwrap();
    assert_eq!(machine.reads().len(), 0);
    let keys = json!({"keys":["session:hub:box/kid"]});
    let settings = client.call("sidebar.clear", keys).await.unwrap();
    let cleared = settings["cleared"].get("session:hub:box/kid");
    assert!(cleared.is_some(), "{settings}");
    assert_eq!(machine.reads().len(), 1);
    drop(client);
    shutdown(hub).await;
    shutdown(remote).await;
}
