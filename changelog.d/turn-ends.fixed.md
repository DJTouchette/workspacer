- A turn that failed, hit a usage limit or was stopped no longer reads as a
  green "Finished". Sessions say Failed, Limit, Stopped or Interrupted, with the
  reason, in the desktop app, on the phone, in `wks-tui`, in `workspacer ps`
  and in alerts. Failed and interrupted sessions stay in Needs you.
- `workspacer wait` and `--wait` fail with the real reason when an agent was
  stopped mid-task or ended on an error.
