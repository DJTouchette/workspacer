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
/// Looks after a change the hub took, whether or not it says it works: a
/// short job may be over already, or not begun.
const LOOKS: u8 = 3;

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
    /// Why the last reading failed.
    read_error: Option<String>,
    /// Something changed while a reading was under way: read once more.
    again: bool,
    /// Looks still to come after a change.
    looks: u8,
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
            read_error: None,
            again: false,
            looks: 0,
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

/// The question over `wish`, picked at `row` in place of `known`, in the
/// user's words: what it is about, and what would go now.
fn question_text(row: Row, wish: &Wish, known: &Retention, found: &Preview) -> (String, String) {
    let Due {
        chats,
        tool_outputs,
    } = found.due;
    let shorter = |now: u32, before: u32| now != 0 && (before == 0 || now < before);
    let bare = wish.backup_folder.is_empty();
    let backup = if bare {
        "No backup first."
    } else {
        "Expired chats are backed up first."
    };
    let (keep, output) = (
        days_label(wish.keep_days),
        days_label(wish.tool_output_days),
    );
    let heading = match row {
        Row::Keep if wish.keep_days == 0 => "Keep chats forever?".into(),
        Row::Keep if chats > 0 || shorter(wish.keep_days, known.wish.keep_days) => {
            format!("Delete chats not used for {keep}?")
        }
        Row::Keep => format!("Keep chats for {keep}?"),
        Row::ToolOutput if wish.tool_output_days == 0 => "Keep tool output forever?".into(),
        Row::ToolOutput
            if tool_outputs > 0 || shorter(wish.tool_output_days, known.wish.tool_output_days) =>
        {
            format!("Remove tool output after {output}?")
        }
        Row::ToolOutput => format!("Keep tool output for {output}?"),
        Row::Expiry if bare => "Delete expired chats without a backup?".into(),
        Row::Expiry => "Back up chats before they are deleted?".into(),
        _ => format!(
            "Keep chats: {}. Keep tool output: {}. {backup}",
            keep.to_lowercase(),
            output.to_lowercase(),
        ),
    };
    let chats_go = (chats > 0).then(|| {
        format!(
            "{chats} of {} would be {} now{}.",
            counted(found.saved, "chat", "chats"),
            if bare {
                "deleted"
            } else {
                "backed up and deleted"
            },
            if bare { ", without a backup" } else { "" }
        )
    });
    let output_goes = (tool_outputs > 0).then(|| {
        let (one, many) = if chats > 0 {
            ("other chat", "other chats")
        } else {
            ("chat", "chats")
        };
        let of = counted(tool_outputs, one, many);
        format!("The tool output of {of} would be removed now.")
    });
    // What the picked value itself does, then what its confirmation lets go
    // besides.
    let (own, besides) = match row {
        Row::Keep => (vec![chats_go], vec![output_goes]),
        Row::ToolOutput => (vec![output_goes], vec![chats_go]),
        Row::Expiry => (Vec::new(), vec![chats_go, output_goes]),
        _ => (vec![chats_go, output_goes], Vec::new()),
    };
    let mut what: Vec<String> = own.into_iter().flatten().collect();
    let besides: Vec<String> = besides.into_iter().flatten().collect();
    if what.is_empty() && besides.is_empty() {
        what.push("Nothing is that old yet, so nothing goes now.".into());
        if bare && wish.keep_days != 0 && matches!(row, Row::Keep | Row::Status) {
            what.push("Chats that expire later are deleted without a backup.".into());
        }
    }
    let mut also = besides;
    if known.unconfirmed && row != Row::Status {
        // The whole of it is agreed to, not only what was picked.
        if row != Row::Keep {
            also.push(format!("Keep chats: {}.", keep.to_lowercase()));
        }
        if row != Row::ToolOutput {
            also.push(format!("Keep tool output: {}.", output.to_lowercase()));
        }
        if row != Row::Expiry && wish.keep_days != 0 {
            also.push(backup.into());
        }
    }
    if !also.is_empty() {
        what.push(format!("This also confirms: {}", also.join(" ")));
    }
    if tool_outputs > 0 || (chats > 0 && bare) {
        what.push("This cannot be undone.".into());
    }
    (heading, what.join(" "))
}

/// What the button that goes ahead says.
fn go_ahead_label(row: Row, wish: &Wish, due: Due) -> String {
    let picked = |days| match days {
        0 => "Keep forever".into(),
        days => format!("Use {}", days_label(days)),
    };
    match row {
        _ if due.chats > 0 => format!("Delete {}", counted(due.chats, "chat", "chats")),
        Row::Keep => picked(wish.keep_days),
        Row::ToolOutput | Row::Status if due.tool_outputs > 0 => "Remove tool output".into(),
        Row::ToolOutput => picked(wish.tool_output_days),
        Row::Expiry if wish.backup_folder.is_empty() => "Delete without a backup".into(),
        Row::Expiry => "Back up first".into(),
        _ => "Confirm".into(),
    }
}

impl Workspace {
    /// The rows to show: all once the hub has said how long it keeps chats,
    /// only how it stands when it could not say, none with a hub from before.
    pub(in crate::ui) fn saved_chats_shows(&self, row: Row) -> bool {
        let chats = &self.extras.saved_chats;
        self.view.may_call(methods::CHATS_RETENTION)
            && (chats.known.is_some() || row == Row::Status && chats.read_error.is_some())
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
        self.extras.saved_chats.again = self.view.shell.chat_retention.is_loading();
        self.read_saved_chats(cx);
        self.extras.saved_chats.watch = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let on = this.update(cx, |this, cx| {
                    if this.screen != Screen::Settings {
                        this.drop_saved_chats_question();
                        return false;
                    }
                    let chats = &mut this.extras.saved_chats;
                    let going = chats.known.as_ref().is_some_and(|known| known.going);
                    if going || chats.looks > 0 || chats.read_error.is_some() {
                        chats.looks = chats.looks.saturating_sub(1);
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
            chats.read_error = None;
            chats.refused = None;
            chats.looks = 0;
            chats.typing = [false; 2];
            chats.backup_first = false;
            // The folder of the hub before is not this one's.
            let before = chats.folder_applied.take().unwrap_or_default();
            for field in [&chats.folder, &chats.backup_to] {
                if *field == chats.folder || field.read(cx).value().as_ref() == before.as_str() {
                    field.update(cx, |input, cx| input.set_value("", window, cx));
                }
            }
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
                chats.read_error = None;
                // A failed change stays told when the settings are read again.
                if change {
                    chats.error = None;
                    chats.looks = LOOKS;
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
                    chats.read_error = None;
                } else {
                    chats.read_error = Some(why);
                }
            }
        }
        let chats = &mut self.extras.saved_chats;
        // What a reading under way finds may be from before the change.
        if slot.is_loading() {
            chats.again |= read;
        } else {
            read |= std::mem::take(&mut chats.again);
        }
        let preview = &next.shell.chat_retention_preview;
        if (chats.question.as_ref()).is_some_and(|q| preview.number > q.after)
            && !preview.is_loading()
        {
            cx.defer_in(window, |this, _, cx| this.skip_idle_question(cx));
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

    /// The counts are there, nothing goes and nothing is kept for less: there
    /// is nothing to ask.
    fn skip_idle_question(&mut self, cx: &mut Context<Self>) {
        let chats = &self.extras.saved_chats;
        let (Some(question), Some(known)) = (&chats.question, &chats.known) else {
            return;
        };
        // While unconfirmed the config is not what was agreed to, so less may
        // be kept than that.
        if !known.unconfirmed
            && !question.wish.keeps_less_than(&question.over)
            && matches!(self.question_answer(question), Ok(Some(found)) if found.due == Due::default())
        {
            self.agree_to_retention(cx);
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
        let read_error = { self.extras.saved_chats.read_error.as_ref() }
            .filter(|_| row == Row::Status)
            .map(|why| {
                chrome::notice_line(
                    format!("Couldn't read how chats are kept: {why}"),
                    chrome::Tone::Error,
                    p,
                )
                .debug_selector(|| "saved-chats-unread".into())
            });
        let Some(known) = self.extras.saved_chats.known.clone() else {
            return div().children(read_error);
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
            .children(read_error)
            .children(error)
            .children(changing)
            .children(
                { chats.question.as_ref() }
                    .filter(|question| question.row == row)
                    .map(|question| self.render_retention_question(question, &known, cx)),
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
                "Due all at once: {}. They may have been imported just now, or the clock of the hub's computer may be wrong. None of these is removed until you say so.",
                what.join(" and ")
            )
        });
        let unconfirmed = known.unconfirmed.then(|| {
            "The hub's config file asks for something other than what was agreed to here. The agreement holds until you confirm the change."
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
        let unsaved = chats.backup_first && known.wish.backup_folder.is_empty();
        let backup = unsaved || !known.wish.backup_folder.is_empty();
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
            .when(unsaved, |d| {
                let text = if known.wish.keep_days == 0 {
                    "Not saved yet: chats would be deleted without a backup."
                } else {
                    "Not saved yet: chats are deleted without a backup."
                };
                d.child(
                    chrome::notice_line(text, chrome::Tone::Warning, self.palette())
                        .debug_selector(|| "chat-expiry-unsaved".into()),
                )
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

    fn render_retention_question(
        &self,
        question: &Question,
        known: &Retention,
        cx: &mut Context<Self>,
    ) -> Div {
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
                let (heading, text) = question_text(question.row, &question.wish, known, found);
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

    fn wish(keep_days: u32, tool_output_days: u32, folder: &str) -> Wish {
        Wish {
            keep_days,
            tool_output_days,
            backup_folder: folder.into(),
        }
    }

    /// The question at `row` over a hub that asked for `before`.
    fn asked(row: Row, wish: &Wish, before: Wish, found: &Preview) -> (String, String) {
        let known = Retention {
            wish: before,
            ..Default::default()
        };
        question_text(row, wish, &known, found)
    }

    #[test]
    fn a_question_says_how_much_goes_and_whether_it_comes_back() {
        let less = wish(30, 90, "");
        let text = |wish: &Wish, found| asked(Row::Keep, wish, Wish::default(), &found);
        assert_eq!(
            text(&less, found(12, 0)),
            (
                "Delete chats not used for 30 days?".into(),
                "12 of 340 chats would be deleted now, without a backup. This cannot be undone."
                    .into()
            )
        );
        assert_eq!(
            text(&less, found(0, 0)).1,
            "Nothing is that old yet, so nothing goes now. Chats that expire later are deleted \
             without a backup."
        );
        let kept = wish(30, 90, "/b");
        assert_eq!(
            text(&kept, found(12, 0)).1,
            "12 of 340 chats would be backed up and deleted now."
        );
        // The backup is of the chats, not of what other chats lose.
        assert_eq!(
            text(&kept, found(12, 1)).1,
            "12 of 340 chats would be backed up and deleted now. This also confirms: The tool \
             output of 1 other chat would be removed now. This cannot be undone."
        );
    }

    #[test]
    fn a_question_fits_what_was_picked() {
        let held = found(0, 28);
        let longer = wish(365, 90, "");
        let (heading, text) = asked(Row::Keep, &longer, wish(30, 90, ""), &held);
        assert_eq!(heading, "Keep chats for 365 days?");
        assert!(text.starts_with("This also confirms: The tool output of 28 chats"));
        assert_eq!(go_ahead_label(Row::Keep, &longer, held.due), "Use 365 days");

        let forever = wish(0, 90, "");
        let (heading, _) = asked(Row::Keep, &forever, wish(30, 90, ""), &held);
        assert_eq!(heading, "Keep chats forever?");
        assert_eq!(
            go_ahead_label(Row::Keep, &forever, held.due),
            "Keep forever"
        );

        let output = wish(30, 0, "");
        let (heading, text) = asked(Row::ToolOutput, &output, wish(30, 90, ""), &found(12, 0));
        assert_eq!(heading, "Keep tool output forever?");
        assert!(text.starts_with("This also confirms: 12 of 340 chats would be deleted now"));
        let due = found(12, 0).due;
        assert_eq!(
            go_ahead_label(Row::ToolOutput, &output, due),
            "Delete 12 chats"
        );

        let backup = wish(30, 90, "/b");
        let (heading, _) = asked(Row::Expiry, &backup, wish(30, 90, ""), &held);
        assert_eq!(heading, "Back up chats before they are deleted?");
    }

    #[test]
    fn while_unconfirmed_the_rest_is_agreed_to_by_name() {
        let known = Retention {
            wish: wish(30, 30, ""),
            unconfirmed: true,
            ..Default::default()
        };
        let text = question_text(Row::Keep, &wish(0, 30, ""), &known, &found(0, 0)).1;
        assert!(text.ends_with("This also confirms: Keep tool output: 30 days."));
    }
}
