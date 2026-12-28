- **The `workspacer` command and the terminal client `wks-tui` come with every
  download.** The AUR package and the Linux archive put both on your `PATH`, with
  completions for bash, zsh and fish. In the macOS app, run
  `/Applications/Workspacer.app/Contents/MacOS/workspacer install-cli` once. The
  AppImage starts them by name: `./Workspacer-*.AppImage workspacer ps`. So an
  AppImage, or a link to one, that is itself called `workspacer` now runs the
  command instead of opening the app. The
  Windows installer and the server download now have `wks-tui` too.
- `workspacer completions <shell>` prints the completion script for a shell.
