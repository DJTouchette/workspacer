//! The provider-neutral shape of a pull request and its discussion, as the
//! bus returns it. GitHub and Azure DevOps both map onto these.
use super::remote::Kind;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum State {
    Open,
    Draft,
    Merged,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PullRequest {
    pub provider: Kind,
    pub url: String,
    /// "owner/name" (GitHub) or "org/project/name" (Azure DevOps).
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub state: State,
    pub source_branch: String,
    pub target_branch: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    /// The commit at its head when it was read: what a review is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    /// The description. Like every field below, absent when it was not asked
    /// for or could not be read (an old server, a token without permission):
    /// never a reason to lose the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<Decision>,
    /// Submitted reviews, oldest first. Azure DevOps keeps only each
    /// reviewer's current vote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<Vec<Review>>,
    /// Older reviews exist than the ones listed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reviews_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
    /// Absent also while the provider is still working it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mergeable: Option<Mergeable>,
}

impl PullRequest {
    /// What a session's row and `pr-links.json` keep: no descriptions,
    /// review texts or check lists.
    pub(crate) fn brief(&self) -> Self {
        Self {
            created_at: None,
            head_commit: None,
            body: None,
            reviews: None,
            reviews_truncated: false,
            checks: self.checks.as_ref().map(|checks| Checks {
                failing: Vec::new(),
                ..checks.clone()
            }),
            ..self.clone()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Decision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
    /// Withdrawn, by its author or someone who may.
    Dismissed,
}

/// One submitted review. A review's comments on lines are `Threads`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Review {
    pub id: String,
    pub author: String,
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Where the provider requires no review it gives no decision: read one from
/// each reviewer's last verdict.
pub(crate) fn decide(reviews: &[Review]) -> Option<Decision> {
    let mut last = std::collections::BTreeMap::new();
    for review in reviews {
        if review.verdict != Verdict::Commented {
            last.insert(review.author.as_str(), review.verdict);
        }
    }
    if last.values().any(|v| *v == Verdict::ChangesRequested) {
        Some(Decision::ChangesRequested)
    } else if last.values().any(|v| *v == Verdict::Approved) {
        Some(Decision::Approved)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Mergeable {
    Clean,
    Conflicts,
}

/// How a pull request's commits land on its target branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

/// Whether the provider would merge it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum MergeState {
    Ready,
    /// It would, although checks failed or still run: none is required.
    Checks,
    /// Not before a rule of the branch is met: a required check, a review.
    Blocked,
    Behind,
    Conflicts,
    Draft,
    /// Being worked out.
    Unknown,
    /// Merged or closed.
    Ended,
}

/// A merge the provider makes by itself once it is allowed to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Scheduled {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<MergeMethod>,
    /// Who asked for it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by: String,
}

/// What the signed-in user can do to finish a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MergeOptions {
    /// What the provider takes a merge by; on GitLab and Gitea the title,
    /// which is what makes a draft one there, on Azure DevOps the completion
    /// options chosen so far.
    #[serde(skip)]
    pub id: String,
    /// The commit at its head.
    pub head: String,
    /// The branch it goes into.
    pub target: String,
    pub state: MergeState,
    /// Whether it was merged, when `state` is `Ended`.
    pub merged: bool,
    /// The methods the repository and the target branch's rules allow, the
    /// user's usual one first; empty when the user
    /// may not merge it.
    pub methods: Vec<MergeMethod>,
    /// It can be left to the provider to merge once the branch's rules are
    /// met.
    pub can_schedule: bool,
    /// Why not, when that is worth saying.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_problem: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<Scheduled>,
    /// The provider drops a merge left to it when somebody pushes; otherwise
    /// it merges what was pushed too.
    pub push_cancels: bool,
    /// The target branch merges through a queue, which picks the method.
    pub queue: bool,
    /// A draft the user can mark ready for review.
    pub can_mark_ready: bool,
}

/// How one check ended, or that it has not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Also skipped and neutral ones: they block nothing.
    Passed,
    Failed,
    Pending,
    /// Ended without an answer: cancelled, stale, or waiting for a person.
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum CheckState {
    /// The commit has no checks.
    None,
    Pending,
    Passing,
    /// At least one failed, even while others run.
    Failing,
    /// Nothing failed, but not everything passed either.
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Check {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// What its log is read by and it is run again by. None: another service
    /// ran it, and only reported how it went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// What tells this run from the next where `id` stays the same.
    #[serde(skip)]
    pub run: Option<String>,
}

impl Check {
    /// This run of it; none for a check that cannot be run from here.
    pub(crate) fn ran(&self) -> Option<String> {
        let id = self.id.as_ref()?;
        Some(match &self.run {
            Some(run) => format!("{id}@{run}"),
            None => id.clone(),
        })
    }
}

/// CI on the pull request's last commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Checks {
    pub commit: String,
    pub state: CheckState,
    pub total: usize,
    pub pending: usize,
    pub failed: usize,
    /// The failed ones by name; a stored link keeps only how many.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing: Vec<Check>,
    /// Not every check could be read, so there may be other failures.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

impl Checks {
    pub(crate) fn new(
        commit: String,
        checks: impl IntoIterator<Item = (Check, Outcome)>,
        truncated: bool,
    ) -> Self {
        let (mut total, mut pending, mut stopped) = (0, 0, 0);
        let mut failing = Vec::new();
        for (check, outcome) in checks {
            total += 1;
            match outcome {
                Outcome::Passed => {}
                Outcome::Pending => pending += 1,
                Outcome::Stopped => stopped += 1,
                Outcome::Failed => failing.push(check),
            }
        }
        let state = if !failing.is_empty() {
            CheckState::Failing
        } else if pending > 0 || truncated {
            CheckState::Pending
        } else if stopped > 0 {
            CheckState::Stopped
        } else if total > 0 {
            CheckState::Passing
        } else {
            CheckState::None
        };
        Self {
            commit,
            state,
            total,
            pending,
            failed: failing.len(),
            failing,
            truncated,
        }
    }

    /// Every check that was going to run has ended.
    pub(crate) fn settled(&self) -> bool {
        self.pending == 0 && !self.truncated
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A discussion on the pull request: a review thread anchored to a file and
/// line, or the general conversation (no `path`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Thread {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    /// Whether the provider can mark this thread resolved at all.
    pub resolvable: bool,
    pub resolved: bool,
    /// The code it was left on has since changed.
    pub outdated: bool,
    pub comments: Vec<Comment>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Threads {
    pub threads: Vec<Thread>,
    /// The provider had more than is listed: the newest are here, older ones
    /// (and new replies in older threads) are not.
    pub truncated: bool,
}

impl Threads {
    /// Every comment that has an id, as (thread id, comment id).
    pub(crate) fn comments(&self) -> impl Iterator<Item = (&str, &str)> {
        self.threads
            .iter()
            .flat_map(|t| t.comments.iter().map(|c| (t.id.as_str(), c.id.as_str())))
            .filter(|(_, id)| !id.is_empty())
    }

    pub(crate) fn unresolved(&self) -> usize {
        self.threads
            .iter()
            .filter(|t| t.resolvable && !t.resolved)
            .count()
    }
}

/// Everything the watch reads about a pull request.
#[derive(Clone, Debug)]
pub(crate) struct Reading {
    /// None: only the threads could be read.
    pub details: Option<PullRequest>,
    pub threads: Threads,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_fail_before_they_settle_and_settle_only_when_all_ended() {
        let state = |outcomes: &[Outcome], truncated| {
            let checks = outcomes.iter().map(|outcome| {
                let check = Check {
                    name: "build".into(),
                    url: None,
                    id: None,
                    run: None,
                };
                (check, *outcome)
            });
            let checks = Checks::new("abc".into(), checks, truncated);
            (checks.state, checks.settled())
        };
        use Outcome::*;
        assert_eq!(state(&[], false), (CheckState::None, true));
        assert_eq!(state(&[Passed, Passed], false), (CheckState::Passing, true));
        assert_eq!(state(&[Passed, Failed], false), (CheckState::Failing, true));
        assert_eq!(
            state(&[Pending, Failed], false),
            (CheckState::Failing, false)
        );
        assert_eq!(
            state(&[Pending, Passed], false),
            (CheckState::Pending, false)
        );
        assert_eq!(
            state(&[Stopped, Passed], false),
            (CheckState::Stopped, true)
        );
        assert_eq!(state(&[Passed], true), (CheckState::Pending, false));
    }

    #[test]
    fn a_reviewers_last_verdict_counts() {
        let review = |author: &str, verdict| Review {
            id: "r".into(),
            author: author.into(),
            verdict,
            body: String::new(),
            submitted_at: None,
            url: None,
        };
        use Verdict::*;
        assert_eq!(decide(&[]), None);
        assert_eq!(decide(&[review("a", Commented)]), None);
        assert_eq!(
            decide(&[review("a", ChangesRequested), review("a", Commented)]),
            Some(Decision::ChangesRequested)
        );
        assert_eq!(
            decide(&[review("a", ChangesRequested), review("a", Approved)]),
            Some(Decision::Approved)
        );
        assert_eq!(
            decide(&[review("a", Approved), review("b", ChangesRequested)]),
            Some(Decision::ChangesRequested)
        );
        assert_eq!(decide(&[review("a", Dismissed)]), None);
    }
}
