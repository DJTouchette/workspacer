- Agents that Juno starts on a linked machine report back to Juno like those on
  your own machine: when they finish, get stuck, need a decision, are stopped or
  have news. Juno and the agent can message each other. Both machines need this
  version; Juno says so when the other one is older.
- An agent on a linked machine also reports when it answers a later message, not
  only the first time it finishes.
- `close_session` closes an agent on a linked machine. Before, it looked for it
  on this one.
