# review

For going through a code change: yours, or a pull request.

1. The `summary` says what the change does and whether it is ready. Then one
   paragraph: what makes it ready or not.
2. **Look here first**: 1 to 3 places where a mistake would hurt, as a numbered
   list: the place (`file:line`) and what could go wrong there. Only what
   the reader should check: a fault you are sure of goes in **Findings**.
3. **The change**: one `<h3>` for each idea, not for each file, in the order that makes
   them easiest to follow. For each: why, then the part of the diff that shows it, in
   a `file` figure of at most 25 lines.
4. **Findings**, when there are any, in someone's code or your own: as in
   `report.md`, with its badges.
5. **How it was tested**: what ran and what it said. What was not run.

Leave out renames, formatting and generated files; name them in one line. Before
and after pictures of UI go in `shots`.

```html
<!-- summary: Carts are now saved with the account. Ready, once you agree on the lock. -->
<p>Every path that changes a cart now saves it, and the old carts still open.</p>
<h2>Look here first</h2>
<ol><li><code>src/cart.ts:12</code>: two saves at once may cross.</li></ol>
<h2>The change</h2>
<h3>Save on every change</h3>
<p>Saving on sign-out missed closed tabs.</p>
<figure class="file"><figcaption>src/cart.ts</figcaption><pre>  add(item: Item) {
    this.items.push(item);
<ins>+   void this.save();</ins>
  }</pre></figure>
<h2>How it was tested</h2>
<p><code>bun test cart</code>: 14 passed. Not tried: two tabs at once.</p>
```
