//! Find in the chat (`Ctrl+F`): a bar under the title that goes to each place
//! the whole conversation says something, reading back to it when it is not
//! loaded. `Ctrl+K`'s Messages open their session through it too.
use super::*;
use gpui_component::input::InputEvent;
use gpui_component::text::TextMarks;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use wks_native::conversation::find::{At, Found, Match};
use wks_native::conversation::transcript::Row;
use wks_native::requests::ConversationRequest;
use wks_native::sessions::search::SearchHit;
use workspacer_kernel::search_text::Words;

/// Typing settles before the conversation is looked through.
const DELAY: Duration = Duration::from_millis(180);
const BAR_WIDTH: f32 = 420.;
/// Frames to bring a match into view in: heights off screen are estimates
/// until drawn, so the first try may miss.
const MAX_AIMS: u8 = 8;

/// What the hub was last asked, and where the conversation stood then.
#[derive(Clone, PartialEq)]
struct Asked {
    query: String,
    seq: Option<u64>,
}

/// The row that shows the match gone to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    /// A row of the session shown, by key.
    Row(u64),
    /// A row of its earlier parts, counted over all of them.
    Earlier(usize),
}

/// Why a match is not on screen.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Missed {
    TooFar,
    /// In an earlier part, past what is shown of it here.
    InPart,
}

pub(in crate::ui) struct FindUi {
    open: bool,
    input: Entity<InputState>,
    _watch: gpui::Subscription,
    pending: Option<gpui::Task<()>>,
    /// The conversation the bar was opened over.
    owner: String,
    /// The one shown while the palette's is still to come.
    leaving: Option<String>,
    asked: Option<Asked>,
    /// The number of the request whose answer is `found`.
    answered: u64,
    found: Option<Rc<Found>>,
    /// Only the rows held were looked through.
    partly: bool,
    current: Option<usize>,
    /// The palette hit to start at, once it is among the matches.
    wanted: Option<SearchHit>,
    /// The match being gone to: its row is not known or not in view yet.
    aim: Option<Match>,
    spot: Option<Spot>,
    aims: u8,
    /// The read back to the match was asked for, after the one so numbered.
    asked_back: bool,
    back_before: u64,
    /// The row was drawn in the last frame, so its own place decides.
    drawn: bool,
    missed: Option<Missed>,
    painted: Rc<RefCell<Option<Vec<gpui::Pixels>>>>,
    height: gpui::Pixels,
}

impl FindUi {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in this chat"));
        let _watch = cx.subscribe_in(
            &input,
            window,
            |this: &mut Workspace, _, event: &InputEvent, _, cx| {
                // Text put there by the palette comes here too, already asked for.
                let text = this.find.input.read(cx).value();
                let asked = this.find.asked.as_ref();
                if this.find.open
                    && matches!(event, InputEvent::Change)
                    && asked.is_none_or(|asked| asked.query != text.trim())
                {
                    this.find_soon(cx);
                }
            },
        );
        Self {
            open: false,
            input,
            _watch,
            pending: None,
            owner: String::new(),
            leaving: None,
            asked: None,
            answered: 0,
            found: None,
            partly: false,
            current: None,
            wanted: None,
            aim: None,
            spot: None,
            aims: 0,
            asked_back: false,
            back_before: 0,
            drawn: false,
            missed: None,
            painted: Default::default(),
            height: px(0.),
        }
    }

    /// Drop the answer, keeping the bar.
    fn forget(&mut self) {
        self.asked = None;
        self.found = None;
        self.current = None;
        self.partly = false;
        self.missed = None;
        self.settle();
    }

    /// Stop going to a match, wherever that got to.
    fn settle(&mut self) {
        self.aim = None;
        self.aims = 0;
        self.drawn = false;
        self.painted.replace(None);
    }
}

impl Workspace {
    /// Whether there is a chat on screen to find something in.
    pub(in crate::ui) fn can_find(&self) -> bool {
        self.screen == Screen::Conversation
            && !self.new_session
            && self.view.sessions.selected.is_some()
    }

    pub(in crate::ui) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_find() {
            return;
        }
        let owner = self.chat_owner();
        if !self.find.open || self.find.owner != owner {
            self.find.forget();
            self.find.open = true;
            self.find.owner = owner;
            self.find.leaving = None;
            self.find_soon(cx);
        }
        self.focus_find(window, cx);
    }

    /// The field with its words selected, ready to be typed over.
    fn focus_find(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all_text(cx);
        });
        cx.notify();
    }

    /// Open the session of a palette hit at the message.
    pub(in crate::ui) fn find_hit(
        &mut self,
        hit: SearchHit,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.find.forget();
        self.find.pending = None;
        self.find.open = true;
        self.find.owner = hit.session_id.clone();
        self.find.leaving = Some(self.chat_owner());
        self.find.wanted = Some(hit);
        self.find.input.update(cx, |input, cx| {
            input.set_value(query.to_owned(), window, cx);
        });
        self.focus_find(window, cx);
        self.sync_find(cx);
    }

    /// True when there was a bar to close.
    pub(in crate::ui) fn close_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.find.open {
            return false;
        }
        let focused = self.find.input.read(cx).focus_handle(cx).is_focused(window);
        self.shut_find(cx);
        if focused {
            self.focus_editor(window, cx);
        }
        true
    }

    fn shut_find(&mut self, cx: &mut Context<Self>) {
        self.find.open = false;
        self.find.leaving = None;
        self.find.pending = None;
        self.find.wanted = None;
        self.find.spot = None;
        self.find.forget();
        if cx.has_global::<TextMarks>() {
            cx.remove_global::<TextMarks>();
        }
        cx.notify();
    }

    fn find_words(&self, cx: &App) -> Words {
        Words::new(&self.find.input.read(cx).value())
    }

    fn find_soon(&mut self, cx: &mut Context<Self>) {
        self.find.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.find.pending = None;
                this.ask_find(cx);
            });
        }));
        cx.notify();
    }

    /// Look the conversation through for what is typed now.
    fn ask_find(&mut self, cx: &mut Context<Self>) {
        if self.chat_owner() != self.find.owner {
            return;
        }
        let query = self.find.input.read(cx).value().trim().to_owned();
        let words = Words::new(&query);
        if words.is_empty() {
            self.find.forget();
            self.find.spot = None;
            self.mark_words(words, cx);
            cx.notify();
            return;
        }
        if self.view.conversation.loading && self.view.conversation.transcript.rows.is_empty() {
            // Asked once there is something to go to (see `sync_find`).
            return;
        }
        let new = self.find.asked.as_ref().is_none_or(|a| a.query != query);
        if new {
            self.find.forget();
            self.mark_words(words.clone(), cx);
        }
        self.find.asked = Some(Asked {
            query: query.clone(),
            seq: self.view.conversation.transcript.seq,
        });
        let reach = self.view.sessions.child.is_none()
            && self.view.shell.connected
            && self
                .view
                .may_call(wks_native::kernel::methods::SESSIONS_FIND);
        let Some(session) = self.view.sessions.selected.clone().filter(|_| reach) else {
            self.find_in_rows(&words, cx);
            return;
        };
        self.find.answered = self.view.conversation.find.number;
        let parts = self.selected_session().map_or_else(Vec::new, |session| {
            wks_native::shell::navigation::earlier_ids(&self.view.sessions.roster, session)
        });
        let request = ConversationRequest::Find {
            session,
            parts,
            query,
        };
        self.command(Command::Request(request.into()), cx);
        cx.notify();
    }

    fn mark_words(&self, words: Words, cx: &mut Context<Self>) {
        if words.is_empty() {
            if cx.has_global::<TextMarks>() {
                cx.remove_global::<TextMarks>();
            }
            return;
        }
        let background = gpui::Hsla::from(rgb(self.palette().warning)).opacity(alpha::RULE);
        cx.set_global(TextMarks {
            find: Rc::new(move |text| words.places(text)),
            background,
            painted: self.find.painted.clone(),
        });
    }

    fn find_in_rows(&mut self, words: &Words, cx: &mut Context<Self>) {
        let session = self.view.sessions.selected.clone().unwrap_or_default();
        let rows = &self.view.conversation.transcript.rows;
        let found = Found::in_rows(session.as_str(), rows, words);
        self.find.partly = self.view.conversation.transcript.has_older
            || self.view.conversation.transcript.omitted;
        self.take_found(Rc::new(found), cx);
    }

    /// Follow each new view: take the answer when it is in, and go on towards
    /// the match being gone to.
    pub(in crate::ui) fn sync_find(&mut self, cx: &mut Context<Self>) {
        if !self.find.open {
            return;
        }
        let owner = self.chat_owner();
        if owner != self.find.owner {
            if self.find.leaving != Some(owner) {
                self.shut_find(cx);
            }
            return;
        }
        if self.find.leaving.take().is_some() {
            // The palette's words are whole: no typing to wait for.
            self.find.pending = None;
        }
        if self.find.asked.is_none() && self.find.pending.is_none() {
            self.ask_find(cx);
        }
        let slot = &self.view.conversation.find;
        let ours = matches!(&slot.request, Some(ConversationRequest::Find { session, query, .. })
            if Some(session) == self.view.sessions.selected.as_ref()
                && self.find.asked.as_ref().is_some_and(|asked| asked.query == *query));
        if ours && !slot.loading && slot.number > self.find.answered {
            self.find.answered = slot.number;
            match slot.ready_shared().cloned() {
                Some(found) => {
                    self.find.partly = false;
                    self.take_found(Rc::new(Found::clone(&found)), cx);
                }
                // An older hub: what is loaded can still be looked through.
                None => {
                    let words = self.find_words(cx);
                    self.find_in_rows(&words, cx);
                }
            }
        }
        self.go_on(cx);
    }

    fn take_found(&mut self, found: Rc<Found>, cx: &mut Context<Self>) {
        let before = self
            .find
            .found
            .as_ref()
            .zip(self.find.current)
            .and_then(|(found, ix)| found.matches.get(ix).cloned());
        let matches = &found.matches;
        let wanted = self.find.wanted.take();
        let (current, go) = match (&before, &wanted) {
            // Asked again as the conversation went on: the reader stays.
            (Some(before), _) => {
                let kept = matches.iter().rposition(|m| m.same(before));
                (kept.or(matches.len().checked_sub(1)), kept.is_none())
            }
            (None, Some(hit)) => {
                let hit = matches.iter().rposition(|m| m.is_hit(hit));
                (hit.or(matches.len().checked_sub(1)), true)
            }
            (None, None) => (matches.len().checked_sub(1), true),
        };
        self.find.found = Some(found);
        self.find.current = current;
        if current.is_none() {
            self.find.spot = None;
        } else if go {
            self.go_to_match(cx);
        }
        cx.notify();
    }

    /// To the match before (`-1`, older) or after this one, round the ends.
    pub(in crate::ui) fn find_step(&mut self, step: isize, cx: &mut Context<Self>) {
        // Still typing: look now, and start at the newest.
        if self.find.pending.take().is_some() || self.find.asked.is_none() {
            self.ask_find(cx);
            return;
        }
        let count = self.find.found.as_ref().map_or(0, |f| f.matches.len());
        if let Some(current) = self.find.current.filter(|_| count > 0) {
            let next = (current as isize + step).rem_euclid(count as isize);
            self.find.current = Some(next as usize);
            self.go_to_match(cx);
        }
        // More was said since: the list catches up behind the step.
        let seq = self.view.conversation.transcript.seq;
        let behind = self.find.asked.as_ref().is_some_and(|a| a.seq != seq);
        if behind && !self.view.conversation.find.loading {
            self.ask_find(cx);
        }
    }

    fn go_to_match(&mut self, cx: &mut Context<Self>) {
        self.find.settle();
        self.find.spot = None;
        self.find.missed = None;
        self.find.asked_back = false;
        self.find.back_before = self
            .view
            .conversation
            .read_back
            .as_ref()
            .map_or(0, |b| b.number);
        self.find.aim = self
            .find
            .found
            .as_ref()
            .zip(self.find.current)
            .and_then(|(found, ix)| found.matches.get(ix).cloned());
        self.go_on(cx);
        cx.notify();
    }

    /// Bring the aimed match's row up, once it is loaded.
    fn go_on(&mut self, cx: &mut Context<Self>) {
        let Some(aim) = self.find.aim.clone().filter(|_| self.find.spot.is_none()) else {
            return;
        };
        let view = self.view.clone();
        let conversation = &view.conversation;
        if conversation.loading || conversation.transcript.rows.is_empty() {
            return;
        }
        let transcript = &conversation.transcript;
        let own = view.selected_id() == Some(aim.session.as_str());
        // Earlier parts stand above the first message, so all of the
        // session's own rows come first.
        let (row, place, from_end) = match (own, aim.at) {
            (true, At::Key(key)) => {
                match transcript.rows.iter().position(|row| row.key == key) {
                    Some(ix) => self.show_row(ix, cx),
                    None => self.miss(Missed::TooFar, cx),
                }
                return;
            }
            (true, At::Place(place)) if transcript.reaches(place) => {
                (transcript.row_at(place), place, aim.from_end)
            }
            (true, At::Place(place)) => (None, place, aim.from_end),
            (false, _) => {
                if !transcript.has_older {
                    self.show_earlier(&aim, cx);
                    return;
                }
                (None, 1, usize::MAX)
            }
        };
        if let Some(ix) = row {
            self.show_row(ix, cx);
            return;
        }
        let answer = conversation
            .read_back
            .as_ref()
            .filter(|back| back.place == place && back.number > self.find.back_before);
        if answer.is_some_and(|back| back.done) {
            self.miss(if own { Missed::TooFar } else { Missed::InPart }, cx);
        } else if answer.is_none()
            && !self.find.asked_back
            && let Some(session) = view.sessions.selected.clone()
        {
            self.find.asked_back = self.ask_quietly(Command::LoadBack {
                session,
                place,
                from_end,
            });
        }
    }

    fn miss(&mut self, why: Missed, cx: &mut Context<Self>) {
        self.find.settle();
        self.find.missed = Some(why);
        cx.notify();
    }

    /// Open whatever row `ix` is folded into and put it under the title.
    fn show_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        let view = self.view.clone();
        let rows = &view.conversation.transcript.rows;
        let row = &rows[ix];
        if self.fold_of(ix).is_some_and(|(_, _, open)| !open) {
            self.toggle_turn(row.key, cx);
        }
        let owner = self.chat_owner();
        let mut item = ix;
        if let Some(span) = self.group_of(ix) {
            let card = format!("work:{owner}:{}", tools::identity(&rows[span.start]));
            if ix + work::VISIBLE_STEPS < span.end {
                self.chat.open.insert(format!("{card}:earlier"), true);
            }
            self.chat.open.insert(card, true);
            // The last slot of a group draws the whole card.
            item = span.end - 1;
        }
        if row.tool.is_some() {
            self.tool_expansion.insert(tools::identity(row), true);
        }
        self.remeasure_chat();
        self.aim_at(Spot::Row(row.key));
        self.lines.leave_place();
        self.jump_to_row(item, cx);
    }

    fn show_earlier(&mut self, aim: &Match, cx: &mut Context<Self>) {
        let earlier = &self.view.conversation.earlier;
        let shown = |parts: &&Arc<_>| {
            let parts: &wks_native::conversation::state::EarlierParts = parts;
            self.view.selected_id() == Some(parts.session.as_str())
        };
        let Some(parts) = earlier.value.as_ref().filter(shown) else {
            // Read in the background for every such session.
            if earlier.failure().is_some() {
                self.miss(Missed::InPart, cx);
            }
            return;
        };
        let mut first = 0;
        let mut spot = None;
        for (part_ix, part) in parts.parts.iter().enumerate() {
            if part.session == aim.session
                && let At::Place(place) = aim.at
            {
                let rows = part.rows.iter().enumerate();
                spot = rows
                    .filter(|(_, row)| !transcript::hidden_takeover(part_ix, row))
                    .filter_map(|(ix, row)| Some((row.place.filter(|at| *at <= place)?, ix)))
                    .max()
                    .map(|(_, ix)| first + ix);
            }
            first += part.rows.len();
        }
        let Some(spot) = spot else {
            self.miss(Missed::InPart, cx);
            return;
        };
        self.aim_at(Spot::Earlier(spot));
        self.lines.leave_place();
        self.jump_to_row(0, cx);
    }

    fn aim_at(&mut self, spot: Spot) {
        self.find.spot = Some(spot);
        self.find.aims = MAX_AIMS;
        self.find.drawn = false;
        self.find.painted.replace(Some(Vec::new()));
    }

    /// Whether `row` is the match gone to last.
    pub(in crate::ui) fn found_row(&self, row: &Row) -> bool {
        self.find.open && self.find.spot == Some(Spot::Row(row.key))
    }

    pub(in crate::ui) fn found_earlier(&self, ix: usize) -> bool {
        self.find.open && self.find.spot == Some(Spot::Earlier(ix))
    }

    /// Set apart the row found, and watch where it is drawn.
    pub(in crate::ui) fn found_wash(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = self.palette();
        div()
            .debug_selector(|| "found-row".into())
            .absolute()
            .inset_0()
            .bg(gpui::Hsla::from(rgb(p.accent)).opacity(alpha::TONE))
            .rounded(px(p.control_radius))
            .child(chrome::measure(cx.entity().downgrade(), Self::found_drawn))
    }

    /// The band of the chat between the title (and this bar) and the dock,
    /// less a little so that a match is not at its very edge.
    fn reading_band(&self) -> (gpui::Pixels, gpui::Pixels) {
        let view = self.list.viewport_bounds();
        let top = view.top() + self.chat_top();
        let bottom = view.bottom() - self.dock_height() - px(48.);
        (top, bottom.max(top + px(1.)))
    }

    /// The found row was drawn at `bounds`: bring its first marked words into
    /// the reading band if they are not.
    fn found_drawn(&mut self, bounds: gpui::Bounds<gpui::Pixels>, cx: &mut Context<Self>) -> bool {
        self.find.drawn = true;
        if self.find.aims == 0 {
            return false;
        }
        let marks = self.find.painted.replace(Some(Vec::new()));
        let mark = marks
            .into_iter()
            .flatten()
            .filter(|y| *y >= bounds.top() && *y < bounds.bottom())
            .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let (top, bottom) = self.reading_band();
        // Words in a part of a long message that is not built yet: about as
        // far down it as they are through its text.
        let guess = || {
            if bounds.top() >= top && bounds.bottom() <= bottom {
                return None;
            }
            let Some(Spot::Row(key)) = self.find.spot else {
                return None;
            };
            let rows = &self.view.conversation.transcript.rows;
            let lower = rows.iter().find(|r| r.key == key)?.text.to_lowercase();
            let at = self.find_words(cx).best_place(&lower, 200)?;
            Some(bounds.top() + bounds.size.height * (at as f32 / lower.len().max(1) as f32))
        };
        let target = mark.or_else(guess).unwrap_or(bounds.top());
        if self.bring_to(target, top, bottom) {
            self.find.aims -= 1;
        } else {
            self.find.settle();
        }
        true
    }

    /// Scroll so that `target` is in the band; false when it already is.
    fn bring_to(&mut self, target: gpui::Pixels, top: gpui::Pixels, bottom: gpui::Pixels) -> bool {
        if target >= top && target <= bottom {
            return false;
        }
        let before = self.list.scroll_px_offset_for_scrollbar();
        self.list.scroll_by(target - (top + (bottom - top) / 4.));
        // At an end of the chat there is no further to go.
        self.list.scroll_px_offset_for_scrollbar() != before
    }

    /// The earlier parts were drawn at `column`: until the found row itself is
    /// drawn, go to where it should be.
    pub(in crate::ui) fn earlier_drawn(
        &mut self,
        column: gpui::Bounds<gpui::Pixels>,
        _: &mut Context<Self>,
    ) -> bool {
        let Some(Spot::Earlier(ix)) = self.find.spot else {
            return false;
        };
        if std::mem::take(&mut self.find.drawn) || self.find.aims == 0 {
            return false;
        }
        self.find.aims -= 1;
        let (top, bottom) = self.reading_band();
        let row = column.top() + self.extras.earlier_heights.1.above(ix);
        self.bring_to(row, top, bottom);
        true
    }

    /// The room above the first message: the title, and this bar.
    pub(in crate::ui) fn chat_top(&self) -> gpui::Pixels {
        let bar = if self.find.open {
            self.find.height + px(8.)
        } else {
            px(0.)
        };
        self.header_bounds.size.height + px(16.) + bar
    }

    /// Open the part a match is in, where the chat can show it.
    fn open_found_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.find.found.as_ref().zip(self.find.current);
        let Some(found) = current.and_then(|(found, ix)| found.matches.get(ix).cloned()) else {
            return;
        };
        let hit = SearchHit {
            session_id: found.session,
            kind: found.kind,
            snippet: found.snippet,
            timestamp: found.timestamp,
            ..Default::default()
        };
        let query = self.find.input.read(cx).value().to_string();
        self.open_search_hit(hit, &query, window, cx);
    }

    pub(in crate::ui) fn render_find_bar(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.find.open {
            return None;
        }
        let p = self.palette();
        let typed = !self.find_words(cx).is_empty();
        let found = self.find.found.clone();
        let many = found.as_ref().is_some_and(|f| !f.matches.is_empty());
        let looking = typed && found.is_none();
        let reading = self.find.aim.is_some()
            && self.find.spot.is_none()
            && self.view.conversation.loading_older;
        let count = match (&found, self.find.current) {
            (Some(found), Some(ix)) => format!("{} of {}", found.number(ix), found.total),
            (Some(_), None) if typed => "No matches".into(),
            _ => String::new(),
        };
        let note = match self.find.missed {
            Some(Missed::TooFar) => Some("This message is too far back to show here."),
            Some(Missed::InPart) => Some("This message is in an earlier part of the chat."),
            None if self.find.partly => Some("Only the messages loaded here were searched."),
            None if found
                .as_ref()
                .is_some_and(|f| f.older_omitted && (!many || self.find.current == Some(0))) =>
            {
                Some("The oldest messages could not be searched.")
            }
            None => None,
        };
        let step = |id: &'static str, label, icon, by: isize, cx: &mut Context<Self>| {
            self.icon_button(id, label, icon, many)
                .debug_selector(move || id.into())
                .when(many, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| this.find_step(by, cx)))
                })
        };
        let bar = div()
            .debug_selector(|| "find-bar".into())
            .key_context("ChatFind")
            .occlude()
            .relative()
            .w_full()
            .max_w(px(BAR_WIDTH))
            .px_2()
            .py_1()
            .flex()
            .flex_col()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .shadow(chrome::floating_shadow(p))
            .child(chrome::measure(
                cx.entity().downgrade(),
                |this: &mut Self, bounds, _| {
                    let changed = this.find.height != bounds.size.height;
                    this.find.height = bounds.size.height;
                    changed
                },
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.find.input).appearance(false)),
                    )
                    .child(
                        div()
                            .debug_selector(|| "find-count".into())
                            .flex_shrink_0()
                            .px_1()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .map(|d| {
                                if looking || reading {
                                    d.child(work::spinner(icon_size::SM))
                                } else {
                                    d.child(count)
                                }
                            }),
                    )
                    .child(step(
                        "find-older",
                        "Older match (Enter)",
                        IconName::ChevronUp,
                        -1,
                        cx,
                    ))
                    .child(step(
                        "find-newer",
                        "Newer match (Shift+Enter)",
                        IconName::ChevronDown,
                        1,
                        cx,
                    ))
                    .child(
                        self.icon_button("find-close", "Close (Esc)", IconName::Close, true)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_find(window, cx);
                            })),
                    ),
            )
            .children(note.map(|note| {
                div()
                    .debug_selector(|| "find-note".into())
                    .px_2()
                    .pb_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(div().flex_1().min_w_0().child(note))
                    .when(self.find.missed == Some(Missed::InPart), |d| {
                        d.child(self.button("find-open-part", "Open it", true).on_click(
                            cx.listener(|this, _, window, cx| this.open_found_part(window, cx)),
                        ))
                    })
            }));
        Some(
            div()
                .absolute()
                .top(self.header_bounds.size.height + px(8.))
                .left_0()
                .right_0()
                .px_5()
                .flex()
                .justify_center()
                .child(bar),
        )
    }
}
