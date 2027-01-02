- When a Claude terminal ends before it came to a message, the chat says so also
  if another message was sent together with it. So it does when more messages
  wait than are kept, and the one that made room is not sent late after a
  restart.
- Messages that a Claude terminal takes together, long ones, and ones whose text
  it changes (a path to an image, colour codes) are in the chat once when
  Workspacer or the terminal ends right behind them, and are not told as lost.
  So is a message that went out behind a draft in the terminal, or behind a prompt
  that an interrupt had put back.
- Messages that wait for a busy Claude terminal are still there after a restart
  of Workspacer. The update to this version still loses them once: the version
  before does not keep them.
