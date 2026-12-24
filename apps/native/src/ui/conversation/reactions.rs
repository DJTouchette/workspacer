//! Reactions on messages: the assistant's beside your message, yours beside
//! the assistant's with a small picker to leave, change or take one back.
use super::*;
use gpui_component::{Icon, IconName, tooltip::Tooltip};
use wks_native::{
    conversation::{
        reactions::{REACTIONS, Reactor, reaction_name},
        transcript::Row,
    },
    kernel::methods,
};

/// As tall as the copy button beside it, so a reaction moves nothing.
const CHIP: f32 = 22.;

/// Linux takes ❤️ and 😄 from the first text font that has them, in plain ink,
/// unless the emoji font is named. macOS and Windows choose colour themselves.
fn emoji<E: Styled>(element: E) -> E {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        element
    } else {
        element.font_family("Noto Color Emoji")
    }
}

impl Workspace {
    /// Whether you can react to the message of `row`: the assistant's own
    /// words, finished, in its chat on this hub.
    fn can_react(&self, row: &Row) -> bool {
        !row.message_id.is_empty()
            && row.role == "Assistant"
            && row.tool.is_none()
            && self.view.shell.connected
            && self.view.sessions.child.is_none()
            && self.view.may_call(methods::SESSIONS_REACT)
            && self
                .selected_session()
                .is_some_and(|s| s.lookout && !s.read_only_here())
            && !(self.turn_under_way().1
                && self
                    .view
                    .conversation
                    .transcript
                    .rows
                    .back()
                    .is_some_and(|last| last.key == row.key))
    }

    /// What the metadata line under `row` shows of its reactions.
    pub(in crate::ui) fn render_reactions(
        &self,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if row.role == "You" {
            let emoji = row.reaction(Reactor::Agent)?.to_owned();
            let tip = format!(
                "{} reacted: {}",
                self.assistant_name(),
                reaction_name(&emoji)
            );
            return Some(
                self.reaction_chip(format!("reacted-{}", row.key), emoji)
                    .debug_selector(|| "agent-reaction".into())
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .into_any_element(),
            );
        }
        let mine = row.reaction(Reactor::User).map(str::to_owned);
        if !self.can_react(row) {
            return mine.map(|emoji| {
                self.reaction_chip(format!("reacted-{}", row.key), emoji)
                    .into_any_element()
            });
        }
        if self.chat.reacting.as_deref() == Some(&row.message_id) {
            return Some(
                self.render_reaction_picker(row, mine, cx)
                    .into_any_element(),
            );
        }
        let message = row.message_id.clone();
        let open = cx.listener(move |this, _, _, cx| {
            this.chat.reacting = Some(message.clone());
            cx.notify();
        });
        Some(match mine {
            Some(emoji) => {
                let tip = format!(
                    "You reacted: {}. Change or take back",
                    reaction_name(&emoji)
                );
                self.reaction_chip(format!("react-{}", row.key), emoji)
                    .debug_selector(|| "your-reaction".into())
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(self.palette().selected)))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(open)
                    .into_any_element()
            }
            None => self
                .icon_button(
                    SharedString::from(format!("react-{}", row.key)),
                    "React",
                    Icon::empty().path("lucide/smile-plus.svg"),
                    true,
                )
                .debug_selector(|| "react".into())
                .size(px(CHIP))
                .opacity(0.)
                .group_hover("message", |style| style.opacity(1.))
                .on_click(open)
                .into_any_element(),
        })
    }

    fn reaction_chip(&self, id: String, emoji: String) -> Stateful<Div> {
        let p = self.palette();
        div()
            .id(SharedString::from(id))
            .h(px(CHIP))
            .px(px(7.))
            .flex()
            .items_center()
            .flex_shrink_0()
            .rounded_full()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .text_size(px(scale::META))
            .map(self::emoji)
            .child(emoji)
    }

    /// The six reactions in place of the button; yours is marked, and picking
    /// it again takes it back.
    fn render_reaction_picker(
        &self,
        row: &Row,
        mine: Option<String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let choices = REACTIONS.iter().enumerate().map(|(n, emoji)| {
            let chosen = mine.as_deref() == Some(*emoji);
            let name = reaction_name(emoji);
            let tip = match chosen {
                true => format!("Take back {name}"),
                false => format!("React: {name}"),
            };
            let message = row.message_id.clone();
            div()
                .id(SharedString::from(format!("react-{}-{n}", row.key)))
                .debug_selector(move || format!("react-{n}"))
                .size(px(CHIP))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .text_size(px(scale::BODY))
                .map(self::emoji)
                .when(chosen, |d| d.bg(rgb(p.selected)))
                .hover(|s| s.bg(rgb(p.border)))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chat.reacting = None;
                    let emoji = (!chosen).then(|| (*emoji).to_owned());
                    let message = message.clone();
                    this.act(Action::React { message, emoji }, cx);
                    cx.notify();
                }))
                .child(*emoji)
        });
        div()
            .debug_selector(|| "reaction-picker".into())
            .flex()
            .items_center()
            .gap(px(2.))
            .children(choices)
            .child(
                self.icon_button(
                    SharedString::from(format!("react-close-{}", row.key)),
                    "Close",
                    IconName::Close,
                    true,
                )
                .size(px(CHIP))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.chat.reacting = None;
                    cx.notify();
                })),
            )
    }
}
