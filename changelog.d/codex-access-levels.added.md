- Codex sessions have two more access levels. **Read only** reads files and runs
  commands that change nothing, and asks before it changes a file or goes online.
  **Own folder only** never asks: it can change files in its own folder and the
  temp folder, and changes elsewhere, git commits and going online are refused.
  Choose one for a new session, a running chat (it applies from the next turn), a
  scheduled job or an agent another agent starts, in the app, on the phone, in the
  terminal client and with `workspacer run --permission-mode`. A resumed, forked
  or handed over session keeps its level. A linked computer needs this version
  too; an older one is refused rather than started with more access.
