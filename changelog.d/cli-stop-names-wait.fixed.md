- `workspacer stop` ends paused agents too, and a name that several agents have
  means the running one, then the newest, so scripts can use a name again.
  `run` says when a name is still in use.
- `workspacer run --wait` prints the answer to its own prompt, not to a message
  that reached the agent later.
