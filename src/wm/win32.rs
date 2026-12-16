//! Windows as a window manager: top-level windows through Win32.
//!
//! - The list is `EnumWindows`; an address is the HWND in hex (`0x...`).
//! - Focus restores a minimized window and calls `SetForegroundWindow`.
//! - A thread with `SetWinEventHook` reports the foreground window and layout changes.
//!
//! The parts that need no Windows API are in `winlogic`.

use super::{
    Window,
    winlogic::{self, Raw},
};
use crate::nav::focus::FocusStrategy;
use std::{io, ptr::null_mut, sync::Arc};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT},
    Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook},
        Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, RegisterHotKey, SendInput},
        WindowsAndMessaging::{
            DispatchMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW,
            EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
            EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND, EnumWindows, GA_ROOT, GW_OWNER,
            GWL_EXSTYLE, GetAncestor, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindow,
            GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
            IsWindow, IsWindowVisible, MSG, OBJID_WINDOW, SW_RESTORE, SetForegroundWindow,
            ShowWindow, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_HOTKEY,
            WS_EX_TOOLWINDOW,
        },
    },
};

const TEXT_MAX: usize = 512;

/// Desktop: the program that owns windows and keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wm {
    /// The Windows shell: every top-level window, addressed by HWND.
    Win32,
}

fn text(read: impl Fn(*mut u16, i32) -> i32) -> String {
    let mut units = [0u16; TEXT_MAX];
    let len = read(units.as_mut_ptr(), units.len() as i32).clamp(0, units.len() as i32);
    String::from_utf16_lossy(&units[..len as usize])
}

fn describe(window: HWND) -> Raw {
    let mut pid = 0u32;
    let mut cloaked = 0u32;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe {
        GetWindowThreadProcessId(window, &mut pid);
        // Fails where the compositor is off; the window then counts as not cloaked.
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        GetWindowRect(window, &mut rect);
        Raw {
            handle: window as isize,
            pid: pid as i32,
            class: text(|out, max| GetClassNameW(window, out, max)),
            title: text(|out, max| GetWindowTextW(window, out, max)),
            visible: IsWindowVisible(window) != 0,
            cloaked,
            owned: !GetWindow(window, GW_OWNER).is_null(),
            tool: GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0,
            at: (i64::from(rect.left), i64::from(rect.top)),
        }
    }
}

unsafe extern "system" fn collect(window: HWND, raws: LPARAM) -> i32 {
    let raws = unsafe { &mut *(raws as *mut Vec<Raw>) };
    raws.push(describe(window));
    1
}

fn foreground() -> Option<isize> {
    let window = unsafe { GetForegroundWindow() };
    (!window.is_null()).then_some(window as isize)
}

fn enumerate() -> io::Result<Vec<Window>> {
    let mut raws: Vec<Raw> = Vec::new();
    if unsafe { EnumWindows(Some(collect), &raw mut raws as LPARAM) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(winlogic::windows(raws, foreground()))
}

fn focus_window(address: &str) -> io::Result<()> {
    let handle = winlogic::parse_address(address)
        .ok_or_else(|| io::Error::other("invalid window address"))?;
    let window = handle as HWND;
    unsafe {
        if IsWindow(window) == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the window is gone",
            ));
        }
        if IsIconic(window) != 0 {
            ShowWindow(window, SW_RESTORE);
        }
        // Windows lets only the process that got the last input take the
        // foreground. An empty mouse input makes this process that one.
        let input = INPUT {
            r#type: INPUT_MOUSE,
            ..std::mem::zeroed()
        };
        SendInput(1, &input, size_of::<INPUT>() as i32);
        if SetForegroundWindow(window) == 0 {
            return Err(io::Error::other("Windows refused the focus change"));
        }
    }
    Ok(())
}

impl Wm {
    pub fn detect() -> Option<Wm> {
        Some(Wm::Win32)
    }

    pub fn name(self) -> &'static str {
        "windows"
    }

    /// Focus lands on the exact window, and the foreground event confirms it.
    pub fn focus_strategy(self) -> FocusStrategy {
        FocusStrategy::ExactWindow
    }

    pub fn expect_focus_change(self) {}

    pub fn frontmost_pid(self) -> Option<i32> {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(foreground()? as HWND, &mut pid) };
        (pid != 0).then_some(pid as i32)
    }

    pub fn request_accessibility(self) {}

    pub fn available(self) -> bool {
        true
    }

    pub async fn windows(self) -> io::Result<Vec<Window>> {
        tokio::task::spawn_blocking(enumerate)
            .await
            .map_err(io::Error::other)?
    }

    pub async fn active_address(self) -> io::Result<Option<String>> {
        Ok(foreground().map(winlogic::address))
    }

    pub async fn focus(self, address: &str) -> io::Result<()> {
        let address = address.to_owned();
        tokio::task::spawn_blocking(move || focus_window(&address))
            .await
            .map_err(io::Error::other)?
    }
}

struct Watch {
    changed: Arc<tokio::sync::Notify>,
    active: tokio::sync::watch::Sender<Option<String>>,
}

// A WinEvent callback takes no context, so the watcher lives here. A later
// watch_layout call takes the place of an earlier one.
static WATCH: std::sync::Mutex<Option<Watch>> = std::sync::Mutex::new(None);
static PUMPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn with_watch(f: impl FnOnce(&Watch)) {
    let watch = WATCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(watch) = watch.as_ref() {
        f(watch);
    }
}

// Returns the watcher it replaced, if any.
fn set_watch(watch: Watch) -> Option<Watch> {
    let mut slot = WATCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    slot.replace(watch)
}

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        let active = foreground().map(winlogic::address);
        with_watch(|watch| drop(watch.active.send_replace(active)));
        return;
    }
    // Only a top-level window changes the layout; controls show and hide all the time.
    let top_level = object == OBJID_WINDOW
        && child == 0
        && !window.is_null()
        && unsafe { GetAncestor(window, GA_ROOT) } == window;
    if top_level {
        with_watch(|watch| watch.changed.notify_one());
    }
}

// Hooks deliver to the thread that set them, through its message loop.
fn pump_events() {
    let ranges = [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ];
    for (first, last) in ranges {
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hook = unsafe { SetWinEventHook(first, last, null_mut(), Some(on_event), 0, 0, flags) };
        if hook.is_null() {
            eprintln!("switchboard: window events {first:#x}..{last:#x} are not watched");
        }
    }
    let mut message: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
        unsafe { DispatchMessageW(&message) };
    }
}

pub async fn watch_layout(
    changed: Arc<tokio::sync::Notify>,
    active: tokio::sync::watch::Sender<Option<String>>,
    desktop: tokio::sync::watch::Sender<Option<Wm>>,
) {
    desktop.send_replace(Wm::detect());
    active.send_replace(foreground().map(winlogic::address));
    if set_watch(Watch { changed, active }).is_some() {
        eprintln!("switchboard: window events now go to the latest watcher");
    }
    if PUMPING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        std::future::pending::<()>().await;
    }
    let spawned = std::thread::Builder::new()
        .name("window-events".into())
        .spawn(pump_events);
    if let Err(error) = spawned {
        PUMPING.store(false, std::sync::atomic::Ordering::SeqCst);
        eprintln!("switchboard: window events are not watched: {error}");
    }
    std::future::pending::<()>().await;
}

/// Register each `(modifiers, virtual key)` and call `pressed` with its index on
/// every press, on this thread, until the process is killed. A combination
/// another program holds is reported and skipped; with none registered this fails.
pub fn run_hotkeys(hotkeys: &[(u32, u32)], pressed: impl Fn(usize)) -> io::Result<()> {
    let mut registered = 0;
    for (index, (modifiers, key)) in hotkeys.iter().enumerate() {
        if unsafe { RegisterHotKey(null_mut(), index as i32, *modifiers, *key) } != 0 {
            registered += 1;
            continue;
        }
        let error = io::Error::last_os_error();
        eprintln!(
            "switchboard keys: binding {} not registered: {error}",
            index + 1
        );
    }
    if registered == 0 {
        return Err(io::Error::other("no hotkey could be registered"));
    }
    let mut message: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
        if message.message == WM_HOTKEY {
            pressed(message.wParam);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn watcher() -> (
        Watch,
        Arc<tokio::sync::Notify>,
        tokio::sync::watch::Receiver<Option<String>>,
    ) {
        let changed = Arc::new(tokio::sync::Notify::new());
        let (active, seen) = tokio::sync::watch::channel(None);
        let watch = Watch {
            changed: changed.clone(),
            active,
        };
        (watch, changed, seen)
    }

    #[tokio::test]
    async fn should_send_events_to_the_latest_watcher_when_a_second_one_is_set() {
        let (first, first_changed, first_seen) = watcher();
        let (second, second_changed, second_seen) = watcher();
        set_watch(first);
        assert!(set_watch(second).is_some());
        with_watch(|watch| watch.changed.notify_one());
        with_watch(|watch| drop(watch.active.send_replace(Some("0x1".into()))));
        let wait = Duration::from_millis(100);
        assert!(
            tokio::time::timeout(wait, second_changed.notified())
                .await
                .is_ok()
        );
        assert!(
            tokio::time::timeout(wait, first_changed.notified())
                .await
                .is_err()
        );
        assert_eq!(second_seen.borrow().as_deref(), Some("0x1"));
        assert_eq!(*first_seen.borrow(), None);
    }
}
