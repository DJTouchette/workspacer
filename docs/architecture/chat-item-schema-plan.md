# Chat item schema: build plan

Status: pull requests 1 (the schema, the tests that hold it and the two hooks), 3 (boards,
pull requests, tickets and agents in the chat, and search) and 4 (the `error` field) are built.
Written 2027-01-01 from reading main at `37098d4`.

**[CC]** marks what depended on the pull request that saves Claude and Codex chats (#229). It
merged on 2027-01-02, and each of those parts was checked again: what changed is said there.
Line numbers are from before it.

K and O numbers are findings in `scripts/chat-coverage/RESULTS.md` on branch
`claude/ecstatic-heisenberg-q59mcz`.

## Decisions

Damien agreed to these on 2027-01-01 ("Yes, go with those", passed on by another session):

1. **Mentioned pull requests and tickets** are saved, so search and Juno find them. Only created or
   attached ones get a card.
2. **Files changed by shell commands count**, marked "changed during this turn". Git cannot prove
   who changed them when two agents share a folder.
3. **Cards come first** on the desktop and `/m-next`, with one line in the terminal app.

`/m` and `/remote` are left out completely, as they are going away. The session that passed on the
decisions reported this; Damien's own words on it were not seen here.

## Why

A board, a pull request or a changed file is in a chat only as text or a tool call, and each app
works it out its own way. Save each once, as an item that every app and agent reads the same way,
and keep one file that says what each kind is and why it exists.

## 1. Kinds and fields

Shared by the five new kinds:

| Field | Meaning |
|---|---|
| `id` | Identity of the thing, always a string. The item's number in the chat stays separate. |
| `link` | `{open: "url" \| "board" \| "file" \| "session", target}` |
| `by` | `{who: "agent" \| "user" \| "workspacer", session?, tool_use_id?}` |
| `via` | How we know: `tool`, `folder`, `text` or `hub` |
| `timestamp` | When it happened |

| Kind | What it is | Own fields | Written by |
|---|---|---|---|
| `board` | A page an agent published | `title, summary, revision` | Hub, on `boards.publish` |
| `pull_request` | One an agent created, attached or mentioned | `repo, number, title?, action: created\|attached\|mentioned` | Hub for create, link and attach; engine for links in messages and `gh pr create` |
| `ticket` | The same for Jira, Linear or GitHub issues | `key, title?, action: attached\|mentioned` | Hub on attach; engine for links in messages |
| `file` | A file that changed, and how | `path, old_path?, change: added\|modified\|deleted\|renamed\|unknown, shared?, more?` | Engine |
| `agent` | Another agent started from this chat. Desktop and `/m-next` each guess it from tool output today. | `label, provider` | Hub, on spawn |

An error is not a kind but an `error` field on `assistant_text`.

```json
{"kind":"board","id":"3f…","title":"Load test","summary":"p95 by route","revision":2,"link":{"open":"board","target":"3f…"},"by":{"who":"agent"},"via":"hub"}
{"kind":"pull_request","id":"github.com/o/r#12","repo":"o/r","number":12,"action":"created","link":{"open":"url","target":"https://github.com/o/r/pull/12"},"by":{"who":"agent","tool_use_id":"t1"},"via":"hub"}
{"kind":"ticket","id":"acme.atlassian.net/PROJ-7","key":"PROJ-7","action":"attached","link":{"open":"url","target":"https://acme.atlassian.net/browse/PROJ-7"},"by":{"who":"user"},"via":"hub"}
{"kind":"file","id":"/w/src/a.rs","path":"/w/src/a.rs","change":"modified","link":{"open":"file","target":"/w/src/a.rs"},"by":{"who":"agent","tool_use_id":"t2"},"via":"tool"}
{"kind":"agent","id":"<session id>","label":"Review","provider":"codex","link":{"open":"session","target":"<session id>"},"by":{"who":"agent"},"via":"hub"}
{"kind":"assistant_text","text":"⚠️ Error: rate limited\n","error":{"id":"e1","scope":"turn","message":"rate limited","by":{"who":"agent"}}}
```

Rules:

- **Error:** several readers recognise the `⚠️ Error:` text (wakes, reactions, native's
  failed-launch check). A kind of its own would hide errors in older apps, so the text stays.
  `link` is optional there and may point at a tool call (`open: "item"`). Text with an `error`
  never folds into other text.
- **Boards:** save the id, not the URL: the local port can change. Boards expire, so clients need
  a "no longer there" state.
- **Pull requests and tickets:** do not save open or merged status. Read it live.
- **Mentions:** match URLs only. A bare `ABC-123` pattern also matches `UTF-8`. Do not scan tool
  output, except that of a command that creates a pull request.
- **Repeats:** one item per pull request or ticket per chat, and another when the action gets
  stronger (mentioned, attached, created).
- **A bare ticket key** (`ENG-12`) is Jira's or Linear's. The hub links it only where its project is in
  `tickets.jira.projects`, or Jira says it has the ticket.
- **Field types:** shipped native apps decode a whole page into one typed struct
  (`apps/native/src/conversation/transcript.rs:20`). A numeric `id`, or an object in `summary` or
  `content`, fails the whole page.

Readers:

| Reader | Use |
|---|---|
| Desktop, `/m-next` | Cards, and the changed-files list |
| Terminal app | One line each, and the Changes pane |
| Juno | Files, pull requests, tickets and errors in digests |
| MCP | `get_conversation` with `kinds` |
| Search | Title, key, path and label (`services/claudemon/src/daemon/api/search.rs:391`) |

## 2. Schema file and tests

- `contracts/schemas/chat-item.schema.json` and `chat-item-cases.json`. They go under `schemas/`
  because top-level fixtures must use the `vocabulary` format (`contracts/README.md`).
- All 13 stored kinds, the five new ones and the error field. Each has what, why, example, writers,
  readers, wire name and stored name: questions and notices are stored under names of their own but
  sent as `assistant_text`.
- Engine test: extend `session/conversation/stored.rs`, where `stored_name` already fails to
  compile on a new kind. The enum, the schema and the cases list the same kinds, and each case
  survives save and read.
- Validator: reuse `session/snapshot/schema.rs`. It rejects unknown keywords, so allow `x-` notes.
- Client tests: native, the terminal app and `/m-next` read the same cases, with an unknown kind,
  one between two streamed pieces of text, and one after the last reply.
- Update `contracts/README.md`, the ubiquitous-language doc and the chat-store doc.

## 3. Agent tool

- **`chat_schema`** (read-only, all tiers), built from the schema file. Without arguments one line
  per kind, at most 3 KB; with `kind` its fields and one example, at most 1.5 KB. A test enforces
  both. Leave it out of Juno's `LOADED` list (`services/hub-rs/src/mcp/assistant.rs`), so it does
  not add to every request.
- **`get_conversation`** gains `kinds: [...]`, the newest 50 by default and filtered in the engine,
  and `changedFiles: true`, which returns the answer of section 4.
- Touches `mcp-tools.json`, `mcp-help.json`, `mcp-wire-contract.json`, the regenerated catalog
  (`make hub-mcp-catalog`), `mcp.rs`, `mcp/conversation.rs`, and
  `services/sessions/service/handlers.rs:477` for the new parameter.
- **Built.** `changedFiles` gives the engine's answer as it is, and is not combined with `kinds`,
  `lastMessage`, `textOnly` or `agentId`; of an older linked machine it says that it cannot. The
  names in `kinds` are the stored ones, so a notice is not an `assistant_text`. The reply of an
  engine that filters names the `kinds`; an older linked machine's does not, and the facade then
  sorts out the page it got.
- `workspacer mcp` has six handwritten tools of its own and does not get this by itself.

## 4. Files an agent changed (O5)

Cause: separate parsers in Juno, handoff, native, the terminal app, `/m-next`, `/m` and the
timeline plugin. They know different tools, and some count failed edits.

1. **One engine function**, `session/conversation/changed_files.rs`, takes a tool call and its
   result and returns files. Failed or denied calls return none. It covers Claude (with
   `notebook_path`), Codex `changes[]`, `paths` and patch headers **[CC]**,
   Copilot `create` and `edit`, OpenCode `filePath`, Pi, Antigravity `Path`, and ACP `locations` and
   `diff` content, which are dropped today.
2. **Shell edits** come from the turn checkpoints, which work for every provider. At the end of a
   turn add the files no tool named, with `via: "folder"`, and `shared: true` when `sharedWith` is
   not empty. Write once per turn.
3. **One answer:** a new bus method `sessions.changedFiles` returns path, change, via, shared and
   turn. For an old chat it runs the same function over the saved tool calls.

**[CC], checked:** a Codex edit is saved as the app server sends it, from the live session and from
Codex's own file alike: a tool call `apply_patch` with `input: {path, changes: [{path, kind: {type,
move_path?}, diff}], diff}`. A rename has `Moved to: …` at the end of its diff. Only an old Codex
file without those records gives the model's own call, with the patch as text. So both forms are
needed.

**Built (pull request 2).** For 5, 6 and 7:

- `sessions.changedFiles {sessionId, sinceSeq?, beforeSeq?, limit?}` gives `{seq, first_seq, epoch?,
  files, more, older_omitted?, commands: {checked, reason}}`. Each file is there once, in the order
  of its last change, with `path, old_path?, change, via, shared?, edited?, item, turn?,
  tool_use_id?, timestamp?`. `edited`: the folder shows the last change, and a tool of the agent's
  made one before it. `turn` is the item id of the user's message that the turn began with, not a
  checkpoint's number. `commands.checked` is `null` where nobody knows, as in an old chat.
- A `via: "folder"` item comes when the turn is over, and may land behind the next message. Go by
  its `timestamp`, which is of the turn it belongs to.
- What a subagent edited is in its parent's chat as `folder`, where the checkpoint saw it. Its own
  chat is imported, so it has the tool calls and no `file` items.
- The files Claude writes on the way (`<file>.tmp.<pid>.<hex>`) are left out.
- `unknown` is an honest answer: Pi and OpenCode do not say whether a write made the file.
- A patch that failed half way counts as failed. The folder shows the files it did change.
- Real samples of every provider's calls are in `session/conversation/testdata/file-edits.json`, but
  for Antigravity, which has no public package.

Limits: checkpoints need a git folder, skip ignored files, and can be off or over budget; the reply
says when shell edits could not be checked. Even where it says they were, it cannot see files outside
the folder's repository or in one inside it, nor what a command in the background wrote between two
turns. At most 100 items per call or turn, the last one
carrying `more`.

Tests: one case per provider for create, edit, delete, rename, failed and multi-file. Then
`juno_files.py`, `handoff_brief.py`, `apps_tui_act.py` and `web_act.py` from the coverage branch.
The coverage branch's scripts are not on main.

## 5. Old chats and old versions

- An older engine keeps a kind it does not know in the file, hides it and logs it
  (`session/conversation/saving.rs:616`). It ignores an unknown field.
- **Do not raise `user_version` in `chats.db`:** an older app refuses the whole file if it is higher.
- No older client breaks on an unknown kind, but the terminal app splits a streaming message in two
  (`apps/tui/src/types.rs:1515`), and `lastMessage` is empty when a new item follows the reply
  (`services/hub-rs/src/mcp/conversation.rs:26`). `lookout/reading.rs:231` and `memory.rs:387` lose
  part of a reply the same way. Pull request 1 fixes these. An older linked machine keeps the
  `lastMessage` problem until it is updated.
- Old chats stay as they are: item numbers are fixed, so nothing can be inserted. Their changed
  files are worked out when asked. Chats imported by the Claude and Codex pull request count as old
  chats. **[CC], checked:** they do. An import never runs the hooks.

## 6. Pull requests

1 goes first. 2 to 7 can then be built in parallel, each in a session of its own. 6 and 7 can start
from the cases file; their changed-files part needs 2 to finish.

| PR | Work | Main files |
|---|---|---|
| 1 | Schema, cases, enum variants, tolerant readers, the two hooks below | `conversation/{mod,stored,decisions}.rs`, `handoff.rs`, the three hub readers, `tui/src/types.rs` |
| 2 | Section 4, with Juno and handoff using it | `changed_files.rs`, `checkpoints/mod.rs`, ACP and Codex translators, `lookout/reading.rs`, `handoff.rs` |
| 3 | Items the hub writes, links in messages, search | `boards/`, `pull_requests/`, `session_references.rs`, `agent_spawn.rs`, `search.rs` |
| 4 | The `error` field | `providers/updates.rs`, `rows.rs`; `agent-error-marker-cases.json` keeps passing |
| 5 | Section 3 | The MCP files |
| 6 | Desktop cards; drop its own parsers | `native/src/conversation/{boards,presentation}.rs`, `sessions/child_agents.rs` |
| 7 | `/m-next` cards; the terminal app's line and Changes pane; the timeline plugin's file list. Not `/m` or `/remote`. | `m-next/js/views/transcript.js` and the bundle, `tui/src/types.rs`, `transcript-timeline/ui/index.html` |

**Built (pull request 7).** A card on `/m-next` shows once: a board or an agent that the page would
also guess from a tool call is drawn at that call. The hub's item for an agent names no call and can
come before the call's result, so until then its label finds the call. The desktop's rules for
changed files hold on the phone too (`m-next/js/changes.js`); the terminal app's are in
`tui/src/changes.rs`. Both keep a parser for old chats and old engines.

Hooks in 1, so 2 and 3 do not collide:

- **After a tool result** (`Derive::of_result`): gets the call and its result, failed ones too, and
  what it returns goes right behind the result, in the same batch.
- **After a message ends** (`Derive::of_message`): gets the whole text of a message of the user's or
  the agent's. Items from the hub go in with `ConversationStore::put_beside`. Both wait until the
  streaming message is done. Otherwise they split it.

**[CC], checked:** more than the Claude terminal reader goes around `push`: following Codex's file,
putting its turns in order, a late result and an import do too. So the hooks are in a module of
their own, `conversation/beside.rs`, which all but the import use. A replay, and a result told
twice, derive nothing a second time.

For 2 and 3:

- Both functions are in `beside::Derive` and return nothing yet. 2 fills `of_result`, 3
  `of_message`. Neither is told the session's folder: add it when it is needed.
- `of_message` can be given the same message again, and must then return the same ids. What the
  chat already has behind that message, by `id` and `via`, is not added twice.
- What `put_beside` is given while a message streams is only in memory until that is over. An
  engine that is killed then loses it. The chat of a subagent gets what belongs to its last
  message only when the session is over.
- "One item per pull request or ticket per chat" is not enforced by the hooks. 3 has to look at
  the chat, saved part included.
- A link at the very end of an interrupted message may be cut short.
- Search (#234) is an index of what was said now. For 3 to have titles, keys, paths and labels in
  it, `said` in `session/conversation/search.rs` has to give the new kinds words.

Also:

- 3 needs a new engine route for items the hub writes, listed in `contracts/claudemon-routes.json`.
- The parsers for pull request and ticket URLs are private to the hub. Move them to
  `workspacer-kernel`, which then needs the `url` crate.

Left out: saved chats for provider subagents (O6), a separate decision.
