//! Settings → "Skills": the user's own skills, which the hub keeps and
//! hands to every new session (`lookout.skills`). The assistant writes them;
//! here the user reads them and deletes one (a second click confirms).
use super::*;
use wks_native::fleet::skills::Skill;
use wks_native::kernel::methods;
use wks_native::requests::FleetRequest;

impl Workspace {
    /// The newest skill list the hub returned, from a read or a deletion.
    pub(in crate::ui) fn skill_rows(&self) -> Option<Vec<Skill>> {
        self.view.fleet.skill_rows().map(<[Skill]>::to_vec)
    }

    /// Whether this connection may list the user's skills at all.
    pub(in crate::ui) fn skills_readable(&self) -> bool {
        self.view.shell.connected && self.view.may_call(methods::LOOKOUT_SKILLS)
    }

    fn skills_writable(&self) -> bool {
        self.skills_readable()
            && self.view.may_call(methods::LOOKOUT_SKILL_REMOVE)
            && !self.view.fleet.skill_remove.is_loading()
    }

    /// The first click arms the delete; the second sends it.
    fn remove_skill(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.extras.skill_confirm_remove.as_deref() == Some(name) {
            self.extras.skill_confirm_remove = None;
            self.request(
                FleetRequest::SkillRemove {
                    name: name.to_owned(),
                },
                cx,
            );
        } else {
            self.extras.skill_confirm_remove = Some(name.to_owned());
        }
        cx.notify();
    }

    pub(in crate::ui) fn render_user_skills(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let assistant = self.assistant_name();
        let failure = self
            .view
            .fleet
            .skill_remove
            .failure()
            .or_else(|| self.view.fleet.skills.failure())
            .map(str::to_owned);
        let list = div()
            .flex()
            .flex_col()
            .gap_2()
            .debug_selector(|| "skills-list".into());
        let Some(rows) = self.skill_rows() else {
            let (text, tone) = match (&failure, self.skills_readable()) {
                (Some(error), _) => (error.clone(), chrome::Tone::Error),
                (None, false) => (
                    "Connect to a hub to see its skills.".to_owned(),
                    chrome::Tone::Info,
                ),
                (None, true) => ("Loading skills…".to_owned(), chrome::Tone::Loading),
            };
            return list.child(chrome::notice_line(text, tone, p));
        };
        let list = list.children(
            failure
                .clone()
                .map(|error| chrome::notice_line(error, chrome::Tone::Error, p)),
        );
        if rows.is_empty() {
            return list.child(
                div()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .debug_selector(|| "skills-empty".into())
                    .child(format!(
                        "No skills yet. Ask {assistant} to save one for a task you repeat."
                    )),
            );
        }
        let writable = self.skills_writable();
        list.children(rows.into_iter().enumerate().map(|(ix, skill)| {
            let confirming = self.extras.skill_confirm_remove.as_deref() == Some(&skill.name);
            let name = skill.name.clone();
            let remove = if confirming {
                self.danger_button(format!("skill-remove-{ix}"), "Delete skill", writable)
            } else {
                self.button(format!("skill-remove-{ix}"), "Delete", writable)
            }
            .debug_selector(move || format!("skill-remove-{ix}"))
            .when(writable, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| this.remove_skill(&name, cx)))
            });
            div()
                .flex()
                .items_start()
                .gap_3()
                .py_1()
                .debug_selector(move || format!("skill-row-{ix}"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(scale::BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.text))
                                .child(skill.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child(skill.description.clone()),
                        )
                        .children(skill.author(&assistant).map(|author| {
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(author)
                        })),
                )
                .child(remove)
        }))
    }
}
