//! Turn checkpoints in the chat: under each finished turn that changed files,
//! a card (`changes_card`) headed "N files changed +a −d". It opens to the
//! turn's files, each with its own diff (from the engine's git snapshots, for
//! every provider) and "Restore files to before this turn": a preview first, a
//! warning when later edits would be lost too, a confirm (refused by the
//! engine if the files changed since the preview), and Undo. Undo previews
//! too: it goes straight through when nothing changed since the restore, and
//! otherwise shows what would be lost and asks. Undo is withdrawn once the
//! agent's next turn starts. "Rewind files to here" on a Claude message opens
//! the same restore under the message ([`Workspace::turn_of_message`]);
//! Claude's own rewind, which knows only its own edits, is left for a message
//! with no recorded turn.
//!
//! A snapshot is of the whole folder, so the card and the restore name the
//! other sessions that were at work in it.
use super::*;
use crate::ui::{
    sessions::changes_card,
    workspace::{diff_pick, review},
};
use std::collections::BTreeMap;
use wks_native::kernel::methods;
use wks_native::{
    conversation::{diff, links},
    requests::SessionsRequest,
    sessions::checkpoints::{
        CheckpointTurn, RestoreTarget, Segment, place, segments, shared_note, undo_in_error,
    },
    sessions::session_controls::{refusal, usable_uuid},
};

/// Diff lines shown inline under one file.
pub(in crate::ui) const MAX_INLINE_ROWS: usize = 200;
/// Files listed in a card.
pub(in crate::ui) const MAX_LISTED_FILES: usize = 50;
/// A turn this small (files, changed lines) opens with its diffs showing.
const SMALL_TURN: (usize, u64) = (3, 40);
/// How long after a read the next one comes, while the last turn may not be
/// recorded yet: the engine does that once the session has been quiet for a
/// moment.
pub(in crate::ui) const REREAD_AFTER: std::time::Duration = std::time::Duration::from_secs(2);
/// Reads in a row that may wait for one turn to be recorded. The engine takes
/// 10 seconds at most to settle, and then as long as the snapshot takes.
const MAX_REREADS: u8 = 15;

/// What decides the height of the rows that carry turn checkpoints.
type Fingerprint = (
    Vec<(usize, Vec<u64>)>,
    Option<(String, u64)>,
    Option<(u64, bool)>,
    Option<(u64, bool)>,
    bool,
);

/// The session is inside a turn (an approval or a question included), so
/// the engine would refuse a restore.
fn mid_turn(session: &wks_native::sessions::session::Session) -> bool {
    !session.at_rest() && !session.stopped()
}

/// The same restore call: session, target, preview and confirmed tree.
fn same_restore(a: &SessionsRequest, b: &SessionsRequest) -> bool {
    matches!((a, b), (
        SessionsRequest::RestoreCheckpoint { session: s1, target: t1, preview: p1, confirms: c1 },
        SessionsRequest::RestoreCheckpoint { session: s2, target: t2, preview: p2, confirms: c2 },
    ) if s1 == s2 && t1 == t2 && p1 == p2 && c1 == c2)
}

/// The engine's refusal of a confirm whose preview is out of date.
fn stale_preview(error: &str) -> bool {
    error.contains("since the preview")
}

/// A turn's parsed patch, and which of its rows belong to each of the
/// turn's files (in the files' order).
struct TurnPatch {
    diff: Arc<diff::Diff>,
    files: Vec<Vec<usize>>,
    /// Which of each file's inline rows is the widest.
    widest: Vec<usize>,
}

impl TurnPatch {
    fn new(turn: &wks_native::sessions::checkpoints::TurnDiff) -> Self {
        let diff = diff::parse(&turn.patch);
        let paths = turn
            .files
            .iter()
            .map(|f| (f.old_path.as_deref().unwrap_or(&f.path), f.path.as_str()));
        let files = diff::rows_by_file(&diff, paths);
        let widest = files
            .iter()
            .map(|rows| {
                let shown = rows.iter().take(MAX_INLINE_ROWS).enumerate();
                shown
                    .max_by_key(|(_, row)| diff.rows[**row].text.len())
                    .map_or(0, |(ix, _)| ix)
            })
            .collect();
        Self {
            diff: Arc::new(diff),
            files,
            widest,
        }
    }
}

/// A turn small enough that its files start with their diffs showing.
fn opens_diffs(turn: &wks_native::sessions::checkpoints::TurnDiff) -> bool {
    let lines: u64 = turn.files.iter().map(|f| f.insertions + f.deletions).sum();
    turn.files.len() == 1 || (turn.files.len() <= SMALL_TURN.0 && lines <= SMALL_TURN.1)
}

/// What the chat keeps between frames for turn checkpoints.
#[derive(Default)]
pub(in crate::ui) struct TurnChangesUi {
    /// Recorded turns by the transcript row they are shown under.
    pub placed: BTreeMap<usize, Vec<CheckpointTurn>>,
    /// What `placed` was computed from: session, list answer, transcript
    /// revision and length.
    placed_from: Option<(String, u64, u64, usize)>,
    /// The open panel: (session, turn).
    pub open: Option<(String, u64)>,
    /// The panel's last restore call (preview, apply or Undo).
    pub asked: Option<SessionsRequest>,
    /// The open turn's parsed diff, by `turn_diff` answer number.
    parsed: Option<(u64, Arc<TurnPatch>)>,
    /// The next read, while the last turn is not recorded yet.
    reread: Option<Task<()>>,
    /// Reads made so since the session was selected or its turn ended.
    rereads: u8,
    /// The agent started a turn since the last restore: its Undo is gone.
    pub undo_withdrawn: bool,
    /// The last row's card was opened from the end of the chat: where the
    /// list stood, so its files can be brought into view once they are read.
    reveal: Option<ListOffset>,
}

impl Workspace {
    /// Read `session`'s turn checkpoints. The app asks for them by itself,
    /// so the notice on screen stays.
    fn read_checkpoints(&mut self, session: &str, cx: &mut Context<Self>) {
        let session = session.to_owned();
        let read = SessionsRequest::Checkpoints { session };
        self.command(Command::Request(read.into()), cx);
    }

    /// Read `session`'s checkpoints again a moment from now, if it is still
    /// the one on screen.
    fn reread_checkpoints(&mut self, session: String, cx: &mut Context<Self>) {
        self.turn_changes.reread = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REREAD_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.view.is_selected(&session) && this.view.shell.connected {
                    this.read_checkpoints(&session, cx);
                }
            });
        }));
    }

    /// Read the selected session's checkpoints when it is selected, when the
    /// connection comes up, and when its turn ends, then again until its last
    /// turn is recorded; place them on the transcript; close a panel that no longer
    /// applies. Runs before `next` becomes the view.
    pub(in crate::ui) fn sync_turn_changes(&mut self, next: &View, cx: &mut Context<Self>) {
        let selected = next.sessions.selected.clone();
        let changed_selection = selected != self.view.sessions.selected;
        let connected = next.shell.connected && !self.view.shell.connected;
        let turn_ended = !changed_selection
            && selected.as_ref().is_some_and(|id| {
                let was = self.view.sessions.roster.iter().find(|s| &s.id == id);
                let now = next.sessions.roster.iter().find(|s| &s.id == id);
                // Mid-turn (an approval or question included) before; at
                // its prompt, or stopped, now.
                was.is_some_and(|s| !s.at_rest() && !s.stopped())
                    && now.is_some_and(|s| s.at_rest() || s.stopped())
            });
        let turn_started = !changed_selection
            && selected.as_ref().is_some_and(|id| {
                let was = self.view.sessions.roster.iter().find(|s| &s.id == id);
                let now = next.sessions.roster.iter().find(|s| &s.id == id);
                was.is_some_and(|s| s.at_rest() || s.stopped()) && now.is_some_and(mid_turn)
            });
        if turn_started {
            self.turn_changes.undo_withdrawn = true;
        }
        let readable = next.shell.connected
            && next.may_call(methods::SESSIONS_CHECKPOINTS)
            && next.sessions.child.is_none();
        if let Some(id) = selected.as_ref().filter(|_| readable)
            && (changed_selection || connected || turn_ended)
        {
            let session = id.to_string();
            if changed_selection {
                self.extras.notice.clear();
            }
            self.read_checkpoints(&session, cx);
            self.turn_changes.reread = None;
            self.turn_changes.rereads = 0;
            if turn_ended {
                self.reread_checkpoints(session, cx);
            }
        }
        if changed_selection {
            self.turn_changes.open = None;
            self.turn_changes.asked = None;
        }

        // Place the list on the transcript it describes.
        let list = next.sessions.checkpoints.ready().filter(|list| {
            selected
                .as_ref()
                .is_some_and(|id| id.as_str() == list.session)
        });
        // An answer from before the last turn was recorded, whenever that turn
        // ended: this window may never have seen it end.
        let answered = next.sessions.checkpoints.number != self.view.sessions.checkpoints.number;
        if let Some(list) = list
            && answered
            && list.working
            && readable
            && self.turn_changes.rereads < MAX_REREADS
            && let Some(session) = next.sessions.roster.iter().find(|s| s.id == list.session)
            && !mid_turn(session)
        {
            self.turn_changes.rereads += 1;
            self.reread_checkpoints(list.session.clone(), cx);
        }
        let rows = &next.conversation.transcript.rows;
        let from = list.map(|_| {
            (
                selected.as_ref().map(|s| s.to_string()).unwrap_or_default(),
                next.sessions.checkpoints.number,
                next.conversation.transcript.revision,
                rows.len(),
            )
        });
        let before = self.turn_changes_fingerprint(&self.view);
        if from != self.turn_changes.placed_from {
            self.turn_changes.placed = match list {
                Some(list) if next.sessions.child.is_none() => {
                    let marks: Vec<(bool, Option<i64>)> = rows
                        .iter()
                        .map(|row| {
                            (
                                row.role == "You",
                                row.timestamp_ms.or_else(|| {
                                    row.timestamp.as_deref().and_then(timing::parse_timestamp)
                                }),
                            )
                        })
                        .collect();
                    let spans: Vec<Segment> = segments(&marks, |m| m.0, |m| m.1);
                    place(&list.turns, &spans)
                        .into_iter()
                        .map(|(ix, turns)| {
                            let turns = turns
                                .into_iter()
                                .filter_map(|n| list.turn(n).cloned())
                                .collect();
                            (ix, turns)
                        })
                        .collect()
                }
                _ => BTreeMap::new(),
            };
            self.turn_changes.placed_from = from;
        }
        // A panel whose turn is no longer shown closes.
        if let Some((session, turn)) = &self.turn_changes.open
            && (!next.is_selected(session)
                || !self
                    .turn_changes
                    .placed
                    .values()
                    .flatten()
                    .any(|t| t.turn == *turn))
        {
            self.turn_changes.open = None;
            self.turn_changes.asked = None;
        }
        // The open turn's diff, parsed once per answer.
        if let Some(state) = next.sessions.turn_diff.ready_shared()
            && self.turn_changes.parsed.as_ref().map(|(n, _)| *n)
                != Some(next.sessions.turn_diff.number)
        {
            self.turn_changes.parsed = Some((
                next.sessions.turn_diff.number,
                Arc::new(TurnPatch::new(state)),
            ));
        }
        self.undo_when_nothing_changed(next, cx);
        if before != self.turn_changes_fingerprint(next) {
            self.remeasure_for(next, cx);
        }
    }

    /// An Undo previews first. When its preview finds nothing changed since
    /// the restore (no `outsideChanges`), it goes ahead at once with that
    /// preview's tree; otherwise the panel shows what would be lost.
    fn undo_when_nothing_changed(&mut self, next: &View, cx: &mut Context<Self>) {
        let Some(asked) = self.turn_changes.asked.clone() else {
            return;
        };
        let SessionsRequest::RestoreCheckpoint {
            session,
            target: target @ RestoreTarget::Undo(_),
            preview: true,
            ..
        } = &asked
        else {
            return;
        };
        let slot = &next.sessions.restore_checkpoint;
        let answered = slot
            .status()
            .is_some_and(|s| same_restore(s.request, &asked) && !s.loading && s.error.is_none());
        let working = next
            .sessions
            .roster
            .iter()
            .find(|s| &s.id == session)
            .is_none_or(mid_turn);
        let Some(plan) = slot.ready().filter(|_| answered) else {
            return;
        };
        if self.turn_changes.undo_withdrawn
            || working
            || plan.applied
            || plan.count() == 0
            || !plan.outside_changes.is_empty()
            || !next.shell.connected
        {
            return;
        }
        let Some(tree) = plan.preview_tree.clone() else {
            return;
        };
        let request = SessionsRequest::RestoreCheckpoint {
            session: session.clone(),
            target: target.clone(),
            preview: false,
            confirms: Some(tree),
        };
        self.turn_changes.asked = Some(request.clone());
        self.request(request, cx);
    }

    /// What decides the height of rows carrying turn checkpoints.
    fn turn_changes_fingerprint(&self, view: &View) -> Fingerprint {
        let status = |s: Option<wks_native::requests::Status<'_, SessionsRequest>>| {
            s.map(|s| (s.number, s.loading))
        };
        (
            self.turn_changes
                .placed
                .iter()
                .map(|(ix, turns)| (*ix, turns.iter().map(|t| t.turn).collect::<Vec<_>>()))
                .collect::<Vec<_>>(),
            self.turn_changes.open.clone(),
            status(view.sessions.turn_diff.status()),
            status(view.sessions.restore_checkpoint.status()),
            view.sessions
                .roster
                .iter()
                .find(|s| Some(&s.id) == view.sessions.selected.as_ref())
                .is_some_and(mid_turn),
        )
    }

    /// Row heights are cached; rows whose panel changes are measured again.
    fn remeasure_for(&mut self, next: &View, cx: &mut Context<Self>) {
        let old = self.view.conversation.transcript.rows.len();
        let count = next.conversation.transcript.rows.len();
        // A card that arrives while the chat follows its end keeps it there:
        // an anchor would leave the new card behind the composer. An open
        // card's answers grow below what is being read instead.
        let top = self.list.logical_scroll_top();
        let reveal = self.reveals_open_turn(top, next);
        let anchor = if reveal || (self.follow && self.turn_changes.open.is_none()) {
            ListOffset {
                item_ix: count,
                offset_in_item: px(0.),
            }
        } else {
            self.scroll_anchor()
        };
        self.list.splice(0..old, count);
        self.list.scroll_to(anchor);
        cx.notify();
    }

    /// The open card's files have just been read, the reader has not moved
    /// since opening it at the end of the chat, and all of it fits above the
    /// composer: show it, rather than leave it behind the composer. A taller
    /// card stays put, so its first files are not scrolled past.
    fn reveals_open_turn(&mut self, top: ListOffset, next: &View) -> bool {
        let Some(from) = self.turn_changes.reveal else {
            return false;
        };
        let slot = &next.sessions.turn_diff;
        if slot.status().is_none_or(|s| s.loading) {
            return false;
        }
        self.turn_changes.reveal = None;
        let (Some(turn), Some((_, patch))) = (slot.ready(), &self.turn_changes.parsed) else {
            return false;
        };
        let files = turn.files.len().min(MAX_LISTED_FILES);
        let lines: usize = if opens_diffs(turn) {
            patch
                .files
                .iter()
                .map(|f| f.len().min(MAX_INLINE_ROWS))
                .sum()
        } else {
            0
        };
        // Head, restore button and notes; then the file rows and diff lines.
        let height = 160. + files as f32 * 32. + lines as f32 * review::ROW_HEIGHT;
        let room = self.list.viewport_bounds().size.height
            - self.header_bounds.size.height
            - self.dock_height();
        from.item_ix == top.item_ix
            && from.offset_in_item == top.offset_in_item
            && px(height) <= room
    }

    fn remeasure_turn_changes(&mut self, cx: &mut Context<Self>) {
        let count = self.view.conversation.transcript.rows.len();
        let anchor = self.scroll_anchor();
        self.list.splice(0..count, count);
        self.list.scroll_to(anchor);
        cx.notify();
    }

    fn toggle_turn_changes(&mut self, turn: u64, cx: &mut Context<Self>) {
        let Some(session) = self.view.sessions.selected.as_ref().map(|s| s.to_string()) else {
            return;
        };
        let open = Some((session.clone(), turn));
        self.turn_changes.reveal = None;
        // One restore at a time: the one under a message closes.
        if (self.tools.message_action.as_ref()).is_some_and(|action| action.turn.is_some()) {
            self.tools.message_action = None;
        }
        if self.turn_changes.open == open {
            self.turn_changes.open = None;
        } else {
            let rows = self.view.conversation.transcript.rows.len();
            let last = self
                .turn_changes
                .placed
                .last_key_value()
                .is_some_and(|(ix, turns)| {
                    ix + 1 == rows && turns.last().is_some_and(|t| t.turn == turn)
                });
            self.turn_changes.reveal = (last && self.follow).then(|| self.scroll_anchor());
            self.turn_changes.open = open;
            self.request(SessionsRequest::TurnDiff { session, turn }, cx);
        }
        self.turn_changes.asked = None;
        self.remeasure_turn_changes(cx);
    }

    pub(in crate::ui) fn ask_restore(
        &mut self,
        target: RestoreTarget,
        preview: bool,
        confirms: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.view.sessions.selected.as_ref().map(|s| s.to_string()) else {
            return;
        };
        if matches!(target, RestoreTarget::Turn(_)) {
            self.turn_changes.undo_withdrawn = false;
        }
        let request = SessionsRequest::RestoreCheckpoint {
            session,
            target,
            preview,
            confirms,
        };
        self.turn_changes.asked = Some(request.clone());
        self.request(request, cx);
        self.remeasure_turn_changes(cx);
    }

    /// Restore is offered for every provider the connection may call it for.
    fn restore_offered(&self) -> bool {
        self.selected_session().is_some()
            && self.view.may_call(methods::SESSIONS_RESTORE_CHECKPOINT)
    }

    /// The recorded turn that began with the user's message `row`: the first
    /// one placed before the next message that began one (a message steered
    /// into a running turn has no uuid).
    pub(in crate::ui) fn turn_of_message(&self, row: u64) -> Option<u64> {
        if !self.restore_offered() {
            return None;
        }
        let rows = &self.view.conversation.transcript.rows;
        let at = rows.iter().position(|r| r.key == row)?;
        let next = rows
            .iter()
            .skip(at + 1)
            .position(|r| r.role == "You" && usable_uuid(&r.uuid))
            .map_or(rows.len(), |n| at + 1 + n);
        let turns = self.turn_changes.placed.range(at..next);
        turns.flat_map(|(_, turns)| turns).map(|t| t.turn).min()
    }

    /// "may include work by writer", for the sessions `ids` that shared the
    /// folder.
    fn shared_with(&self, ids: &[String]) -> Option<String> {
        let names: Vec<Option<String>> = ids
            .iter()
            .map(|id| {
                let session = self.view.sessions.roster.iter().find(|s| &s.id == id)?;
                Some(self.session_title(session))
            })
            .collect();
        shared_note(&names)
    }

    /// The cards of the turns recorded under transcript row `ix`.
    pub(in crate::ui) fn render_turn_changes(
        &self,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self.view.sessions.child.is_some() {
            return None;
        }
        let turns = self.turn_changes.placed.get(&ix)?;
        let p = self.palette();
        let session = self.view.sessions.selected.as_ref()?.to_string();
        let last = ix + 1 == self.view.conversation.transcript.rows.len();
        let mut out = div()
            .debug_selector(|| "turn-changes".into())
            .mt_2()
            .flex()
            .flex_col()
            .gap_2();
        for turn in turns {
            let open = self.turn_changes.open.as_ref() == Some(&(session.clone(), turn.turn));
            let number = turn.turn;
            let head = changes_card::Head {
                id: format!("turn-changes-badge-{number}"),
                files: turn.files,
                added: turn.insertions,
                removed: turn.deletions,
                note: self.shared_with(&turn.shared_with).map(Into::into),
                open,
                enabled: self.view.shell.connected,
                review: open || last,
            };
            out = out.child(
                changes_card::card(p)
                    .child(self.render_changes_head(
                        head,
                        move |this, cx| this.toggle_turn_changes(number, cx),
                        cx,
                    ))
                    .when(open, |d| {
                        d.child(self.render_turn_panel(&session, turn, cx))
                    }),
            );
        }
        Some(out)
    }

    fn render_turn_panel(
        &self,
        session: &str,
        turn: &CheckpointTurn,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let line = |text: String, tone: chrome::Tone| {
            div()
                .px_3()
                .py_2()
                .child(chrome::notice_line(text, tone, p))
        };
        let mut panel = changes_card::body(p).debug_selector(|| "turn-changes-panel".into());
        if let Some((note, warns)) = turn.head_note() {
            let tone = if warns {
                chrome::Tone::Warning
            } else {
                chrome::Tone::Info
            };
            panel =
                panel.child(line(note, tone).debug_selector(|| "turn-changes-head-moved".into()));
        }
        if let Some(shared) = self.shared_with(&turn.shared_with) {
            panel = panel.child(
                line(
                    format!("This turn's changes {shared}, in the same folder at the time."),
                    chrome::Tone::Warning,
                )
                .debug_selector(|| "turn-changes-shared".into()),
            );
        }
        let slot = &self.view.sessions.turn_diff;
        let mine = slot.status().is_some_and(|s| {
            matches!(s.request, SessionsRequest::TurnDiff { session: s1, turn: t }
                if s1 == session && *t == turn.turn)
        });
        panel = match (mine, slot.status()) {
            (true, Some(s)) if s.loading => {
                panel.child(line("Reading the diff…".into(), chrome::Tone::Loading))
            }
            (true, Some(s)) if s.error.is_some() => panel.child(line(
                refusal(s.error.unwrap_or_default()),
                chrome::Tone::Error,
            )),
            (true, _) => match slot.ready() {
                Some(diff) => panel.child(self.render_turn_files(session, diff, cx)),
                None => panel,
            },
            _ => panel.child(line("Reading the diff…".into(), chrome::Tone::Loading)),
        };
        if self.restore_offered() {
            panel = panel.child(
                self.render_turn_restore(session, turn.turn, cx)
                    .p_3()
                    .border_t_1()
                    .border_color(rgb(p.border)),
            );
        }
        panel
    }

    /// Whether `diff` is the open turn's, in the chat on screen.
    pub(in crate::ui) fn turn_diff_shows(&self, diff: &Arc<diff::Diff>) -> bool {
        self.screen == Screen::Conversation
            && self
                .turn_changes
                .parsed
                .as_ref()
                .is_some_and(|(_, patch)| Arc::ptr_eq(&patch.diff, diff))
    }

    /// The open turn's files, each a row that opens its own diff.
    fn render_turn_files(
        &self,
        session: &str,
        turn: &wks_native::sessions::checkpoints::TurnDiff,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let patch = self
            .turn_changes
            .parsed
            .as_ref()
            .filter(|(n, _)| *n == self.view.sessions.turn_diff.number)
            .map(|(_, patch)| patch.clone());
        let small = opens_diffs(turn);
        let list = self.view.sessions.checkpoints.ready();
        let root = list
            .filter(|list| list.session == session)
            .and_then(|list| list.root.as_deref());
        let row = self.turn_changes.placed.iter();
        let row = row.filter(|(_, turns)| turns.iter().any(|t| t.turn == turn.turn));
        let notes = row
            .map(|(ix, _)| *ix)
            .next()
            .zip(root)
            .map(|(ix, root)| self.notes_of_turn(ix, root))
            .unwrap_or_default();
        let mut list = div()
            .debug_selector(|| "turn-changes-files".into())
            .flex()
            .flex_col();
        for (ix, file) in turn.files.iter().take(MAX_LISTED_FILES).enumerate() {
            let key = format!("turn-file:{session}:{}:{}", turn.turn, file.path);
            let open = self.chat.open.get(&key).copied().unwrap_or(small);
            let row = changes_card::file_row(
                changes_card::FileLine {
                    path: &file.path,
                    old_path: file.old_path.as_deref(),
                    letter: Some(file.letter()),
                    added: file.insertions,
                    removed: file.deletions,
                    binary: file.binary,
                    note: notes.get(&file.path).copied(),
                    open: Some(open),
                },
                p,
            );
            list = list.child(
                chrome::interactive_control(
                    row.id(SharedString::from(format!("turn-changes-file-{ix}"))),
                    p,
                    true,
                )
                .debug_selector(move || format!("turn-changes-file-{ix}"))
                .hover(|s| s.bg(rgb(p.selected)))
                .on_click(
                    cx.listener(move |this, _, _, cx| this.toggle_open(key.clone(), small, cx)),
                ),
            );
            if open {
                let gone = file.letter() == "D";
                let open = self
                    .view
                    .sessions
                    .checkpoints
                    .ready()
                    .filter(|list| !gone && list.session == session)
                    .and_then(|list| links::join_within(list.root.as_deref()?, &file.path));
                list = list.child(self.render_file_diff(ix, &file.path, open, patch.as_ref(), cx));
            }
        }
        list.children(changes_card::more_files(turn.files.len(), p))
    }

    /// One file's part of the turn's patch, under its row.
    fn render_file_diff(
        &self,
        file: usize,
        path: &str,
        open: Option<String>,
        patch: Option<&Arc<TurnPatch>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let note = |text: String| {
            div()
                .px_3()
                .py_2()
                .child(chrome::notice_line(text, chrome::Tone::Info, p))
        };
        let Some((patch, total)) = patch
            .and_then(|patch| Some((patch.clone(), patch.files.get(file)?.len())))
            .filter(|(_, total)| *total > 0)
        else {
            return note("This file's diff is not in the recorded patch.".into());
        };
        let shown = total.min(MAX_INLINE_ROWS);
        let from = diff_pick::DiffSource {
            diff: patch.diff.clone(),
            path: Some(path.to_owned()),
            open,
            comments: None,
        };
        let picked = self.picked_rows(&from.diff);
        let workspace = cx.entity().downgrade();
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(("turn-changes-diff", file))
                    .debug_selector(|| "turn-changes-diff".into())
                    .w_full()
                    .overflow_x_scroll()
                    .bg(rgb(p.code_block))
                    .font_family(mono_font())
                    .text_size(px(scale::META))
                    .child(fixed_rows::fixed_rows(
                        shown,
                        px(review::ROW_HEIGHT),
                        patch.widest[file],
                        move |ix| {
                            let row = patch.files[file][ix];
                            let picked = picked.as_ref().is_some_and(|r| r.contains(&row));
                            let line = review::diff_row(&patch.diff.rows[row], &[], row, p);
                            diff_pick::pickable(line, &from, row, picked, &workspace, p)
                                .into_any_element()
                        },
                    )),
            )
            .when(total > shown, |d| {
                d.child(note(format!(
                    "Showing the first {shown} of {total} diff lines."
                )))
            })
    }

    pub(in crate::ui) fn render_turn_restore(
        &self,
        session: &str,
        number: u64,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let enabled = self.view.shell.connected && !self.view.shell.busy;
        let working = self.selected_session().is_some_and(mid_turn)
            || self
                .view
                .sessions
                .checkpoints
                .ready()
                .is_some_and(|l| l.session == session && l.working);
        let line = |text: String, tone: chrome::Tone| {
            chrome::notice_line(text, tone, p).debug_selector(|| "turn-restore-status".into())
        };
        let start = self
            .button(
                "turn-restore",
                "Restore files to before this turn",
                enabled && !working,
            )
            .debug_selector(|| "turn-restore".into())
            .when(enabled && !working, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| {
                    this.ask_restore(RestoreTarget::Turn(number), true, None, cx)
                }))
            });
        let section = div()
            .debug_selector(|| "turn-restore-section".into())
            .text_size(px(scale::META))
            .flex()
            .flex_col()
            .gap_2();
        let close = || {
            self.button("turn-restore-close", "Close", true)
                .debug_selector(|| "turn-restore-close".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.turn_changes.asked = None;
                    let action = &mut this.tools.message_action;
                    if action.as_ref().is_some_and(|action| action.turn.is_some()) {
                        *action = None;
                    }
                    this.remeasure_turn_changes(cx);
                }))
        };
        // Undo previews first (and goes straight on when nothing changed
        // since the restore); gone once the agent's next turn has started.
        let withdrawn = self.turn_changes.undo_withdrawn;
        let undo_button = |id: String| {
            self.button("turn-restore-undo", "Undo", enabled && !working)
                .debug_selector(|| "turn-restore-undo".into())
                .when(enabled && !working, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.ask_restore(RestoreTarget::Undo(id.clone()), true, None, cx)
                    }))
                })
        };
        let Some(asked) = self.turn_changes.asked.as_ref().filter(|asked| {
            matches!(asked, SessionsRequest::RestoreCheckpoint { session: s, target, .. }
            if s == session && match target {
                RestoreTarget::Turn(t) => *t == number,
                RestoreTarget::Undo(_) => true,
            })
        }) else {
            return section
                .when(working, |d| {
                    d.child(line(
                        "Restoring waits until the agent's turn is finished.".into(),
                        chrome::Tone::Info,
                    ))
                })
                .child(div().flex().justify_end().child(start));
        };
        let SessionsRequest::RestoreCheckpoint {
            target, preview, ..
        } = asked
        else {
            return section;
        };
        let undoing = matches!(target, RestoreTarget::Undo(_));
        let again_target = target.clone();
        let check_again = || {
            let target = again_target.clone();
            self.button("turn-restore-again", "Check again", enabled && !working)
                .debug_selector(|| "turn-restore-again".into())
                .when(enabled && !working, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.ask_restore(target.clone(), true, None, cx)
                    }))
                })
        };
        let slot = &self.view.sessions.restore_checkpoint;
        let state = slot
            .status()
            .filter(|s| same_restore(s.request, asked))
            .map(|s| (s.loading, s.error.map(str::to_owned)));
        match state {
            None | Some((true, _)) => section.child(line(
                match (undoing, preview) {
                    (true, true) => "Checking what Undo would change…".into(),
                    (true, false) => "Undoing the restore…".into(),
                    (false, true) => "Checking what would change…".into(),
                    (false, false) => "Restoring files…".into(),
                },
                chrome::Tone::Loading,
            )),
            Some((false, Some(error))) => {
                let undo = undo_in_error(&error).filter(|_| !withdrawn);
                let again = !*preview && stale_preview(&error);
                section
                    .child(line(refusal(&error), chrome::Tone::Error))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(close())
                            .when(again, |d| d.child(check_again()))
                            .when_some(undo, |d, id| d.child(undo_button(id))),
                    )
            }
            Some((false, None)) => {
                let Some(plan) = slot.ready() else {
                    return section;
                };
                if plan.applied {
                    let text = if undoing {
                        "Restore undone: the files are back as they were.".to_owned()
                    } else {
                        format!("Files restored to before this turn. {}", plan.summary())
                    };
                    return section
                        .child(line(text, chrome::Tone::Success))
                        .children(plan.skipped.iter().take(8).map(|(path, reason)| {
                            line(
                                format!("Left alone: {path} ({reason})"),
                                chrome::Tone::Warning,
                            )
                        }))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(close())
                                .when_some(plan.undo.clone().filter(|_| !withdrawn), |d, id| {
                                    d.child(undo_button(id))
                                }),
                        );
                }
                // An Undo with nothing changed since the restore goes on by
                // itself (`undo_when_nothing_changed`).
                if undoing
                    && plan.count() > 0
                    && plan.outside_changes.is_empty()
                    && plan.preview_tree.is_some()
                    && !withdrawn
                    && !working
                {
                    return section
                        .child(line("Undoing the restore…".into(), chrome::Tone::Loading));
                }
                let can = plan.count() > 0
                    && enabled
                    && !working
                    && plan.preview_tree.is_some()
                    && !(undoing && withdrawn);
                let tree = plan.preview_tree.clone();
                let listed: Vec<String> = plan
                    .restore
                    .iter()
                    .map(|f| format!("restore  {f}"))
                    .chain(plan.delete.iter().map(|f| format!("remove   {f}")))
                    .chain(plan.recreate.iter().map(|f| format!("recreate {f}")))
                    .collect();
                let more = listed.len().saturating_sub(8);
                let target = target.clone();
                section
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(if undoing {
                                "Undo the restore?"
                            } else {
                                "Restore files to before this turn?"
                            }),
                    )
                    .child(line(plan.summary(), chrome::Tone::Info))
                    .children(plan.pulled_note().map(|note| {
                        line(note, chrome::Tone::Info)
                            .debug_selector(|| "turn-restore-pulled".into())
                    }))
                    .children(plan.switched_note().map(|note| {
                        line(note, chrome::Tone::Warning)
                            .debug_selector(|| "turn-restore-switched".into())
                    }))
                    .children(listed.into_iter().take(8).map(|text| {
                        div()
                            .pl(px(19.))
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(text)
                    }))
                    .when(more > 0, |d| {
                        d.child(
                            div()
                                .pl(px(19.))
                                .text_color(rgb(p.muted))
                                .child(format!("and {more} more")),
                        )
                    })
                    .when(!plan.outside_changes.is_empty(), |d| {
                        d.child(
                            chrome::notice_line(
                                {
                                    let names = plan
                                        .outside_changes
                                        .iter()
                                        .take(5)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                        .join(", ");
                                    if undoing {
                                        format!(
                                            "Changed since the restore: {names}. Undoing loses those edits."
                                        )
                                    } else {
                                        format!(
                                            "Changed again after this turn: {names}. Restoring loses those later edits too."
                                        )
                                    }
                                },
                                chrome::Tone::Warning,
                                p,
                            )
                            .debug_selector(|| "turn-restore-outside".into()),
                        )
                    })
                    .children(
                        self.shared_with(&plan.shared_with)
                            .filter(|_| plan.count() > 0)
                            .map(|shared| {
                                chrome::notice_line(
                                    format!("What is taken back {shared}, in the same folder."),
                                    chrome::Tone::Warning,
                                    p,
                                )
                                .debug_selector(|| "turn-restore-shared".into())
                            }),
                    )
                    .children(plan.skipped.iter().take(5).map(|(path, reason)| {
                        line(format!("Left alone: {path} ({reason})"), chrome::Tone::Info)
                    }))
                    .child(div().text_color(rgb(p.muted)).child(
                        "Only files are restored; the conversation stays as it is. A snapshot is taken first, so this can be undone.",
                    ))
                    .when(undoing && withdrawn, |d| {
                        d.child(line(
                            "The agent has worked since; this Undo is no longer offered.".into(),
                            chrome::Tone::Info,
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(close())
                            .child(
                                self.danger_button(
                                    "turn-restore-confirm",
                                    if undoing { "Undo restore" } else { "Restore files" },
                                    can,
                                )
                                .debug_selector(|| "turn-restore-confirm".into())
                                .when(can, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| {
                                        this.ask_restore(target.clone(), false, tree.clone(), cx)
                                    }))
                                }),
                            ),
                    )
            }
        }
    }
}
