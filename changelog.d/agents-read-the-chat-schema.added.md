- Agents can ask what a chat can hold (`chat_schema`), and read only the kinds of
  item they need from one (`get_conversation` with `kinds`), such as its plans or
  what was decided on approvals, instead of all of it.
- Agents can ask which files a session changed (`get_conversation` with
  `changedFiles`), with what its commands changed where that can be seen.
