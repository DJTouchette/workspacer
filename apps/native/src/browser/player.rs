//! Playing back a recording: where in it the player is, which pages of
//! frames it needs next and which it can let go. No pixels here; the pane
//! decodes the one frame it shows.
use std::collections::BTreeMap;

use super::{Recording, RecordingPage, Step, frame::RawFrame};

/// Encoded frames held around the place being played.
const MAX_HELD: usize = 24 * 1024 * 1024;
/// Ask for the next page once this little of the time ahead is loaded.
const AHEAD_MS: u64 = 4_000;

pub const SPEEDS: [f32; 3] = [1., 2., 4.];

#[derive(Debug)]
pub struct Player {
    pub recording: Recording,
    /// Every step told so far, in order.
    pub steps: Vec<Step>,
    pub playing: bool,
    pub speed: f32,
    pub error: Option<String>,
    /// Milliseconds from the start.
    position: f64,
    /// Each known frame's time. Kept when its picture is let go, so that
    /// going back there needs one read and no search.
    times: BTreeMap<usize, u64>,
    held: BTreeMap<usize, RawFrame>,
    bytes: usize,
    /// The read under way: the frame it starts at.
    reading: Option<usize>,
    /// Frames in all, once the end was read; what the list said before that.
    count: usize,
}

impl Player {
    pub fn new(recording: Recording) -> Self {
        Self {
            count: recording.frames,
            recording,
            steps: Vec::new(),
            playing: true,
            speed: 1.,
            error: None,
            position: 0.,
            times: BTreeMap::new(),
            held: BTreeMap::new(),
            bytes: 0,
            reading: None,
        }
    }

    pub fn position(&self) -> u64 {
        self.position as u64
    }

    /// How long the recording is: until its last frame or step.
    pub fn length(&self) -> u64 {
        let last_frame = self.times.last_key_value().map_or(0, |(_, at)| *at);
        let last_step = self.steps.last().map_or(0, |step| step.at);
        self.recording
            .length_ms()
            .unwrap_or_default()
            .max(last_frame)
            .max(last_step)
            .max(1)
    }

    /// Move to `at`, keeping on or off playing.
    pub fn seek(&mut self, at: u64) {
        self.position = at.min(self.length()) as f64;
        self.error = None;
    }

    pub fn toggle(&mut self) {
        if !self.playing && self.position() >= self.length() {
            self.position = 0.;
        }
        self.playing = !self.playing;
        self.error = None;
    }

    /// Time passed. It stands still while the frame it needs is on its way,
    /// so nothing is skipped on a slow connection.
    pub fn advance(&mut self, ms: f64) {
        if !self.playing || self.frame().is_none() {
            return;
        }
        self.position += ms * f64::from(self.speed);
        if self.position >= self.length() as f64 {
            self.position = self.length() as f64;
            self.playing = false;
        }
    }

    /// The frames known around the position: the last at or before it and
    /// the first after it.
    fn around(&self) -> (Option<(usize, u64)>, Option<(usize, u64)>) {
        let at = self.position();
        let mut before = None;
        for (index, time) in &self.times {
            if *time > at && before.is_some() {
                return (before, Some((*index, *time)));
            }
            before = Some((*index, *time));
        }
        (before, None)
    }

    /// The frame at the position, when it is known which that is.
    pub fn index(&self) -> Option<usize> {
        let (before, after) = self.around();
        let (before, _) = before?;
        match after {
            Some((after, _)) => (after == before + 1).then_some(before),
            None => (before + 1 >= self.count).then_some(before),
        }
    }

    /// The picture at the position, once it has arrived.
    pub fn frame(&self) -> Option<(usize, &RawFrame)> {
        let index = self.index()?;
        Some((index, self.held.get(&index)?))
    }

    /// The step the recording is at.
    pub fn step(&self) -> Option<usize> {
        let at = self.position();
        self.steps.iter().rposition(|step| step.at <= at)
    }

    /// Where to read from next, if a read is needed and none is under way.
    /// The caller makes it and answers with [`Self::arrived`].
    pub fn wanted(&mut self) -> Option<usize> {
        if self.reading.is_some() || self.error.is_some() || self.count == 0 {
            return None;
        }
        let from = self.missing()?;
        self.reading = Some(from);
        Some(from)
    }

    fn missing(&self) -> Option<usize> {
        let Some(index) = self.index() else {
            let (before, after) = self.around();
            let Some((low, low_at)) = before else {
                return Some(0);
            };
            // Which frame it is lies between two known ones: guess by time,
            // a little early, and let the page that comes narrow it down.
            let (high, high_at) = after.unwrap_or((self.count, self.length()));
            let share = (self.position() - low_at.min(self.position())) as f64
                / high_at.saturating_sub(low_at).max(1) as f64;
            let guess = low + (share * (high - low) as f64) as usize;
            return Some(
                guess
                    .saturating_sub(4)
                    .clamp(low + 1, (high - 1).max(low + 1)),
            );
        };
        // The one shown, then what plays next.
        let until = self.position() + (AHEAD_MS as f64 * f64::from(self.speed)) as u64;
        let mut ahead = 0;
        for next in index..self.count {
            let Some(frame) = self.held.get(&next) else {
                return Some(next);
            };
            // Reading further would only push out what plays next.
            ahead += frame.data.len();
            if ahead > MAX_HELD / 2 {
                break;
            }
            if self.times.get(&next).is_some_and(|at| *at > until) {
                break;
            }
        }
        None
    }

    pub fn arrived(&mut self, from: usize, page: Result<RecordingPage, String>) {
        if self.reading != Some(from) {
            return;
        }
        self.reading = None;
        let page = match page {
            Ok(page) => page,
            Err(error) => {
                self.error = Some(error);
                self.playing = false;
                return;
            }
        };
        if page.recording.id == self.recording.id {
            self.recording = page.recording;
        }
        for step in page.steps {
            if !self.steps.contains(&step) {
                self.steps.push(step);
            }
        }
        self.steps.sort_by_key(|step| step.at);
        let end = page.from + page.frames.len();
        // Fewer frames than the list said, or more: the page knows.
        match page.next {
            None => self.count = end,
            Some(_) => self.count = self.count.max(end + 1),
        }
        if page.frames.is_empty() && page.next.is_some() {
            self.error = Some("The recording could not be read any further.".into());
        }
        for (offset, (at, frame)) in page.frames.into_iter().enumerate() {
            let index = page.from + offset;
            self.times.insert(index, at);
            self.bytes += frame.data.len();
            if let Some(old) = self.held.insert(index, frame) {
                self.bytes -= old.data.len();
            }
        }
        self.trim();
    }

    /// Let go of the pictures farthest from the position.
    fn trim(&mut self) {
        let here = self.index().unwrap_or_default();
        while self.bytes > MAX_HELD && self.held.len() > 1 {
            let first = *self.held.first_key_value().expect("some are held").0;
            let last = *self.held.last_key_value().expect("some are held").0;
            // What is behind goes first: playing goes forward.
            let far = if first < here { first } else { last };
            if far == here {
                break;
            }
            if let Some(frame) = self.held.remove(&far) {
                self.bytes -= frame.data.len();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recording of a frame every 100 ms, `size` bytes each.
    fn recording(frames: usize) -> Recording {
        Recording {
            id: "r".into(),
            started_at: 1_000,
            ended_at: Some(1_000 + frames as u64 * 100),
            frames,
            ..Default::default()
        }
    }

    fn page(of: &Recording, from: usize, count: usize, size: usize) -> RecordingPage {
        let end = (from + count).min(of.frames);
        RecordingPage {
            recording: of.clone(),
            from,
            frames: (from..end)
                .map(|n| {
                    let frame = RawFrame {
                        seq: n as u64,
                        data: "x".repeat(size),
                        ..Default::default()
                    };
                    (n as u64 * 100, frame)
                })
                .collect(),
            steps: vec![Step {
                kind: "click".into(),
                at: from as u64 * 100,
                ..Default::default()
            }],
            next: (end < of.frames).then_some(end),
        }
    }

    /// Answer reads until none is needed; how many there were.
    fn settle(player: &mut Player, count: usize, size: usize) -> usize {
        let mut reads = 0;
        while let Some(from) = player.wanted() {
            let page = page(&player.recording.clone(), from, count, size);
            player.arrived(from, Ok(page));
            reads += 1;
            assert!(reads < 50, "the player keeps asking");
        }
        reads
    }

    #[test]
    fn plays_through_reading_a_little_ahead() {
        let mut player = Player::new(recording(300));
        player.advance(500.);
        assert_eq!(player.position(), 0, "it waits for its first picture");
        settle(&mut player, 20, 10);
        assert_eq!(player.frame().unwrap().0, 0);
        assert!(player.held.len() < 100, "it does not read it all at once");
        for _ in 0..1000 {
            player.advance(50.);
            settle(&mut player, 20, 10);
        }
        assert!(!player.playing);
        assert_eq!(player.position(), 30_000);
        assert_eq!(player.frame().unwrap().0, 299);
        player.toggle();
        assert_eq!((player.playing, player.position()), (true, 0));
    }

    #[test]
    fn seeking_finds_the_frame_without_reading_the_rest() {
        let mut player = Player::new(recording(3000));
        settle(&mut player, 20, 10);
        player.playing = false;
        player.seek(201_234);
        assert!(player.frame().is_none());
        let reads = settle(&mut player, 20, 10);
        assert!(reads <= 6, "{reads} reads");
        assert_eq!(player.frame().unwrap().0, 2012);
        // Back where it has been: the times are known.
        player.seek(150);
        settle(&mut player, 20, 10);
        assert_eq!(player.frame().unwrap().0, 1);
    }

    #[test]
    fn holds_a_bounded_amount() {
        let mut player = Player::new(recording(400));
        player.speed = 4.;
        for _ in 0..900 {
            settle(&mut player, 10, 1024 * 1024);
            assert!(player.bytes <= MAX_HELD + 10 * 1024 * 1024);
            assert!(player.frame().is_some());
            player.advance(16.);
        }
    }

    #[test]
    fn a_failed_read_stops_it_until_asked_again() {
        let mut player = Player::new(recording(5));
        let from = player.wanted().unwrap();
        assert_eq!(player.wanted(), None, "one read at a time");
        player.arrived(from, Err("gone".into()));
        assert_eq!(player.error.as_deref(), Some("gone"));
        assert_eq!(player.wanted(), None);
        player.toggle();
        assert_eq!(player.wanted(), Some(0));
    }

    #[test]
    fn steps_are_listed_once() {
        let mut player = Player::new(recording(40));
        settle(&mut player, 20, 10);
        player.seek(0);
        let again = page(&player.recording.clone(), 0, 20, 10);
        player.reading = Some(0);
        player.arrived(0, Ok(again));
        assert_eq!(player.steps.len(), 2);
        player.seek(2_050);
        assert_eq!(player.step(), Some(1));
    }
}
