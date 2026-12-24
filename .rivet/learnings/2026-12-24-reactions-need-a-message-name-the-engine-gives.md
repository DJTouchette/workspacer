# Reactions need a message name, and only the engine can give one

`assistant_text` items carried no id, and `user_message` had one only when
Claude echoed a uuid. Position, sequence and text all change under a reader
(paging, a replay after a restart, coalesced fragments), so the engine now names
every message (`message_id`, `session/conversation/reactions.rs`):

- Claude: the API message id (`message.id`), the same live and in the
  transcript. `AgentUpdate::Message` tells the live log which one is being
  written, because text deltas do not say.
- A user message: its uuid, else the receipt uuid it was sent with.
- Neither (Codex, a steered message once replayed): a minted id. Live and replay
  mint different ones, so `settle_reactions` moves a reaction to the message of
  the same text nearest in time when a full read no longer has its id.

Consequences worth knowing before touching this:

- Assistant fragments merge only within one `message_id`, in the engine, native
  `Transcript` and `/m-next` `applyItems` alike. Two messages in a row used to
  be one bubble.
- Reactions are not log items: a change is a delta with no items at the current
  `seq`. A reader that returns early on `seq <= held` has to look at
  `reactions` first. The terminal client ignores them.
- Codex reports MCP tool calls without the server (`react`, not
  `mcp__workspacer__react`): match hub tools through native
  `reactions::hub_tool` / `/m-next` `hubTool`.
