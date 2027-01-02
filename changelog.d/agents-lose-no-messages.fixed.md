- OpenCode's questions for approval are shown and can be answered. Before, the
  turn waited forever.
- Messages waiting for an Antigravity or custom ACP agent are sent after a
  restart of Workspacer instead of being lost.
- A Copilot turn that was cut off while it started runs again, or the chat says
  that it was lost.
- The first message to a Pi terminal is sent once Pi is ready for it.
- The first message to a Codex that runs only in its terminal, because its
  app-server did not start, is sent too. It used to go out with the second one.
- Workspacer no longer answers a question that such a Codex asks in its terminal:
  whether to trust the folder, how to sign in, whether a command may run, or
  something that takes a text, like a form or a new name.
  Your message waits until you have answered, and the chat says so.
- A message to such a Codex that ends in a word with `@` or `$` is sent and no
  longer runs into the next one. Nor does one that begins with a command Codex
  does not know, or not while it works: the chat says that Codex did not get it.
- Such a Codex never shows what another one in the same folder was told. That
  could happen when it started within seconds of the other's last reply.
- Messages for an OpenCode or Pi terminal that is still starting are in the chat
  at once and are not lost by a restart, and right after a restart the chat has
  them from the start. A slow or failed start says so.
- What a Pi terminal said last is saved when you stop it.
- After a crash or a power cut, a session that is started again at once keeps
  what its last agent said, in its place.
- When a session ends before the agent got your last messages, the chat says so.
- A second click on an OpenCode approval no longer answers the next one, and an
  approval that an OpenCode subagent asks for is shown.
- OpenCode gets messages in the order you sent them.
- A Copilot session at rest goes on after an update of Workspacer.
- An approval given in the terminal app, or on the older phone and browser pages,
  goes to the request that was on screen and never to the next one.
- Closing Workspacer waits for what its agents still say, so the end of a chat
  is not lost on a busy machine.
- After a restart of Workspacer, an OpenCode that answers late still shows the
  approval it waits for, and can be stopped, also when it hangs.
  A message to it is in the chat at once, after what the agent said before, and
  a stop is for the messages it has not got yet too.
- After a power cut, resuming a session no longer shows its last message twice
  and calls it not received.
- Workspacer starts at once when another program keeps its saved chats busy.
- A message sent at the moment its session ends is in the chat, or you are told
  that it was not sent.
