- You choose how long chats are kept, in Settings, Background, Saved chats.
  **Keep chats** is forever unless you choose a number of days, so no chat is
  deleted until you do. Before a shorter period takes effect, Workspacer says how
  many chats would go and asks. The days count from when a chat was last used,
  and an agent that runs or rests, an open chat or one with unsent messages
  on that computer stays whatever its age.
- **Keep tool output** starts at 90 days. After that the results of tools, the
  output of commands and long inputs are taken out of a chat, which then says
  so. What you and the agent said stays, and so do tool names, short inputs,
  failures, and cards such as boards, plans, questions and edits. This begins a
  week after the update. Choose any other number of days, or Forever to keep all
  output; a shorter period says first how many chats it changes.
- Chats that expire can be written to a backup first, in a folder you choose.
  The backup is read back and compared before anything is deleted; if that
  fails, nothing is deleted and the page says why.
- **Back up now** writes the saved chats of every provider to one file, and
  **Import a backup** brings back those that are not here, each of them once.
  A restored chat can be read, searched and handed over, and continued if its
  agent still has the conversation. The file is a SQLite database with the same tables as `chats.db`. Linked
  machines keep their own settings and chats.
