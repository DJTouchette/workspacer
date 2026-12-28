---
title: A linked machine drops who sent a message
date: 2026-12-27
confidence: high
suggested_doc: mcp-tool-facade
related_paths:
  - services/hub-rs/src/mcp.rs
  - services/hub-rs/src/admission.rs
  - services/hub-rs/src/services/sessions/service/handlers.rs
  - crates/workspacer-kernel/src/agent_message.rs
promoted: false
---

# A linked machine drops who sent a message

## Observation
An agent's `send_message` gets its `[fleet] session:… (name) says:` line from the hub that delivers it, which knows the sender from the `callerSessionId` the MCP facade stamps. Admission drops that stamp from any credential that may not assert a session, a hub link's included, so a `hub:<peer>/sessions.sendMessage` arrives with no sender and no line. For the assistant the facade therefore writes the line itself before it forwards. Other agents' messages to a linked machine still arrive unnamed.

## Impact
Attribute a routed message on the sending side; anything the receiving hub adds from `callerSessionId` never happens for one. The line is a wire format: write and read it through `workspacer_kernel::agent_message`, and keep `contracts/agent-message-cases.json` and the two phone pages in step.
