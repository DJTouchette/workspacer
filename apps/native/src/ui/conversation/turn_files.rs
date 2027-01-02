//! The list of files at the end of a turn, as the engine told of them in the
//! chat ([`wks_native::conversation::changed`]). A turn from before it did is
//! asked about once, when its end comes into view. Where the engine also
//! recorded the turn, the recorded card is shown instead, with its counts and
//! diffs (`turn_changes`).
use std::collections::{BTreeMap, VecDeque};
use std::ops::RangeInclusive;
use std::rc::Rc;

use wks_native::{
    conversation::{
        changed::{ChangedFiles, untold},
        links,
        transcript::Row,
    },
    kernel::methods,
    requests::SessionsRequest,
    topology::federation::there,
};

use super::*;
use crate::ui::sessions::changes_card;

/// Older turns whose answer is kept.
const MAX_TOLD: usize = 200;

/// A turn: its chat, and where in it the message is that began it.
type Turn = (String, u64);

#[derive(Default)]
pub(in crate::ui) struct TurnFilesUi {
    /// What was answered about older turns. `None` where that failed: asked
    /// again when the chat is next opened.
    told: BTreeMap<Turn, Option<Rc<ChangedFiles>>>,
    /// The turn being asked about. One at a time.
    asked: Option<Turn>,
    /// The last answer taken.
    number: u64,
}

/// The turn that row `ix` ends, from the message that began it. `None` when
/// more of it follows.
fn ended_by(rows: &VecDeque<Arc<Row>>, ix: usize) -> Option<RangeInclusive<usize>> {
    let began = |row: &Arc<Row>| row.role == "You";
    if rows.get(ix + 1).is_some_and(|next| !began(next)) {
        return None;
    }
    Some(rows.range(..=ix).rposition(began).unwrap_or(0)..=ix)
}

/// `path` as it reads from `root`, with `/` between its parts; `None` outside
/// of it.
fn within(root: &str, path: &str) -> Option<String> {
    let plain = |path: &str| links::normalize(there(path)).replace('\\', "/");
    let (root, path) = (plain(root), plain(path));
    let inside = path.strip_prefix(root.trim_end_matches('/'))?;
    let inside = inside.strip_prefix('/').filter(|_| !root.is_empty())?;
    Some(inside.to_owned())
}

impl Workspace {
    /// A chat is opened, or the connection is back: what was asked before is
    /// not waited for, and what could not be read is asked for again.
    pub(in crate::ui) fn forget_asked_turn(&mut self) {
        self.turn_files.asked = None;
        self.turn_files.told.retain(|_, files| files.is_some());
    }

    /// Take the answer about an older turn. Runs before `next` becomes the
    /// view.
    pub(super) fn receive_turn_files(&mut self, next: &View) {
        if next.shell.connected && !self.view.shell.connected {
            self.forget_asked_turn();
        }
        let slot = &next.sessions.changed_files;
        let Some(state) = slot
            .status()
            .filter(|s| !s.loading && s.number > self.turn_files.number)
        else {
            return;
        };
        self.turn_files.number = state.number;
        let SessionsRequest::ChangedFiles { session, since, .. } = state.request else {
            return;
        };
        let turn = (session.clone(), *since);
        let files = slot.ready().filter(|_| state.error.is_none()).cloned();
        if self.turn_files.asked.as_ref() == Some(&turn) {
            self.turn_files.asked = None;
        }
        if self.turn_files.told.len() >= MAX_TOLD {
            self.turn_files.told.clear();
        }
        self.turn_files.told.insert(turn, files.map(Rc::new));
        // The turn's last row grows by its card, and the next is asked for.
        self.remeasure_chat();
    }

    /// The card of the turn that row `ix` ends, when it changed files.
    pub(in crate::ui) fn render_turn_end(
        &mut self,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let view = self.view.clone();
        let rows = &view.conversation.transcript.rows;
        let turn = ended_by(rows, ix)?;
        let (start, last) = (*turn.start(), ix + 1 == rows.len());
        if self.recorded_later(&turn) {
            return None;
        }
        let mut files = self.said_of_turn(turn.clone());
        if files.is_empty() {
            files = self.told_of_turn(turn, cx)?;
        }
        if files.is_empty() {
            return None;
        }
        // Its place stays when the chat is read afresh.
        let first = rows[start].place.unwrap_or(rows[start].key);
        let open_key = format!("turn-files:{}\0{first}", self.chat_owner());
        let open = self.chat.open.get(&open_key).copied().unwrap_or(false);
        let head = changes_card::Head {
            id: format!("turn-files-{ix}"),
            files: files.count(),
            added: 0,
            removed: 0,
            note: None,
            open,
            enabled: true,
            review: open || last,
        };
        let listed = files.files.len().min(changes_card::MAX_LISTED_FILES);
        let head = self.render_changes_head(
            head,
            move |this, cx| this.toggle_turn_files(open_key.clone(), last.then_some(listed), cx),
            cx,
        );
        let card = changes_card::card(self.palette()).mt_2().mb_2().child(head);
        Some(card.when(open, |card| {
            card.child(self.render_changed_files(ix, &files, cx))
        }))
    }

    /// Open or close a list. The one at the end of the chat, with `listed`
    /// files, would open behind the composer: it is brought up when all of it
    /// fits.
    fn toggle_turn_files(&mut self, key: String, listed: Option<usize>, cx: &mut Context<Self>) {
        let opens = !self.chat.open.get(&key).copied().unwrap_or(false);
        let followed = self.follow;
        self.toggle_open(key, false, cx);
        let room = self.list.viewport_bounds().size.height
            - self.header_bounds.size.height
            - self.dock_height();
        let height = |files: usize| px(80. + files as f32 * 32.);
        if followed && opens && listed.is_some_and(|files| height(files) <= room) {
            self.follow = true;
            self.list.scroll_to(ListOffset {
                item_ix: self.view.conversation.transcript.rows.len(),
                offset_in_item: px(0.),
            });
        }
    }

    /// What the rows of a turn say changed.
    fn said_of_turn(&self, turn: RangeInclusive<usize>) -> Rc<ChangedFiles> {
        let rows = &self.view.conversation.transcript.rows;
        let key = format!("{}\0{}", self.chat_owner(), rows[*turn.start()].key);
        let said = rows.range(turn).filter(|row| row.files.is_some());
        self.turn_file_lists.get(&key, said.clone(), || {
            ChangedFiles::of_turn(said.map(AsRef::as_ref))
        })
    }

    /// A message was sent into a running turn: the turn is recorded as one,
    /// and its card, further down, has the files of this part too.
    fn recorded_later(&self, part: &RangeInclusive<usize>) -> bool {
        let rows = &self.view.conversation.transcript.rows;
        let ended = rows.range(part.clone()).rev().find_map(|row| {
            let stamp = row.timestamp.as_deref().and_then(timing::parse_timestamp);
            row.timestamp_ms.or(stamp)
        });
        let next = self.turn_changes.placed.range(part.end() + 1..).next();
        let recorded = next.and_then(|(_, turns)| turns.first());
        recorded
            .and_then(|turn| turn.started_at)
            .zip(ended)
            .is_some_and(|(started, ended)| started < ended)
    }

    /// What is known of a turn that the chat itself says nothing of. Asks for
    /// it when nobody has.
    fn told_of_turn(
        &mut self,
        turn: RangeInclusive<usize>,
        cx: &mut Context<Self>,
    ) -> Option<Rc<ChangedFiles>> {
        let view = self.view.clone();
        let rows = &view.conversation.transcript.rows;
        let session = view.sessions.selected.as_ref()?.to_string();
        let next = rows.get(turn.end() + 1);
        // Its first message is out of reach: it would be told of in part.
        let first = rows.get(*turn.start()).filter(|row| row.role == "You")?;
        let since = first.place?;
        let asked = (session.clone(), since);
        if let Some(files) = self.turn_files.told.get(&asked) {
            return files.clone();
        }
        let working = next.is_none()
            && self
                .selected_session()
                .is_none_or(|s| !s.at_rest() && !s.stopped());
        if working
            || view.sessions.child.is_some()
            || self.turn_files.asked.is_some()
            || !view.shell.connected
            // It may be a recorded one.
            || view.loading("checkpoints")
            || !view.may_call(methods::SESSIONS_CHANGED_FILES)
            || !untold(rows.range(turn).map(AsRef::as_ref))
        {
            return None;
        }
        self.turn_files.asked = Some(asked.clone());
        let request = SessionsRequest::ChangedFiles {
            session,
            since,
            before: next.and_then(|next| next.place),
        };
        let entity = cx.entity().downgrade();
        // Not from within the frame that wants it.
        cx.defer(move |cx| {
            let _ = entity.update(cx, |this, cx| {
                if !this.told(Command::Request(request.into()), cx) {
                    this.turn_files.asked = None;
                    this.turn_files.told.insert(asked, None);
                }
            });
        });
        None
    }

    fn render_changed_files(
        &self,
        row: usize,
        files: &ChangedFiles,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let cwd = self.selected_session().map(|s| s.folder());
        let cwd = cwd.as_deref().map(links::normalize).unwrap_or_default();
        let shown = |path: &str| within(&cwd, path).unwrap_or_else(|| links::normalize(path));
        let owner = self.view.selected_id().unwrap_or_default().to_owned();
        let listed = files.files.iter().take(changes_card::MAX_LISTED_FILES);
        let mut list = changes_card::body(p)
            .debug_selector(|| "turn-files-list".into())
            .py_1();
        for (ix, file) in listed.enumerate() {
            let (path, old_path) = (shown(&file.path), file.old_path.as_deref().map(shown));
            let line = changes_card::file_row(
                changes_card::FileLine {
                    path: &path,
                    old_path: old_path.as_deref(),
                    letter: file.letter(),
                    added: 0,
                    removed: 0,
                    binary: false,
                    note: file.note(),
                    open: None,
                },
                p,
            );
            let id = SharedString::from(format!("turn-file-{row}-{ix}"));
            let selector = format!("turn-file-{ix}");
            // There is nothing left to open of a deleted one.
            let opens = (file.change != "deleted").then(|| file.path.clone());
            let (owner, cwd) = (owner.clone(), cwd.clone());
            list = list.child(
                chrome::interactive_control(line.id(id), p, opens.is_some())
                    .debug_selector(move || selector.clone())
                    .when_some(opens, |line, path| {
                        line.hover(|s| s.bg(rgb(p.selected))).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.open_link(&owner, links::tool_file(&cwd, &path, None), cx)
                            },
                        ))
                    }),
            );
        }
        list.children(changes_card::more_files(files.count() as usize, p))
    }

    /// Which files under `root` are in no tool call of the turns recorded
    /// under row `ix`, with what to say of each.
    pub(in crate::ui) fn notes_of_turn(
        &self,
        ix: usize,
        root: &str,
    ) -> BTreeMap<String, &'static str> {
        let rows = &self.view.conversation.transcript.rows;
        if ix >= rows.len() {
            return BTreeMap::new();
        }
        let start = rows.range(..=ix).rposition(|row| row.role == "You");
        let files = self.said_of_turn(start.unwrap_or(0)..=ix);
        let noted = files
            .files
            .iter()
            .filter_map(|file| Some((within(root, &file.path)?, file.note()?)));
        noted.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_reads_from_its_folder_on_either_kind_of_machine() {
        let windows = within("C:/repo", r"C:\repo\src\a.rs");
        assert_eq!(windows.as_deref(), Some("src/a.rs"));
        assert_eq!(within("/w/", "/w/src/a.rs").as_deref(), Some("src/a.rs"));
        assert_eq!(within("hub:studio//w", "/w/a.rs").as_deref(), Some("a.rs"));
        for (root, path) in [("/w", "/work/a.rs"), ("", "/w/a.rs"), ("/w", "/w")] {
            assert_eq!(within(root, path), None, "{path}");
        }
    }

    #[test]
    fn a_turn_ends_before_the_next_message_or_with_the_chat() {
        let row = |role: &str| {
            Arc::new(Row {
                role: role.into(),
                ..Default::default()
            })
        };
        let rows = VecDeque::from(["You", "Tool", "Assistant", "You", "Tool"].map(row));
        let ends: Vec<_> = (0..rows.len()).map(|ix| ended_by(&rows, ix)).collect();
        assert_eq!(ends, [None, None, Some(0..=2), None, Some(3..=4)]);
    }
}
