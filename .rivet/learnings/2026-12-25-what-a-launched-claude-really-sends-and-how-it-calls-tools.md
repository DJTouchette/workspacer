---
title: What a launched Claude really sends, and how it runs Workspacer's tools
date: 2026-12-25
confidence: high
suggested_doc: mcp-tool-facade
related_paths:
  - services/hub-rs/src/mcp.rs
  - services/hub-rs/assets/mcp-effective-tools.json
  - services/hub-rs/src/services/shell/provider_utilities/completion.rs
  - services/hub-rs/src/services/fleet/lookout/mod.rs
promoted: false
---

# What a launched Claude really sends, and how it runs Workspacer's tools

## Observation
`workspacer serve` (release build) with the real CLI 2.1.358 against a mock Messages API that logged every request:

- The CLI runs MCP calls of one reply one after another unless the tool carries `annotations.readOnlyHint: true`. Three 1 s calls took 3 s without it and 1 s with it (a stand-in MCP server). None of the facade's 118 operator tools carries it.
- The CLI defers all 118 tools (93,000 characters) behind `ToolSearch`, so the first use of one costs an extra model request. `_meta["anthropic/alwaysLoad"]: true` on a tool avoids that.
- An auto-title one-shot (`Limits::TITLE`, `no_tools: false`) sent 12 built-in tools and about 51,000 characters, and ran a tool call the model made. With `/oneshot`'s `no_tools` flags the same call sent no tools and about 11,000.
- The CLI keeps the system prompt of a conversation's first request. A resume and a `launch.fork` therefore match the whole earlier prompt, but ignore the new `--append-system-prompt`: a Lookout renamed and resumed still read the old name and doctrine, and a fork is told its source's session id.
- `lookout.open` with no configured model runs `claude.defaultModel` (`opus[1m]`).
- `sessions.sendMessage` straight after `lookout.open` on a fresh hub was refused (404 "no wrapper attached"), then accepted 11-16 ms later. Jobs and the work queue retry this; `sessions.sendMessage` does not.

## Impact
Fleet reads are serial, and each tool family costs a search first. Changes to the doctrine reach a running Lookout only at its next fresh conversation.

## Recommendation
Mark the read tools read-only and load the Lookout's few constant tools up front. Run titles without tools. Do not rely on a resume to deliver new instructions.
