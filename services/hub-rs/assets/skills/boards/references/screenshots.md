# screenshots

For "show me the screens", and after UI work.

You write no HTML. Add each picture, then publish without `html`: Workspacer
lays them out: two beside each other, phones in a row of their own, and one phone
beside one desktop picture. The kind you add first in a section comes first.

1. For each screen: `browser_open` it, bring it to the state worth showing, then
   `board_image({caption, section})`. With no `path` it takes the picture of
   your browser as it is now. For a picture file, pass its `path`.
2. `publish_board({kind: "screenshots", title, summary})`.

Defaults:

- Size: 1280 by 800. Where the layout differs on a phone, also 390 by 844:
  resize with `browser_act`, and back afterwards.
- Take the window, not `fullPage`, unless what matters is further down.
- `section`: the screen or flow, such as "Checkout". Leave it out for four
  pictures or fewer.
- `caption`: what to notice, at most 12 words: "Error stays beside the field".
  Not "Screenshot of checkout page".
- Order: as a person meets the screens. Before, then after, in one section, with
  captions that start "Before:" and "After:".
- 3 to 12 pictures. Leave out states that look the same.
- Real or plausible data on screen, never "test test". No loading states unless
  they are the point.
- `summary`: what changed, and anything that looks wrong. Do not hide a flaw.

To replace the pictures later, add all of them again and publish with the `id`.
