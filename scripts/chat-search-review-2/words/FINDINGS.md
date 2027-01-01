# What is found and what is not (words), head 46100a6b3

Real `workspacer serve` (debug hub with its engine). Real Codex, Copilot, OpenCode over ACP against the fake model; Claude and
Antigravity are stand-ins. Scripts are here; `./run.sh <script> [args]` runs one, output in `log/`.
"Before": run = tried on that build, read = seen in its code.

## 1. Round 1 findings

| Finding | Now | How checked | Runs |
|---|---|---|---|
| S1 text Workspacer writes itself is found as the user's | **partly** | A real Juno on Codex, a real parent and child: `[fleet]` reports and finishes are not found, and a message from another agent is found as the agent's. Interruption marks, compaction summaries and Codex's context are not found (put into the saved chat). Still found as "You": three hand-over texts, see N2 | fixed part 4 of 4; N2 every time |
| S2 up to 5 s silent | **fixed for running chats**, documented for stopped ones | `late2.py`: words of a running chat's subagent found on the first search. A stopped chat continued in a terminal is missing up to 5.2 s without a word, as the doc now says | running 10 of 10 at once; stopped 5 of 5 found within 5.2 s |
| S3 hyphens, variation selectors, soft hyphen, zero width | **fixed** | `search_said.py` and the oracle with those rules | every query |
| S4 one character | **fixed** | `猫`, `"猫"`, `🎉`, `の`, `…` are found. `#1`, `1` and `a a` say "Type at least two characters". `workspacer search` too | every query |
| Machine unlinked between two pages | **fixed** | The later pages name it: `unlinked`, "no longer linked" | 2 of 2 |
| Attached tickets lost over linked pages | **fixed** | 12 of 12 at 5, 7, 10 and 30 a page | 2 of 2 |
| `workspacer search -n 2` | **fixed** | It says that there are more | 1 of 1 |
| An older linked machine gives `limit` matches in all | not fixed (named `partly`) | With 4ef3b2c11 as the third machine: 1 of 12 at limit 1, 4 of 12 at limit 4. The last page still says `truncated: false` | 1 of 1 |
| Claude chat open here and continued in a second terminal | not fixed | Not found in 20 s, no `incomplete`. Found, and in the chat, once ours had stopped | 5 of 5 |
| A question the agent asked is listed as the user's words | not fixed | `decision` item in the saved chat: `kind: user` (`kinds.py`) | 2 of 2 |

## 2. New findings

### Must fix
None.

### Should fix

**N1. A message a person typed is not found when it begins like one of the texts on the list, and nothing says so.**
- Steps: send `[Request interrupted by user]` + new line + `this line is in the log I pasted, zqcl05x please explain`. Or
  `<system-reminder>old note</system-reminder>` and a question below it, `<command-name>/clear</command-name> shows up in my transcript, …`,
  `[fleet] is the prefix of our trucks service, …`, `<bash-button> is my web component, …`, `# AGENTS.md instructions for the new repo: write them, …`.
  Search for the odd word.
- Got: nothing, without `incomplete`. 15 of 15 such messages in each of 6 runs (Claude stand-in 2, Codex 2, Copilot 1, ACP 1): at once, after a kill and
  when indexed. The chat itself shows the message, and Find in the chat counts it (run, 15 of 15 with Codex).
- Should: be found as the user's. People who work with agents do paste such lines.
- Cause (traced): `said()` in `services/claudemon/src/session/conversation/search.rs:57` drops a message that `is_user_request`
  (`crates/workspacer-kernel/src/user_request.rs:40`) says no to, and that looks only at how it starts. `is_injected_meta` in
  `session/conversation/rows.rs:30` already has the better rule for the tags ("One the user typed goes on after it"). The bracketed
  ones could be matched by the Hub's whole header line, as the apps do for `[fleet]` cards.
- Before: new. main and fc653ee30 find all of them (run with Codex, 15 of 15 each).
- `typed.py`

**N2. The list lacks three texts Workspacer sends as the user, so S1 is still there for hand-overs.** All found with `kind: user` ("You"):
- a) Provider switch or hand-off: `You are taking over an in-progress session from another AI coding agent. First read …`
  (`TAKEOVER_LEAD`, `crates/workspacer-kernel/src/session.rs:134`). The apps know this text and hide it behind a divider, so the match is of a
  message that is not shown as one.
- b) Agent-written brief: `Stop what you're doing and write a handoff brief to …` (`hub-rs/src/services/sessions/live_controls/handoff.rs:8`).
- c) "Continue on another machine": `You continue the work of an agent on another computer. …`
  (`hub-rs/src/services/topology/session_move/parts.rs:1231`). This is the worst: the whole brief follows, with the old chat's requests, the agent's
  answers and lines such as `- [tool] shell: echo …`. So what the agent said, and what tools were given, is found as the user's words, and every
  word of the moved chat is there a second time.
- Steps: `launch.handoffBrief` and `launch.spawn {continuesFrom}` with the apps' text; `launch.handoffAgentBrief`; `sessions.move`. Then search
  `handoff`, `"another AI coding agent"`, `"uncommitted change"`.
- Runs: a 2 of 2, b 2 of 2, c 4 of 4 (`digest` and `summary`, twice each).
- Should: not be found, or not as the user's. This needs a new `FORMAT` if it is not done before the release.
- Before: main and fc653ee30 too (read; neither leaves any user message out). `hubtext.py`, `moved.py`, `whose.py`

### Minor
- **The task one agent gives another** (`spawn_agent`, Juno's too) is found as the user's words in the child's chat, while a later message from the
  same agent is found as the agent's. 4 of 4 (`hubtext.py child`, `juno2.py`). fc653ee30 and main too (read).
- **Lines an editor adds** (`<ide_opened_file>`, `<ide_selection>`, `# Context from my IDE setup:`) would count as the user's: shown only by the
  kernel's rule (`whose.py`), not with real transcripts.
- **Two lists of the same thing.** `from_the_user` in `claudemon/src/providers/mod.rs:347` has 7 of the 19 starts of its own (read). Search is not touched.
- **History's name search** finds a chat by its first prompt only for Claude. The same on main (run). "Messages" finds those chats.

## 3. What held up

- **Words** (`text2.py`, round 1's oracle with a second opinion on the new rules, `oracle2.py`): four rounds of random text, about 2,000 messages (the fourth ran out of time after the indexed state), with
  hyphens, invisible characters, CJK (also beyond the BMP), kana, hangul, Thai, emoji with skin tones and joiners, flags, and one-character queries, each
  searched before the index, indexed, after changes and deletes at once, and indexed again. No wrong match. One miss, which does not matter: `…` with a half-width voice
  mark right after it (`…ﾟ`) is normalised as three dots.
- **The rules in Rust and in `/m-next`** (`parity.py`): 110,000 random cases. They differ only for a lone voice mark or combining mark right after a quote, which nobody types.
- **While an answer streams** (`streaming.py`): 754 searches for random pieces of what the chat showed at that moment, 749 of them in mid-stream, also cut inside
  a word (Claude stand-in, Codex, ACP): 0 missed. After the end, after a kill and indexed: 0 problems.
- **Parts:** each of 300 messages with holes in the ids by its own word, and the end of a 450 KB message, before and after the index: 300 of 300, 2 runs. One of 850 KB by its start, middle and end.
- **Never found** (`kinds.py`): tool calls, tool output, thinking, notices, command output, plans, model switches, the tool and summary of an approval,
  compaction summaries, `<local-command-stdout>`, `<bash-stdout>`, Codex's context. 2 runs, before and after the index.
- **Taken back:** four reverts with Codex, two after the index, one before a kill: nothing found (`search_life_edge.py`).
- **Paging:** 586 chats at 100, 30 and 7 a page, still and while agents write: nothing missing or twice, 2 runs. While 600 earlier chats are imported
  (`import_paging.py`, Claude and Codex): nothing twice, nothing found before was lost, and every round that lacked some said `importing`.
- **The new index** (`upgrade.py`): an index that fc653ee30 made (FORMAT 1) of 250 to 1,500 chats is made anew by head. Every miss in the meantime came with `incomplete`
  (6 runs, 73 searches in the meantime, 0 silent). The oracle found no problem afterwards (4 of 4 runs that got that far), and the answers to 16 queries were the same as with an index made from nothing (3 of 3: 1,500, 250 and 250 chats).
- **`provider`:** right for Claude, Codex, ACP, Antigravity, after a switch from Claude to Codex (each part its own), for subagents and on a linked machine.
- **Who may search** (`search_access_scopes.py`): as in round 1. View, triage, operator and owner find what they can read; provider tokens are refused; a linked
  machine gets this machine's chats only, also with a made-up cursor. 2 runs.
- **Linked machines:** 48 and 36 matches at 1 to 100 a page, slow, killed or unlinked in between, the same session id on three machines: each once.
- **Everything else on the list:** each heading in `fleet-messages.json` and `link-update-messages.json`, the peer message and the notice of a switch to the
  parent are not taken for the user's, also behind the Hub's blocks; the user's own words behind those blocks are (`whose.py`).

## 4. Not tested

- A real Claude: questions and interruptions with it were put into the saved chat by hand, and stand-in transcripts were used.
- Real pull request, ticket and job messages (only their texts through the kernel's rules), and what a plugin sends.
- Thai, Arabic and other letters below U+2000 by one character: they ask for two by design.
- Codex subagents. Many searches during the new index: the computer was so busy that it was done after a few dozen.
- The apps themselves (another reviewer has them).
- "History's name search" in `search_linked_pages.py` fails as it asks for a first prompt Antigravity's row does not have; not a defect of this change.
