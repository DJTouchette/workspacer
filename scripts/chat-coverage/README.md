# Chat feature coverage

`RESULTS.md` holds the last results: defects, one row per feature and provider,
and every place that reads a chat.

Drives a real `workspacer serve` with the real agent CLIs (Claude Code, Codex,
Copilot, OpenCode, Pi, and OpenCode as a custom ACP agent) against
`fake_model.py`, a local model that does what the prompt says. No account, no
network. Antigravity has no public package: `agy` here is a stand-in.

- `rig.py`: one isolated install: start, `kill -9`, restart, bus, engine HTTP, MCP, CLI.
- `matrix.py <provider> [transport]`: every plain read, with the agent running,
  stopped, after the engine was killed, and with the provider's files deleted.

Set `COV_S` to a scratch folder and `COV_CLIS` to the CLIs (see `rig.py`).
Point it at another build with `COV_BIN=<dir with workspacer-rust and wks-shim>`.

- `store.py`: the store cannot be opened, a damaged page, a kill in the middle
  of an answer, a long chat, an update from an older build.
- `store_busy.py`: OpenCode's busy first start, and kills after it.
- `juno_*.py`: Juno: questions to a thread, catch-up, summaries, her own chat.
- `agents_*.py`: the hub's MCP tools called by real agents, spawned agents and
  subagents, `workspacer mcp`, the CLI, jobs, titles, boards, push.
- `handoff_*.py`: handoff, fork, revert, resume, delete, chats from a terminal.
- `linked_*.py`: two linked installs: reading, spawning, moving a session.
- `apps_*.py`: the native app under Xvfb and the terminal app in tmux. Needs
  tmux, Xvfb, openbox, xdotool, ImageMagick, tesseract and a software Vulkan.
- `codex_join.py`: when Codex in a terminal says what, against when the engine joins.
- `pr3_*.py`: probes added for PR 3; each says what it tries. `pr3_marked.py` shows who still takes words from a provider's file.
- `web_*.py`: `/m-next`, `/m`, `/remote` and the timeline plugin in Chromium.

`*_lib.py`, `*_common.py`, `*_rig.py` and `*_model.py` are helpers. Each script's
first lines say what it checks and what it takes. A `FAIL` can be a known defect;
rerun one that timed out alone before calling it new.

OpenCode is at full CPU for over a minute on first use of a fresh config folder,
and answers nothing meanwhile. A timeout there is not a chat defect.
