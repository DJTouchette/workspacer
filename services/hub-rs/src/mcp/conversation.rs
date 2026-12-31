use serde_json::{Value, json};
use workspacer_kernel::{methods, turn::TurnEnd};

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
        let mut blocks = Vec::new();
        for item in items.iter().rev() {
            match item["kind"].as_str().unwrap_or("") {
                // Reasoning, compaction boundaries and model switches sit between the
                // fragments of one reply without ending it.
                "usage" | "plan" | "reasoning" | "compaction" | "model_switch" | "decision" => (),
                // Nor do Workspacer's notices, which are not the agent's words.
                "assistant_text" if item["notice"] == true => (),
                "assistant_text" => {
                    if let Some(text) = item["text"].as_str().filter(|s| !s.is_empty()) {
                        blocks.push(text);
                    }
                }
                _ => break,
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
