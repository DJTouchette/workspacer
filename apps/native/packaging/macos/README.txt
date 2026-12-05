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

Updates: Workspacer checks for new releases and tells you when one exists;
install it by downloading the new .dmg and replacing the app. Your sessions,
settings and logs are kept.
