- `workspacer run` and `workspacer serve` start again after the desktop app has
  been used: its window settings no longer count as a lost hub ("STATE LOSS").
  When a hub's credential really is gone, `--allow-new-token` now works with `run`
  and `serve --detach` too.
