# Timeline — transcript replay plugin

A webview-only plugin that turns any agent session's transcript into a
scrubbable timeline: start at 0 and drag right to watch the conversation,
tool calls, and file edits replay in order.

- **Session picker** — live agents (from `sessions.snapshots`) plus historical
  sessions recorded on disk (from `sessions.forDirectory`), grouped in one
  dropdown. Opening the pane inside an agent workspace preselects that agent.
- **Scrubber** — the slider position N renders the first N timeline events.
  Colored ticks mark prompts (blue), file edits (green), commands (amber),
  and errors (red). `←`/`→` step one event; `space` replays automatically.
- **File changes panel** — the files that changed up to the scrub position, for
  every provider: added, modified, deleted or renamed (with the old path). They
  come from the chat's `file` items. A file that no tool named is marked
  "changed during this turn"; failed edits are not there. For an older chat
  without such items the panel asks `sessions.changedFiles`; without an answer
  it reads the calls of Claude's own edit tools, and says so. A file first
  written whole is put together as its calls left it (latest change
  highlighted); others show what each change says, as far as the chat has it.
- **Live tail** — running sessions keep growing at the right edge via
  incremental `sessions.conversation { sinceSeq }` polling; "follow live"
  keeps the scrubber pinned to now.

The timeline comes from two capabilities, normalized into one item shape:
`sessions.conversation` (the session's saved chat) and
`sessions.transcript { sessionId }` (the same chat as the messages of a Claude
transcript).

No sidecar and no build step: the hub serves `ui/` statically and the page
connects straight to the bus with its pane token.
