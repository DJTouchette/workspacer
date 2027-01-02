- After Workspacer was killed or crashed, an agent, `workspacer logs --follow`
  or an open chat of a linked machine that reads on from where it was no longer
  misses part of what was said next, and commands that wait for an agent no
  longer end now and then with "hub connection lost".
- `workspacer logs --follow --json --tail 3` of an agent at work prints each entry
  once, and none before the last three.
- An agent that answers late after such a crash no longer has its last answer
  printed twice by `workspacer logs --follow`.
- A message sent to Pi in its terminal right before a crash stays below the
  answer it was sent after.
