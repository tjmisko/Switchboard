//! The parts of the Win32 desktop that need no Windows API: window addresses
//! and which top-level windows count. Pure, so they are tested on every OS;
//! only Windows uses them.

use super::Window;

/// The window is hidden by its own app: a suspended store app, not a window to list.
pub const CLOAKED_BY_APP: u32 = 1;

/// One top-level window as Win32 reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Raw {
    pub handle: isize,
    pub pid: i32,
    pub class: String,
    pub title: String,
    pub visible: bool,
    /// The DWM cloak flags; the shell cloaks a window on another virtual desktop.
    pub cloaked: u32,
    pub owned: bool,
    pub tool: bool,
    pub at: (i64, i64),
}

/// A window handle as an address: `0x` and lower-case hex.
pub fn address(handle: isize) -> String {
    format!("0x{handle:x}")
}

/// The handle an address names. None unless it is `0x`, then 1 to 16 hex
/// digits, and not zero.
pub fn parse_address(address: &str) -> Option<isize> {
    let hex = address.strip_prefix("0x")?;
    if hex.is_empty() || hex.len() > 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let handle = u64::from_str_radix(hex, 16).ok()? as isize;
    (handle != 0).then_some(handle)
}

/// Whether a window is one the user can switch to: visible, with no owner, not
/// a tool window and not cloaked by its app.
pub fn listed(raw: &Raw) -> bool {
    raw.visible && !raw.owned && !raw.tool && raw.cloaked & CLOAKED_BY_APP == 0
}

/// The windows to list. Workspace 1 is the current virtual desktop and 2 stands
/// for every other one, whose windows the shell cloaks.
pub fn windows(raws: Vec<Raw>, foreground: Option<isize>) -> Vec<Window> {
    raws.into_iter()
        .filter(listed)
        .map(|raw| Window {
            address: address(raw.handle),
            pid: raw.pid,
            class: raw.class,
            title: raw.title,
            tag: None,
            workspace: if raw.cloaked == 0 { 1 } else { 2 },
            at: raw.at,
            focused: foreground == Some(raw.handle),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(handle: isize, pid: i32, title: &str) -> Raw {
        Raw {
            handle,
            pid,
            class: "org.wezfurlong.wezterm".into(),
            title: title.into(),
            visible: true,
            ..Raw::default()
        }
    }

    #[test]
    fn should_round_trip_a_handle_when_formatting_and_parsing_an_address() {
        for handle in [1isize, 0x1a2b3c, 0x7fff_ffff_ffff_ffff, -2] {
            assert_eq!(parse_address(&address(handle)), Some(handle));
        }
        assert_eq!(address(0x1A2B), "0x1a2b");
    }

    #[test]
    fn should_refuse_an_address_when_it_is_not_a_nonzero_hex_handle() {
        for bad in [
            "",
            "0x",
            "0x0",
            "0x0000",
            "1a2b",
            "0xzz",
            "0x1a2b ",
            " 0x1a2b",
            "0x-1",
            "0x+1",
            "0x11111111111111111",
            "ax:12:3",
            "0X1A",
        ] {
            assert_eq!(parse_address(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn should_list_only_switchable_windows_when_filtering() {
        let shown = raw(1, 10, "shown");
        let hidden = Raw {
            visible: false,
            ..raw(2, 10, "hidden")
        };
        let owned = Raw {
            owned: true,
            ..raw(3, 10, "dialog")
        };
        let tool = Raw {
            tool: true,
            ..raw(4, 10, "palette")
        };
        let suspended = Raw {
            cloaked: CLOAKED_BY_APP,
            ..raw(5, 11, "store app")
        };
        let elsewhere = Raw {
            cloaked: 2,
            ..raw(6, 12, "other desktop")
        };
        let untitled = raw(7, 13, "");
        let listed: Vec<String> = windows(
            vec![shown, hidden, owned, tool, suspended, elsewhere, untitled],
            None,
        )
        .into_iter()
        .map(|w| w.address)
        .collect();
        assert_eq!(listed, ["0x1", "0x6", "0x7"]);
    }

    #[test]
    fn should_mark_the_foreground_window_and_the_desktop_when_listing() {
        let elsewhere = Raw {
            cloaked: 2,
            at: (-8, 40),
            ..raw(6, 12, "other desktop")
        };
        let listed = windows(vec![raw(1, 10, "a [sbw:10:0]"), elsewhere], Some(1));
        assert!(listed[0].focused && !listed[1].focused);
        assert_eq!((listed[0].workspace, listed[1].workspace), (1, 2));
        assert_eq!(listed[1].at, (-8, 40));
        assert_eq!(listed[0].pid, 10);
        assert_eq!(listed[0].title, "a [sbw:10:0]");
        assert!(windows(Vec::new(), Some(1)).is_empty());
    }

    #[test]
    fn should_mark_no_window_when_the_foreground_one_is_not_listed() {
        let hidden = Raw {
            visible: false,
            ..raw(2, 10, "hidden")
        };
        let listed = windows(vec![raw(1, 10, "a"), hidden], Some(2));
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].focused);
    }
}
