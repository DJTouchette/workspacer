use serde_json::{Value, json};
use workspacer_kernel::{
    chat_item::{Pieces, ends_reply},
    methods,
    turn::TurnEnd,
};

use crate::client::Client;

/// Say in `reply`, the last message of `session` that `method` read, when it
/// is that of a turn whose work is not done, and why.
pub(super) async fn fell_short(client: &Client, method: &str, session: &Value, reply: &mut Value) {
    let hub = method.strip_suffix(methods::SESSIONS_CONVERSATION);
    let read = format!("{}{}", hub.unwrap_or(""), methods::SESSIONS_SNAPSHOT);
    let Ok(row) = client.call(&read, json!({ "sessionId": session })).await else {
        return;
    };
    if let Some(turn) = TurnEnd::read(&row["lastTurn"]).filter(|turn| turn.outcome.fell_short()) {
        reply["turnFailed"] = turn.why().into();
    }
}

/// How many items `kinds` answers with when nobody says.
const OF_KINDS: u64 = 50;

/// A read of only some kinds of item.
#[derive(Debug, PartialEq)]
pub(super) struct OfKinds {
    kinds: Vec<String>,
    limit: u64,
    before: Option<u64>,
}

/// The `kinds` that `params` ask for, checked. Their `limit` is [`OF_KINDS`]
/// unless there is one.
pub(super) fn of_kinds(params: &mut Value) -> Result<Option<OfKinds>, String> {
    let Some(kinds) = params["kinds"].as_array() else {
        return Ok(None);
    };
    let kinds: Vec<String> = kinds
        .iter()
        .filter_map(|kind| kind.as_str().map(str::to_owned))
        .collect();
    for kind in &kinds {
        super::chat_schema::known(kind)?;
    }
    if params["lastMessage"] == true || params["textOnly"] == true {
        return Err("give either kinds, or lastMessage or textOnly".into());
    }
    let limit = params["limit"].as_u64().unwrap_or(OF_KINDS);
    params["limit"] = limit.into();
    let before = params["beforeSeq"].as_u64();
    Ok(Some(OfKinds {
        kinds,
        limit,
        before,
    }))
}

impl OfKinds {
    /// The answer, from the reply of an engine. One that predates the filter
    /// does not name the `kinds` and has items of every kind, which are then
    /// sorted out here. Of a subagent's chat it may take no notice of `limit`
    /// and `beforeSeq` either, and sends all there is.
    pub(super) fn answer(&self, value: Value) -> Value {
        let (Some(seq), Some(items)) = (value["seq"].as_u64(), value["items"].as_array()) else {
            return value;
        };
        let filtered = value["kinds"].is_array();
        let wanted = |item: &Value| {
            let kind = stored_kind(item);
            filtered || self.kinds.iter().any(|wanted| wanted == kind)
        };
        let ids = value["item_ids"].as_array();
        let ids = ids.filter(|ids| ids.len() == items.len());
        let found: Vec<usize> = (0..items.len()).filter(|at| wanted(&items[*at])).collect();
        let limit = usize::try_from(self.limit).unwrap_or(usize::MAX);
        let omitted = found.len().saturating_sub(limit);
        let found = &found[omitted..];
        let mut reply =
            json!({"seq":seq,"items":found.iter().map(|at| &items[*at]).collect::<Vec<_>>()});
        if let Some(ids) = ids.filter(|_| !found.is_empty()) {
            reply["item_ids"] = found.iter().map(|at| ids[*at].clone()).collect();
        }
        for why_empty in ["deleted", "never_written"] {
            if value[why_empty] == true {
                reply[why_empty] = true.into();
            }
        }
        if omitted > 0 {
            reply["omittedOlder"] = omitted.into();
        }
        // A subagent's reply gives the place of its first item as `first_seq`.
        let window = &value["window_first_seq"];
        let whole = window.is_u64() && value["first_seq"] == *window;
        let from = window.as_u64().or(value["first_seq"].as_u64());
        // An engine without `item_ids` sends its newest items whatever it is
        // asked, and one that does not name `before` took no notice of that.
        let pages = filtered
            || value["item_ids"].is_array() && (self.before.is_none() || value["before"].is_u64());
        let older = from.filter(|from| *from > 1 && !whole);
        if !pages {
            if self.before.is_some() || older.is_some() || value["older_omitted"] == true {
                reply["note"] = "this session's machine runs an older Workspacer, which sent the newest part of this chat whatever beforeSeq says: older items can be missing. Ask without beforeSeq, and with a larger limit for more of that part.".into();
            }
        } else if items.len() == limit
            && let Some(from) = older.filter(|from| self.before.is_none_or(|before| *from < before))
        {
            reply["olderBeforeSeq"] = from.into();
            if !filtered {
                reply["note"] = "this session's machine runs an older Workspacer, which cannot look for kinds: only this page of the chat was looked through. Go on with beforeSeq set to olderBeforeSeq.".into();
            }
        }
        reply
    }
}

/// Whether `params` ask for the files a session changed instead of its chat.
/// Takes the option out: the method that answers has no such parameter.
pub(super) fn changed_files(params: &mut Value) -> Result<bool, String> {
    let Some(params) = params.as_object_mut() else {
        return Ok(false);
    };
    if params.remove("changedFiles") != Some(Value::Bool(true)) {
        return Ok(false);
    }
    let set = |key: &str| {
        let value = params.get(key);
        value.is_some_and(|value| !matches!(value, Value::Null | Value::Bool(false)))
    };
    if ["kinds", "lastMessage", "textOnly"].into_iter().any(set) {
        return Err("give either changedFiles, or kinds, lastMessage or textOnly".into());
    }
    if params
        .get("agentId")
        .is_some_and(|id| id.as_str().is_some_and(|id| !id.is_empty()))
    {
        return Err("changedFiles is of a whole session. What one subagent edited is in the tool calls of its chat: give agentId with kinds:[\"tool_use\",\"tool_result\"]".into());
    }
    params.remove("agentId");
    Ok(true)
}

/// Say in `value`, a list of no files that `method` gave of an empty chat, when
/// there is no such chat. Fails as a read of the chat does, if it is there but
/// cannot be read.
pub(super) async fn no_files(
    client: &Client,
    method: &str,
    session: &Value,
    value: &mut Value,
) -> anyhow::Result<()> {
    let hub = method.strip_suffix(methods::SESSIONS_CHANGED_FILES);
    let read = format!("{}{}", hub.unwrap_or(""), methods::SESSIONS_CONVERSATION);
    let chat = client
        .call(&read, json!({ "sessionId": session, "limit": 1 }))
        .await?;
    for why_empty in ["deleted", "never_written"] {
        if chat[why_empty] == true {
            value[why_empty] = true.into();
        }
    }
    Ok(())
}

/// Why `method` could not say which files a session changed.
pub(super) fn files_error(method: &str, error: anyhow::Error) -> anyhow::Error {
    let why = error.to_string();
    // Every link may use it where it is known, a view one too.
    let unknown = why.contains("no provider for") || why.contains("outside this token's");
    if method.starts_with("hub:") && unknown {
        return anyhow::anyhow!(
            "this session's machine cannot list the files an agent changed: it runs an older Workspacer, or its sessions cannot be reached now. Its chat may be readable: try without changedFiles"
        );
    }
    error
}

/// Put `note` in `reply`, behind one that is there.
pub(super) fn add_note(reply: &mut Value, note: &str) {
    let Some(reply) = reply.as_object_mut() else {
        return;
    };
    let note = match reply.get("note").and_then(Value::as_str) {
        Some(before) => format!("{before} {note}"),
        None => note.into(),
    };
    reply.insert("note".into(), note.into());
}

/// The kind an item is stored under, which tells apart what is sent as
/// `assistant_text`.
fn stored_kind(item: &Value) -> &str {
    match item["kind"].as_str().unwrap_or("") {
        "assistant_text" if item["notice"] == true => "assistant_notice",
        "assistant_text" if item["questions"].is_array() => "assistant_questions",
        kind => kind,
    }
}

pub(crate) fn reduce(
    value: Value,
    last_message: bool,
    text_only: bool,
    newest: Option<u64>,
) -> Value {
    if !last_message && !text_only {
        return value;
    }
    let Some(seq) = value["seq"].as_u64() else {
        return value;
    };
    let items = match value.get("items") {
        Some(Value::Array(items)) => items.as_slice(),
        None | Some(Value::Null) => &[],
        _ => return value,
    };
    if last_message {
        let (mut blocks, mut pieces) = (Vec::<String>::new(), Pieces::default());
        for item in items.iter().rev() {
            let kind = item["kind"].as_str().unwrap_or("");
            let is_more = pieces.is_more(kind, item["message_id"].as_str());
            match kind {
                // Workspacer's notices are not the agent's words.
                "assistant_text" if item["notice"] == true => (),
                "assistant_text" => {
                    if let Some(text) = item["text"].as_str().filter(|s| !s.is_empty()) {
                        match blocks.last_mut().filter(|_| is_more) {
                            Some(rest) => rest.insert_str(0, text),
                            None => blocks.push(text.to_owned()),
                        }
                    }
                }
                kind if ends_reply(kind) => break,
                // Reasoning, a plan, a board: between the fragments of one reply.
                _ => (),
            }
        }
        if blocks.is_empty() {
            return json!({"seq":seq,"lastMessage":null,"note":"no assistant message in range (the session may not have replied yet, or sinceSeq is past its last reply)"});
        }
        blocks.reverse();
        return json!({"seq":seq,"lastMessage":blocks.join("\n\n")});
    }
    let turns: Vec<_> = items
        .iter()
        .filter(|item| {
            matches!(
                item["kind"].as_str(),
                Some("user_message" | "assistant_text")
            )
        })
        .collect();
    let omitted = match newest.and_then(|newest| usize::try_from(newest).ok()) {
        Some(newest) if newest > 0 => turns.len().saturating_sub(newest),
        _ => 0,
    };
    let mut reply = json!({"seq":seq,"items":&turns[omitted..]});
    if omitted > 0 {
        reply["omittedOlder"] = omitted.into();
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::fleet::{
        lookout::{
            memory::{own_exchanges, said_hash},
            reading::reading,
        },
        wakes::final_turn,
    };
    use crate::services::sessions::service::titles::opening;

    fn asked(params: Value) -> OfKinds {
        of_kinds(&mut params.clone()).unwrap().unwrap()
    }

    #[test]
    fn kinds_are_checked_and_limited() {
        let mut params = json!({"sessionId":"s","kinds":["plan","file"],"beforeSeq":7});
        let kinds = of_kinds(&mut params).unwrap().unwrap();
        assert_eq!(kinds.kinds, ["plan", "file"]);
        assert_eq!((kinds.limit, kinds.before), (50, Some(7)));
        assert_eq!(params["limit"], 50);
        assert_eq!(asked(json!({"kinds":["plan"],"limit":3})).limit, 3);
        assert_eq!(of_kinds(&mut json!({"limit":3})), Ok(None));
        let error = of_kinds(&mut json!({"kinds":["plans"]})).unwrap_err();
        assert!(error.contains("pull_request"), "{error}");
        for both in ["lastMessage", "textOnly"] {
            assert!(of_kinds(&mut json!({"kinds":["plan"],both:true})).is_err());
        }
    }

    #[test]
    fn changed_files_are_asked_for_alone() {
        let mut params =
            json!({"sessionId":"s","changedFiles":true,"sinceSeq":4,"agentId":"","textOnly":false});
        assert_eq!(changed_files(&mut params), Ok(true));
        assert_eq!(params["sinceSeq"], 4);
        assert!(params.get("changedFiles").is_none() && params.get("agentId").is_none());
        let mut params = json!({"changedFiles":false,"textOnly":true,"agentId":"a"});
        assert_eq!(changed_files(&mut params), Ok(false));
        assert_eq!(params, json!({"textOnly":true,"agentId":"a"}));
        for (key, value) in [
            ("kinds", json!(["plan"])),
            ("lastMessage", json!(true)),
            ("textOnly", json!(true)),
            ("agentId", json!("a")),
        ] {
            let error = changed_files(&mut json!({"changedFiles":true,key:value})).unwrap_err();
            assert!(error.contains(key), "{error}");
        }
    }

    #[test]
    fn only_a_linked_machine_is_called_older() {
        let error = || anyhow::anyhow!("no provider for sessions.changedFiles");
        let of = |method| files_error(method, error()).to_string();
        let scope = "not authorized: method \"sessions.changedFiles\" is outside this token's \"view\" scope";
        let scope = files_error("hub:a/sessions.changedFiles", anyhow::anyhow!(scope));
        assert!(scope.to_string().contains("older Workspacer"));
        assert!(of("hub:a/sessions.changedFiles").contains("older Workspacer"));
        assert_eq!(of("sessions.changedFiles"), error().to_string());
        let gone = files_error("hub:a/sessions.changedFiles", anyhow::anyhow!("offline"));
        assert_eq!(gone.to_string(), "offline");
    }

    /// The schema's own names tell every case apart.
    #[test]
    fn an_item_is_known_by_the_kind_it_is_stored_under() {
        let cases = include_str!("../../../../contracts/schemas/chat-item-cases.json");
        let cases: Value = serde_json::from_str(cases).unwrap();
        for case in cases["cases"].as_array().unwrap() {
            assert_eq!(stored_kind(&case["item"]), case["stored"], "{case}");
        }
    }

    #[test]
    fn a_page_of_kinds_says_where_to_go_on() {
        let plan = json!({"kind":"plan","steps":[]});
        let one = asked(json!({"kinds":["plan"],"limit":1}));
        let page = json!({"seq":9,"first_seq":1,"window_first_seq":8,"kinds":["plan"],"items":[plan],"item_ids":[8],"epoch":3});
        assert_eq!(
            one.answer(page.clone()),
            json!({"seq":9,"items":[plan],"item_ids":[8],"olderBeforeSeq":8})
        );
        // A page that is not full is the last, and so is one from the start.
        let two = asked(json!({"kinds":["plan"],"limit":2}));
        assert!(two.answer(page.clone())["olderBeforeSeq"].is_null());
        let mut first = page;
        first["first_seq"] = json!(8);
        assert!(one.answer(first)["olderBeforeSeq"].is_null());
        let gone = json!({"seq":0,"first_seq":0,"kinds":["plan"],"items":[],"item_ids":[],"deleted":true,"never_written":true});
        assert_eq!(
            one.answer(gone),
            json!({"seq":0,"items":[],"deleted":true,"never_written":true}),
            "no chat is not a chat without one"
        );
    }

    #[test]
    fn an_older_engines_answer_is_sorted_out_here() {
        let plan = json!({"kind":"plan","steps":[]});
        let said = json!({"kind":"user_message","text":"go"});
        let two = asked(json!({"kinds":["plan"],"limit":2}));
        let page = json!({"seq":9,"first_seq":1,"window_first_seq":7,"items":[said, plan],"item_ids":[7,8]});
        let old = two.answer(page);
        assert_eq!(old["items"], json!([plan]));
        assert_eq!(old["item_ids"], json!([8]));
        assert_eq!(old["olderBeforeSeq"], 7);
        assert!(old["note"].as_str().unwrap().contains("older Workspacer"));
    }

    /// A subagent's chat from before 0.173: all of it, whatever was asked.
    #[test]
    fn a_machine_that_cannot_page_is_not_paged() {
        let plan = |n: u64| json!({"kind":"plan","steps":[],"updatedAt":n.to_string()});
        let all = json!({"seq":4,"first_seq":1,"items":[plan(1), {"kind":"tool_result"}, plan(3), plan(4)]});
        let two = asked(json!({"kinds":["plan"],"limit":2}));
        assert_eq!(
            two.answer(all.clone()),
            json!({"seq":4,"items":[plan(3), plan(4)],"omittedOlder":1})
        );
        // As many as were asked for, by chance: of the whole chat, or of one
        // that began before what was sent.
        let four = asked(json!({"kinds":["plan"],"limit":4}));
        let once = four.answer(all.clone());
        assert!(once["olderBeforeSeq"].is_null() && once["note"].is_null());
        let mut cut = all.clone();
        cut["first_seq"] = json!(501);
        let once = four.answer(cut);
        assert!(once["olderBeforeSeq"].is_null());
        assert!(once["note"].as_str().unwrap().contains("can be missing"));
        // Nothing is said to be out of reach that a larger limit gives.
        let back = asked(json!({"kinds":["plan"],"limit":2,"beforeSeq":9})).answer(all);
        assert_eq!(back["omittedOlder"], 1);
        assert!(back["olderBeforeSeq"].is_null());
        assert!(back["note"].as_str().unwrap().contains("larger limit"));
    }

    #[test]
    fn a_note_is_put_behind_another() {
        let mut reply = json!({"note":"one."});
        add_note(&mut reply, "two.");
        assert_eq!(reply["note"], "one. two.");
        let mut reply = json!({});
        add_note(&mut reply, "two.");
        assert_eq!(reply["note"], "two.");
    }

    /// The streams of `contracts/schemas/chat-item-cases.json`, each with every
    /// item that can be beside what was said where it has a `*`, and the messages
    /// of the agent's after the user's last one.
    fn streams() -> Vec<(String, Vec<Value>, Vec<String>)> {
        let cases = include_str!("../../../../contracts/schemas/chat-item-cases.json");
        let cases: Value = serde_json::from_str(cases).unwrap();
        let items = cases["cases"].as_array().unwrap().iter();
        let mut beside: Vec<Value> = items
            .map(|case| case["item"].clone())
            .filter(|item| item["link"].is_object())
            .collect();
        beside.extend(cases["unknown"].as_array().unwrap().iter().cloned());
        assert!(beside.len() > 5);
        let mut all = Vec::new();
        for stream in cases["streams"].as_array().unwrap() {
            let says = stream["says"].as_array().unwrap();
            let asked = says.iter().rposition(|said| said["by"] == "user").unwrap();
            let last = says[asked + 1..].iter();
            let last: Vec<_> = last
                .map(|said| said["text"].as_str().unwrap().to_owned())
                .collect();
            for beside in &beside {
                let items = stream["items"].as_array().unwrap().iter();
                let items = items.map(|item| if item["kind"] == "*" { beside } else { item });
                let name = format!("{} {}", stream["name"], beside["kind"]);
                all.push((name, items.cloned().collect(), last.clone()));
            }
        }
        all
    }

    /// Its lines, without the spaces around them.
    fn lines(text: &str) -> Vec<&str> {
        let lines = text.lines().map(str::trim);
        lines.filter(|line| !line.is_empty()).collect()
    }

    #[test]
    fn nothing_beside_a_reply_ends_it_for_any_reader() {
        for (name, items, last) in streams() {
            let chat = json!({"seq": items.len(), "items": items});
            let reply = reduce(chat, true, false, None);
            let reply = reply["lastMessage"].as_str().unwrap_or("");
            let all = last.join("\n\n");
            assert_eq!(lines(reply), lines(&all), "lastMessage: {name}");
            let read = reading(&items, 1, 5);
            assert_eq!(read.exchanges.len(), 1, "{name}");
            let digest = &read.exchanges[0].reply;
            assert_eq!(lines(digest), lines(&all), "digest: {name}");
            let heard = items[0]["text"].as_str().unwrap();
            let heard = [said_hash(heard)].into();
            let own = own_exchanges(&items, &heard);
            assert_eq!(lines(&own[0].reply), lines(&all), "memory: {name}");
            let chat = json!({"seq": items.len(), "items": items});
            let (_, report) = final_turn(Ok(chat.clone()));
            assert_eq!(Some(&report), last.last(), "report: {name}");
            let (_, first) = opening(&chat["items"]);
            assert_eq!(first.as_deref(), Some(last[0].trim()), "title: {name}");
        }
    }

    #[test]
    fn reductions_preserve_sequence_and_only_join_the_final_assistant_run() {
        let value = json!({"seq":42,"items":[{"kind":"assistant_text","text":"old"},{"kind":"tool_result"},{"kind":"assistant_text","text":"part one"},{"kind":"usage"},{"kind":"assistant_text","text":"part two"},{"kind":"plan"}]});
        assert_eq!(
            reduce(value.clone(), true, true, None),
            json!({"seq":42,"lastMessage":"part one\n\npart two"})
        );
        assert_eq!(
            reduce(value.clone(), false, true, None)["items"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            reduce(value.clone(), false, true, Some(1)),
            json!({"seq":42,"items":[{"kind":"assistant_text","text":"part two"}],"omittedOlder":2})
        );
        for all in [Some(0), Some(3), Some(u64::MAX)] {
            assert!(
                reduce(value.clone(), false, true, all)
                    .get("omittedOlder")
                    .is_none()
            );
        }
        let thought = json!({"seq":44,"items":[{"kind":"user_message","text":"go"},{"kind":"assistant_text","text":"one"},{"kind":"reasoning","item_id":"r","text":"hidden"},{"kind":"compaction","trigger":"auto"},{"kind":"assistant_text","text":"two"}]});
        assert_eq!(
            reduce(thought.clone(), true, true, None),
            json!({"seq":44,"lastMessage":"one\n\ntwo"})
        );
        assert_eq!(
            reduce(thought, false, true, None)["items"]
                .as_array()
                .unwrap()
                .len(),
            3,
            "text-only drops reasoning"
        );
        let pending = json!({"seq":43,"items":[{"kind":"assistant_text","text":"old"},{"kind":"user_message","text":"new request"}]});
        assert!(reduce(pending, true, false, None)["lastMessage"].is_null());
        let notice = json!({"kind":"assistant_text","notice":true,"text":"The agent was cut off."});
        let mut cut_off = json!({"seq":45,"items":[{"kind":"user_message","text":"go"},{"kind":"assistant_text","text":"half"},notice]});
        assert_eq!(
            reduce(cut_off.clone(), true, true, None)["lastMessage"],
            "half"
        );
        cut_off["items"].as_array_mut().unwrap().remove(1);
        assert!(reduce(cut_off.clone(), true, true, None)["lastMessage"].is_null());
        assert_eq!(
            reduce(cut_off.clone(), false, true, None)["items"],
            cut_off["items"],
            "the chat shows it"
        );
        for odd in [
            json!({"items":[]}),
            json!({"seq":-1}),
            json!({"seq":2,"items":"unknown"}),
            json!([1, 2]),
        ] {
            assert_eq!(reduce(odd.clone(), true, true, None), odd);
        }
        assert_eq!(
            reduce(json!({"seq":0}), false, true, None),
            json!({"seq":0,"items":[]})
        );
    }
}
