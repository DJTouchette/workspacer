- A job can start its agent in a git worktree of its own instead of the folder
  you are working in. Turn on **Work in a worktree of its own** on the job, or
  when you approve it. Later runs take the same worktree again when no session
  is open in it and nothing in it is uncommitted or unpushed; otherwise they get
  a new one.
