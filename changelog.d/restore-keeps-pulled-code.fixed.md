- **Restore files to before this turn** no longer undoes code that was pulled,
  rebased onto or merged from a remote since the turn began. Only work done in
  the folder goes back, the agent's own pushed commits included. A file where
  both changed the same lines stays as it is, and the preview says so.
