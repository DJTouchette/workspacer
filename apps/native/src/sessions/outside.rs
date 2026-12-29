//! Conversations started in a terminal with plain `claude` or `codex`,
//! outside Workspacer (`sessions.outside`). They are no sessions: one
//! becomes a session when it is continued, in a copy
//! (`launch.continueOutside`), and its own transcript is never written.
use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::kernel::Provider;

/// Conversations one read asks for.
pub const OUTSIDE_PAGE: u32 = 50;

/// The pages of one search read so far, newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutsideList {
    /// The search these answer ("" for all of them).
    pub query: String,
    /// Where the next older page starts, when there is more.
    pub next: Option<String>,
    /// The hub looked only at the newest ones it found.
    pub truncated: bool,
    pub rows: Vec<OutsideRow>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutsideRow {
    pub provider: Provider,
    pub id: String,
    pub cwd: String,
    /// The first words said, or the name it was given.
    pub title: String,
    /// Last activity (epoch ms).
    pub updated_at: i64,
    /// Its folder is still there; without it there is nowhere to continue.
    pub folder_exists: bool,
    /// The account it belongs to, when it is not the default one.
    pub account: Option<String>,
}

impl OutsideRow {
    pub fn is(&self, provider: &Provider, id: &str) -> bool {
        self.provider == *provider && self.id == id
    }
}

impl OutsideList {
    /// Fold one older page in.
    pub fn append(&mut self, page: Self) {
        let known: BTreeSet<(String, String)> = self
            .rows
            .iter()
            .map(|row| (row.provider.to_string(), row.id.clone()))
            .collect();
        self.rows.extend(
            page.rows
                .into_iter()
                .filter(|row| !known.contains(&(row.provider.to_string(), row.id.clone()))),
        );
        self.next = page.next;
        self.truncated |= page.truncated;
    }

    /// "12 conversations", or "50+" while the hub has more.
    pub fn count(&self) -> String {
        let n = self.rows.len();
        format!(
            "{n}{} {}",
            if self.next.is_some() { "+" } else { "" },
            if n == 1 && self.next.is_none() {
                "conversation"
            } else {
                "conversations"
            }
        )
    }
}

/// A `sessions.outside` reply with the search it answers, so a late one is
/// never shown for another. `None` for anything that is not one.
pub fn outside_page(reply: Value, query: &str) -> Option<Value> {
    reply.get("conversations")?.as_array()?;
    Some(json!({"query": query, "page": reply}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requests::Reply;

    fn page(ids: &[&str], next: Option<&str>) -> OutsideList {
        let rows: Vec<Value> = ids
            .iter()
            .map(|id| json!({"provider":"claude","id":id,"cwd":"/w","title":"T","updatedAt":5,"folderExists":true}))
            .collect();
        let reply = json!({"conversations": rows, "next": next, "truncated": false});
        OutsideList::parse(&outside_page(reply, "q").unwrap()).unwrap()
    }

    #[test]
    fn pages_join_without_repeating_a_conversation() {
        let mut list = page(&["a", "b"], Some("5:claude:b"));
        assert_eq!(list.count(), "2+ conversations");
        list.append(page(&["b", "c"], None));
        let ids: Vec<&str> = list.rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!((list.next.as_deref(), list.query.as_str()), (None, "q"));
        assert_eq!(list.count(), "3 conversations");
        assert_eq!(page(&["a"], None).count(), "1 conversation");
    }

    #[test]
    fn another_shape_is_no_answer() {
        assert_eq!(outside_page(json!({"ok": false}), ""), None);
        assert_eq!(OutsideList::parse(&json!({"query": ""})), None);
        // A row that cannot be named cannot be continued either.
        let reply = json!({"conversations": [{"provider":"claude","title":"x"}]});
        let list = OutsideList::parse(&outside_page(reply, "").unwrap()).unwrap();
        assert!(list.rows.is_empty());
    }
}
