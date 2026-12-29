# Boards

An agent publishes an HTML page for the user: a gallery of screenshots, a
report, a comparison. The chat gets a card that opens it. The agent writes the
content; the hub adds the page around it in the user's own theme. This file is
the design and the wire contract.

## Terms

| Term | Meaning |
|---|---|
| **Board** | One published page: a title, a kind, a summary, content and pictures. Publishing again with its `id` replaces it (its `revision` goes up). |
| **Kind** | What the page is for: `screenshots`, `report`, `comparison`, `plan`, `explainer`, `dashboard`, `review`, `prototype`. Each has a guide. |
| **Kept** | The user said a board must not expire. Agents cannot say so. |
| **Design** | The stylesheet every board gets: the built-in one, the theme's colors and corners, font, width and spacing, then the user's own CSS. |

These are not a Workflow's artifacts, nor the build output that worktree
artifact cleanup removes.

## Ownership

`services/hub-rs/src/services/boards/` is a hub context of its own
(`Context::Boards`, namespace `boards`).

| File | Does |
|---|---|
| `store.rs` | Boards and waiting pictures in `<data>/boards` |
| `design.rs` | The theme, the choices, and the user's two files in the config folder |
| `page.rs` | Content to page; the gallery, the list, the sample |
| `check.rs` | What content may not hold, and notes for the agent |
| `serve.rs` | The web server |
| `mod.rs` | Who made a board, and the hourly sweep of expired ones |

The design is applied when a page is read, not when it is published, so an old
board wears today's theme.

## What decides how a page looks and reads

Later wins:

1. `assets/boards/base.css`, the blocks agents use (`sample.html` shows all).
2. The theme the app last sent, then font, width and spacing
   (`board-design.json`).
3. `board-design.css`: the user's own stylesheet.

One layout holds for every kind. Text keeps to a line of about 70 characters;
tables, charts, cards, figures and code are panels as wide as the page. Agents
give a chart as a table (`figure.chart`) and `page.js` draws it at the width it has,
with the numbers behind a click, so it needs no sizes and works without the
script. What is wider than its place scrolls by itself and fades at that side.

How to write one is the bundled `boards` skill
(`assets/skills/boards/`, one guide per kind), which ordinary agents,
Fleet Managers and the Lookout all get. `board-rules.md` holds the user's own rules;
`read_board` answers them first, and they win over the guides. Rules
that changed since an agent read them come with its next `board_image` or
`publish_board`: a long conversation does not read them again by itself.

## Methods

Agent methods have `callerSessionId` stamped by `admission::sanitize`.

| Method | Who | Params | Result |
|---|---|---|---|
| `boards.addImage` | agent | `{path}` or `{data}` (base64), `caption?`, `section?` | `{name, width, height, waiting, rules}` |
| `boards.publish` | agent | `{title, kind, summary?, id?}` and `html` or `path`; neither for `screenshots`, which the hub lays out | `{id, title, kind, revision, url, notes, rules}`; `rules` in both is null unless they are new to that agent |
| `boards.read` | agent | `{id?}` | the board with `html`; without an id the newest 30, `rules`, `rulesPath`, `cssPath` |
| `boards.open` | server owner | `{id}` or `{page: "all" \| "design"}` | `{url}` |
| `boards.design` | server owner | `{theme?, font?, width?, spacing?, keepFor?, edit?: "css" \| "rules"}` | `{font, width, spacing, keepFor, path}`; `edit` makes the file if there is none |

The MCP tools are `board_image` (a file, or the session's built-in browser
as it is now), `publish_board` and `read_board`.

## Serving

The hub listens on `127.0.0.1` on a port of its own, kept in `server.json` so
addresses in old chats go on working. When another program has that port, it
uses a different one until the next start. It is apart from the hub's other ports,
which the built-in browser never opens.

- `/<id>/` is a page. The id is random, and knowing it is the access.
- `/<key>/` lists every board, with forms to keep, rename and delete them; `/<key>/design/` is the
  sample. Only `boards.open` tells the key.
- Boards run in an opaque origin and can load nothing from the network (`sandbox`,
  `default-src 'none'`). For what a script can still send out, see [the threat model](../native-threat-model.md#boards).

## How long they stay

A board expires when nobody opened or updated it for `keepFor`: `week`,
`month` (the default), `quarter` or `forever`. The hub looks at start and every
hour. When all boards together pass 2 GiB, the one unused longest goes first.
A board the user keeps never goes; when kept boards alone fill the space,
publishing is refused.

`gone.json` remembers the last 500 that went and why. `boards.open` still
answers for one, and its address says that it expired, instead of an error.
An agent that names one is told to publish a new one.

The user renames boards in the list; publishing again then keeps their name.
The list shows a small picture of a board (the page itself, `/<id>/?preview`, which
runs no script of the page's own and does not count as opening it), who made it, in which project, its size and when it
expires. Agents can publish and update, not delete, rename or keep.

## In the app

`publish_board`'s reply is read into a card (`conversation::boards`)
that stands on its own, also in Simplified chat. **Open** asks for the address
and shows it in the user's own browser, so the agent's page is not disturbed. It
takes over the tab in front if that shows a board or nothing, else opens a new one. With
no Chromium on the hub's machine it opens in the system browser, when that
machine is this one.

The app sends its theme with each opening, and when the theme changes after
one was opened. An open page shows the new theme when reloaded.

The pane's address field shows `Board: ` and the title of a page from where the
last one was opened, and its address while the field is in use.

An element picked on a board (`browser.md`, "Pointing at an element") names the
board by its title and id, so the agent can read it with `read_board`. An agent
on another machine gets the title only. The key in the address of the user's own
pages is left out.

## Limits

- Content 2 MiB, a picture 16 MiB, boards 2 GiB in all.
- 80 pictures waiting per session, for 7 days, 1 GiB in all; past that the ones of
  the sessions idle longest go. They do not count as boards.
- OpenCode agents: claudemon reports no tool results for them, so the chat has no
  card. The board is in the list.
- The phone page and the terminal client cannot open one.
- A board of a linked machine's agent stays there; its card says so.
- Older revisions are not kept.
