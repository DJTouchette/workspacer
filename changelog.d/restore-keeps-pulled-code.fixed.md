- **Restore files to before this turn** no longer undoes code that was pulled,
  rebased onto or merged from a remote since the turn began. Only work done in
  the folder goes back, the agent's own pushed commits included. A file whose
  local and pulled changes cannot be told apart stays as it is and is listed,
  and the preview warns when the folder is on another branch by now.
