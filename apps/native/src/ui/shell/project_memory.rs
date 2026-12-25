//! Settings → "Saved notes": what agents saved about each project
//! (`memory.list`). Agents write them; here the user reads them and deletes
//! one (a second click confirms).
use super::*;
use wks_native::kernel::methods;
use wks_native::requests::WorkspaceRequest;
use wks_native::workspace::project_memory::{Note, ProjectNotes};

impl Workspace {
    /// Whether this connection may read the notes at all.
    pub(in crate::ui) fn notes_readable(&self) -> bool {
        self.view.shell.connected && self.view.may_call(methods::MEMORY_LIST)
    }

    fn notes_writable(&self) -> bool {
        self.notes_readable()
            && self.view.may_call(methods::MEMORY_FORGET)
            && !self.view.workspace.note_forget.is_loading()
    }

    /// The first click arms the delete; the second sends it.
    fn forget_note(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.extras.note_confirm_forget.as_deref() == Some(id) {
            self.extras.note_confirm_forget = None;
            self.request(WorkspaceRequest::ForgetNote { id: id.to_owned() }, cx);
        } else {
            self.extras.note_confirm_forget = Some(id.to_owned());
        }
        cx.notify();
    }

    pub(in crate::ui) fn render_project_notes(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let slots = &self.view.workspace;
        let failure = slots
            .note_forget
            .failure()
            .or_else(|| slots.project_memory.failure())
            .map(str::to_owned);
        let list = div()
            .flex()
            .flex_col()
            .gap_2()
            .debug_selector(|| "notes-list".into());
        let Some(memory) = slots.memory() else {
            let (text, tone) = match (failure, self.notes_readable()) {
                (Some(error), _) => (error, chrome::Tone::Error),
                (None, false) => (
                    "Connect to a hub to see its notes.".to_owned(),
                    chrome::Tone::Info,
                ),
                (None, true) => ("Loading notes…".to_owned(), chrome::Tone::Loading),
            };
            return list.child(chrome::notice_line(text, tone, p));
        };
        let list =
            list.children(failure.map(|error| chrome::notice_line(error, chrome::Tone::Error, p)));
        if memory.projects.is_empty() {
            return list.child(
                div()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .debug_selector(|| "notes-empty".into())
                    .child("No notes yet."),
            );
        }
        list.children(
            memory
                .projects
                .iter()
                .enumerate()
                .map(|(ix, project)| self.render_notes_of(ix, project, cx)),
        )
    }

    /// One project: its name and how many notes it has, and the notes once it
    /// is clicked.
    fn render_notes_of(&self, ix: usize, project: &ProjectNotes, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let open = self.extras.notes_open.as_ref() == Some(&project.project);
        let folder = project.project.clone();
        let count = project.notes.len();
        let head = chrome::interactive_control(
            div().id(SharedString::from(format!("notes-project-{ix}"))),
            p,
            true,
        )
        .debug_selector(move || format!("notes-project-{ix}"))
        .rounded(px(p.control_radius))
        // Its hover sits outside the card's text edge.
        .mx_neg_2()
        .px_2()
        .py_1()
        .flex()
        .items_center()
        .gap_2()
        .child(
            Icon::new(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(px(icon_size::SM))
            .text_color(rgb(p.muted)),
        )
        .child(
            div()
                .text_size(px(scale::BODY))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.text))
                .child(self.project_name(&project.project)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(project.project.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(match count {
                    1 => "1 note".to_owned(),
                    _ => format!("{count} notes"),
                }),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            this.extras.note_confirm_forget = None;
            this.extras.notes_open = match this.extras.notes_open.as_ref() == Some(&folder) {
                true => None,
                false => Some(folder.clone()),
            };
            cx.notify();
        }));
        let group = div().flex().flex_col().gap_1().child(head);
        if !open {
            return group;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let writable = self.notes_writable();
        group.children(
            project
                .notes
                .iter()
                .enumerate()
                .map(|(ix, note)| self.render_note(ix, note, now, writable, cx)),
        )
    }

    fn render_note(
        &self,
        ix: usize,
        note: &Note,
        now: i64,
        writable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let confirming = self.extras.note_confirm_forget.as_deref() == Some(&note.id);
        let id = note.id.clone();
        let remove = if confirming {
            self.danger_button(format!("note-forget-{ix}"), "Delete note", writable)
        } else {
            self.button(format!("note-forget-{ix}"), "Delete", writable)
        }
        .debug_selector(move || format!("note-forget-{ix}"))
        .when(writable, |d| {
            d.on_click(cx.listener(move |this, _, _, cx| this.forget_note(&id, cx)))
        });
        div()
            .flex()
            .items_start()
            .gap_3()
            .pl_6()
            .py_1()
            .debug_selector(move || format!("note-row-{ix}"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(note.key.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.prose))
                            .child(note.text.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(note.written(now)),
                    ),
            )
            .child(remove)
    }
}
