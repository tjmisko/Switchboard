# Focus concepts

To bring a session forward, switchboard follows one path on every platform:
process, tty, pane, window, workspace. These tables say what each platform calls
each step and what switchboard can read and do there. The terms are defined in
the [glossary](design/glossary.md).

## Names

| Concept | Hyprland | i3 and sway | niri | X11 | KDE Plasma | GNOME | macOS | Windows |
|---|---|---|---|---|---|---|---|---|
| Window | client | container | window | client window | window | window | window | top-level window |
| Window address | client address | container id | window id | X window id | internal id | window id | app pid, with the title marker when there is one | window handle (HWND) |
| Workspace | workspace | workspace | workspace | desktop | virtual desktop | workspace | Space, or AeroSpace workspace | virtual desktop |
| Hidden workspace | special workspace | scratchpad | — | — | — | — | — | — |
| Monitor | monitor | output | output | monitor | screen | monitor | display | monitor |

Switchboard does not track monitors. A dash means the platform has no such thing,
or switchboard does not read it.

## Desktops

One row for each `Wm` value.

| Desktop | Talks to | Workspace number | Position | Focus changes arrive by | Focus confirmed by |
|---|---|---|---|---|---|
| `Hyprland` | Hyprland sockets | workspace id, negative when special | pixels | event | event |
| `I3` | i3 IPC, also sway | workspace number, -99 for the scratchpad, 0 when it has only a name | pixels | layout event, then a new listing | assumed |
| `Niri` | niri IPC | counted across outputs in name order | column and row in the scrolling layout | event | event |
| `X11` | EWMH | desktop number from 1, 0 when on all desktops | pixels | property change, then a new listing | assumed |
| `Kwin` | KWin scripts over D-Bus | desktop number from 1, 0 when on all desktops | pixels | event | assumed |
| `Gnome` | the Window Calls extension | always 0 | pixels | polling | assumed |
| `Accessibility` | macOS Accessibility | Space number from 1 in Mission Control order, 0 when the window has no marker | pixels | polling | polled |
| `AeroSpace` | the `aerospace` command, then Accessibility | always 0 | none | event | polled |
| `Win32` | Win32 | 1 for the current desktop, 2 for any other | pixels | event | event |

- Workspace 0 means unknown. The session then has no place, so it sorts after
  the sessions that have one.
- "Event" confirms that the window asked for is now the active one. "Polled" reads
  the route again until it is focused. "Assumed" does not check.

## Terminals

One row for each `Terminal` value.

| Terminal | Built for | A pane is | Its window is found by | Reached by | Raises its own window |
|---|---|---|---|---|---|
| `WezTerm` | all | a pane | title marker | `wezterm cli` | no |
| `Kitty` | all | a kitty window | process id | `kitty @` | no |
| `Foot` | Linux | the whole window | toplevel tag, else process id | its window | no |
| `Alacritty` | Linux | the whole window | process id | its window | no |
| `Tmux` | all | a tmux pane | the outer terminal's tty | `tmux` | no |
| `Herdr` | Linux | a herdr pane | the outer terminal's tty | herdr socket | no |
| `Zellij` | Linux | a zellij pane | the outer terminal's tty | `zellij` | no |
| `HerdrApp` | all | a herdr pane | process id | herdr socket | no |
| `AppleTerminal` | macOS | a tab | process id | AppleScript | yes |
| `Ghostty` | macOS | a split | process id | AppleScript | yes |
| `ITerm2` | macOS | a session | process id | AppleScript | yes |
| `WindowsTerminal` | Windows | a shell it started | process id | its window | no |

- A window found by process id must be the only one that process has. If it has
  several, the pane gets no route. On macOS the whole app stands in for its windows.
- A pane that is "the whole window" has no pane step. Tabs inside it cannot be told
  apart, so Windows Terminal is raised without choosing the tab.
- A remote session is reached through the tty of the local `switchboard attach` that shows
  it, so the same table applies. With several windows in one `foot --server` process the
  row has no route, and `focus` opens another window.
