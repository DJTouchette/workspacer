//! Find in the chat (`Ctrl+F`): a bar under the title that goes to each place
//! the whole conversation says something, reading back to it when it is not
//! loaded. `Ctrl+K`'s Messages open their session through it too.
use super::*;
use gpui_component::input::InputEvent;
use gpui_component::text::TextMarks;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use wks_native::conversation::find::{At, Found, Match};
use wks_native::conversation::state::ReadBackEnd;
use wks_native::conversation::transcript::Row;
use wks_native::requests::ConversationRequest;
use wks_native::sessions::search::SearchHit;
use workspacer_kernel::search_text::{Words, fold};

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
    log: Option<u64>,
}

/// Top edges of the marks painted, while someone wants to know.
type Painted = Rc<RefCell<Option<Vec<gpui::Pixels>>>>;

/// The call whose output or input holds the match gone to: its details show
/// the part with the words, and scroll to it. It stays when the bar closes,
/// so that they can still be read.
#[derive(Clone)]
pub(in crate::ui) struct FoundTool {
    call: String,
    words: Words,
    scroll: gpui::ScrollHandle,
    painted: Painted,
    /// Which of the marks painted are in the details.
    marks: Rc<Cell<(usize, usize)>>,
}

impl gpui::Global for FoundTool {}

impl FoundTool {
    pub(in crate::ui) fn of(call: &str, cx: &App) -> Option<Self> {
        let found = cx.try_global::<Self>()?;
        (!call.is_empty() && found.call == call).then(|| found.clone())
    }

    pub(in crate::ui) fn scroll(&self) -> &gpui::ScrollHandle {
        &self.scroll
    }

    /// Where the words are in `text`, if it has them all.
    pub(in crate::ui) fn place(&self, text: &str) -> Option<usize> {
        let at = self
            .words
            .all_in(&fold(text))
            .then(|| self.words.best_place(text, 200));
        at.flatten()
    }

    /// Goes first and last in the details, to tell their marks by.
    pub(in crate::ui) fn edge(&self, last: bool) -> impl IntoElement + use<> {
        let (painted, marks) = (self.painted.clone(), self.marks.clone());
        gpui::canvas(
            |_, _, _| (),
            move |_, _, _, _| {
                let count = painted.borrow().as_ref().map_or(0, Vec::len);
                let first = if last { marks.get().0 } else { count };
                marks.set((first, count));
            },
        )
        .absolute()
        .size_0()
    }
}

impl FoundTool {
    /// Scroll the details so that `mark` is in view; false when it is.
    fn bring(&self, mark: gpui::Pixels) -> bool {
        let view = self.scroll.bounds();
        if mark >= view.top() && mark <= view.bottom() - px(24.) {
            return false;
        }
        let before = self.scroll.offset();
        let y = before.y - (mark - view.top() - view.size.height / 4.);
        let y = y.max(-self.scroll.max_offset().height).min(px(0.));
        self.scroll.set_offset(gpui::point(before.x, y));
        y != before.y
    }
}

/// Where the most of `marks` are together, the first of equals: words apart
/// may each be all over a text.
fn densest(mut marks: Vec<gpui::Pixels>) -> Option<gpui::Pixels> {
    const TOGETHER: f32 = 60.;
    marks.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut best = (0, None);
    let mut end = 0;
    for (ix, mark) in marks.iter().enumerate() {
        while end < marks.len() && marks[end] <= *mark + px(TOGETHER) {
            end += 1;
        }
        if end - ix > best.0 {
            best = (end - ix, Some(*mark));
        }
    }
    best.1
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
    /// The way back to it could not be read.
    Failed,
    /// In output longer than its step shows.
    Hidden,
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
    /// Its item and the words it was found with: listed however many matches
    /// came after it.
    named: Option<(String, u64)>,
    /// The match being gone to: its row is not known or not in view yet.
    aim: Option<Match>,
    spot: Option<Spot>,
    aims: u8,
    /// The read back to the match was asked for, after the one so numbered.
    asked_back: bool,
    /// That read was seen under way.
    back_seen: bool,
    back_before: u64,
    /// The row was drawn in the last frame, so its own place decides.
    drawn: bool,
    missed: Option<Missed>,
    /// The conversation's places changed since it was looked through (a
    /// session that stopped, or started again): a step waits for new ones.
    renumbered: bool,
    queued: isize,
    /// The palette's message is not among the matches.
    lost_hit: bool,
    painted: Painted,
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
            named: None,
            aim: None,
            spot: None,
            aims: 0,
            asked_back: false,
            back_seen: false,
            renumbered: false,
            queued: 0,
            lost_hit: false,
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
        self.renumbered = false;
        self.queued = 0;
        self.lost_hit = false;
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
        self.find.owner = hit.chat();
        self.find.named = hit.item.map(|item| (query.trim().to_owned(), item));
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
        self.mark_words(Words::new(""), cx);
        cx.notify();
    }

    /// What to look for: nothing yet at a lone letter, which is everywhere.
    fn find_words(&self, cx: &App) -> Words {
        let text = self.find.input.read(cx).value();
        let words = Words::new(&text);
        if words.chars() == 1 && text.is_ascii() {
            return Words::new("");
        }
        words
    }

    /// Which numbering of the conversation the rows' places are in.
    fn find_log(&self) -> Option<u64> {
        let rows = &self.view.conversation.transcript.rows;
        rows.iter()
            .find_map(|row| row.origin)
            .map(|origin| origin.0)
    }

    /// The words are marked in the chat only, not on another screen.
    pub(in crate::ui) fn sync_marks(&self, cx: &mut Context<Self>) {
        let shown = self.find.open && self.find.asked.is_some() && self.can_find();
        let marked = cx.has_global::<TextMarks>();
        if shown && !marked || !shown && self.marks_here(cx) {
            let words = if shown {
                self.find_words(cx)
            } else {
                Words::new("")
            };
            self.mark_words(words, cx);
        }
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
        let words = self.find_words(cx);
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
            log: self.find_log(),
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
        let named = self.find.named.as_ref();
        let request = ConversationRequest::Find {
            session,
            parts,
            item: named.filter(|named| named.0 == query).map(|named| named.1),
            query,
        };
        self.command(Command::Request(request.into()), cx);
        cx.notify();
    }

    /// Whether the words marked are this chat's: another may have a find bar
    /// of its own.
    fn marks_here(&self, cx: &App) -> bool {
        cx.try_global::<TextMarks>()
            .is_some_and(|marks| Rc::ptr_eq(&marks.painted, &self.find.painted))
    }

    fn mark_words(&self, words: Words, cx: &mut Context<Self>) {
        if words.is_empty() {
            if self.marks_here(cx) {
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
            // On the way to a subagent's chat its parent's is shown.
            let parent = self.find.wanted.as_ref().map(|hit| &hit.session_id);
            if self.find.leaving.as_ref() != Some(&owner) && parent != Some(&owner) {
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
        self.renumber(cx);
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

    /// Ask again once the rows are numbered anew.
    fn renumber(&mut self, cx: &mut Context<Self>) {
        let conversation = &self.view.conversation;
        let settled = !conversation.loading
            && !conversation.find.loading
            && !conversation.transcript.rows.is_empty();
        let log = self.find_log();
        if settled && self.find.asked.as_ref().is_some_and(|a| a.log != log) {
            self.find.renumbered = true;
            self.ask_find(cx);
        }
    }

    fn take_found(&mut self, found: Rc<Found>, cx: &mut Context<Self>) {
        let before = self
            .find
            .found
            .as_ref()
            .zip(self.find.current)
            .and_then(|(found, ix)| Some((found.matches.get(ix)?.clone(), found.number(ix))));
        let matches = &found.matches;
        let wanted = self.find.wanted.take();
        let (current, go) = match (&before, &wanted) {
            // Asked again as the conversation went on: the reader stays.
            (Some((before, number)), _) => {
                // The one at that very place, else the nearest of those that
                // say the same: "continue" may be said many times over.
                let same = |(_, m): &(usize, &Match)| m.same(before);
                let away = |ix: usize| {
                    (
                        matches[ix].at != before.at,
                        found.number(ix).abs_diff(*number),
                    )
                };
                let kept = matches.iter().enumerate().filter(same);
                let kept = kept.map(|(ix, _)| ix).min_by_key(|ix| away(*ix));
                let under_way = self.find.aim.is_some() && self.find.spot.is_none();
                (
                    kept.or(matches.len().checked_sub(1)),
                    kept.is_none() || under_way,
                )
            }
            (None, Some(hit)) => {
                let hit = matches.iter().rposition(|m| m.is_hit(hit));
                self.find.lost_hit = hit.is_none();
                (hit.or(matches.len().checked_sub(1)), true)
            }
            (None, None) => (matches.len().checked_sub(1), true),
        };
        self.find.found = Some(found);
        self.find.current = current;
        self.find.renumbered = false;
        if current.is_none() {
            self.find.spot = None;
        } else if go {
            self.go_to_match(cx);
        }
        let queued = std::mem::take(&mut self.find.queued);
        if queued != 0 {
            self.find_step(queued, cx);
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
        self.renumber(cx);
        if self.find.renumbered {
            self.find.queued = step;
            return;
        }
        self.find.lost_hit = false;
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
        self.find.back_seen = false;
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
        // Its place may be another message's in rows numbered anew.
        let waits = self.find.spot.is_some() || self.find.renumbered;
        let Some(aim) = self.find.aim.clone().filter(|_| !waits) else {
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
        if let Some(end) = answer.map(|back| back.end) {
            self.find.back_seen = true;
            match end {
                None => {}
                Some(_) if !own => self.miss(Missed::InPart, cx),
                Some(ReadBackEnd::Failed) => self.miss(Missed::Failed, cx),
                Some(_) => self.miss(Missed::TooFar, cx),
            }
        } else if self.find.back_seen {
            // The connection was lost on the way, and the chat read anew.
            self.miss(Missed::Failed, cx);
        } else if !self.find.asked_back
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
        self.open_tool(row, cx);
        self.remeasure_chat();
        self.aim_at(Spot::Row(row.key));
        self.lines.leave_place();
        self.jump_to_row(item, cx);
    }

    /// Open the call `row` shows, if it is one, at the words.
    fn open_tool(&mut self, row: &Row, cx: &mut Context<Self>) {
        let Some(tool) = &row.tool else {
            if cx.has_global::<FoundTool>() {
                cx.remove_global::<FoundTool>();
            }
            return;
        };
        self.tool_expansion.insert(tools::identity(row), true);
        cx.set_global(FoundTool {
            call: tool.id.clone(),
            words: self.find_words(cx),
            scroll: Default::default(),
            painted: self.find.painted.clone(),
            marks: Default::default(),
        });
    }

    fn show_earlier(&mut self, aim: &Match, cx: &mut Context<Self>) {
        let view = self.view.clone();
        let earlier = &view.conversation.earlier;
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
                    .map(|(_, ix)| (first + ix, &part.rows[ix]));
            }
            first += part.rows.len();
        }
        let Some((spot, row)) = spot else {
            self.miss(Missed::InPart, cx);
            return;
        };
        self.open_tool(row, cx);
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
        let mut marks = marks.unwrap_or_default();
        let mut mark = None;
        if let Some(tool) = cx.try_global::<FoundTool>().cloned() {
            let (first, end) = tool.marks.get();
            let inside = marks.get(first..end).unwrap_or_default().to_vec();
            marks.truncate(first);
            mark = densest(inside);
            if let Some(mark) = mark
                && tool.bring(mark)
            {
                self.find.aims -= 1;
                return true;
            }
        }
        let hidden = mark.is_none() && self.find.aim.as_ref().is_some_and(|a| a.kind == "result");
        let mark = mark.or_else(|| {
            marks.retain(|y| *y >= bounds.top() && *y < bounds.bottom());
            densest(marks)
        });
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
            let text = &rows.iter().find(|r| r.key == key)?.text;
            let at = self.find_words(cx).best_place(text, 200)?;
            Some(bounds.top() + bounds.size.height * (at as f32 / text.len().max(1) as f32))
        };
        let target = mark.or_else(guess).unwrap_or(bounds.top());
        if self.bring_to(target, top, bottom) {
            self.find.aims -= 1;
        } else {
            self.find.settle();
        }
        if hidden && self.find.aims == 0 {
            self.find.missed = Some(Missed::Hidden);
        }
        if self.find.aims == 0 {
            self.find.painted.replace(None);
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
        self.find.painted.replace(Some(Vec::new()));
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
            item: found.item,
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
            Some(Missed::Failed) => Some("This message could not be loaded."),
            Some(Missed::Hidden) => Some("The words are in output that is not shown here."),
            None if self.find.lost_hit && many => {
                Some("That message was not found here. This is the newest match.")
            }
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
