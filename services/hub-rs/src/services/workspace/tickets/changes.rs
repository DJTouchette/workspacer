//! What the ticket watch reads (`sessions/service/ticket_watch.rs`): many
//! tickets at a glance in one search, then the ones that moved in full, with
//! who changed them. Reads only.
use super::{
    Service, adf,
    jira::{self, BadRequest, Jira, Transport},
    ledger::{self, Change},
    model::{Comment, Summary},
    tracker::{Throttled, TicketProvider, Tracker, TrackerId, with_tracker},
};
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

/// Tickets one search asks for.
pub(crate) const BATCH: usize = jira::MAX_LIMIT;
/// Comments read: the newest ones.
const COMMENTS: usize = 100;

/// Tickets at a glance, by the key that was asked for.
#[derive(Debug, Default)]
pub(crate) struct Rows {
    pub found: BTreeMap<String, Summary>,
    /// Keys the tracker does not have, or does not show this account.
    pub missing: Vec<String>,
    /// What stopped the reading before every key was asked for.
    pub stopped: Option<anyhow::Error>,
}

/// One ticket in full.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Detail {
    pub summary: Summary,
    /// Markdown.
    pub description: String,
    /// Who last changed the description, where the tracker says.
    pub described_by: Option<String>,
    /// The last move, where the tracker says.
    pub moved: Option<Move>,
    /// Oldest first.
    pub comments: Vec<Remark>,
    /// The ticket has older comments than these.
    pub older: bool,
    /// When the read began, by this machine's clock (epoch ms).
    pub read_at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Move {
    pub from: String,
    pub to: String,
    pub by: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Remark {
    pub comment: Comment,
    /// When it was written (epoch ms), 0 when unreadable.
    pub at: i64,
    /// This hub posted it.
    pub ours: bool,
}

impl Detail {
    /// The description's fingerprint: other spacing is the same text.
    pub(crate) fn description_print(&self) -> String {
        ledger::text_print(&self.description)
    }
}

/// How long the tracker asked this account to wait, when that is what `error` is.
pub(crate) fn throttled(error: &anyhow::Error) -> Option<Option<Duration>> {
    error.downcast_ref::<Throttled>().map(|t| t.wait)
}

/// `2026-12-22T04:38:04.000+0000`, as Jira writes times.
pub(crate) fn time(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z")
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(text))
        .ok()
        .map(|at| at.timestamp_millis())
}

/// The ways an account is named across Jira's versions.
fn ids(user: &Value) -> Vec<&str> {
    ["accountId", "key", "name"]
        .into_iter()
        .filter_map(|k| user[k].as_str())
        .filter(|id| !id.is_empty())
        .collect()
}

/// Whether `error` says that some key in a search is no good, rather than
/// that Jira could not be asked.
fn names_a_bad_key(error: &anyhow::Error) -> bool {
    error.downcast_ref::<BadRequest>().is_some()
        || (error.to_string().starts_with("acli failed:")
            && error
                .to_string()
                .to_ascii_lowercase()
                .contains("does not exist"))
}

/// What the last entry of a ticket's history on `field` says: the item, and
/// who made it.
fn last_change<'a>(histories: &'a [Value], field: &str) -> Option<(&'a Value, String)> {
    histories
        .iter()
        .filter_map(|history| {
            let item = history["items"]
                .as_array()?
                .iter()
                .rev()
                .find(|item| item["field"].as_str() == Some(field))?;
            let at = time(history["created"].as_str().unwrap_or_default()).unwrap_or(0);
            Some((at, item, jira::person(&history["author"])))
        })
        // Cloud lists the newest first, Server the oldest.
        .max_by_key(|(at, ..)| *at)
        .map(|(_, item, by)| (item, by))
}

impl Service {
    /// Whether agents are told what changes on their sessions' tickets
    /// (`tickets.notifyAgent`, on unless turned off).
    pub(crate) fn notifies(&self) -> bool {
        let config = self.config.as_ref().map(|c| c.get()).unwrap_or_default();
        config["tickets"]["notifyAgent"] != false
    }

    /// Whether tickets are read through acli, which starts a process each
    /// time; an error when there is no way to read them.
    pub(crate) async fn through_acli(&self, on: TrackerId) -> Result<bool> {
        Ok(match self.tracker(on).await? {
            Tracker::Jira(jira) => matches!(*jira.transport, Transport::Acli(_)),
            Tracker::Forge(_) | Tracker::Github(_) => false,
        })
    }

    /// The tracker's configured site.
    pub(crate) fn site(&self, on: TrackerId) -> Option<String> {
        match on {
            TrackerId::Jira => self.settings().site,
            _ => self.forge(on).site().ok(),
        }
    }

    /// `keys` (at most [`BATCH`]) of one tracker at a glance.
    pub(crate) async fn rows(&self, on: TrackerId, keys: &[String]) -> Rows {
        match self.tracker(on).await {
            Ok(tracker) => with_tracker!(&tracker, |t| t.rows(keys).await),
            Err(error) => Rows {
                stopped: Some(error),
                ..Rows::default()
            },
        }
    }

    /// The ticket `key` in full, with this hub's own comments marked.
    pub(crate) async fn detail(&self, key: &str) -> Result<Detail> {
        let (tracker, key) = self.on(key).await?;
        // Before the read: a move this hub makes from here on is newer.
        let read_at = chrono::Utc::now().timestamp_millis();
        let (mut detail, authors) = with_tracker!(&tracker, |t| t.detail(&key).await)?;
        detail.read_at = read_at;
        let url = detail.summary.url.clone();
        // A comment sent without learning its id is told by its author and
        // text. Asked before the ids: a write that ends meanwhile has its id
        // recorded first, so it is found one way or the other. (acli names no
        // accounts to tell it by.)
        if !authors.is_empty() && self.ledger.expects_comment(&url) {
            let me = with_tracker!(&tracker, |t| t.my_ids().await)?;
            for (remark, author) in detail.comments.iter_mut().zip(&authors) {
                remark.ours = author.iter().any(|id| me.contains(id))
                    && self.ledger.expected(&url, &remark.comment.body, remark.at);
            }
        }
        for remark in &mut detail.comments {
            remark.ours |= self.ledger.ours(&url, Change::Comment(&remark.comment.id));
        }
        detail.comments.sort_by_key(|remark| remark.at);
        Ok(detail)
    }
}

impl Remark {
    pub(super) fn new(comment: Comment) -> Self {
        Self {
            at: time(&comment.created).unwrap_or(0),
            comment,
            ours: false,
        }
    }
}

impl Jira {
    /// `keys` (at most [`BATCH`]) at a glance. One Jira refuses does not cost
    /// the others: the search is split until the bad ones stand alone.
    pub(super) async fn rows(&self, keys: &[String]) -> Rows {
        let mut rows = Rows::default();
        let mut groups = vec![keys.to_vec()];
        while let Some(group) = groups.pop() {
            if group.is_empty() {
                continue;
            }
            let quoted: Vec<String> = group.iter().map(|k| format!("\"{k}\"")).collect();
            let jql = format!("key in ({})", quoted.join(","));
            match self.search(&jql, group.len()).await {
                Ok(list) => {
                    let mut listed: BTreeMap<String, Summary> = list
                        .tickets
                        .into_iter()
                        .map(|ticket| (ticket.key.clone(), ticket))
                        .collect();
                    for key in group {
                        // Left out without a word: moved to another project
                        // (the search answers with its new key), hidden, or
                        // not indexed yet. Asking for it says which.
                        let found = match listed.remove(&key) {
                            Some(found) => Ok(Some(found)),
                            None => self.find(&key).await,
                        };
                        match found {
                            Ok(Some(found)) => {
                                rows.found.insert(key, found);
                            }
                            Ok(None) => rows.missing.push(key),
                            Err(error) => {
                                rows.stopped = Some(error);
                                return rows;
                            }
                        }
                    }
                }
                Err(error) if names_a_bad_key(&error) => {
                    if group.len() == 1 {
                        rows.missing.extend(group);
                    } else {
                        let (left, right) = group.split_at(group.len() / 2);
                        groups.extend([right.to_vec(), left.to_vec()]);
                    }
                }
                Err(error) => {
                    rows.stopped = Some(error);
                    return rows;
                }
            }
        }
        rows
    }

    pub(super) async fn my_ids(&self) -> Result<Vec<String>> {
        let me = self.rest("/myself", &[]).await?;
        Ok(ids(&me).into_iter().map(Into::into).collect())
    }

    /// The ticket with its history and newest comments, and the ids of each
    /// comment's author (as the comments are listed).
    pub(super) async fn detail(&self, key: &str) -> Result<(Detail, Vec<Vec<String>>)> {
        if let Transport::Acli(_) = &*self.transport {
            // No history: who moved it or rewrote it stays unknown.
            let ticket = self.get(key).await?;
            if ticket.comments_unread {
                bail!("acli did not list the comments on {key}");
            }
            let detail = Detail {
                description: ticket.description,
                comments: ticket.comments.into_iter().map(Remark::new).collect(),
                older: ticket.comments_truncated,
                summary: ticket.summary,
                ..Default::default()
            };
            return Ok((detail, vec![]));
        }
        let issue = self
            .rest(
                &format!("/issue/{key}"),
                &[
                    (
                        "fields",
                        "summary,status,issuetype,priority,assignee,updated,description",
                    ),
                    // Both kinds of Jira answer this one; Cloud's own
                    // changelog address lists the oldest first.
                    ("expand", "changelog"),
                ],
            )
            .await
            .map_err(|error| jira::missing(error, key))?;
        let summary = self
            .summary(&issue)
            .ok_or_else(|| anyhow!("Jira sent no ticket for {key}"))?;
        let histories = issue["changelog"]["histories"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let (comments, older) = self.newest_comments(key).await?;
        let detail = Detail {
            description: adf::body(&jira::fields(&issue)["description"]),
            described_by: last_change(histories, "description").map(|(_, by)| by),
            moved: last_change(histories, "status").map(|(item, by)| Move {
                from: jira::text(item, "fromString"),
                to: jira::text(item, "toString"),
                by,
            }),
            comments: comments
                .iter()
                .map(|raw| Remark::new(jira::comment(raw)))
                .collect(),
            older,
            summary,
            read_at: 0,
        };
        let authors = comments
            .iter()
            .map(|raw| {
                let author = ids(&raw["author"]);
                author.into_iter().map(Into::into).collect()
            })
            .collect();
        Ok((detail, authors))
    }

    /// The newest comments, and whether there are older ones.
    async fn newest_comments(&self, key: &str) -> Result<(Vec<Value>, bool)> {
        let path = format!("/issue/{key}/comment");
        let most = COMMENTS.to_string();
        let page = self
            .rest(&path, &[("orderBy", "-created"), ("maxResults", &most)])
            .await?;
        let comments = jira::list_items(&page, &["comments"]);
        let total = page["total"].as_u64().unwrap_or(0) as usize;
        let older = total > comments.len();
        let created = |comment: Option<&Value>| time(comment?["created"].as_str()?);
        if older && created(comments.first()) < created(comments.last()) {
            // A Jira that does not order them gave the oldest.
            let start = total.saturating_sub(COMMENTS).to_string();
            let page = self
                .rest(&path, &[("startAt", &start), ("maxResults", &most)])
                .await?;
            return Ok((jira::list_items(&page, &["comments"]), older));
        }
        Ok((comments, older))
    }
}
