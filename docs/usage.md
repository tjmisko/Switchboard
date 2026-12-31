# Usage

`switchboard` with no arguments starts the daemon. The installer runs it as a
service, so you rarely start it by hand. Every other command talks to the
running daemon or reads what it published.

## Commands

```sh
switchboard list                  # sessions as JSON, with PID and starttime
switchboard next                  # focus the next session
switchboard prev
switchboard attention             # focus the next session that needs you
switchboard focus PID:STARTTIME
switchboard mode attention        # next and prev visit only sessions that need you
switchboard mode all
switchboard watch                 # live board in a terminal
switchboard metrics
```

`list` supplies the PID and starttime. A bound session ID also works with
`focus`. Discovery alone shows unknown status. Hooks provide status evidence.

`switchboard explain PID` prints the evidence that decided a session's status, how
long ago it opened, and the open evidence that agreed or lost.
`switchboard explain --tasks PID` lists the session's tasks, each with its role and
the signal that decided it.

`switchboard activity idle|active` records the operator's idle and active edges. The
timeline returns them as `activity` spans. An active hold past two hours is
treated as unknown, and so is the time before the first edge.
`examples/hypridle.conf` sends them from hypridle.

`switchboard --help` lists the rest. The bar and picker commands are in
[live.md](live.md), and `query` is in [query.md](query.md).

## Checking an install

```sh
switchboard setup --check
```

It prints one line per check, tagged `ok`, `warn` or `FAIL`:

| Check | `warn` | `FAIL` |
|---|---|---|
| `daemon` | | not running, running more than once, or not answering |
| `version` | this binary is not an installed release | the running daemon is not the installed release |
| `launchd` (macOS) | | another LaunchAgent starts Switchboard |
| `path` | another `switchboard` binary is on `PATH` | |
| `hooks` | an agent has no Switchboard hooks, or a hook sends the wrong event | |
| `access` (macOS) | Accessibility is not granted | |
| `dashboard` | | the dashboard address does not answer |
| `desktop` (Linux) | focus is not supported on this desktop, or needs a missing extension | |

| Exit code | Meaning |
|---|---|
| 0 | no check failed; there may be warnings |
| 1 | a check failed, or the checks could not run |

`switchboard setup --dashboard-url` prints the dashboard address, or nothing
when HTTP is off.

## Navigation

Navigation joins the controlling tty to a terminal pane and its window.
WezTerm must supply `[sbw:GUI_PID:WINDOW_ID]` in the window title.
`integrations/wezterm/switchboard.lua` supplies it. Mappings refresh every two
seconds; unavailable or stale routes return an error. Commands reply at
dispatch. Dispatch runs off the command loop, in command order, and the
compositor event confirms focus within 500 ms.

Current Hyprland uses Lua dispatch; older builds use the legacy fallback. See
the [Hyprland CLI documentation](https://wiki.hypr.land/configuring/core/advanced-configuration/using-hyprctl/).

Bind the commands to keys in your compositor; [keybindings.md](keybindings.md)
has a tested example for each. On macOS Switchboard registers the hotkeys itself;
see [macos.md](macos.md).

## Running a command for a session

`switchboard exec -- COMMAND [ARG...]` runs a command in the directory of the
focused session. Bind it to a key to open an editor, a terminal or a code review
beside the agent. The agent keeps working.

```sh
switchboard exec -- foot nvim
switchboard exec -- sh -c 'notify-send "$SWITCHBOARD_PROJECT"'
```

It chooses the directory from the git worktrees the session has used:

| The session and its subagents | Directory |
|---|---|
| wrote files in one worktree | that worktree |
| wrote files in several, or only read or mentioned others | asks with a picker |
| used no other worktree | where the agent was started |

| Option | Meaning |
|---|---|
| `--target SELECTOR` or `--target PID` | Use this session, not the focused one. |
| `--choose` | Always ask. |
| `--start-dir` | Use the directory the agent was started in. |
| `--dir PATH` | Use this directory. |

The picker lists the session's worktrees, the start directory, then the other
worktrees of those repos. You can also type the path of a directory. It is the `picker` line in
the config file, or the first of `fuzzel`, `rofi`, `wofi`, `bemenu` and `dmenu` that
is installed.

The command runs without a shell, so arguments arrive as written. These variables
are set when the value is known:

| Variable | Value |
|---|---|
| `SWITCHBOARD_WORKTREE` | Git root of the directory the command runs in |
| `SWITCHBOARD_CWD` | Directory the agent was started in |
| `SWITCHBOARD_PROJECT` | Project name |
| `SWITCHBOARD_SESSION_ID`, `SWITCHBOARD_HARNESS`, `SWITCHBOARD_PID` | The session, its harness and its process |
| `SWITCHBOARD_STATUS` | Status name, such as `working` |
| `SWITCHBOARD_SELECTOR` | For `switchboard focus` |

To use a variable in a key binding, put it inside `sh -c '...'` with single quotes.
Without them, the shell that starts `switchboard` expands it too early.

| Exit code | Meaning |
|---|---|
| 1 | Error, such as a session on another host |
| 2 | Bad arguments |
| 3 | No session is focused |
| 4 | Nothing was chosen in the picker |

Otherwise the exit code is the command's own.

## Hooks

`install.sh` offers to install hooks for each agent it finds.
`scripts/install-hooks.sh claude` does it by hand. To edit the configuration
yourself, merge the entries from `examples/claude-hooks.json` into Claude's
existing hook configuration. Do not replace the entire configuration. The
emitter drains stdin, sends only selected metadata, exits silently, and
tolerates a missing daemon.

Permission clears require a matching writer and call ID. When a harness omits
the call ID, attention remains until that writer's stop or a positive child end.
A sibling completion cannot clear it.

## Where status comes from

Claude hooks supply attention. Claude artifact scans supply child identity and
token usage. Scans run on binding changes, rescan hooks, and a 20-second check.
Usage replaces the previous report for the same session and message, including
after resume. Unreported cost stays null.

The Codex observer connects to the app-server control socket,
`$CODEX_HOME/app-server-control/app-server-control.sock` (`~/.codex` by
default). With `SWITCHBOARD_CODEX` set it runs that binary's `app-server proxy`
instead. It only sends `initialize`, `initialized`, `thread/turns/list`,
`thread/read`, `thread/loaded/list`, and `mcpServerStatus/list`. It
reads turn end, turn failure, usage-limit, and token-usage evidence for bound
Codex sessions, and reconnects with backoff. It never starts the daemon.

Pi reports through `integrations/pi/switchboard.ts`. Any other tool can report
through the events socket; see [reports.md](reports.md).

Pi subagents show as children of the session that called the `subagent` tool,
and their usage counts toward it. Their transcripts are read only when the
subagent extension saves each child session in place of `--no-session`: pass
`--session-dir` set to the parent's session file path without `.jsonl`, plus
`/subagents`, and put the child's session id in its result as `sessionId`. The
id is the `id` of the `session` line pi prints first in `--mode json`.

OpenCode v2 reports through the TUI plugin in `integrations/opencode`. It is not
installed for you: add the directory's absolute path to `plugins` in
`~/.config/opencode/cli.json` and restart OpenCode. `switchboard setup --check`
does not look for it.

| Capability | OpenCode |
|---|---|
| Discovery, death, suspend, navigation | yes, by the process name `opencode`; `serve`, `run` and the other non-TUI verbs are skipped |
| Session, run start, end and failure, title | yes, for the session on screen |
| Permission and question dialogs | yes, including those of its child sessions |
| `switchboard query whoami` | yes, from `OPENCODE_SESSION_ID` |
| Usage and cost | no: the plugin reports none. Any usage would be billed as metered, never against a plan |
| Child sessions | no |
| Summaries | no: sessions are in a database, not a transcript file |
| Tool processes | no: tools run under OpenCode's background server, not under the TUI |
| Scheduled wake-ups | no |

## Consumers

The key binding examples (`examples/hyprland.lua`, `sway.conf`, `i3.conf`,
`sxhkdrc`), `examples/waybar.json`, `examples/switchboard.service`,
and `examples/hypridle.conf` are optional integration examples. They are not installed automatically.
`switchboard bar` reads the published file directly. It does not enter the command
queue. Other consumers can read `live.json`; watch its directory and reopen it
after replacement. The contract is in [live.md](live.md).

## Limits

Claude has the most complete hook and artifact path. Codex and Pi processes are
discovered and navigated; Codex is also read by the app-server observer, and Pi
by its extension. OpenCode has lifecycle and dialogs only. Codex hooks use the same emitter vocabulary, but shared
app-server attribution depends on an existing session binding. Codex child
agents are not tracked.

Quiet live roots and observed approvals never expire merely for being quiet.

Inferred child activity expires after two minutes without artifact activity,
except that a child with an open tool call stays live for up to 30 minutes.
Unobserved attention placeholders have the same cap. Flat children are limited
to 128 per session; live publication contains at most 256 roots and reports an
`omitted` count. Text fields are bounded. Artifact files over 64 MiB are skipped;
changed files are read again, without persisted cursors.
