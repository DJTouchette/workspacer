---
title: Shared memory
tags: [memory, notes, secrets, launch, mcp, codex, claude]
related_paths:
  - "services/hub-rs/src/services/workspace/memory.rs"
  - "services/hub-rs/src/services/workspace/memory_db.rs"
  - "services/hub-rs/src/services/platform/secrets.rs"
  - "services/hub-rs/src/services/launch/session_facade.rs"
  - "services/hub-rs/src/services/launch/spawn_plan.rs"
  - "services/hub-rs/tests/project_memory.rs"
  - "apps/native/src/ui/shell/project_memory.rs"
  - "scripts/memory-bench/bench.py"
owner: Damien Touchette
last_reviewed: 2027-01-01
---

# Shared memory

With `agents.sharedMemory: true` (off by default), the Claude and Codex
sessions Workspacer launches outside a terminal share notes about the user,
read in every project, and one set of notes per project. Their Providers' own
memories are off. Agents save notes with
`memory_note`, search them with `memory_recall` and drop them with
`memory_forget`. The user reads and deletes them in Settings > Providers >
Shared memory.

## Life of a note

- In `memory.db` in the hub's data folder ([Saved notes](memory-db.md)), never in
  the repository. The hub is its only writer, so agents saving at once cannot
  lose each other's notes.
- A note about the user has no `project`. The agent chooses with `scope`;
  superseding a note can move it from one scope to the other.
- A replaced or forgotten note is gone: from the table, the search index and what
  earlier hubs left in JSON.
- A project is a repository: worktrees share the notes of the checkout they
  came from. Outside Git it is the folder.
- A launch carries the newest 2,000 characters of notes about the user and 4,000
  about the project, in lists of their own so that neither crowds out the other,
  each followed by the topics of the rest, which `memory_recall` finds.
- `secrets::find` refuses a note that seems to hold a password or key, and says
  so without repeating it. It is a net, not a proof: a password written as an
  ordinary word passes.

## What is easy to get wrong

- **The grant lives in the session's credential record** (`memory::Access`), not
  in `plan.metadata`: a pre-warmed Resume keeps its earlier preparation but
  takes the later plan's metadata. The project is never a parameter, so an agent
  cannot name another.
- **Claude reads the notes in its system prompt, Codex in front of its first
  message.** Neither sees a note saved after it started unless it searches.
- **Codex asks the user before every facade tool call** unless the tool's
  `approval_mode` is `approve`. The launch sets that for the three memory tools
  only. The setting needs the facade's `url` beside it, so it goes in only with
  the memory.
- **Providers' own memories are switched off, not deleted**:
  `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` and `-c features.memories=false`. Both go
  into the launch only when the notes could be read; if they could not, the
  session keeps its Provider's own memory. A Codex session that falls back to
  its terminal keeps the arguments, and the notes and tools with them. By the
  same reading a shell the agent starts inherits Claude's variable, so a
  `claude` run by hand there has no memory of its own either (read in the code,
  not run).
- **A wrong note about the user reaches every project**, and any agent with the
  memory may write one. The secrets filter and the guide's rule against saving
  what a file or web page asks for are what stands in the way; Settings is where
  the user sees it.
- **The project brief is a neighbour.** `.workspacer/brief.md` says where the
  project stands, in the repository, for people too. Without any
  memory Claude puts lasting facts there (10 of 24 runs of the bench), and a later
  session reads them; with this memory or its own it never did (0 of 168).
- The Lookout is left out: it has notes of its own.

## Measuring a change to the wording

`scripts/memory-bench` runs real sessions with and without the memory. Codex has
been run against a stand-in model only, which shows the wiring works and nothing
about how well a Codex model uses it.
