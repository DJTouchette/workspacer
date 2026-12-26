---
title: An embedded browser needs CDP, not the vendored wry webview, on Wayland
date: 2026-12-25
suggested_doc: mcp-tool-facade
related_paths:
  - vendor/gpui-component/src/webview.rs
  - vendor/gpui/src/platform/linux/wayland/window.rs
  - services/hub-rs/src/mcp.rs
  - apps/native/src/ui/sessions/terminal.rs
promoted: false
---

# An embedded browser needs CDP, not the vendored wry webview, on Wayland

## Observation
gpui-component's `webview` feature wraps lb-wry 0.53. Its child webviews are X11-only on Linux; Wayland needs a GTK container, and GPUI windows are not GTK. The MCP facade also returns every tool result, plugin tools included, as a text block (`mcp.rs`), so no tool can hand an agent a screenshot as an image. Library MCP servers (`mcpItemIds`) are written only into Claude's launch config.

A throwaway measurement of CDP `Page.startScreencast` (headless Chromium, 4-core cloud VM, JPEG, frames received in Node): 1280x800 q70 gave 0 frames while idle, 19 ms from input to frame (median) and 60 fps at 47 KB a frame in full motion; 1920x1200 q80 gave 36 ms and 55 fps at 87 KB. JPEG decoding and the GPUI upload were not measured.

## Impact
Turning on the `webview` feature would not give Wayland users a browser pane, and a plugin alone cannot return screenshots.

## Recommendation
Have the hub own a Chromium over CDP and paint its screencast frames with `gpui::img`, dropping each replaced frame (`Window::drop_image`) so the sprite atlas does not grow. The terminal's dock and pop-out window is the UI pattern to follow.
