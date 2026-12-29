//! `--demo` and `native-harness serve --browser`: a scripted browser, no
//! Chromium. The first session's agent shops its way through a small site
//! and then asks for one more, over and over; the user's own browser shows
//! the same site at any size, with a square where each click landed, so a
//! capture shows whether the pointer goes where it points. Replies mirror
//! `docs/architecture/browser.md`.
use crate::browser::OWN;
use crate::kernel::{events, methods};
use base64::Engine as _;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::time::{Duration, Instant};

const PAGES: [&[u8]; 3] = [
    include_bytes!("pages/shop-1.jpg"),
    include_bytes!("pages/shop-2.jpg"),
    include_bytes!("pages/shop-3.jpg"),
];
const SHOP: &str = "http://localhost:5173/";
const AGENT: &str = "demo-0000";
/// The agent does something this often.
const BEAT: Duration = Duration::from_millis(2200);
/// `(kind, label, x, y, the page it leads to)`.
const SCRIPT: [(&str, &str, f32, f32, usize); 6] = [
    ("open", "Open localhost:5173", 0., 0., 0),
    ("click", "Click \"Add to cart\"", 116., 464., 0),
    ("click", "Click \"Cart (1)\"", 1194., 38., 1),
    (
        "type",
        "Type \"robin@example.com\" into \"Email\"",
        320.,
        262.,
        1,
    ),
    ("click", "Click \"Pay $24.00\"", 129., 496., 2),
    ("open", "Open example.com", 0., 0., 2),
];

pub struct Browser {
    pages: BTreeMap<String, Page>,
    sites: Vec<(String, bool)>,
    recordings: Vec<Value>,
    keep_days: u64,
    beat: usize,
    next_beat: Instant,
    seq: u64,
}

#[derive(Clone)]
struct Page {
    session: String,
    /// `(id, address, page shown)`; the last is active.
    tabs: Vec<(String, String, usize)>,
    active: usize,
    size: (u32, u32),
    user_at: Option<Instant>,
    agent_at: Option<Instant>,
    step: Option<Value>,
    ask: Option<Value>,
    marks: Vec<(f32, f32)>,
    named: u64,
    /// What a client was last told.
    told: Value,
}

pub type Said = Vec<(String, Value)>;

impl Page {
    fn new(session: &str, url: &str) -> Self {
        Self {
            session: session.into(),
            tabs: vec![("t1".into(), url.into(), 0)],
            active: 0,
            size: (1280, 800),
            user_at: None,
            agent_at: None,
            step: None,
            ask: None,
            marks: Vec::new(),
            named: 1,
            told: Value::Null,
        }
    }

    fn state(&self) -> Value {
        let recent = |at: Option<Instant>| at.is_some_and(|at| at.elapsed().as_secs() < 3);
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(n, (id, url, page))| {
                let title = match (url.as_str(), page) {
                    ("about:blank", _) => "",
                    (_, 0) => "Fern & Field",
                    (_, 1) => "Checkout",
                    _ => "Thank you",
                };
                json!({"id": id, "url": url, "title": title, "active": n == self.active, "loading": false})
            })
            .collect();
        let mut state = json!({
            "sessionId": self.session, "open": true, "tabs": tabs,
            "canGoBack": self.tabs[self.active].2 > 0, "canGoForward": false,
            "viewport": {"width": self.size.0, "height": self.size.1, "scale": 1},
            "driver": if recent(self.user_at) { "user" } else if recent(self.agent_at) { "agent" } else { "" },
            "asks": self.ask.iter().collect::<Vec<_>>(),
        });
        if let Some(step) = &self.step {
            state["step"] = step.clone();
        }
        if self.session != OWN {
            state["recording"] = json!("fixture-live");
        }
        state
    }

    /// The page as a JPEG: the site at its own size, cut or padded to the
    /// size asked for.
    fn picture(&self) -> Vec<u8> {
        let (_, url, page) = &self.tabs[self.active];
        let blank = url == "about:blank";
        if self.size == (1280, 800) && self.marks.is_empty() && !blank {
            return PAGES[*page].to_vec();
        }
        let mut shown =
            image::RgbImage::from_pixel(self.size.0, self.size.1, image::Rgb([244, 245, 247]));
        if !blank && let Ok(site) = image::load_from_memory(PAGES[*page]) {
            image::imageops::replace(&mut shown, &site.to_rgb8(), 0, 0);
        }
        for (x, y) in &self.marks {
            for (dx, dy) in (-3..=3).flat_map(|x| (-3..=3).map(move |y| (x, y))) {
                let (x, y) = (*x as i64 + dx, *y as i64 + dy);
                if x >= 0 && y >= 0 && (x as u32) < shown.width() && (y as u32) < shown.height() {
                    shown.put_pixel(x as u32, y as u32, image::Rgb([220, 40, 40]));
                }
            }
        }
        let mut jpeg = std::io::Cursor::new(Vec::new());
        let _ = shown.write_to(&mut jpeg, image::ImageFormat::Jpeg);
        jpeg.into_inner()
    }
}

fn recording(id: &str, title: &str, age_ms: i64, length_ms: i64) -> Value {
    let started = chrono::Utc::now().timestamp_millis() - age_ms;
    let frames = length_ms / 100;
    json!({"id": id, "sessionId": AGENT, "title": title, "url": SHOP, "startedAt": started,
        "endedAt": started + length_ms, "frames": frames, "steps": 5, "bytes": frames * 28_000,
        "width": 1280, "height": 800})
}

/// When each step of a recording of `length` ms happens.
fn beat_of(at: u64, length: u64) -> usize {
    ((at * 5 / length.max(1)) as usize).min(4)
}

impl Browser {
    pub fn new() -> Self {
        const HOUR: i64 = 3_600_000;
        Self {
            pages: BTreeMap::new(),
            sites: vec![
                ("https://docs.rs".into(), true),
                ("https://ads.example.net".into(), false),
            ],
            recordings: vec![
                recording(
                    "fixture-1",
                    "Checkout works on Fern & Field",
                    2 * HOUR,
                    14_000,
                ),
                recording("fixture-2", "Fern & Field", 26 * HOUR, 65_000),
            ],
            keep_days: 7,
            beat: 0,
            next_beat: Instant::now() + BEAT,
            seq: 0,
        }
    }

    /// Frames now due, and every state that differs from what was told.
    fn tell(&mut self, session: &str, frame: bool) -> Said {
        let Some(page) = self.pages.get_mut(session) else {
            return Vec::new();
        };
        let mut said = Vec::new();
        let state = page.state();
        if state != page.told {
            page.told = state.clone();
            said.push((events::BROWSER_CHANGED.to_owned(), state));
        }
        if frame {
            self.seq += 1;
            said.push((
                format!("{}{session}", events::BROWSER_FRAME_PREFIX),
                json!({
                    "seq": self.seq, "tab": page.tabs[page.active].0,
                    "width": page.size.0, "height": page.size.1,
                    "data": base64::engine::general_purpose::STANDARD.encode(page.picture()),
                }),
            ));
        }
        said
    }

    /// The agent's next step, once it is time, unless it waits for the user.
    pub fn tick(&mut self) -> Said {
        let mut said = Vec::new();
        for session in self.pages.keys().cloned().collect::<Vec<_>>() {
            said.extend(self.tell(&session, false));
        }
        let waiting = self.pages.get(AGENT).is_some_and(|page| page.ask.is_some());
        if waiting || Instant::now() < self.next_beat {
            return said;
        }
        self.next_beat = Instant::now() + BEAT;
        let (kind, label, x, y, leads) = SCRIPT[self.beat % SCRIPT.len()];
        let last = self.beat % SCRIPT.len() == SCRIPT.len() - 1;
        self.beat += 1;
        let now = chrono::Utc::now().timestamp_millis();
        let page = self
            .pages
            .entry(AGENT.into())
            .or_insert_with(|| Page::new(AGENT, SHOP));
        page.agent_at = Some(Instant::now());
        let mut step = json!({"kind": kind, "label": label, "at": now});
        if x > 0. {
            step["x"] = json!(x);
            step["y"] = json!(y);
        }
        page.step = Some(step);
        let active = page.active;
        page.tabs[active].2 = leads;
        if last
            && !self
                .sites
                .iter()
                .any(|(site, _)| site == "https://example.com")
        {
            page.ask = Some(
                json!({"id": format!("ask-{}", self.beat), "site": "https://example.com",
                "url": "https://example.com/reviews", "at": now}),
            );
        }
        said.extend(self.tell(AGENT, true));
        said
    }

    /// The reply, and what is said to subscribers after it.
    pub fn call(&mut self, method: &str, params: &Value) -> Option<(Value, Said)> {
        let session = params["sessionId"].as_str().unwrap_or_default();
        let ok = json!({"ok": true});
        Some(match method {
            methods::BROWSER_LIST => (
                json!({
                    "available": true,
                    "browsers": self.pages.values().map(Page::state).collect::<Vec<_>>(),
                    "sites": self.sites.iter()
                        .map(|(site, allowed)| json!({"site": site, "allowed": allowed}))
                        .collect::<Vec<_>>(),
                }),
                Vec::new(),
            ),
            methods::BROWSER_WATCH => {
                let Some(page) = self.pages.get_mut(session) else {
                    return Some((
                        json!({"sessionId": session, "open": false, "tabs": [], "asks": []}),
                        Vec::new(),
                    ));
                };
                if let (Some(width), Some(height)) =
                    (params["width"].as_u64(), params["height"].as_u64())
                {
                    page.size = (width as u32, height as u32);
                }
                (page.state(), self.tell(session, true))
            }
            methods::BROWSER_UNWATCH => (ok, Vec::new()),
            methods::BROWSER_NAVIGATE => {
                let page = self
                    .pages
                    .entry(session.to_owned())
                    .or_insert_with(|| Page::new(session, "about:blank"));
                page.user_at = Some(Instant::now());
                page.marks.clear();
                let active = page.active;
                if params["newTab"] == true {
                    page.named += 1;
                    let url = params["url"].as_str().unwrap_or("about:blank");
                    page.tabs
                        .push((format!("t{}", page.named), url.to_owned(), 0));
                    page.active = page.tabs.len() - 1;
                } else if let Some(url) = params["url"].as_str() {
                    page.tabs[active].1 = url.to_owned();
                    page.tabs[active].2 = 0;
                } else if params["go"] == "back" {
                    page.tabs[active].2 = page.tabs[active].2.saturating_sub(1);
                } else if let Some(tab) = params["tab"].as_str() {
                    page.active = page.tabs.iter().position(|t| t.0 == tab).unwrap_or(active);
                } else if let Some(tab) = params["closeTab"].as_str() {
                    page.tabs.retain(|t| t.0 != tab);
                    page.active = page.active.min(page.tabs.len().saturating_sub(1));
                    if page.tabs.is_empty() {
                        self.pages.remove(session);
                        let gone =
                            json!({"sessionId": session, "open": false, "tabs": [], "asks": []});
                        return Some((
                            gone.clone(),
                            vec![(events::BROWSER_CHANGED.to_owned(), gone)],
                        ));
                    }
                }
                (page.state(), self.tell(session, true))
            }
            methods::BROWSER_INPUT => {
                eprintln!("fixture browser.input {params}");
                let Some(page) = self.pages.get_mut(session) else {
                    return Some((ok, Vec::new()));
                };
                page.user_at = Some(Instant::now());
                let events = params["events"].as_array().into_iter().flatten();
                let marks = page.marks.len();
                page.marks
                    .extend(
                        events
                            .filter(|event| event["kind"] == "down")
                            .filter_map(|event| {
                                Some((event["x"].as_f64()? as f32, event["y"].as_f64()? as f32))
                            }),
                    );
                let drawn = page.marks.len() > marks;
                (ok, self.tell(session, drawn))
            }
            methods::BROWSER_PICK => {
                let Some(page) = self.pages.get(session) else {
                    return Some((json!({}), Vec::new()));
                };
                let at = |side: &str| (params[side].as_f64().unwrap_or_default() / 80.).floor();
                let mut picked = json!({
                    "label": "button.buy",
                    "box": {"x": at("x") * 80., "y": at("y") * 80., "width": 80, "height": 80},
                });
                if params["picture"] == true {
                    let picture = page.picture();
                    picked["selector"] = json!("main > button.buy");
                    picked["html"] = json!("<button class=\"buy\">Buy now</button>");
                    picked["url"] = json!(page.tabs[page.active].1);
                    picked["picture"] = json!({
                        "mimeType": "image/jpeg",
                        "data": base64::engine::general_purpose::STANDARD.encode(picture),
                    });
                }
                (picked, Vec::new())
            }
            methods::BROWSER_DECIDE_SITE => {
                if let Some(page) = self.pages.get_mut(session)
                    && let Some(ask) = page.ask.take()
                    && params["remember"] == true
                {
                    let site = ask["site"].as_str().unwrap_or_default().to_owned();
                    self.sites.push((site, params["allow"] == true));
                }
                self.next_beat = Instant::now() + BEAT;
                (ok, self.tell(session, true))
            }
            methods::BROWSER_FORGET_SITE => {
                self.sites
                    .retain(|(site, _)| params["site"] != site.as_str());
                (ok, Vec::new())
            }
            methods::BROWSER_END => {
                self.pages.remove(session);
                let gone = json!({"sessionId": session, "open": false, "tabs": [], "asks": []});
                (ok, vec![(events::BROWSER_CHANGED.to_owned(), gone)])
            }
            methods::BROWSER_RECORDINGS => (
                json!({
                    "recordings": self.recordings,
                    "bytes": self.recordings.iter().filter_map(|r| r["bytes"].as_u64()).sum::<u64>(),
                    "keepDays": self.keep_days, "on": true,
                }),
                Vec::new(),
            ),
            methods::BROWSER_RECORDING => (self.recording(params)?, Vec::new()),
            methods::BROWSER_DELETE_RECORDINGS => {
                let before = self.recordings.len();
                let ids = params["ids"].as_array().cloned().unwrap_or_default();
                self.recordings
                    .retain(|row| params["all"] != true && !ids.contains(&row["id"]));
                (
                    json!({"deleted": before - self.recordings.len(), "bytes": 0}),
                    vec![(events::BROWSER_RECORDINGS_CHANGED.to_owned(), json!({}))],
                )
            }
            _ => return None,
        })
    }

    fn recording(&self, params: &Value) -> Option<Value> {
        let row = self.recordings.iter().find(|r| r["id"] == params["id"])?;
        let count = row["frames"].as_u64()?;
        let length = count * 100;
        let from = params["from"].as_u64().unwrap_or_default().min(count);
        let end = (from + 30).min(count);
        let frames: Vec<_> = (from..end)
            .map(|n| {
                let page = SCRIPT[beat_of(n * 100, length)].4;
                json!({"at": n * 100, "width": 1280, "height": 800,
                    "data": base64::engine::general_purpose::STANDARD.encode(PAGES[page])})
            })
            .collect();
        let steps: Vec<_> = SCRIPT[..5]
            .iter()
            .enumerate()
            .map(|(n, (kind, label, x, y, _))| {
                let mut step = json!({"at": n as u64 * length / 5 + 400, "kind": kind,
                    "label": label, "url": SHOP});
                if *x > 0. {
                    step["x"] = json!(x);
                    step["y"] = json!(y);
                }
                step
            })
            .collect();
        let mut page = json!({"recording": row, "frames": frames, "steps": steps});
        if end < count {
            page["next"] = json!(end);
        }
        Some(page)
    }
}
