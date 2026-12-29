//! Other sessions in the composer's `@` menu, and the line the agent gets of
//! each one a message names (see [`wks_native::workspace::session_mentions`]).
use super::*;
use wks_native::workspace::{
    references::ChoiceKind,
    session_mentions::{self, Offer},
};

pub(in crate::ui) fn icon() -> Icon {
    Icon::new(IconName::Bot)
}

impl Workspace {
    /// The sessions the selected one's agent could read, matching `query`.
    pub(in crate::ui) fn session_offers(&self, query: &str) -> Vec<Offer> {
        let Some(current) = self
            .view
            .selected_id()
            .filter(|_| self.view.shell.connected)
        else {
            return Vec::new();
        };
        session_mentions::offers(
            &self.view.sessions.roster,
            current,
            query,
            |session| self.session_title(session),
            |host| self.host_reachable(host),
        )
    }

    /// What an offered session's row says after its title: its project, its
    /// machine when that is another, and whether it runs.
    pub(in crate::ui) fn session_offer_detail(&self, offer: &Offer) -> String {
        let session = self.view.sessions.roster.iter();
        let project = session
            .filter(|s| s.id.as_str() == offer.key)
            .map(|s| self.session_project_name(s))
            .next()
            .unwrap_or_default();
        let state = if offer.running { "Running" } else { "Stopped" };
        let host = offer.host.as_deref().unwrap_or_default();
        [project.as_str(), host, state]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// `draft` as `session`'s agent gets it: with a line for each session
    /// picked into it that it still names.
    pub(in crate::ui) fn with_session_notes(&self, session: &str, draft: &str) -> String {
        let refs = self.refs_in(session, draft);
        let notes = refs.iter().filter_map(|choice| match &choice.kind {
            ChoiceKind::Session { note, .. } => Some(note.as_str()),
            _ => None,
        });
        session_mentions::with_notes(draft, notes)
    }

    /// A sent message's sessions: the title each, and on hover the line the
    /// agent got.
    pub(in crate::ui) fn sent_sessions(&self, key: &str, sessions: &[(&str, &str)]) -> Div {
        let p = self.palette();
        div()
            .debug_selector(|| "message-sessions".into())
            .flex()
            .flex_wrap()
            .gap_1()
            .children(sessions.iter().enumerate().map(|(n, (title, note))| {
                let tip = SharedString::from((*note).to_owned());
                div()
                    .id(SharedString::from(format!("{key}-session-{n}")))
                    .h(px(control::HEIGHT_XS))
                    .max_w_full()
                    .min_w_0()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded(px(radius::BADGE))
                    .bg(chrome::tonal(p, alpha::SUBTLE))
                    .text_size(px(scale::META))
                    .text_color(rgb(p.prose))
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .child(
                        icon()
                            .size(px(icon_size::SM))
                            .flex_shrink_0()
                            .text_color(rgb(p.muted)),
                    )
                    .child(div().min_w_0().truncate().child((*title).to_owned()))
            }))
    }
}
