//! On Session history: how far the hub is with saving the chats of earlier
//! sessions from their transcripts, and having it look again.
use super::*;
use wks_native::kernel::methods;
use wks_native::requests::SessionsRequest;
use wks_native::sessions::chat_import::ChatImport;

/// Between two looks while chats are being saved.
const EVERY: std::time::Duration = std::time::Duration::from_secs(3);
/// Transcripts that could not be read, listed by name.
const LISTED: usize = 5;

impl Workspace {
    fn chat_import(&self) -> Option<&ChatImport> {
        self.view
            .sessions
            .chat_import
            .value
            .as_deref()
            .filter(|import| !import.summary.is_empty())
    }

    /// The page opens: read how far it is, and again while it goes on.
    pub(in crate::ui) fn watch_chat_import(&mut self, cx: &mut Context<Self>) {
        self.extras.recent.chat_import = None;
        if !self.view.may_call(methods::SESSIONS_CHAT_IMPORT) {
            return;
        }
        self.read_chat_import(false, cx);
        self.extras.recent.chat_import = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let on = this.update(cx, |this, cx| {
                    if this.screen != Screen::Recent || !this.view.shell.connected {
                        return false;
                    }
                    let slot = &this.view.sessions.chat_import;
                    if !slot.is_loading() && this.chat_import().is_some_and(|import| import.going) {
                        this.read_chat_import(false, cx);
                    }
                    true
                });
                if !on.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    fn read_chat_import(&mut self, again: bool, cx: &mut Context<Self>) {
        // Not `request`: that clears the page's notice.
        self.command(
            Command::Request(SessionsRequest::ChatImport { again }.into()),
            cx,
        );
    }

    /// Whether the page starts with it: something goes on or went wrong.
    /// Otherwise it is told below the list.
    pub(in crate::ui) fn chat_import_first(&self) -> bool {
        self.chat_import()
            .is_some_and(|import| import.going || !import.failed.is_empty())
    }

    pub(in crate::ui) fn render_chat_import(&self, cx: &mut Context<Self>) -> Option<Div> {
        let import = self.chat_import()?;
        let p = self.palette();
        let again = !import.going && self.view.may_call(methods::SESSIONS_IMPORT_CHATS);
        let label = if import.failed.is_empty() && !import.gone {
            "Check again"
        } else {
            "Try again"
        };
        let more = import.failed.len().saturating_sub(LISTED);
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .mb_2()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.muted))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .debug_selector(|| "history-chat-import".into())
                                .child(import.summary.clone()),
                        )
                        .when(again, |d| {
                            d.child(
                                self.row_action("history-chat-import-again", label, true, false)
                                    .debug_selector(|| "history-chat-import-again".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.read_chat_import(true, cx);
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .children(import.failed.iter().take(LISTED).map(|failed| {
                    div()
                        .truncate()
                        .child(format!("{}: {}", failed.title, failed.why))
                }))
                .when(more > 0, |d| d.child(format!("and {more} more"))),
        )
    }
}
