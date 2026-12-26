# dashboard

For numbers to look over.

1. `stats`: the 3 or 4 numbers that answer the question. Each has its unit, and
   what it was before when you know.
2. **The charts**, side by side: all of them in one `grid`, 2 to 4, under one `<h2>`
   that says what they show together. Each `chart` has its own statement in `<h3>`:
   "Checkout is the slowest page". A single chart needs no `grid`.
3. The rest, one `<h2>` for each question, as a statement: a table, or what to look at
   next.
4. The source and time of the numbers, in one `<small>` line at the end.

Which one:

- Comparing up to 10 things: `bars`, the longest first, unless the order means
  something, such as months.
- A change over time: a `chart`. You write a table, the page draws the lines and keeps
  the numbers behind a click. The first column is the time, each other one a line of
  plain numbers (`1.8` or `1,204`; not `1m 20s`), or it stays a table. An empty cell is a gap. `data-unit` is the unit, with its space;
  `data-mark` a time in the first column where something happened. At most 3 lines with short names, the
  ones the heading is about; tone the header cell when a line is good or bad. The other
  series go in a table.
- Exact values, or more than 10 rows: a table with `num` columns.
- Never a pie, 3D, two scales in one chart, or color without a meaning.

Bars start at zero. Round to what matters: 1.8 s, not 1.8231 s. The page does not
update itself, so say when the numbers are from.

```html
<div class="stats">
  <div class="stat"><b class="bad">3.4 s</b>checkout load, was 2.1 s</div>
  <div class="stat"><b class="good">412 kB</b>of script, was 655 kB</div>
</div>
<h2>Checkout is slow, and getting slower</h2>
<div class="grid">
<figure class="chart">
  <h3>It is the slowest page</h3>
  <ul class="bars">
    <li><span>Checkout</span><i style="--v:100"></i><b>3.4 s</b></li>
    <li><span>Home</span><i style="--v:35"></i><b>1.2 s</b></li>
  </ul>
  <figcaption>Week of 22 December.</figcaption>
</figure>
<figure class="chart" data-unit=" s" data-mark="8 Dec">
  <h3>Checkout went from 2.1 to 3.4 s</h3>
  <table>
    <thead><tr><th>Week</th><th class="bad">Checkout</th><th class="good">Home</th></tr></thead>
    <tbody>
      <tr><td>17 Nov</td><td>2.1</td><td>1.9</td></tr>
      <tr><td>24 Nov</td><td>2.2</td><td>1.9</td></tr>
      <tr><td>1 Dec</td><td>2.3</td><td>1.6</td></tr>
      <tr><td>8 Dec</td><td>3.0</td><td>1.4</td></tr>
      <tr><td>15 Dec</td><td>3.2</td><td>1.3</td></tr>
      <tr><td>22 Dec</td><td>3.4</td><td>1.2</td></tr>
    </tbody>
  </table>
  <figcaption>It rose in the week the payment form went live.</figcaption>
</figure>
</div>
<p><small>Middle of 20 loads on this machine, 25 December 2026, 14:00.</small></p>
```
