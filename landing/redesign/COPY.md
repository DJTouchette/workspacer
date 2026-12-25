# Home page copy deck (stage 1)

What the home page may say, checked against main plus #68 to #72. Sources with
`path:line` are in `facts/*.md`. Each design writes its own headline and
sentences in its own voice, but every claim must be one of these. If you want a
claim that is not here, find it in `facts/` or leave it out.

## The one idea

You run several coding agents at once. work{spacer} keeps them in one list,
sorted by who needs you, lets them hand work to each other, and lets you answer
from wherever you are: the desktop app, your phone, or a terminal.

## Say these

**The list**
- One list for every agent: needs you, working, inactive. A finished one stays under "Needs you" until you look.
- Agents started by another agent sit under it.
- The phone shows the same list: same order, same names, same words.
- Set one aside until this evening, tomorrow or next week. It comes back early if it needs you. (Triage view)
- Ctrl/Cmd+J jumps to the next agent waiting on you.

**Answering**
- Approvals, questions and plans are cards in the chat they belong to. Real buttons: "Allow once", "Deny", "Deny with note…". You see the command or the diff first.
- Type while it works: it reads your message at its next step. Or queue it for after the turn.

**Which agents**
- Start Claude Code, Codex or Antigravity. Add any agent that speaks ACP (in the config file). Agents can also call GitHub Copilot.
- Your own CLIs, installed and signed in with your own accounts. Nothing is proxied through us.
- Out of Claude for the day? Continue with Codex in the same folder, from a written summary. And back again.

**Agents that call each other**
- Any agent can start another, on a different provider, hand it one clear task, and end its turn. It is woken when the child finishes or gets stuck.
- A child can work in its own git worktree, on its own branch. It is a full session: open it, message it, approve for it.
- Quotable from the skill, verbatim: "After spawning, end your turn. Do not poll."

**Juno**
- An assistant that watches the other agents. Ask what finished, what is stuck and what needs you. It can start work and tell you when something is done.
- MUST appear near any Juno claim: Juno and the agents it starts have full access unless you change it. Juno's row is in the Triage view.

**Code and pull requests**
- Everything a branch changed in one list, committed or not. Stage, commit, push and open the pull request there.
- The agent hears about its own pull request: review comments, failed checks by name, requested changes, conflicts, the merge. It is told while it is idle, and can answer the thread.
- Uses the `gh` or `az` sign-in you already have. GitHub, GitHub Enterprise and Azure DevOps.
- Someone else's pull request, reviewed by an agent in its own checkout, with none of that branch's hooks or config loaded. Nothing is posted for you.
- See which files each turn changed. On Claude, put them back.

**Tickets and jobs**
- "Start work" on a Jira ticket fills in the session, a worktree and a branch named after it.
- Agents can propose a Jira change through Workspacer. It is not sent until you approve it.
- Ask any agent for a job, such as "every weekday at 7, run the tests". A schedule waits, switched off, until you approve it, and survives a restart.

**From your phone**
- A page your own computer serves. No app store and no account.
- Read, reply, approve, deny with a note. With Full control: answer questions, start Claude or Codex, read the diff, run jobs.
- A notification when an agent needs you, with the page closed. On an iPhone, add the page to your Home Screen first.
- Off until you turn it on, then reachable only over your own Tailscale network. Pair with a QR code that works once, within ten minutes. Revoke any phone in Settings.
- Three levels: "Read-only", "Triage" (the default), "Full control". A Triage phone cannot message an agent that never asks for permission.

**Other machines**
- Link your machines and their agents join the same list. Reply and approve across all of them. (Files, terminal and git stay on the machine they belong to.)
- Put the hub on a server. It can sleep when nothing runs and wake when you open it.

**No window at all**
- `workspacer run "Fix the flaky login test"` prints an id and returns. Then `ps`, `logs`, `send`, `wait`, `approve`, `deny`, `answer`, `stop`.
- An agent that needs an approval waits. Being unattended never widens what it may do.
- MUST appear near the terminal: the command comes with the server download (Linux x64, Apple Silicon Mac, Windows).
- Only ever show this output, exactly (columns line up in monospace):

```
$ workspacer run "Fix the flaky login test"
3f2a91c0
$ workspacer ps
ID        STATE           NAME     PROVIDER  PERMISSIONS   ACTIVE  DIRECTORY
3f2a91c0  needs approval  ship     claude    ask           12s     ~/code/api
  Bash: make release
  workspacer approve 3f2a91c0   or   workspacer deny 3f2a91c0 REASON
77e01b4d  working         billing  codex     full-access   3s      ~/code/api
b81c5e2f  idle            login    claude    accept-edits  4m      ~/code/web
$ workspacer approve ship
Approved for 3f2a91c0: Bash: make release
```

**What it is made of**
- A native app written in Rust. No Electron, no browser inside. MIT.
- No account, no telemetry, no server of ours. (The agents talk to their own providers. The app checks GitHub and npm for updates.)
- If the app updates or crashes, your agents keep running. (App only: the server download has no `wks-shim`, so a hub crash there ends them.) Quiet Claude and Codex sessions pause after 30 minutes and pick up on your next message.
- Eight themes, or make your own. Vim keys, on by default.
- Downloads are 32 to 37 MB (v0.171.0). Do not print a size per platform.

**The honest list** (every design has one, in its own form)
- Alpha, made by one person. Things break between releases.
- Builds are unsigned. Windows warns you, and macOS needs one command.
- Quitting stops your agents, unless you turn on "Keep running when closed" or use the background hub.
- Worktrees separate branches, not machines. It is not a sandbox.
- Pull requests: GitHub and Azure DevOps. Tickets: Jira. Nothing else yet.
- The agents are not equal. Codex has two access levels, Claude has five. Copilot never asks for approval.
- The phone has no terminal, no commit and no push.
- You need the agent CLIs installed and signed in.

**Getting it** (section id `get`)
- Windows x64 installer. macOS .dmg for Apple Silicon and for Intel. Linux x64 and arm64, as an archive or an AppImage.
- All link to https://github.com/DJTouchette/workspacer/releases/latest for now. Highlight the visitor's OS with a few lines of JS (never guess Apple Silicon against Intel).
- From source: `git clone https://github.com/DJTouchette/workspacer`, `cd workspacer`, `make run-native-local`.

## Never say
Fleet Manager, workflows, OpenCode, Pi, voice, plugin panes, plugin manager or
marketplace, comment on diff lines, merge button, GitLab, Bitbucket, Linear,
GitHub Issues, webhooks, "undo any agent's edits", "same context", "one-click
linking", "your code never leaves your machine", "no network calls", "one
binary", memory or speed numbers, the terminal client, `/m`, `/remote`, Fly,
the number of tools, invented users, quotes, logos or stats. Do not mention pull
request numbers or "coming soon": write as if everything above has shipped.

## Voice
Plain, warm, short. Everyday words. One idea per sentence. Say what a person
does or gets, not how it is built. Dry humour is welcome, slogans are not.
No em dashes and no en dashes anywhere (not in comments, titles or alt text
either). No "not X, but Y". No groups of three for rhythm. Sentence case.
The name is written work{spacer} in the logo and headings, Workspacer in prose.

## The made-up story in the screenshots
Project acme. "Fix uploads after sleep" (Claude) waits to run `cargo test
--workspace`; its child "Review the upload queue" (Codex) finished; "Check it on
Windows" (Codex) works. "Billing export to CSV" (Codex) asks how refunds should
show. "Dark mode for settings" and "Write the upload guide" work. "Faster search
on long lists" finished: its pull request had a failed Windows check and a
comment from Sam, and it fixed both. Say once, small, that the screenshots show
a made-up project.

## Links
Nav: Docs `https://www.workspacer.app/docs.html`, Plugins `.../build-plugin.html`,
API `.../build-client.html`, Internals `.../build.html`, Enterprise
`.../enterprise.html`, GitHub `https://github.com/DJTouchette/workspacer`,
Download `#get`. Footer: the same plus Releases.
