//! How it went with the linked machines a search or History was asked of
//! (`machines` and `incomplete` in the answers of `sessions.search` and
//! `sessions.history`), and how the clients say it.

use serde::de::Deserializer;
use serde::Deserialize;

use crate::search_text::TOO_SHORT;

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
    incomplete: Option<Incomplete>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Incomplete {
    /// Chats that are not in the search index yet...
    chats: u64,
    /// ...that are damaged where they are saved...
    damaged: u64,
    /// ...and that are not saved yet.
    importing: bool,
    /// None could be searched.
    problem: Option<String>,
    /// None was: nobody finds anything by so little.
    too_short: bool,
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
    /// answer (they were not `done`: "searched") or have an older search, and
    /// chats that are not in the search index or damaged. `None` when it is
    /// whole.
    pub fn missing(&self, done: &str) -> Option<String> {
        let mut lines = Vec::new();
        let asked = self.machines.iter().map(|m| &m.incomplete);
        if { asked.chain([&self.incomplete]) }
            .flatten()
            .any(|some| some.too_short)
        {
            lines.push(TOO_SHORT.to_owned());
        }
        let away = self.machines.iter().filter_map(|machine| {
            let why = match machine.state.as_str() {
                "ok" | "partly" | "unasked" => return None,
                "off" => "not connected",
                "slow" => "did not answer in time",
                "old" => "needs an update",
                "unlinked" => "no longer linked",
                _ => "could not answer",
            };
            Some(format!("{} ({why})", machine.hub))
        });
        if let Some(away) = listed(away) {
            lines.push(format!("Not {done}: {away}."));
        }
        let older = self.machines.iter().filter(|m| m.state == "partly");
        if let Some(older) = listed(older.map(|m| format!("{} (older version)", m.hub))) {
            lines.push(format!("Only partly {done}: {older}."));
        }
        let here = self.incomplete.iter().map(|some| ("this machine", some));
        let linked =
            { self.machines.iter() }.filter_map(|m| Some((m.hub.as_str(), m.incomplete.as_ref()?)));
        let chats: Vec<_> = here.chain(linked).collect();
        for (machine, some) in &chats {
            if let Some(problem) = &some.problem {
                lines.push(format!(
                    "Saved chats on {machine} could not be searched: {problem}."
                ));
            }
        }
        let on = |is: fn(&Incomplete) -> bool| {
            let those = chats.iter().filter(|(_, some)| is(some));
            listed(those.map(|(machine, _)| (*machine).to_owned()))
        };
        if let Some(on) = on(|some| some.damaged > 0) {
            lines.push(format!(
                "Some chats on {on} are damaged and could not be searched whole."
            ));
        }
        if let Some(on) = on(|some| some.chats > 0 || some.importing) {
            lines.push(format!(
                "Some chats on {on} are still being prepared for search."
            ));
        }
        (!lines.is_empty()).then(|| lines.join(" "))
    }
}

fn listed(names: impl Iterator<Item = String>) -> Option<String> {
    let names: Vec<_> = names.collect();
    (!names.is_empty()).then(|| names.join(", "))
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
                {"hub": "loft", "state": "partly"},
                {"hub": "shed", "state": "ok", "incomplete": {"damaged": 2, "importing": true}},
                {"hub": "barn", "state": "off"},
                {"hub": "cellar", "state": "old", "error": "no provider"},
            ]}),
        );
        assert!(reach.asked() && !reach.unasked());
        assert_eq!(
            reach.missing("searched").as_deref(),
            Some(
                "Not searched: barn (not connected), cellar (needs an update). \
                 Only partly searched: loft (older version). \
                 Some chats on shed are damaged and could not be searched whole. \
                 Some chats on this machine, attic, shed are still being prepared for search."
            )
        );
        let named = Reach::of(json!({"machines": [{"hub": "studio", "state": "unasked"}]}));
        assert!(named.unasked() && !named.asked());
        assert_eq!(named.missing("searched"), None);
        for older in [json!({}), json!([]), json!({"machines": 3})] {
            assert_eq!(Reach::of(&older).missing("searched"), None);
        }
        let short = json!({"too_short": true});
        let short = Reach::of(json!({"incomplete": short, "machines": [
            {"hub": "studio", "state": "ok", "incomplete": short},
            {"hub": "barn", "state": "unlinked"}]}));
        assert_eq!(
            short.missing("searched").unwrap(),
            "Type at least two characters to search in chats. Not searched: barn (no longer linked)."
        );
        let unread = Reach::of(json!({"incomplete": {"problem": "it is damaged"},
            "machines": [{"hub": "studio", "state": "ok", "incomplete": {"problem": "no room"}}]}));
        assert_eq!(
            unread.missing("searched").unwrap(),
            "Saved chats on this machine could not be searched: it is damaged. \
             Saved chats on studio could not be searched: no room."
        );
    }
}
