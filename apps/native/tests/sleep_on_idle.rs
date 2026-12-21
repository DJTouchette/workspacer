//! A hub in server mode sleeps when nothing is attached. Its hello says so;
//! this app then closes its socket when the user is away (every reply on an
//! open socket keeps the host awake) and reads the platform's 502s while the
//! host cold-starts as "waking", not as an error.
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};
use tokio_tungstenite::{accept_async, tungstenite::Message};
use wks_native::wire::bus::{Client, Config, DETACHED, Event, WAKING};
use workspacer_kernel::HUB_PROTOCOL;

const DEADLINE: Duration = Duration::from_secs(5);

async fn next_disconnect(events: &async_channel::Receiver<Event>) -> String {
    timeout(DEADLINE, async {
        loop {
            if let Event::Disconnected(reason) = events.recv().await.unwrap() {
                return reason;
            }
        }
    })
    .await
    .unwrap()
}

async fn connected(events: &async_channel::Receiver<Event>) {
    timeout(DEADLINE, async {
        while !matches!(events.recv().await.unwrap(), Event::Connected) {}
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn away_from_a_sleeping_hub_detaches_and_coming_back_reattaches() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let Ok(mut socket) = accept_async(stream).await else {
                    return;
                };
                let hello = json!({"op":"hello","hubProtocol":HUB_PROTOCOL,"sleepsWhenIdle":true});
                let _ = socket.send(Message::Text(hello.to_string())).await;
                while let Some(Ok(message)) = socket.next().await {
                    if let Message::Ping(p) = message {
                        let _ = socket.send(Message::Pong(p)).await;
                    }
                }
            });
        }
    });
    let (client, events) = Client::start(Config::new(format!("ws://{address}/bus"), None).unwrap());
    connected(&events).await;
    assert!(client.sleeps_when_idle(), "learned from the hello");
    assert_eq!(accepted.load(Ordering::SeqCst), 1);

    client.set_detached(true);
    assert_eq!(next_disconnect(&events).await, DETACHED);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        1,
        "a detached client dials nothing"
    );

    client.set_detached(false);
    connected(&events).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn a_502_while_the_host_cold_starts_reads_as_waking() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                // Read the upgrade request first, as a real proxy does:
                // closing with it unread makes Windows reset the connection
                // before the client sees the 502.
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
                let _ = stream.shutdown().await;
            });
        }
    });
    let (_client, events) =
        Client::start(Config::new(format!("ws://{address}/bus"), None).unwrap());
    let reason = next_disconnect(&events).await;
    assert!(reason.starts_with(WAKING), "{reason}");
    server.abort();
}

#[tokio::test]
async fn a_detach_that_lands_mid_dial_drops_the_new_link_and_reattach_still_works() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                // A slow handshake, so the detach arrives while dialling.
                tokio::time::sleep(Duration::from_millis(400)).await;
                let Ok(mut socket) = accept_async(stream).await else {
                    return;
                };
                let hello = json!({"op":"hello","hubProtocol":HUB_PROTOCOL,"sleepsWhenIdle":true});
                let _ = socket.send(Message::Text(hello.to_string())).await;
                while let Some(Ok(_)) = socket.next().await {}
            });
        }
    });
    let (client, events) = Client::start(Config::new(format!("ws://{address}/bus"), None).unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    client.set_detached(true);
    assert_eq!(next_disconnect(&events).await, DETACHED);
    client.set_detached(false);
    connected(&events).await;
    server.abort();
}
