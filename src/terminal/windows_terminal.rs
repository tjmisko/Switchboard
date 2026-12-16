//! Windows Terminal: panes found from the shells it started.
//!
//! Windows Terminal has no interface that lists its tabs or picks one. A pane is
//! each child process it started, and reaching a pane raises the whole window.
//! One process serves every Windows Terminal window, so with more than one
//! window open a pane cannot be placed and gets no route.

use super::{OnFailure, Pane, PaneHandle, Spec, Terminal};
use crate::route::WindowHint;

pub(crate) const SPEC: Spec = Spec {
    name: "windows-terminal",
    process: "windowsterminal",
    window_classes: &["cascadia_hosting_window_class"],
    on_failure: OnFailure::Skip,
    raises_own_window: false,
};

/// The console host Windows Terminal starts beside each shell; not a pane.
const CONSOLE_HOSTS: [&str; 2] = ["openconsole", "conhost"];

pub fn windows_terminal_panes(
    windows: &[crate::wm::Window],
    stats: &[crate::sys::Stat],
) -> Vec<Pane> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for window in windows {
        if !Terminal::WindowsTerminal.owns_window(&window.class) || !seen.insert(window.pid) {
            continue;
        }
        let mine: Vec<_> = windows
            .iter()
            .filter(|w| w.pid == window.pid && Terminal::WindowsTerminal.owns_window(&w.class))
            .collect();
        let [only] = mine.as_slice() else {
            continue;
        };
        // A pane root is a child of the terminal whose `tty` is its own pid.
        let roots: Vec<i32> = stats
            .iter()
            .filter(|stat| stat.ppid == window.pid && stat.tty == stat.pid)
            .filter(|stat| !CONSOLE_HOSTS.contains(&stat.comm.as_str()))
            .map(|stat| stat.tty)
            .collect();
        // Several roots are tabs or panes of the one window; which is in front is unknown.
        out.extend(roots.iter().map(|root| Pane {
            tty: *root,
            terminal: Terminal::WindowsTerminal,
            handle: PaneHandle::Window,
            window: WindowHint::Pid(window.pid),
            focused: roots.len() == 1,
            tab: 0,
            col: 0,
            row: 0,
            title: only.title.clone(),
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        sys::{ProcState, Stat},
        wm::Window,
    };

    const CLASS: &str = "CASCADIA_HOSTING_WINDOW_CLASS";

    fn window(address: &str, pid: i32, class: &str) -> Window {
        Window {
            address: address.into(),
            pid,
            class: class.into(),
            title: format!("title of {address}"),
            tag: None,
            workspace: 1,
            at: (0, 0),
            focused: false,
        }
    }

    fn stat(pid: i32, ppid: i32, tty: i32, comm: &str) -> Stat {
        Stat {
            pid,
            ppid,
            tty,
            starttime: pid as u64,
            state: ProcState::Running,
            comm: comm.into(),
        }
    }

    #[test]
    fn should_make_one_pane_per_shell_when_the_terminal_has_one_window() {
        let windows = [window("0x1", 100, CLASS), window("0x2", 7, "Notepad")];
        let stats = [
            stat(100, 1, 0, "windowsterminal"),
            stat(200, 100, 200, "pwsh"),
            stat(201, 100, 201, "openconsole"),
            stat(210, 100, 210, "cmd"),
            stat(300, 200, 200, "claude"),
        ];
        let panes = windows_terminal_panes(&windows, &stats);
        let ttys: Vec<i32> = panes.iter().map(|p| p.tty).collect();
        assert_eq!(ttys, [200, 210]);
        assert!(panes.iter().all(|p| p.window == WindowHint::Pid(100)));
        assert!(panes.iter().all(|p| p.handle == PaneHandle::Window));
        assert!(panes.iter().all(|p| !p.focused));
        assert_eq!(panes[0].title, "title of 0x1");
    }

    #[test]
    fn should_mark_the_pane_focused_when_it_is_the_only_one() {
        let windows = [window("0x1", 100, CLASS)];
        let stats = [stat(200, 100, 200, "pwsh"), stat(201, 100, 201, "conhost")];
        let panes = windows_terminal_panes(&windows, &stats);
        assert_eq!(panes.len(), 1);
        assert!(panes[0].focused);
    }

    #[test]
    fn should_make_no_pane_when_one_process_has_several_windows() {
        let windows = [window("0x1", 100, CLASS), window("0x2", 100, CLASS)];
        let stats = [stat(200, 100, 200, "pwsh")];
        assert!(windows_terminal_panes(&windows, &stats).is_empty());
    }

    #[test]
    fn should_make_no_pane_when_the_terminal_started_nothing_or_is_not_running() {
        let windows = [window("0x1", 100, CLASS)];
        assert!(windows_terminal_panes(&windows, &[]).is_empty());
        assert!(windows_terminal_panes(&[], &[stat(200, 100, 200, "pwsh")]).is_empty());
        let other = [window("0x1", 100, "org.wezfurlong.wezterm")];
        assert!(windows_terminal_panes(&other, &[stat(200, 100, 200, "pwsh")]).is_empty());
    }

    #[test]
    fn should_skip_a_child_when_its_pid_was_reused_and_it_has_no_pane_root() {
        let windows = [window("0x1", 100, CLASS)];
        let stats = [stat(200, 100, 0, "stale"), stat(210, 100, 210, "pwsh")];
        let panes = windows_terminal_panes(&windows, &stats);
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].tty, 210);
    }

    #[test]
    fn should_route_an_agent_to_the_terminal_window_when_joined() {
        let windows = [
            window("0x1", 100, CLASS),
            window("0x9", 50, "Chrome_WidgetWin_1"),
        ];
        let stats = [stat(200, 100, 200, "pwsh")];
        let panes = windows_terminal_panes(&windows, &stats);
        let routes = crate::route::join(&panes, &windows);
        let route = &routes[&crate::model::location::Location::Tty(200)];
        assert_eq!(route.window.address, "0x1");
    }
}
