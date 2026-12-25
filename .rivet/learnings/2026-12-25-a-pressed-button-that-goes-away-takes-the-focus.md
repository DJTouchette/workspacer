---
title: A pressed button that goes away takes the window's focus and every shortcut with it
date: 2026-12-25
suggested_doc: headless-desktop-services
related_paths:
  - apps/native/src/ui/shell/features.rs
  - vendor/gpui/src/window.rs
promoted: false
---

# A pressed button that goes away takes the window's focus and every shortcut with it

## Observation
GPUI sends keys along the focused element's path. Clicking a button focuses it; when that click removes the button, nothing on screen has the focus and `Workspace` bindings such as Ctrl+K stop working until the next click. `on_focus_lost` reports this, but it also fires when something was focused a frame before it is drawn, as the browser's address field is.

## Impact
Handing the focus back at once steals it from views that are just opening.

## Recommendation
The workspace waits 100 ms and takes the focus only if the focused element is still not in the tree. Tests must advance the clock.
