- When a check fails on a session's GitHub pull request, its agent now gets the
  end of the failed job's log, not only the check's name and link. It can read
  more of the log and run a failed check again, a few times at most. Logs are
  masked for secrets, cut to size, and passed on as build output rather than
  as instructions.
