//! Comments on a pull request's lines, sent with a review.
//!
//! GitHub and Gitea take them inside the review, in one request. GitLab and Azure DevOps take one at a time: when one is refused, what
//! went before it stays there, and the caller hears how many did.
use super::{
    Service,
    azure::Azure,
    diff::{azure_changes, head_of_iteration},
    gitlab::{Gitlab, merge_request},
    http,
    remote::{Kind, PrRef},
};
use crate::services::workspace::servers::plain;
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, time::Instant};

/// One review's comments.
const MAX: usize = 100;
/// GitHub's limit for one of them.
const BODY_MAX: usize = 65_536;
const PATH_MAX: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Side {
    /// A removed line.
    Old,
    New,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LineComment {
    pub path: String,
    /// Where a moved file was.
    #[serde(default)]
    pub old_path: Option<String>,
    pub side: Side,
    /// The last line, as its side counts.
    pub line: u32,
    /// The first of several.
    #[serde(default)]
    pub start_line: Option<u32>,
    /// `line` as the other side counts, when it is there too: GitLab names an
    /// unchanged line by both.
    #[serde(default)]
    pub other_line: Option<u32>,
    pub body: String,
}

impl LineComment {
    /// The first line, when it is about several.
    fn from(&self) -> Option<u32> {
        self.start_line.filter(|start| *start != self.line)
    }

    /// The text for a provider that puts a comment on one line only.
    pub(super) fn on_one_line(&self) -> String {
        match self.from() {
            Some(start) => format!("Lines {start} to {}:\n\n{}", self.line, self.body),
            None => self.body.clone(),
        }
    }

    /// GitHub's `DraftPullRequestReviewThread`.
    pub(super) fn github(&self) -> Value {
        let side = match self.side {
            Side::Old => "LEFT",
            Side::New => "RIGHT",
        };
        let mut thread =
            json!({"path": self.path, "line": self.line, "side": side, "body": self.body});
        if let Some(start) = self.from() {
            thread["startLine"] = json!(start);
            thread["startSide"] = json!(side);
        }
        thread
    }

    /// Gitea's `CreatePullReviewComment`: the other side's line is 0.
    pub(super) fn gitea(&self) -> Value {
        let (old, new) = match self.side {
            Side::Old => (self.line, 0),
            Side::New => (0, self.line),
        };
        json!({"path": self.path, "old_position": old, "new_position": new,
            "body": self.on_one_line()})
    }

    fn gitlab(&self, refs: &Value) -> Value {
        let mut position = json!({
            "position_type": "text",
            "base_sha": refs["base_sha"], "start_sha": refs["start_sha"],
            "head_sha": refs["head_sha"],
            "old_path": self.old_path.as_ref().unwrap_or(&self.path),
            "new_path": self.path,
        });
        let (own, other) = match self.side {
            Side::Old => ("old_line", "new_line"),
            Side::New => ("new_line", "old_line"),
        };
        position[own] = json!(self.line);
        if let Some(line) = self.other_line {
            position[other] = json!(line);
        }
        position
    }

    fn azure(&self, iteration: u64, change: u64) -> Value {
        let (start, end) = match self.side {
            Side::Old => ("leftFileStart", "leftFileEnd"),
            Side::New => ("rightFileStart", "rightFileEnd"),
        };
        let mut place = json!({"filePath": format!("/{}", self.path)});
        place[start] = json!({"line": self.start_line.unwrap_or(self.line), "offset": 1});
        place[end] = json!({"line": self.line, "offset": 1});
        json!({
            "threadContext": place,
            // The same iteration twice: compared with where the branches part.
            "pullRequestThreadContext": {
                "changeTrackingId": change,
                "iterationContext": {
                    "firstComparingIteration": iteration,
                    "secondComparingIteration": iteration,
                },
            },
        })
    }
}

/// Refuses what no provider could place, before anything is sent.
pub(super) fn check(comments: &mut [LineComment]) -> Result<()> {
    if comments.len() > MAX {
        bail!("a review takes at most {MAX} line comments");
    }
    for comment in comments {
        for path in [Some(&comment.path), comment.old_path.as_ref()]
            .into_iter()
            .flatten()
        {
            if path.is_empty()
                || path.len() > PATH_MAX
                || path.starts_with('/')
                || path.contains('\0')
            {
                bail!("a line comment needs the path of its file");
            }
        }
        if comment.line == 0
            || comment.other_line == Some(0)
            || comment
                .start_line
                .is_some_and(|start| start == 0 || start > comment.line)
        {
            bail!("a line comment needs the lines it is about");
        }
        comment.body = comment.body.trim().to_owned();
        if comment.body.is_empty() {
            bail!("a line comment has no text");
        }
        if comment.body.chars().count() > BODY_MAX {
            bail!("a line comment is too long (max {BODY_MAX} characters)");
        }
    }
    Ok(())
}

/// Whether `kind` takes line comments one at a time.
pub(super) fn one_by_one(kind: Kind) -> bool {
    matches!(kind, Kind::Gitlab | Kind::AzureDevops)
}

/// Posts them to a provider that takes one at a time: how many arrived, and
/// why the next did not. Starts none after `until`.
pub(super) async fn post(
    service: &Service,
    pr: &PrRef,
    commit: &str,
    comments: &[LineComment],
    until: Instant,
) -> (usize, Option<anyhow::Error>) {
    let place = match pr.repo.kind {
        Kind::Gitlab => gitlab_refs(&service.gitlab, pr, commit)
            .await
            .map(Place::Gitlab),
        Kind::AzureDevops => azure_place(&service.azure, pr, commit, comments).await,
        Kind::Github | Kind::Gitea => Err(anyhow!("line comments go with the review")),
    };
    let place = match place {
        Ok(place) => place,
        // Only reads so far, so nothing can have been posted.
        Err(error) => return (0, Some(anyhow!("{error}"))),
    };
    for (sent, comment) in comments.iter().enumerate() {
        if Instant::now() >= until {
            return (sent, Some(anyhow!("it took too long")));
        }
        let posted = match &place {
            Place::Gitlab(refs) => service.gitlab.comment_on(pr, comment, refs).await,
            Place::Azure(iteration, changes) => {
                let context = comment.azure(*iteration, changes[&comment.path]);
                service.azure.comment_on(pr, &comment.body, context).await
            }
        };
        if let Err(error) = posted {
            return (sent, Some(error));
        }
    }
    (comments.len(), None)
}

enum Place {
    /// `diff_refs`.
    Gitlab(Value),
    /// The iteration, and each path's `changeTrackingId` in it.
    Azure(u64, HashMap<String, u64>),
}

async fn gitlab_refs(gitlab: &Gitlab, pr: &PrRef, commit: &str) -> Result<Value> {
    let refs = gitlab.node(pr).await?["diff_refs"].take();
    let same = refs["head_sha"]
        .as_str()
        .is_some_and(|head| head.eq_ignore_ascii_case(commit));
    if !same || !refs["base_sha"].is_string() || !refs["start_sha"].is_string() {
        bail!("GitLab has not compared the newest commit yet; try again in a moment");
    }
    Ok(refs)
}

async fn azure_place(
    azure: &Azure,
    pr: &PrRef,
    commit: &str,
    comments: &[LineComment],
) -> Result<Place> {
    let (last, head) = head_of_iteration(azure, pr).await?;
    let id = last["id"].as_u64();
    let (Some(iteration), true) = (
        id,
        head.is_some_and(|head| head.eq_ignore_ascii_case(commit)),
    ) else {
        bail!("Azure DevOps has not compared the newest commit yet; try again in a moment");
    };
    let (rows, _) = azure_changes(azure, pr, iteration).await?;
    let changes: HashMap<String, u64> = rows
        .iter()
        .filter_map(|row| {
            let path = row["item"]["path"].as_str()?.trim_start_matches('/');
            Some((path.to_owned(), row["changeTrackingId"].as_u64()?))
        })
        .collect();
    if let Some(comment) = comments.iter().find(|c| !changes.contains_key(&c.path)) {
        bail!("the pull request does not change {}", comment.path);
    }
    Ok(Place::Azure(iteration, changes))
}

impl Gitlab {
    async fn comment_on(&self, pr: &PrRef, comment: &LineComment, refs: &Value) -> Result<()> {
        let body = json!({
            "body": plain(&comment.on_one_line()),
            "position": comment.gitlab(refs),
        });
        let path = merge_request(pr, "/discussions");
        let answer = self
            .send(&pr.repo.host, reqwest::Method::POST, &path, &[], Some(body))
            .await?;
        if !answer["id"].is_string() {
            return Err(http::unanswered("GitLab did not confirm the comment"));
        }
        Ok(())
    }
}

impl Azure {
    async fn comment_on(&self, pr: &PrRef, body: &str, context: Value) -> Result<()> {
        let answer = self.thread(pr, body, "active", context).await?;
        if !answer["id"].is_u64() {
            return Err(http::unanswered("Azure DevOps did not confirm the comment"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "line_comments_tests.rs"]
mod tests;
