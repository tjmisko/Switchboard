use serde_json::json;
use std::collections::HashMap;
use switchboard::{
    sys::{ProcState, Stat},
    terminal::{PaneHandle, parse_wezterm_panes, parse_wezterm_panes_with, wezterm_pane_roots},
};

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

fn environ_of(table: &[(i32, &str)]) -> impl Fn(i32) -> Option<Vec<u8>> {
    let table: HashMap<i32, Vec<u8>> = table
        .iter()
        .map(|(pid, text)| (*pid, text.replace(';', "\0").into_bytes()))
        .collect();
    move |pid| table.get(&pid).cloned()
}

#[test]
fn should_map_each_pane_to_its_root_when_the_gui_started_several_shells() {
    let stats = [
        stat(100, 1, 0, "wezterm-gui"),
        stat(200, 100, 200, "pwsh"),
        stat(210, 100, 210, "cmd"),
        stat(300, 200, 200, "claude"),
        stat(400, 999, 400, "pwsh"),
    ];
    let environ = environ_of(&[
        (200, "A=1;WEZTERM_PANE=0;PATH=C:\\x;"),
        (210, "WEZTERM_PANE=7;"),
        (300, "WEZTERM_PANE=0;"),
        (400, "WEZTERM_PANE=3;"),
    ]);
    let roots = wezterm_pane_roots(&stats, 100, environ);
    assert_eq!(roots, HashMap::from([(0, 200), (7, 210)]));
}

#[test]
fn should_skip_a_child_when_its_pane_id_is_missing_or_not_a_number() {
    let stats = [
        stat(200, 100, 200, "pwsh"),
        stat(210, 100, 210, "cmd"),
        stat(220, 100, 220, "bash"),
        stat(230, 100, 230, "denied"),
        stat(240, 100, 240, "nu"),
        stat(250, 100, 0, "no-root"),
    ];
    let environ = environ_of(&[
        (200, "PATH=x;"),
        (210, "WEZTERM_PANE=abc;"),
        (220, "WEZTERM_PANE=-1;"),
        (240, "XWEZTERM_PANE=5;WEZTERM_PANE_X=6;WEZTERM_PANE=;"),
        (250, "WEZTERM_PANE=9;"),
    ]);
    assert!(wezterm_pane_roots(&stats, 100, environ).is_empty());
    assert!(wezterm_pane_roots(&[], 100, |_| None).is_empty());
}

#[test]
fn should_place_a_pane_by_its_root_when_wezterm_reports_no_tty() {
    let list = json!([
        {"window_id": 0, "tab_id": 0, "pane_id": 0, "title": "pwsh", "is_active": true,
         "left_col": 0, "top_row": 0},
        {"window_id": 0, "tab_id": 1, "pane_id": 7, "title": "cmd", "is_active": true,
         "left_col": 0, "top_row": 0, "tty_name": null},
        {"window_id": 0, "tab_id": 2, "pane_id": 9, "title": "unknown", "is_active": true},
    ]);
    let roots = HashMap::from([(0u64, 200), (7u64, 210)]);
    let panes = parse_wezterm_panes_with(&list, Some(100), None, Some(7), &roots);
    assert_eq!(panes.len(), 2);
    assert_eq!((panes[0].tty, panes[0].tab), (200, 1));
    assert_eq!((panes[1].tty, panes[1].tab), (210, 2));
    assert!(!panes[0].focused && panes[1].focused);
    assert_eq!(
        panes[1].handle,
        PaneHandle::WezTerm {
            socket: None,
            gui: Some(100),
            window: 0,
            pane: 7
        }
    );
    assert!(parse_wezterm_panes(&list, Some(100), None, None).is_empty());
}
