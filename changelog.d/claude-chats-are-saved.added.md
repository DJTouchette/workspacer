- Chats with Claude are saved by Workspacer as well, in `chats.db`, those in a
  terminal and those of subagents included. They stay readable and searchable
  after Claude deletes its own transcripts (it does so after 30 days unless
  told otherwise). A chat that you continue with plain `claude --resume` outside
  Workspacer gets what was said there when you open it here again.
- The chats of your earlier Claude sessions are saved too: Workspacer reads them
  from Claude's transcripts, or from its own copies of them, in the background
  after it starts, and at once when you open one. A session whose transcript and
  copy are both gone cannot be recovered. Session history, on the phone as well,
  and `workspacer import-chats` say how many are done, how many had nothing left
  to read and which could not be read, and try those again. Conversations you
  only had outside Workspacer are not touched.
- Deleting a session from History says that the agent's own copy of the chat,
  Claude's or Codex's for example, stays where that program keeps it.
