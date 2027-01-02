# Waybar

`examples/waybar.jsonc` and `examples/waybar.css` draw the dots with ten
`custom` modules, one per slot. Each runs
`switchboard bar --follow --format waybar --slot N`. A click focuses the session
in that slot and needs `jq`. Remove the `format` lines for bars. For a Waybar of
its own, put the modules in a second Waybar config with `"position": "bottom"`
and run `waybar -c` on it.

- Waybar has no vertical centring for a label, so the CSS margin sets the dot's
  height: (bar height - 24px) / 2.
- The config chooses dots or bars; `display mode` has no effect.
- At most ten sessions show, with the circles of background sessions last. With more
  chips than that the circles are cut; the one-module form counts every session.
- A tooltip's age updates only when `live.json` changes.

Dots and bars share CSS classes, order, tooltips, focus highlight, click
navigation, scroll navigation, picker, and abbreviation editor.
The first class is the tone: `working`, `idle`, `permission` or `unknown`. A status
that differs from its tone follows as a second class, such as `working waiting` or
`idle scheduled`. A background session with no window has the class `circle`, and a
terminal on the agent list has `listing`; see [bars.md](bars.md).
Selectors include boot identity, PID, and starttime. Project abbreviations come
from `projects.json` in the config directory (`switchboard names path` prints it). Labels fit a shared width budget;
`SWITCHBOARD_BAR_WIDTH` overrides its conservative 1,400-pixel default.

Personal setup comes from the environment of the daemon:

- `SWITCHBOARD_KITTY_SOCKET`: a kitty socket path with `{pid}` for the kitty process, tried besides the socket in its `KITTY_LISTEN_ON`. Unset means only that one.

Harness coverage is that of the daemon. A session without status evidence
is unknown; the display does not manufacture idle or working state.

## Validation

```sh
cargo test --test waybar --test bar_formats
```
