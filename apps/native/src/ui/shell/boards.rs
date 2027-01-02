//! Boards in the window: opening a page in the user's own browser, and
//! Settings → Integrations → Boards
//! (`docs/architecture/boards.md`).
use wks_native::{
    browser,
    kernel::methods,
    requests::ShellRequest,
    shell::boards::{self, Change, Own, Page},
};

use super::*;

#[derive(Default)]
pub(in crate::ui) struct BoardsUi {
    /// The newest answers acted on, by request number.
    opened: u64,
    edited: u64,
    designed: u64,
    /// The theme the hub was last given, once a page was opened: a page on
    /// screen follows the theme when it is reloaded.
    theme: Option<boards::Theme>,
    /// The last page opened: the hub serves them all from one place.
    pub(in crate::ui) shown: Option<String>,
    /// Boards this hub turned out not to have.
    pub(in crate::ui) missing: std::collections::BTreeSet<String>,
}

/// Pages one hub serves share the start of their address.
pub(in crate::ui) fn same_place(a: &str, b: &str) -> bool {
    let place = |url: &str| url.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
    place(a) == place(b)
}

impl Workspace {
    /// This connection may open boards and say how they look.
    pub(in crate::ui) fn boards_reachable(&self) -> bool {
        self.view.shell.connected
            && self.view.may_call(methods::BOARDS_OPEN)
            && self.view.may_call(methods::BOARDS_DESIGN)
    }

    /// One of the hub's own pages, not something else on this machine.
    pub(in crate::ui) fn is_board(&self, url: &str) -> bool {
        let shown = self.boards.shown.as_deref();
        shown.is_some_and(|shown| same_place(shown, url)) && browser::address::is_board(url)
    }

    pub(in crate::ui) fn open_board(&mut self, page: Page, cx: &mut Context<Self>) {
        let theme = boards::theme(&self.palette());
        self.boards.theme = Some(theme.clone());
        self.request(ShellRequest::OpenBoard { page, theme }, cx);
    }

    /// The theme changed: the hub hears of it if pages are in use.
    pub(in crate::ui) fn sync_board_theme(&mut self, cx: &mut Context<Self>) {
        if self.boards.theme.is_none() || !self.boards_reachable() {
            return;
        }
        let theme = boards::theme(&self.palette());
        if self.boards.theme.as_ref() != Some(&theme) {
            self.boards.theme = Some(theme.clone());
            self.change_boards(Change::Theme(theme), cx);
        }
    }

    pub(in crate::ui) fn change_boards(&mut self, change: Change, cx: &mut Context<Self>) {
        self.request(ShellRequest::BoardDesign(change), cx);
    }

    /// Show what the hub answered: the page in the browser pane, or the file
    /// to edit in its own app.
    pub(in crate::ui) fn show_asked_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Another hub may answer next, or this one after a fault.
        if !self.view.shell.connected {
            self.boards.missing.clear();
        }
        let slot = &self.view.shell.board_open;
        if !slot.is_loading() && slot.number > self.boards.opened {
            self.boards.opened = slot.number;
            match (slot.ready().cloned(), slot.failure()) {
                (Some(page), _) => self.show_board(page, window, cx),
                (None, why) => {
                    let why = why.unwrap_or("the hub gave no address");
                    // One that expired or was deleted still has a page, which
                    // says so; this one the hub has never had, or forgot.
                    if let Some(ShellRequest::OpenBoard {
                        page: Page::One(id),
                        ..
                    }) = &slot.request
                        && why.contains("There is no board")
                    {
                        self.boards.missing.insert(id.clone());
                    }
                    self.extras.notice = format!("The page could not be opened: {why}");
                }
            }
        }
        let slot = &self.view.shell.board_file;
        if !slot.is_loading() && slot.number > self.boards.edited {
            self.boards.edited = slot.number;
            match (slot.ready().cloned(), slot.failure()) {
                (Some(file), _) if file.here => {
                    cx.open_with_system(std::path::Path::new(&file.path))
                }
                (Some(file), _) => {
                    self.extras.notice = format!("The file is on the hub's machine: {}", file.path)
                }
                (None, why) => {
                    let why = why.unwrap_or("the hub gave no file");
                    self.extras.notice = format!("The file could not be opened: {why}");
                }
            }
        }
        // A change that failed: say so, and show the design as it still is.
        let slot = &self.view.shell.board_design;
        if !slot.is_loading() && slot.number > self.boards.designed {
            self.boards.designed = slot.number;
            let read = matches!(slot.request, Some(ShellRequest::BoardDesign(Change::None)));
            if let Some(why) = slot.failure().filter(|_| !read) {
                let notice = format!("The board settings were not changed: {why}");
                // Asking clears the last notice.
                self.read_board_design(cx);
                self.extras.notice = notice;
            }
        }
    }

    /// For Settings, which shows it.
    pub(in crate::ui) fn read_board_design(&mut self, cx: &mut Context<Self>) {
        if !self.demo && self.boards_reachable() {
            self.change_boards(Change::None, cx);
        }
    }

    /// In the user's own browser, beside the conversation: the agent's keeps
    /// the page it is on. One tab serves them all.
    fn show_board(&mut self, page: boards::Opened, window: &mut Window, cx: &mut Context<Self>) {
        let url = page.url;
        self.boards.shown = Some(url.clone());
        // No Chromium for the pane: the system's browser shows it too, unless
        // the address is another machine's.
        if !page.chromium {
            if page.here {
                cx.open_url(&url);
            } else {
                self.extras.notice =
                    "To show boards, the hub's machine needs Chromium, Chrome, Brave or Edge."
                        .to_owned();
            }
            return;
        }
        let go = self.beside_open_page(browser::OWN, url);
        self.with_chat_in_use(window, cx, |chat, window, cx| {
            chat.show_own_browser(window, cx)
        });
        self.command(
            Command::Browser(browser::Command::Navigate {
                session: browser::OWN.to_owned(),
                go,
            }),
            cx,
        );
    }

    pub(in crate::ui) fn board_page_button(
        &self,
        id: &'static str,
        label: &'static str,
        page: Page,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ready = self.boards_reachable();
        self.button(id, label, ready)
            .debug_selector(move || id.into())
            .when(ready, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| this.open_board(page.clone(), cx)))
            })
    }

    fn board_choice(
        &self,
        id: &'static str,
        label: &'static str,
        options: &[(&str, &str)],
        now: &str,
        set: fn(String) -> Change,
        cx: &mut Context<Self>,
    ) -> Div {
        let options = options
            .iter()
            .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
            .collect();
        let pick = move |this: &mut Self, value: String, _: &mut Window, cx: &mut Context<Self>| {
            this.change_boards(set(value), cx)
        };
        let writable = self.boards_reachable();
        let control = self.segmented_enabled(id, options, now.to_owned(), writable, pick, cx);
        self.labelled(label, control)
    }

    /// Settings → how long boards stay, and the list of them.
    pub(in crate::ui) fn render_board_pages(&self, cx: &mut Context<Self>) -> Div {
        let design = self.view.shell.board_design.value.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(design.map(|design| {
                self.board_choice(
                    "board-keep",
                    "Keep for",
                    &boards::KEEPS,
                    &design.keep_for,
                    Change::KeepFor,
                    cx,
                )
            }))
            .child(div().flex().child(self.board_page_button(
                "boards-all",
                "See all boards",
                Page::All,
                cx,
            )))
    }

    /// Settings → how boards look.
    pub(in crate::ui) fn render_board_design(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let slot = &self.view.shell.board_design;
        let Some(design) = slot.value.clone() else {
            let (text, tone) = match (slot.failure(), self.boards_reachable()) {
                (Some(error), _) => (error.to_owned(), chrome::Tone::Error),
                (None, true) => ("Reading the design…".to_owned(), chrome::Tone::Loading),
                (None, false) if !self.view.shell.connected => (
                    "Connect to a hub to change this.".to_owned(),
                    chrome::Tone::Info,
                ),
                (None, false) => (
                    "This hub does not offer boards to this app.".to_owned(),
                    chrome::Tone::Info,
                ),
            };
            return div().child(chrome::notice_line(text, tone, p));
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.board_choice(
                "board-font",
                "Font",
                &boards::FONTS,
                &design.font,
                Change::Font,
                cx,
            ))
            .child(self.board_choice(
                "board-width",
                "Width",
                &boards::WIDTHS,
                &design.width,
                Change::Width,
                cx,
            ))
            .child(self.board_choice(
                "board-spacing",
                "Spacing",
                &boards::SPACINGS,
                &design.spacing,
                Change::Spacing,
                cx,
            ))
            .child(div().flex().child(self.board_page_button(
                "board-sample",
                "See the design",
                Page::Design,
                cx,
            )))
            .children(
                slot.failure()
                    .map(|error| chrome::notice_line(error.to_owned(), chrome::Tone::Error, p)),
            )
    }

    /// Settings → the files of the user's own that boards follow.
    pub(in crate::ui) fn render_board_files(&self, cx: &mut Context<Self>) -> Div {
        let ready = self.boards_reachable();
        let edit =
            |id: &'static str, label: &'static str, own: Own, cx: &mut Context<Self>| {
                self.button(id, label, ready)
                    .debug_selector(move || id.into())
                    .when(ready, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.change_boards(Change::Edit(own), cx)
                        }))
                    })
            };
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(edit("board-css", "Edit styles", Own::Css, cx))
            .child(edit("board-rules", "Edit rules", Own::Rules, cx))
    }
}
