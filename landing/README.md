# Workspacer website

Static pages with no build step. Open them with any file server, for example
`python3 -m http.server --directory landing`.

**The repository's Cloudflare build runs on `main`, and it very probably
deploys this folder.** Treat a merge that touches `landing/` as publishing it.
The build settings are in Cloudflare's dashboard, not in this repository.

| File | What it is |
|---|---|
| `index.html`, `home.css`, `home.js` | The home page. It works like the app: the rows in the sidebar are its chapters. |
| `enterprise.html` | Professional use, with a guided pilot offer. |
| `docs.html` | User docs for the app and the hub. |
| `build.html` | How it is built, for contributors. |
| `build-client.html` | The session engine's HTTP and SSE API. |
| `docs-electron.html`, `build-plugin.html` | Old addresses. They only send people on to the docs. |
| `site.css`, `site.js` | Shared by every page. |
| `contact.css`, `contact.js` | The enquiry form and dialog. |
| `analytics.js` | PostHog. |
| `llms.txt` | A plain-text map of the site for language models. |

Every other page loads, in the head: `site.css`, `site.js`, `analytics.js`,
`contact.css`, then deferred `contact.js` and the pinned Formspree script. A
page without `analytics.js` is invisible in PostHog. The key in that file is a
PostHog *project* key, which is public by design.

## Look

The site looks like the app on purpose. The colours in `site.css` are sampled
from captures of it, dark and light, as `light-dark()` pairs. A page follows
the visitor's system until they press the theme button; `site.js` remembers the
choice as `data-theme` on `<html>`.

- Colour means status, as it does in the app: amber waits for you, green is
  finished, blue is an action or a link. Don't use them as decoration.
- Inter for text, JetBrains Mono for code, commands and paths only.
- Display type is large, weight 600, tightly spaced. No uppercase labels above
  headings: the question in the chat bubble does that job.
- Page-only styles go in one `<style>` after `site.css`. Colours never do.

The reference pages share the `.docs` frame: sidebar card, floating pill,
one `section.doc` per topic. `site.js` marks the section being read. On a phone
the sidebar becomes a bar with a Contents button.

## The home page

Each chapter is a `section.chapter` with an `id`, and a row in the sidebar with
the same `href`. `home.js` changes their marks and counts the way the app does; the rows stay in
the order of the page. The
parts that look like the app work: the permission card switches the theme, the
child session counts the words on the page, the job can be approved, the host
list filters, and `j`, `k`, `i`, `/`, `y` and `x` do what they do in the app.
Under 900px it behaves like the phone page: the list first, then one chapter at
a time. Without JavaScript it is one long page with every chapter open.

The box at the bottom has prepared answers and no AI, and it says so. The
answers are in `home.js`; they are copy, so the rules below apply to them.

The section ids of the page before this one (`#small`, `#spawn`, `#simple`,
`#remote`, `#status`, `#open`, `#source`) are mapped to chapters in `home.js`.

### Downloads

The question card picks the visitor's system from the user agent and offers its
files. `home.js` reads the latest release from the GitHub API and matches the
names that `apps/native/scripts/package-*` write. Until GitHub answers, or if
it doesn't, the buttons open the release page. A browser cannot tell an Apple
Silicon Mac from an Intel one, so both are offered. **If a package is renamed,
change the patterns in `home.js`.** The size in the text is rounded; the exact
one next to each button comes from the release.

## Copy

Plain, warm and short. Everyday words, one idea per sentence. Say what a person
does or gets, not how it is built. No em dashes or en dashes, no slogans, no
"coming soon". The name is work{spacer} in the logo and Workspacer in prose.

Every claim is checked against code. If you change one, check it again:

| Claim | Source |
|---|---|
| Status words, their order, Triage, set aside | `docs/triage-view-and-lookout.md`, `apps/native/src/ui/sessions/` |
| Agents start agents, wakes, "End your turn" quote | `services/hub-rs/assets/skills/spawn-agent/SKILL.md` (quoted word for word) |
| Juno and its full access | `docs/triage-view-and-lookout.md` |
| Access levels, and who offers which | `apps/native/src/launch/mod.rs` |
| The browser: which ones it uses, sites, recordings | `docs/architecture/browser.md` |
| Boards | `docs/architecture/boards.md` |
| Chats side by side | `docs/features.md`, `apps/native/README.md` |
| Pull requests, branch review | `docs/pull-requests.md`, `docs/branch-review.md` |
| Tickets | `docs/tickets.md` |
| Phone levels and pairing | `docs/remote-sharing-security.md`, `services/hub-rs/assets/web/m-next/` |
| The terminal commands and their output | `docs/background-agents-cli.md`, `services/hub-rs/src/cli/` |
| Linked machines, continuing on another one, always-on hub | `docs/hub-federation.md`, `services/hub-rs/README.md` |
| Which files a release has | `.github/workflows/release.yml` |

Claims that are easy to get wrong:

- The `workspacer` command and `wks-tui` are in every download. Only the Linux
  archive and the AUR package put them on the `PATH` by themselves.
- Agents survive a crash or an update of the **app**, and a crash of the hub in
  the server download, for up to 30 minutes.
- Juno, and the agents it starts, have full access by default. Say so next to
  any claim about Juno.
- A Triage phone cannot message an agent that never asks for permission, unless
  that was allowed when it was paired. Only a phone with Full
  control can see, pause and run jobs. None can approve or change one.
- The limits: `docs.html#limits` has all of them. The home page names the ones
  a person needs before installing (alpha, unsigned, not a sandbox) in one quiet
  paragraph under the download card. Keep both true.
- There is no Electron, but don't say "no browser inside": agents have a browser
  pane. It uses the Chromium, Chrome, Brave or Edge on the **hub's** machine,
  and never the profile of the visitor's own browser.
- What a linked machine shows here has limits: changes and files are read-only
  in the app, those and the terminal need Full control on both sides, and its
  browsers need `workspacer token browsers` there. Pull requests, archiving and
  switching provider do not cross a link.
- Don't say "one binary", "your code never leaves your machine", or give memory
  or speed numbers.

## Screenshots

Every picture in `shots/` is the real app or the real phone page, showing a
made-up project from a scripted hub. No agent, account or model is involved.

```sh
make landing-shots        # builds the app, then runs landing/capture-shots.sh
```

It needs Linux with `Xvfb`, `xdotool`, `cwebp`, `bun`, Python with Pillow, a
software Vulkan driver (Mesa lavapipe) and Playwright's Chromium. The story and
the scripts are in `scripts/landing-shots/`. `landing/capture-shots.sh
native-jobs` retakes one picture. Captures are 2x; the `width` and
`height` in the HTML are the logical window size, so keep them in step. **Look
at every picture before committing it**: a key press now and then lands before a
view is ready.

`social.png` is the picture other sites show for a link.

## Docs

`docs.html` documents the native app first (overview, getting started, running
agents, agents that spawn agents, the conversation, views, the browser, Boards, pull
requests, keys, attention, remote, settings, the command line), then the hub topics that apply to any client (jobs,
MCP, configuration). It is written from
`apps/native/README.md` and the shipped skills; when the README changes, this
page is what goes stale.

Two things are load-bearing:

- **The jobs section is pinned by a test.**
  `services/hub-rs/src/services/scheduling/jobs/docs_tests.rs` reads this file, runs every
  `<pre data-job-example>` block through the real validator, and checks that
  the spec's field and kind names are still documented. After touching the
  section, run `cargo test --locked --lib docs_tests` in `services/hub-rs`.
- **Old anchors still resolve.** Topics of the old Electron docs
  (`#fleet-manager`, `#fleet-workflows`, `#briefs`, `#agent-pane`, `#panes`,
  `#layout-and-navigation`) are one line each under `#legacy`, saying what
  replaced them. `docs-electron.html` passes its anchor on, so old links land there.

**Plugins are not on the site**, because they do not work in the native app yet.
The guide is kept in `docs/plugins/build-a-plugin.md` for when they do.

## Enterprise enquiries

`enterprise.html` offers a scoped, paid setup and onboarding pilot with an
inline form (`#pilot-form`). The other pages offer an enquiry dialog through
`data-contact-open` links; their ordinary href points to `enterprise.html#pilot`
if JavaScript or the dialog API is unavailable. The enterprise footer also
offers the general enquiry dialog.

All forms POST to `https://formspree.io/f/xbgjzbna`. `contact.js` initializes
the pinned `@formspree/ajax` 1.1.5 CDN library for inline feedback, a disabled
submit button while sending, and draft preservation on errors. A basic HTML
POST remains available if the SDK cannot load. No backend or API key is needed.
The shared dialog markup lives in `contact.js`; keep its fields in sync with
the enterprise HTML form. Styles are scoped by `.wks-contact`.

Name, email and message are required; company is optional. The hidden
`subject`, `source` and `_gotcha` fields supply context and the honeypot.
Formspree's dashboard controls the notification recipient; it should be
`thetouchstonedev@gmail.com`. The direct email link remains a fallback.
Test browser responses with intercepted requests rather than creating live
enquiries. Frontend checks do not confirm inbox delivery or dashboard settings.

Every HTML page includes `contact.css`, then deferred `contact.js` and the
pinned SDK in that order. Keep these assets alongside the pages when deploying.
Reference: [Formspree's vanilla JS guide](https://help.formspree.io/articles/building-your-form/submit-forms-with-javascript-ajax/).

Each developer has their own installation, so the page does not promise shared
team administration. Local coordination does not mean model requests stay on
the machine. The Fleet Manager is not coming to the native app (the owner's
decision), so don't bring it back as a selling point.
