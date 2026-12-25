# Facts: everything around the chat (git, PRs, files, jobs, tickets, plugins, tools, usage)

Paths are relative to scratchpad/combined. N = apps/native/src, H = services/hub-rs/src.
Tags: no tag = already on origin/main. [#68] etc = needs that PR. [new] = on main but NOT in the
last release, 0.171.0 (listed under Unreleased), so it is not in today's download either.
(#72 contains all of #68's commits, so every [#68] item also arrives with #72.)

## 1. Changes (git review)
- Page called "Changes", `g d`. Tabs: "Branch", "Changed (N)", "Files", "Commits". N/ui/workspace/review.rs:1189-1217
- "Branch" view: everything the branch changes against its base, committed or not, in one list. So an agent that commits as it goes can still be reviewed whole. H/services/workspace/git/branch_review.rs, N/ui/workspace/review/branch.rs [new]
- Base is picked for you (open PR's target, else closest of default branches and the commit the agent's worktree started from); "vs main" menu changes it. branch.rs:576-589 [new]
- Unified diff, old and new line numbers, syntax highlighted, up to 20,000 lines. N/conversation/diff.rs:7; N/ui/kit/syntax.rs:1
- Stage / Unstage per FILE, "Stage all", "Unstage all", "Commit", "Commit N staged", "Publish branch", "Push ↑N", "Pull ↓N", "Discard…". review.rs:1457-1548, 1628
- Pull only fast-forwards. H/services/workspace/git.rs:1141. Push is always the checked-out branch under its own name, never forced. H/services/workspace/pull_requests/create.rs:14-20, git.rs:1240
- "Commits" lists the last 50 and marks the unpushed ones. apps/native/README.md "Changes" bullet
- Commit hooks get up to ten minutes; Pull uses saved git credentials. git.rs:149-155 [#68]
- Review re-reads itself when the agent finishes a turn and keeps your place. CHANGELOG Unreleased/Fixed [new]
- NOT THERE: commenting on lines of a diff. docs/branch-review.md:3-4 says "line comments are not" built, and review.rs has no comment UI. Do NOT claim "comment on the diff". What exists: "Send to agent" / "Send unresolved to agent" on PULL REQUEST review threads (pull_request.rs:1124, 1313), and "Quote" for selected CHAT text (N/ui/conversation/quotes.rs:173).
- NOT THERE: hunk staging, side-by-side diff, merge/rebase, branch switching, stash. No merge-PR button (GitProvider trait has none: H/services/workspace/pull_requests.rs:53-125).

### Undo a turn
- Under each turn that changed files: "Changes in this turn · N files +a −d", opens the turn's files and diff. N/ui/sessions/turn_changes.rs:1-12 (in 0.171.0)
- Every provider gets git snapshots taken before and after a turn, in hidden refs; index, HEAD, branch and stash untouched. CHANGELOG 0.171.0 "Turn checkpoints"
- Putting files back: "Restore files to before this turn" for providers with no rewind; Claude has "Rewind files to here", Codex "Undo from here". It previews first and can itself be undone. turn_changes.rs:4-12
- Limits: git work trees only; ignored files and submodules untouched; newest 500 snapshots per repo, max 30 days. CHANGELOG Unreleased/Changed [new]

## 2. Worktrees
- New session form switch: "Isolated worktree". N/ui/launch/worktree.rs:100. Branch is `wks/<name>`. H/services/workspace/worktrees.rs:305
- Choice remembered per project (0.171.0 changelog). Dependency folders are linked in and per-project setup commands run (`projects.<path>.worktreeSetup`). worktrees.rs:658-661, 796, 859
- While setup runs, the session names the command and the window stays free. [#68]
- A nameless worktree is called after the first words of its task. [#68]
- Workspacer never deletes a worktree or branch. worktrees.rs:1-2
- It does clean build output (node_modules beside package.json, target beside Cargo.toml) in stopped agents' worktrees, checked every 15 minutes. On by default (Windows only reports). Label: "Clean up stopped sessions' build output". N/ui/shell/hub_settings.rs:386-441; H/services/workspace/worktrees/artifact_cleanup.rs:1

## 3. Pull requests
### Providers and sign-in
- GitHub, GitHub Enterprise and Azure DevOps. Exactly two kinds in code. H/services/workspace/pull_requests/remote.rs:13-19. No GitLab, no Bitbucket (test asserts a gitlab URL is not a remote: remote.rs:347).
- Auth: your existing `gh` or `az` sign-in on the machine the hub runs on. Token kept in memory only. No OAuth app, no token to paste. H/.../pull_requests/credentials.rs:1-5
### Create
- "Create pull request" in Changes: Title, Description, "Base branch", "Open as a draft". Drafted from the branch's commits. N/ui/workspace/review/create_pr.rs:495-685 (0.171.0)
- "Write with AI" writes title and description with your automatic-titles model; "Undo" brings back yours. create_pr.rs:592, 606; H/.../create.rs:3-11 [#68]
- Draft names the attached ticket: key in title, link in description. create.rs:11 [#68]
- Agents can open one too: tool `create_pull_request`. H/mcp/pull_request.rs:39
### Linked PR: what reaches the agent
- A session links itself to the open PR of its branch (lookup every 5 min), or you paste a URL, or the agent opens it. H/services/sessions/service/pull_request_watch.rs:4-5, 42; N/ui/workspace/pull_request.rs:703-706
- Read every 2 minutes. pull_request_watch.rs:43
- The agent is TOLD about: new review comments (0.171.0); approvals, requested changes, review summaries; CI failed (once per commit, after every check ended, failing checks named); CI passing again; merged or closed. pull_request_watch.rs:6-22, 263-300 [new]. Conflicts with the target branch [#68]
- Only while the agent is idle, at most every 5 minutes per session. H/services/sessions/service/watch.rs:9, 36, 243
- What it is asked: "CI failed: open the failing checks, find out why, and fix what this branch broke." and "resolve the conflicts so that both sides' changes are kept, run the tests, and push." services/hub-rs/assets/link-update-messages.json
- Agent can read threads, reply, resolve, comment, as you (tools `pull_request`, `reply_pull_request`, `resolve_pull_request_thread`, `comment_pull_request`). H/mcp/pull_request.rs:24-39
- Shows in chat as a Workspacer card, not as a message you typed. H/services/sessions/link_updates.rs:1-6 [new]
- Off switches: "Link a session to the open pull request of its branch", "Tell the agent about new comments, reviews, failed checks and merges". N/ui/shell/hub_settings.rs:689, 700
### Pull requests page [new]
- "Pull requests", `g r`: "Waiting for your review" and "Your open pull requests" across your projects' repos, with checks, reviews, conflicts. N/ui/workspace/pr_inbox.rs:21, 232-239
- "Your review": comment, approve, request changes, against the commit you looked at; refused if new commits arrived. pr_inbox.rs:495-564. Only the hub's owner can submit; agents cannot. docs/pull-requests.md:44
- "Review with an agent": new session, own worktree at the PR's head, forks included, "Ask" access; no hooks, no setup, no project MCP config loaded. Draft only: nothing is posted. pr_inbox.rs:414; H/.../pull_requests/checkout.rs; docs/pull-requests.md:52-90
- Not background-polled: read when opened or on "Refresh". A review is one text for the PR; line comments need the browser.

## 4. Tickets
- JIRA ONLY (Cloud, Server / Data Center). H/services/workspace/tickets.rs:144-145. No Linear, no GitHub Issues (a GitHub issue can only be attached to a session as a link: H/services/sessions/session_references.rs:259).
- Setup: site + API token (or `JIRA_API_TOKEN`), or Atlassian CLI `acli jira auth login`. acli sign-in is read-only: writes need a token. docs/tickets.md:24-35; N/ui/workspace/tickets.rs:27, 748
- "Tickets" page, `g i`: open tickets assigned to you, description, comments, attachments with "Preview" and "Save", parent and sub-tasks. tickets.rs:17, 671-832
- "Start work": fills the New session form: name `PROJ-7 Fix login`, message quoting the ticket, "Isolated worktree" on, branch like `wks/proj-7-fix-login`. Nothing starts until you press Start. tickets.rs:623; N/ui/launch/ticket.rs; docs/tickets.md:38-55 [new]
- Optional "Move to In Progress" once the session has started. [new]
- You can "Comment" (Markdown), change status, "New ticket" (also in Ctrl+K). N/ui/workspace/ticket_writes.rs:499, 784, 1200 [new]
- Agents read with `get_ticket`, `search_tickets`, and can only PROPOSE with `propose_ticket_change`. You see the whole change with "Approve and post" / "Approve and move" / "Approve and create", "Edit", "Reject…". N/ui/workspace/ticket_proposals.rs:1028-1057; H/services/workspace/tickets/proposals.rs:1-12 [new]
- Approve from your phone at /m-next: off until you turn on "Can approve ticket changes" for that phone; needs Full control. docs/tickets.md "Decide on your phone" [new]
- Honest limit, in the app's own words: "An agent that can use a signed-in acli or Jira's API from its shell can still change tickets without asking." ticket_proposals.rs:24
- Agent is told when others comment, move, or edit the description of an attached ticket; up to 5 tickets a session. H/services/sessions/session_references.rs:39; H/services/sessions/service/ticket_watch.rs:46 [new]
- "In a session" mark on tickets already being worked on; click opens it. tickets.rs:422 [#68]

## 5. Jobs
- Page "Jobs", `g j`, tabs "Jobs" and "Runs"; groups "Needs your approval" and "Scheduled"; actions "Approve", "Reject", "Pause", "Resume", "Run now", "Remove". N/ui/fleet/jobs.rs:165-167, 274-295, 875-922
- WHEN (4 triggers): every N minutes, daily at a time on chosen weekdays, once, on demand. H/services/scheduling/jobs.rs:203-222
- WHAT (3 actions): start an agent with a prompt, run a shell command, call a hub method. jobs.rs:225-267. No webhooks, no event triggers, no "run when X happens".
- An agent job can first run up to 4 check steps (shell or call) whose output goes into the prompt; "skip if empty / unless it matches" means no agent is started when there is nothing to do. jobs.rs:240-262
- No form: jobs are written by agents. Footer: "To add or change a job, ask any agent. What it proposes waits here, switched off, until you approve it." N/ui/fleet/jobs.rs:22
- Empty state sample: "every weekday at 7, run the tests and wake an agent if anything fails." fleet/jobs.rs:24
- An edit to an existing job is also a proposal, shown "Now" next to "Proposed"; the old one keeps running until you approve. fleet/jobs.rs:30, 987
- Agents have no tool that approves. Only the hub owner can approve or change jobs. H/services/scheduling/jobs.rs:1006; H/mcp.rs:252
- EXCEPTION to say correctly: an on-demand job written by Juno (the assistant) needs no approval; a SCHEDULED one does. Max 20, starts only a plain session, never more than accept-edits. jobs.rs:66, 1264; .rivet/context/modules/hub-jobs.md [new]
- RESTART: "Scheduled jobs survive a restart": one that came due while closed runs once at next start, an interval keeps its remaining wait, a run cut short is listed as interrupted. jobs.rs:886; restart_tests.rs [#68]
- Jobs run only while Workspacer (or a headless hub) runs. Closing the window stops them unless "Keep running when closed" is on (setting exists, default off: N/shell/navigation.rs:193); that switch on the Jobs page is [#68]. fleet/jobs.rs:20-21, 77
- "Succeeded" means the agent was started and given its prompt, not that it finished the work. hub-jobs.md
- CLI: `workspacer jobs list|add|show|history|run|approve|…`. H/cli/admin.rs

## 6. Plugins (be careful)
- A plugin is a folder with a `plugin.json`. The native app's hub loads it, runs its sidecar process, and gives its declared tools to every agent it starts. H/plugins/mod.rs, manifest.rs:19, 171; H/mcp/plugin_catalog.rs:110; H/backend.rs:96
- It can: run a background process, answer and publish on the bus, add MCP tools for agents, prepare Claude/Codex launches (`launchIntegration`).
- NO PLUGIN PANES and NO PLUGIN MANAGER in the native app. "The native client cannot render plugin pane {name}." N/shell/ui_requests.rs:430. No plugins page in Screen (section 8) or in Settings, and none on /m-next.
- Install today: put the folder in the hub's plugins directory and restart, or use the HTTP API (`/plugins/install` from a GitHub repo, `/plugins/reload`). H/plugins/http.rs:340-349; install.rs:181-207. No button for it.
- Bundled examples: clock-plugin, editor, headroom, transcript-timeline. All four declare a pane, so in the native app only Headroom does something useful (routes Claude/Codex launches through a local proxy). plugins/examples/*/plugin.json
- Plugins are trusted code, not sandboxed. .rivet/context/modules/hub-plugin-system.md
- Load/crash errors reported to the owner through the API. H/plugins/mod.rs:496-506 [#68]
- Copy advice: "extend it with plugins that give your agents new tools" is true. "Plugin panes", "plugin manager", "marketplace" are false.

## 7. Files, editor, terminal, history, projects, search
- Files: `g f` or Ctrl+Shift+E. A syntax-highlighted editor on the session's folder with a file tree; docks beside the chat, "Open in a separate window", "Save" Ctrl+S; Markdown opens rendered with a "Preview | Source" toggle; images open too. Refuses to overwrite a file that changed on disk. N/ui/workspace/file_viewer.rs:1-12, 1305-1368. Limits: edits files to 4 MB, 50,000 lines. N/conversation/links.rs:11-15. Not an IDE: no language server.
- File tree re-reads after a turn, so files the agent added show. [#68]
- Terminal: Ctrl+` or `g t`. One real shell per agent, in its folder, under the chat; keeps running when hidden; pops out to its own window; 5,000 lines of scrollback. N/ui/sessions/terminal.rs:1050-1108; N/sessions/terminal.rs:27. No mouse selection in it (README Terminal bullet).
- Closing the app while a terminal command runs asks first and names it (Linux, macOS). [#68]
- Session history: `g h`. Every session the hub knows, grouped by project. Search placeholder "Search by name, project, folder, provider or model". "Resume…" for Claude, Codex, Antigravity and ACP agents. "Hide", "Delete…". N/ui/sessions/history.rs:18, 919-931; crates/workspacer-kernel/src/provider.rs:65-70
- Search what was SAID in any past chat: Ctrl+K, "MESSAGES" group (2+ characters). N/sessions/search.rs:1-10; H/services/sessions/live_controls.rs:412
- Projects: `g p`. A project can group several folders (up to 32): "Group an app's api, web and infra folders into one project to filter and launch across them." N/ui/workspace/project_groups.rs:384; N/workspace/project_groups.rs:22. Name, icon, colour are shared by desktop, phone and terminal clients.
- Ctrl+K palette. Placeholder "Search sessions, messages, tickets, PRs, projects, commands…"; 8 groups: ACTIONS, SESSIONS, MESSAGES, TICKETS, PULL REQUESTS, PROJECTS, GO TO, SETTINGS. N/ui/shell/palette.rs:28-60, 118. Finding individual settings by name and extra commands: [#68] (SETTINGS group).

## 8. Views and keys (native)
16 screens in code: N/ui/shell/navigation.rs:5-35. Chords: N/ui.rs:500-661. Chords starting with a letter need Vim navigation in Normal mode; it is ON by default (N/shell/navigation.rs:191).
| View (UI words) | Key |
|---|---|
| Conversation | `g c`, Esc |
| All projects | `g p`, `h`, Ctrl+P |
| Session history | `g h` |
| Jobs | `g j` |
| Hosts | `g o` |
| Pull requests | `g r` |
| Tickets | `g i` |
| Changes | `g d` |
| Pull request (this session's) | from title chip or Ctrl+K |
| Model, effort and access | `g m` |
| Session details | `g e` |
| Handoff session | Ctrl+K |
| Files / editor | `g f`, Ctrl+Shift+E |
| Terminal | `g t`, Ctrl+` |
| Settings | `g s`, Ctrl+, |
| Provider setup | `g a` |
| Design system | `g y` |
| New agent | `n`, Ctrl+N |
| Command palette | Ctrl+K |
| Next session waiting on you | `g n`, Ctrl+J [#68] |
| Allow once / deny | `y` / `x` [#68] |
| Quote selected chat text | `r` |
- Cmd replaces Ctrl on macOS. j/k move between sessions, gg/G first/last, i compose, / filter, Ctrl+U/D scroll, t cycle theme (in Settings).
- "Workspace" menu has six rows: All projects, Session history, Jobs, Hosts, Pull requests, Tickets, with "N to approve" on Jobs [#68] and Tickets. N/ui/sessions/sidebar.rs:2086-2134, 2160-2205
- It is Vim-style app navigation, not a modal text editor (README).

## 9. Themes and settings
- EIGHT built-in themes: Dark, Light, Nord, Tokyo Night, Catppuccin Mocha, Gruvbox, Everforest, Catppuccin Latte. N/shell/appearance.rs:57-79. Six dark, two light.
- "Custom themes": edit every one of 24 colours, live, with a contrast check. appearance.rs:391; N/ui/shell/theme_editor.rs; settings.rs:140, 231
- "Match system" light/dark, interface and code font choice, interface size 70% to 200%, reduce motion. settings.rs:202-215; N/shell/navigation.rs:714
- 11 settings categories: General, Appearance, Custom themes, Chat, Keyboard, Providers, Assistant, Background, Integrations, Remote, About. N/ui/shell/settings.rs:64-77. Searchable.

## 10. MCP tools
- 118 tools for an agent with operator scope, 18 for triage, 10 for view. Operator is the union, so the honest headline is "118 tools". services/hub-rs/assets/mcp-effective-tools.json (same counts in mcp-tools.json; same on main).
- They cover: list/read/message/approve/start/stop sessions, spawn on another provider, terminals, files, jobs, tickets, pull requests, briefs, skills, workflows.
- Agents Workspacer starts get them automatically; any other MCP client can connect with a scoped token. H/mcp.rs:890, 113-144
- Not all 118 are useful to everyone: about a dozen serve the old Fleet Manager/workflows, some are Juno's only. Say "over a hundred tools", not "118 features".
- `list_agents` returns running sessions only, about half the size. [#68]

## 11. Usage and cost
- Sidebar strip and "Usage" window: one bar per account for the 5-hour and weekly limit windows of Claude and Codex logins, with "On track" / "Ahead of pace" and expected % by now. N/ui/usage/mod.rs:1-3, 34-39, 462-587. "Windows are account-wide: every session on a login shares them."
- "Continue with Codex…" / "Wait for the reset" card when a limit is hit. README "Usage limits"
- Context meter: "Context 92% full — 184K of 200K tokens". N/ui/kit/gauge.rs:158, 491
- Cold prompt cache note: "Cache expired 2h ago — your next message re-sends ~624K tokens (≈$6.24, vs $0.31 warm)" with "Start fresh from a summary". N/ui/usage/cache.rs:232, 280. (App copy has a dash; rewrite it on the page.)
- "Keep usage windows warm" (off by default): starts the 5-hour window with a tiny turn so it is already running. H/services/usage/keep_warm.rs:1-25; hub_settings.rs:317
- Money: the native app shows cost on child agents' rows (N/ui/sessions/children.rs:220) and in the cache note. There is no spend dashboard. All costs are estimates, never your bill (H/services/usage/pricing.rs:1).
- GPT-5.x and GPT-6 models show NO cost. CHANGELOG [#68]. So do not claim "cost for every agent".

## 12. Fleet Manager and workflows
- No screen, button or menu starts a Fleet Manager or a workflow in the native app or on the phone page. Only leftovers: a "Fleet workers start with full access" switch, shown only where it was left on [#68] (N/ui/shell/settings.rs:1578), and refusing to hand off old manager sessions (N/launch/handoff.rs:63).
- The hub still accepts `manager: true` launches and workflow tools (H/services/launch/spawn_plan.rs:256; tools `create_workflow`, `start_workflow`…; start needs a manager session: H/mcp/workflow_dispatch.rs:34). Treat as unreachable: do not mention on the home page.
- Juno, the assistant, is the thing to talk about instead (other fact sheet). "Fleet Manager provider" is renamed "Assistant provider". settings.rs:1726 [#68]
- Hosts page, `g o`: other machines' resources and a work queue, "Queue limits". N/ui/topology/hosts.rs:453, 646

## 13. True numbers
- 118 MCP tools (10 view, 18 triage). 8 themes, 24 editable colours. 16 screens, each a key or two away.
- 7 kinds of PR news reach the agent: comments, reviews, CI failed, CI passes again, conflicts [#68], merged, closed.
- PRs and tickets are read every 2 minutes; the agent is told at most every 5, only when idle.
- 4 triggers, 3 actions, 4 check steps for a job. 5 followed tickets per session. 500 undo points per repo, 30 days.
- 0 ways for an agent to approve its own scheduled job or Jira change through Workspacer's tools.

## 14. Honest limits
- PRs: GitHub and Azure DevOps only. Tickets: Jira only. Notifications to Slack/webhooks: none.
- No line comments on a local diff, no hunk staging, no merge button, no side-by-side diff.
- Approval covers Workspacer's tools; an agent with a shell and your logins can go around it.
- Worktrees separate branches, not ports, databases or credentials.
- No plugin UI. Jobs need something running. Costs are estimates and missing for current GPT models.
- Files, terminal and Changes of a session on a linked machine stay on that machine (README; session on linked machine).

## Top 10 things worth saying on a home page
1. The agent hears about its pull request: review comments, failed checks (named), requested changes, conflicts [#68], merge. It gets told to fix it, and answers threads as you. [new]
2. See everything a branch changed in one list, committed or not, against the right base. Stage, commit, push, open the PR without leaving. [new]
3. Uses the `gh` or `az` sign-in you already have. GitHub and Azure DevOps.
4. Undo a turn: every turn's file changes are listed under it and can be put back, with a preview.
5. Start work on a Jira ticket: one press fills in the session, a worktree and a branch named after it. [new]
6. Agents can propose a Jira change; nothing is sent until you approve it, on desktop or phone. [new]
7. Ask an agent for a job ("every weekday at 7, run the tests"). It waits, switched off, until you approve it, and schedules survive a restart [#68].
8. Review someone else's PR with an agent in an isolated checkout that runs none of its hooks or config. [new]
9. Ctrl+K finds any session, anything ever said in one, tickets, PRs, projects and settings [#68 for settings].
10. Over a hundred MCP tools for every agent, plus usage limits per account and what a cold cache will cost before you press send.

## Things the old page says that are now false
- landing/index.html:807 "OpenCode · as a child", :821 and :940-941 (OpenCode as a supported child): launching OpenCode is refused [#68]. The page's "4 agent CLIs" count needs redoing.
- :821, :941 "New Agent starts Claude Code or Codex": it also starts Antigravity and configured ACP agents (docs/features.md:10; N/ui/shell/palette.rs:800 "Install and connect Claude, Codex and Antigravity").
- "There are no panes to tile … That's the app": still no tiling, but "a list and a conversation" now undersells Pull requests, Tickets, Hosts, Branch review. Nothing on the page mentions pull requests, tickets, undo, Juno or linked machines.
- History: "Resume a Claude or Codex session from here": also Antigravity and ACP agents (provider.rs:65).
- Changes: "The diff the agent left, with the changed files beside it" is true but misses Branch, Commits, Files and Create pull request.
- Jobs: "what it proposes waits here, switched off, until you approve it" is true for schedules, but Juno's on-demand jobs run without approval.
- Settings: "pairing a phone … eight themes" still true.
- :936 "Native does less, on purpose … Fleet Manager" list: panes, browser, plugin panes, board and Fleet Manager are still absent (true), but framing against Electron is stale: Electron is deleted from the repo.
- Updates: "on macOS and Linux you install the new download yourself" is false since 0.171.0 (Settings, About, Install and restart).
- "There is no Intel build" is false: Intel .dmg and Linux arm64 since 0.171.0 (.github/workflows/release.yml:3-4).
- "Quitting stops your agents … Close-to-background is a setting" still true; but updates and app crashes no longer stop them (0.171.0), and #71 runs agents with no window.
- "It doesn't read your code. No indexing": still true (Ctrl+K searches chats, not code).
- Nav link "plugins" and build-plugin page are fine only if the copy says no panes.
- shots/native-changes.webp and native-jobs.webp show the old Changes tabs and Jobs page.
