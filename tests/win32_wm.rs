//! The Win32 desktop backend against the real API. A build job has no desktop,
//! so these check what holds with or without windows on screen.
#![cfg(windows)]

use switchboard::wm::{Desktop, Wm};

#[test]
fn should_always_report_the_win32_desktop_when_detecting() {
    assert_eq!(Wm::detect(), Some(Wm::Win32));
    assert_eq!(Wm::Win32.name(), "windows");
    assert!(Wm::Win32.available());
}

#[tokio::test]
async fn should_list_windows_with_hex_addresses_and_at_most_one_focused() {
    let windows = Desktop::windows(Wm::Win32).await.unwrap();
    println!("{} top-level windows listed", windows.len());
    for window in &windows {
        assert!(window.address.starts_with("0x"), "{window:?}");
        assert!(window.pid > 0, "{window:?}");
        assert!(matches!(window.workspace, 1 | 2), "{window:?}");
    }
    assert!(windows.iter().filter(|w| w.focused).count() <= 1);
    let active = Desktop::active(Wm::Win32).await.unwrap();
    if let Some(active) = active {
        assert!(active.starts_with("0x"));
    }
}

#[tokio::test]
async fn should_refuse_to_focus_when_the_address_is_not_a_window() {
    for bad in ["", "0x", "0x0", "ax:1:2", "0xzz", "12"] {
        let error = Desktop::focus(Wm::Win32, bad).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Other, "{bad:?}: {error}");
    }
    // A handle that names no window.
    let gone = Desktop::focus(Wm::Win32, "0x7ffffff1").await.unwrap_err();
    assert_eq!(gone.kind(), std::io::ErrorKind::NotFound, "{gone}");
}
