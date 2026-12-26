---
title: A resting page still makes screencast frames, so a quiet user is not a finished one
date: 2026-12-25
suggested_doc: hub-shared-cap-event-vocabulary
related_paths:
  - services/hub-rs/src/services/browser/world.rs
  - services/hub-rs/src/services/browser/recordings.rs
promoted: false
---

# A resting page still makes screencast frames, so a quiet user is not a finished one

## Observation
Recording used to resume 5 seconds after the user's last input. In the real app the blinking caret in the field they had typed in made new frames, and those showed what they typed. Unit tests on static pages could not catch it.

## Impact
A pause on a timer stores the user's input in an agent's recording.

## Recommendation
Keep the recording paused (`Browser.held`) until the agent acts again. `tests/browser.rs` checks it on a page that keeps animating.
