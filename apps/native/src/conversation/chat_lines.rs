//! The two lines a chat draws between its messages: where a new day starts,
//! and where what the reader has not seen starts. The phone page draws them by
//! the same rules (`services/hub-rs/assets/web/m-next/js/lines.js`); both are
//! held to `tests/fixtures/chat-lines.json`, so change them together.
use chrono::NaiveDate;
use std::collections::BTreeMap;

/// What a transcript row is to the lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// What the reader said.
    Mine,
    /// A message to them: a reply in view, a worker's report, an update.
    Message,
    /// Everything else: calls, thinking, notices, remarks folded away.
    #[default]
    Quiet,
}

/// One row, as far as the lines care.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub kind: Kind,
    /// Its own time (ms). Never guessed: a row without one starts no day.
    pub at: Option<i64>,
    /// Drawn as one with the row before it (a card of calls, a turn's folded
    /// work): no line goes between them.
    pub joined: bool,
}

/// A line over a row: the day that starts there, what is unseen from there
/// on, or both in one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub day: Option<NaiveDate>,
    pub unseen: Option<Unseen>,
}

/// How many messages are unseen; `None` when one of them has no time to tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unseen(pub Option<usize>);

impl Line {
    /// The words on the line: the day, and what is new.
    pub fn words(&self, today: NaiveDate) -> (Option<String>, Option<String>) {
        (
            self.day.map(|day| super::timing::day_name(day, today)),
            self.unseen.map(|Unseen(count)| match count {
                Some(count) => format!("{count} new"),
                None => "New".into(),
            }),
        )
    }
}

/// What comes before the rows given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Before {
    /// Nothing: the first row begins the chat.
    #[default]
    Nothing,
    /// Older messages, not read yet: their day is not known.
    Unread,
    /// An earlier part of the chat, whose last day this was.
    Day(NaiveDate),
}

/// The rows the lines go above. `unseen`: the times ([`Reading::unseen`])
/// between which messages are unseen.
pub fn chat_lines(
    rows: &[Place],
    before: Before,
    unseen: Option<(i64, Option<i64>)>,
    today: NaiveDate,
    day_of: impl Fn(i64) -> Option<NaiveDate>,
) -> BTreeMap<usize, Line> {
    let mut lines = BTreeMap::<usize, Line>::new();
    let mut latest = match before {
        Before::Day(day) => Some(day),
        _ => None,
    };
    for (ix, row) in rows.iter().enumerate() {
        if row.kind == Kind::Quiet {
            continue;
        }
        let Some(day) = row.at.and_then(&day_of) else {
            continue;
        };
        // A clock that ran back starts no day again.
        if latest.is_some_and(|latest| day <= latest) {
            continue;
        }
        let starts = match latest {
            Some(_) => true,
            // The first day: not when it is today, and not when older
            // messages may be from it too.
            None => before == Before::Nothing && day != today,
        };
        latest = Some(day);
        if starts {
            let at = place(rows, ix, |at| day_of(at) == Some(day));
            lines.entry(at).or_default().day = Some(day);
        }
    }
    if let Some((from, until)) = unseen {
        let fresh = |at: i64| at > from && until.is_none_or(|until| at <= until);
        let mut count = 0;
        let mut first = None;
        let mut untimed = false;
        for (ix, row) in rows.iter().enumerate() {
            if row.kind != Kind::Message {
                continue;
            }
            match row.at {
                Some(at) if fresh(at) => {
                    first.get_or_insert(ix);
                    count += 1;
                }
                None => untimed |= first.is_some(),
                _ => {}
            }
        }
        if let Some(first) = first {
            let at = place(rows, first, |at| at > from);
            lines.entry(at).or_default().unseen = Some(Unseen((!untimed).then_some(count)));
        }
    }
    lines
}

/// Whether the rows held reach back to something seen at `from`, so the first
/// unseen message is the one in them and not on an older page.
pub fn reaches(rows: &[Place], from: i64) -> bool {
    rows.iter().find_map(|row| row.at).is_some_and(|at| at <= from)
}

/// Where the line for message `ix` goes: over the work that led to it, as far
/// as that work belongs on this side of the line, and never inside something
/// drawn as one.
fn place(rows: &[Place], ix: usize, belongs: impl Fn(i64) -> bool) -> usize {
    let mut at = ix;
    while at > 0 && rows[at - 1].kind == Kind::Quiet && rows[at - 1].at.is_none_or(&belongs) {
        at -= 1;
    }
    while at < ix && rows[at].joined {
        at += 1;
    }
    at
}

/// What the reader has seen of the chat on screen, and where its line stands.
///
/// The line stays where it was put while they read: only a message that comes
/// after they have reached the end, unwatched, moves it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// Read since the chat was opened. Until then nothing is unseen.
    opened: bool,
    /// Everything up to here has been looked at.
    seen: i64,
    /// The line: messages after this are the new ones.
    from: Option<i64>,
    /// The newest there was when they reached the end: later ones came while
    /// they watched, and are not counted.
    until: Option<i64>,
    /// The line has been on a screen they looked at, so another client reading
    /// on does not take it from under them.
    noticed: bool,
}

impl Reading {
    /// The chat is on screen and read. `hub`: up to when any client had looked
    /// at it (`None`: none ever has, and then nothing is marked new). `newest`
    /// and `message`: the times of its newest row and newest message.
    pub fn open(&mut self, hub: Option<i64>, newest: i64, message: i64) {
        *self = Self {
            opened: true,
            seen: newest.max(hub.unwrap_or(0)),
            from: hub.filter(|hub| message > *hub),
            until: None,
            noticed: true,
        };
    }

    /// Everything up to here has been looked at (ms).
    pub fn up_to(&self) -> i64 {
        self.seen
    }

    pub fn opened(&self) -> bool {
        self.opened
    }

    /// The chat as it stands. `watching`: its end is on a screen looked at;
    /// `front`: the window is, wherever in the chat it is.
    pub fn look(&mut self, newest: i64, message: i64, watching: bool, front: bool) {
        if !self.opened {
            return;
        }
        if watching {
            if self.from.is_some() && self.until.is_none() {
                self.until = Some(newest);
            }
            self.seen = self.seen.max(newest);
            self.noticed = true;
        } else if message > self.seen && (self.from.is_none() || self.until.is_some()) {
            self.from = Some(self.seen);
            self.until = None;
            self.noticed = front;
        }
    }

    /// Back in the window after being `away`. True when something new came in
    /// the meantime, to be shown its start. A line already read to the end of
    /// goes, unless this was only a glance elsewhere.
    pub fn back(&mut self, newest: i64, glance: bool) -> bool {
        if !self.opened {
            return false;
        }
        if self.from.is_some() && !self.noticed {
            self.noticed = true;
            self.seen = self.seen.max(newest);
            return true;
        }
        if self.until.is_some() && !glance {
            (self.from, self.until) = (None, None);
        }
        false
    }

    /// The reader sent a message: they are up to date.
    pub fn sent(&mut self, newest: i64) {
        (self.from, self.until) = (None, None);
        self.seen = self.seen.max(newest);
    }

    /// A client (this one too) had looked up to `at`.
    pub fn seen_elsewhere(&mut self, at: i64) {
        if let Some(from) = self.from.as_mut().filter(|_| !self.noticed) {
            *from = at.max(*from);
        }
        self.seen = self.seen.max(at);
    }

    /// The times between which messages are unseen, for [`chat_lines`].
    pub fn unseen(&self) -> Option<(i64, Option<i64>)> {
        self.from.map(|from| (from, self.until))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::timing::{day_in, next_midnight};
    use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone, Utc};
    use serde_json::Value;

    /// New York in 2026: clocks went forward on March 8 and back on November 1.
    #[derive(Clone, Debug)]
    struct NewYork;
    impl NewYork {
        fn hours(utc: &NaiveDateTime) -> i32 {
            let at = |s| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
            if (at("2026-03-08 07:00")..at("2026-11-01 06:00")).contains(utc) {
                -4
            } else {
                -5
            }
        }
    }
    impl TimeZone for NewYork {
        type Offset = FixedOffset;
        fn from_offset(_: &FixedOffset) -> Self {
            Self
        }
        fn offset_from_local_date(&self, _: &NaiveDate) -> chrono::LocalResult<FixedOffset> {
            unimplemented!()
        }
        fn offset_from_local_datetime(
            &self,
            local: &NaiveDateTime,
        ) -> chrono::LocalResult<FixedOffset> {
            let fits = |hours: i32| {
                let utc = *local - chrono::Duration::hours(hours.into());
                Self::hours(&utc) == hours
            };
            let offset = |hours: i32| FixedOffset::east_opt(hours * 3600).unwrap();
            match (fits(-4), fits(-5)) {
                (true, true) => chrono::LocalResult::Ambiguous(offset(-4), offset(-5)),
                (true, false) => chrono::LocalResult::Single(offset(-4)),
                (false, true) => chrono::LocalResult::Single(offset(-5)),
                (false, false) => chrono::LocalResult::None,
            }
        }
        fn offset_from_utc_date(&self, _: &NaiveDate) -> FixedOffset {
            unimplemented!()
        }
        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            FixedOffset::east_opt(Self::hours(utc) * 3600).unwrap()
        }
    }

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/chat-lines.json")).unwrap()
    }
    fn ms(value: &Value) -> Option<i64> {
        value
            .as_str()
            .map(|s| DateTime::parse_from_rfc3339(s).unwrap().timestamp_millis())
    }

    #[test]
    fn the_lines_go_where_the_shared_cases_say() {
        let cases = fixture()["lines"].as_array().unwrap().clone();
        assert!(cases.len() >= 20);
        for case in &cases {
            let name = &case["name"];
            let day = |at| day_in(&NewYork, at);
            let rows: Vec<Place> = case["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| Place {
                    kind: match row[0].as_str().unwrap() {
                        "mine" => Kind::Mine,
                        "message" => Kind::Message,
                        _ => Kind::Quiet,
                    },
                    at: ms(&row[1]),
                    joined: row[2] == "joined",
                })
                .collect();
            let today = day(ms(&case["now"]).unwrap()).unwrap();
            let before = match &case["before"] {
                Value::Null => Before::Nothing,
                v if v == "unread" => Before::Unread,
                v => Before::Day(day(ms(v).unwrap()).unwrap()),
            };
            let unseen = ms(&case["from"]).map(|from| (from, ms(&case["until"])));
            let drawn: serde_json::Map<String, Value> =
                chat_lines(&rows, before, unseen, today, day)
                    .iter()
                    .map(|(ix, line)| {
                        let (day, new) = line.words(today);
                        let words: Vec<_> = day.into_iter().chain(new).collect();
                        (ix.to_string(), words.join(" · ").into())
                    })
                    .collect();
            assert_eq!(Value::Object(drawn), case["lines"], "{name}");
        }
    }

    #[test]
    fn the_line_stays_while_reading_and_moves_as_the_shared_cases_say() {
        let cases = fixture()["reading"].as_array().unwrap().clone();
        assert!(cases.len() >= 10);
        for case in &cases {
            let mut reading = Reading::default();
            for (n, step) in case["steps"].as_array().unwrap().iter().enumerate() {
                let at = |key: &str| step[key].as_i64().unwrap_or(0);
                let message = step["message"].as_i64().unwrap_or(at("newest"));
                match step["do"].as_str().unwrap() {
                    "open" => reading.open(step["hub"].as_i64(), at("newest"), message),
                    "look" => reading.look(
                        at("newest"),
                        message,
                        step["watching"] == true,
                        step["front"] == true,
                    ),
                    "back" => {
                        let show = reading.back(at("newest"), step["glance"] == true);
                        assert_eq!(show, step["shows"] == true, "{} step {n}", case["name"]);
                    }
                    "sent" => reading.sent(at("newest")),
                    "elsewhere" => reading.seen_elsewhere(at("at")),
                    other => panic!("no step {other}"),
                }
                let line = match reading.unseen() {
                    None => Value::Null,
                    Some((from, until)) => serde_json::json!([from, until]),
                };
                assert_eq!(line, step["line"], "{} step {n}", case["name"]);
            }
        }
    }

    #[test]
    fn midnight_is_found_across_clock_changes() {
        let at = |s: &str| {
            DateTime::parse_from_rfc3339(s)
                .unwrap()
                .timestamp_millis()
        };
        for (now, next) in [
            ("2026-06-10T15:00:00-04:00", "2026-06-11T00:00:00-04:00"),
            // A 23-hour day, then a 25-hour one.
            ("2026-03-08T00:00:00-05:00", "2026-03-09T00:00:00-04:00"),
            ("2026-11-01T00:00:00-04:00", "2026-11-02T00:00:00-05:00"),
        ] {
            assert_eq!(next_midnight(&NewYork, at(now)), Some(at(next)), "{now}");
        }
        assert_eq!(next_midnight(&Utc, i64::MAX), None);
    }

    #[test]
    fn older_pages_are_needed_until_something_seen_is_held() {
        let row = |at| Place {
            at,
            ..Default::default()
        };
        assert!(reaches(&[row(None), row(Some(5)), row(Some(9))], 5));
        assert!(!reaches(&[row(None), row(Some(6))], 5));
        assert!(!reaches(&[], 5));
    }
}
