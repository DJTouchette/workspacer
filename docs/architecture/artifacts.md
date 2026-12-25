# Artifacts

An agent publishes an HTML page for the user: a gallery of screenshots, a
report, a comparison. The chat gets a card that opens it. The agent writes the
content; the hub adds the page around it in the user's own theme. This file is
the design and the wire contract.

## Terms

| Term | Meaning |
|---|---|
| **Artifact** | One published page: a title, a kind, a summary, content and pictures. Publishing again with its `id` replaces it (its `revision` goes up). |
| **Kind** | What the page is for: `screenshots`, `report`, `comparison`, `plan`, `explainer`, `dashboard`, `review`, `prototype`. Each has a guide. |
| **Design** | The stylesheet every artifact gets: the built-in one, the theme's colors and corners, font, width and spacing, then the user's own CSS. |

These are not a Workflow's artifacts, nor the build output that worktree
artifact cleanup removes.

## Ownership

`services/hub-rs/src/services/artifacts/` is a hub context of its own
(`Context::Artifacts`, namespace `artifacts`).

| File | Does |
|---|---|
| `store.rs` | Artifacts and waiting pictures in `<data>/artifacts` |
| `design.rs` | The theme, the choices, and the user's two files in the config folder |
| `page.rs` | Content to page; the gallery, the list, the sample |
| `check.rs` | What content may not hold, and notes for the agent |
| `serve.rs` | The web server |

The design is applied when a page is read, not when it is published, so an old
artifact wears today's theme.

## What decides how a page looks and reads

Later wins:

1. `assets/artifacts/base.css`, the blocks agents use (`sample.html` shows all).
2. The theme the app last sent, then font, width and spacing
   (`artifact-design.json`).
3. `artifact-design.css`: the user's own stylesheet.

How to write one is the bundled `artifacts` skill
(`assets/skills/artifacts/`, one guide per kind), which ordinary agents,
Fleet Managers and the Lookout all get. `artifact-rules.md` holds the user's own rules;
`read_artifact` answers them first, and they win over the guides.

## Methods

Agent methods have `callerSessionId` stamped by `admission::sanitize`.

| Method | Who | Params | Result |
|---|---|---|---|
| `artifacts.addImage` | agent | `{path}` or `{data}` (base64), `caption?`, `section?` | `{name, width, height, waiting}` |
| `artifacts.publish` | agent | `{title, kind, summary?, id?}` and `html` or `path`; neither for `screenshots`, which the hub lays out | `{id, title, kind, revision, url, notes}` |
| `artifacts.read` | agent | `{id?}` | the artifact with `html`; without an id the newest 30, `rules`, `rulesPath`, `cssPath` |
| `artifacts.open` | server owner | `{id}` or `{page: "all" \| "design"}` | `{url}` |
| `artifacts.design` | server owner | `{theme?, font?, width?, spacing?, edit?: "css" \| "rules"}` | `{font, width, spacing, path}`; `edit` makes the file if there is none |

The MCP tools are `artifact_image` (a file, or the session's built-in browser
as it is now), `publish_artifact` and `read_artifact`.

## Serving

The hub listens on `127.0.0.1` on a port of its own, kept in `server.json` so
addresses in old chats go on working. It is apart from the hub's other ports,
which the built-in browser never opens.

- `/<id>/` is a page. The id is random, and knowing it is the access.
- `/<key>/` lists every artifact and deletes them; `/<key>/design/` is the
  sample. Only `artifacts.open` tells the key.
- Pages run in an opaque origin with no network (`sandbox`,
  `default-src 'none'`). See [the threat model](../native-threat-model.md#artifacts).

## In the app

`publish_artifact`'s reply is read into a card (`conversation::artifacts`)
that stands on its own, also in Simplified chat. **Open** asks for the address
and shows it in the user's own browser, so the agent's page is not disturbed. It
takes over a tab that shows an artifact or nothing, else opens a new one. With
no Chromium on the hub's machine it opens in the system browser.

The app sends its theme with each opening, and when the theme changes after
one was opened. An open page shows the new theme when reloaded.

## Limits

- Content 2 MiB, a picture 16 MiB, 80 pictures waiting per session (for 7
  days), 2 GiB in all. At the limit publishing is refused; nothing is deleted
  to make room.
- The phone page and the terminal client cannot open one.
- An artifact of a linked machine's agent stays there; its card says so.
- Older revisions are not kept.
