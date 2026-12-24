//! `approve` and `answer` settle one Pending request, and only the one the
//! agent read. The bus lets a client leave `requestId` out (older clients do),
//! and then settles whatever is on screen when the call lands: an agent that
//! approved twice could approve a command it never saw. So the tools name the
//! request. The engine refuses an id that is no longer the one shown.
use crate::client::Client;
use anyhow::{Result, bail};
use serde_json::{Value, json};

pub(super) fn handles(tool: &str) -> bool {
    matches!(tool, "approve" | "answer")
}

/// Refuse a call that names no request while the session shows one that has an
/// id. A request without one (a terminal Claude's own hook) cannot be named,
/// and is settled as before.
pub(super) async fn named(client: &Client, tool: &str, method: &str, params: &Value) -> Result<()> {
    if params["requestId"]
        .as_str()
        .is_some_and(|id| !id.is_empty())
    {
        return Ok(());
    }
    let hub = method
        .rfind('/')
        .map_or("", |end| method.split_at(end + 1).0);
    let row = client
        .call_with_timeout(
            &format!("{hub}sessions.snapshot"),
            json!({"sessionId": params["sessionId"]}),
            crate::protocol::CALL_BUDGET,
        )
        .await?;
    if row["pendingRequestId"].as_str().is_some() {
        bail!(
            "{tool}: requestId is required. Read the session's Pending request (get_snapshot or list_agents: pendingApproval or pendingQuestions) and pass its pendingRequestId, so this cannot settle a different request. Nothing was sent."
        );
    }
    Ok(())
}

/// Say how each answer is meant (`answerKinds`), so typed text that is a
/// number is not taken for an option's. A bare number in `answers` could be
/// either, so the agent has to say.
pub(super) fn answer_kinds(params: &mut Value) -> std::result::Result<(), String> {
    let kinds: Vec<Option<String>> = params["answerKinds"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|kind| kind.as_str().map(str::to_owned))
        .collect();
    let given = params["option"].is_number() || params["text"].is_string();
    let Some(answers) = params["answers"].as_array().filter(|_| !given) else {
        if !kinds.is_empty() {
            return Err("answer: answerKinds goes with answers, one kind per answer".into());
        }
        // Lone text is one literal answer. The engine reads the `text` field
        // itself as an option when it is a number.
        if params["option"].is_null()
            && let Some(text) = params["text"]
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        {
            let params = params.as_object_mut().expect("tool arguments");
            params.remove("text");
            params.insert("answers".into(), json!([text]));
            params.insert("answerKinds".into(), json!(["text"]));
        }
        return Ok(());
    };
    if !kinds.is_empty() && kinds.len() != answers.len() {
        return Err("answer: answerKinds needs one kind (option or text) per answer".into());
    }
    let mut resolved = Vec::new();
    for (index, answer) in answers.iter().enumerate() {
        let numeric = answer
            .as_str()
            .is_some_and(|answer| answer.trim().parse::<u64>().is_ok());
        resolved.push(match kinds.get(index).cloned().flatten() {
            Some(kind) => kind,
            None if numeric => {
                return Err(format!(
                    "answer: answers[{index}] is a number, which could be an option or typed text. Pass answerKinds, one per answer: \"option\" or \"text\". Nothing was sent."
                ));
            }
            None => "text".into(),
        });
    }
    params["answerKinds"] = json!(resolved);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn kinds(mut params: Value) -> std::result::Result<Value, String> {
        answer_kinds(&mut params)?;
        Ok(params)
    }
    #[test]
    fn typed_numbers_are_text_and_ambiguous_ones_are_refused() {
        assert_eq!(
            kinds(json!({"sessionId":"s","text":"3"})).unwrap(),
            json!({"sessionId":"s","answers":["3"],"answerKinds":["text"]})
        );
        assert_eq!(
            kinds(json!({"sessionId":"s","option":3})).unwrap(),
            json!({"sessionId":"s","option":3})
        );
        assert_eq!(
            kinds(json!({"answers":["blue","green"]})).unwrap()["answerKinds"],
            json!(["text", "text"])
        );
        assert_eq!(
            kinds(json!({"answers":["2","2"],"answerKinds":["option","text"]})).unwrap()["answerKinds"],
            json!(["option", "text"])
        );
        assert!(
            kinds(json!({"answers":["blue","2"]}))
                .unwrap_err()
                .contains("answers[1]")
        );
        assert!(kinds(json!({"answers":["2","2"],"answerKinds":["option"]})).is_err());
        assert!(kinds(json!({"option":1,"answerKinds":["option"]})).is_err());
    }
}
