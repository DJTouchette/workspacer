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

/// Turn the `kinds` of `params` into what the engine takes, with the newest
/// [`OF_KINDS`] as its limit unless there is one. Returns both.
pub(super) fn prepare_kinds(params: &mut Value) -> Result<Option<(Vec<String>, u64)>, String> {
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
    Ok(Some((kinds, limit)))
}

/// The answer to a read of some `kinds`, at most `limit` of them. An engine
/// that predates the filter (its reply does not name them) answered with items
/// of every kind, which are then sorted out here.
pub(super) fn of_kinds(value: Value, kinds: &[String], limit: u64) -> Value {
    let (Some(seq), Some(items)) = (value["seq"].as_u64(), value["items"].as_array()) else {
        return value;
    };
    let filtered = value["kinds"].is_array();
    let wanted = |item: &&Value| filtered || kinds.iter().any(|kind| kind == stored_kind(item));
    let found: Vec<&Value> = items.iter().filter(wanted).collect();
    let mut reply = json!({"seq":seq,"items":found});
    // A subagent's reply gives the place of its first item as `first_seq`.
    let from = value["window_first_seq"]
        .as_u64()
        .or(value["first_seq"].as_u64());
    let whole =
        value["window_first_seq"].is_u64() && value["first_seq"] == value["window_first_seq"];
    if items.len() as u64 >= limit
        && !whole
        && let Some(from) = from
    {
        reply["olderBeforeSeq"] = from.into();
        if !filtered {
            reply["note"] = "this session's machine runs an older Workspacer, which cannot look for kinds: only its newest items were looked through. Go on with beforeSeq set to olderBeforeSeq.".into();
        }
    }
    reply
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

    #[test]
    fn kinds_are_checked_and_limited() {
        let mut params = json!({"sessionId":"s","kinds":["board","file"]});
        let kinds = prepare_kinds(&mut params).unwrap().unwrap();
        assert_eq!(kinds, (vec!["board".into(), "file".into()], 50));
        assert_eq!(params["limit"], 50);
        let mut params = json!({"kinds":["board"],"limit":3});
        assert_eq!(prepare_kinds(&mut params).unwrap().unwrap().1, 3);
        assert_eq!(prepare_kinds(&mut json!({"limit":3})), Ok(None));
        let error = prepare_kinds(&mut json!({"kinds":["boards"]})).unwrap_err();
        assert!(error.contains("pull_request"), "{error}");
        for both in ["lastMessage", "textOnly"] {
            assert!(prepare_kinds(&mut json!({"kinds":["board"],both:true})).is_err());
        }
    }

    /// The schema's own names tell every case apart, on an engine that did not.
    #[test]
    fn an_older_engines_answer_is_sorted_out_here() {
        let cases = include_str!("../../../../contracts/schemas/chat-item-cases.json");
        let cases: Value = serde_json::from_str(cases).unwrap();
        for case in cases["cases"].as_array().unwrap() {
            assert_eq!(stored_kind(&case["item"]), case["stored"], "{case}");
        }
        let board = json!({"kind":"board","id":"b"});
        let items = json!([{"kind":"user_message","text":"go"}, board]);
        let kinds = ["board".to_owned()];
        let page = |more: Value| {
            let mut page = json!({"seq":9,"first_seq":1,"window_first_seq":8,"items":items});
            page.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            page
        };
        let old = of_kinds(page(json!({})), &kinds, 2);
        assert_eq!(old["items"], json!([board]));
        assert_eq!(old["olderBeforeSeq"], 8);
        assert!(old["note"].as_str().unwrap().contains("older Workspacer"));
        // All of it was looked through.
        let whole = of_kinds(page(json!({"first_seq":8})), &kinds, 2);
        assert_eq!(whole, json!({"seq":9,"items":[board]}));
        // One that filters is believed, and says where to go on.
        let new = json!({"kinds":["board"],"items":[board]});
        assert_eq!(
            of_kinds(page(new.clone()), &kinds, 1),
            json!({"seq":9,"items":[board],"olderBeforeSeq":8})
        );
        assert_eq!(
            of_kinds(page(new), &kinds, 2),
            json!({"seq":9,"items":[board]})
        );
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
