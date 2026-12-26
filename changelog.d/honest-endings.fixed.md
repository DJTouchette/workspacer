- Juno and parent agents are told how an agent really ended: it failed and why,
  you stopped it, its process ended, or the app closed under it. The card says
  so too, instead of a green "Finished".
- An agent that is only waiting for its own children no longer counts as
  finished for Juno. Its parent is told how many are still running.
