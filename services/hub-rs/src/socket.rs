//! The WebSocket of an outgoing hub-to-hub connection: dialling it, reading
//! its deflated frames, and noticing that the far end stopped answering.
//!
//! A machine that sleeps or loses its network closes nothing: TCP keeps the
//! connection for many minutes (for ever, while nothing is sent). So a link
//! silent for [`Patience::ping`] is pinged, and one still silent at
//! [`Patience::silent`] is dead. Every byte the far end sends counts, also
//! one piece of a frame that takes minutes to arrive, and every WebSocket
//! peer answers a ping, however old its hub. A ping is not a bus frame: the
//! hub at the other end neither counts it as activity nor wakes for it.
//!
//! A hub in server mode (`sleepsWhenIdle` in its hello) needs more: its
//! platform puts it to sleep once it sends no packets, and answering a ping
//! sends one. Such a peer is pinged only while an answer from it is awaited.
use anyhow::Result;
use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{
        Error,
        error::UrlError,
        handshake::client::Request,
        protocol::{Message, WebSocketConfig},
    },
};

/// The largest frame a link reads, on the wire and once inflated.
pub(crate) const MAX_FRAME: usize = 64 << 20;
/// The slowest link a large message is given time to cross, in bytes/s.
const SLOWEST: u64 = 64 * 1024;
/// The most time a message's size buys it.
const MOST_FOR_SIZE: Duration = Duration::from_secs(55);

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<Heard>>;

/// How long one message may take to leave: 5 s for a peer that is not
/// reading at all, plus its size at 64 KiB/s, so a large one over a slow
/// link is not taken for a dead link and dropped halfway.
pub(crate) fn write_budget(bytes: usize) -> Duration {
    Duration::from_secs(5) + Duration::from_secs(bytes as u64 / SLOWEST).min(MOST_FOR_SIZE)
}

/// When a silent link is pinged, and when it is given up.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Patience {
    pub ping: Duration,
    pub silent: Duration,
}
impl Default for Patience {
    fn default() -> Self {
        // As native's own link to a hub (`wire/bus.rs`).
        Self {
            ping: Duration::from_secs(10),
            silent: Duration::from_secs(35),
        }
    }
}

/// When the far end was last heard, kept by the socket itself.
pub(crate) struct Life {
    began: Instant,
    /// Milliseconds after `began`.
    heard: AtomicU64,
    /// The same moment as epoch milliseconds, for people.
    seen: AtomicI64,
    /// When what was sent should have crossed at [`SLOWEST`], as
    /// milliseconds after `began`.
    crossed: AtomicU64,
}
impl Life {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            began: Instant::now(),
            heard: AtomicU64::new(0),
            seen: AtomicI64::new(chrono::Utc::now().timestamp_millis()),
            crossed: AtomicU64::new(0),
        })
    }
    fn now(&self) -> u64 {
        self.began.elapsed().as_millis() as u64
    }
    fn read(&self) {
        self.heard.store(self.now(), Ordering::Relaxed);
        let now = chrono::Utc::now().timestamp_millis();
        self.seen.store(now, Ordering::Relaxed);
    }
    fn wrote(&self, bytes: usize) {
        let now = self.now();
        let from = self.crossed.load(Ordering::Relaxed).max(now);
        let by = from + bytes as u64 * 1000 / SLOWEST;
        let most = now + MOST_FOR_SIZE.as_millis() as u64;
        self.crossed.store(by.min(most), Ordering::Relaxed);
    }
    /// When the far end last sent anything, in epoch milliseconds.
    pub(crate) fn last_seen(&self) -> i64 {
        self.seen.load(Ordering::Relaxed)
    }
}

/// The TCP stream under a link; it notes every byte either way.
pub(crate) struct Heard {
    stream: TcpStream,
    life: Arc<Life>,
}
impl AsyncRead for Heard {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.stream).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.life.read();
        }
        read
    }
}
impl AsyncWrite for Heard {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let wrote = Pin::new(&mut self.stream).poll_write(cx, buf);
        if let Poll::Ready(Ok(bytes)) = &wrote {
            self.life.wrote(*bytes);
        }
        wrote
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// `tokio_tungstenite::connect_async_with_config`, over a [`Heard`] stream.
pub(crate) async fn dial(request: Request) -> std::result::Result<(Socket, Arc<Life>), Error> {
    let uri = request.uri();
    let host = uri.host().ok_or(Error::Url(UrlError::NoHostName))?;
    // `connect` takes a bare IPv6 address; the URL brackets it.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = match (uri.port_u16(), uri.scheme_str()) {
        (Some(port), _) => port,
        (None, Some("wss")) => 443,
        (None, Some("ws")) => 80,
        _ => return Err(Error::Url(UrlError::UnsupportedUrlScheme)),
    };
    let stream = TcpStream::connect((host, port)).await?;
    stream.set_nodelay(true)?;
    let life = Life::new();
    let stream = Heard {
        stream,
        life: life.clone(),
    };
    let limits = WebSocketConfig {
        max_message_size: Some(MAX_FRAME),
        max_frame_size: Some(MAX_FRAME),
        ..Default::default()
    };
    let (socket, _) =
        tokio_tungstenite::client_async_tls_with_config(request, stream, Some(limits), None)
            .await?;
    Ok((socket, life))
}

/// The JSON of a binary frame: a deflate stream from a hub asked for
/// `z=deflate`, never past [`MAX_FRAME`], or plain JSON.
pub(crate) fn unpack<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    use std::io::Read;
    let mut json = Vec::new();
    let read = flate2::read::DeflateDecoder::new(bytes)
        .take(MAX_FRAME as u64 + 1)
        .read_to_end(&mut json);
    if read.is_ok() && !json.is_empty() {
        anyhow::ensure!(json.len() <= MAX_FRAME, "deflated frame is too large");
        if let Ok(value) = serde_json::from_slice(&json) {
            return Ok(value);
        }
    }
    Ok(serde_json::from_slice(bytes)?)
}

/// Watches one link's silence. Call [`Watch::check`] every [`Watch::pulse`].
pub(crate) struct Watch {
    life: Arc<Life>,
    patience: Patience,
    /// The peer sleeps while it sends nothing: let it be unless it owes an
    /// answer.
    sleeps: bool,
    /// When the ping now awaiting an answer was sent, after `Life::began`.
    pinged: Option<u64>,
}
#[derive(Debug, PartialEq)]
pub(crate) enum Check {
    Fine,
    Ping,
    Dead,
}
impl Watch {
    pub(crate) fn new(life: Arc<Life>, patience: Patience, sleeps: bool) -> Self {
        Self {
            life,
            patience,
            sleeps,
            pinged: None,
        }
    }
    pub(crate) fn pulse(&self) -> tokio::time::Interval {
        let every = (self.patience.ping / 4).min(Duration::from_secs(1));
        let mut pulse = tokio::time::interval(every);
        pulse.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        pulse
    }
    /// Read the socket before asking: only what was read has been heard.
    /// `owed` is whether the peer has a call to answer.
    pub(crate) fn check(&mut self, owed: bool) -> Check {
        if self.sleeps && !owed {
            self.pinged = None;
            return Check::Fine;
        }
        let (now, heard) = (self.life.now(), self.life.heard.load(Ordering::Relaxed));
        let millis = |duration: Duration| duration.as_millis() as u64;
        // An answer within the same millisecond is an answer.
        match self.pinged.filter(|at| *at > heard) {
            // The answer may wait behind what is still crossing to the peer.
            Some(at) => {
                let from = at.max(self.life.crossed.load(Ordering::Relaxed));
                if now >= from + millis(self.patience.silent - self.patience.ping) {
                    Check::Dead
                } else {
                    Check::Fine
                }
            }
            // Never dead without having been asked: a link nobody read for a
            // while (a long write, a machine that slept) gets its chance.
            None if now >= heard + millis(self.patience.ping) => {
                self.pinged = Some(now);
                Check::Ping
            }
            None => Check::Fine,
        }
    }
}

pub(crate) fn ping() -> Message {
    Message::Ping(Vec::new())
}

/// How long `message` may take to leave a link, on top of what it was still
/// sending.
pub(crate) fn budget(life: &Life, message: &Message) -> Duration {
    let behind = life
        .crossed
        .load(Ordering::Relaxed)
        .saturating_sub(life.now());
    write_budget(message.len()) + Duration::from_millis(behind)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn life() -> Arc<Life> {
        Life::new()
    }
    #[test]
    fn silence_is_asked_about_before_it_is_death() {
        let patience = Patience {
            ping: Duration::from_millis(40),
            silent: Duration::from_millis(100),
        };
        let life = life();
        let mut watch = Watch::new(life.clone(), patience, false);
        assert_eq!(watch.check(true), Check::Fine);
        // Far past the limit, but nobody asked yet.
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(watch.check(true), Check::Ping);
        assert_eq!(watch.check(true), Check::Fine);
        life.read();
        assert_eq!(watch.check(true), Check::Fine);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(watch.check(true), Check::Ping);
        std::thread::sleep(Duration::from_millis(70));
        assert_eq!(watch.check(true), Check::Dead);
    }
    #[test]
    fn a_ping_behind_a_large_message_gets_the_time_that_message_needs() {
        let patience = Patience {
            ping: Duration::from_millis(1),
            silent: Duration::from_millis(2),
        };
        let life = life();
        life.wrote(4 << 20);
        let mut watch = Watch::new(life.clone(), patience, false);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(watch.check(true), Check::Ping);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(watch.check(true), Check::Fine);
        assert!(budget(&life, &ping()) > Duration::from_secs(50));
    }
    #[test]
    fn a_deflated_frame_is_read_up_to_the_limit_and_plain_json_still_is() {
        use std::io::Write;
        let pack = |json: &[u8]| {
            let mut out = flate2::write::DeflateEncoder::new(Vec::new(), Default::default());
            out.write_all(json).unwrap();
            out.finish().unwrap()
        };
        let value = serde_json::json!({"op":"result","result":"x".repeat(5000)});
        let json = serde_json::to_vec(&value).unwrap();
        assert_eq!(unpack::<serde_json::Value>(&pack(&json)).unwrap(), value);
        assert_eq!(unpack::<serde_json::Value>(&json).unwrap(), value);
        // 65 MB of spaces around a value deflates to a few KB.
        let mut bomb = vec![b' '; MAX_FRAME + 1];
        bomb[0] = b'1';
        assert!(unpack::<serde_json::Value>(&pack(&bomb)).is_err());
        bomb.truncate(MAX_FRAME);
        assert_eq!(unpack::<serde_json::Value>(&pack(&bomb)).unwrap(), 1);
        assert!(unpack::<serde_json::Value>(b"nonsense").is_err());
    }
}
