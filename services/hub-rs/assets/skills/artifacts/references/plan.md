# plan

For agreeing on work before it starts.

1. What will be true when it is done, in one paragraph.
2. **Decisions for you**: only what you cannot settle. For each, your
   recommendation and what happens without an answer. In one `callout warn`.
3. **Steps**: `steps`, 3 to 8. Each has an `<h4>` that starts with a verb, what
   changes and where, and how you will know it works.
4. **Not in this plan**: what a reader might expect and will not get.
5. **Risks**: at most 3, each with what you will do about it.

As work goes on, mark a finished step with `class="done"` and publish with the
same `id`. No dates or hours unless the user asked.

```html
<p>Carts survive a sign-out, on every device.</p>
<div class="callout warn"><p><strong>For you to decide:</strong> how long to keep a cart. I will use 30 days unless you say otherwise.</p></div>
<h2>Steps</h2>
<ol class="steps">
  <li class="done"><h4>Add the table</h4><p>A migration on its own. Old code goes on working.</p></li>
  <li><h4>Save on every change</h4><p>In <code>src/cart.ts</code>. A test signs out and in again.</p></li>
</ol>
<h2>Not in this plan</h2>
<p>Carts of guests.</p>
```
