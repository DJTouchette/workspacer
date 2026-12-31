//! How it went with the linked machines a search or History was asked of
//! (`machines` and `incomplete` in the answers of `sessions.search` and
//! `sessions.history`), and how the clients say it.

use serde::de::{Deserializer, IgnoredAny};
use serde::Deserialize;

/// What of an answer says how far it reaches.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Reach {
    machines: Vec<Machine>,
    incomplete: Option<Incomplete>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Machine {
    hub: String,
    state: String,
    incomplete: Option<IgnoredAny>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Incomplete {
    problem: Option<String>,
}

impl Reach {
    /// An older hub's answer says nothing of this.
    pub fn of<'de, D: Deserializer<'de>>(answer: D) -> Self {
        Self::deserialize(answer).unwrap_or_default()
    }

    /// There are linked machines the hub only named: ask again with `linked`.
    pub fn unasked(&self) -> bool {
        self.machines.iter().any(|m| m.state == "unasked")
    }

    /// The linked machines were asked too.
    pub fn asked(&self) -> bool {
        !self.machines.is_empty() && !self.unasked()
    }

    /// What the answer goes without, for the reader: machines that did not
    /// answer (they were not `done`: "searched") and chats still on their way
    /// into the search index. `None` when it is whole.
    pub fn missing(&self, done: &str) -> Option<String> {
        let away: Vec<String> = self
            .machines
            .iter()
            .filter_map(|machine| {
                let why = match machine.state.as_str() {
                    "ok" | "unasked" => return None,
                    "off" => "not connected",
                    "slow" => "did not answer in time",
                    "old" => "needs an update",
                    _ => "could not answer",
                };
                Some(format!("{} ({why})", machine.hub))
            })
            .collect();
        let mut lines = Vec::new();
        if !away.is_empty() {
            lines.push(format!("Not {done}: {}.", away.join(", ")));
        }
        let mut behind = Vec::new();
        match &self.incomplete {
            Some(Incomplete {
                problem: Some(problem),
            }) => lines.push(format!("Saved chats could not be searched: {problem}.")),
            Some(_) => behind.push("this machine"),
            None => {}
        }
        let late = self.machines.iter().filter(|m| m.incomplete.is_some());
        behind.extend(late.map(|machine| machine.hub.as_str()));
        if !behind.is_empty() {
            lines.push(format!(
                "Older chats on {} are still being prepared for search.",
                behind.join(", ")
            ));
        }
        (!lines.is_empty()).then(|| lines.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn what_is_missing_names_each_machine_and_why() {
        let reach = Reach::of(
            json!({"incomplete": {"chats": 3}, "results": [], "machines": [
                {"hub": "studio", "state": "ok"},
                {"hub": "attic", "state": "ok", "incomplete": {"chats": 1}},
                {"hub": "barn", "state": "off"},
                {"hub": "cellar", "state": "old", "error": "no provider"},
            ]}),
        );
        assert!(reach.asked() && !reach.unasked());
        assert_eq!(
            reach.missing("searched").as_deref(),
            Some(
                "Not searched: barn (not connected), cellar (needs an update). \
                 Older chats on this machine, attic are still being prepared for search."
            )
        );
        let named = Reach::of(json!({"machines": [{"hub": "studio", "state": "unasked"}]}));
        assert!(named.unasked() && !named.asked());
        assert_eq!(named.missing("searched"), None);
        for older in [json!({}), json!([]), json!({"machines": 3})] {
            assert_eq!(Reach::of(&older).missing("searched"), None);
        }
        let damaged = Reach::of(json!({"incomplete": {"problem": "it is damaged"}}));
        assert_eq!(
            damaged.missing("searched").unwrap(),
            "Saved chats could not be searched: it is damaged."
        );
    }
}
