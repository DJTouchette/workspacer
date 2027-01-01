- After `/clear` in a Claude terminal, what you type goes on in the chat of that
  terminal. It could land in the chat of another Claude session in the same
  folder, or in a session of its own. Terminals that were open during the update
  get this once you start them again.
- After `/clear` in a Claude session, a resume and a fork go on from where you
  were, not from before the `/clear`, stopping the session no longer adds old
  errors to its chat again, and its cost counts what came before and after.
- `/rewind` in a Claude terminal no longer takes what you said in another of its
  conversations out of the chat.
- A message sent right behind a `/clear` to a Claude terminal that is at work is
  no longer dropped.
