- An agent started on a linked machine reports to the one that started it: its
  progress notes, its final message and result, and that it stopped, was cut off
  or needs a decision, also after either machine restarts. Both machines need
  this version.
- Copilot, Antigravity, and Codex with an API key can be started on a linked
  machine. Before, only Claude and Codex with a ChatGPT login could. A refusal
  now says what is wrong: not installed, not signed in, or an agent that only
  runs on its own machine.
- A scheduled job can start a custom ACP agent (`acpAgent`).
