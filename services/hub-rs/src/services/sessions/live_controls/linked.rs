//! `sessions.search` and `sessions.history` over the linked machines as well.
//!
//! A client asks this machine first, which answers at once and names the
//! others; where there are any it asks again with `linked: true`. Then every
//! connected machine is asked the same, at the same time, and what comes within
//! [`WAIT`] is one list: a match or row of another machine has its name in
//! `hub`, and `machines` says how each of them went. One that is off or slow is
//! only named there; if it answered a page before, it is asked again with the
//! next ones. One that was unlinked in between is named with the rest of them.
//! An older release has a search that only looks at a part of what there is:
//! what it finds is listed, and it is named as well.
//!
//! `next` of such a list has where each machine goes on. A machine only answers
//! for itself (federation is one hop), so nothing is asked twice.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use anyhow::{Result, ensure};
use futures_util::future::join_all;
use serde_json::{Value, json};
use workspacer_kernel::search_text::{Words, fold, rank};

use crate::federation::Routes;
use crate::runtime::Caller;

/// How long another machine may take, so that a slow one holds up nobody.
const WAIT: Duration = Duration::from_millis(2500);

/// Whether `caller` may ask other machines through this hub, as the broker
/// decides it for `hub:<name>/<method>`.
pub(super) fn may_ask(caller: &Caller) -> bool {
    !caller.federated && caller.plugin_id.is_empty()
}

/// The other machines, none of them asked: what a client that did not say
/// `linked` gets to know.
pub(super) fn unasked(routes: Option<&Routes>) -> Vec<Value> {
    let peers = routes.map(Routes::peers).unwrap_or_default();
    let peers = peers.into_iter();
    peers
        .map(|peer| json!({"hub": peer.name, "state": "unasked"}))
        .collect()
}

/// Where each machine goes on; this one has no name. `""` is its beginning. One
/// that did not answer has a [`MISS`] before that for each time. After the first
/// page, or [`MISSES`] others, it is [`GONE`], with its state: named with every
/// page, and not asked again, or who asks for page after page never ends.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Cursors {
    at: BTreeMap<String, String>,
    /// Whether any of them has more.
    more: bool,
}

const MISS: char = '~';
const MISSES: usize = 3;
const GONE: char = '!';

impl Cursors {
    /// `None`: from the beginning, everywhere.
    pub(super) fn parse(method: &str, cursor: &Value) -> Result<Option<Self>> {
        let text = match cursor {
            Value::Null => return Ok(None),
            Value::String(text) if text.is_empty() => return Ok(None),
            Value::String(text) if text.len() <= 16 * 1024 => text,
            _ => anyhow::bail!("{method}: invalid cursor"),
        };
        let at =
            serde_json::from_str(text).map_err(|_| anyhow::anyhow!("{method}: invalid cursor"))?;
        Ok(Some(Self { at, more: true }))
    }

    fn go_on(&mut self, page: &Page, from: String) {
        self.at.insert(page.hub.clone(), from);
        self.more = true;
    }

    fn text(&self) -> Option<String> {
        self.more.then(|| json!(self.at).to_string())
    }
}

/// What one machine answered.
struct Page {
    hub: String,
    from: String,
    reply: Value,
}

/// What the machines answered.
struct Answers {
    pages: Vec<Page>,
    machines: Vec<Value>,
    /// Where those go on that did not answer.
    next: Cursors,
}

/// Ask this machine (`home`, with its cursor) and the others.
async fn ask<F>(
    routes: Option<&Routes>,
    method: &'static str,
    params: &Value,
    from: Option<Cursors>,
    home: impl FnOnce(String) -> F,
) -> Result<Answers>
where
    F: Future<Output = Result<Value>>,
{
    let on = |hub: &str| match &from {
        None => Some(String::new()),
        Some(from) => from.at.get(hub).cloned(),
    };
    let home = async {
        match on("") {
            Some(from) => home(from.clone()).await.map(|reply| Some((from, reply))),
            None => Ok(None),
        }
    };
    let peers = routes.map(Routes::peers).unwrap_or_default();
    let linked: HashSet<_> = peers.iter().map(|peer| peer.name.clone()).collect();
    let others = join_all(peers.into_iter().filter_map(|peer| {
        let from = on(&peer.name)?;
        if from.starts_with(GONE) {
            return None;
        }
        let place = from.trim_start_matches(MISS).to_owned();
        let missed = from.len() - place.len();
        let mut params = params.clone();
        if !place.is_empty() {
            params["cursor"] = place.clone().into();
        }
        Some(async move {
            if !peer.connected {
                return (peer.name, place, Err((missed, "off", None)));
            }
            let routes = routes.expect("a peer has a route");
            let asked = routes.forward(&peer.name, method, params);
            let answer = match tokio::time::timeout(WAIT, asked).await {
                Ok(Ok(reply)) => Ok(reply),
                Ok(Err(error)) => {
                    let why = error.to_string();
                    // It has no such method.
                    let old = why.contains("no provider for");
                    let state = if old { "old" } else { "failed" };
                    Err((missed, state, Some(why)))
                }
                Err(_) => Err((missed, "slow", None)),
            };
            (peer.name, place, answer)
        })
    }));
    let (home, others) = tokio::join!(home, others);
    let mut pages = Vec::new();
    if let Some((from, reply)) = home? {
        pages.push(Page {
            hub: String::new(),
            from,
            reply,
        });
    }
    let (mut machines, mut next) = (Vec::new(), Cursors::default());
    let is_first = from.is_none();
    for (hub, at) in from.iter().flat_map(|from| &from.at) {
        let is_linked = hub.is_empty() || linked.contains(hub);
        let gone = at.strip_prefix(GONE);
        if let Some(state) = gone.or((!is_linked).then_some("unlinked")) {
            machines.push(json!({"hub": hub, "state": state}));
            next.at.insert(hub.clone(), format!("{GONE}{state}"));
        }
    }
    for (hub, from, answer) in others {
        let mut machine = json!({"hub": hub});
        match answer {
            Ok(reply) => {
                machine["state"] = "ok".into();
                if !reply["incomplete"].is_null() {
                    machine["incomplete"] = reply["incomplete"].clone();
                }
                pages.push(Page { hub, from, reply });
            }
            Err((missed, state, why)) => {
                machine["state"] = state.into();
                if let Some(why) = why {
                    machine["error"] = why.into();
                }
                let is_gone = is_first || missed + 1 == MISSES;
                next.more |= !is_gone;
                let at = if is_gone {
                    format!("{GONE}{state}")
                } else {
                    format!("{}{from}", MISS.to_string().repeat(missed + 1))
                };
                next.at.insert(hub, at);
            }
        }
        machines.push(machine);
    }
    Ok(Answers {
        pages,
        machines,
        next,
    })
}

/// The objects of `page[list]`, each with its machine's name.
fn named(page: &mut Page, list: &str) -> Vec<Value> {
    let rows = match page.reply[list].take() {
        Value::Array(rows) => rows,
        _ => Vec::new(),
    };
    let rows = rows.into_iter().filter(Value::is_object);
    rows.map(|mut row| {
        if !page.hub.is_empty() {
            row["hub"] = page.hub.clone().into();
        }
        row
    })
    .collect()
}

/// Whether somebody said `hit`, or it is what is attached to a session. An older
/// release also finds what tools were given and answered.
fn is_said(hit: &Value) -> bool {
    matches!(
        hit["kind"].as_str(),
        Some("user" | "assistant" | "reference")
    )
}

/// Leave `limit` matches in the answer of one machine.
pub(super) fn cut(reply: &mut Value, limit: usize) {
    let Some(hits) = reply["results"].as_array_mut() else {
        return;
    };
    if hits.len() <= limit {
        return;
    }
    hits.truncate(limit);
    let next = hits.last().map(|hit| hit["cursor"].clone());
    reply["truncated"] = true.into();
    reply["next"] = next.unwrap_or_default();
}

/// The best matches of every machine first, `limit` of them.
pub(super) async fn search<F>(
    routes: Option<&Routes>,
    params: Value,
    limit: usize,
    from: Option<Cursors>,
    home: impl FnOnce(String) -> F,
) -> Result<Value>
where
    F: Future<Output = Result<Value>>,
{
    let method = workspacer_kernel::methods::SESSIONS_SEARCH;
    let Answers {
        mut pages,
        mut machines,
        mut next,
    } = ask(routes, method, &params, from, home).await?;
    let words = Words::new(params["query"].as_str().unwrap_or_default());
    let now = chrono::Utc::now();
    // What is attached to a session comes first, as on one machine.
    let order = |hit: &Value| {
        if hit["kind"] == "reference" {
            return f64::INFINITY;
        }
        hit["rank"].as_f64().unwrap_or_else(|| {
            // An older release does not say how good it is.
            let at = hit["timestamp"].as_str();
            let at = at.and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
            let days = at.map_or(365.0, |at| {
                (now - at.to_utc()).num_minutes() as f64 / 1440.0
            });
            let snippet = fold(hit["snippet"].as_str().unwrap_or_default());
            rank(words.quality(&snippet), days)
        })
    };
    let mut hits = Vec::new();
    for (ix, page) in pages.iter_mut().enumerate() {
        let found = named(page, "results").into_iter().filter(is_said);
        hits.extend(found.map(|hit| (order(&hit), ix, hit)));
    }
    hits.sort_by(|a, b| b.0.total_cmp(&a.0));
    let left = hits.split_off(limit.min(hits.len()));
    let mut reply = json!({"query": params["query"]});
    let mut truncated = false;
    for (ix, page) in pages.iter_mut().enumerate() {
        // Every release since has it.
        let is_old = !page.hub.is_empty() && page.reply["machines"].is_null();
        if page.hub.is_empty() {
            if !page.reply["incomplete"].is_null() {
                reply["incomplete"] = page.reply["incomplete"].take();
            }
        } else if is_old {
            let machine = machines.iter_mut().find(|m| m["hub"] == page.hub);
            machine.expect("it answered")["state"] = "partly".into();
        }
        let is_whole = !left.iter().any(|(_, of, _)| *of == ix);
        truncated |= !is_whole || page.reply["truncated"] == true;
        if is_whole {
            if let Some(more) = page.reply["next"].as_str().map(str::to_owned) {
                next.go_on(page, more);
            }
        } else if !is_old {
            // After the last one shown.
            let last = hits.iter().rev().find(|(_, of, _)| *of == ix);
            // None was: from where it began, which holds when that was. One that
            // starts anew puts what is said meanwhile before what is to come.
            // (That place is after the references, if the page has any.)
            let has_references =
                { left.iter() }.any(|(_, of, hit)| *of == ix && hit["kind"] == "reference");
            let began = page.reply["from"].as_str().filter(|_| !has_references);
            let from = last.and_then(|(_, _, hit)| hit["cursor"].as_str());
            let from = from.or(began).unwrap_or(&page.from);
            next.go_on(page, from.to_owned());
        }
    }
    reply["machines"] = machines.into();
    let hits = hits.into_iter().map(|(_, _, mut hit)| {
        if let Some(hit) = hit.as_object_mut() {
            hit.remove("cursor");
        }
        hit
    });
    reply["results"] = hits.collect();
    let next = next.text();
    reply["truncated"] = (truncated || next.is_some()).into();
    if let Some(next) = next {
        reply["next"] = next.into();
    }
    Ok(reply)
}

/// The sessions of every machine, the ones used last first, `limit` of them. A
/// machine's rows that are older than the last one of another with more come
/// with a later page, so that no page has something newer than the one before.
pub(super) async fn history<F>(
    routes: Option<&Routes>,
    params: Value,
    limit: usize,
    from: Option<Cursors>,
    home: impl FnOnce(String) -> F,
) -> Result<Value>
where
    F: Future<Output = Result<Value>>,
{
    let method = workspacer_kernel::methods::SESSIONS_HISTORY;
    let Answers {
        mut pages,
        machines,
        mut next,
    } = ask(routes, method, &params, from, home).await?;
    // Seconds: within one, a machine has an order of its own, and its cursors
    // are places in that.
    let at = |row: &Value| row["updatedAt"].as_i64().unwrap_or(0).div_euclid(1000);
    let mut rows = Vec::new();
    let mut until = i64::MIN;
    let mut counts = Vec::new();
    for (ix, page) in pages.iter_mut().enumerate() {
        let of_page = named(page, "sessions");
        if page.reply["next"].is_string() {
            until = until.max(of_page.last().map_or(i64::MIN, at));
        }
        counts.push(of_page.len());
        rows.extend(of_page.into_iter().map(|row| (ix, row)));
    }
    rows.sort_by_key(|(_, row)| Reverse(at(row)));
    let shown = rows.iter().take_while(|(_, row)| at(row) >= until);
    rows.truncate(shown.count().min(limit));
    for (ix, page) in pages.iter().enumerate() {
        let of_page = || rows.iter().filter(|(of, _)| *of == ix);
        let from = if of_page().count() == counts[ix] {
            page.reply["next"].as_str().map(str::to_owned)
        } else {
            let last = of_page().next_back().map(|(_, row)| {
                let id = row["sessionId"].as_str().unwrap_or_default();
                format!("{}:{id}", at(row))
            });
            Some(last.unwrap_or_else(|| page.from.clone()))
        };
        if let Some(from) = from {
            next.go_on(page, from);
        }
    }
    let rows: Vec<Value> = rows.into_iter().map(|(_, row)| row).collect();
    let mut reply = json!({"sessions": rows, "machines": machines});
    if let Some(next) = next.text() {
        reply["next"] = next.into();
    }
    Ok(reply)
}

/// `linked` of the params, checked.
pub(super) fn asked(method: &str, linked: &Value) -> Result<bool> {
    ensure!(
        linked.is_null() || linked.is_boolean(),
        "{method}: linked must be true or false"
    );
    Ok(linked == true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_names_each_machine_that_has_more() {
        let method = "sessions.search";
        let mut some = Cursors::default();
        // It was off from the start: that alone is nothing to page to.
        some.at.insert("barn".into(), "!off".into());
        assert_eq!(some.text(), None);
        some.at.insert(String::new(), "1.2.30".into());
        some.more = true;
        let text = some.text().unwrap();
        assert_eq!(Cursors::parse(method, &json!(text)).unwrap(), Some(some));
        for start in [Value::Null, json!("")] {
            assert_eq!(Cursors::parse(method, &start).unwrap(), None);
        }
        for bad in [json!(1), json!("1.2.3"), json!("[]"), json!(r#"{"a":1}"#)] {
            assert!(Cursors::parse(method, &bad).is_err(), "{bad}");
        }
    }
}
