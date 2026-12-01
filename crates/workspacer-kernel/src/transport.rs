//! [`Transport`]: how the engine drives a Provider CLI.

wire_enum! {
    /// How the Session Engine drives a Provider CLI. Mirrors claudemon's
    /// `session::state::Transport` (`rename_all = "snake_case"`, default
    /// `Pty`), plus a fallback so a newer engine's transport still parses.
    pub enum Transport {
        /// A real terminal the engine owns: it can be streamed and typed into.
        /// The default: older rows omit the field and were all PTY.
        Pty => "pty",
        /// Headless structured stdout (Claude stream-json and the managed
        /// adapters). No PTY exists, so there is no terminal view.
        Stream => "stream",
        ;
        /// A transport this build does not know, kept verbatim.
        Unknown(String),
    }
}

impl Default for Transport {
    /// [`Transport::Pty`], matching the engine's `#[serde(default)]`.
    fn default() -> Self {
        Transport::Pty
    }
}

impl Transport {
    /// True for [`Transport::Pty`]: there is a terminal to attach to.
    pub fn is_pty(&self) -> bool {
        matches!(self, Transport::Pty)
    }

    /// True for [`Transport::Stream`]: headless, transcript only.
    pub fn is_stream(&self) -> bool {
        matches!(self, Transport::Stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_values_round_trip() {
        for (transport, wire) in [(Transport::Pty, "pty"), (Transport::Stream, "stream")] {
            assert_eq!(transport.as_str(), wire);
            let json = serde_json::to_value(&transport).unwrap();
            assert_eq!(json, serde_json::json!(wire));
            assert_eq!(
                serde_json::from_value::<Transport>(json).unwrap(),
                transport
            );
        }
        assert_eq!(Transport::ALL, &[Transport::Pty, Transport::Stream]);
    }

    #[test]
    fn unknown_round_trips_and_default_is_pty() {
        let rpc: Transport = serde_json::from_str(r#""rpc""#).unwrap();
        assert_eq!(rpc, Transport::Unknown("rpc".into()));
        assert_eq!(serde_json::to_string(&rpc).unwrap(), r#""rpc""#);
        assert!(!rpc.is_pty() && !rpc.is_stream());
        assert_eq!(Transport::default(), Transport::Pty);

        #[derive(serde::Deserialize)]
        struct Row {
            #[serde(default)]
            transport: Transport,
        }
        let row: Row = serde_json::from_str("{}").unwrap();
        assert!(row.transport.is_pty());
    }
}
