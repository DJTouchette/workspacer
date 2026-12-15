//! What a session is about, on screen: Session details' "Tickets & links"
//! card lists the tickets, pull requests and links attached to the session
//! (by the user or its agent), opens and removes them, and attaches one by
//! key or URL. Sending a ticket to an agent and picking one from the `#`
//! menu attach it too (see [`Workspace::attach_reference`]).
use super::*;
use crate::ui::shell::features;
use gpui::Subscription;
use gpui_component::input::InputEvent;
use wks_native::{
    kernel::methods,
    requests::WorkspaceRequest,
    sessions::session_references::{Attach, Kind, SessionReference},
};

pub(in crate::ui) struct SessionRefsUi {
    pub input: Entity<InputState>,
    /// Enter in the field attaches what was typed.
    _watch: Subscription,
}

impl SessionRefsUi {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Ticket or pull request: PROJ-7, #12, or a URL")
        });
        let _watch = cx.subscribe_in(
            &input,
            window,
            |this: &mut Workspace, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { secondary: false } = event
                    && this.screen == Screen::Session
                {
                    this.attach_typed_reference(window, cx);
                }
            },
        );
        Self { input, _watch }
    }
}

impl Workspace {
    /// Attach a ticket, pull request or link to `session`, as the user.
    /// Quietly nothing when this connection may not.
    pub(in crate::ui) fn attach_reference(
        &mut self,
        session: &str,
        attach: Attach,
        cx: &mut Context<Self>,
    ) {
        if session.is_empty()
            || !self.view.shell.connected
            || !self.view.may_call(methods::SESSIONS_ATTACH_REFERENCE)
        {
            return;
        }
        self.request(
            WorkspaceRequest::AttachReference {
                session: session.to_owned(),
                attach,
            },
            cx,
        );
    }

    fn attach_typed_reference(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.view.sessions.selected.clone() else {
            return;
        };
        let text = self.session_refs.input.read(cx).value().to_string();
        let Some(attach) = Attach::typed(&text) else {
            return;
        };
        self.session_refs
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.attach_reference(session.as_str(), attach, cx);
    }

    fn detach_reference(&mut self, reference: &SessionReference, cx: &mut Context<Self>) {
        let Some(session) = self.view.sessions.selected.clone() else {
            return;
        };
        self.request(
            WorkspaceRequest::DetachReference {
                session: session.to_string(),
                kind: reference.kind,
                key: reference.key.clone(),
            },
            cx,
        );
    }

    /// Session page: the tickets, pull requests and links attached to the
    /// session. Shown when it has any, or when this connection may attach.
    pub(in crate::ui) fn render_references_card(
        &self,
        s: &Session,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let attach = self.view.may_call(methods::SESSIONS_ATTACH_REFERENCE);
        let detach = self.view.may_call(methods::SESSIONS_DETACH_REFERENCE);
        if s.references.is_empty() && !attach {
            return None;
        }
        let p = self.palette();
        let connected = self.view.shell.connected;
        let busy = self.view.loading("reference-attach");
        let error = ["reference-attach", "reference-detach"]
            .into_iter()
            .find_map(|key| self.view.status(key)?.error.map(str::to_owned));
        let rows =
            s.references.iter().enumerate().map(|(ix, reference)| {
                let open = reference.url.clone();
                let remove = reference.clone();
                div()
                    .debug_selector(move || format!("reference-{ix}"))
                    .min_h(px(40.))
                    .py_1()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(chrome::scale::META))
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(88.))
                            .text_color(rgb(p.muted))
                            .child(reference.kind.label()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(220.))
                            .truncate()
                            .text_size(px(chrome::scale::BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .child(reference.short()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(p.muted))
                            .child(match (&reference.title, reference.by_agent) {
                                (Some(title), true) => format!("{title} · added by the agent"),
                                (Some(title), false) => title.clone(),
                                (None, true) => "added by the agent".to_owned(),
                                (None, false) => String::new(),
                            }),
                    )
                    .when_some(open, |d, url| {
                        d.child(
                            self.quiet_button(
                                SharedString::from(format!("reference-open-{ix}")),
                                "Open",
                                IconName::ExternalLink,
                                true,
                            )
                            .debug_selector(move || format!("reference-open-{ix}"))
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .when(detach, |d| {
                        let enabled = connected;
                        d.child(
                            self.quiet_button(
                                SharedString::from(format!("reference-remove-{ix}")),
                                "Remove",
                                IconName::Close,
                                enabled,
                            )
                            .debug_selector(move || format!("reference-remove-{ix}"))
                            .when(enabled, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.detach_reference(&remove, cx)
                                }))
                            }),
                        )
                    })
            });
        let empty = s.references.is_empty();
        Some(
            chrome::card(p)
                .debug_selector(|| "references-card".into())
                .px_4()
                .pt_4()
                .pb_1()
                .flex()
                .flex_col()
                .child(div().pb_3().child(features::card_heading(
                    "Tickets & links",
                    Some(
                        "What this session is about. Its agent can attach these too, and search finds the session by them.",
                    ),
                    p,
                )))
                .when(empty, |d| {
                    d.child(
                        div()
                            .pb_3()
                            .text_size(px(chrome::scale::META))
                            .text_color(rgb(p.muted))
                            .child("Nothing attached yet."),
                    )
                })
                .children(rows)
                .when(attach, |d| {
                    let enabled = connected && !busy;
                    d.child(
                        div()
                            .py_3()
                            .border_t_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.session_refs.input)),
                            )
                            .child(
                                self.button("reference-attach", "Attach", enabled)
                                    .debug_selector(|| "reference-attach".into())
                                    .when(enabled, |d| {
                                        d.on_click(cx.listener(|this, _, window, cx| {
                                            this.attach_typed_reference(window, cx)
                                        }))
                                    }),
                            ),
                    )
                })
                .when_some(error, |d, error| {
                    d.child(
                        div()
                            .pb_3()
                            .child(chrome::notice_line(error, chrome::Tone::Error, p)),
                    )
                }),
        )
    }
}

/// A ticket or pull request picked into a draft (the `#` menu, Send to
/// agent), as the session's reference once the message is sent.
pub(in crate::ui) fn attach_choice(choice: &wks_native::workspace::references::Choice) -> Attach {
    use wks_native::workspace::references::ChoiceKind;
    let url = Some(choice.url.trim().to_owned()).filter(|u| !u.is_empty());
    let kind = match choice.kind {
        ChoiceKind::Ticket => Kind::Ticket,
        ChoiceKind::PullRequest => Kind::PullRequest,
    };
    Attach {
        kind: Some(kind),
        // A pull request's `#12` says nothing outside its repository: the
        // hub names it `owner/repo#12` from the URL.
        key: match (kind, &url) {
            (Kind::PullRequest, Some(_)) => None,
            _ => Some(choice.label.clone()),
        },
        url,
        title: Some(choice.title.clone()).filter(|t| !t.trim().is_empty()),
    }
}

/// The title bar's chip for what a session is about: its first ticket (or
/// other reference) and how many more. `None` when nothing is attached.
pub(in crate::ui) fn chip_text(references: &[SessionReference]) -> Option<String> {
    let first = references
        .iter()
        .find(|r| r.kind == Kind::Ticket)
        .or_else(|| references.iter().find(|r| r.kind != Kind::PullRequest))?;
    let more = references
        .iter()
        .filter(|r| r.kind != Kind::PullRequest)
        .count()
        - 1;
    Some(match more {
        0 => first.short(),
        n => format!("{} +{n}", first.short()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_chip_names_the_first_ticket_and_counts_the_rest() {
        let refs = SessionReference::parse_list(&json!([
            {"kind":"pullRequest","key":"o/r#9"},
            {"kind":"link","key":"https://docs.example.com/a"},
            {"kind":"ticket","key":"PROJ-7"},
        ]));
        assert_eq!(chip_text(&refs).as_deref(), Some("PROJ-7 +1"));
        // A linked pull request has its own chip.
        assert_eq!(chip_text(&refs[..1]), None);
        assert_eq!(chip_text(&[]), None);
        assert_eq!(chip_text(&refs[1..2]).as_deref(), Some("docs.example.com"));
    }
}
