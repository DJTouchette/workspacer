//! The hub's browser replies and events (`docs/architecture/browser.md`)
//! read into the browser's typed state.
use serde::Deserialize;
use serde_json::Value;

use super::decode::{exactly_true, lenient, non_empty, object};
use crate::browser::{
    Browser, Driver, Recording, RecordingPage, Recordings, Site, SiteAsk, Step, Tab,
    frame::RawFrame,
    pick::{Area, Picked, Shot},
};

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn list<T>(value: &Value, read: impl Fn(&Value) -> T) -> Vec<T> {
    value
        .as_array()
        .map(|rows| rows.iter().map(read).collect())
        .unwrap_or_default()
}

/// A whole number the hub may have written as `3.0`.
fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite() && *n >= 0.)
}

fn whole(value: &Value) -> u64 {
    number(value).unwrap_or_default() as u64
}

fn step(row: &Value) -> Step {
    Step {
        kind: text(&row["kind"]),
        label: text(&row["label"]),
        at: whole(&row["at"]),
        point: number(&row["x"])
            .zip(number(&row["y"]))
            .map(|(x, y)| (x as f32, y as f32)),
    }
}

/// A `State`; `None` when it does not say whose browser it is.
pub fn browser(value: &Value) -> Option<Browser> {
    let session = value["sessionId"].as_str().filter(|id| !id.is_empty())?;
    let size = |value: &Value| {
        number(&value["width"])
            .zip(number(&value["height"]))
            .filter(|(width, height)| *width > 0. && *height > 0.)
            .map(|(width, height)| (width as f32, height as f32))
    };
    Some(Browser {
        session: session.to_owned(),
        open: value["open"] == true,
        tabs: list(&value["tabs"], |tab| Tab {
            id: text(&tab["id"]),
            url: text(&tab["url"]),
            title: text(&tab["title"]),
            active: tab["active"] == true,
            loading: tab["loading"] == true,
        }),
        can_go_back: value["canGoBack"] == true,
        can_go_forward: value["canGoForward"] == true,
        viewport: size(&value["viewport"]),
        driver: match value["driver"].as_str() {
            Some("agent") => Driver::Agent,
            Some("user") => Driver::User,
            _ => Driver::Nobody,
        },
        step: value["step"].is_object().then(|| step(&value["step"])),
        asks: list(&value["asks"], |ask| SiteAsk {
            id: text(&ask["id"]),
            site: text(&ask["site"]),
            url: text(&ask["url"]),
            at: whole(&ask["at"]),
        }),
        recording: non_empty(value["recording"].as_str().map(str::to_owned)),
        recording_paused: value["recordingPaused"] == true,
        error: non_empty(value["error"].as_str().map(str::to_owned)),
    })
}

/// `browser.list`.
#[derive(Debug, Default, PartialEq)]
pub struct Listing {
    pub available: bool,
    pub reason: String,
    pub browsers: Vec<Browser>,
    pub sites: Vec<Site>,
}

pub fn listing(reply: &Value) -> Listing {
    Listing {
        available: reply["available"] == true,
        reason: text(&reply["reason"]),
        browsers: list(&reply["browsers"], browser)
            .into_iter()
            .flatten()
            .collect(),
        sites: list(&reply["sites"], |site| Site {
            site: text(&site["site"]),
            allowed: site["allowed"] == true,
        }),
    }
}

/// A `browser.frame.<session>` event. The picture is moved out of the
/// message, never copied.
pub fn frame(mut data: Value) -> Option<RawFrame> {
    let Value::String(picture) = data.get_mut("data")?.take() else {
        return None;
    };
    Some(RawFrame {
        seq: whole(&data["seq"]),
        tab: text(&data["tab"]),
        width: number(&data["width"]).unwrap_or_default() as f32,
        height: number(&data["height"]).unwrap_or_default() as f32,
        data: picture,
    })
}

/// `browser.pick`. A picture that cannot be read is none.
pub fn picked(reply: &Value) -> Option<Picked> {
    use base64::Engine as _;
    let area = &reply["box"];
    let side = |name: &str| Some(area[name].as_f64().filter(|n| n.is_finite())? as f32);
    let shot = reply["picture"]["data"]
        .as_str()
        .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
        .map(|bytes| Shot {
            name: match reply["picture"]["mimeType"].as_str() {
                Some("image/jpeg") => "Element.jpg".into(),
                _ => "Element.png".into(),
            },
            bytes: bytes.into(),
        });
    Some(Picked {
        label: text(&reply["label"]),
        area: Area {
            x: side("x")?,
            y: side("y")?,
            width: side("width")?,
            height: side("height")?,
        },
        selector: text(&reply["selector"]),
        html: text(&reply["html"]),
        url: text(&reply["url"]),
        frame: text(&reply["frame"]),
        host: text(&reply["host"]),
        board: reply["board"]["id"]
            .as_str()
            .map(|id| (id.to_owned(), text(&reply["board"]["title"]))),
        shot,
        withheld: reply["withheld"] == true,
    })
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RecordingRow {
    #[serde(deserialize_with = "lenient")]
    id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    session_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    title: Option<String>,
    #[serde(deserialize_with = "lenient")]
    url: Option<String>,
    #[serde(deserialize_with = "lenient")]
    started_at: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    ended_at: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    frames: Option<usize>,
    #[serde(deserialize_with = "lenient")]
    steps: Option<usize>,
    #[serde(deserialize_with = "lenient")]
    bytes: Option<u64>,
}

fn recording(row: &Value) -> Recording {
    let row: RecordingRow = object(row);
    Recording {
        id: row.id.unwrap_or_default(),
        session: row.session_id.unwrap_or_default(),
        title: row.title.unwrap_or_default(),
        url: row.url.unwrap_or_default(),
        started_at: row.started_at.unwrap_or_default(),
        ended_at: row.ended_at,
        frames: row.frames.unwrap_or_default(),
        steps: row.steps.unwrap_or_default(),
        bytes: row.bytes.unwrap_or_default(),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RecordingsHead {
    #[serde(deserialize_with = "lenient")]
    bytes: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    keep_days: Option<u32>,
    #[serde(deserialize_with = "exactly_true")]
    on: bool,
}

/// `browser.recordings`, newest first.
pub fn recordings(reply: &Value) -> Recordings {
    let head: RecordingsHead = object(reply);
    let mut rows = list(&reply["recordings"], recording);
    rows.retain(|row| !row.id.is_empty());
    rows.sort_by_key(|row| std::cmp::Reverse(row.started_at));
    Recordings {
        list: rows,
        bytes: head.bytes.unwrap_or_default(),
        keep_days: head.keep_days.unwrap_or(7),
        on: head.on,
    }
}

/// `browser.recording`, asked for from frame `from`.
pub fn recording_page(from: usize, mut reply: Value) -> RecordingPage {
    let frames = match reply.get_mut("frames").map(Value::take) {
        Some(Value::Array(rows)) => rows,
        _ => Vec::new(),
    };
    RecordingPage {
        recording: recording(&reply["recording"]),
        from,
        frames: frames
            .into_iter()
            .filter_map(|row| Some((whole(&row["at"]), frame(row)?)))
            .collect(),
        steps: list(&reply["steps"], step),
        next: reply["next"].as_u64().map(|next| next as usize),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_state_reads_as_the_contract_writes_it() {
        let state = browser(&json!({
            "sessionId":"s1","open":true,
            "tabs":[{"id":"t1","url":"http://localhost:3000/","title":"Shop","active":true,"loading":false}],
            "canGoBack":true,"canGoForward":false,
            "viewport":{"width":1280,"height":800,"scale":2},
            "driver":"agent",
            "step":{"kind":"click","label":"Pay","x":10,"y":20.5,"at":5},
            "asks":[{"id":"a","site":"https://example.com","url":"https://example.com/x","at":9}],
            "recording":"r1","recordingPaused":true
        }))
        .unwrap();
        assert_eq!(state.viewport, Some((1280., 800.)));
        assert_eq!(state.driver, Driver::Agent);
        assert!(state.recording.is_some() && state.recording_paused);
        assert_eq!(state.step.as_ref().unwrap().point, Some((10., 20.5)));
        assert_eq!(state.asks[0].name(), "example.com");
        assert_eq!(state.active_tab().unwrap().name(), "Shop");
        assert!(state.can_go_back && !state.can_go_forward);
        assert_eq!(browser(&json!({"open":true})), None);
        // An empty one, and junk, read as nothing rather than failing.
        let empty = browser(&json!({"sessionId":"s","driver":"","tabs":7,"viewport":null}));
        assert_eq!(
            empty,
            Some(Browser {
                session: "s".into(),
                ..Default::default()
            })
        );
    }

    #[test]
    fn frames_and_recording_pages_carry_their_pictures() {
        let raw = frame(json!({"seq":3,"tab":"t","width":1280,"height":800,"data":"abc"}));
        assert_eq!(raw.unwrap().data, "abc");
        assert_eq!(frame(json!({"seq":3})), None);
        let page = recording_page(
            4,
            json!({
                "recording":{"id":"r","sessionId":"s","startedAt":10,"endedAt":30,"frames":9,"bytes":5},
                "frames":[{"at":100,"width":2,"height":2,"data":"x"}],
                "steps":[{"at":90,"kind":"click","label":"Click Go","url":"u"}],
                "next":5
            }),
        );
        assert_eq!((page.from, page.next, page.frames[0].0), (4, Some(5), 100));
        assert_eq!(page.recording.length_ms(), Some(20));
        assert_eq!(page.steps[0].words(), "Click Go");
    }

    #[test]
    fn an_element_reads_with_its_picture() {
        let read = picked(&json!({
            "label":"button#save","box":{"x":1,"y":2.5,"width":30,"height":40},
            "selector":"#save","html":"<b>","url":"u",
            "picture":{"mimeType":"image/png","data":"AAEC","width":3,"height":1}
        }))
        .unwrap();
        assert_eq!((read.area.y, read.area.width), (2.5, 30.));
        let shot = read.shot.unwrap();
        assert_eq!(
            (shot.name.as_str(), &shot.bytes[..]),
            ("Element.png", &[0u8, 1, 2][..])
        );
        assert_eq!(picked(&json!({"label":"x"})), None);
    }

    #[test]
    fn recordings_are_newest_first() {
        let read = recordings(&json!({
            "recordings":[{"id":"a","startedAt":1},{"id":"b","startedAt":2},{"startedAt":3}],
            "bytes":12,"keepDays":14,"on":true
        }));
        let ids: Vec<_> = read.list.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["b", "a"]);
        assert_eq!((read.bytes, read.keep_days, read.on), (12, 14, true));
    }
}
