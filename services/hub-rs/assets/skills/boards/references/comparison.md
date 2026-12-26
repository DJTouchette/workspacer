# comparison

For choosing between 2 to 4 options.

1. The `summary` names your choice. Then one paragraph: the main reasons for it.
2. A `grid` of `card`s, one for each option, the recommended one first with
   `pick` and a badge. In each: what it is, then **Best at** and **Costs**.
3. **Side by side**: a table with options as columns and at most 8 rows. Only
   rows where they differ. Put facts in cells ("2 days", "no offline mode"), not
   ticks or scores.
4. **What would change my mind**: the one or two facts that would, and what you did not
   check.

Pictures of the options go in `shots` above the table. Give every option its real
drawback, the recommended one too.

```html
<!-- summary: Take Postgres. -->
<p>You run it already, and the queue stays under 50 jobs a second.</p>
<div class="grid">
  <div class="card pick"><h3>Postgres <span class="badge info">Recommended</span></h3>
    <p>A table of jobs in the database you have.</p>
    <p><strong>Best at:</strong> nothing new to run.</p>
    <p><strong>Costs:</strong> slows down past about 1,000 jobs a second.</p></div>
  <div class="card"><h3>Redis</h3>
    <p>A queue in memory.</p>
    <p><strong>Best at:</strong> speed.</p>
    <p><strong>Costs:</strong> one more service to back up.</p></div>
</div>
<h2>Side by side</h2>
<table><thead><tr><th></th><th>Postgres</th><th>Redis</th></tr></thead>
<tbody><tr><th>New service</th><td>No</td><td>Yes</td></tr></tbody></table>
<h2>What would change my mind</h2>
<p>A plan to send notifications in real time. I did not measure either on your server.</p>
```
