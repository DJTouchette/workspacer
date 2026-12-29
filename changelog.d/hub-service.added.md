- **Quitting the app no longer has to stop everything.** Run
  `workspacer service install` once and the app's hub runs as a service of your
  own (systemd on Linux, launchd on macOS): the phone page, notifications, jobs
  and agents go on with the app closed, and it is the same hub, with the same
  sessions, settings and paired phones, when you open it. It starts when you log
  in and again after a crash. `workspacer service remove` goes back. Without it
  the app works as before. See `docs/hub-service.md`.
