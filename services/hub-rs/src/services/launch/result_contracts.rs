//! The terminal report contracts a launch carries in its instructions: a
//! child session's escalation contract and, when its spawn names a
//! `resultSchema`, the structured result contract. Fleet's
//! `worker_results` reads the replies that honour them.
use serde_json::Value;
pub const RESULT_SCHEMA_MAX: usize = 4096;
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}
pub fn check_schema(schema: &Value) -> Result<(), String> {
    if !schema.is_object() {
        return Err("resultSchema must be a JSON Schema object".into());
    }
    let size = units(&schema.to_string());
    if size > RESULT_SCHEMA_MAX {
        return Err(format!(
            "resultSchema is {size} bytes; the limit is {RESULT_SCHEMA_MAX}"
        ));
    }
    Ok(())
}
pub fn result_contract(schema: &Value) -> Result<String, String> {
    check_schema(schema)?;
    let pretty = serde_json::to_string_pretty(schema).map_err(|e| e.to_string())?;
    Ok(format!(
        "STRUCTURED RESULT CONTRACT. Whoever dispatched you asked for a machine-readable result as well as your prose. When your work is finished, write your normal summary first. It is read by a human and must not be dropped. Then END your final message with a fenced code block tagged `wks-result` containing ONE JSON object that validates against this schema:\n\n{pretty}\n\nFormat exactly:\n\n```wks-result\n{{ ... }}\n```\n\nEmit the block only in your FINAL message (not mid-task), only once, and put nothing after it. Report what actually happened. An empty list or a null is a truthful answer; an invented value is not. If you could not complete the task, still emit the block with whatever fields are true and say so in the prose."
    ))
}
pub const ESCALATION_CONTRACT: &str = "STRUCTURED WORKER ESCALATION CONTRACT. If you cannot safely complete the task because you lack authority or need a manager/user decision, do not only refuse in prose. Stop and write a concise explanation first, then END your final message with exactly one fenced `wks-escalation` JSON block in this exact shape:\n\n```wks-escalation\n{\n  \"type\": \"worker-escalation\",\n  \"status\": \"blocked\",\n  \"reason\": \"concise blocker\",\n  \"requiredAuthorityOrDecision\": \"specific authority or decision needed\",\n  \"changed\": false,\n  \"nextAction\": \"useful next action for the manager\"\n}\n```\n\nUse this only as a terminal escalation, not for a successful completion or a routine progress update. Report truthfully whether anything changed. If a separate `wks-result` contract is also present, emit `wks-result` when you complete the task; when you escalate, emit `wks-escalation` instead. Emit the chosen terminal block only once and put nothing after it.";
