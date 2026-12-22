//! What a bus client on a slow link may ask for in its `/bus` URL, so the
//! same frames cost it fewer bytes. Both are opt-in: a client that asks for
//! neither gets the text frames every client always got, and an older hub
//! ignores the unknown parameters and answers in text, which every client
//! that asks still reads.
//!
//! - `z=deflate`: a frame of [`PACK_FROM`] bytes or more is sent as a binary
//!   message holding its JSON as a raw deflate stream (RFC 1951). Bus JSON
//!   (transcripts, session rows) shrinks several times over. The WebSocket
//!   library has no permessage-deflate, and browsers inflate this natively
//!   (`DecompressionStream`).
//! - `rows=fleet`: `sessions.snapshot` events carry the row shape
//!   `sessions.snapshots {view: "fleet"}` lists, without the capability
//!   inventory and other detail the client never renders.
use crate::runtime::{Outgoing, SharedEvent};
use axum::extract::ws::Message;
use std::{io::Write, time::Duration};

/// Below this a frame fits a packet or so as it is.
const PACK_FROM: usize = 1024;
/// A frame this large is deflated off the async threads.
const PACK_ASIDE: usize = 256 * 1024;

#[derive(Clone, Copy, Default)]
pub(super) struct Wire {
    deflate: bool,
    fleet: bool,
}

/// How long one message may take to leave: 5 s for a peer that is not
/// reading at all, plus its size at 64 KiB/s, so a long reply over a slow
/// phone link is not taken for a dead one and dropped halfway.
pub(super) fn write_budget(message: &Message) -> Duration {
    let bytes = match message {
        Message::Text(text) => text.len(),
        Message::Binary(bytes) => bytes.len(),
        _ => 0,
    };
    Duration::from_secs(5 + (bytes as u64 / (64 * 1024)).min(55))
}

fn deflate(text: &str) -> Option<Vec<u8>> {
    let mut encoder = flate2::write::DeflateEncoder::new(
        Vec::with_capacity(text.len() / 4),
        flate2::Compression::new(4),
    );
    encoder.write_all(text.as_bytes()).ok()?;
    encoder.finish().ok()
}

fn fleet_json(shared: &SharedEvent) -> Option<&str> {
    shared
        .fleet_json
        .get_or_init(|| {
            let mut event = shared.event().clone();
            event.data = event
                .data
                .map(crate::services::sessions::service::fleet_list::fleet_view);
            let json = serde_json::to_string(&event).ok()?;
            Some(format!(r#"{{"op":"event","event":{json}}}"#))
        })
        .as_deref()
}

impl Wire {
    pub(super) fn asked(z: &str, rows: &str) -> Self {
        Self {
            deflate: z == "deflate",
            fleet: rows == "fleet",
        }
    }

    /// The message to send, or `None` for a frame that cannot be written.
    pub(super) async fn encode(self, outgoing: Outgoing) -> Option<Message> {
        if let Outgoing::Event(shared) = &outgoing {
            let fleet = self.fleet && shared.event().topic == "sessions.snapshot";
            let text = if fleet {
                fleet_json(shared)?.to_owned()
            } else {
                outgoing.to_json().ok()?
            };
            if !self.deflate || text.len() < PACK_FROM {
                return Some(Message::Text(text));
            }
            let packed = shared.packed[usize::from(fleet)].get_or_init(|| deflate(&text));
            return Some(match packed {
                Some(bytes) => Message::Binary(bytes.clone()),
                None => Message::Text(text),
            });
        }
        let text = outgoing.to_json().ok()?;
        if !self.deflate || text.len() < PACK_FROM {
            return Some(Message::Text(text));
        }
        if text.len() < PACK_ASIDE {
            return Some(match deflate(&text) {
                Some(bytes) => Message::Binary(bytes),
                None => Message::Text(text),
            });
        }
        tokio::task::spawn_blocking(move || match deflate(&text) {
            Some(bytes) => Message::Binary(bytes),
            None => Message::Text(text),
        })
        .await
        .ok()
    }
}
