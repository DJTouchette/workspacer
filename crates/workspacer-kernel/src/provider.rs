//! [`Provider`]: the agent family a Session runs on.

wire_enum! {
    /// The agent family a Session runs on. The wire form is the lowercase id
    /// the engine dispatches on (`claudemon` `daemon/spawn.rs`) and the Hub
    /// stamps on every snapshot (`provider`).
    ///
    /// An id this build does not know (a newer engine's provider) parses as
    /// [`Provider::Unknown`] and serializes back unchanged.
    pub enum Provider {
        /// Claude Code. The default: an absent `provider` means Claude.
        Claude => "claude",
        /// OpenAI Codex.
        Codex => "codex",
        /// GitHub Copilot CLI.
        Copilot => "copilot",
        /// Google Antigravity.
        Antigravity => "antigravity",
        /// Pi coding agent.
        Pi => "pi",
        /// OpenCode.
        OpenCode => "opencode",
        /// Any agent that speaks the Agent Client Protocol, configured by the
        /// user under `acp.agents`. Which one rides beside the provider as
        /// its agent id (`acpAgent` on the hub, `acp_agent` in the engine,
        /// `settings.acpAgent` in launch metadata), never in this string.
        Acp => "acp",
        ;
        /// A provider id this build does not know, kept verbatim.
        Unknown(String),
    }
}

impl Default for Provider {
    /// Claude, matching the engine's `default_provider`: older rows omit the
    /// field, and the un-managed PTY path is Claude.
    fn default() -> Self {
        Provider::Claude
    }
}

impl Provider {
    /// The name shown to people ("Claude", "OpenCode"). For an unknown
    /// provider, its raw id.
    pub fn label(&self) -> &str {
        match self {
            Provider::Claude => "Claude",
            Provider::Codex => "Codex",
            Provider::Copilot => "Copilot",
            Provider::Antigravity => "Antigravity",
            Provider::Pi => "Pi",
            Provider::OpenCode => "OpenCode",
            Provider::Acp => "ACP agent",
            Provider::Unknown(id) => id,
        }
    }

    /// True for Claude.
    pub fn is_claude(&self) -> bool {
        matches!(self, Provider::Claude)
    }

    /// The hub can resume a stopped session of this provider: the built-ins
    /// it launches, and ACP agents (it relaunches the recorded agent).
    pub fn resumable(&self) -> bool {
        matches!(
            self,
            Provider::Claude
                | Provider::Codex
                | Provider::Copilot
                | Provider::Antigravity
                | Provider::Acp
        )
    }

    /// What the empty chat of a stopped session says. Claude and Codex keep
    /// files that earlier chats are imported from (`None`); of the others
    /// nothing tells a session in which nothing was said from one that ran
    /// before chats were saved, so it is true of both. An agent behind ACP can
    /// recite its conversation when it is resumed, and an empty chat takes it.
    /// `/m-next` has the same words (`js/store.js`, `emptyChat`).
    pub fn empty_chat(&self) -> Option<&'static str> {
        match self {
            Provider::Copilot | Provider::Pi | Provider::OpenCode => Some(
                "This chat is empty, or from before Workspacer saved chats of this agent.",
            ),
            Provider::Antigravity | Provider::Acp => Some(
                "This chat is empty, or from before Workspacer saved chats of this agent. Resuming it may bring it back.",
            ),
            Provider::Claude | Provider::Codex | Provider::Unknown(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_wire_values_round_trip() {
        let expected = [
            (Provider::Claude, "claude"),
            (Provider::Codex, "codex"),
            (Provider::Copilot, "copilot"),
            (Provider::Antigravity, "antigravity"),
            (Provider::Pi, "pi"),
            (Provider::OpenCode, "opencode"),
            (Provider::Acp, "acp"),
        ];
        assert_eq!(Provider::ALL.len(), expected.len());
        for (provider, wire) in expected {
            assert_eq!(provider.as_str(), wire);
            assert_eq!(provider.to_string(), wire);
            assert_eq!(wire.parse::<Provider>().unwrap(), provider);
            let json = serde_json::to_string(&provider).unwrap();
            assert_eq!(json, format!("\"{wire}\""));
            assert_eq!(serde_json::from_str::<Provider>(&json).unwrap(), provider);
            assert!(provider.is_known());
        }
    }

    #[test]
    fn unknown_values_round_trip_verbatim() {
        for wire in ["gemini", "Claude", "", " codex"] {
            let parsed: Provider = serde_json::from_value(serde_json::json!(wire)).unwrap();
            assert_eq!(parsed, Provider::Unknown(wire.to_owned()));
            assert!(!parsed.is_known());
            assert_eq!(parsed.label(), wire);
            assert_eq!(
                serde_json::to_value(&parsed).unwrap(),
                serde_json::json!(wire)
            );
        }
    }

    #[test]
    fn labels_and_defaults() {
        assert_eq!(Provider::default(), Provider::Claude);
        assert_eq!(Provider::OpenCode.label(), "OpenCode");
        assert_eq!(Provider::Pi.label(), "Pi");
        assert_eq!(Provider::Acp.label(), "ACP agent");
        assert_eq!(
            Provider::from("acp:gemini"),
            Provider::Unknown("acp:gemini".into())
        );
        assert_eq!(Provider::from(String::from("codex")), Provider::Codex);
        assert_eq!(String::from(Provider::Unknown("x".into())), "x");
        assert_eq!(Provider::Codex, "codex");
        assert!(Provider::Claude.is_claude());
    }

    #[test]
    fn an_empty_chat_says_why_only_where_no_file_has_it() {
        let words = |provider: Provider| provider.empty_chat();
        let old = words(Provider::Copilot).unwrap();
        assert_eq!(words(Provider::Pi), Some(old));
        assert_eq!(words(Provider::OpenCode), Some(old));
        for provider in [Provider::Antigravity, Provider::Acp] {
            assert!(words(provider).unwrap().starts_with(old));
        }
        for provider in [Provider::Claude, Provider::Codex, "gemini".into()] {
            assert_eq!(words(provider), None);
        }
    }

    #[test]
    fn rejects_non_strings() {
        assert!(serde_json::from_str::<Provider>("3").is_err());
        assert!(serde_json::from_str::<Provider>("null").is_err());
    }
}
