# Bars and pickers

The daemon publishes every session to `live.json` after each change. A bar is
anything that shows that file. There are three ways to get one, from most to
least built in.

## Chips, circles and the session list

Every bar here shows three things:

| Shown | What it is | Click |
| --- | --- | --- |
| Chip | A session with a window. | Raises the window. |
| Circle | A running session that no terminal shows, in its status colour, in a tray at the end of the bar. | Opens a terminal on `claude attach ID`. Does nothing when the session cannot be attached. |
| Faint chip, `session list` | A terminal on Claude Code's agent list. It has no status. | Raises the terminal. |

A session keeps its chip for two seconds after its window goes, so switching
sessions in one terminal does not flicker. A click opens nothing until then. Circles open in the terminal the
`terminal` line of the config file names; see [live.md](live.md).

Chips follow the order of `live.json`, and so do the circles among themselves. A
parked Claude Code session takes the place of the session it continues in either one.
With two terminals on one session, a click raises the one focused last.

When two sessions would have the same label, each gets a short id after its project:
the first four characters of its session id, the last four when the first are the
same, or else its pid.

The built-in bars show up to ten chips and ten more circles. Sessions on another
host and sessions reported without a terminal stay chips.

## Built in

- **Waybar** (Linux): ten `custom` modules with one dot or bar per session,
  in `examples/waybar.jsonc`. See [waybar.md](waybar.md).
  A bar of Switchboard's own is planned to replace it; `switchboard bar` stays.
- **Layer surface** (Linux, Wayland): `switchboard ui`, in a build with the `bar`
  cargo feature, which is off by default. It draws the same dots and bars on
  a surface of its own at the top of the screen, or the bottom with
  `SWITCHBOARD_BOARD_ANCHOR=bottom`. A click focuses the session, a right click
  opens the menu, which also switches between dots and bars, and the wheel
  moves to the next or previous session. Hovering a session shows its card. It
  needs a compositor with wlr-layer-shell, such as Hyprland or sway; GNOME has
  none. Labels are drawn one glyph per character with no text shaping,
  so ligatures, combining marks and right-to-left text come out wrong.
  The config file picks the outputs, colors and size; see below.
- **Dock** (Linux, X11): the same `switchboard ui` when `WAYLAND_DISPLAY` is
  unset and `DISPLAY` is set, as under i3. It is a dock window that reserves its
  strip with a strut, at the top or at the bottom with the same anchor variable.
  Clicks and the wheel work as on the layer surface. `GDK_SCALE=2` doubles it.
  It spans the whole X screen, so under a window manager other than i3, which
  places docks per output, it covers every monitor, and a bottom dock can sit
  off a monitor shorter than the tallest.
- **Menu bar** (macOS): `switchboard ui`, which the installer runs. See
  [macos.md](macos.md).
- **Terminal**: `switchboard watch` draws the board in any terminal, also over
  ssh.

### Layer surface settings

With no `board-output` line the compositor picks one output. Each line adds one
by name, as `wlr-randr` or `hyprctl monitors` show it; `all` puts a bar on every
output, including ones plugged in later:

```
board-output DP-1
board-output HDMI-A-1
```

When no output matches, `switchboard ui` prints the names it found to stderr.

`board-color` sets one color role, in `rrggbb` with no `#`, since `#` starts a
comment. `working`, `idle`, `attention` and `muted` take a fill, a border and a
focused border; `text` and `background` take one color. `background` is the card
and menu fill.

```
board-color working 22582f 3fb950 8cd596
board-color text dcdeea
```

`board-scale` makes the whole bar, its card and its menu bigger or smaller, from
above 0 up to 4; the default is 1. It sizes the X11 dock too.

```
board-scale 1.5
```

`board-font` names the font, as `fc-match` takes it; the default is `sans-serif`.
Add a weight after a colon. A font that is not installed gets fontconfig's
nearest match.

```
board-font JetBrains Mono:medium
```

`board-font-size` sets the label, card and menu text in points, from 8 to 32;
the default is 12. The bar grows to fit it, and `board-scale` multiplies on top.

```
board-font-size 15
```

The bar draws at each output's fractional scale when the compositor offers
fractional-scale-v1 and viewporter, and at its whole scale otherwise. Restart
`switchboard ui` after changing the file.

## A command your bar runs

Any bar that can run a command can show the board.

```sh
switchboard bar [--follow] [--format json|waybar|polybar|text] [--slot 0..9]
```

`switchboard bar` prints one line and exits. With `--follow` it prints a line
each time the line would change, for bars that read a command's output as it
comes. It reads `live.json` and never waits on the daemon. When the daemon is
down it prints an empty board.

| Format | Prints |
| --- | --- |
| `waybar` (default) | The object Waybar's `custom` module reads: `text`, `class`, `tooltip`, plus `up`. |
| `polybar` | A Polybar line, each session clickable. A circle has `○` in place of `●`, and no click when it cannot be attached. `bar polybar` is the older spelling. |
| `text` | `label (status)` for each session, two spaces apart. A circle starts with `○`; a session list is its label alone. |
| `json` | The board as JSON, below. |

`--slot N` prints session `N` alone, counting from 0, so each session can be its
own module with its own click. With no session there it prints an empty line,
`{}` for json, or an empty module for waybar.

### json

`--format json` is the contract for bars with no format of their own, such as
eww, Quickshell or sketchybar.

| Field | Meaning |
| --- | --- |
| `up` | `true` while the daemon publishing `live.json` is alive. |
| `count` | Sessions shown, not counting session lists. |
| `attention` | Sessions waiting on a permission prompt, not counting suspended ones. |
| `mode` | The display mode: `bars`, `dots` or `labels`. |
| `sessions` | One object per session or session list, in board order: circles last. |

Each session, and the object `--slot N` prints:

| Field | Meaning |
| --- | --- |
| `selector` | Pass it to `switchboard focus`. |
| `label` | Project and task, as the board shows them. Not escaped. |
| `status` | The status name, as in [live.md](live.md). Null for a session list. |
| `shape` | `chip`, `circle` or `listing`, as above. |
| `clickable` | `false` when `switchboard focus` can do nothing: a circle that cannot be attached. |
| `tone` | `working`, `idle`, `permission` or `unknown`: the colour to draw. |
| `focused` | The session's window has focus. |
| `dim` | Suspended or stale; draw it muted. |
| `tooltip` | Label and status on two lines. |

### Waybar

One module for the whole board:

```jsonc
"custom/switchboard": {
    "exec": "switchboard bar --follow",
    "return-type": "json",
    "on-click": "switchboard attention"
}
```

Or one module per session, repeated for slots 0 to 9:

```jsonc
"custom/switchboard-0": {
    "exec": "switchboard bar --follow --format waybar --slot 0",
    "return-type": "json",
    "on-click": "switchboard focus \"$(switchboard bar --format json --slot 0 | jq -r .selector)\""
}
```

The click needs `jq`. The class is the tone, then the status and `circle`,
`listing`, `focused`, `stale`, `suspended` or `remote`, so CSS can style
`#custom-switchboard-0.permission` and so on.

### Polybar

```ini
[module/switchboard]
type = custom/script
exec = switchboard bar --follow --format polybar
tail = true
```

### i3blocks

```ini
[switchboard]
command=switchboard bar --follow --format text
interval=persist
```

### eww

```
(deflisten board :initial '{"sessions":[]}'
  "switchboard bar --follow --format json")

(defwidget switchboard []
  (box :space-evenly false :spacing 8
    (for session in {board.sessions}
      (button :class "${session.tone} ${session.focused ? 'focused' : ''} ${session.dim ? 'dim' : ''}"
              :tooltip {session.tooltip}
              :onclick "switchboard focus ${session.selector}"
        {session.label}))))
```

`examples/waybar.json` and `examples/polybar.ini` are complete modules.

## Reading live.json yourself

For anything else, read the file. The contract is in [live.md](live.md). It is
replaced atomically, so watch the directory and reopen the file, or poll it.
These are starting points, not maintained integrations:

```sh
# sessions and their status
jq -r '.targets[] | "\(.status_name)\t\(.project)"' "$XDG_RUNTIME_DIR/switchboard/live.json"

# how many need you
jq '.targets | map(select(.status_name == "permission")) | length' "$XDG_RUNTIME_DIR/switchboard/live.json"
```

## Pickers

`switchboard pick` prints one line per session: token, label, workspace and cwd,
tab separated. The token goes to `switchboard focus`.

```sh
switchboard pick | fzf -d '\t' --with-nth=2,3,4 | cut -f1 | xargs switchboard focus
```

For rofi, use `switchboard pick | rofi -dmenu -i -display-columns 2,3,4 -format i`
and map the index back to the line.
