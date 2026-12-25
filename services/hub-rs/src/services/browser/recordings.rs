//! Recordings of agent runs, in `<data>/browser-recordings/<id>/`. See
//! "Recordings" in `docs/architecture/browser.md`.
//!
//! The live side only writes: [`Store::begin`], then [`Recorder::frame`] and
//! [`Recorder::step`] while the run goes on, and [`Recorder::finish`] (or a
//! drop) at its end. It decides when a run starts, stops and pauses; this
//! module decides what is kept, for how long, and answers `browser.recordings`,
//! `browser.recording` and `browser.deleteRecordings`.
//!
//! No call here blocks on the disk: the recorder hands its writes to a thread
//! and drops frames, never steps, when that falls behind.
use std::sync::Arc;

/// One agent step, as it is shown beside the frames.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Step {
    pub kind: String,
    /// What the user reads; never what was typed into a password field.
    pub label: String,
    pub url: String,
    pub at: Option<(f64, f64)>,
}

pub(crate) struct Store;
pub(crate) struct Recorder;

#[allow(dead_code)]
impl Store {
    /// `None` when `browser.record` is off or the folder cannot be written.
    pub(crate) fn begin(
        self: &Arc<Self>,
        _session: &str,
        _title: &str,
        _url: &str,
    ) -> Option<Recorder> {
        None
    }
}
#[allow(dead_code)]
impl Recorder {
    pub(crate) fn id(&self) -> &str {
        ""
    }
    /// A JPEG as Chromium sent it, with the viewport's CSS size.
    pub(crate) fn frame(&self, _jpeg: Arc<[u8]>, _width: u32, _height: u32) {}
    pub(crate) fn step(&self, _step: Step) {}
    pub(crate) fn finish(self) {}
}
