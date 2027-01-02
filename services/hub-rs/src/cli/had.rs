//! What a follower has had of a conversation.
//!
//! An entry keeps its number for good, with two exceptions. An engine tells
//! what was said before it writes it, so one that is killed has told entries
//! that the next one adds again. And the next one puts a turn in order that
//! went on without it, from where that differs from what the chat had. Both
//! come under new numbers, and a follower has had them.
use std::collections::BTreeMap;

use serde_json::Value;

#[derive(Default)]
pub(super) struct Had {
    /// The number of the first entry there was.
    from: u64,
    /// Every entry since by its number, with the most of it that was there.
    entries: BTreeMap<u64, Value>,
    /// Those that are there no more, and did not come again yet, and whether
    /// there is one now that says the same.
    gone: Vec<(Value, bool)>,
}

/// What of an entry the follower has had.
#[derive(Debug, PartialEq)]
pub(super) enum Before {
    Nothing,
    /// So much of its words.
    Part(String),
    All,
}

impl Had {
    /// `read` is the first there is, and goes from here.
    pub fn begin(&mut self, read: &Value) {
        self.from = ids(read).first().and_then(Value::as_u64).unwrap_or(0);
    }

    /// `read` is all there is now, in a log that was begun anew.
    pub fn begun_anew(&mut self, read: &Value) {
        let ids = ids(read).iter().filter_map(Value::as_u64);
        let items = read["items"].as_array().map_or(&[][..], Vec::as_slice);
        let now: BTreeMap<u64, &Value> = ids.zip(items).collect();
        // What is older than the read goes back to is there, as far as known.
        let first = now.keys().next().copied().unwrap_or(0);
        let entries = std::mem::take(&mut self.entries);
        for (id, entry) in entries {
            let is_it = |now: &&Value| says_the_same(&entry, now) || is_same_call(&entry, now);
            if id < first || now.get(&id).is_some_and(is_it) {
                self.entries.insert(id, entry);
            } else {
                let is_again = now.values().any(|now| says_the_same(&entry, now));
                self.gone.push((entry, is_again));
            }
        }
    }

    /// The follower gets `entry`, whose number is `id`: what has it had of it?
    pub fn get(&mut self, id: Option<u64>, entry: &Value) -> Before {
        let Some(id) = id else {
            return Before::Nothing;
        };
        if id < self.from {
            return Before::All;
        }
        let known = self.entries.remove(&id).or_else(|| {
            let mut gone = self.gone.iter();
            let at = gone.position(|(gone, _)| says_the_same(gone, entry));
            // A call may be told in other words than the file has. But some
            // models use an id again.
            let is_call = |(gone, is_again): &(Value, bool)| !is_again && is_same_call(gone, entry);
            let at = at.or_else(|| self.gone.iter().position(is_call))?;
            Some(self.gone.remove(at).0)
        });
        let before = match known.as_ref().map(|known| (words(known), words(entry))) {
            None => Before::Nothing,
            // It may be on its way to where it was still.
            Some((Some(had), Some(now))) if had.starts_with(now) => Before::All,
            Some((Some(had), Some(now))) if now.starts_with(had) => Before::Part(had.to_owned()),
            Some((Some(_), Some(_))) => Before::Nothing,
            Some(_) => Before::All,
        };
        let most = known.filter(|_| before == Before::All);
        self.entries
            .insert(id, most.unwrap_or_else(|| entry.clone()));
        before
    }
}

pub(super) fn ids(read: &Value) -> &[Value] {
    read["item_ids"].as_array().map_or(&[], Vec::as_slice)
}

/// What an entry that is written bit by bit says so far.
fn words(entry: &Value) -> Option<&str> {
    let kind = entry["kind"].as_str()?;
    let grows = matches!(kind, "assistant_text" | "reasoning") && entry["notice"] != true;
    entry["text"].as_str().filter(|_| grows).map(str::trim_end)
}

/// Whether two entries say the same, or one the beginning of the other.
fn says_the_same(one: &Value, other: &Value) -> bool {
    /// Differ between what an engine hears and what it reads in a file.
    const NAMES: &[&str] = &[
        "id",
        "item_id",
        "message_id",
        "receipt_uuid",
        "timestamp",
        "tool_use_id",
        "uuid",
    ];
    if one["kind"] != other["kind"] {
        return false;
    }
    if let (Some(one), Some(other)) = (words(one), words(other)) {
        let is_part = |part: &str, whole: &str| !part.is_empty() && whole.starts_with(part);
        return is_part(one, other) || is_part(other, one);
    }
    let said = |entry: &Value| {
        let mut entry = entry.as_object().cloned().unwrap_or_default();
        entry.retain(|key, _| !NAMES.contains(&key.as_str()));
        entry
    };
    said(one) == said(other)
}

/// Whether two entries are of one call, by its id.
fn is_same_call(one: &Value, other: &Value) -> bool {
    let is_it = |kind: &str, id: &str| {
        one["kind"] == kind && other["kind"] == kind && one[id].is_string() && one[id] == other[id]
    };
    is_it("tool_use", "id") || is_it("tool_result", "tool_use_id")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(text: &str) -> Value {
        json!({"kind":"assistant_text","message_id":text.get(..1),"text":text})
    }
    fn call(id: &str, command: &str) -> Value {
        json!({"kind":"tool_use","id":id,"name":"Bash","input":{"command":command}})
    }
    /// What the follower gets of `chat`, all there is now.
    fn news(had: &mut Had, chat: &[(u64, Value)]) -> Vec<(u64, Before)> {
        let news = chat
            .iter()
            .map(|(id, entry)| (*id, had.get(Some(*id), entry)));
        news.filter(|(_, before)| *before != Before::All).collect()
    }
    fn read(chat: &[(u64, Value)]) -> Value {
        let (ids, items): (Vec<_>, Vec<_>) = chat.iter().cloned().unzip();
        json!({"items":items,"item_ids":ids})
    }

    #[test]
    fn a_turn_that_was_put_in_order_is_had_once() {
        let mut had = Had::default();
        let user = json!({"kind":"user_message","text":"go","uuid":"u1"});
        let chat = [
            (1, user.clone()),
            (2, call("call_0", "a")),
            (3, said("one tw")),
        ];
        had.begin(&read(&chat));
        assert_eq!(news(&mut had, &chat).len(), 3);
        // A call only the file has comes between, and another of the same id.
        let chat = [
            (1, user.clone()),
            (900, call("call_0", "b")),
            (901, call("call_0", "a")),
            (902, said("one")),
        ];
        had.begun_anew(&read(&chat));
        assert_eq!(news(&mut had, &chat), [(900, Before::Nothing)]);
        // The answer gets to where it was, and on.
        assert_eq!(had.get(Some(902), &said("one tw")), Before::All);
        let part = |text: &str| Before::Part(text.into());
        assert_eq!(had.get(Some(902), &said("one two")), part("one tw"));
        assert_eq!(had.get(Some(902), &said("one two three")), part("one two"));
        // The same said again is another one.
        assert_eq!(had.get(Some(903), &said("one two")), Before::Nothing);
    }

    /// Its agent answers the next engine late, which until then has less.
    #[test]
    fn what_is_told_again_later_is_had_once() {
        let user = json!({"kind":"user_message","text":"go","uuid":"u1"});
        let chat = [
            (1, user.clone()),
            (2, said("one two")),
            (3, call("c", "a")),
            (4, said("three fo")),
        ];
        let now = [
            (1, user),
            (900, said("one two")),
            (901, call("c", "a")),
            (902, said("three four")),
        ];
        for less in 0..chat.len() {
            let mut had = Had::default();
            had.begin(&read(&chat));
            news(&mut had, &chat);
            had.begun_anew(&read(&chat[..less]));
            assert_eq!(news(&mut had, &chat[..less]), []);
            had.begun_anew(&read(&now));
            let rest = Before::Part("three fo".into());
            assert_eq!(news(&mut had, &now), [(902, rest)]);
        }
    }

    #[test]
    fn what_was_told_and_not_written_is_had_once() {
        let mut had = Had::default();
        let sent = |uuid: &str| json!({"kind":"user_message","text":"go","uuid":uuid});
        let first = [(7, sent("a")), (8, said("done"))];
        had.begin(&read(&first));
        let told = [
            first.clone().to_vec(),
            vec![(9, sent("b")), (10, said("well"))],
        ]
        .concat();
        news(&mut had, &told);
        // Neither is written, and the first two words are as they were.
        let now = [
            (1, sent("0")),
            first[0].clone(),
            first[1].clone(),
            (900, sent("c")),
            (901, said("well done")),
            (902, said("done")),
        ];
        had.begun_anew(&read(&now));
        let part = Before::Part("well".into());
        assert_eq!(news(&mut had, &now), [(901, part), (902, Before::Nothing)]);
    }

    #[test]
    fn a_number_that_was_given_again_is_no_sign() {
        let mut had = Had::default();
        let chat = [(1, said("one")), (2, said("two"))];
        had.begin(&read(&chat));
        news(&mut had, &chat);
        let chat = [(1, said("two")), (2, said("three"))];
        had.begun_anew(&read(&chat));
        assert_eq!(news(&mut had, &chat), [(2, Before::Nothing)]);
    }
}
