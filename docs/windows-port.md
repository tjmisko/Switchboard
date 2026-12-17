# Windows port

Status: the daemon, the hook and the client run on Windows. Processes, exits,
the endpoints, the live feed, the dashboard, a Win32 desktop backend, global
hotkeys, WezTerm and Windows Terminal panes, an installer and a CI job are in
place. Linux and
macOS behave as before. What is not done is listed under "Not done".

This note is the map: which neutral API each OS answers, how Windows answers
it, what was checked on a Windows host, and the decisions taken.

## Rule

OS-specific APIs (`std::os::unix`, `std::os::windows`, `rustix`, `windows-sys`,
`tokio::net::Unix*`, named pipes, `/proc` paths) appear only in:

- `src/sys/` (the OS boundary),
- `src/ipc/` (the transport for the daemon's endpoints),
- backend code that is gated to its OS: `wm/win32.rs` and
  `terminal/windows_terminal.rs` (Windows only), the modules `wm/x11.rs`,
  `mux/herdr.rs`, `terminal/pty_owner.rs`, `window_context.rs`, `wm/kwin.rs` and
  the bar's `board/{notify,wayland,x11}.rs` (Linux only),
  `present/subscribe_sync.rs` (Unix only), and the `#[cfg(unix)]` socket calls
  inside `wm/hyprland.rs`, `wm/i3.rs`, `wm/niri.rs`, `terminal/herdr_app.rs` and
  Codex's control socket in `codex.rs` (their parsers compile everywhere).

Everything else calls neutral APIs and carries no `#[cfg]` for a process, file
or socket fact.

Logic that needs no Windows API lives in `sys/winlogic.rs`, `wm/winlogic.rs` and
`ipc::pipe_name`. Those compile and are tested on every OS, so most of the
Windows answers are checked by a Linux run too.

Known leak: `codex/recovery.rs` reads `/proc/net/tcp*` and `/proc/<pid>/fd`
directly. It compiles on Windows and finds nothing there.

## Seam map

| Seam | Neutral API | Unix | Windows |
|---|---|---|---|
| Hooks and events | `ipc::record_sender`, `ipc::send_record`, `ipc::bind_datagram`, `Datagram::{recv, recv_with_sender}`, `ipc::datagram_pair` | datagram sockets, mode 0600 | an owner-only named pipe; one length-framed record per write; the receiver learns the sender's pid |
| Commands | `ipc::bind_commands`, `ipc::command_client` | stream socket, mode 0600 | an owner-only byte pipe, one instance per client |
| Live feed | `ipc::bind_live`, `ipc::live_client`; `local` wraps them | stream socket, same uid only | an owner-only byte pipe; a second bind is refused with `AddrInUse` |
| Processes | `sys::{processes, stat, cmdline, cwd, environ, started_ms, listening, hostname, boot_id, program_name}` | `/proc`, sysctl and libproc | Toolhelp snapshot; creation time as `starttime`; command line from `NtQueryInformationProcess`; cwd and environment read from the process; TCP listeners from `GetExtendedTcpTable` |
| Exits | `sys::watch_exit`, `ExitWatch::exited` | pidfd, kqueue | a wait registered on the process handle |
| Users | `sys::{same_user, own_uid, uid, parent_pid}` | uid comparison | token SID comparison; there is no uid, so `uid` and `own_uid` are `None` |
| Private files | `sys::{private_dir, private_dirs_create, private_file}` | 0700 and 0600 | a protected DACL that admits only the owner |
| File stamps | `sys::file_stamp` | inode, mtime, length | file index, mtime, length |
| Files, other | `sys::{open_nonblocking, open_own_tty, is_executable, is_socket, tty_number, tty_path}` | flags, mode bits, device numbers | plain open; executable by extension; no tty and no socket files, so those answer `None`, `false` or `Unsupported` |
| Commands | `sys::{shell_command, spawn_group, spawn_detached, exec}` | `sh -c`, process group, `exec` | `cmd /S /C`; a Job Object; `DETACHED_PROCESS`; run, wait and exit with the code |
| Signals | `sys::shutdown_signal` | SIGINT, SIGTERM | Ctrl+C, Ctrl+Break, console close, logoff, shutdown |
| Paths and secrets | `sys::{home_dir, runtime_base, random_bytes, path_bytes, path_from_bytes}` | `HOME`, `/dev/urandom`, exact bytes | `USERPROFILE`, `%LOCALAPPDATA%`, `ProcessPrng`, UTF-8 |
| Desktop | `wm::Wm`, `wm::watch_layout`, `wm::Desktop` | Hyprland, i3, X11 and others; Accessibility | `Wm::Win32`: `EnumWindows`, `SetForegroundWindow`, a `SetWinEventHook` thread |
| Hotkeys | `keys::run` (`switchboard keys`) | macOS only | `RegisterHotKey`; `cmd` is the Windows key |
| Panes | `terminal::Terminal` | tty of each pane | WezTerm by `WEZTERM_PANE`; Windows Terminal by the shells it started |
| Install and autostart | `install.sh`, `scripts/install*` | systemd user unit, launchd | `install.ps1`: a per-user logon task |
| CI and smoke | `.github/workflows/ci.yml`, `scripts/smoke.py` | Linux job | a `windows` job; `scripts/smoke-windows.ps1` |

The endpoints keep their names: `config::{hooks,events,commands}_socket()`
still return a `PathBuf` in the runtime directory. On Windows that path only
names the endpoint. `ipc::pipe_name` turns it into
`\\.\pipe\switchboard-<hash of the path>-<file stem>`.

## How Windows answers

### Process identity

`Stat::starttime` is the process creation time as a FILETIME, an absolute
time. The boot identity is the machine GUID with the boot counter folded in
(`HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid` and `BootId` under
`PrefetchParameters`); a part that cannot be read counts as zero. Both landed
together, as decision 12 required. A process key differs across boots even if
the boot counter is missing, because the creation time is absolute.

Windows keeps the pid of a parent that has exited, and that pid may later name
a younger process. A parent that started after its child is dropped
(`winlogic::drop_reused_parents`).

A process this user may not open has `starttime` 0, and its cwd, environment
and owner are `None`.

`comm` is the executable's name in lower case without `.exe`, so `Claude.exe`
is `claude`. `sys::program_name` does the same for `argv[0]`.

### The tty stand-in

ConPTY has no tty. `Stat::tty` carries the pid of the pane's root process: the
process itself or its nearest ancestor whose parent opens panes
(`winlogic::pane_roots`). A parent opens panes when it is a known terminal
(`wezterm-gui`, `wezterm-mux-server`, `windowsterminal`, `alacritty`) or has a
console host (`conhost`, `openconsole`) among its children, which is how any
program that hosts a pseudo-console looks, an editor's terminal included.

In a classic console window the console host belongs to the shell, so each
program the shell starts is its own root. A program started straight into its
own console is its own root too.

### Transport

Every pipe is created with a security descriptor that names this user as owner
and admits no one else, and rejects remote clients. The first instance of a
name is exclusive, so a second daemon fails at bind. A client checks that the
pipe it opened is owned by this user before it writes, so another user who
made the pipe first receives nothing.

Records are framed as a 4-byte little-endian length and the bytes, sent in one
write. This replaces the message-mode pipe that decision 1 proposed: Tokio
reads a pipe in 4 KiB pieces and does not report where a message ends, so a
64 KiB record could not be kept whole. The frame also shows a record cut short
by a sender that died; it is dropped. The bytes of a record are unchanged.

The pipe's buffer holds a whole frame, so a sender's write does not wait for
the reader. The daemon queues up to 1024 records. The acceptor takes a queue
slot before it accepts a sender, so when the queue is full one more sender can
wait in the listening instance and the rest find the pipe busy. A sender that
finds every instance busy retries until its patience ends (50 ms for a hook)
and then gives up, as with a full socket queue.

The acceptor owns the readers, so dropping an endpoint stops them all. Their
pipes close a moment later, so a bind retries a name in use for up to 500 ms
before it reports it.

### Desktop

`Wm::detect()` is always `Wm::Win32`. A window's address is its HWND in hex. The
list holds visible top-level windows with no owner that are not tool windows
and not cloaked by their app. A window on another virtual desktop is cloaked by
the shell; it is listed under workspace 2, and the current desktop is 1.

Focus restores a minimized window, sends an empty mouse input so Windows lets
this process take the foreground, and calls `SetForegroundWindow`.

`switchboard keys` registers the bindings in the keys file with `RegisterHotKey`
and sends each press to the daemon. The file and its defaults are the ones
macOS uses. A combination another program holds is reported and skipped.

### Panes

WezTerm reports no tty on Windows. The daemon reads `WEZTERM_PANE` from each
child of the GUI that is a pane root and joins the pane to it
(`terminal::wezterm_pane_roots`). The Lua module publishes panes without a tty
on Windows and writes under `%LOCALAPPDATA%\switchboard`. Windows are joined by
the `[sbw:GUI:WINDOW]` title marker, as elsewhere.

Windows Terminal has no interface that lists its tabs or picks one. A pane is
each shell it started, and reaching a pane raises the whole window. One process
serves every Windows Terminal window, so with more than one window open a pane
cannot be placed and gets no route.

## Checked on a Windows host

Two hosts, both x86_64 with the MSVC toolchain: a Windows host in the build
fleet, and GitHub's `windows-latest` runner through the `windows` job in
`.github/workflows/ci.yml`.

- `cargo clippy --all-targets -- -D warnings` and
  `cargo test --no-fail-fast --all-targets`.
- `tests/sys.rs`: the process table, own cwd, command line and environment, a
  child with spaces, quotes and non-ASCII in its directory, arguments and
  environment, exit watches, a process that may not be opened (pid 4), a pid
  that does not exist, owner-only files and directories (checked with
  `icacls`), Job Object kill of a command and what it started, `exec`.
- `tests/ipc.rs`: records whole and in order, a 64 KiB record, an oversize
  record, 8 senders at once, a sender that disconnects mid-record, a silent
  sender, long and non-ASCII endpoint paths, the pipe's access rules, commands
  from 16 clients at once, a client that leaves, the live feed, a full queue
  turning senders away, a bind again at once after a drop with senders still
  connected, the message for a name in use.
- `tests/hook.rs`: the hook binary sending through a pipe.
- `tests/live_socket.rs`: the live feed and its fall back to the file.
- `tests/install_ps1.rs`: the installer against a scratch prefix and settings
  file, and a logon task under a test name.
- `tests/win32_wm.rs`: the window list, the foreground window and focus errors
  against the real API.
- `scripts/smoke-windows.ps1`: daemon start, the lock, a hook from a process
  named `claude`, discovery, the client, the feed file, the bar, the dashboard,
  `setup --check`, replay after a restart, and the session ending when the
  process exits.

Not checked live, because neither host has a person at a desktop:

- that `SetForegroundWindow` moves the focus, that foreground and layout events
  arrive, and that a registered hotkey fires. The list, the address format, the
  filter and the key mapping are tested with fakes in `wm/winlogic.rs`.
- WezTerm and Windows Terminal against a running GUI. The pane mapping is
  tested with fakes (`tests/wezterm_roots.rs`, `terminal/windows_terminal.rs`).
  That WezTerm sets `WEZTERM_PANE` in a pane's root process on Windows, and
  that the shell is a direct child of `WindowsTerminal.exe`, are assumptions.
- Claude Code and Codex themselves. The smoke script stands a copy of `cmd.exe`
  named `claude.exe` in for the harness.
- The logon task starting the daemon at a real logon. The task is registered
  and removed in a test; it is not started there.

## Tests that do not run on Windows

A test that cannot run on Windows is `#[cfg_attr(windows, ignore = "reason")]`,
so the run prints it as ignored with its reason. A file that cannot compile
there is `#![cfg(unix)]` or gated to its OS.

| Reason | Where |
|---|---|
| The fixture names panes by Unix tty devices | `seams`, `tmux`, `nav`, `focus_strategy`, `macos_nav`, 4 in `applescript` |
| The fixture paths are Unix absolute paths | `names`, `names_agent`, `pricing_route`, `task_sources`, `web_payloads`; `tests/windows_paths.rs` covers the same code with Windows paths |
| The command in the test is sh syntax | `summary`, `pi_session` |
| The stand-in program is a shell script | 3 in `applescript`; the files `kitty_path`, `seams_path`, `waybar_actions`, `codex_proxy` |
| Needs a pty, signals or a raw Unix socket | the files `history_off_daemon`, `report_daemon`, `suspend`, `datagram`, `focus_token`; the Unix-only tests in `sys`, `hook`, `journal`, `custom`, `remote`, `activity` |
| Windows has no terminal device, no zombies, no control characters in file names | 1 each in `announce`, `report`, `workflows` |
| The helper reads pids from sh | 2 in `query_cli` |
| `install-hooks.sh` is the Unix installer | 2 in `wezterm` |
| Linux or macOS backends | files gated to `target_os` |

## Not done

- **Codex app-server.** The stdio proxy is tried (decision 10); the control
  endpoint and recovery (`codex/recovery.rs`) are not ported.
- **A release for Windows.** `release.yml` builds no Windows archive, so
  `install.ps1` installs from a directory of built binaries.
- **Windows Terminal tabs.** The window is raised; the tab is not chosen.
- **Virtual desktops.** Windows on other desktops share workspace 2.
- **A graceful stop.** The daemon stops cleanly on Ctrl+C, Ctrl+Break, console
  close, logoff and shutdown. The installer and the task stop it by ending the
  process, which can lose the last second of history, since the history thread
  writes about a second behind.
- **Path case.** Project names and billing directories match by component and
  either separator, but the case must match.
- **Claude Code started by Node.** `comm` is then `node`, and `argv[0]` does
  not name the harness, so the process is found only through its hooks.
- **Shell tool detection.** `Harness::tool_runner` knows Unix shells by name.

## Decisions

Proposed by the port owner as 1 to 6 and taken as proposed, except where noted:

1. **IPC is named pipes.** Changed in one respect: records are length-framed on
   a byte pipe, not message-mode. See "Transport".
2. **Window focus is a real Win32 backend**, not a no-op.
3. **Pane identity on Windows** is the pid of the pane's root process. See "The
   tty stand-in".
4. **Process groups are Job Objects.** The command starts suspended and runs
   once it is in the job, through `NtResumeProcess`, so nothing it starts can
   escape. `ProcessGroup::kill` ends the job; dropping the group does not, as
   on Unix.
5. **Autostart is a per-user logon task** in the interactive session, not a
   service: focus and window events need the user's desktop. PowerShell starts
   the daemon with no window and appends its output to
   `.local\state\switchboard\daemon.log`, and starts `switchboard keys` beside it.
6. **Private files get an owner-only DACL.** The earlier rule that refused any
   path outside the profile is gone. A volume that cannot hold a DACL makes the
   daemon fail at start instead of keeping secrets there.

Decided earlier, unchanged:

7. **The runtime directory is `%LOCALAPPDATA%\switchboard`.**
8. **Home is `%USERPROFILE%`**, so the state, config and harness paths keep
   their Unix layout under it (`~/.local/state/switchboard`, `~/.config`,
   `~/.claude`, `~/.codex`).
9. **`shell_command` runs `cmd /S /C "COMMAND"`** for the summary command. `/S`
   makes cmd strip only the outer quotes.
10. **Codex on Windows uses the stdio proxy** (`codex app-server proxy`, or
    `SWITCHBOARD_CODEX`) whenever a Codex session is live.
11. **Paths on the wire.** Unix keeps the exact bytes. Windows writes UTF-8 and
    decodes lossily; a journal does not move between OSes.
12. **Boot identity and creation time land together.** Done.
13. **`FocusStrategy::ExactWindow` is shared** by Hyprland and Windows.
14. **The commands client splits its stream** into a reader and a writer.
15. **`switchboard activity` sends through `ipc::record_sender`.**
16. **`announce::write_to` takes `&Path`.**

Decided in this work:

17. **A second bind is refused on every Windows endpoint.** Unix replaces a
    stale socket file; a pipe has no stale file, so an existing name means a
    live daemon.
18. **`watch_exit` refuses a process that has already exited.** Windows keeps
    such a process openable while anyone holds a handle to it.
19. **A single `stat` reads creation times for the process's ancestors only.**
    The hook calls it for each ancestor, and a time costs one open per process.
20. **`setup --check` counts daemons through the process table** where there is
    no uid, and through `ps` elsewhere.
21. **The hook command in `settings.json` is an absolute path with forward
    slashes**, quoted only when it holds a space, so it runs under Git Bash,
    cmd and PowerShell.
22. **`windows-sys` is the only new dependency**, already in the tree through
    Tokio.
23. **A 32-bit process's cwd and environment are the ones it started with.**
    Under WOW64 a process changes only its 32-bit PEB; the daemon reads the
    64-bit one. Reading the 32-bit PEB would need unchecked offsets for a case
    that does not arise: Claude Code, Codex and the terminals are 64-bit. The
    comment in `sys/windows.rs` says so.
24. **Another local user can hold an endpoint's pipe name first.** Pipe names
    are shared by every user on the machine. That user cannot read our records:
    a client refuses a pipe another user owns. The cost is that the daemon
    cannot start, so it is a denial of service only, and is left as is. The
    error now says the name is in use "by a running daemon or by another
    program" instead of blaming a daemon.
25. **A second `watch_layout` takes over the window events** from the first,
    and says so on stderr. Before, the second call's channels stayed silent.

## Checking from Linux

```sh
rustup target add x86_64-pc-windows-gnu
scripts/check-windows
```

`scripts/release-check` runs it when the target is installed and skips it with
a warning otherwise. The script stubs the C compiler, as `check-macos` does, so
the bundled SQLite build script passes without MinGW. It type-checks and lints;
it does not link or run.

On a Windows host:

```sh
cargo test --no-fail-fast
cargo build --bins
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\smoke-windows.ps1
```
