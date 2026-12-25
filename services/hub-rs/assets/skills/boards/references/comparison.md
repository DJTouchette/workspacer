# comparison

For choosing between 2 to 4 options.

1. Your recommendation and its main reason, in one paragraph.
2. A `grid` of `card`s, one for each option, the recommended one first with
   `pick` and a badge. In each: what it is, best at, costs.
3. **Side by side**: a table with options as columns and at most 8 rows. Only
   rows where they differ. Put facts in cells ("2 days", "no offline mode"), not
   ticks or scores.
4. **What would change my mind**: the one or two facts that would.

Pictures of the options go in `shots` above the table. Give every option its real
drawback, the recommended one too.

```html
<p>Take Postgres. You run it already, and the queue stays under 50 jobs a second.</p>
<div class="grid">
  <div class="card pick"><h3>Postgres <span class="badge info">Recommended</span></h3>
    <p>Nothing new to run. Slows down past about 1,000 jobs a second.</p></div>
  <div class="card"><h3>Redis</h3><p>Fast. One more service to back up.</p></div>
</div>
<h2>Side by side</h2>
<table><thead><tr><th></th><th>Postgres</th><th>Redis</th></tr></thead>
<tbody><tr><th>New service</th><td>No</td><td>Yes</td></tr></tbody></table>
<h2>What would change my mind</h2>
<p>A plan to send notifications in real time.</p>
```
