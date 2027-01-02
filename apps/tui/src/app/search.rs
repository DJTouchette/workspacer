//! Search in chats (`<leader>/`): what was said in any session, stopped ones
//! and linked machines' too, as the hub finds it (`sessions.search`). Enter
//! opens the chat at the message.

use std::time::Duration;

use serde_json::{json, Value};
use tokio::task::JoinHandle;
use workspacer_kernel::linked::Reach;
use workspacer_kernel::search_text::{fold, Words, TOO_SHORT};
use workspacer_kernel::HostName;

use crossterm::event::{KeyCode, KeyEvent};

use super::*;
use crate::types::Place;

/// Matches asked for: more than fit on a screen.
const LIMIT: usize = 100;
/// Pause in typing before the hub is asked.
const DEBOUNCE: Duration = Duration::from_millis(200);
/// Lines of a transcript looked at together for the message of a match.
const NEAR_LINES: usize = 6;

/// Between a session and its subagent, in the id of a row that shows the
/// subagent's chat. No session's id has it.
const SUBAGENT: char = '\0';

/// The session and the subagent whose chat the row `id` shows, if it does.
pub fn subagent(id: &str) -> Option<(&str, &str)> {
    id.split_once(SUBAGENT)
}

/// One message found.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    /// The row that shows its chat; a [`subagent`]'s is one of its own.
    pub session_id: String,
    /// The linked machine it is on.
    pub hub: Option<HostName>,
    /// The session's name, or its folder.
    pub name: String,
    pub snippet: String,
    /// Its place in the chat (a conversation item's `seq`), and that item, as
    /// a read names it. An older machine names none.
    pub seq: u64,
    pub item: Option<u64>,
    /// Its chat has more matches than are listed.
    pub more: bool,
    cwd: String,
}

/// State of the search modal.
#[derive(Default)]
pub struct SearchState {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub selected: usize,
    /// What was not searched, or why nothing was.
    pub note: Option<String>,
    /// The question on its way; a newer one stops it.
    asking: Option<JoinHandle<()>>,
}

impl SearchState {
    pub fn searching(&self) -> bool {
        self.asking.is_some()
    }

    pub fn chosen(&self) -> Option<&SearchHit> {
        self.hits.get(self.selected)
    }

    fn stop(&mut self) {
        if let Some(asking) = self.asking.take() {
            asking.abort();
        }
    }
}

impl Drop for SearchState {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A match that was opened, until its message is on the screen.
#[derive(Debug, Clone)]
pub struct Landing {
    hit: SearchHit,
    query: Words,
    /// The chat holds the message: the next draw goes there.
    pub ready: bool,
    /// Where, if the read named it.
    pub place: Option<Place>,
}

impl Landing {
    /// The line where the message shows the words, as it is drawn: wrapped,
    /// and without its markup.
    pub fn line(&self, lines: &[String]) -> Option<usize> {
        let folded: Vec<String> = lines.iter().map(|line| fold(line)).collect();
        let text = fold(&self.hit.snippet);
        let bare = |word: &str| word.trim_matches(|c: char| !c.is_alphanumeric()).to_owned();
        let said: Vec<String> = text.split_whitespace().map(bare).collect();
        let about = |at: usize| folded[at..(at + NEAR_LINES).min(folded.len())].join(" ");
        let score = |at: usize| {
            let near = about(at);
            let said = said.iter().filter(|w| !w.is_empty() && near.contains(*w));
            said.count() + usize::from(self.query.all_in(&near)) * 1000
        };
        // The last of equals, so the window begins at the message itself.
        let (best, at) = (0..folded.len()).map(|at| (score(at), at)).max()?;
        (best > 0).then_some(at)
    }
}

fn hits_of(reply: &Value) -> Vec<SearchHit> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let rows = reply["results"].as_array().into_iter().flatten();
    rows.filter_map(|row| {
        let session_id = row["session_id"].as_str().filter(|id| !id.is_empty())?;
        let (title, cwd) = (text(&row["title"]), text(&row["cwd"]));
        let folder = cwd.rsplit(['/', '\\']).next().unwrap_or_default();
        let mut name = if title.is_empty() {
            folder.into()
        } else {
            title
        };
        let mut session_id = session_id.to_owned();
        if let Some(agent) = row["agent_id"].as_str().filter(|id| !id.is_empty()) {
            session_id = format!("{session_id}{SUBAGENT}{agent}");
            name = format!("subagent of {name}");
        }
        Some(SearchHit {
            session_id,
            hub: row["hub"].as_str().map(HostName::from),
            name,
            snippet: text(&row["snippet"]),
            seq: row["seq"].as_u64().unwrap_or(0),
            item: row["item"].as_u64(),
            more: row["more"] == true,
            cwd,
        })
    })
    .collect()
}

/// This machine's matches, then with those of the linked ones.
async fn ask(cm: Claudemon, tx: UnboundedSender<AppMsg>, query: String) {
    tokio::time::sleep(DEBOUNCE).await;
    let first = cm.search(&query, LIMIT, false).await;
    let more = first.as_ref().is_ok_and(|reply| Reach::of(reply).unasked());
    let say = |reply: anyhow::Result<Value>, last| {
        let reply = reply.map_err(|error| error.to_string());
        let _ = tx.send(AppMsg::Searched {
            query: query.clone(),
            reply: Box::new(reply),
            last,
        });
    };
    say(first, !more);
    if more {
        say(cm.search(&query, LIMIT, true).await, true);
    }
}

impl App {
    pub(in crate::app) fn open_search(&mut self) {
        self.search = Some(SearchState::default());
    }

    /// The query changed: ask once typing pauses.
    pub(in crate::app) fn search_typed(&mut self) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        search.stop();
        search.note = None;
        let query = search.query.trim().to_owned();
        // Of two that are not enough, such as `#1`, the hub knows a ticket.
        if query.chars().count() < 2 && !Words::new(&query).is_enough() {
            search.hits.clear();
            search.selected = 0;
            search.note = (!query.is_empty()).then(|| TOO_SHORT.to_owned());
            return;
        }
        let (cm, tx) = (self.claudemon.clone(), self.tx.clone());
        search.asking = Some(tokio::spawn(ask(cm, tx, query)));
    }

    /// An answer; one to an older query is dropped.
    pub(in crate::app) fn searched(
        &mut self,
        query: &str,
        reply: Result<Value, String>,
        last: bool,
    ) {
        let search = self.search.as_mut();
        let Some(search) = search.filter(|search| search.query.trim() == query) else {
            return;
        };
        if last {
            search.asking = None;
        }
        match reply {
            Ok(reply) => {
                let chosen = search.chosen().cloned();
                search.hits = hits_of(&reply);
                // The selection stays on its match when more come in.
                let at = search
                    .hits
                    .iter()
                    .position(|hit| Some(hit) == chosen.as_ref());
                search.selected = at.unwrap_or(0);
                search.note = Reach::of(&reply).missing("searched");
            }
            Err(error) => search.note = Some(format!("could not search: {error}")),
        }
    }

    pub(in crate::app) fn handle_search_key(&mut self, key: KeyEvent) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.search = None,
            KeyCode::Enter => {
                if let Some(hit) = search.chosen().cloned() {
                    let query = Words::new(&search.query);
                    self.search = None;
                    self.open_hit(hit, query);
                }
            }
            KeyCode::Down => {
                search.selected = (search.selected + 1).min(search.hits.len().saturating_sub(1));
            }
            KeyCode::Up => search.selected = search.selected.saturating_sub(1),
            KeyCode::Backspace => {
                search.query.pop();
                self.search_typed();
            }
            KeyCode::Char(c) => {
                search.query.push(c);
                self.search_typed();
            }
            _ => {}
        }
    }

    /// Show the chat of `hit`, at its message once that is read.
    fn open_hit(&mut self, hit: SearchHit, query: Words) {
        let id = hit.session_id.clone();
        let hub = hit.hub.clone();
        if !self.all_agents.iter().any(|a| a.session_id == id) {
            self.show_past(&hit);
        }
        self.landing = Some(Landing {
            hit,
            query,
            ready: false,
            place: None,
        });
        self.open_session_transcript(id.clone());
        // What else is known of it, such as who can resume it.
        if subagent(&id).is_none() && self.past.iter().any(|a| a.session_id == id) {
            let (cm, tx) = (self.claudemon.clone(), self.tx.clone());
            tokio::spawn(async move {
                if let Some(row) = cm.past_session(&id, hub.as_ref()).await {
                    let _ = tx.send(AppMsg::PastSession(Box::new(row)));
                }
            });
        }
    }

    /// List a stopped session that is in no list, or a subagent, as long as
    /// the app runs.
    fn show_past(&mut self, hit: &SearchHit) {
        let row = json!({
            "sessionId": hit.session_id, "cwd": hit.cwd, "name": hit.name,
            "status": "ended", "mode": "stopped", "transport": "stream",
        });
        let row = match &hit.hub {
            Some(hub) => crate::federation::agent_from_snapshot(hub.as_str(), &row),
            None => crate::federation::local_agent(&row),
        };
        let Some(row) = row else { return };
        self.seen_live.insert(row.session_id.clone());
        self.past.push(row);
        self.fold_fleet();
    }

    /// The history's row for a session [`App::show_past`] listed.
    pub(in crate::app) fn past_session(&mut self, row: Agent) {
        let held = self
            .past
            .iter_mut()
            .find(|a| a.session_id == row.session_id);
        if let Some(held) = held.filter(|_| row.is_stopped()) {
            *held = row;
            self.fold_fleet();
        }
    }

    /// A session [`App::show_past`] listed was deleted from History since it
    /// was found: there is nothing to show, and nothing to resume.
    pub(in crate::app) fn forget_past(&mut self, session_id: &str) -> bool {
        let Some(at) = self.past.iter().position(|a| a.session_id == session_id) else {
            return false;
        };
        self.past.remove(at);
        self.landing = None;
        if self.chat_session_id().as_deref() == Some(session_id) {
            self.close_chat();
        }
        self.fold_fleet();
        self.set_toast("This session was deleted from History");
        true
    }

    /// A chat was read again, which an agent at work brings about: the message
    /// that was opened is at another line now, or above what was read.
    pub(in crate::app) fn stay_landed(&mut self, session_id: &str) {
        let scroll = self.chat_scroll;
        let stands = |landed: &mut (Landing, usize)| {
            landed.0.hit.session_id == session_id && landed.1 == scroll
        };
        if self.landing.is_some() || self.chat_follow {
            return;
        }
        if let Some((landing, _)) = self.landed.take_if(stands) {
            self.landing = Some(Landing {
                ready: false,
                ..landing
            });
        }
    }

    /// A chat was read: show the match opened in it, or read further back. What
    /// was held before that read may go with it.
    pub(in crate::app) fn seek_landing(&mut self, session_id: &str, snapshot: &Value) {
        let Some(landing) = self.landing.as_ref() else {
            return;
        };
        if landing.hit.session_id != session_id {
            return;
        }
        let Some(fold) = self.folds.get(session_id) else {
            return;
        };
        let Some((first, last)) = fold.window() else {
            return;
        };
        let seq = landing.hit.seq;
        if seq == 0 || first <= seq || !self.chat_has_older() {
            let item = landing.hit.item;
            let place = item.and_then(|item| fold.place_in(snapshot, item));
            if let Some(landing) = self.landing.as_mut() {
                (landing.ready, landing.place) = (true, place);
            }
        } else if !self.read_back_to(
            session_id,
            // With room for what is said before the next read.
            last.saturating_sub(seq) as usize + CONVERSATION_PAGE,
        ) {
            self.landing = None;
            self.set_toast("That message is further back than this view reads");
        }
    }
}
