# The hub as a service

The desktop app runs its hub in its own process. Quitting the app stops the phone
page, notifications, jobs and every agent. `workspacer service` runs that same hub in
a process of its own, which the user's service manager starts at login, and the app
becomes a client of it. It is opt-in: without it, nothing about the app changes.

```bash
workspacer service install    # set it up and start it
workspacer service status     # running? where, which version, where its log is
workspacer service restart    # agents keep running
workspacer service stop       # until the next login, or until the app is opened
workspacer service remove     # the app runs its own hub again
```

It is a systemd user service on Linux and a launch agent on macOS. Windows is not
supported.

## Design

**One set of data.** The service opens the app's own data folder (`state.db`,
`chats.db`, `config/`, `hub/`), not the one `workspacer serve` uses. The same sessions, settings,
paired phones, linked machines, jobs and ports are there before and after, in both
directions, and nothing is migrated. That is also why the app does not show it as a
linked machine: it is the app's hub, run elsewhere. `Desktop`
(`services/hub-rs/src/desktop.rs`) says which stores and ports that hub uses, for the
app and the service alike.

**One owner at a time.** The session database is locked by whoever runs the hub. Two
hubs on one folder cannot happen; the second fails to start and says so. `install`
while the app is open with its own hub sets the service up and asks for the app to be
reopened, and `start` refuses.

**The unit file is the switch.** There is no setting. When the app starts with
`--local`, as its launcher does, it looks for the unit
(`~/.config/systemd/user/workspacer-hub.service`, or
`~/Library/LaunchAgents/dev.workspacer.hub.plist`) and for its own data folder in it:

| | Without the unit | With it |
|---|---|---|
| Start | runs the hub in its process | starts the service if it is not running, then connects to it with the owner's token |
| Quit | stops the hub and its agents | leaves both running |
| Window title, names, pins, archive | filed under this install | the same |
| Second launch | raises the first window | the same |
| `--rust-local-dir`, `--bus`, `--demo` | as named | as named; the service is never used |

If the service cannot start, the window says why, where its log is and how to go
back. The app does not quietly start its own hub instead: the service may come up a
moment later and find its data taken, and phones would come and go with the window.

**Agents.** Each agent runs under `wks-shim`, so it outlives a hub that crashed. A
service manager would undo that: systemd ends everything a service started when the
service ends. The unit says `KillMode=process`, and `OOMPolicy=continue` so that one
agent running out of memory does not end the rest. launchd has
`AbandonProcessGroup`. After a crash the hub is started again and picks its agents
up. `stop`, `remove` and logging out end the agents in order, as quitting the app
does, and `stop` and `remove` refuse while agents are working unless given `--force`.

**Updates.** The running hub records its version and the program it came from. When
the app starts and the installed program is another version, it restarts the service
with the agents left running. So updating the package and reopening the app, or
updating from Settings → About, updates both. `workspacer service restart` does it
without the app.

**PATH.** A service manager does not read the shell profile, where `claude`, `codex`
and `node` are often put on the `PATH`. The service asks the login shell for it when it
starts, as the app does when a launcher starts it.

**Stopping is a file, not a signal.** `stop` and `restart` use the request file of
`workspacer shutdown`, which can say whether agents are to be left running. Told to
leave them, the hub ends with exit code 75 and the service manager starts it again, so
a restart that is interrupted still brings it back. A plain
`systemctl --user restart workspacer-hub` works too, but ends the agents.

## Good to know

- systemd ends a user's services when they log out of their last session.
  `loginctl enable-linger` keeps them.
- At login systemd may start the service before the desktop has given it the
  variables of the session, such as `SSH_AUTH_SOCK` and `WAYLAND_DISPLAY`. Agents
  then have no ssh agent and cannot open windows. `workspacer service restart` picks
  them up and keeps the agents that run. If the desktop never gives them to systemd,
  run `systemctl --user import-environment SSH_AUTH_SOCK WAYLAND_DISPLAY DISPLAY`
  first. A fixed `SSH_AUTH_SOCK` can be set for good with
  `systemctl --user edit workspacer-hub`.
- `systemctl --user edit workspacer-hub` adds settings that a later `install`
  keeps.
- The service starts the program it was set up with. After moving or renaming it, an
  AppImage of another version for one, run `workspacer service install` from the new
  one.
- Run `workspacer service remove` before going back to a release without this command:
  that release does not know the service has its data open. Settings → About refuses
  to roll back to one until then.
- Run `workspacer service remove` before uninstalling. The archive's uninstaller does
  it; a package manager runs as root and cannot.

## Left out

- A switch in Settings.
- Windows.
- A service for `workspacer serve` on a machine with no desktop app. The unit in
  [background-agents-cli.md](background-agents-cli.md) does that.
