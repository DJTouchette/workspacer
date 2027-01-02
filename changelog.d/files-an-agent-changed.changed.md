- The desktop app's list of files a turn changed now comes from Workspacer
  itself, not from reading the agent's tool calls, so it names the same files
  with every agent, and those a command changed too. Those are marked "changed
  during this turn", as nothing says for sure that the agent changed them.
  Where Workspacer has no recording of the turn, a click on a file opens it, and
  the list no longer guesses at lines added and removed.
