//! The cards of what an agent made or touched
//! ([`wks_native::conversation::made`]): a board, a pull request, a ticket,
//! an agent. An item says what happened then. What the app knows of it now
//! (that the pull request is merged, how the agent is doing) is read here,
//! when the card is drawn, and is left out where nobody knows.
use wks_native::{
    conversation::made::{Made, What},
    requests::ShellRequest,
    shell::boards::Page,
};

use super::*;
use crate::ui::workspace::{pull_request, tickets};

/// Room for the transcript's hover copy button.
const COPY_ROOM: f32 = 40.;

/// What a card says; its button comes apart from it.
struct Face {
    /// Names the card for the tests: `made-{kind}-card`.
    kind: &'static str,
    icon: Icon,
    title: String,
    /// In the agent's words.
    summary: String,
    note: String,
    /// How it is now, and the colour that reads in.
    now: Option<(String, u32)>,
}

impl Workspace {
    /// The card of `made`, in the row `key`. `live`: in the chat's newest
    /// part, whose agents the app follows.
    pub(super) fn render_made_card(
        &mut self,
        key: &str,
        made: &Made,
        live: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        match &made.what {
            What::Board {
                title: _,
                summary,
                revision,
            } => self.board_card(key, made, summary, *revision, cx),
            What::PullRequest {
                repo,
                number,
                url,
                created,
                ..
            } => {
                let p = self.palette();
                let link = self
                    .selected_session()
                    .and_then(|s| s.pull_request.as_ref())
                    .filter(|link| same_address(&link.url, url));
                let did = if *created { "created" } else { "attached" };
                let face = Face {
                    kind: "pull-request",
                    icon: pull_request::icon(),
                    title: made.title(),
                    summary: String::new(),
                    note: format!("Pull request {did} · {repo}#{number}"),
                    now: link.filter(|link| !link.state.is_empty()).map(|link| {
                        let color = pull_request::state_color(link, p);
                        (link.state_label().to_owned(), color)
                    }),
                };
                // The session's own has a page here; another is on the web.
                let here = link.is_some() && !self.selected_remote();
                let url = url.clone();
                let open = self.made_button(key, "Open", true).on_click(cx.listener(
                    move |this, _, window, cx| {
                        if here {
                            this.open_feature(Screen::PullRequest, window, cx)
                        } else {
                            cx.open_url(&url)
                        }
                    },
                ));
                made_card(face, Some(open), p)
            }
            What::Ticket { key: name, url, .. } => {
                let p = self.palette();
                let known = self.view.workspace.tickets_mine.value.as_deref();
                let known = known.and_then(|list| {
                    let same = |t: &&_| same_ticket(t, name, url);
                    list.tickets.iter().find(same)
                });
                let face = Face {
                    kind: "ticket",
                    icon: tickets::icon(),
                    title: made.title(),
                    summary: String::new(),
                    note: format!("Ticket attached · {name}"),
                    now: known.filter(|t| !t.status.is_empty()).map(|t| {
                        let color = tickets::category_color(t.category, p);
                        (t.status.clone(), color)
                    }),
                };
                // On a tracker this hub reads, it has a page here.
                let here = self
                    .ticket_url(name)
                    .is_some_and(|page| same_address(&page, url));
                let (name, url) = (name.clone(), url.clone());
                let open = self.made_button(key, "Open", true).on_click(cx.listener(
                    move |this, _, window, cx| {
                        if here {
                            this.show_ticket(name.clone(), window, cx)
                        } else {
                            cx.open_url(&url)
                        }
                    },
                ));
                made_card(face, Some(open), p)
            }
            What::Agent { label, provider } => {
                let followed = self.child_ui.agents.carded.get(&made.id).filter(|_| live);
                let mut child = followed.cloned().or_else(|| {
                    let parent = self.selected_session()?;
                    let fleet = &self.view.sessions.roster;
                    Some(wks_native::sessions::child_agents::started(
                        parent, &made.id, label, fleet,
                    ))
                });
                // Until its model is known, whose agent it is.
                if let Some(child) = child.as_mut().filter(|child| child.model.is_empty())
                    && !provider.is_empty()
                {
                    child.model = Provider::from(provider.as_str()).label().to_owned();
                }
                let parent = self.view.sessions.selected.clone().unwrap_or_default();
                let children = child.as_slice();
                chrome::chat_card(self.palette())
                    .debug_selector(|| "made-agent-card".into())
                    .py_1()
                    .pr(px(COPY_ROOM))
                    .child(
                        // The card is its frame: no rail, as under a call.
                        self.render_children(parent.as_str(), key, children, window, cx)
                            .ml_0()
                            .pl_1()
                            .border_l_0(),
                    )
            }
        }
    }

    fn board_card(
        &self,
        key: &str,
        made: &Made,
        summary: &str,
        revision: u64,
        cx: &mut Context<Self>,
    ) -> Div {
        // A linked machine's pages are served there, not here.
        let here = !self.selected_remote();
        let gone = here && self.boards.missing.contains(&made.id);
        let page = Page::One(made.id.clone());
        let slot = &self.view.shell.board_open;
        let opening = slot.is_loading()
            && matches!(&slot.request, Some(ShellRequest::OpenBoard { page: asked, .. }) if *asked == page);
        let ready = !opening && self.boards_reachable();
        let note = match revision {
            _ if !here => "Board · On its own machine".to_owned(),
            _ if gone => "Board · No longer there".to_owned(),
            0 | 1 => "Board".to_owned(),
            revision => format!("Board · Version {revision}"),
        };
        let face = Face {
            kind: "board",
            icon: Icon::new(IconName::LayoutDashboard),
            title: made.title(),
            summary: summary.to_owned(),
            note,
            now: None,
        };
        let open = (here && !gone).then(|| {
            self.made_button(key, if opening { "Opening…" } else { "Open" }, ready)
                .when(ready, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| this.open_board(page.clone(), cx)))
                })
        });
        made_card(face, open, self.palette())
    }

    fn made_button(&self, key: &str, label: &'static str, enabled: bool) -> Stateful<Div> {
        self.button(format!("made-open-{key}"), label, enabled)
            .flex_shrink_0()
            .debug_selector(|| "made-open".into())
    }
}

/// Whether two addresses are of the same page.
fn same_address(a: &str, b: &str) -> bool {
    let plain = |url: &str| url.trim_end_matches('/').to_ascii_lowercase();
    plain(a) == plain(b)
}

fn same_ticket(ticket: &wks_native::workspace::tickets::Summary, key: &str, url: &str) -> bool {
    ticket.key.eq_ignore_ascii_case(key)
        && (ticket.url.is_empty() || same_address(&ticket.url, url))
}

fn made_card(face: Face, open: Option<Stateful<Div>>, p: Palette) -> Div {
    let kind = face.kind;
    chrome::chat_card(p)
        .debug_selector(move || format!("made-{kind}-card"))
        .child(
            div()
                .pl_3()
                .py(px(10.))
                .pr(px(COPY_ROOM))
                .flex()
                .items_center()
                .gap_3()
                .child(
                    face.icon
                        .size(px(icon_size::LG))
                        .flex_shrink_0()
                        .text_color(rgb(p.accent)),
                )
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
                                .text_size(px(scale::BODY))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text))
                                .child(face.title),
                        )
                        .when(!face.summary.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(scale::META))
                                    .text_color(rgb(p.muted))
                                    .child(face.summary),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(div().min_w_0().truncate().child(face.note))
                                .children(face.now.map(|(now, color)| {
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .gap_1()
                                        .child("·")
                                        .child(div().text_color(rgb(color)).child(now))
                                })),
                        ),
                )
                .children(open),
        )
}
