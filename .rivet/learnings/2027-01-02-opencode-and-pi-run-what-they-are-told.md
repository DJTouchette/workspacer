---
title: OpenCode and Pi run every tool unless told otherwise, and both can carry Workspacer's tools
date: 2027-01-02
confidence: high
suggested_doc: claudemon-providers
related_paths:
  - services/claudemon/src/providers/opencode/config.rs
  - services/claudemon/src/providers/pi.rs
promoted: true
---

Checked with OpenCode 1.19.6 and Pi 1.12.0 against a stand-in model.

- Neither asks before a tool runs by default, so a session with Ask access on them
  ran everything. The asking is now part of the launch.
- OpenCode's own `question` tool hangs a session that no OpenCode terminal shows.
- OpenCode takes the LAST permission rule that fits, and a key that is in the user's
  config keeps its place there when `OPENCODE_CONFIG_CONTENT` is merged over it. A rule
  can therefore not be put after the user's by its own name; `bas?` can.
- Pi has an MCP client for extensions (`pi.registerMcpServer`) since 0.99. Tools are
  only offered to the model straight away with `exposure: "direct"`.
- Pi picks Amazon Bedrock by itself when AWS variables are in the environment.
