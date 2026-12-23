//! Session rows on a hub-to-hub link without their repeated bulk
//! (`/bus?rows=parts`, asked by [`super::Peer::link_url`]).
//!
//! Most of a session row, and of a status line, is detail that hardly ever
//! changes: the slash commands and the capability inventory of the CLI,
//! resent whole with every update. The sending hub takes those values out,
//! names each by a hash of its content, and sends each content once per
//! connection; the receiving hub puts them back before anyone sees the
//! event. So every consumer of a peer's rows (the clients, remote dispatch,
//! the MCP facade) still gets the row the peer published, key for key. That
//! is why a link does not ask for `rows=fleet`: native fills a remote
//! session's composer from what the fleet view leaves out, and reads a key
//! missing from a full row as cleared.
//!
//! On the wire the event's frame gains `parts`:
//!
//! ```json
//! { "at": { "/slashCommands": "hash" }, // where each value belongs in `data`
//!   "forget": true,                     // first drop every value held
//!   "new": { "hash": [ …value… ] } }    // values this connection lacks
//! ```
//!
//! The socket keeps frames in order, so the sender knows what the receiver
//! holds; it says `forget` when that has grown past [`HOLD`]. A new
//! connection starts with nothing held on either side. A hub that does not
//! know the option ignores it and sends whole rows, without `parts`.
use crate::protocol::Event;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A value below this is sent in place: naming it would save nothing.
const FROM: usize = 512;
/// A value above this is sent in place, so one row cannot fill the table.
const LARGEST: usize = 1 << 20;
/// The JSON the receiver is asked to hold per connection.
const HOLD: usize = 4 << 20;
/// What a receiver holds at most, and the most one event may expand by,
/// whatever its peer says.
const MOST: usize = 32 << 20;

/// `parts` of an event frame; see the module.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Parts {
    pub at: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub forget: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub new: BTreeMap<String, Value>,
}

/// An event with its bulk taken out, built once however many links it goes
/// to.
#[derive(Debug)]
pub(crate) struct Slim {
    /// The frame up to the end of `parts.at`.
    head: String,
    /// Each value taken out: its hash and its JSON.
    values: BTreeMap<String, String>,
}

/// Whether the value at `path` of a row is one that moves out.
fn bulky(path: &str) -> bool {
    use crate::services::sessions::service::fleet_list;
    fleet_list::INVENTORIES.contains(&path)
        || path
            .strip_prefix('/')
            .is_some_and(|key| fleet_list::FLEET_OMITS.contains(&key))
}

fn take_out(
    object: &Map<String, Value>,
    at: &str,
    named: &mut BTreeMap<String, String>,
    values: &mut BTreeMap<String, String>,
) -> Map<String, Value> {
    use crate::services::sessions::service::fleet_list::INVENTORIES;
    let mut kept = Map::new();
    for (key, value) in object {
        let path = format!("{at}/{key}");
        if bulky(&path)
            && let Ok(json) = serde_json::to_string(value)
            && (FROM..=LARGEST).contains(&json.len())
        {
            let hash = hash(&json);
            named.insert(path, hash.clone());
            values.insert(hash, json);
            continue;
        }
        let inside = INVENTORIES.iter().any(|bulk| {
            bulk.strip_prefix(path.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        });
        let value = match value {
            Value::Object(inner) if inside => Value::Object(take_out(inner, &path, named, values)),
            other => other.clone(),
        };
        kept.insert(key.clone(), value);
    }
    kept
}

fn hash(json: &str) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(json.as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

impl Slim {
    /// `None` for an event with nothing to take out.
    pub(crate) fn of(event: &Event) -> Option<Self> {
        if !matches!(
            event.topic.as_str(),
            "sessions.snapshot" | "sessions.statusline"
        ) {
            return None;
        }
        let row = event.data.as_ref()?.as_object()?;
        let (mut at, mut values) = (BTreeMap::new(), BTreeMap::new());
        let kept = take_out(row, "", &mut at, &mut values);
        if at.is_empty() {
            return None;
        }
        let event = Event {
            data: Some(Value::Object(kept)),
            id: event.id.clone(),
            topic: event.topic.clone(),
            source: event.source.clone(),
            hub: event.hub.clone(),
            time: event.time.clone(),
        };
        let event = serde_json::to_string(&event).ok()?;
        let at = serde_json::to_string(&at).ok()?;
        Some(Self {
            head: format!(r#"{{"op":"event","event":{event},"parts":{{"at":{at}"#),
            values,
        })
    }
}

/// What one connection was sent, on the sending side.
#[derive(Default)]
pub(crate) struct Sent {
    held: HashSet<String>,
    bytes: usize,
}

impl Sent {
    /// The frame for this connection, and whether it is the common one: no
    /// value it lacks, so every such connection gets the same bytes.
    pub(crate) fn frame(&mut self, slim: &Slim) -> (String, bool) {
        let lacks = |held: &HashSet<String>| -> Vec<(&String, &String)> {
            slim.values
                .iter()
                .filter(|(hash, _)| !held.contains(*hash))
                .collect()
        };
        let mut new = lacks(&self.held);
        if new.is_empty() {
            return (format!("{}}}}}", slim.head), true);
        }
        let mut frame = slim.head.clone();
        let size = |new: &[(&String, &String)]| new.iter().map(|(_, json)| json.len()).sum();
        let mut more: usize = size(&new);
        if self.bytes > 0 && self.bytes + more > HOLD {
            self.held.clear();
            self.bytes = 0;
            new = lacks(&self.held);
            more = size(&new);
            frame.push_str(r#","forget":true"#);
        }
        frame.push_str(r#","new":{"#);
        for (index, (hash, json)) in new.iter().enumerate() {
            if index > 0 {
                frame.push(',');
            }
            // A hash is hex: nothing in it to escape.
            frame.push_str(&format!("\"{hash}\":"));
            frame.push_str(json);
        }
        frame.push_str("}}}");
        self.bytes += more;
        self.held
            .extend(new.iter().map(|(hash, _)| (*hash).clone()));
        (frame, false)
    }
}

/// The values one connection was sent, on the receiving side.
#[derive(Default)]
pub(crate) struct Held {
    values: HashMap<String, (usize, Value)>,
    bytes: usize,
}

impl Held {
    /// Put the values taken out of `event` back. An error means the two ends
    /// no longer agree on what is held; a new connection starts them over.
    pub(crate) fn restore(&mut self, event: &mut Event, parts: Parts) -> Result<()> {
        if parts.forget {
            self.values.clear();
            self.bytes = 0;
        }
        for (hash, value) in parts.new {
            let size = serde_json::to_string(&value)?.len();
            if let Some((old, _)) = self.values.insert(hash, (size, value)) {
                self.bytes -= old;
            }
            self.bytes += size;
            ensure!(self.bytes <= MOST, "a peer sent too much to hold");
        }
        let data = event.data.as_mut().context("parts of no row")?;
        let mut expanded = 0;
        for (path, hash) in &parts.at {
            let (size, value) = self.values.get(hash).context("a part never sent")?;
            expanded += size;
            ensure!(expanded <= MOST, "a row expands too far");
            let (parent, key) = path.rsplit_once('/').context("a part with no place")?;
            data.pointer_mut(parent)
                .and_then(Value::as_object_mut)
                .context("a part with no place")?
                .insert(key.to_owned(), value.clone());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(id: &str, tag: &str) -> Value {
        let inventory = json!({"skills":[{"name":"s","description":tag.repeat(600)}]});
        json!({
            "sessionId":id,"mode":"input","goal":{"objective":"short"},"pendingApproval":null,
            "slashCommands":[{"name":"x","description":tag.repeat(700)}],
            "statusLine":{"costUSD":1.5,"capabilities":{"skills":1,"inventory":inventory}},
            "status_line":{"capabilities":{"skills":1,"inventory":inventory}},
        })
    }
    fn event(data: Value) -> Event {
        Event::new("sessions.snapshot", "brain", data)
    }
    /// What the far end makes of one event.
    fn cross(sent: &mut Sent, held: &mut Held, event: &Event) -> (Event, usize) {
        let (text, _) = sent.frame(&Slim::of(event).unwrap());
        let mut frame = crate::protocol::Frame::decode(text.as_bytes()).unwrap();
        let mut out = frame.event.take().unwrap();
        held.restore(&mut out, frame.parts.take().unwrap()).unwrap();
        // An unset time is spelled out on the wire, as always.
        out.time = event.time.clone();
        (out, text.len())
    }

    #[test]
    fn a_row_arrives_whole_and_its_bulk_crosses_once() {
        let (mut sent, mut held) = (Sent::default(), Held::default());
        let first = event(row("a", "x"));
        let (got, full) = cross(&mut sent, &mut held, &first);
        assert_eq!(got, first);
        // Another session of the same CLI, and a status line, reuse it.
        let mut moved = row("b", "x");
        moved["mode"] = "responding".into();
        let (got, slim) = cross(&mut sent, &mut held, &event(moved.clone()));
        assert_eq!(got.data.unwrap(), moved);
        assert!(slim * 2 < full, "{slim} of {full}");
        let line = Event::new(
            "sessions.statusline",
            "brain",
            json!({"sessionId":"a","statusLine":moved["statusLine"]}),
        );
        assert_eq!(cross(&mut sent, &mut held, &line).0, line);
        // Changed bulk crosses again; a value gone from the row stays gone.
        let changed = event(row("a", "y"));
        assert_eq!(cross(&mut sent, &mut held, &changed).0, changed);
        let mut cleared = row("a", "y");
        cleared.as_object_mut().unwrap().remove("slashCommands");
        let cleared = event(cleared);
        assert_eq!(cross(&mut sent, &mut held, &cleared).0, cleared);
    }

    #[test]
    fn what_is_held_stays_bounded_and_both_ends_forget_together() {
        let (mut sent, mut held) = (Sent::default(), Held::default());
        for index in 0..40 {
            let mut data = row("a", "x");
            data["slashCommands"] = json!([format!("{index}").repeat(150_000)]);
            let sending = event(data);
            assert_eq!(cross(&mut sent, &mut held, &sending).0, sending);
            assert_eq!(held.bytes, sent.bytes);
            assert!(held.bytes <= HOLD, "{}", held.bytes);
        }
        // Sent before the table was emptied, so it crosses again.
        let first = event(row("a", "x"));
        assert_eq!(cross(&mut sent, &mut held, &first).0, first);
    }

    #[test]
    fn small_or_huge_values_and_other_events_stay_as_they_are() {
        let small = event(json!({"sessionId":"a","slashCommands":[{"name":"x"}]}));
        assert!(Slim::of(&small).is_none());
        let huge = event(json!({"sessionId":"a","slashCommands":["x".repeat(LARGEST)]}));
        assert!(Slim::of(&huge).is_none());
        let other = Event::new("sessions.renamed", "brain", row("a", "x"));
        assert!(Slim::of(&other).is_none());
    }

    #[test]
    fn a_peer_cannot_name_what_it_never_sent_or_make_a_row_explode() {
        let restore = |parts: Value| {
            let mut event = event(json!({"sessionId":"a","text":"b"}));
            Held::default().restore(&mut event, serde_json::from_value(parts).unwrap())
        };
        assert!(restore(json!({"at":{"/slashCommands":"gone"}})).is_err());
        assert!(restore(json!({"at":{"/text/x":"h"},"new":{"h":1}})).is_err());
        assert!(restore(json!({"at":{"x":"h"},"new":{"h":1}})).is_err());
        let at: Map<String, Value> = (0..64).map(|i| (format!("/k{i}"), json!("h"))).collect();
        assert!(restore(json!({"at":at,"new":{"h":"x".repeat(1 << 20)}})).is_err());
    }
}
