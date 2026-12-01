//! Identity newtypes.
//!
//! Each id is a `#[serde(transparent)]` wrapper over `String`: it serializes
//! as the bare string, so switching a field from `String` to an id type never
//! changes the wire. The point is the type, not validation. An id is whatever
//! the owning side minted, including the empty string an old peer may send.
//!
//! There is deliberately no `Deref<Target = str>`: reach the text with
//! [`SessionId::as_str`] (or `AsRef`/`Borrow`), so a conversion is visible.

use std::borrow::Borrow;
use std::fmt;

use serde::{Deserialize, Serialize};

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(
            Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wraps an id the owning side minted.
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// The id as text.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// True for the empty id an old or partial row can carry.
            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }

            /// Unwraps the id into its text.
            pub fn into_string(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(id: String) -> Self {
                Self(id)
            }
        }

        impl From<&str> for $name {
            fn from(id: &str) -> Self {
                Self(id.to_owned())
            }
        }

        impl From<&String> for $name {
            fn from(id: &String) -> Self {
                Self(id.clone())
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        // Sound with the derived `Hash`/`Eq`/`Ord`: a one-field struct hashes
        // and compares exactly as its `String`, which matches `str`.
        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                &self.0 == other
            }
        }

        impl PartialEq<$name> for str {
            fn eq(&self, other: &$name) -> bool {
                self == other.0
            }
        }

        impl PartialEq<$name> for &str {
            fn eq(&self, other: &$name) -> bool {
                *self == other.0
            }
        }

        impl PartialEq<$name> for String {
            fn eq(&self, other: &$name) -> bool {
                *self == other.0
            }
        }
    };
}

string_id! {
    /// Identifies a Session: one conversation run by one Provider CLI. The
    /// engine mints it (for Claude, the CLI's own session UUID).
    SessionId
}

string_id! {
    /// Identifies a provider-native Subagent *within* a Session (a Claude
    /// Task, a Codex collab agent). Never a session id: a Hub child session
    /// is a [`SessionId`] with a parent.
    AgentId
}

string_id! {
    /// Identifies a Pending request (an Approval, a Question or an
    /// Elicitation) that blocks a Session on a person.
    PendingRequestId
}

string_id! {
    /// Identifies a Job: a scheduled spec on the Hub.
    JobId
}

string_id! {
    /// Names a Host: `local`, a Peer hub or a Node.
    HostName
}

string_id! {
    /// Identifies a Profile: a local login identity (config dir) for a
    /// Provider.
    ProfileId
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use super::*;

    #[test]
    fn serializes_as_the_bare_string() {
        let id = SessionId::new("abc-123");
        assert_eq!(serde_json::to_string(&id).unwrap(), r#""abc-123""#);
        let back: SessionId = serde_json::from_str(r#""abc-123""#).unwrap();
        assert_eq!(back, id);
    }

    #[test]
    fn transparent_inside_a_struct() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Row {
            session_id: SessionId,
            #[serde(default)]
            host: Option<HostName>,
        }
        let row: Row = serde_json::from_str(r#"{"session_id":"s1"}"#).unwrap();
        assert_eq!(row.session_id, "s1");
        assert_eq!(row.host, None);
        assert_eq!(
            serde_json::to_value(&row).unwrap(),
            serde_json::json!({"session_id": "s1", "host": null})
        );
    }

    #[test]
    fn empty_ids_parse() {
        let id: AgentId = serde_json::from_str(r#""""#).unwrap();
        assert!(id.is_empty());
        assert_eq!(id, AgentId::default());
    }

    #[test]
    fn conversions_and_comparisons() {
        let id = JobId::from("job-1");
        assert_eq!(id.as_str(), "job-1");
        assert_eq!(id.to_string(), "job-1");
        assert_eq!(id, "job-1");
        assert_eq!("job-1", id);
        assert_eq!(id, String::from("job-1"));
        assert_eq!(String::from(id.clone()), "job-1");
        assert_eq!(id.clone().into_string(), "job-1");
        assert_eq!(ProfileId::from(&String::from("p")), ProfileId::new("p"));
        let as_ref: &str = id.as_ref();
        assert_eq!(as_ref, "job-1");
    }

    #[test]
    fn maps_keyed_by_id_look_up_by_str() {
        let mut hash = HashMap::new();
        hash.insert(SessionId::new("a"), 1);
        assert_eq!(hash.get("a"), Some(&1));
        let mut tree = BTreeMap::new();
        tree.insert(PendingRequestId::new("b"), 2);
        assert_eq!(tree.get("b"), Some(&2));
    }
}
