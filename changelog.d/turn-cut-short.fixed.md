- A turn that an agent refused, or that came to its token or request limit, counts
  as failed with the reason, for managers, `workspacer send --wait`,
  `logs --last`, scheduled jobs and notifications. Pi and OpenCode say it once
  they have given up on the turn, and until then it counts as running. An
  older Pi does not say when it has: its turn fails after 30 quiet seconds.
- An OpenCode turn that failed no longer shows as finished a moment later.
- `workspacer send --wait` no longer reports the turn before when yours was very
  short.
