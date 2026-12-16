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

const MOD_ALT: u32 = 1;
const MOD_CONTROL: u32 = 2;
const MOD_SHIFT: u32 = 4;
const MOD_WIN: u32 = 8;
/// Holding the keys down sends one press, not a stream of them.
const MOD_NOREPEAT: u32 = 0x4000;

/// A binding as `RegisterHotKey` takes it: the modifier flags and the virtual
/// key. `key` is the key as written in the keys file and `modifiers` are the
/// masks in `crate::keys`; `cmd` is the Windows key. None for a key Windows
/// has no code for.
pub fn hotkey(key: &str, modifiers: u32) -> Option<(u32, u32)> {
    use crate::keys::{CMD, CONTROL, OPTION, SHIFT};
    let mut flags = MOD_NOREPEAT;
    for (mask, flag) in [
        (CONTROL, MOD_CONTROL),
        (OPTION, MOD_ALT),
        (SHIFT, MOD_SHIFT),
        (CMD, MOD_WIN),
    ] {
        if modifiers & mask != 0 {
            flags |= flag;
        }
    }
    Some((flags, virtual_key(key)?))
}

fn virtual_key(key: &str) -> Option<u32> {
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        match c {
            'a'..='z' => return Some(0x41 + (c as u32 - 'a' as u32)),
            '0'..='9' => return Some(0x30 + (c as u32 - '0' as u32)),
            _ => {}
        }
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=20).contains(&n).then(|| 0x70 + n - 1);
    }
    Some(match key {
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "space" => 0x20,
        "return" | "enter" => 0x0d,
        "tab" => 0x09,
        "escape" => 0x1b,
        ";" => 0xba,
        "=" => 0xbb,
        "," => 0xbc,
        "-" => 0xbd,
        "." => 0xbe,
        "/" => 0xbf,
        "`" => 0xc0,
        "[" => 0xdb,
        "\\" => 0xdc,
        "]" => 0xdd,
        "'" => 0xde,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_map_every_default_binding_when_registering_hotkeys() {
        let bindings = crate::keys::parse(crate::keys::DEFAULTS).unwrap();
        let keys: Vec<(u32, u32)> = bindings
            .iter()
            .map(|b| hotkey(&b.key, b.modifiers).unwrap())
            .collect();
        let ctrl_alt = MOD_NOREPEAT | MOD_CONTROL | MOD_ALT;
        assert_eq!(keys, [(ctrl_alt, 0x27), (ctrl_alt, 0x25), (ctrl_alt, 0x41)]);
    }

    #[test]
    fn should_map_each_modifier_when_a_binding_names_it() {
        let one = |line: &str| {
            let binding = crate::keys::parse(line).unwrap().remove(0);
            hotkey(&binding.key, binding.modifiers).unwrap()
        };
        assert_eq!(
            one("cmd+shift+m mode attention"),
            (MOD_NOREPEAT | MOD_WIN | MOD_SHIFT, 0x4d)
        );
        assert_eq!(one("alt+f12 next"), (MOD_NOREPEAT | MOD_ALT, 0x7b));
        assert_eq!(one("ctrl+0 next"), (MOD_NOREPEAT | MOD_CONTROL, 0x30));
        assert_eq!(one("ctrl+9 next").1, 0x39);
        assert_eq!(one("ctrl+z next").1, 0x5a);
        assert_eq!(one("ctrl+f20 next").1, 0x83);
        assert_eq!(one("ctrl+enter next").1, one("ctrl+return next").1);
    }

    #[test]
    fn should_give_every_key_the_parser_accepts_a_distinct_code() {
        let mut names: Vec<String> = ('a'..='z').chain('0'..='9').map(String::from).collect();
        names.extend((1..=20).map(|n| format!("f{n}")));
        names.extend(
            [
                "left", "right", "up", "down", "space", "return", "tab", "escape", "-", "=", "[",
                "]", ";", "'", ",", ".", "/", "\\", "`",
            ]
            .map(String::from),
        );
        let mut codes: Vec<u32> = names
            .iter()
            .map(|name| {
                assert!(
                    crate::keys::parse(&format!("ctrl+{name} next")).is_ok(),
                    "{name}"
                );
                virtual_key(name).unwrap_or_else(|| panic!("{name} has no code"))
            })
            .collect();
        let count = codes.len();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), count);
    }

    #[test]
    fn should_give_no_code_when_the_key_is_unknown() {
        for key in ["", "f0", "f21", "ß", "home", "aa"] {
            assert_eq!(virtual_key(key), None, "{key:?}");
        }
    }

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
