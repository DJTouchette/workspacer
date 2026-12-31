# Chat feature coverage

Drives a real `workspacer serve` with the real agent CLIs (Claude Code, Codex,
Copilot, OpenCode, Pi, and OpenCode as a custom ACP agent) against
`fake_model.py`, a local model that does what the prompt says. No account, no
network. Antigravity has no public package: `agy` here is a stand-in.

- `rig.py`: one isolated install: start, `kill -9`, restart, bus, engine HTTP, MCP, CLI.
- `matrix.py <provider> [transport]`: every plain read, with the agent running,
  stopped, after the engine was killed, and with the provider's files deleted.

Point it at another build with `COV_BIN=<dir with workspacer-rust and wks-shim>`.
