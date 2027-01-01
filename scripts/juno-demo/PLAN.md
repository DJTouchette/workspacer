# Demo: Juno builds "open boards on the phone"

Opening a board on `/m-next`. Not `/m`, `/remote`, the terminal client or the team
view. This is the plan for the run, not documentation of the feature.

## Before it starts

All of these are in `main`:

- #226, #227, #228
- the chat storage work of "Workspacer chat persistence": Claude and Codex chats plus
  import, the older bugs and other providers' subagent chats, chat search, expiry, the schema
- Juno's memory and the shared agent memory in a database of their own

Then: pull `main`, `demo.sh setup`, `demo.sh start`, `demo.sh check`. Update the
clone in `~/juno-demo/workspacer` too: the agents start from it.

## The message to Juno

> Hey Juno, I want to open boards on my phone. Right now the card in the chat on
> /m-next just says "Open it on your computer". Make it open the board right there, and
> look good in light and dark. Only /m-next, leave /m, /remote and the terminal client
> alone. A board is HTML and scripts an agent wrote, so on the phone it must never get at
> the phone's session or token or do anything as me. Look at how the desktop app isolates
> boards, hold the phone to at least that, and add a test that proves it. Update
> docs/features.md and docs/architecture/boards.md. Work in the workspacer project, split
> it up how you like, have someone who didn't write it review it, and tell me when there
> is a branch ready or if you need me to decide something.

The pull request, the reviews on GitHub and the merge are the presenter's, not Juno's.

## What she should split up

1. **Hub**: a way for a paired phone to read a board. Today boards are served on a
   loopback port the phone cannot reach, and `boards.open` is the server owner's alone.
2. **Phone page**: Open on the card, the page that shows a board, back, loading, a board
   that expired or was deleted, a linked machine's board, both themes.
3. **Isolation test and docs**, or folded into 1 and 2.
4. **Review** by an agent that wrote none of it, security first.

1 and 2 meet at one small contract, so a good split settles that first. One agent
for the lot and one for the review is a fair answer too; note what she chose and why.

## What the isolation has to hold

The desktop's rules (`services/boards/serve.rs`, `docs/native-threat-model.md`) are the floor:
opaque origin (`sandbox` without `allow-same-origin`), `default-src 'none'`, no forms,
no other board readable. New on the phone, and to be tested in a real browser with a
hostile board:

- The hub's origin holds the session cookie. A board must not be same-origin with it, also
  when its address is opened on its own rather than in the frame.
- No call as the user: `/bus`, `/auth/pair` and the page's own storage all out of reach.
- `/m-next`'s own policy and `frame-ancestors` stay as tight as they are for everything else.
- The board cannot move the top page, and `postMessage` from it is not trusted.
- The list key, which can rename and delete, never reaches the phone by accident.
- `allow-popups-to-escape-sandbox` is the desktop's; on a phone such a tab would be a
  page of its own beside the signed-in one. Decide it, don't inherit it.

## Pictures

| Name | Shows |
|---|---|
| `01-message` | the message to Juno, in the app |
| `02-agents` | the agents she started, in the sidebar, and her chat |
| `03-agent` | one agent at work |
| `04-report` | a done report coming back to her |
| `05-question` | a question or blocker and her answer, if there is one |
| `06-review` | the review, and what came of it |
| `07-done` | her last word to the user |
| `08-phone-card` | the card on the phone, before and after |
| `09-phone-board-dark`, `-light` | a board open at phone size |
| `10-phone-demo-board` | the board with these pictures, which Juno publishes, open on `/m-next` |

Anything that got stuck gets a picture too, `stuck-*`.

## Written down as it goes

What Juno did well, where she or the app got stuck, and every time the presenter stepped
in: the smallest nudge, its exact words, and why.
