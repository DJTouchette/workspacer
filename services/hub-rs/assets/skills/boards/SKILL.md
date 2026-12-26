---
name: boards
description: Make a board, a page the user opens from the chat, with publish_board. Use when the user asks for a board, a page or something to look at, after UI work that is best shown in screenshots, and when an answer is long, visual or worth keeping, such as a report, comparison, plan, explainer, dashboard, review or prototype.
---

# Boards

You write the content; Workspacer adds the page, the title and the user's
design. Do not design: pick the kind, follow its guide, use the blocks below.

If you have another tool that makes pages (such as Claude's own `Artifact`),
use `publish_board` here unless the user names the other one.

## Is it a board?

- A short answer, one small table or some code: no, answer in chat.
- A small table to filter or a checklist inside the chat: a response card.
- Two or more pictures, more than a screen of text, something to compare,
  something to come back to, or the user asked: yes.

Make one page for one question. Do not make one nobody asked for just to sum up
work that a paragraph covers.

## Steps

1. Call `read_board` with no id. It answers with the user's own rules, which
   win over this guide, and the boards there are. To change one, publish with
   its `id`; do not make a second. A title the user gave it stays theirs.
2. Pick the first kind that fits and read its guide:

| The user wants to | kind | Guide |
|---|---|---|
| see screens or pictures | `screenshots` | `references/screenshots.md` |
| choose between options | `comparison` | `references/comparison.md` |
| agree on work before it starts | `plan` | `references/plan.md` |
| go through a code change | `review` | `references/review.md` |
| see numbers | `dashboard` | `references/dashboard.md` |
| try out a screen | `prototype` | `references/prototype.md` |
| understand how something works | `explainer` | `references/explainer.md` |
| read what you found or did | `report` | `references/report.md` |

3. Add pictures with `board_image`. It answers with a name such as
   `img-3f9a1c07b2.png`; that name is the `src`.
4. Call `publish_board`. Write long content to a temporary file and pass its
   `path`: to change the page, edit the file and publish again with the `id`.
5. Fix what the answer's notes say. Then look once: `browser_open` the url with
   `newTab: true`, and `browser_screenshot`. Skip this for `screenshots`.
6. Say in one or two sentences what the page shows and what it found. The user
   has a card to open it, so do not paste the content or the url.

## Rules for every page

A prototype draws its own page: where its guide differs, the guide wins.

- Start with the answer. The title says what it is about in at most 8 words;
  `summary` is the answer in one sentence. Both are on the page already: no
  `<h1>`, and let the first paragraph go on from the summary with the reason or
  the evidence, not say it again.
- Use `<h2>` for the sections the guide names, at most 6. Sentence case, no emoji, no numbers
  in headings.
- Send only content: no `<html>`, `<head>` or `<body>`.
- Use the blocks below before you write any style. Need one anyway? Use the
  design's values: `var(--text)`, `var(--muted)`, `var(--accent)`,
  `var(--success)`, `var(--warning)`, `var(--error)`, `var(--surface)`,
  `var(--border)`. Never a color, font or shadow of your own.
- Nothing loads from the network: no CDN, web font or remote picture. A script
  in the content runs, but only write one when the reader has something to do.
- Every picture has `alt`. Color never says something alone: write the word too.
- True or not there: no invented numbers, names or quotes. Say what you did not
  check.
- No passwords, keys or tokens, in pictures either.
- Only when the user asks for another look for all boards, edit the file at
  `cssPath`. For rules they want kept, `rulesPath`. `read_board` has both.

## Blocks

```html
<div class="callout good"><p>Everything asked for is done.</p></div>

<p><span class="badge good">Passed</span> <span class="badge bad">Failed</span></p>

<div class="stats">
  <div class="stat"><b>214</b>tests passed</div>
  <div class="stat"><b class="bad">3</b>tests failed</div>
</div>

<div class="grid">
  <div class="card"><h3>Heading</h3><p>One thing among equals.</p></div>
</div>

<table>
  <thead><tr><th>Screen</th><th class="num">Time</th></tr></thead>
  <tbody><tr><th>Checkout</th><td class="num">412 ms</td></tr></tbody>
</table>

<ol class="steps"><li class="done"><h4>Step</h4><p>What happens.</p></li></ol>

<ol class="flow"><li>Request</li><li>Queue</li><li>Worker</li></ol>

<ul class="bars">
  <li><span>main</span><i style="--v:100"></i><b>3.1 s</b></li>
  <li class="good"><span>branch</span><i style="--v:58"></i><b>1.8 s</b></li>
</ul>

<figure class="chart" data-unit=" s">
  <h3>Checkout went from 2.1 to 3.4 s</h3>
  <table>
    <thead><tr><th>Week</th><th class="bad">Checkout</th><th class="good">Home</th></tr></thead>
    <tbody>
      <tr><td>17 Nov</td><td>2.1</td><td>1.9</td></tr>
      <tr><td>22 Dec</td><td>3.4</td><td>1.2</td></tr>
    </tbody>
  </table>
  <figcaption>It rose in the week the payment form went live.</figcaption>
</figure>

<div class="shots">
  <figure><img src="img-3f9a1c07b2.png" alt="The cart, empty"><figcaption>Empty cart</figcaption></figure>
</div>

<figure class="file"><figcaption>src/cart.ts</figcaption><pre>  unchanged
<del>- removed</del>
<ins>+ added</ins>
  unchanged</pre></figure>

<details><summary>More</summary><p>What most readers can skip.</p></details>
```

- Tones for `callout`, `badge`, a stat's `<b>` and a bar: `good`, `warn`, `bad`;
  `info` for a callout or badge. No tone when nothing is good or bad.
- `callout`: at most two on a page. `card`: only for things of equal rank, never
  around a whole section.
- `chart` draws its table as lines over time; `references/dashboard.md` says how.
  Bars go in one too, `<ul class="bars">` in place of the table, for a statement above.
- Text keeps to a line that reads well; tables, charts and cards are as wide as the
  page. Set no widths, and never pull text into two columns.
- `--v` is a bar's length in percent of the longest one.
- `shots` puts two pictures beside each other; add `phones` for phone screens,
  `one` for a single wide picture, and `phone-first` or `phone-last` for one phone
  and one desktop picture. A click shows a picture whole.
- In `<pre>`, write `&lt;`, `&gt;` and `&amp;`. In a diff, start a removed line with
  `- ` in `<del>`, an added one with `+ ` in `<ins>`, and the others with two spaces.
  No other tags in a diff.
