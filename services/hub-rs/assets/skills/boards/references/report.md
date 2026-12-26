# report

For what you found or did: an investigation, an audit, test results, a summary.

Sections, in this order; leave out one with nothing in it:

1. What proves the answer or explains it, in one or two paragraphs, without a heading.
   The answer itself is the `summary`.
2. **What I found**: one `<h3>` for each finding, the most serious first. Each has
   a badge, what happens, where (`file:line`), and what to do. Badges: `bad` Serious
   (breaks or loses something), `warn` Medium (wrong in some cases), no tone Minor.
3. **What to do next**: a list, each item starting with a verb.
4. **What I did not check**: always there when something was left out.
5. Raw output or method, in `<details>`.

Limits: 7 findings, the rest in a table. One paragraph of at most 4 sentences for
each. When numbers carry the answer, put `stats`, 4 at most, directly after the first
paragraph. A `chart` (how: `references/dashboard.md`) or table goes inside
the finding it proves.

```html
<!-- summary: Checkout loses the cart when the session ends. -->
<p>Both reports come from the same place, so one fix covers them.</p>
<h2>What I found</h2>
<h3>The cart is only in memory <span class="badge bad">Serious</span></h3>
<p>A sign-out empties it (<code>src/cart.ts:48</code>). Save it with the account.</p>
<h2>What to do next</h2>
<ol><li>Save the cart on every change.</li></ol>
<h2>What I did not check</h2>
<p>Guests, who have no account to save it with.</p>
```
