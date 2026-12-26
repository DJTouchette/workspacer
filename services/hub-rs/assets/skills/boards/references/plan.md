# plan

For agreeing on work before it starts.

1. The `summary` says what will be true when it is done. Then one paragraph: how it is
   now, and why that must change.
2. **Decisions for you**: one `callout warn` with only what you cannot settle. One
   `<p>` for each: the question in `<strong>`, your recommendation, and what happens
   without an answer. Leave the section out when there are none.
3. **Steps**: `steps`, 3 to 8. Each has an `<h4>` that starts with a verb, what
   changes and where, and how you will know it works.
4. **Not in this plan**: what a reader might expect and will not get.
5. **Risks**: a list of at most 3, each with what you will do about it.

As work goes on, mark a finished step with `class="done"` and publish with the
same `id`. No dates or hours unless the user asked.

```html
<!-- summary: Carts survive a sign-out, on every device. -->
<p>A cart is only in memory now, so signing out empties it.</p>
<h2>Decisions for you</h2>
<div class="callout warn"><p><strong>How long to keep a cart?</strong> I will use 30 days unless you say otherwise.</p></div>
<h2>Steps</h2>
<ol class="steps">
  <li class="done"><h4>Add the table</h4><p>A migration on its own. Old code goes on working.</p></li>
  <li><h4>Save on every change</h4><p>In <code>src/cart.ts</code>. A test signs out and in again.</p></li>
</ol>
<h2>Not in this plan</h2>
<p>Carts of guests.</p>
```
