- `workspacer status`, `jobs`, `fleet`, `token` and `cleanup-agents` use the hub
  that `--hub` names, and otherwise find it the way `run` and `ps` do. They could
  act on another hub before.
- When the background hub has stopped, the command line says so before it answers
  from the desktop app's hub, and names the command that starts it again.
