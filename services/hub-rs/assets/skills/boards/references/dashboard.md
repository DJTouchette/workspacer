# dashboard

For numbers to look over.

1. `stats`: the 3 or 4 numbers that answer the question. Each has its unit, and
   what it was before when you know.
2. One `<h2>` for each question the numbers answer, as a statement: "Checkout is the
   slowest page". Below it, one chart or table.
3. The source and time of the numbers, in one `<small>` line at the end.

Which one:

- Comparing up to 10 things: `bars`, the longest first, unless the order means
  something, such as months.
- A change over time: the `<svg>` below with your numbers. Keep its `viewBox`,
  `width` and `font-size`, or it is too small to read on a narrow page. At most 3
  lines, the ones the heading is about, each named at its end. No legend. The other
  series go in a table.
- Exact values, or more than 10 rows: a table with `num` columns.
- Never a pie, 3D, two scales in one chart, or color without a meaning.

Bars start at zero. Round to what matters: 1.8 s, not 1.8231 s. The page does not
update itself, so say when the numbers are from.

```html
<div class="stats">
  <div class="stat"><b class="good">1.8 s</b>first load, was 3.1 s</div>
  <div class="stat"><b class="good">412 kB</b>of script, was 655 kB</div>
</div>
<h2>Checkout is the slowest page</h2>
<ul class="bars">
  <li><span>Checkout</span><i style="--v:100"></i><b>1.8 s</b></li>
  <li><span>Home</span><i style="--v:39"></i><b>0.7 s</b></li>
</ul>
<h2>Checkout got slower in December</h2>
<figure><svg viewBox="0 0 480 220" width="480" font-size="16" fill="currentColor" role="img" aria-label="Checkout rose from 2.1 to 3.4 s, Home fell from 1.9 to 1.2 s">
  <path d="M40 20H350M40 105H350M40 190H350" stroke="var(--border)"/>
  <g fill="var(--muted)"><text x="0" y="25">4 s</text><text x="0" y="110">2 s</text><text x="0" y="195">0 s</text>
  <text x="40" y="214">17 Nov</text><text x="350" y="214" text-anchor="end">22 Dec</text></g>
  <polyline points="40,101 102,97 164,92 226,63 288,54 350,46" fill="none" stroke="var(--error)" stroke-width="3"/>
  <polyline points="40,109 102,109 164,122 226,131 288,135 350,139" fill="none" stroke="var(--success)" stroke-width="3"/>
  <text x="360" y="51">Checkout 3.4 s</text><text x="360" y="144">Home 1.2 s</text>
</svg><figcaption>It rose in the week the payment form went live.</figcaption></figure>
<p><small>Middle of 20 loads on this machine, 25 December 2026, 14:00.</small></p>
```
