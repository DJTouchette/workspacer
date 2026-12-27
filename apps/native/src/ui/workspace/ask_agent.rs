//! "Ask the agent…": a prepared message (`wks_native::workspace::asks`) sent
//! to the selected session as if the user had typed it, so it resumes a
//! paused one and is refused the same way.
use super::*;

impl Workspace {
    /// The selected session could be asked about the folder `cwd`: it works
    /// there, and a message can reach it.
    pub(in crate::ui) fn can_ask_agent(&self, cwd: &str) -> bool {
        self.view.shell.connected
            && !self.demo
            && self.selected_session().is_some_and(|s| {
                s.cwd.as_str() == cwd
                    && s.read_only_notice().is_none()
                    && !self.nothing_to_resume(s)
                    && (!s.stopped() || self.resumable(s))
            })
    }

    /// Send `text` to the selected session's agent and show the
    /// conversation. While it works the message waits for its turn to end. A
    /// message the user has begun is theirs: the text is added to it, to send
    /// when they are ready.
    pub(in crate::ui) fn ask_agent(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.view.sessions.selected.clone() else {
            return;
        };
        let draft = self.composer.read(cx).value().to_string();
        let begun = !self.attachment_text(id.as_str(), &draft).trim().is_empty();
        self.prefill(text, window, cx);
        if !begun {
            let kind = match self.composer_busy() {
                true => Submit::Queue,
                false => Submit::Send,
            };
            self.submit(kind, window, cx);
        }
    }
}
