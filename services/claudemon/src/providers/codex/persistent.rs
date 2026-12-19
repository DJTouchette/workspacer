//! Codex Persistent mode: the `/persistent` composer command.
//!
//! Persistent mode is not a flag of its own on the wire. It is the
//! reasoning-effort value `persistent` (codex `ReasoningEffort::Persistent`),
//! offered only by models whose catalog row lists it. With it in force, codex
//! adds its `<persistent_mode>` instructions to each turn: after answering,
//! the model keeps working toward the goal — verifying, following up, and
//! resting between checks with its interruptible `sleep` tool — inside the
//! same turn, until the outcome is established or it needs the user. It does
//! not widen the sandbox or approval policy.
//!
//! codex's own TUI toggles it with `/persistent` (and `/goal` turns it on
//! where available); turning it off restores the effort that was in force
//! before. The app-server has no text slash commands, so the driver
//! intercepts `/persistent` here and sends the switch as an ordinary
//! `thread/settings/update` effort change.

/// The effort value that turns Persistent mode on.
pub(crate) const PERSISTENT_EFFORT: &str = "persistent";

/// The command as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Command {
    /// `/persistent` alone: turn it on, or off when it is on.
    Toggle,
    /// `/persistent <prompt>`: turn it on (if off), then send the prompt.
    EnableThen(String),
}

/// `Some` when `text` is the `/persistent` command (case-sensitive, like
/// codex's own; `/persistentx` is not it).
pub(super) fn parse(text: &str) -> Option<Command> {
    let trimmed = text.trim_start();
    let rest = trimmed.strip_prefix("/persistent")?;
    if rest.is_empty() {
        return Some(Command::Toggle);
    }
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let prompt = rest.trim();
    Some(if prompt.is_empty() {
        Command::Toggle
    } else {
        Command::EnableThen(prompt.to_string())
    })
}

/// The driver's memory of the effort to restore when Persistent mode is
/// turned off.
#[derive(Debug, Default)]
pub(super) struct Toggle {
    before: Option<String>,
}

/// What a `/persistent` resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Outcome {
    /// The effort to switch to, when a switch is needed.
    pub effort: Option<String>,
    /// The notice for the conversation.
    pub notice: String,
}

impl Toggle {
    /// Seed with the launch effort, so turning off can restore it even when
    /// Persistent was on from the start of this driver life.
    pub(super) fn new(launch_effort: Option<&str>) -> Self {
        Self {
            before: launch_effort
                .filter(|e| !e.is_empty() && *e != PERSISTENT_EFFORT)
                .map(str::to_owned),
        }
    }

    /// Note the effort now in force (confirmed by codex or requested by a
    /// client), so the latest non-persistent level is the one restored.
    pub(super) fn observe(&mut self, effort: Option<&str>) {
        if let Some(e) = effort.filter(|e| !e.is_empty() && *e != PERSISTENT_EFFORT) {
            self.before = Some(e.to_owned());
        }
    }

    /// Resolve `command` against the effort now in force. Turning off falls
    /// back to `medium` (codex's usual default) when no earlier level is
    /// known: a live thread cannot be switched back to "unset".
    pub(super) fn resolve(&mut self, command: &Command, current: Option<&str>) -> Outcome {
        self.observe(current);
        let active = current == Some(PERSISTENT_EFFORT);
        match (command, active) {
            (Command::EnableThen(_), true) => Outcome {
                effort: None,
                notice: "Persistent mode is already on.".into(),
            },
            (_, false) => Outcome {
                effort: Some(PERSISTENT_EFFORT.into()),
                notice: "∞ Persistent mode on: Codex keeps working toward your goal, \
                         checking and resting between steps, without waiting for another \
                         prompt. It can use substantially more tokens. Send /persistent \
                         again to turn it off."
                    .into(),
            },
            (Command::Toggle, true) => {
                let effort = self.before.clone().unwrap_or_else(|| "medium".into());
                Outcome {
                    notice: format!("Persistent mode off: reasoning effort back to {effort}."),
                    effort: Some(effort),
                }
            }
        }
    }
}

/// The composer-menu entry for the command.
pub(super) fn slash_command() -> crate::session::slash_commands::SlashCommand {
    crate::session::slash_commands::SlashCommand {
        name: "persistent".into(),
        insert: "/persistent".into(),
        kind: "command".into(),
        description: Some(
            "Toggle Persistent mode: keep working toward the goal without waiting for prompts \
             (models that offer it)"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_command_and_only_the_command() {
        assert_eq!(parse("/persistent"), Some(Command::Toggle));
        assert_eq!(parse("  /persistent  \n"), Some(Command::Toggle));
        assert_eq!(
            parse("/persistent migrate the app to Swift"),
            Some(Command::EnableThen("migrate the app to Swift".into()))
        );
        assert_eq!(parse("/persistentx"), None);
        assert_eq!(parse("please /persistent"), None);
        assert_eq!(parse("/goal finish it"), None);
    }

    #[test]
    fn toggles_on_and_restores_the_previous_effort() {
        let mut t = Toggle::new(Some("high"));
        let on = t.resolve(&Command::Toggle, Some("xhigh"));
        assert_eq!(on.effort.as_deref(), Some(PERSISTENT_EFFORT));
        let off = t.resolve(&Command::Toggle, Some(PERSISTENT_EFFORT));
        assert_eq!(off.effort.as_deref(), Some("xhigh"));
    }

    #[test]
    fn off_falls_back_to_the_launch_effort_then_medium() {
        let mut t = Toggle::new(Some("low"));
        let off = t.resolve(&Command::Toggle, Some(PERSISTENT_EFFORT));
        assert_eq!(off.effort.as_deref(), Some("low"));
        let mut t = Toggle::new(Some(PERSISTENT_EFFORT));
        let off = t.resolve(&Command::Toggle, Some(PERSISTENT_EFFORT));
        assert_eq!(off.effort.as_deref(), Some("medium"));
    }

    #[test]
    fn a_prompt_only_ever_turns_it_on() {
        let mut t = Toggle::new(None);
        let cmd = Command::EnableThen("go".into());
        assert_eq!(
            t.resolve(&cmd, Some("high")).effort.as_deref(),
            Some(PERSISTENT_EFFORT)
        );
        assert_eq!(t.resolve(&cmd, Some(PERSISTENT_EFFORT)).effort, None);
    }
}
