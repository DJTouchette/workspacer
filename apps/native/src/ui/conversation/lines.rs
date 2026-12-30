//! The day line and the unseen line. Each is drawn inside the list item of the
//! row it stands over, so rows keep their list indices: earlier pages, search
//! jumps, the turn rail and quotes find their rows as they always did.
//!
//! Where a line goes is [`chat_lines`]' to say, and what the reader has seen is
//! [`Reading`]'s. This tells them what is on screen, keeps the hub's mark, and
//! takes the reader to the line.
use super::transcript::hidden_takeover;
use super::*;
use chrono::NaiveDate;
use std::collections::{BTreeMap, BTreeSet};
use wks_native::{
    conversation::{
        agent_message,
        chat_lines::{Before, Kind, Line, Place, Reading, Unseen, chat_lines, reaches},
        link_updates::link_update,
        presentation as content,
        state::EarlierParts,
        transcript::Row,
    },
    requests::SessionsRequest,
};

/// Older pages read to find where the unseen messages start; past them the
/// line goes over the oldest message held.
const PAGES_TO_LINE: u8 = 5;
/// A connection that dropped for no longer than this missed nothing.
const BLIP_MS: i64 = 30_000;
/// How long the midnight timer sleeps at most: a computer that slept does not
/// wake it on time.
const DAY_CHECK: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// What the lines were last worked out from.
struct LinesKey {
    /// Weak, not a bare address: a later view cannot take this one's place.
    view: std::sync::Weak<View>,
    follow: bool,
    front: bool,
    simplified: bool,
}

impl LinesKey {
    fn same(&self, other: &Self) -> bool {
        self.view.ptr_eq(&other.view)
            && (self.follow, self.front, self.simplified)
                == (other.follow, other.front, other.simplified)
    }
}

/// One row as read for the lines; kept while the row is the same.
struct ReadRow {
    row: std::sync::Weak<Row>,
    kind: Kind,
    at: Option<i64>,
}

#[derive(Default)]
pub(in crate::ui) struct ChatLines {
    key: Option<LinesKey>,
    /// The chat they are for ([`Workspace::chat_owner`]).
    owner: String,
    rows: Vec<ReadRow>,
    at: BTreeMap<usize, Line>,
    /// The rows with a line, by key: indices move when an older page loads.
    keys: BTreeSet<u64>,
    /// The day lines of the parts before a provider switch, by their row
    /// numbers there, and the last day of them.
    earlier: (
        std::sync::Weak<EarlierParts>,
        BTreeMap<usize, Line>,
        Option<NaiveDate>,
    ),
    today: NaiveDate,
    /// When `today` ends (ms), and the timer that redraws then.
    midnight: i64,
    day_timer: Option<gpui::Task<()>>,
    reading: Reading,
    /// The mark as last heard for this chat.
    heard: Option<i64>,
    /// The chat whose mark was asked for on this connection.
    asked: Option<String>,
    /// The newest message and whether the agent worked, as last marked.
    marked: Option<(i64, bool)>,
    /// The chat was on screen in the window at the last look, and when it
    /// stopped being (ms).
    front: bool,
    left: i64,
    /// The connection was up at the last look.
    connected: bool,
    /// A message from before this (ms) was not watched arriving: when the chat
    /// came back on screen, or the connection back up.
    since: i64,
    /// Take the reader to the unseen line once it is known where it is.
    land: bool,
    pages: u8,
    /// Set by the reader's own send.
    pub sent: bool,
}

impl ChatLines {
    /// The reader was taken somewhere else than the unseen line.
    pub(super) fn leave_place(&mut self) {
        self.land = false;
    }
}

impl Workspace {
    /// Bring the lines up to date with what is on screen, tell the hub what was
    /// looked at, and go to the unseen line when the chat has just been opened
    /// or come back to. Called for every view, on activation, and before each
    /// frame: it returns at once unless something it reads has changed.
    pub(in crate::ui) fn sync_chat_lines(&mut self, window: &Window, cx: &mut Context<Self>) {
        let now = timing::now_ms();
        let shown = self.screen == Screen::Conversation && !self.new_session;
        let key = LinesKey {
            view: Arc::downgrade(&self.view),
            follow: self.follow,
            front: shown && window.is_window_active(),
            simplified: self.settings.simplified_chat,
        };
        let new_day = now >= self.lines.midnight;
        if !new_day
            && !self.lines.sent
            && self.lines.key.as_ref().is_some_and(|held| held.same(&key))
        {
            return;
        }
        if new_day {
            self.lines.today = day(now).unwrap_or_default();
            self.lines.midnight = timing::next_midnight(&chrono::Local, now).unwrap_or(i64::MAX);
            self.watch_midnight(cx);
        }
        let front = key.front;
        self.lines.key = Some(key);
        let owner = self.chat_owner();
        if self.lines.owner != owner {
            self.lines = ChatLines {
                owner,
                today: self.lines.today,
                midnight: self.lines.midnight,
                day_timer: self.lines.day_timer.take(),
                key: self.lines.key.take(),
                ..Default::default()
            };
        }
        if !self.view.shell.connected {
            self.lines.asked = None;
            self.lines.connected = false;
        }
        if self.view.conversation.loading {
            return;
        }
        let places = self.read_places();
        // A child's chat has days, and no marks of its own.
        if self.view.sessions.child.is_none() && self.view.shell.connected {
            self.read_on(&places, front, now);
        }
        let lines = self.place_lines(&places);
        self.set_lines(lines, window);
        self.go_to_unseen(cx);
    }

    /// The transcript's rows as the lines see them.
    fn read_places(&mut self) -> Vec<Place> {
        let view = self.view.clone();
        let rows = &view.conversation.transcript.rows;
        let mut held = std::mem::take(&mut self.lines.rows);
        held.truncate(rows.len());
        for (ix, row) in rows.iter().enumerate() {
            if held
                .get(ix)
                .is_some_and(|read| std::ptr::eq(read.row.as_ptr(), Arc::as_ptr(row)))
            {
                continue;
            }
            let read = ReadRow {
                row: Arc::downgrade(row),
                kind: kind(row),
                at: row_time(row),
            };
            match held.get_mut(ix) {
                Some(slot) => *slot = read,
                None => held.push(read),
            }
        }
        let places = held
            .iter()
            .enumerate()
            .map(|(ix, read)| {
                // Work folded into its turn's line, and a card of calls, read
                // as one: whether or not they are open.
                let folded = self.fold_of(ix);
                let joined = folded
                    .as_ref()
                    .is_some_and(|(folds, turn, _)| folds.turns[*turn].first != ix)
                    || self.hides(ix)
                    || self.group_of(ix).is_some_and(|span| span.start != ix);
                let quiet =
                    folded.is_some() || read.kind == Kind::Mine && self.is_takeover(&rows[ix]);
                Place {
                    kind: if quiet { Kind::Quiet } else { read.kind },
                    at: read.at,
                    joined,
                }
            })
            .collect();
        self.lines.rows = held;
        places
    }

    /// Follow what the reader has seen, and keep the hub's mark of it.
    fn read_on(&mut self, places: &[Place], front: bool, now: i64) {
        let Some(session) = self.view.sessions.selected.clone() else {
            return;
        };
        let newest = places.iter().filter_map(|row| row.at).max().unwrap_or(0);
        let message = places
            .iter()
            .filter(|row| row.kind == Kind::Message)
            .filter_map(|row| row.at)
            .max()
            .unwrap_or(0);
        let hub = self.view.sessions.read_up_to(session.as_str());
        if hub.is_none() && self.lines.asked.as_deref() != Some(session.as_str()) {
            let read = SessionsRequest::Read {
                session: session.to_string(),
            };
            if self.ask_quietly(Command::Request(read.into())) {
                self.lines.asked = Some(session.to_string());
            }
        }
        let was_front = std::mem::replace(&mut self.lines.front, front);
        if front && !was_front {
            self.lines.since = now;
        }
        if !std::mem::replace(&mut self.lines.connected, true) {
            self.lines.since = self.lines.since.max(now - BLIP_MS);
        }
        if !self.lines.reading.opened() {
            // The hub's mark has to be read before this window moves it. One
            // that has none, or will not say, marks nothing as new.
            let slot = &self.view.sessions.read_mark;
            let unanswered = hub.is_none()
                && self
                    .view
                    .may_call(wks_native::kernel::methods::SESSION_READ_GET)
                && !(slot.failure().is_some()
                    && matches!(&slot.request, Some(SessionsRequest::Read { session: s }) if *s == session.as_str()));
            if !front || unanswered || places.is_empty() {
                return;
            }
            self.lines.reading.open(hub.flatten(), newest, message);
            self.lines.heard = hub.flatten();
            self.lines.land = true;
        } else {
            if hub.flatten() != self.lines.heard {
                self.lines.heard = hub.flatten();
                if let Some(at) = self.lines.heard {
                    self.lines.reading.seen_elsewhere(at);
                }
            }
            let late = message > self.lines.reading.up_to() && message < self.lines.since;
            if std::mem::take(&mut self.lines.sent) {
                self.lines.reading.sent(newest);
                self.lines.land = false;
            } else if front && (!was_front || late) {
                // Whatever came while this was not on screen is not seen yet.
                self.lines.reading.look(newest, message, false, false);
                let glance = !late && now - self.lines.left < AWAY_AFTER.as_millis() as i64;
                if self.lines.reading.back(newest, glance) && self.follow {
                    self.lines.land = true;
                }
            } else {
                self.lines
                    .reading
                    .look(newest, message, front && self.follow, front);
            }
        }
        if was_front && !front {
            self.lines.left = now;
        }
        let working = self.selected_session().is_some_and(Session::working);
        let mark = (message, working);
        if front && self.lines.reading.up_to() >= message && self.lines.marked != Some(mark) {
            let read = SessionsRequest::MarkRead {
                session: session.to_string(),
                at: newest,
            };
            if self.ask_quietly(Command::Request(read.into())) {
                self.lines.marked = Some(mark);
            }
        }
    }

    /// Ask for something the reader did not: one that cannot be sent is tried
    /// again at the next change, and shows no notice.
    pub(super) fn ask_quietly(&self, command: Command) -> bool {
        self.controller.command(command).is_ok()
    }

    fn place_lines(&mut self, places: &[Place]) -> BTreeMap<usize, Line> {
        let transcript = &self.view.conversation.transcript;
        let older = transcript.has_older || transcript.omitted;
        let more = transcript.has_older && self.view.shell.connected;
        let loading = self.view.conversation.loading_older;
        let mut unseen = self.lines.reading.unseen();
        let mut short = false;
        if let Some((from, _)) = unseen
            && older
            && !reaches(places, from)
        {
            if more && self.lines.pages < PAGES_TO_LINE {
                if !loading && self.ask_quietly(Command::LoadOlder) {
                    self.lines.pages += 1;
                }
                unseen = None;
            }
            short = true;
        }
        let before = if older {
            Before::Unread
        } else {
            self.before_first_row()
        };
        let mut lines = chat_lines(places, before, unseen, self.lines.today, day);
        if short {
            // Some are older than what is held, so they are not all counted.
            for line in lines.values_mut() {
                line.unseen = line.unseen.map(|_| Unseen(None));
            }
        }
        lines
    }

    /// What stands before the session's own first row: the parts it continues.
    fn before_first_row(&mut self) -> Before {
        if self.view.sessions.child.is_some() {
            return Before::Nothing;
        }
        let Some(session) = self
            .selected_session()
            .filter(|session| !session.continues_from.is_empty())
        else {
            return Before::Nothing;
        };
        let parts = self
            .view
            .conversation
            .earlier
            .value
            .clone()
            .filter(|parts| parts.session == session.id.as_str());
        let Some(parts) = parts else {
            return Before::Unread;
        };
        self.earlier_lines(&parts);
        self.lines.earlier.2.map_or(Before::Unread, Before::Day)
    }

    /// The day lines of the parts before a provider switch.
    pub(in crate::ui) fn earlier_lines(
        &mut self,
        parts: &Arc<EarlierParts>,
    ) -> BTreeMap<usize, Line> {
        let today = self.lines.today;
        let earlier = &mut self.lines.earlier;
        if !std::ptr::eq(earlier.0.as_ptr(), Arc::as_ptr(parts)) {
            let rows: Vec<Place> = parts
                .parts
                .iter()
                .enumerate()
                .flat_map(|(ix, part)| {
                    part.rows.iter().map(move |row| Place {
                        kind: if hidden_takeover(ix, row) {
                            Kind::Quiet
                        } else {
                            kind(row)
                        },
                        at: row_time(row),
                        // Drawn as nothing: no line goes over it.
                        joined: hidden_takeover(ix, row),
                    })
                })
                .collect();
            let before = if parts.parts.first().is_some_and(|part| part.omitted) {
                Before::Unread
            } else {
                Before::Nothing
            };
            let lines = chat_lines(&rows, before, None, today, day);
            let last = rows
                .iter()
                .filter(|row| row.kind != Kind::Quiet)
                .filter_map(|row| row.at.and_then(day))
                .max();
            *earlier = (Arc::downgrade(parts), lines, last);
        }
        earlier.1.clone()
    }

    /// Put the lines over their rows, keeping the reader where they are: a row
    /// that gained or lost one is measured again.
    fn set_lines(&mut self, lines: BTreeMap<usize, Line>, window: &Window) {
        let view = self.view.clone();
        let rows = &view.conversation.transcript.rows;
        let keys: BTreeSet<u64> = lines.keys().map(|ix| rows[*ix].key).collect();
        let held = std::mem::replace(&mut self.lines.keys, keys);
        self.lines.at = lines;
        let keys = &self.lines.keys;
        if held == *keys || self.list.item_count() != rows.len() {
            return;
        }
        let top = self.list.logical_scroll_top();
        for (ix, row) in rows.iter().enumerate() {
            if held.contains(&row.key) != keys.contains(&row.key) {
                self.list.splice(ix..ix + 1, 1);
            }
        }
        if self.follow && window.is_window_active() && self.screen == Screen::Conversation {
            self.list.scroll_to(ListOffset {
                item_ix: rows.len(),
                offset_in_item: px(0.),
            });
        } else if let Some(row) = rows.get(top.item_ix) {
            // The line comes and goes above what the row says.
            let height = px(chat::MARKER_HEIGHT);
            let offset_in_item = match (held.contains(&row.key), keys.contains(&row.key)) {
                (false, true) if top.offset_in_item > px(0.) => top.offset_in_item + height,
                (true, false) => (top.offset_in_item - height).max(px(0.)),
                _ => top.offset_in_item,
            };
            self.list.scroll_to(ListOffset {
                item_ix: top.item_ix,
                offset_in_item,
            });
        }
    }

    /// Go to the unseen line, once: when it fits on the screen with everything
    /// after it, the chat stays at its end.
    fn go_to_unseen(&mut self, cx: &mut Context<Self>) {
        if !self.lines.land || self.lines.reading.unseen().is_none() {
            self.lines.land = false;
            return;
        }
        // They have scrolled since: they are where they want to be.
        if !self.follow {
            self.lines.land = false;
            return;
        }
        // Not placed yet: an older page is on its way.
        let Some((&row, _)) = self.lines.at.iter().find(|(_, line)| line.unseen.is_some()) else {
            return;
        };
        self.lines.land = false;
        self.smooth_scroll.stop();
        self.pause_follow();
        self.list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    /// Redraw when the day ends, however long the chat has been open.
    fn watch_midnight(&mut self, cx: &mut Context<Self>) {
        if self.lines.day_timer.is_some() {
            return;
        }
        self.lines.day_timer = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(left) = this.read_with(cx, |this, _| {
                    (this.lines.midnight - timing::now_ms()).max(0) as u64
                }) else {
                    return;
                };
                let sleep = std::time::Duration::from_millis(left + 50).min(DAY_CHECK);
                cx.background_executor().timer(sleep).await;
                let _ = this.update(cx, |this, cx| {
                    if timing::now_ms() >= this.lines.midnight {
                        cx.notify();
                    }
                });
            }
        }));
    }

    /// The line over row `ix`, if one goes there.
    pub(in crate::ui) fn render_line_at(&self, ix: usize) -> Option<Div> {
        self.lines.at.get(&ix).map(|line| self.render_line(line))
    }

    /// "Today" between two thin rules; what is unseen in the accent colour at
    /// the right end of one, and both together there where they meet.
    pub(in crate::ui) fn render_line(&self, line: &Line) -> Div {
        let p = self.palette();
        let (day, unseen) = line.words(self.lines.today);
        let words = day.iter().chain(&unseen).cloned().collect::<Vec<_>>();
        let selector = format!("chat-line:{}", words.join(" · "));
        let rule = |color| div().flex_1().h(px(1.)).bg(color);
        let centred = unseen.is_none();
        let edge = if !centred {
            gpui::Hsla::from(rgb(p.accent)).opacity(alpha::RULE)
        } else {
            rgb(p.border).into()
        };
        div()
            .debug_selector(move || selector.clone())
            .w_full()
            .h(px(chat::MARKER_HEIGHT))
            .flex()
            .items_center()
            .gap_3()
            .text_size(px(scale::CAPTION))
            .child(rule(edge))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(day.map(|day| div().text_color(rgb(p.muted)).child(day)))
                    .when(words.len() > 1, |d| {
                        d.child(div().text_color(rgb(p.muted)).child("·"))
                    })
                    .children(unseen.map(|new| div().text_color(rgb(p.accent)).child(new))),
            )
            .when(centred, |d| d.child(rule(edge)))
    }
}

/// What a row is to the lines, before folds and takeovers.
fn kind(row: &Row) -> Kind {
    if row.tool.is_some() {
        return Kind::Quiet;
    }
    match row.role.as_str() {
        "Assistant" => Kind::Message,
        // A worker's report, a pull request's news and another agent's
        // message arrive as the user's turn, and are not what the user said.
        "You"
            if content::fleet(&row.text).is_some()
                || link_update(&row.text).is_some()
                || agent_message(&row.text).is_some() =>
        {
            Kind::Message
        }
        "You" | "Command" => Kind::Mine,
        _ => Kind::Quiet,
    }
}

fn row_time(row: &Row) -> Option<i64> {
    row.timestamp_ms
        .or_else(|| row.timestamp.as_deref().and_then(timing::parse_timestamp))
}

/// The reader's own day a time falls on.
fn day(at: i64) -> Option<NaiveDate> {
    #[cfg(test)]
    let at = at + to_noon();
    timing::local_day(at)
}

/// From now to today's noon (ms). Tests tell the day as if it were noon, or a
/// message from a few minutes ago would be yesterday's just after midnight.
#[cfg(test)]
pub(in crate::ui) fn to_noon() -> i64 {
    static SHIFT: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *SHIFT.get_or_init(|| {
        let now = chrono::Local::now();
        let into_day = chrono::Timelike::num_seconds_from_midnight(&now);
        (12 * 60 * 60 - i64::from(into_day)) * 1000
    })
}

#[cfg(test)]
impl ChatLines {
    /// As if the chat were read `days` ago, until the midnight that ends it.
    pub fn pretend_day(&mut self, days: i64) {
        self.today = day(timing::now_ms()).unwrap() - chrono::Duration::days(days);
        self.midnight = i64::MAX;
        self.key = None;
    }

    /// What each line says, by row.
    pub fn words(&self) -> Vec<(usize, String)> {
        self.at
            .iter()
            .map(|(ix, line)| {
                let (day, new) = line.words(self.today);
                let words: Vec<_> = day.into_iter().chain(new).collect();
                (*ix, words.join(" · "))
            })
            .collect()
    }

    pub fn pass_midnight(&mut self) {
        self.midnight = 0;
    }
}
