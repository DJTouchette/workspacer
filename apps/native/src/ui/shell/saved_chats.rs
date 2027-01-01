//! Settings → Background → "Saved chats": how long the hub keeps chats and
//! their tool output, and backups of them. Keeping more is asked of the hub at
//! once; keeping less only after the user has read how many chats would go.
use super::*;
use gpui_component::input::InputEvent;
use wks_native::kernel::methods;
use wks_native::requests::ShellRequest;
use wks_native::shell::chat_retention::{
    Ask, Due, KEEP_DAYS, LineTone, Preview, Retention, TOOL_OUTPUT_DAYS, Wish, typed_days,
};
use wks_native::topology::hosts::unsupported;

/// Between two looks while the hub works.
const EVERY: std::time::Duration = std::time::Duration::from_secs(3);

/// A row of the group, and where a question or an error is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Row {
    Status,
    Keep,
    ToolOutput,
    Expiry,
    Backup,
    Import,
}

/// Periods that keep less, waiting for the user's word.
struct Question {
    row: Row,
    wish: Wish,
    /// What the hub was asked for before: a question over older settings goes.
    over: Wish,
    /// The preview request before this question's.
    after: u64,
}

pub(in crate::ui) struct SavedChats {
    /// How it stands as the hub last said; `None` until it has, and with a hub
    /// from before these settings.
    known: Option<Arc<Retention>>,
    receipt: u64,
    connection: u64,
    config_changes: u64,
    question: Option<Question>,
    /// Whose change went out last, and why one failed.
    changed: Option<Row>,
    error: Option<(Row, String)>,
    /// The periods the hub refused last.
    refused: Option<Wish>,
    /// Looks again while the hub works and Settings is shown.
    watch: Option<gpui::Task<()>>,
    /// The days typed for a period of one's own (chats, tool output), and
    /// whether its field is open.
    days: [Entity<InputState>; 2],
    typing: [bool; 2],
    /// "Back up first" is picked, its folder not saved yet.
    backup_first: bool,
    folder: Entity<InputState>,
    folder_applied: Option<String>,
    backup_to: Entity<InputState>,
    import_from: Entity<InputState>,
    _enter: Vec<gpui::Subscription>,
}

impl SavedChats {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let days = [input("Number"), input("Number")];
        let folder = input("Folder for backups, for example /home/you/chat-backups");
        let backup_to = input("Folder for the backup");
        let import_from = input("Backup file (.db)");
        let _enter = [Row::Keep, Row::ToolOutput]
            .into_iter()
            .zip(&days)
            .map(|(row, days)| {
                cx.subscribe_in(
                    days,
                    window,
                    move |this: &mut Workspace, _, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::PressEnter { secondary: false }) {
                            this.save_typed_days(row, cx);
                        }
                    },
                )
            })
            .collect();
        Self {
            known: None,
            receipt: 0,
            connection: 0,
            config_changes: 0,
            question: None,
            changed: None,
            error: None,
            refused: None,
            watch: None,
            days,
            typing: [false; 2],
            backup_first: false,
            folder,
            folder_applied: None,
            backup_to,
            import_from,
            _enter,
        }
    }
}

fn counted(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn days_label(days: u32) -> String {
    match days {
        0 => "Forever".into(),
        days => counted(days.into(), "day", "days"),
    }
}

/// The question over `wish` in the user's words: what it is about, and what
/// would go now.
fn question_text(row: Row, wish: &Wish, found: &Preview) -> (String, String) {
    let heading = match row {
        Row::Keep => format!("Delete chats not used for {}?", days_label(wish.keep_days)),
        Row::ToolOutput => format!(
            "Remove tool output after {}?",
            days_label(wish.tool_output_days)
        ),
        Row::Expiry => "Delete expired chats without a backup?".into(),
        _ => format!(
            "Keep chats: {}. Keep tool output: {}. {}",
            days_label(wish.keep_days).to_lowercase(),
            days_label(wish.tool_output_days).to_lowercase(),
            if wish.backup_folder.is_empty() {
                "No backup first."
            } else {
                "Expired chats are backed up first."
            }
        ),
    };
    let Due {
        chats,
        tool_outputs,
    } = found.due;
    let mut what = Vec::new();
    if chats > 0 {
        what.push(format!(
            "{chats} of {} would be {}deleted now.",
            counted(found.saved, "chat", "chats"),
            if wish.backup_folder.is_empty() {
                ""
            } else {
                "backed up and "
            }
        ));
    }
    if tool_outputs > 0 {
        what.push(format!(
            "The tool output of {} would be removed now.",
            counted(
                tool_outputs,
                if chats > 0 { "other chat" } else { "chat" },
                if chats > 0 { "other chats" } else { "chats" }
            )
        ));
    }
    if what.is_empty() {
        what.push("Nothing is that old yet, so nothing goes now.".into());
    } else if tool_outputs > 0 || wish.backup_folder.is_empty() {
        what.push("This cannot be undone.".into());
    }
    (heading, what.join(" "))
}

/// What the button that goes ahead says.
fn go_ahead_label(row: Row, wish: &Wish, due: Due) -> String {
    if due.chats > 0 {
        return format!("Delete {}", counted(due.chats, "chat", "chats"));
    }
    if due.tool_outputs > 0 {
        return "Remove tool output".into();
    }
    match row {
        Row::Keep => format!("Use {}", days_label(wish.keep_days)),
        Row::ToolOutput => format!("Use {}", days_label(wish.tool_output_days)),
        Row::Expiry => "Delete without a backup".into(),
        _ => "Confirm".into(),
    }
}

impl Workspace {
    /// The hub has said how long it keeps chats, and this connection may ask.
    pub(in crate::ui) fn saved_chats_offered(&self) -> bool {
        self.extras.saved_chats.known.is_some() && self.view.may_call(methods::CHATS_RETENTION)
    }

    fn saved_chats_changing(&self) -> bool {
        let slot = &self.view.shell.chat_retention;
        slot.is_loading()
            && matches!(&slot.request, Some(ShellRequest::ChatRetention(ask)) if ask.is_change())
    }

    fn saved_chats_writable(&self, method: &str) -> bool {
        self.view.shell.connected
            && !self.demo
            && self.view.may_call(method)
            && !self.saved_chats_changing()
    }

    /// Settings opens: read how it stands, and again while the hub works.
    pub(in crate::ui) fn watch_saved_chats(&mut self, cx: &mut Context<Self>) {
        self.drop_saved_chats_question();
        let chats = &mut self.extras.saved_chats;
        chats.error = None;
        chats.typing = [false; 2];
        chats.backup_first = false;
        self.start_saved_chats_watch(cx);
    }

    fn start_saved_chats_watch(&mut self, cx: &mut Context<Self>) {
        if self.demo {
            return;
        }
        self.read_saved_chats(cx);
        self.extras.saved_chats.watch = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let on = this.update(cx, |this, cx| {
                    if this.screen != Screen::Settings {
                        this.drop_saved_chats_question();
                        return false;
                    }
                    if (this.extras.saved_chats.known.as_ref()).is_some_and(|known| known.going) {
                        this.read_saved_chats(cx);
                    }
                    true
                });
                if !on.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    fn read_saved_chats(&mut self, cx: &mut Context<Self>) {
        // Not `request`: that clears the page's notice.
        if self.view.shell.connected
            && self.view.may_call(methods::CHATS_RETENTION)
            && !self.view.shell.chat_retention.is_loading()
        {
            self.command(
                Command::Request(ShellRequest::ChatRetention(Ask::Read).into()),
                cx,
            );
        }
    }

    pub(in crate::ui) fn drop_saved_chats_question(&mut self) {
        self.extras.saved_chats.question = None;
    }

    /// Take in what the hub answered. `next` is not on screen yet.
    pub(in crate::ui) fn sync_saved_chats(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chats = &mut self.extras.saved_chats;
        let mut read = false;
        if next.shell.connection != chats.connection {
            // Another connection, perhaps another hub: its own settings.
            chats.connection = next.shell.connection;
            chats.config_changes = next.shell.config_changes;
            chats.known = None;
            chats.question = None;
            chats.error = None;
            read = true;
        }
        if next.shell.config_changes != chats.config_changes {
            chats.config_changes = next.shell.config_changes;
            read = true;
        }
        let slot = &next.shell.chat_retention;
        if let Some(state) = slot.status()
            && !state.loading
            && state.number > chats.receipt
        {
            chats.receipt = state.number;
            let change = matches!(state.request, ShellRequest::ChatRetention(a) if a.is_change());
            if let Some(now) = slot.ready_shared() {
                // A failed change stays told when the settings are read again.
                if change || matches!(chats.error, Some((Row::Status, _))) {
                    chats.error = None;
                }
                if (chats.question.as_ref()).is_some_and(|q| q.over != now.wish) {
                    chats.question = None;
                }
                chats.known = Some(now.clone());
                self.sync_backup_folder(window, cx);
            } else {
                let why = (slot.failure())
                    .unwrap_or("The hub's answer could not be read.")
                    .to_owned();
                if change {
                    if let ShellRequest::ChatRetention(Ask::Set { wish, .. }) = state.request {
                        chats.refused = Some(wish.clone());
                    }
                    chats.error = Some((chats.changed.unwrap_or(Row::Status), why));
                    // It may have been saved all the same.
                    read = true;
                } else if unsupported(&why) {
                    chats.known = None;
                } else if chats.known.is_some() {
                    chats.error = Some((Row::Status, why));
                }
            }
        }
        if read
            && self.screen == Screen::Settings
            && !self.demo
            && next.shell.connected
            && !slot.is_loading()
        {
            // Once `next` is on screen.
            cx.defer_in(window, |this, _, cx| this.start_saved_chats_watch(cx));
        }
    }

    /// Copy the hub's backup folder into its field when it changes, and into
    /// "Back up now" unless another folder is typed there.
    fn sync_backup_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chats = &mut self.extras.saved_chats;
        let Some(folder) = (chats.known.as_ref()).map(|known| known.wish.backup_folder.clone())
        else {
            return;
        };
        if chats.folder_applied.as_ref() == Some(&folder) {
            return;
        }
        let before = chats
            .folder_applied
            .replace(folder.clone())
            .unwrap_or_default();
        chats.backup_first = false;
        chats
            .folder
            .update(cx, |input, cx| input.set_value(folder.clone(), window, cx));
        if chats.backup_to.read(cx).value().as_ref() == before.as_str() {
            chats
                .backup_to
                .update(cx, |input, cx| input.set_value(folder, window, cx));
        }
    }

    fn change_saved_chats(&mut self, row: Row, ask: Ask, cx: &mut Context<Self>) {
        if !self.saved_chats_writable(ask.method()) {
            return;
        }
        let chats = &mut self.extras.saved_chats;
        chats.question = None;
        chats.error = None;
        chats.refused = None;
        chats.changed = Some(row);
        self.request(ShellRequest::ChatRetention(ask), cx);
        cx.notify();
    }

    /// The user picked `wish`: ask the hub for it at once if it keeps at least
    /// as much, or ask the user first.
    fn choose_retention(&mut self, row: Row, wish: Wish, cx: &mut Context<Self>) {
        self.drop_saved_chats_question();
        cx.notify();
        let Some(known) = self.extras.saved_chats.known.clone() else {
            return;
        };
        let waiting = known.unconfirmed || known.held.is_some();
        if (wish == known.wish && !waiting)
            || !self.saved_chats_writable(methods::CHATS_SET_RETENTION)
        {
            return;
        }
        // Refused once although it keeps more (something became due
        // meanwhile): with its counts shown it goes through.
        let refused = self.extras.saved_chats.refused.as_ref() == Some(&wish);
        if !known.asks_before(&wish) && !refused {
            let shown = Due::default();
            self.change_saved_chats(row, Ask::Set { wish, shown }, cx);
            return;
        }
        self.extras.saved_chats.error = None;
        self.extras.saved_chats.question = Some(Question {
            row,
            over: known.wish.clone(),
            after: self.view.shell.chat_retention_preview.number,
            wish: wish.clone(),
        });
        self.request(ShellRequest::ChatRetentionPreview(wish), cx);
    }

    /// What the hub found would go, for the question on screen.
    fn question_answer(&self, question: &Question) -> Result<Option<Preview>, String> {
        let slot = &self.view.shell.chat_retention_preview;
        let mine = slot.number > question.after
            && matches!(&slot.request, Some(ShellRequest::ChatRetentionPreview(wish)) if *wish == question.wish);
        if !mine || slot.is_loading() {
            return Ok(None);
        }
        match slot.ready() {
            Some(found) => Ok(Some(*found)),
            None => Err(slot
                .failure()
                .unwrap_or("The hub's answer could not be read.")
                .to_owned()),
        }
    }

    /// The user read what would go and wants it.
    fn agree_to_retention(&mut self, cx: &mut Context<Self>) {
        let Some(question) = self.extras.saved_chats.question.take() else {
            return;
        };
        let Ok(Some(found)) = self.question_answer(&question) else {
            self.extras.saved_chats.question = Some(question);
            return;
        };
        let ask = Ask::Set {
            wish: question.wish,
            shown: found.due,
        };
        self.change_saved_chats(question.row, ask, cx);
    }

    fn choose_days(&mut self, row: Row, days: u32, cx: &mut Context<Self>) {
        let Some(mut wish) = (self.extras.saved_chats.known.as_ref()).map(|k| k.wish.clone())
        else {
            return;
        };
        match row {
            Row::Keep => wish.keep_days = days,
            _ => wish.tool_output_days = days,
        }
        self.choose_retention(row, wish, cx);
    }

    fn save_typed_days(&mut self, row: Row, cx: &mut Context<Self>) {
        let typed = self.extras.saved_chats.days[usize::from(row != Row::Keep)]
            .read(cx)
            .value()
            .to_string();
        match typed_days(&typed) {
            Ok(days) => self.choose_days(row, days, cx),
            Err(why) => self.refuse_saved_chats(row, why, cx),
        }
    }

    /// Say what is wrong with what was typed for `row`.
    fn refuse_saved_chats(&mut self, row: Row, why: String, cx: &mut Context<Self>) {
        self.drop_saved_chats_question();
        self.extras.saved_chats.error = Some((row, why));
        cx.notify();
    }

    fn choose_backup_folder(&mut self, folder: String, cx: &mut Context<Self>) {
        let Some(mut wish) = (self.extras.saved_chats.known.as_ref()).map(|k| k.wish.clone())
        else {
            return;
        };
        wish.backup_folder = folder;
        self.choose_retention(Row::Expiry, wish, cx);
    }

    fn save_backup_folder(&mut self, cx: &mut Context<Self>) {
        let folder = self.extras.saved_chats.folder.read(cx).value();
        match folder.trim() {
            "" => self.refuse_saved_chats(Row::Expiry, "Enter a folder first.".into(), cx),
            folder => self.choose_backup_folder(folder.to_owned(), cx),
        }
    }

    fn back_up_chats(&mut self, cx: &mut Context<Self>) {
        let folder = self.extras.saved_chats.backup_to.read(cx).value();
        match folder.trim().to_owned() {
            folder if folder.is_empty() => {
                self.refuse_saved_chats(Row::Backup, "Enter a folder first.".into(), cx)
            }
            folder => self.change_saved_chats(Row::Backup, Ask::Backup { folder }, cx),
        }
    }

    fn import_chat_backup(&mut self, cx: &mut Context<Self>) {
        let path = self.extras.saved_chats.import_from.read(cx).value();
        match path.trim().to_owned() {
            path if path.is_empty() => {
                self.refuse_saved_chats(Row::Import, "Enter a backup file first.".into(), cx)
            }
            path => self.change_saved_chats(Row::Import, Ask::Import { path }, cx),
        }
    }

    /// The system's picker for the field of `row`, a file for an import.
    fn pick_for_saved_chats(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let chats = &self.extras.saved_chats;
        let (field, prompt) = match row {
            Row::Import => (chats.import_from.clone(), "Choose a backup"),
            Row::Backup => (chats.backup_to.clone(), "Choose a folder for the backup"),
            _ => (chats.folder.clone(), "Choose a folder for backups"),
        };
        let pick = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: row == Row::Import,
            directories: row != Row::Import,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = pick.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.first() {
                        let path = path.to_string_lossy().into_owned();
                        field.update(cx, |input, cx| input.set_value(path, window, cx));
                    }
                }
                Ok(Ok(None)) => {}
                _ => this.refuse_saved_chats(
                    row,
                    "Could not open the picker. You can enter the path instead.".into(),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// The control of `row`, with its question, its error and its progress.
    pub(in crate::ui) fn render_saved_chats(&self, row: Row, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let Some(known) = self.extras.saved_chats.known.clone() else {
            return div();
        };
        let control = match row {
            Row::Status => self.render_saved_chats_status(&known, cx),
            Row::Keep => self.render_days(row, &KEEP_DAYS, known.wish.keep_days, cx),
            Row::ToolOutput => {
                self.render_days(row, &TOOL_OUTPUT_DAYS, known.wish.tool_output_days, cx)
            }
            Row::Expiry => self.render_chat_expiry(&known, cx),
            Row::Backup => self.render_path_row(
                row,
                "Back up now",
                methods::CHATS_BACKUP,
                !known.going,
                |this, cx| this.back_up_chats(cx),
                cx,
            ),
            Row::Import => self.render_path_row(
                row,
                "Import",
                methods::CHATS_IMPORT_BACKUP,
                !known.going,
                |this, cx| this.import_chat_backup(cx),
                cx,
            ),
        };
        let chats = &self.extras.saved_chats;
        let error = { chats.error.as_ref() }
            .filter(|(of, _)| *of == row)
            .map(|(_, why)| {
                chrome::notice_line(why.clone(), chrome::Tone::Error, p)
                    .debug_selector(|| "saved-chats-error".into())
            });
        let changing = (chats.changed == Some(row) && self.saved_chats_changing()).then(|| {
            let what = match row {
                Row::Backup | Row::Import => "Starting…",
                _ => "Saving…",
            };
            chrome::notice_line(what, chrome::Tone::Loading, p)
        });
        control
            .flex()
            .flex_col()
            .gap_2()
            .children(error)
            .children(changing)
            .children(
                { chats.question.as_ref() }
                    .filter(|question| question.row == row)
                    .map(|question| self.render_retention_question(question, cx)),
            )
    }

    fn render_saved_chats_status(&self, known: &Retention, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let tone = |tone: LineTone| match tone {
            LineTone::Info => chrome::Tone::Info,
            LineTone::Loading => chrome::Tone::Loading,
            LineTone::Success => chrome::Tone::Success,
            LineTone::Warning => chrome::Tone::Warning,
            LineTone::Error => chrome::Tone::Error,
        };
        let held = known.held.map(|held| {
            let mut what = Vec::new();
            if held.chats > 0 {
                what.push(counted(held.chats, "chat", "chats"));
            }
            if held.tool_outputs > 0 {
                what.push(format!(
                    "the tool output of {}",
                    counted(held.tool_outputs, "chat", "chats")
                ));
            }
            if what.is_empty() {
                what.push("Many chats".into());
            }
            format!(
                "Due all at once: {}. They may have been imported only now, or the clock of the hub's computer is wrong. None of these is removed until you say so.",
                what.join(" and ")
            )
        });
        let unconfirmed = known.unconfirmed.then(|| {
            "The hub's config file asks for something else than was agreed to here. What was agreed to holds until you confirm the change."
                .to_owned()
        });
        let label = match &known.held {
            Some(held) if held.chats > 0 => "Delete them…",
            Some(_) => "Remove it…",
            None => "Review…",
        };
        let waits = held.is_some() || unconfirmed.is_some();
        let wish = known.wish.clone();
        let enabled = self.saved_chats_writable(methods::CHATS_SET_RETENTION)
            && self.extras.saved_chats.question.is_none();
        div()
            .debug_selector(|| "saved-chats-status".into())
            .children(
                { known.summary.iter() }
                    .map(|(text, of)| chrome::notice_line(text.clone(), tone(*of), p)),
            )
            .children(held.map(|text| {
                chrome::notice_line(text, chrome::Tone::Warning, p)
                    .debug_selector(|| "saved-chats-held".into())
            }))
            .children(unconfirmed.map(|text| {
                chrome::notice_line(text, chrome::Tone::Warning, p)
                    .debug_selector(|| "saved-chats-unconfirmed".into())
            }))
            .when(waits, |d| {
                d.child(
                    div().flex().child(
                        self.button("saved-chats-review", label, enabled)
                            .debug_selector(|| "saved-chats-review".into())
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.choose_retention(Row::Status, wish.clone(), cx)
                                }))
                            }),
                    ),
                )
            })
    }

    /// The periods offered, the one in the config when it is another, and a
    /// field for one's own.
    fn render_days(&self, row: Row, offered: &[u32], current: u32, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let ix = usize::from(row != Row::Keep);
        let (id, field, save) = if row == Row::Keep {
            ("keep-chats-days", "keep-chats-typed", "keep-chats-save")
        } else {
            (
                "keep-tool-output-days",
                "keep-tool-output-typed",
                "keep-tool-output-save",
            )
        };
        let mut days = offered.to_vec();
        if !days.contains(&current) {
            days.push(current);
            days.sort_unstable();
        }
        let typing = self.extras.saved_chats.typing[ix];
        let writable = self.saved_chats_writable(methods::CHATS_SET_RETENTION);
        let options = { days.into_iter() }
            .map(|days| (Some(days), days_label(days)))
            .chain([(None, "Other…".to_owned())])
            .collect();
        div()
            .child(div().flex().child(self.segmented_enabled(
                id,
                options,
                (!typing).then_some(current),
                writable,
                move |this, days, window, cx| {
                    let chats = &mut this.extras.saved_chats;
                    chats.error = None;
                    chats.typing[ix] = days.is_none();
                    match days {
                        Some(days) => this.choose_days(row, days, cx),
                        None => {
                            this.drop_saved_chats_question();
                            this.extras.saved_chats.days[ix]
                                .update(cx, |input, cx| input.focus(window, cx));
                            cx.notify();
                        }
                    }
                },
                cx,
            )))
            .when(typing, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .debug_selector(move || field.into())
                                .w(px(120.))
                                .child(
                                    Input::new(&self.extras.saved_chats.days[ix])
                                        .disabled(!writable),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child("days"),
                        )
                        .child(
                            self.primary_button(save, "Save", writable)
                                .debug_selector(move || save.into())
                                .on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.save_typed_days(row, cx)
                                    }),
                                ),
                        ),
                )
            })
    }

    fn render_chat_expiry(&self, known: &Retention, cx: &mut Context<Self>) -> Div {
        let chats = &self.extras.saved_chats;
        let writable = self.saved_chats_writable(methods::CHATS_SET_RETENTION);
        let backup = chats.backup_first || !known.wish.backup_folder.is_empty();
        let options = vec![
            (false, "Delete it".to_owned()),
            (true, "Back it up first".to_owned()),
        ];
        div()
            .child(div().flex().child(self.segmented_enabled(
                "chat-expiry-choice",
                options,
                backup,
                writable,
                |this, backup, window, cx| {
                    let chats = &mut this.extras.saved_chats;
                    chats.error = None;
                    chats.backup_first = backup;
                    if backup {
                        // Nothing to save before its folder is.
                        this.drop_saved_chats_question();
                        this.extras
                            .saved_chats
                            .folder
                            .update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    } else {
                        this.choose_backup_folder(String::new(), cx);
                    }
                },
                cx,
            )))
            .when(backup, |d| {
                d.child(self.render_path_row(
                    Row::Expiry,
                    "Save",
                    methods::CHATS_SET_RETENTION,
                    true,
                    |this, cx| this.save_backup_folder(cx),
                    cx,
                ))
            })
    }

    /// A path on the hub's computer, its picker when that is this one, and
    /// what to do with it.
    fn render_path_row(
        &self,
        row: Row,
        label: &'static str,
        method: &str,
        free: bool,
        go: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Div {
        let chats = &self.extras.saved_chats;
        let (field, id, pick, button) = match row {
            Row::Import => (
                &chats.import_from,
                "import-chats-path",
                "import-chats-pick",
                "import-chats-go",
            ),
            Row::Backup => (
                &chats.backup_to,
                "back-up-chats-path",
                "back-up-chats-pick",
                "back-up-chats-go",
            ),
            _ => (
                &chats.folder,
                "chat-expiry-path",
                "chat-expiry-pick",
                "chat-expiry-save",
            ),
        };
        let enabled = free && self.saved_chats_writable(method);
        div().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .debug_selector(move || id.into())
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(field).disabled(!enabled)),
                )
                .when(self.extras.local_paths, |d| {
                    d.child(
                        self.button(pick, "Choose…", enabled)
                            .debug_selector(move || pick.into())
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    this.pick_for_saved_chats(row, window, cx)
                                }))
                            }),
                    )
                })
                .child(
                    self.primary_button(button, label, enabled)
                        .debug_selector(move || button.into())
                        .when(enabled, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| go(this, cx)))
                        }),
                ),
        )
    }

    fn render_retention_question(&self, question: &Question, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let answer = self.question_answer(question);
        let cancel = self
            .button("saved-chats-cancel", "Cancel", true)
            .debug_selector(|| "saved-chats-cancel".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.drop_saved_chats_question();
                cx.notify();
            }));
        let (words, go) = match &answer {
            Ok(None) => (
                chrome::notice_line(
                    "Counting the chats this concerns…",
                    chrome::Tone::Loading,
                    p,
                ),
                None,
            ),
            Err(why) => (
                chrome::notice_line(why.clone(), chrome::Tone::Error, p)
                    .debug_selector(|| "saved-chats-error".into()),
                None,
            ),
            Ok(Some(found)) => {
                let (heading, text) = question_text(question.row, &question.wish, found);
                let label = go_ahead_label(question.row, &question.wish, found.due);
                let enabled = self.saved_chats_writable(methods::CHATS_SET_RETENTION);
                (
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.text))
                        .child(div().font_weight(FontWeight::MEDIUM).child(heading))
                        .child(text),
                    Some(
                        self.danger_button("saved-chats-agree", label, enabled)
                            .debug_selector(|| "saved-chats-agree".into())
                            .when(enabled, |d| {
                                d.on_click(
                                    cx.listener(|this, _, _, cx| this.agree_to_retention(cx)),
                                )
                            }),
                    ),
                )
            }
        };
        div()
            .debug_selector(|| "saved-chats-question".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .p_3()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.base))
            .child(words.flex_1().min_w(px(200.)))
            .child(cancel)
            .children(go)
    }
}

/// Typing into the fields, for the tests of this page.
#[cfg(test)]
impl Workspace {
    pub(in crate::ui) fn set_typed_chat_days(
        &mut self,
        days: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let days = days.to_owned();
        self.extras.saved_chats.days[0].update(cx, |input, cx| input.set_value(days, window, cx));
    }

    pub(in crate::ui) fn set_chat_backup_folder(
        &mut self,
        folder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder = folder.to_owned();
        { &self.extras.saved_chats.folder }
            .update(cx, |input, cx| input.set_value(folder, window, cx));
    }

    pub(in crate::ui) fn set_chat_import_path(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = path.to_owned();
        { &self.extras.saved_chats.import_from }
            .update(cx, |input, cx| input.set_value(path, window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(chats: u64, tool_outputs: u64) -> Preview {
        Preview {
            due: Due {
                chats,
                tool_outputs,
            },
            saved: 340,
        }
    }

    #[test]
    fn a_question_says_how_much_goes_and_whether_it_comes_back() {
        let mut wish = Wish {
            keep_days: 30,
            ..Default::default()
        };
        let (heading, text) = question_text(Row::Keep, &wish, &found(12, 0));
        assert_eq!(heading, "Delete chats not used for 30 days?");
        assert_eq!(
            text,
            "12 of 340 chats would be deleted now. This cannot be undone."
        );
        let both = question_text(Row::Keep, &wish, &found(1, 1)).1;
        assert!(both.contains("The tool output of 1 other chat would be removed now."));
        let none = question_text(Row::Keep, &wish, &found(0, 0)).1;
        assert_eq!(none, "Nothing is that old yet, so nothing goes now.");
        wish.backup_folder = "/b".into();
        let kept = question_text(Row::Keep, &wish, &found(12, 0)).1;
        assert_eq!(kept, "12 of 340 chats would be backed up and deleted now.");
        // The backup is of the chats, not of what other chats lose.
        assert!(
            question_text(Row::Keep, &wish, &found(12, 3))
                .1
                .ends_with("This cannot be undone.")
        );
        assert_eq!(
            go_ahead_label(Row::Keep, &wish, found(1, 9).due),
            "Delete 1 chat"
        );
        assert_eq!(
            go_ahead_label(Row::ToolOutput, &wish, found(0, 0).due),
            "Use 90 days"
        );
    }
}
