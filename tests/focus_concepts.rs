use std::{fs, path::PathBuf};
use switchboard::{nav::focus::Confirm, terminal::Terminal, wm::Wm};

#[cfg(target_os = "linux")]
const DESKTOPS: &[Wm] = &[Wm::Hyprland, Wm::I3, Wm::Niri, Wm::X11, Wm::Kwin, Wm::Gnome];
#[cfg(target_os = "macos")]
const DESKTOPS: &[Wm] = &[Wm::Accessibility, Wm::AeroSpace];
#[cfg(windows)]
const DESKTOPS: &[Wm] = &[Wm::Win32];

fn row(name: &str) -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/focus.md");
    let text = fs::read_to_string(path).unwrap();
    let start = format!("| `{name}` |");
    let rows: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with(&start))
        .collect();
    assert_eq!(rows.len(), 1, "docs/focus.md needs one row for {name}");
    let cells: Vec<String> = rows[0]
        .trim_matches('|')
        .split(" | ")
        .map(|cell| cell.trim().to_owned())
        .collect();
    assert_eq!(cells.len(), 6, "{name}");
    cells
}

#[test]
fn should_document_how_focus_is_confirmed_when_a_desktop_is_supported() {
    for wm in DESKTOPS {
        let confirmed = match wm.focus_strategy().confirm() {
            Confirm::ActiveWindowEvent => "event",
            Confirm::PollRoute => "polled",
            Confirm::Assume => "assumed",
        };
        assert_eq!(row(&format!("{wm:?}"))[5], confirmed, "{wm:?}");
    }
}

#[test]
fn should_document_who_raises_the_window_when_a_terminal_is_supported() {
    for terminal in Terminal::ALL {
        let raises = if terminal.raises_own_window() {
            "yes"
        } else {
            "no"
        };
        assert_eq!(row(&format!("{terminal:?}"))[5], raises, "{terminal:?}");
    }
}
