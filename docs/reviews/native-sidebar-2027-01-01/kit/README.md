# Test kit: the real desktop app with stand-in agents

Runs `wks-native` in a virtual display, clicks it, reads the screen and takes pictures. It never uses the signed-in `claude`: each run gets a throwaway home in which `fake_claude.py` is the only one.

Needs release builds of `apps/native` and `services/hub-rs`, plus Xvfb, openbox, xdotool, tesseract, and Python with `websocket-client` and `Pillow`. Linux only.

```sh
python3 kit/checks/linked.py     # from the report's folder
```

Pictures go to `/tmp/wks-sidebar-kit/shots`. `WKS_RUN` changes that folder, `WKS_REPO` the checkout, and `WKS_DISPLAY` the display number (give each script its own to run several at once).

| Check | Bugs in the report |
|---|---|
| `checks/linked.py` | 1, 2, 11, 13, 19 |
| `checks/start.py` | 3 |
| `checks/actions.py` | 4, 8 |
| `checks/states.py` | 6, 7, 15 |
| `checks/scale.py` | 6, 10 |
| `checks/waiting_order.py` | waiting chats below finished ones |

These scripts show what happens; they do not pass or fail. Read the output and the pictures. Clicks use fixed places in a 1280x820 window, so a changed layout can break them.

- `fake_claude.py`: the prompt drives it, for example `{ask}`, `{approve}`, `{fail}`, `{hang}`, `{work 3}`, `{crash}`, `{sub NAME 3}`. See its docstring.
- `wks.py`: `Display`, `App` (click, keys, drag, resize, find words, pictures, quit, start), `Hub` (with `peers=` for linked machines) and `Bus`.
