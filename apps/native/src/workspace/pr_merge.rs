//! Finishing a pull request: what the provider allows (`pr.get`'s `merge`),
//! and the merge, or the end of a draft, that the user sends (`pr.merge`,
//! `pr.markReady`).
use crate::requests::Reply;
use crate::workspace::pull_requests::Target;
use serde_json::{Value, json};
use workspacer_kernel::methods;

fn text(value: &Value, key: &str, limit: usize) -> String {
    crate::conversation::presentation::head(value[key].as_str().unwrap_or("").trim(), limit)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Merge,
    Squash,
    Rebase,
}

impl Method {
    fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "merge" => Some(Self::Merge),
            "squash" => Some(Self::Squash),
            "rebase" => Some(Self::Rebase),
            _ => None,
        }
    }

    fn wire(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }

    /// Among the ways to choose from.
    pub fn label(self) -> &'static str {
        match self {
            Self::Merge => "Merge commit",
            Self::Squash => "Squash",
            Self::Rebase => "Rebase",
        }
    }

    /// On the button that does it.
    pub fn verb(self) -> &'static str {
        match self {
            Self::Merge => "Merge",
            Self::Squash => "Squash and merge",
            Self::Rebase => "Rebase and merge",
        }
    }
}

/// Whether the provider would merge it now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergeState {
    Ready,
    /// It would, although checks failed or still run.
    Checks,
    Blocked,
    Behind,
    Conflicts,
    Draft,
    /// Being worked out, or a word this build does not know.
    #[default]
    Unknown,
    Ended,
}

/// What the signed-in user can do to finish a pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeOptions {
    pub state: MergeState,
    /// The branch it goes into.
    pub target: String,
    /// The ways allowed, the usual one first; empty when the user may not
    /// merge it.
    pub methods: Vec<Method>,
    pub can_schedule: bool,
    pub schedule_problem: Option<String>,
    /// The provider merges it by itself: how, and who asked for it.
    pub scheduled: Option<(Option<Method>, String)>,
    /// A push takes back a merge left to the provider.
    pub push_cancels: bool,
    /// The target branch merges through a queue.
    pub queue: bool,
    pub can_mark_ready: bool,
    /// Why nothing of this could be read.
    pub problem: Option<String>,
}

impl MergeOptions {
    /// `None` from a hub or for a provider that cannot merge.
    pub fn parse(value: &Value) -> Option<Self> {
        value.as_object()?;
        let said = |key| Some(text(value, key, 500)).filter(|t| !t.is_empty());
        let scheduled = &value["scheduled"];
        Some(Self {
            state: match value["state"].as_str() {
                Some("ready") => MergeState::Ready,
                Some("checks") => MergeState::Checks,
                Some("blocked") => MergeState::Blocked,
                Some("behind") => MergeState::Behind,
                Some("conflicts") => MergeState::Conflicts,
                Some("draft") => MergeState::Draft,
                Some("ended") => MergeState::Ended,
                _ => MergeState::Unknown,
            },
            target: text(value, "target", 500),
            methods: value["methods"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Method::parse)
                .take(3)
                .collect(),
            can_schedule: value["canSchedule"] == true,
            schedule_problem: said("scheduleProblem"),
            scheduled: scheduled.is_object().then(|| {
                (
                    Method::parse(&scheduled["method"]),
                    text(scheduled, "by", 200),
                )
            }),
            push_cancels: value["pushCancels"] == true,
            queue: value["queue"] == true,
            can_mark_ready: value["canMarkReady"] == true,
            problem: said("problem"),
        })
    }

    /// What becomes of a merge left to the provider when somebody pushes.
    pub fn after_a_push(&self) -> &'static str {
        if self.push_cancels {
            "unless somebody pushes first"
        } else {
            "with any commits pushed until then"
        }
    }

    /// Something here is for this user to do, or to know.
    pub fn offers(&self) -> bool {
        !self.methods.is_empty()
            || self.can_mark_ready
            || self.scheduled.is_some()
            || self.problem.is_some()
    }

    /// Whether `action`, asked about earlier, is still what would be offered.
    pub fn still(&self, action: Action) -> bool {
        match action {
            Action::Merge {
                method,
                over_checks,
            } => {
                self.methods.contains(&method)
                    && self.obstacle().is_none()
                    && self.scheduled.is_none()
                    && !self.queue
                    && over_checks == (self.state == MergeState::Checks)
            }
            _ => false,
        }
    }

    /// Why it cannot be merged right now; `None` when it can.
    pub fn obstacle(&self) -> Option<&'static str> {
        match self.state {
            MergeState::Ready | MergeState::Checks | MergeState::Ended => None,
            MergeState::Blocked => {
                Some("The target branch still asks for something: a required check or a review.")
            }
            MergeState::Behind => {
                Some("Its branch has to be brought up to date with the target first.")
            }
            MergeState::Conflicts => Some("It conflicts with the target branch."),
            MergeState::Draft => Some("It is a draft: nobody can merge it yet."),
            MergeState::Unknown => {
                Some("The provider is still working out whether it can be merged.")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Merge it now; `over_checks` when the user was shown that checks
    /// failed or still run.
    Merge {
        method: Method,
        over_checks: bool,
    },
    /// Leave it to the provider to merge once the branch's rules are met.
    WhenReady(Method),
    /// Take that back.
    Cancel,
    MarkReady,
}

/// What the user pressed, sent once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    pub pr: Target,
    pub action: Action,
    /// The commit the user had on screen: the hub refuses when the head
    /// moved.
    pub commit: String,
    /// The branch they were told it goes into; it refuses for another too.
    pub target: String,
    /// New for every press of a button.
    pub request_id: String,
}

impl Order {
    /// `None` when this machine gives out no random numbers to name it by.
    pub fn new(pr: Target, action: Action, commit: String, target: String) -> Option<Self> {
        Some(Self {
            pr,
            action,
            commit,
            target,
            request_id: crate::launch::launch_controller::mint_uuid()?,
        })
    }

    pub fn method(&self) -> &'static str {
        match self.action {
            Action::MarkReady => methods::PR_MARK_READY,
            _ => methods::PR_MERGE,
        }
    }

    pub fn params(&self) -> Value {
        let mut params = json!({"commit": self.commit, "requestId": self.request_id});
        match self.action {
            Action::Merge {
                method,
                over_checks,
            } => {
                params["action"] = json!("now");
                params["method"] = json!(method.wire());
                params["overChecks"] = json!(over_checks);
                params["target"] = json!(self.target);
            }
            Action::WhenReady(method) => {
                params["action"] = json!("when-ready");
                params["method"] = json!(method.wire());
                params["target"] = json!(self.target);
            }
            Action::Cancel => params["action"] = json!("cancel"),
            Action::MarkReady => {}
        }
        self.pr.params(params)
    }
}

/// What became of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Merged,
    Scheduled,
    Cancelled,
    Ready,
    /// Nothing was sent: the head is another commit now.
    Moved(String),
    /// Nothing was sent, and why.
    Blocked(String),
    /// It may or may not have been done.
    Uncertain(String),
}

impl Reply for Outcome {
    fn parse(reply: &Value) -> Option<Self> {
        let message = || text(reply, "message", 2000);
        Some(match reply["status"].as_str() {
            Some("merged") => Self::Merged,
            Some("scheduled") => Self::Scheduled,
            Some("cancelled") => Self::Cancelled,
            Some("ready") => Self::Ready,
            Some("moved") => Self::Moved(text(reply, "head", 64)),
            Some("blocked") => Self::Blocked(message()),
            // An answer this build does not know is no proof either way.
            _ => Self::Uncertain(message()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_hub_does_not_say_is_not_offered() {
        assert_eq!(MergeOptions::parse(&Value::Null), None);
        let unknown = MergeOptions::parse(&json!({"state": "new", "methods": ["fold"]})).unwrap();
        assert!(!unknown.offers() && unknown.obstacle().is_some());
        let options =
            MergeOptions::parse(&json!({"state": "checks", "methods": ["squash", "merge"],
            "canSchedule": true, "scheduled": {"method": "squash", "by": "sam"}}))
            .unwrap();
        assert_eq!(options.methods, [Method::Squash, Method::Merge]);
        assert_eq!(
            options.scheduled,
            Some((Some(Method::Squash), "sam".into()))
        );
        assert!(options.obstacle().is_none() && options.offers());
    }

    #[test]
    fn an_order_names_its_commit_and_only_what_it_needs() {
        let order = |action| Order {
            pr: Target {
                url: "https://github.com/o/r/pull/7".into(),
                provider: "github".into(),
            },
            action,
            commit: "abc".into(),
            target: "main".into(),
            request_id: "id".into(),
        };
        let merge = order(Action::Merge {
            method: Method::Rebase,
            over_checks: true,
        });
        assert_eq!(merge.method(), "pr.merge");
        assert_eq!(
            merge.params(),
            json!({"url": "https://github.com/o/r/pull/7", "provider": "github", "commit": "abc",
                "requestId": "id", "action": "now", "method": "rebase", "overChecks": true,
                "target": "main"})
        );
        let ready = order(Action::MarkReady);
        assert_eq!(ready.method(), "pr.markReady");
        assert!(ready.params().get("action").is_none());
        assert_eq!(
            Outcome::parse(&json!({"ok": true})),
            Some(Outcome::Uncertain(String::new()))
        );
    }
}
