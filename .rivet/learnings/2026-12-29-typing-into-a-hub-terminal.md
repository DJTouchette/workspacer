---
title: The hub can tell whether a terminal it owns is at its prompt, but not at once
date: 2026-12-29
confidence: high
suggested_doc: hub-process-supervision
related_paths:
  - services/claudemon/src/shell_jobs.rs
  - services/hub-rs/src/services/sessions/terminals/runs.rs
promoted: false
---

# The hub can tell whether a terminal it owns is at its prompt, but not at once

## Observation
A shell's terminal foreground process group equals the shell's own pid when it waits at its prompt (`claudemon::shell_jobs::at_prompt`, Unix only). A shell that is still reading its startup files, or that has just been sent a line, looks the same as one at its prompt. Windows has no such group: there, "has no child process" stands in for it.

## Impact
Typing a command and at once asking whether it runs answers "at the prompt", so a second click would type it twice.

## Recommendation
Treat a command typed in the last few seconds as running (`SETTLING`), and only then trust the foreground group.
