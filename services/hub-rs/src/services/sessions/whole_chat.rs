//! A chat read whole. The engine answers a read with the newest items of a long
//! chat, at most as many as it holds in memory; the rest is asked for after.

use anyhow::{Result, bail};
use serde_json::Value;

/// Where the read before `chat` ends, when `chat` does not have all of it.
pub(crate) fn before(chat: &Value) -> Option<u64> {
    let first = chat["window_first_seq"].as_u64()?;
    (first > chat["first_seq"].as_u64()?).then_some(first)
}

/// Put `older`, the read up to [`before`], in front of `chat`.
pub(crate) fn put_before(chat: &mut Value, mut older: Value) -> Result<()> {
    let from = |chat: &Value| chat["window_first_seq"].as_u64().unwrap_or(u64::MAX);
    if older["epoch"] != chat["epoch"] || from(&older) >= from(chat) {
        bail!("the conversation changed while it was read; try again");
    }
    let Value::Array(mut items) = older["items"].take() else {
        bail!("the older part of the conversation could not be read");
    };
    if let Value::Array(newer) = chat["items"].take() {
        items.extend(newer);
    }
    chat["items"] = items.into();
    chat["window_first_seq"] = older["window_first_seq"].take();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_long_chat_is_whole_once_its_parts_are_put_together() {
        let part = |items: &[u64], epoch: u64| json!({"epoch": epoch, "first_seq": 1, "window_first_seq": items[0], "items": items});
        let mut chat = part(&[5, 6], 1);
        assert_eq!(before(&chat), Some(5));
        put_before(&mut chat, part(&[3, 4], 1)).unwrap();
        assert_eq!(before(&chat), Some(3));
        assert!(put_before(&mut chat, part(&[1, 2], 2)).is_err());
        assert!(put_before(&mut part(&[3], 1), part(&[3], 1)).is_err());

        let mut chat = part(&[3, 4], 1);
        put_before(&mut chat, part(&[1, 2], 1)).unwrap();
        assert_eq!(chat["items"], json!([1, 2, 3, 4]));
        assert_eq!(before(&chat), None);
        assert_eq!(before(&json!({"seq": 0, "items": []})), None);
    }
}
