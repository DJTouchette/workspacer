//! `sessions.search` and `sessions.history` over the linked machines as well.
//!
//! A client asks this machine first, which answers at once and names the
//! others; where there are any it asks again with `linked: true`. Then every
//! connected machine is asked the same, at the same time, and what comes within
//! [`WAIT`] is one list: a match or row of another machine has its name in
//! `hub`, and `machines` says how each of them went. One that is off, slow or
//! of an older release is only named there.
//!
//! `next` of such a list has where each machine goes on. A machine only answers
//! for itself (federation is one hop), so nothing is asked twice.

use std::cmp::Reverse;
use std::collections::BTreeMap;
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

/// Where each machine goes on; this one has no name.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Cursors(BTreeMap<String, String>);

impl Cursors {
    /// `None`: from the beginning, everywhere.
    pub(super) fn parse(method: &str, cursor: &Value) -> Result<Option<Self>> {
        let text = match cursor {
            Value::Null => return Ok(None),
            Value::String(text) if text.is_empty() => return Ok(None),
            Value::String(text) if text.len() <= 16 * 1024 => text,
            _ => anyhow::bail!("{method}: invalid cursor"),
        };
        let cursors = serde_json::from_str(text);
        Ok(Some(Self(cursors.map_err(|_| {
            anyhow::anyhow!("{method}: invalid cursor")
        })?)))
    }

    fn text(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| json!(self.0).to_string())
    }
}

/// What one machine answered.
struct Page {
    hub: String,
    from: String,
    reply: Value,
}

/// Ask this machine (`home`, with its cursor) and the others.
async fn ask<F>(
    routes: Option<&Routes>,
    method: &'static str,
    params: &Value,
    from: Option<Cursors>,
    home: impl FnOnce(String) -> F,
) -> Result<(Vec<Page>, Vec<Value>)>
where
    F: Future<Output = Result<Value>>,
{
    let on = |hub: &str| match &from {
        None => Some(String::new()),
        Some(from) => from.0.get(hub).cloned(),
    };
    let home = async {
        match on("") {
            Some(from) => home(from.clone()).await.map(|reply| Some((from, reply))),
            None => Ok(None),
        }
    };
    let peers = routes.map(Routes::peers).unwrap_or_default();
    let others = join_all(peers.into_iter().filter_map(|peer| {
        let from = on(&peer.name)?;
        let mut params = params.clone();
        if !from.is_empty() {
            params["cursor"] = from.clone().into();
        }
        Some(async move {
            if !peer.connected {
                return (peer.name, from, Err(("off", None)));
            }
            let routes = routes.expect("a peer has a route");
            let asked = routes.forward(&peer.name, method, params);
            let answer = match tokio::time::timeout(WAIT, asked).await {
                Ok(Ok(reply)) => Ok(reply),
                Ok(Err(error)) => {
                    let why = error.to_string();
                    // It has no such method.
                    let old = why.contains("no provider for");
                    Err((if old { "old" } else { "failed" }, Some(why)))
                }
                Err(_) => Err(("slow", None)),
            };
            (peer.name, from, answer)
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
    let mut machines = Vec::new();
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
            Err((state, why)) => {
                machine["state"] = state.into();
                if let Some(why) = why {
                    machine["error"] = why.into();
                }
            }
        }
        machines.push(machine);
    }
    Ok((pages, machines))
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

/// The best matches of every machine first. Each has as many as was asked for.
pub(super) async fn search<F>(
    routes: Option<&Routes>,
    params: Value,
    from: Option<Cursors>,
    home: impl FnOnce(String) -> F,
) -> Result<Value>
where
    F: Future<Output = Result<Value>>,
{
    let method = workspacer_kernel::methods::SESSIONS_SEARCH;
    let (mut pages, machines) = ask(routes, method, &params, from, home).await?;
    let words = Words::new(params["query"].as_str().unwrap_or_default());
    let now = chrono::Utc::now();
    let (mut hits, mut next) = (Vec::new(), Cursors::default());
    let mut reply = json!({"query": params["query"], "machines": machines});
    for page in &mut pages {
        if let Some(more) = page.reply["next"].as_str() {
            next.0.insert(page.hub.clone(), more.to_owned());
        }
        if page.hub.is_empty() && !page.reply["incomplete"].is_null() {
            reply["incomplete"] = page.reply["incomplete"].take();
        }
        hits.extend(named(page, "results"));
    }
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
    let mut hits: Vec<_> = hits.into_iter().map(|hit| (order(&hit), hit)).collect();
    hits.sort_by(|a, b| b.0.total_cmp(&a.0));
    reply["results"] = hits.into_iter().map(|(_, hit)| hit).collect();
    let next = next.text();
    reply["truncated"] = next.is_some().into();
    if let Some(next) = next {
        reply["next"] = next.into();
    }
    Ok(reply)
}

/// The sessions of every machine, the ones used last first. A machine's rows
/// that are older than the last one of another with more come with a later page,
/// so that no page has something newer than the one before.
pub(super) async fn history<F>(
    routes: Option<&Routes>,
    params: Value,
    from: Option<Cursors>,
    home: impl FnOnce(String) -> F,
) -> Result<Value>
where
    F: Future<Output = Result<Value>>,
{
    let method = workspacer_kernel::methods::SESSIONS_HISTORY;
    let (mut pages, machines) = ask(routes, method, &params, from, home).await?;
    let at = |row: &Value| row["updatedAt"].as_i64().unwrap_or(0);
    let mut lists: Vec<_> = { pages.iter_mut() }
        .map(|page| named(page, "sessions"))
        .collect();
    let more = |page: &Page| page.reply["next"].as_str().map(str::to_owned);
    let ends = pages
        .iter()
        .zip(&lists)
        .filter(|(page, _)| more(page).is_some());
    let until = ends.filter_map(|(_, rows)| rows.last().map(at)).max();
    let until = until.unwrap_or(i64::MIN);
    let mut next = Cursors::default();
    for (page, rows) in pages.iter().zip(&mut lists) {
        let all = rows.len();
        // In the order the machine has them, which its cursors are places in.
        let shown = rows.iter().take_while(|row| at(row) >= until).count();
        rows.truncate(shown);
        let from = if shown == all {
            more(page)
        } else {
            let last = rows.last().map(|row| {
                let id = row["sessionId"].as_str().unwrap_or_default();
                format!("{}:{id}", at(row).div_euclid(1000))
            });
            Some(last.unwrap_or_else(|| page.from.clone()))
        };
        next.0.extend(from.map(|from| (page.hub.clone(), from)));
    }
    let mut rows: Vec<_> = lists.into_iter().flatten().collect();
    rows.sort_by_key(|row| Reverse(at(row)));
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
        assert_eq!(some.text(), None);
        some.0.insert(String::new(), "1.2.30".into());
        some.0.insert("studio".into(), "9.9.0".into());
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
