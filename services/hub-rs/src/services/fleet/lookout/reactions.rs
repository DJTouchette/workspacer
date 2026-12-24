//! Reactions in the Lookout's chat, both ways.
//!
//! `lookout.react` (tool `react`) puts a thumbs up on the user's latest
//! message. When that says it all the Lookout ends its turn there, and the
//! clients show the reaction in place of a reply.
//!
//! The user's own reactions (`sessions.react`) start no turn. The hub keeps
//! what the Lookout has not been told yet and puts it before the user's next
//! message, quoting the message each one is on.
//!
//! The engine keeps the reactions themselves and works for any session. Who
//! has them is decided in one place, [`Lookout::takes_reactions`].
use super::{Lookout, State, events::clip, memory::block, picture::ago, reading};
use crate::{Caller, services::sessions::fleet_hooks::UserReaction};
use anyhow::{Result, anyhow, bail};
use claudemon::daemon::embedded::{Command, EmbeddedClient};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use workspacer_kernel::{
    hub_blocks::{REACTIONS_HEADING, strip_hub_blocks},
    reactions::THUMBS_UP,
};

pub(super) const METHOD: &str = "lookout.react";

/// How far back the user's latest message is looked for before the whole
/// conversation is read.
const RECENT_ITEMS: usize = 200;
/// How much of the message a reaction is on is quoted.
const QUOTE: usize = 160;
/// The most told at once; the oldest go first.
const MAX_UNTOLD: usize = 30;

/// `lookout.react` parameters: nothing but who calls.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct React {
    pub caller_session_id: Option<String>,
}

/// A reaction of the user's the Lookout has not been told as it now is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Untold {
    pub message_id: String,
    /// What the message says, as it is quoted.
    pub quote: String,
    /// When the message was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    /// `None`: taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    /// The reaction the Lookout last heard of there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told: Option<String>,
}

impl Untold {
    fn line(&self, now: i64) -> Option<String> {
        let did = match (&self.told, &self.emoji) {
            (None, Some(emoji)) => format!("reacted {emoji} to"),
            (Some(before), Some(emoji)) => format!("changed {before} to {emoji} on"),
            (Some(before), None) => format!("took back {before} from"),
            (None, None) => return None,
        };
        let when = self
            .at
            .map(|at| format!(" ({})", ago(now, at)))
            .unwrap_or_default();
        Some(format!(
            "- {did} your message{when}: \"{}\"",
            self.quote.replace('"', "'")
        ))
    }
}

/// The user's reactions since the Lookout was last told, as the block before
/// their next message. `None` when there is nothing to tell.
pub(super) fn told_block(untold: &[Untold], now: i64) -> Option<String> {
    let lines: Vec<_> = untold.iter().filter_map(|u| u.line(now)).collect();
    (!lines.is_empty()).then(|| block(REACTIONS_HEADING, "reactions", &lines))
}

/// The Lookout was told of `shown`: what still differs is what the user
/// changed since.
pub(super) fn settle_told(untold: &mut Vec<Untold>, shown: &[Untold]) {
    for told in shown {
        if let Some(at) = untold.iter().position(|u| u.message_id == told.message_id) {
            untold[at].told = told.emoji.clone();
            if untold[at].told == untold[at].emoji {
                untold.remove(at);
            }
        }
    }
}

/// Where a chat's messages are read and reacted to (tests); else the engine.
pub(crate) trait Chat: Send + Sync {
    fn request<'a>(
        &'a self,
        method: &'a str,
        path: String,
        payload: Option<Value>,
    ) -> BoxFuture<'a, Result<Value>>;
}

pub(super) struct EngineChat(pub(super) EmbeddedClient);

impl Chat for EngineChat {
    fn request<'a>(
        &'a self,
        method: &'a str,
        path: String,
        payload: Option<Value>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let method = method.to_owned();
            self.0
                .request(Command::Request {
                    method,
                    path,
                    payload,
                })
                .await
        })
    }
}

/// The newest message among `items` the user wrote: not a digest, a worker's
/// wake or a Peer's tell. Its id, `None` inside when it has none.
fn latest_of_the_user(items: &[Value]) -> Option<Option<String>> {
    items
        .iter()
        .rev()
        .find(|item| {
            item["kind"] == "user_message"
                && item["text"]
                    .as_str()
                    .and_then(strip_hub_blocks)
                    .is_some_and(reading::is_user_request)
        })
        .map(|item| item["message_id"].as_str().map(str::to_owned))
}

impl Lookout {
    /// Read and react through `chat` instead of the engine (tests).
    #[cfg(test)]
    pub(crate) fn set_chat(&self, chat: std::sync::Arc<dyn Chat>) {
        let _ = self.chat.set(chat);
    }

    /// Whether the messages of session `id` can be reacted to: the Lookout's
    /// chat, this one or one a reset replaced. Other agents get reactions by
    /// widening this (and the clients' flag, `lookout` on the row).
    pub(crate) fn takes_reactions(&self, id: &str) -> bool {
        self.was_lookout(id)
    }

    /// The user left, changed or took back a reaction: remember it for their
    /// next message.
    pub(super) fn hear_reaction(&self, reaction: UserReaction) {
        let mut state = self.state.lock().unwrap();
        let untold = &mut state.untold;
        match untold
            .iter_mut()
            .find(|u| u.message_id == reaction.message_id)
        {
            Some(known) => known.emoji = reaction.emoji,
            None => untold.push(Untold {
                message_id: reaction.message_id,
                quote: clip(
                    &reaction
                        .text
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                    QUOTE,
                ),
                at: reaction.at,
                // Nothing was waiting to be told there, so what it replaces
                // is known.
                told: reaction.previous,
                emoji: reaction.emoji,
            }),
        }
        untold.retain(|u| u.told != u.emoji);
        let over = untold.len().saturating_sub(MAX_UNTOLD);
        untold.drain(..over);
        self.keep_untold(&state);
    }

    pub(super) fn keep_untold(&self, state: &State) {
        if let Err(error) = self.save_record(state) {
            tracing::warn!(%error, "lookout: could not save the user's reactions");
        }
    }

    /// `lookout.react`: a thumbs up on the user's latest message. Returns
    /// `{ok, emoji, message, note}`.
    pub async fn react(&self, caller: &Caller, params: React) -> Result<Value> {
        let record = self.require_lookout(caller, params.caller_session_id.as_deref(), METHOD)?;
        let chat = self
            .chat
            .get()
            .ok_or_else(|| anyhow!("{METHOD}: this hub runs no engine"))?;
        // The record's id came from a launch of this hub's: no path of its own.
        let root = format!("/sessions/{}", record.session_id);
        let mut found = None;
        for limit in [Some(RECENT_ITEMS), None] {
            let limit = limit.map(|n| format!("&limit={n}")).unwrap_or_default();
            let path = format!("{root}/conversation?result_chars=1&input_chars=1{limit}");
            let reply = chat.request("GET", path, None).await?;
            let items = reply["items"].as_array().map(Vec::as_slice);
            found = latest_of_the_user(items.unwrap_or_default());
            if found.is_some() {
                break;
            }
        }
        let Some(message) = found else {
            bail!("{METHOD}: the user has not written to you in this conversation");
        };
        let message = message.ok_or_else(|| {
            anyhow!("{METHOD}: the user's message can't be reacted to; answer in words")
        })?;
        let reply = chat
            .request(
                "POST",
                format!("{root}/react"),
                Some(json!({"by": "agent", "messageId": message, "emoji": THUMBS_UP})),
            )
            .await?;
        Ok(json!({
            "ok": true,
            "emoji": THUMBS_UP,
            "message": clip(
                strip_hub_blocks(reply["message"]["text"].as_str().unwrap_or("")).unwrap_or(""),
                QUOTE,
            ),
            "note": "The user sees it on their message. If it says all you need to say, end your turn now without writing anything.",
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn untold(told: Option<&str>, emoji: Option<&str>) -> Untold {
        Untold {
            message_id: "m1".into(),
            quote: "Shipped \"v2\" to staging.".into(),
            at: Some(0),
            emoji: emoji.map(str::to_owned),
            told: told.map(str::to_owned),
        }
    }

    #[test]
    fn each_change_names_the_message_it_is_on() {
        let now = 5 * 60_000;
        for (told, emoji, said) in [
            (None, Some("❤️"), "- reacted ❤️ to your message"),
            (Some("👍"), Some("❤️"), "- changed 👍 to ❤️ on your message"),
            (Some("👍"), None, "- took back 👍 from your message"),
        ] {
            let block = told_block(&[untold(told, emoji)], now).unwrap();
            assert!(block.starts_with(REACTIONS_HEADING), "{block}");
            assert!(block.contains("```lookout-reactions\n"), "{block}");
            let line = format!("{said} (5m ago): \"Shipped 'v2' to staging.\"\n");
            assert!(block.contains(&line), "{block}");
            assert_eq!(strip_hub_blocks(&format!("{block}\nhi")), Some("hi"));
        }
        assert_eq!(told_block(&[], now), None);
    }

    #[test]
    fn a_reaction_changed_while_it_was_being_told_is_told_again() {
        let shown = [untold(None, Some("👍"))];
        let mut waiting = shown.to_vec();
        settle_told(&mut waiting, &shown);
        assert!(waiting.is_empty());
        let mut waiting = vec![untold(None, Some("🎉"))];
        settle_told(&mut waiting, &shown);
        assert_eq!(waiting, [untold(Some("👍"), Some("🎉"))]);
    }

    #[test]
    fn only_the_users_own_message_is_reacted_to() {
        let user = |text: &str, id: Option<&str>| json!({"kind":"user_message","text":text,"message_id":id});
        let digest = format!("{REACTIONS_HEADING}\n```lookout-reactions\n- x\n```\n\nthanks!");
        let items = [
            user("first", Some("a")),
            user(&digest, Some("b")),
            json!({"kind":"assistant_text","text":"On it","message_id":"c"}),
            user("[fleet] session:1 says: done", Some("d")),
        ];
        assert_eq!(latest_of_the_user(&items), Some(Some("b".into())));
        assert_eq!(latest_of_the_user(&items[3..]), None);
        assert_eq!(latest_of_the_user(&[user("hi", None)]), Some(None));
    }
}
