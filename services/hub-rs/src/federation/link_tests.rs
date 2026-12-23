//! A link over a network that misbehaves, and to hubs older than this one.
use super::*;
use crate::{Hub, Options};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;

const QUICK: Patience = Patience {
    ping: Duration::from_millis(150),
    silent: Duration::from_millis(600),
};

/// The network between two machines: it counts what the peer sends, and can
/// go dead the way a sleeping laptop does, closing nothing.
struct Network {
    address: std::net::SocketAddr,
    from_peer: Arc<AtomicU64>,
    dead: tokio::sync::watch::Sender<bool>,
}
impl Network {
    async fn to(peer: std::net::SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (dead, _) = tokio::sync::watch::channel(false);
        let from_peer = Arc::new(AtomicU64::new(0));
        let (switch, counted) = (dead.clone(), from_peer.clone());
        tokio::spawn(async move {
            while let Ok((near, _)) = listener.accept().await {
                let far = TcpStream::connect(peer).await.unwrap();
                let (near_in, near_out) = near.into_split();
                let (far_in, far_out) = far.into_split();
                let unread = Arc::new(AtomicU64::new(0));
                tokio::spawn(carry(near_in, far_out, unread, switch.subscribe()));
                tokio::spawn(carry(far_in, near_out, counted.clone(), switch.subscribe()));
            }
        });
        Self {
            address,
            from_peer,
            dead,
        }
    }
}
async fn carry(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    count: Arc<AtomicU64>,
    mut dead: tokio::sync::watch::Receiver<bool>,
) {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        // A connection the network lost stays lost, still open at both ends.
        tokio::select! {
            biased;
            _ = async { dead.wait_for(|dead| *dead).await.map(drop) } => {
                std::future::pending::<()>().await
            }
            read = from.read(&mut buffer) => {
                let Ok(read @ 1..) = read else { return };
                count.fetch_add(read as u64, Ordering::SeqCst);
                if to.write_all(&buffer[..read]).await.is_err() { return; }
            }
        }
    }
}

async fn peer_hub() -> (Hub, std::net::SocketAddr) {
    let mut options = Options::default()
        .handler("fixture.hang", |_, _| async {
            std::future::pending::<Result<Value>>().await
        })
        .handler("fixture.echo", |_, params| async move { Ok(params) });
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.token = "link".into();
    let hub = Hub::start(options).unwrap();
    let address = hub.ready().await.unwrap().unwrap();
    (hub, address)
}
async fn linked(address: std::net::SocketAddr) -> (Hub, Manager, Client) {
    let hub = Hub::start(Options::default()).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    client
        .topics(["sessions.*".into(), "hub.peer.*".into()].into())
        .await
        .unwrap();
    let peer = Peer {
        name: "laptop".into(),
        // Parameters a person wrote never shadow the link's own.
        url: format!("ws://{address}/bus?z=none&rows=fleet"),
        token: "link".into(),
        dispatch: false,
    };
    let manager = Manager::start_with(hub.handle(), vec![peer], QUICK).unwrap();
    connected(&manager, true, Duration::from_secs(5)).await;
    (hub, manager, client)
}
/// The peer has read all the link said first, its topics among it.
async fn settled(manager: &Manager) {
    manager
        .forward("laptop", "fixture.echo", json!({}))
        .await
        .unwrap();
}
async fn connected(manager: &Manager, wanted: bool, within: Duration) {
    tokio::time::timeout(within, async {
        while manager.peers()[0].connected != wanted {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the link did not become connected={wanted}"));
}
async fn event(
    events: &mut tokio::sync::broadcast::Receiver<Event>,
    topic: &str,
    within: Duration,
) -> Event {
    tokio::time::timeout(within, async {
        loop {
            let event = events.recv().await.unwrap();
            if event.topic == topic {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {topic}"))
}

#[tokio::test]
async fn a_peer_that_goes_silent_is_dropped_its_calls_fail_and_it_comes_back() {
    let (remote, address) = peer_hub().await;
    let network = Network::to(address).await;
    let (local, mut manager, client) = linked(network.address).await;
    let mut events = client.events();
    // Quiet but answering is not dead: pings keep it, and move lastSeen.
    let before = manager.peers()[0].last_seen;
    tokio::time::sleep(QUICK.silent * 3).await;
    assert!(manager.peers()[0].connected);
    assert!(manager.peers()[0].last_seen > before);

    let routes = manager.routes();
    let hanging =
        tokio::spawn(async move { routes.forward("laptop", "fixture.hang", json!({})).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    network.dead.send_replace(true);
    let died = Instant::now();
    let died_at = chrono::Utc::now().timestamp_millis();
    let error = tokio::time::timeout(Duration::from_secs(3), hanging)
        .await
        .expect("the call in flight fails with the link")
        .unwrap()
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("stopped answering"),
        "{error:#}"
    );
    // A ping sent just before may be the one that went unanswered.
    let least = QUICK.silent - QUICK.ping - Duration::from_millis(50);
    assert!(died.elapsed() >= least, "too hasty");
    event(&mut events, "hub.peer.disconnected", Duration::from_secs(1)).await;
    let info = &manager.peers()[0];
    assert!(!info.connected);
    assert!(
        info.last_seen <= died_at + 50,
        "{} {died_at}",
        info.last_seen
    );
    // Later calls are refused at once.
    let asked = Instant::now();
    let later = manager.forward("laptop", "fixture.echo", json!({})).await;
    assert!(later.is_err());
    assert!(asked.elapsed() < Duration::from_millis(100));

    network.dead.send_replace(false);
    connected(&manager, true, Duration::from_secs(12)).await;
    let echoed = manager.forward("laptop", "fixture.echo", json!({"a":1}));
    assert_eq!(echoed.await.unwrap(), json!({"a":1}));
    manager.shutdown().await;
    local.shutdown().unwrap();
    remote.shutdown().unwrap();
}

#[tokio::test]
async fn pings_are_not_activity_at_the_peer_so_it_can_still_sleep() {
    let (remote, address) = peer_hub().await;
    let network = Network::to(address).await;
    let (local, mut manager, _client) = linked(network.address).await;
    settled(&manager).await;
    let link = || async {
        let clients = remote.handle().quiescence_clients().await.unwrap();
        let network: Vec<_> = clients.into_iter().filter(|c| !c.internal).collect();
        assert_eq!(network.len(), 1);
        (network[0].activity_seq, network[0].idle_active_ms)
    };
    let before = link().await;
    let (heard, bytes) = (
        manager.peers()[0].last_seen,
        network.from_peer.load(Ordering::SeqCst),
    );
    tokio::time::sleep(QUICK.ping * 8).await;
    assert!(manager.peers()[0].last_seen > heard, "pings were answered");
    assert!(network.from_peer.load(Ordering::SeqCst) > bytes);
    assert_eq!(link().await, before);
    // A call is activity, so the check above can tell.
    settled(&manager).await;
    assert!(link().await.0 > before.0);
    manager.shutdown().await;
    local.shutdown().unwrap();
    remote.shutdown().unwrap();
}

fn busy_row(turn: usize) -> Value {
    // Text that does not repeat, so deflate alone cannot hide the bulk.
    let words = |seed: usize, count: usize| -> String {
        (0..count)
            .map(|i| {
                format!(
                    "{:x} ",
                    (seed * 7919 + i).wrapping_mul(0x9e37_79b9_7f4a_7c15)
                )
            })
            .collect()
    };
    let inventory = json!({"skills":[{"name":"review","description":words(1, 1500)}]});
    json!({
        "sessionId":"s1","mode":"responding","compacting":false,"turn":turn,
        "goal":{"objective":words(2, 80)},"mcpServers":[{"name":"m","status":words(3, 80)}],
        "slashCommands":[{"name":"compact","description":words(4, 900)}],
        "statusLine":{"costUSD":turn,"capabilities":{"skills":1,"inventory":inventory}},
        "status_line":{"cost_usd":turn,"capabilities":{"skills":1,"inventory":inventory}},
    })
}

#[tokio::test]
async fn a_peers_rows_arrive_whole_for_a_fraction_of_their_bytes() {
    let (remote, address) = peer_hub().await;
    let network = Network::to(address).await;
    let (local, mut manager, client) = linked(network.address).await;
    settled(&manager).await;
    let mut events = client.events();
    let start = network.from_peer.load(Ordering::SeqCst);
    let mut whole = 0;
    for turn in 0..20 {
        let row = busy_row(turn);
        let line = json!({"sessionId":"s1","statusLine":row["statusLine"]});
        for (topic, data) in [("sessions.snapshot", row), ("sessions.statusline", line)] {
            whole += data.to_string().len() as u64;
            remote
                .handle()
                .publish(Event::new(topic, "brain", data.clone()))
                .unwrap();
            let got = event(&mut events, topic, Duration::from_secs(5)).await;
            assert_eq!(got.data, Some(data));
            assert_eq!(got.hub, "laptop");
        }
    }
    let crossed = network.from_peer.load(Ordering::SeqCst) - start;
    assert!(crossed * 15 < whole, "{crossed} bytes for {whole}");
    // A large reply is deflated too, and arrives as it was.
    let big = json!({"rows":vec![busy_row(0); 20]});
    let start = network.from_peer.load(Ordering::SeqCst);
    let echoed = manager.forward("laptop", "fixture.echo", big.clone()).await;
    assert_eq!(echoed.unwrap(), big);
    let crossed = network.from_peer.load(Ordering::SeqCst) - start;
    assert!(crossed * 2 < big.to_string().len() as u64, "{crossed}");
    manager.shutdown().await;
    local.shutdown().unwrap();
    remote.shutdown().unwrap();
}

type Accepted = tokio_tungstenite::WebSocketStream<TcpStream>;
/// A hub from before any of this: it says hello, sends whole rows as text,
/// and never speaks on its own. Its WebSocket library answers pings.
async fn old_hub(listener: &TcpListener) -> Accepted {
    hub_saying(listener, json!({})).await
}
async fn hub_saying(listener: &TcpListener, more: Value) -> Accepted {
    let (stream, _) = listener.accept().await.unwrap();
    let mut asked = String::new();
    // tungstenite's handshake Callback fixes the Err type to an HTTP response.
    #[allow(clippy::result_large_err)]
    let mut socket = tokio_tungstenite::accept_hdr_async(
        stream,
        |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
         response: tokio_tungstenite::tungstenite::handshake::server::Response| {
            asked = request.uri().query().unwrap_or_default().to_owned();
            Ok(response)
        },
    )
    .await
    .unwrap();
    for option in ["peer=1", "z=deflate", "rows=parts"] {
        let key = option.split_once('=').unwrap().0;
        let given: Vec<_> = asked
            .split('&')
            .filter(|pair| pair.split_once('=').unwrap().0 == key)
            .collect();
        assert_eq!(
            given,
            [option],
            "one value each: Go's decoder reads the first"
        );
    }
    let mut hello =
        json!({"op":"hello","scope":"operator","hubProtocol":crate::protocol::HUB_PROTOCOL});
    for (key, value) in more.as_object().unwrap() {
        hello[key] = value.clone();
    }
    socket.send(Message::Text(hello.to_string())).await.unwrap();
    socket
}

#[tokio::test]
async fn an_old_peer_that_only_answers_pings_keeps_its_link_and_its_whole_rows() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (say, mut said) = tokio::sync::mpsc::channel::<String>(1);
    let server = tokio::spawn(async move {
        let mut socket = old_hub(&listener).await;
        loop {
            tokio::select! {
                text = said.recv() => socket.send(Message::Text(text.unwrap())).await.unwrap(),
                read = socket.next() => assert!(matches!(read, Some(Ok(_))), "it was dropped"),
            }
        }
    });
    let (local, manager, client) = linked(address).await;
    let mut events = client.events();
    tokio::time::sleep(QUICK.silent * 3).await;
    assert!(!server.is_finished());
    assert!(manager.peers()[0].connected);
    let row = busy_row(1);
    let frame = json!({"op":"event","event":{"id":"1","type":"sessions.snapshot","source":"brain","time":"2026-01-01T00:00:00Z","data":row}});
    say.send(frame.to_string()).await.unwrap();
    let got = event(&mut events, "sessions.snapshot", Duration::from_secs(2)).await;
    assert_eq!(got.data, Some(row));
    server.abort();
    drop(manager);
    local.shutdown().unwrap();
}

#[tokio::test]
async fn a_peer_that_sleeps_on_idle_is_pinged_only_while_it_owes_an_answer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let pings = Arc::new(AtomicU64::new(0));
    let seen = pings.clone();
    let server = tokio::spawn(async move {
        let mut socket = hub_saying(&listener, json!({"sleepsWhenIdle":true})).await;
        while let Some(Ok(message)) = socket.next().await {
            seen.fetch_add(u64::from(message.is_ping()), Ordering::SeqCst);
        }
    });
    let (local, manager, _client) = linked(address).await;
    // Answering a ping is a packet out, and packets out keep it awake.
    tokio::time::sleep(QUICK.silent * 3).await;
    assert_eq!(pings.load(Ordering::SeqCst), 0);
    assert!(manager.peers()[0].connected);
    let budget = QUICK.silent * 2;
    let asked = tokio::time::timeout(budget, manager.forward("laptop", "fixture.hang", json!({})));
    assert!(asked.await.is_err(), "it answers pings, so the call waits");
    assert!(pings.load(Ordering::SeqCst) > 0);
    assert!(manager.peers()[0].connected);
    server.abort();
    drop(manager);
    local.shutdown().unwrap();
}

#[tokio::test]
async fn one_large_frame_trickling_in_is_not_silence() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let row = json!({"sessionId":"s1","text":"x".repeat(60_000)});
    let sent = row.clone();
    let server = tokio::spawn(async move {
        let mut socket = old_hub(&listener).await;
        // The link's subscription, so the frame is not sent before it.
        socket.next().await.unwrap().unwrap();
        let text = json!({"op":"event","event":{"id":"1","type":"sessions.snapshot","source":"brain","time":"2026-01-01T00:00:00Z","data":sent}}).to_string();
        let mut raw = vec![0x81, 127];
        raw.extend((text.len() as u64).to_be_bytes());
        raw.extend(text.as_bytes());
        // Over three times the silence limit, without answering one ping.
        let piece = raw.len().div_ceil(20);
        for piece in raw.chunks(piece) {
            socket.get_mut().write_all(piece).await.unwrap();
            tokio::time::sleep(QUICK.silent / 6).await;
        }
        while let Some(Ok(_)) = socket.next().await {}
    });
    let hub = Hub::start(Options::default()).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    client.topics(["sessions.*".into()].into()).await.unwrap();
    let mut events = client.events();
    let peer = Peer {
        name: "laptop".into(),
        url: format!("ws://{address}/bus"),
        token: "link".into(),
        dispatch: false,
    };
    let manager = Manager::start_with(hub.handle(), vec![peer], QUICK).unwrap();
    let got = event(&mut events, "sessions.snapshot", QUICK.silent * 8).await;
    assert_eq!(got.data, Some(row));
    assert!(manager.peers()[0].connected);
    server.abort();
    drop(manager);
    hub.shutdown().unwrap();
}
