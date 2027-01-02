---
title: Codex's newer models get their tools in the request's input
date: 2027-01-02
confidence: high
suggested_doc: claudemon-providers
related_paths:
  - services/hub-rs/src/services/shell/provider_utilities/reader.rs
promoted: false
---

Codex 0.180 sends the models of its catalog with `use_responses_lite` (all but
`gpt-5.5`) no top-level `tools`: they are in an `additional_tools` item of `input`.
A missing `tools` is no proof that there are none.

Switching features off (`--disable …`) does not take these models' tools away: the
catalog entry itself turns on code mode (`tool_mode`, an `exec` with the others inside
it), `apply_patch`, the clock, tool search and subagents. A copy of `codex debug
models` with those fields cleared, given as `-c model_catalog_json="<path>"`, does.

`-c mcp_servers.<name>.enabled=false` for a server that is in no config file, such as a
plugin's, ends Codex with "invalid transport". List the servers with `--disable plugins`.

Copilot keeps what a `-p` run was sent in `session-state/<id>/` and in
`session-store.db`, and has no command to delete a session.
