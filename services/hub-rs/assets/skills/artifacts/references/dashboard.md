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
- A change over time: one inline `<svg>` line, at most 3 lines, each named at its
  end. No legend.
- Exact values, or more than 10 rows: a table with `num` columns.
- Never a pie, 3D, two scales in one chart, or colour without a meaning.

Bars start at zero. Round to what matters: 1.8 s, not 1.8231 s. The page does not
update itself, so say when the numbers are from.

```html
<div class="stats">
  <div class="stat"><b class="good">1.8 s</b>first load, was 3.1 s</div>
  <div class="stat"><b>412 kB</b>of script, was 655 kB</div>
</div>
<h2>Checkout is the slowest page</h2>
<ul class="bars">
  <li><span>Checkout</span><i style="--v:100"></i><b>1.8 s</b></li>
  <li><span>Home</span><i style="--v:39"></i><b>0.7 s</b></li>
</ul>
<p><small>Middle of 20 loads on this machine, 25 December 2026, 14:00.</small></p>
```
