# explainer

For how something works, for a reader who does not know this code.

1. The idea in two sentences, with an everyday word for each new term.
2. **The path**: a `flow` of 3 to 6 boxes that follows one real case from start to
   end. Words, not file names.
3. One `<h2>` for each part that needs more, at most 4: what it does, why it is so,
   and the one place in the code to look.
4. **Where it goes wrong**: what surprises people.

One example runs through the whole page. If a diagram needs more than a `flow`,
draw one inline `<svg>` in a `<figure>`, with a `viewBox` and `width` of at most 480,
`font-size="16"`, `currentColor` and the design's values, and a `<figcaption>` that
says the same.

```html
<p>A job waits in a queue until a worker is free. That keeps the page fast when a hundred orders come at once.</p>
<h2>The path of one order</h2>
<ol class="flow"><li>You press Pay</li><li>The order waits in the queue</li><li>A worker charges the card</li><li>You get the receipt</li></ol>
<h2>Where it goes wrong</h2>
<p>A worker that stops halfway leaves its job for the next one, so a step may run twice.</p>
```
