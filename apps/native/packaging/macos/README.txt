Workspacer (macOS)

Drag Workspacer to Applications.

Release builds are notarized by Apple once the project's Developer ID
signing is set up, and then open normally. A build that is not notarized
(signed ad hoc: nightlies and builds made before signing was set up) is
blocked on the first launch of a downloaded copy. Clear the quarantine flag
once, in Terminal:

    xattr -cr /Applications/Workspacer.app

To see which kind you have: `spctl -a -vv /Applications/Workspacer.app`
prints "source=Notarized Developer ID" for a notarized build.

Then open Workspacer normally. It runs its own local engine and picks up the
PATH from your login shell, so Claude Code, Codex, Node and Git are found the
same way as in a terminal. Agent providers are separate installs.

The command line tools are inside the app. This puts `workspacer` on your PATH
(it starts, follows and answers agents from a terminal):

    /Applications/Workspacer.app/Contents/MacOS/workspacer install-cli

The terminal client is wks-tui in the same folder.

Updates: Workspacer checks for new releases and, when Workspacer.app is in a
folder you can write (Applications normally is for an administrator),
installs them from Settings > About > Install and restart. The new .dmg is
checked against the release's SHA-256 and with codesign (a notarized build
must come from the same Developer ID team; an ad hoc build gets the integrity
check only), copied beside the app, and swapped in when the app closes. The
version it replaced is kept as .Workspacer.app.previous for 14 days so you can
roll back from the same page; a rollback does not undo data or config
upgrades. Otherwise, download the new .dmg and replace the app. Your
sessions, settings and logs are kept either way.
