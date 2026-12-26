//! Recordings of agent runs, in `<data>/browser-recordings/<id>/`. See
//! "Recordings" in `docs/architecture/browser.md`.
//!
//! The live side only writes: [`Store::begin`], then [`Recorder::frame`] and
//! [`Recorder::step`] while the run goes on, and [`Recorder::finish`] (or a
//! drop) at its end. It decides when a run starts, stops and pauses; this
//! module decides what is kept, for how long, and answers `browser.recordings`,
//! `browser.recording` and `browser.deleteRecordings`.
//!
//! No call here blocks on the disk: one thread does every write and delete.
//! A frame waits for it in a slot that holds only the newest one, so a slow
//! disk or a fast page drops frames in between but never the last. Steps are
//! queued and not dropped, up to [`STEPS`] in one recording.
//!
//! A recording is three files: `meta.json` (whose run it was), `frames.bin`
//! (the JPEGs, one after the other) and `index.jsonl`, one line per frame or
//! step. A line is written after the bytes it names, so whatever a killed hub
//! left behind plays up to there.
use crate::{
    Handle, Registrar,
    protocol::Event,
    runtime::params::lenient,
    services::{platform, shell::config::Config},
};
use anyhow::{Context as _, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use workspacer_kernel::{events, methods};

const FOLDER: &str = "browser-recordings";
const META: &str = "meta.json";
const FRAMES: &str = "frames.bin";
const INDEX: &str = "index.jsonl";
/// Characters of a step's label, and of a recording's title.
const LINE: usize = 300;
const URL: usize = 500;
/// Steps of one recording; any after that are not kept. No run comes near it,
/// and `browser.recording` answers all of them at once with its first page.
const STEPS: usize = 5_000;
/// A frame larger than this is not a viewport's JPEG; one page of
/// `browser.recording` must fit in a bus message.
const FRAME_MAX: usize = 16 << 20;
/// More than a frame's line in the index takes, counted before it is written:
/// a total that crept over its limit would cost another recording.
const FRAME_LINE: u64 = 200;
const PAGE_DEFAULT: u64 = 2 << 20;
const PAGE_MAX: u64 = 8 << 20;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);
/// How soon an event the hub's full queue refused is tried again.
const RETRY: Duration = Duration::from_millis(200);

/// One agent step, as it is shown beside the frames.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Step {
    pub kind: String,
    /// What the user reads; never what was typed into a password field.
    pub label: String,
    pub url: String,
    pub at: Option<(f64, f64)>,
}

/// What may be kept. Only tests use other numbers than the default ones.
#[derive(Clone, Copy)]
struct Limits {
    /// The shortest time between two kept frames.
    interval: Duration,
    /// Bytes of one recording, and of all of them.
    each: u64,
    total: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            interval: Duration::from_millis(100),
            each: 256 << 20,
            total: 2 << 30,
        }
    }
}

#[derive(Clone, Copy)]
struct Settings {
    on: bool,
    keep_days: i64,
}
/// `browser.record` and `browser.keepRecordingsDays` as they are now. A value
/// for `record` that is not a boolean is off: a mistyped "off" records nothing.
fn settings(config: &Value) -> Settings {
    let browser = &config["browser"];
    Settings {
        on: browser["record"].is_null() || browser["record"] == true,
        keep_days: browser["keepRecordingsDays"]
            .as_f64()
            .map_or(7, |days| days.clamp(1., 90.) as i64),
    }
}

struct Frame {
    at: u64,
    jpeg: Arc<[u8]>,
    width: u32,
    height: u32,
}
/// What a [`Recorder`] and the writing thread share about one run.
struct Live {
    id: String,
    session: String,
    title: String,
    url: String,
    started_at: i64,
    started: Instant,
    /// The newest frame the thread has not written yet.
    slot: Mutex<Option<Frame>>,
    /// Nothing more is kept: finished, deleted, or the disk refused.
    ended: AtomicBool,
}
impl Live {
    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
}

/// A recording as `browser.recordings` lists it.
#[derive(Clone)]
struct Entry {
    session: String,
    title: String,
    url: String,
    started_at: i64,
    ended_at: Option<i64>,
    frames: usize,
    steps: usize,
    bytes: u64,
    width: u32,
    height: u32,
}
impl Entry {
    fn row(&self, id: &str) -> Value {
        let mut row = json!({
            "id": id, "sessionId": self.session, "title": self.title, "url": self.url,
            "startedAt": self.started_at, "frames": self.frames, "steps": self.steps,
            "bytes": self.bytes, "width": self.width, "height": self.height,
        });
        if let Some(at) = self.ended_at {
            row["endedAt"] = json!(at);
        }
        row
    }
    fn meta(&self) -> Meta {
        Meta {
            session_id: self.session.clone(),
            title: self.title.clone(),
            url: self.url.clone(),
            started_at: self.started_at,
            ended_at: self.ended_at,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    session_id: String,
    title: String,
    url: String,
    started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_at: Option<i64>,
}

/// One line of `index.jsonl`.
#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Line {
    Frame {
        at: u64,
        width: u32,
        height: u32,
        offset: u64,
        len: u64,
    },
    Step(StepRow),
}
/// A step as it is kept, and as `browser.recording` answers it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct StepRow {
    at: u64,
    kind: String,
    label: String,
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    y: Option<f64>,
}
struct FrameRow {
    at: u64,
    width: u32,
    height: u32,
    offset: u64,
    len: u64,
}

enum Message {
    Begin(Arc<Live>),
    /// A frame is in this run's slot.
    Frame,
    Step(String, StepRow),
    End(String),
    /// Those with these ids, or all.
    Delete {
        ids: Option<Vec<String>>,
        reply: oneshot::Sender<(usize, u64)>,
    },
    /// The settings may have changed.
    Settings,
    /// Try the folder again after it could not be written.
    Check,
    /// Answers once everything sent before it is done.
    #[cfg(test)]
    Sync(mpsc::Sender<()>),
}

#[derive(Default)]
struct Index {
    /// What earlier runs of the hub left has been read.
    loaded: bool,
    entries: BTreeMap<String, Entry>,
}
struct Inner {
    root: PathBuf,
    limits: Limits,
    index: Mutex<Index>,
    loaded: Condvar,
    settings: Box<dyn Fn() -> Settings + Send + Sync>,
    /// Announces `browser.recordingsChanged`; false when it has to be retried.
    announce: Box<dyn Fn() -> bool + Send + Sync>,
    /// The folder could not be written.
    broken: AtomicBool,
}
impl Inner {
    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|held| held.into_inner())
    }
}

pub(crate) struct Store {
    inner: Arc<Inner>,
    writer: mpsc::Sender<Message>,
}
impl Store {
    /// The recordings in `<data>/browser-recordings`. Reading what is there,
    /// and closing what a killed hub left open, happens on the writing thread.
    pub(crate) fn open(data: &Path, config: Arc<Config>, handle: Handle) -> Arc<Self> {
        let read = config.clone();
        let store = Self::start(
            data.join(FOLDER),
            Limits::default(),
            move || settings(&read.get()),
            move || {
                handle
                    .publish(Event::new(
                        events::BROWSER_RECORDINGS_CHANGED,
                        "browser",
                        json!({}),
                    ))
                    .is_ok()
            },
        );
        let weak = Arc::downgrade(&store);
        config.on_save(move || {
            if let Some(store) = weak.upgrade() {
                store.send(Message::Settings);
            }
        });
        store
    }

    fn start(
        root: PathBuf,
        limits: Limits,
        settings: impl Fn() -> Settings + Send + Sync + 'static,
        announce: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Arc<Self> {
        let inner = Arc::new(Inner {
            root,
            limits,
            index: Mutex::default(),
            loaded: Condvar::new(),
            settings: Box::new(settings),
            announce: Box::new(announce),
            broken: AtomicBool::new(false),
        });
        let (writer, messages) = mpsc::channel();
        let thread = Writer {
            inner: inner.clone(),
            open: HashMap::new(),
            changed: false,
        };
        if let Err(error) = std::thread::Builder::new()
            .name("browser-recordings".into())
            .spawn(move || thread.run(messages))
        {
            tracing::warn!(%error, "browser runs are not recorded");
            inner.broken.store(true, Ordering::Release);
            inner.index().loaded = true;
        }
        Arc::new(Self { inner, writer })
    }

    fn send(&self, message: Message) -> bool {
        self.writer.send(message).is_ok()
    }

    /// `None` when `browser.record` is off or the folder cannot be written.
    /// It is listed once it holds a frame or a step.
    #[allow(dead_code)] // Until the live browser records.
    pub(crate) fn begin(
        self: &Arc<Self>,
        session: &str,
        title: &str,
        url: &str,
    ) -> Option<Recorder> {
        if !(self.inner.settings)().on {
            return None;
        }
        if self.inner.broken.load(Ordering::Acquire) {
            // Not this run, but the next one, once the disk is back.
            self.send(Message::Check);
            return None;
        }
        let live = Arc::new(Live {
            id: uuid::Uuid::new_v4().simple().to_string(),
            session: session.into(),
            title: cut(title, LINE),
            url: cut(url, URL),
            started_at: chrono::Utc::now().timestamp_millis(),
            started: Instant::now(),
            slot: Mutex::default(),
            ended: AtomicBool::new(false),
        });
        self.send(Message::Begin(live.clone())).then(|| Recorder {
            live,
            store: self.clone(),
        })
    }

    /// The index, once what earlier runs left has been read.
    fn entries(&self) -> Result<MutexGuard<'_, Index>> {
        let (index, waited) = self
            .inner
            .loaded
            .wait_timeout_while(self.inner.index(), Duration::from_secs(20), |index| {
                !index.loaded
            })
            .unwrap_or_else(|held| held.into_inner());
        if waited.timed_out() {
            bail!("the recordings are still being read; try again in a moment");
        }
        Ok(index)
    }

    /// Newest first; `bytes` counts every recording, whatever the filter.
    fn list(&self, session: Option<&str>) -> Result<Value> {
        let settings = (self.inner.settings)();
        let index = self.entries()?;
        let mut rows: Vec<_> = index
            .entries
            .iter()
            .filter(|(_, entry)| session.is_none_or(|id| entry.session == id))
            .collect();
        rows.sort_by_key(|(_, entry)| std::cmp::Reverse(entry.started_at));
        let bytes: u64 = index.entries.values().map(|entry| entry.bytes).sum();
        Ok(json!({
            "recordings": rows.iter().map(|(id, entry)| entry.row(id)).collect::<Vec<_>>(),
            "bytes": bytes, "keepDays": settings.keep_days, "on": settings.on,
        }))
    }

    /// Frames from `from` on until `max` bytes of base64 are full (at least
    /// one), and with the first page every step of the recording.
    fn page(&self, id: &str, from: usize, max: u64) -> Result<Value> {
        // The path is made of the index's own key, never of what was asked.
        let (id, entry) = self
            .entries()?
            .entries
            .get_key_value(id)
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .ok_or_else(|| anyhow!("there is no such recording; it may have been deleted"))?;
        let folder = self.inner.root.join(&id);
        let lines = read(&folder.join(INDEX)).context("the recording cannot be read")?;
        let (mut file, len) = match nofollow().open(folder.join(FRAMES)) {
            Ok(file) => {
                let len = file.metadata()?.len();
                (Some(file), len)
            }
            Err(_) => (None, 0),
        };
        let (rows, steps) = parse(&lines, len);
        let mut frames = Vec::new();
        let mut room = max;
        let mut next = from;
        for row in rows.iter().skip(from) {
            let size = row.len.div_ceil(3) * 4;
            if !frames.is_empty() && size > room {
                break;
            }
            let mut jpeg = vec![0; row.len as usize];
            let file = file.as_mut().context("the recording has no pictures")?;
            file.seek(SeekFrom::Start(row.offset))?;
            file.read_exact(&mut jpeg)?;
            frames.push(json!({
                "at": row.at, "width": row.width, "height": row.height,
                "data": BASE64.encode(&jpeg),
            }));
            room = room.saturating_sub(size);
            next += 1;
        }
        // The player marks every step on its scrubber before it plays, so the
        // first page has them all.
        let steps = if from == 0 { steps } else { Vec::new() };
        let mut page = json!({
            "recording": entry.row(&id), "frames": frames, "steps": steps,
        });
        if next < rows.len() {
            page["next"] = json!(next);
        }
        Ok(page)
    }

    /// Deletes those with these ids, or all: how many went, and the bytes that freed. One that is being
    /// written ends first. An id that names none is not an error: retention
    /// may have been quicker.
    async fn delete(&self, ids: Option<Vec<String>>) -> Result<(usize, u64)> {
        let (reply, answer) = oneshot::channel();
        self.send(Message::Delete { ids, reply });
        answer
            .await
            .map_err(|_| anyhow!("the recordings cannot be changed right now"))
    }
}

/// One run being recorded. Dropping it ends the recording.
pub(crate) struct Recorder {
    live: Arc<Live>,
    store: Arc<Store>,
}
#[allow(dead_code)] // Until the live browser records.
impl Recorder {
    pub(crate) fn id(&self) -> &str {
        &self.live.id
    }
    /// Nothing more is kept, though nobody called [`Recorder::finish`]: the
    /// user deleted it or switched recording off, or the disk refused.
    pub(crate) fn ended(&self) -> bool {
        self.live.ended.load(Ordering::Acquire)
    }
    /// A JPEG as Chromium sent it, with the viewport's CSS size.
    pub(crate) fn frame(&self, jpeg: Arc<[u8]>, width: u32, height: u32) {
        if self.ended() || jpeg.is_empty() || jpeg.len() > FRAME_MAX {
            return;
        }
        let frame = Frame {
            at: self.live.now(),
            jpeg,
            width,
            height,
        };
        let waiting = self.live.slot.lock().unwrap().replace(frame).is_some();
        if !waiting {
            self.store.send(Message::Frame);
        }
    }
    pub(crate) fn step(&self, step: Step) {
        if self.ended() {
            return;
        }
        let row = StepRow {
            at: self.live.now(),
            kind: cut(&step.kind, LINE),
            label: cut(&step.label, LINE),
            url: cut(&step.url, URL),
            x: step.at.map(|(x, _)| x),
            y: step.at.map(|(_, y)| y),
        };
        self.store.send(Message::Step(self.live.id.clone(), row));
    }
    pub(crate) fn finish(self) {}
}
impl Drop for Recorder {
    fn drop(&mut self) {
        self.store.send(Message::End(self.live.id.clone()));
    }
}

/// A run the thread is writing.
struct Open {
    live: Arc<Live>,
    /// Made with the first frame or step, so an empty run leaves nothing.
    files: Option<Files>,
    /// When the last frame was written, and that frame.
    wrote: Option<(Instant, Frame)>,
    /// When its last frame or step was, which is where it ends: a run is over
    /// only some time after anything happened.
    last: u64,
}
struct Files {
    frames: File,
    index: File,
    offset: u64,
}

/// The one thread that writes and deletes.
struct Writer {
    inner: Arc<Inner>,
    open: HashMap<String, Open>,
    /// `browser.recordingsChanged` is due.
    changed: bool,
}
impl Writer {
    fn run(mut self, messages: mpsc::Receiver<Message>) {
        self.check();
        self.load();
        self.sweep();
        let mut swept = Instant::now();
        loop {
            self.announce();
            match messages.recv_timeout(self.wait(swept)) {
                Ok(message) => self.handle(message),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.write_due();
            if swept.elapsed() >= SWEEP_EVERY {
                self.sweep();
                swept = Instant::now();
            }
        }
        for id in self.ids() {
            self.end(&id);
        }
        self.announce();
    }

    fn ids(&self) -> Vec<String> {
        self.open.keys().cloned().collect()
    }

    fn announce(&mut self) {
        if self.changed && (self.inner.announce)() {
            self.changed = false;
        }
    }

    /// When a run's waiting frame may be written: `None` with none waiting.
    fn due(&self, open: &Open) -> Option<Instant> {
        open.live.slot.lock().unwrap().as_ref()?;
        Some(open.wrote.as_ref().map_or(open.live.started, |(at, _)| {
            *at + self.inner.limits.interval
        }))
    }

    fn wait(&self, swept: Instant) -> Duration {
        let now = Instant::now();
        let until = self
            .open
            .values()
            .filter_map(|open| self.due(open))
            .chain([swept + SWEEP_EVERY])
            .chain(self.changed.then_some(now + RETRY))
            .min()
            .unwrap_or(now + RETRY);
        until.saturating_duration_since(now)
    }

    fn write_due(&mut self) {
        let now = Instant::now();
        let due: Vec<String> = self
            .open
            .iter()
            .filter(|(_, open)| self.due(open).is_some_and(|at| at <= now))
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            self.write_frame(&id);
        }
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Begin(live) => {
                self.open.insert(
                    live.id.clone(),
                    Open {
                        live,
                        files: None,
                        wrote: None,
                        last: 0,
                    },
                );
            }
            Message::Frame => {}
            Message::Step(id, step) => {
                if self.open.contains_key(&id)
                    && let Err(error) = self.append(&id, Line::Step(step), None)
                {
                    self.fail(&id, &error);
                }
            }
            Message::End(id) => {
                if self.end(&id) {
                    self.sweep();
                }
            }
            Message::Delete { ids, reply } => {
                let done = self.delete(ids);
                let _ = reply.send(done);
            }
            Message::Settings => {
                if !self.open.is_empty() && !(self.inner.settings)().on {
                    for id in self.ids() {
                        self.end(&id);
                    }
                }
                self.sweep();
            }
            Message::Check => self.check(),
            #[cfg(test)]
            Message::Sync(reply) => {
                let _ = reply.send(());
            }
        }
    }

    /// Whether the folder can be written, made private first.
    fn check(&mut self) {
        let root = &self.inner.root;
        let ready = root
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| match folder(root) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => private(root),
                made => made,
            })
            .and_then(|()| tempfile::tempfile_in(root).map(drop));
        if let Err(error) = &ready {
            tracing::warn!(%error, "browser runs are not recorded: the folder cannot be written");
        }
        self.inner.broken.store(ready.is_err(), Ordering::Release);
    }

    /// Reads what earlier runs of the hub left. One that a killed hub was
    /// writing is closed at its last frame or step.
    fn load(&mut self) {
        let mut entries = BTreeMap::new();
        for found in fs::read_dir(&self.inner.root)
            .into_iter()
            .flatten()
            .flatten()
        {
            // Only folders this module could have made, and no links to them.
            let Ok(id) = found.file_name().into_string() else {
                continue;
            };
            if !is_id(&id) || !found.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            match load(&found.path()) {
                Ok(Some((entry, closed))) => {
                    self.changed |= closed;
                    entries.insert(id, entry);
                }
                // A run that kept nothing, or the rest of a delete.
                Ok(None) => {
                    let _ = fs::remove_dir_all(found.path());
                }
                Err(error) => {
                    tracing::warn!(%error, id, "a browser recording cannot be read");
                }
            }
        }
        let mut index = self.inner.index();
        index.entries = entries;
        index.loaded = true;
        drop(index);
        self.inner.loaded.notify_all();
    }

    fn write_frame(&mut self, id: &str) {
        let Some(open) = self.open.get_mut(id) else {
            return;
        };
        let Some(frame) = open.live.slot.lock().unwrap().take() else {
            return;
        };
        // A still page is one frame, however often it is sent.
        if open.wrote.as_ref().is_some_and(|(_, last)| {
            (last.width, last.height) == (frame.width, frame.height) && last.jpeg == frame.jpeg
        }) {
            return;
        }
        let size = frame.jpeg.len() as u64;
        let needs = size + FRAME_LINE;
        let bytes = self
            .inner
            .index()
            .entries
            .get(id)
            .map_or(0, |entry| entry.bytes);
        // A full recording keeps its steps, which weigh next to nothing.
        if bytes + needs > self.inner.limits.each {
            return;
        }
        if self.total() + needs > self.inner.limits.total {
            self.sweep_to(self.inner.limits.total.saturating_sub(needs));
            if self.total() + needs > self.inner.limits.total {
                return;
            }
        }
        let line = Line::Frame {
            at: frame.at,
            width: frame.width,
            height: frame.height,
            offset: 0,
            len: size,
        };
        if let Err(error) = self.append(id, line, Some(&frame.jpeg)) {
            self.fail(id, &error);
        } else if let Some(open) = self.open.get_mut(id) {
            open.wrote = Some((Instant::now(), frame));
        }
    }

    /// Writes one line, after the picture it names, and counts it.
    fn append(&mut self, id: &str, mut line: Line, jpeg: Option<&[u8]>) -> Result<()> {
        let Some(open) = self.open.get_mut(id) else {
            return Ok(());
        };
        if open.files.is_none() {
            let entry = Entry {
                session: open.live.session.clone(),
                title: open.live.title.clone(),
                url: open.live.url.clone(),
                started_at: open.live.started_at,
                ended_at: None,
                frames: 0,
                steps: 0,
                bytes: 0,
                width: 0,
                height: 0,
            };
            open.files = Some(match create(&self.inner.root.join(id), &entry) {
                Ok(files) => files,
                Err(error) => {
                    self.inner.broken.store(true, Ordering::Release);
                    let _ = fs::remove_dir_all(self.inner.root.join(id));
                    return Err(error);
                }
            });
            self.inner.index().entries.insert(id.into(), entry);
            self.changed = true;
        }
        if matches!(line, Line::Step(_))
            && (self.inner.index().entries.get(id)).is_some_and(|entry| entry.steps >= STEPS)
        {
            return Ok(());
        }
        let files = open.files.as_mut().expect("just made");
        if let (Some(jpeg), Line::Frame { offset, .. }) = (jpeg, &mut line) {
            *offset = files.offset;
            files.frames.write_all(jpeg)?;
            files.offset += jpeg.len() as u64;
        }
        open.last = match &line {
            Line::Frame { at, .. } => *at,
            Line::Step(step) => step.at,
        }
        .max(open.last);
        let mut text = serde_json::to_vec(&line)?;
        text.push(b'\n');
        files.index.write_all(&text)?;
        if let Some(entry) = self.inner.index().entries.get_mut(id) {
            entry.bytes += (text.len() + jpeg.map_or(0, <[u8]>::len)) as u64;
            match line {
                Line::Frame { width, height, .. } => {
                    if entry.frames == 0 {
                        (entry.width, entry.height) = (width, height);
                    }
                    entry.frames += 1;
                }
                Line::Step(step) => {
                    entry.steps += 1;
                    // A run can start before its first page is open.
                    if entry.url.is_empty() {
                        entry.url = step.url;
                    }
                }
            }
        }
        Ok(())
    }

    fn fail(&mut self, id: &str, error: &anyhow::Error) {
        tracing::warn!(%error, id, "a browser recording ended early");
        if let Some(open) = self.open.get(id) {
            // Not tried again while it ends.
            open.live.slot.lock().unwrap().take();
        }
        self.end(id);
    }

    /// Ends a run and says whether it was one. The frame still waiting is
    /// how the page looked at the end, so it is written now.
    fn end(&mut self, id: &str) -> bool {
        self.write_frame(id);
        let Some(open) = self.open.remove(id) else {
            return false;
        };
        open.live.ended.store(true, Ordering::Release);
        if open.files.is_none() {
            return true;
        }
        let meta = {
            let mut index = self.inner.index();
            let Some(entry) = index.entries.get_mut(id) else {
                return true;
            };
            entry.ended_at = Some(open.live.started_at + open.last as i64);
            entry.meta()
        };
        // Refused, the next start closes it.
        if let Err(error) = save(&self.inner.root.join(id), &meta) {
            tracing::warn!(%error, id, "the end of a browser recording was not saved");
        }
        self.changed = true;
        true
    }

    fn delete(&mut self, ids: Option<Vec<String>>) -> (usize, u64) {
        let ids = match ids {
            None => {
                for id in self.ids() {
                    self.end(&id);
                }
                self.inner.index().entries.keys().cloned().collect()
            }
            Some(ids) => ids,
        };
        let mut freed = (0, 0);
        for id in ids {
            self.end(&id);
            if let Some(bytes) = self.remove(&id) {
                freed = (freed.0 + 1, freed.1 + bytes);
            }
        }
        freed
    }

    /// Removes a recording nobody is writing, and says how many bytes it had.
    fn remove(&mut self, id: &str) -> Option<u64> {
        // As in `page`: the path is made of the index's own key.
        let (id, bytes) = {
            let index = self.inner.index();
            let (id, entry) = index.entries.get_key_value(id)?;
            (id.clone(), entry.bytes)
        };
        let folder = self.inner.root.join(&id);
        let removed = match fs::symlink_metadata(&folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
            // `remove_dir_all` does not follow links inside the folder.
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(&folder),
            // Something put a link in its place: only the link goes.
            Ok(_) => fs::remove_file(&folder),
        };
        if let Err(error) = removed {
            tracing::warn!(%error, id, "a browser recording could not be deleted");
            return None;
        }
        self.inner.index().entries.remove(&id);
        self.changed = true;
        Some(bytes)
    }

    fn total(&self) -> u64 {
        let index = self.inner.index();
        index.entries.values().map(|entry| entry.bytes).sum()
    }

    fn sweep(&mut self) {
        self.sweep_to(self.inner.limits.total);
    }

    /// Deletes what is too old, then the oldest until the rest fits in
    /// `limit`. Never one that is being written.
    fn sweep_to(&mut self, limit: u64) {
        let days = (self.inner.settings)().keep_days;
        let oldest = chrono::Utc::now().timestamp_millis() - days * DAY_MS;
        let mut closed: Vec<(i64, i64, String)> = self
            .inner
            .index()
            .entries
            .iter()
            .filter(|(id, _)| !self.open.contains_key(*id))
            .map(|(id, entry)| {
                let ended = entry.ended_at.unwrap_or(entry.started_at);
                (entry.started_at, ended, id.clone())
            })
            .collect();
        closed.sort();
        for (_, ended, id) in closed {
            if ended < oldest || self.total() > limit {
                self.remove(&id);
            }
        }
    }
}

fn cut(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// The shape of the ids made in [`Store::begin`].
fn is_id(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Makes one folder that only its owner may open.
fn folder(path: &Path) -> std::io::Result<()> {
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}
fn private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    let _ = path;
    Ok(())
}

/// A new file that only its owner may read; one that exists is refused.
fn new_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}
/// Opens for reading, and no link.
fn nofollow() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    options
}
fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    nofollow().open(path)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn save(folder: &Path, meta: &Meta) -> Result<()> {
    platform::atomic_json(&folder.join(META), &serde_json::to_value(meta)?, true)
}

fn create(path: &Path, entry: &Entry) -> Result<Files> {
    folder(path)?;
    save(path, &entry.meta())?;
    Ok(Files {
        frames: new_file(&path.join(FRAMES))?,
        index: new_file(&path.join(INDEX))?,
        offset: 0,
    })
}

/// The frames whose bytes are all there, and the steps. A line that a killed
/// hub wrote half of is not one.
fn parse(index: &[u8], pictures: u64) -> (Vec<FrameRow>, Vec<StepRow>) {
    let (mut frames, mut steps) = (Vec::new(), Vec::new());
    for line in index.split(|byte| *byte == b'\n') {
        match serde_json::from_slice(line) {
            Ok(Line::Frame {
                at,
                width,
                height,
                offset,
                len,
            }) if len <= FRAME_MAX as u64
                && offset.checked_add(len).is_some_and(|end| end <= pictures) =>
            {
                frames.push(FrameRow {
                    at,
                    width,
                    height,
                    offset,
                    len,
                });
            }
            Ok(Line::Step(step)) => steps.push(step),
            _ => {}
        }
    }
    (frames, steps)
}

/// A recording from an earlier run and whether it had to be closed; `None`
/// when it holds nothing worth keeping.
fn load(folder: &Path) -> Result<Option<(Entry, bool)>> {
    let optional = |name: &str| match read(&folder.join(name)) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        read => read.map(Some),
    };
    let Some(meta) = optional(META)?.and_then(|text| serde_json::from_slice::<Meta>(&text).ok())
    else {
        return Ok(None);
    };
    let index = optional(INDEX)?.unwrap_or_default();
    let pictures = match fs::symlink_metadata(folder.join(FRAMES)) {
        Ok(meta) if meta.is_file() => meta.len(),
        _ => 0,
    };
    let (frames, steps) = parse(&index, pictures);
    if frames.is_empty() && steps.is_empty() {
        return Ok(None);
    }
    let last = (frames.iter().map(|frame| frame.at))
        .chain(steps.iter().map(|step| step.at))
        .max()
        .unwrap_or(0);
    let entry = Entry {
        ended_at: meta.ended_at.or(Some(meta.started_at + last as i64)),
        session: meta.session_id,
        title: meta.title,
        url: if meta.url.is_empty() {
            steps
                .iter()
                .map(|step| step.url.clone())
                .find(|url| !url.is_empty())
                .unwrap_or_default()
        } else {
            meta.url
        },
        started_at: meta.started_at,
        frames: frames.len(),
        steps: steps.len(),
        bytes: pictures + index.len() as u64,
        width: frames.first().map_or(0, |frame| frame.width),
        height: frames.first().map_or(0, |frame| frame.height),
    };
    let closed = meta.ended_at.is_none();
    if closed {
        save(folder, &entry.meta())?;
    }
    Ok(Some((entry, closed)))
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ListParams {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct PageParams {
    #[serde(deserialize_with = "lenient")]
    id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    from: Option<u32>,
    #[serde(deserialize_with = "lenient")]
    max_bytes: Option<u64>,
}
/// Strict: a mistyped `ids` or `all` must not delete something else.
#[derive(Deserialize, Default)]
#[serde(default)]
struct DeleteParams {
    ids: Option<Vec<String>>,
    all: Option<bool>,
}

/// Registers the methods about recordings; all of them are the server owner's
/// alone (`ownerMethods`).
pub(crate) fn install(registrar: &mut Registrar, store: &Arc<Store>) {
    let kept = store.clone();
    registrar.typed(methods::BROWSER_RECORDINGS, move |_, params: ListParams| {
        let store = kept.clone();
        async move {
            tokio::task::spawn_blocking(move || store.list(params.session_id.as_deref())).await?
        }
    });
    let kept = store.clone();
    registrar.typed(methods::BROWSER_RECORDING, move |_, params: PageParams| {
        let store = kept.clone();
        async move {
            let id = params.id.unwrap_or_default();
            let from = params.from.unwrap_or(0) as usize;
            let max = params.max_bytes.unwrap_or(PAGE_DEFAULT).min(PAGE_MAX);
            tokio::task::spawn_blocking(move || store.page(&id, from, max)).await?
        }
    });
    let kept = store.clone();
    registrar.typed(
        methods::BROWSER_DELETE_RECORDINGS,
        move |_, params: DeleteParams| {
            let store = kept.clone();
            async move {
                let ids = match (params.ids, params.all) {
                    (Some(ids), None | Some(false)) => Some(ids),
                    (None, Some(true)) => None,
                    _ => bail!("say which recordings to delete: either ids or all"),
                };
                let (deleted, bytes) = store.delete(ids).await?;
                Ok(json!({"deleted": deleted, "bytes": bytes}))
            }
        },
    );
}

#[cfg(test)]
mod tests;
