//! History's "From a terminal": conversations started with plain `claude` or
//! `codex`, and continuing one here. They are listed by themselves rather
//! than among the sessions: they page and are searched on their own, and none
//! of a session's actions (open, hide, delete) apply to them. Under "All
//! sessions" one line says how many there are.
use super::history::HistoryFilter;
use super::*;
use gpui::AnyElement;
use wks_native::kernel::{Provider, methods};
use wks_native::launch::Permission;
use wks_native::requests::{LaunchRequest, SessionsRequest};
use wks_native::sessions::history;
use wks_native::sessions::outside::{OutsideList, OutsideRow};
use wks_native::sessions::session_controls::refusal;

const ABOUT: &str = "Started with claude or codex in a terminal. Continue opens a copy as a new session and does not change the original.";
const SEARCH_DEBOUNCE_MS: u64 = 300;

#[derive(Default)]
pub(in crate::ui) struct OutsideUi {
    /// The list is on screen instead of the sessions.
    pub shown: bool,
    search_task: Option<gpui::Task<()>>,
    /// The conversation being continued, and the number of the last such
    /// request before it: its session opens once it is made.
    pub continuing: Option<(u64, Provider, String)>,
    /// The number of a refused request the page was opened after: old news.
    seen_refusal: u64,
}

impl Workspace {
    /// Listing and continuing both write or read this hub's own disk: an
    /// older hub has neither, and a view-only connection may do neither.
    pub(in crate::ui) fn outside_available(&self) -> bool {
        self.view.may_call(methods::SESSIONS_OUTSIDE)
            && self.view.may_call(methods::LAUNCH_CONTINUE_OUTSIDE)
    }

    /// The list on screen is this one.
    pub(in crate::ui) fn showing_outside(&self) -> bool {
        self.extras.recent.outside.shown && self.outside_available()
    }

    /// The conversations found for what is typed now; `None` while they are
    /// being read, or when the answer held is another search's.
    pub(in crate::ui) fn outside_list(&self, cx: &App) -> Option<&OutsideList> {
        let query = self.extras.recent.query.read(cx).value();
        self.view
            .sessions
            .outside
            .value
            .as_deref()
            .filter(|list| list.query == query.trim())
    }

    /// The page opens: what was refused on an earlier visit is not shown again.
    pub(in crate::ui) fn enter_outside(&mut self, cx: &mut Context<Self>) {
        let last = &self.view.launch.continue_outside;
        if last.failure().is_some() {
            self.extras.recent.outside.seen_refusal = last.number;
        }
        self.load_outside(cx);
    }

    pub(in crate::ui) fn load_outside(&mut self, cx: &mut Context<Self>) {
        self.extras.recent.outside.search_task = None;
        if self.outside_available() {
            let query = self.extras.recent.query.read(cx).value().trim().to_owned();
            self.request(
                SessionsRequest::Outside {
                    query,
                    cursor: None,
                },
                cx,
            );
        }
    }

    /// Search once typing pauses. A cleared field reads the whole list again.
    pub(in crate::ui) fn schedule_outside_search(&mut self, cx: &mut Context<Self>) {
        self.extras.recent.outside.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(SEARCH_DEBOUNCE_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.outside_list(cx).is_none() {
                    this.load_outside(cx);
                }
            });
        }));
    }

    fn load_older_outside(&mut self, cx: &mut Context<Self>) {
        let Some((query, cursor)) = self
            .outside_list(cx)
            .and_then(|list| Some((list.query.clone(), list.next.clone()?)))
        else {
            return;
        };
        self.request(
            SessionsRequest::Outside {
                query,
                cursor: Some(cursor),
            },
            cx,
        );
    }

    pub(in crate::ui) fn outside_rows(&self, cx: &App) -> usize {
        self.outside_list(cx).map_or(0, |list| list.rows.len())
    }

    /// Enter: continue the conversation under the cursor.
    pub(in crate::ui) fn continue_outside_cursor(&mut self, cx: &mut Context<Self>) {
        let cursor = self.extras.recent.cursor;
        let row = self
            .outside_list(cx)
            .and_then(|list| list.rows.get(cursor.min(list.rows.len().saturating_sub(1))))
            .cloned();
        if let Some(row) = row {
            self.continue_outside(&row, cx);
        }
    }

    fn can_continue_outside(&self, row: &OutsideRow) -> bool {
        row.folder_exists
            && self.view.shell.connected
            && self.extras.recent.outside.continuing.is_none()
    }

    /// Continue `row` in a copy, with the access a new session starts with.
    pub(in crate::ui) fn continue_outside(&mut self, row: &OutsideRow, cx: &mut Context<Self>) {
        if !self.can_continue_outside(row) {
            return;
        }
        let permission = self.settings.default_access(&row.provider);
        let Ok(mode) = permission.wire(&row.provider) else {
            return;
        };
        self.extras.recent.outside.continuing = Some((
            self.view.launch.continue_outside.number,
            row.provider.clone(),
            row.id.clone(),
        ));
        self.request(
            LaunchRequest::ContinueOutside {
                provider: row.provider.clone(),
                id: row.id.clone(),
                cwd: row.cwd.clone(),
                title: row.title.clone(),
                permission_mode: mode,
                skip_permissions: permission == Permission::FullAccess,
            },
            cx,
        );
        cx.notify();
    }

    /// Before a new view lands: show the session a conversation went on in.
    /// A refusal stays on the page, beside the list.
    pub(in crate::ui) fn sync_continued_outside(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((after, ..)) = &self.extras.recent.outside.continuing else {
            return;
        };
        let slot = &next.launch.continue_outside;
        if !next.shell.connected {
            self.extras.recent.outside.continuing = None;
        } else if slot.number > *after && !slot.loading {
            self.extras.recent.outside.continuing = None;
            if slot.error.is_none() && self.screen == Screen::Recent {
                // It opens by itself, not behind the chats of a split.
                self.leave_split_for_one(cx);
                self.show_screen(Screen::Conversation, window, cx);
            }
        }
    }

    /// Under "All sessions": how many of what the page shows started in a
    /// terminal, and the way to them. Nothing when there are none.
    pub(in crate::ui) fn render_outside_hint(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.outside_available() || self.extras.show_archived {
            return None;
        }
        let p = self.palette();
        let list = self.outside_list(cx).filter(|list| !list.rows.is_empty())?;
        let text = format!(
            "{} {}started in a terminal",
            list.count(),
            if list.query.is_empty() {
                ""
            } else {
                "that match, "
            }
        );
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .mb_2()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.muted))
                .child(Icon::new(IconName::SquareTerminal).size(px(icon_size::SM)))
                .child(
                    div()
                        .debug_selector(|| "history-outside-hint".into())
                        .child(text),
                )
                .child(
                    self.row_action("history-outside-show", "Show", true, false)
                        .debug_selector(|| "history-outside-show".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pick_history(HistoryFilter::Terminal, cx)
                        })),
                ),
        )
    }

    /// The list's items below the page's toolbar.
    pub(in crate::ui) fn render_outside(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette();
        let mut items: Vec<AnyElement> = vec![
            div()
                .min_h(px(28.))
                .mb_1()
                .flex()
                .items_center()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.muted))
                .child(ABOUT)
                .into_any_element(),
            self.continue_message().into_any_element(),
        ];
        let list = self.outside_list(cx);
        // Its own answer or its error; another search's says nothing here.
        if list.is_none() || self.view.sessions.outside.failure().is_some() {
            items.push(match self.view.sessions.outside.failure() {
                Some(error) => {
                    chrome::notice_line(refusal(error), chrome::Tone::Error, p).into_any_element()
                }
                None => chrome::notice_line("Looking for conversations…", chrome::Tone::Loading, p)
                    .into_any_element(),
            });
        }
        let Some(list) = list else {
            return items;
        };
        if list.rows.is_empty() {
            let (icon, title, body) = if list.query.is_empty() {
                (
                    IconName::SquareTerminal,
                    "Nothing from a terminal",
                    "Conversations you start with claude or codex in a terminal on this machine show up here.",
                )
            } else {
                (
                    IconName::Search,
                    "No conversations match",
                    "Try its first words, its folder, claude or codex. Esc clears the search.",
                )
            };
            items.push(
                self.history_empty(icon, title, body)
                    .debug_selector(|| "history-outside-empty".into())
                    .into_any_element(),
            );
        }
        let now = wks_native::conversation::timing::now_ms();
        let cursor = self
            .extras
            .recent
            .cursor
            .min(list.rows.len().saturating_sub(1));
        for (ix, row) in list.rows.iter().enumerate() {
            if ix == cursor && self.extras.recent.reveal.replace(false) {
                // The toolbar comes first.
                self.extras.recent.scroll.scroll_to_item(items.len() + 1);
            }
            items.push(
                self.render_outside_row(ix, row, ix == cursor, now, cx)
                    .into_any_element(),
            );
        }
        if list.next.is_some() {
            let loading = self.view.loading("outside-more");
            let enabled = self.view.shell.connected && !loading;
            items.push(
                div()
                    .pt_2()
                    .flex()
                    .justify_center()
                    .child(
                        self.button(
                            "history-outside-more",
                            if loading {
                                "Loading older conversations…"
                            } else {
                                "Load older conversations"
                            },
                            enabled,
                        )
                        .debug_selector(|| "history-outside-more".into())
                        .when(enabled, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| this.load_older_outside(cx)))
                        }),
                    )
                    .into_any_element(),
            );
            items.push(self.feature_message("outside-more").into_any_element());
        } else if list.truncated {
            items.push(
                div()
                    .pt_4()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child("There are older ones; only the newest were looked at.")
                    .into_any_element(),
            );
        }
        items
    }

    fn continue_message(&self) -> Div {
        let last = &self.view.launch.continue_outside;
        let seen = last.number == self.extras.recent.outside.seen_refusal;
        match last.failure().filter(|_| !seen) {
            Some(error) => chrome::notice_line(
                format!("Could not continue: {}", refusal(error)),
                chrome::Tone::Error,
                self.palette(),
            )
            .debug_selector(|| "history-outside-refused".into()),
            None => div(),
        }
    }

    fn render_outside_row(
        &self,
        ix: usize,
        row: &OutsideRow,
        selected: bool,
        now: i64,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let dot = || div().flex_shrink_0().text_color(rgb(p.disabled)).child("·");
        let enabled = self.can_continue_outside(row);
        let ours = self
            .extras
            .recent
            .outside
            .continuing
            .as_ref()
            .is_some_and(|(_, provider, id)| row.is(provider, id));
        let open = row.clone();
        div()
            .id(("outside-row", ix))
            .debug_selector(move || format!("outside-row-{ix}"))
            .mb(px(2.))
            .min_h(px(48.))
            .px_2()
            .py(px(6.))
            .rounded(px(p.control_radius))
            .flex()
            .items_center()
            .gap_3()
            .map(|d| {
                if selected {
                    d.bg(rgb(p.selected))
                } else {
                    d.hover(move |s| s.bg(chrome::tonal(p, alpha::FAINT)))
                }
            })
            .child(chrome::provider_mark(&row.provider, 28., p))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(chrome::scale::BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .child(if row.title.is_empty() {
                                "Untitled conversation".to_owned()
                            } else {
                                row.title.clone()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(div().flex_shrink_0().child(row.provider.label().to_owned()))
                            .when_some(row.account.clone(), |d, account| {
                                d.child(dot()).child(
                                    div()
                                        .flex_shrink_0()
                                        .max_w(px(160.))
                                        .truncate()
                                        .child(account),
                                )
                            })
                            .child(dot())
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono_font())
                                    .child(row.cwd.clone()),
                            )
                            .when(!row.folder_exists, |d| {
                                d.child(dot()).child(
                                    div()
                                        .debug_selector(move || format!("outside-gone-{ix}"))
                                        .flex_shrink_0()
                                        .text_color(rgb(p.warning))
                                        .child("This folder no longer exists"),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(history::age(row.updated_at, now)),
            )
            .child(
                self.row_action(
                    "continue-outside",
                    if ours { "Continuing…" } else { "Continue" },
                    enabled,
                    false,
                )
                .debug_selector(move || format!("outside-continue-{ix}"))
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.continue_outside(&open, cx)
                    }))
                }),
            )
    }
}
