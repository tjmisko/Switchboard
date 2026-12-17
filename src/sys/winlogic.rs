//! The parts of the Windows answers that need no Windows API: parsing a command
//! line, naming a program, converting a FILETIME and finding a pane's root
//! process. Pure, so they are tested on every OS; only Windows uses them.

use std::collections::HashMap;

/// Terminal programs whose direct children are pane roots, as `comm` names.
pub const TERMINALS: [&str; 4] = [
    "wezterm-gui",
    "wezterm-mux-server",
    "windowsterminal",
    "alacritty",
];

const ANCESTOR_DEPTH: usize = 64;
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;

/// The `comm` of an executable file name: lower case, without `.exe`.
pub fn comm(exe: &str) -> String {
    let name = exe.to_lowercase();
    match name.strip_suffix(".exe") {
        Some(stem) if !stem.is_empty() => stem.to_owned(),
        _ => name,
    }
}

/// The program a command's first argument names: its last path component, by
/// either separator, without `.exe`.
pub fn program_name(arg0: &str) -> &str {
    let name = arg0.rsplit(['/', '\\']).next().unwrap_or(arg0);
    let cut = name.len().saturating_sub(4);
    match name.get(cut..) {
        Some(tail) if cut > 0 && tail.eq_ignore_ascii_case(".exe") => &name[..cut],
        _ => name,
    }
}

/// A FILETIME (100 ns ticks since 1601) as Unix milliseconds. None before 1970.
pub fn filetime_unix_ms(filetime: u64) -> Option<i64> {
    let ticks = filetime.checked_sub(FILETIME_UNIX_EPOCH)?;
    i64::try_from(ticks / 10_000).ok()
}

/// Split a command line as `CommandLineToArgvW` does. The program name ends at
/// its closing quote or the first space and takes no escapes. In the arguments,
/// 2n backslashes before a quote are n backslashes, 2n+1 are n and a literal
/// quote, and a doubled quote inside quotes is one quote.
pub fn split_command_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut args = Vec::new();
    let mut at = 0;
    let mut program = String::new();
    if chars.first() == Some(&'"') {
        at = 1;
        while at < chars.len() && chars[at] != '"' {
            program.push(chars[at]);
            at += 1;
        }
        at += 1;
    } else {
        while at < chars.len() && chars[at] != ' ' && chars[at] != '\t' {
            program.push(chars[at]);
            at += 1;
        }
    }
    if program.is_empty() && at >= chars.len() {
        return args;
    }
    args.push(program);
    loop {
        while at < chars.len() && (chars[at] == ' ' || chars[at] == '\t') {
            at += 1;
        }
        if at >= chars.len() {
            return args;
        }
        let mut arg = String::new();
        let mut quoted = false;
        while at < chars.len() {
            let c = chars[at];
            if !quoted && (c == ' ' || c == '\t') {
                break;
            }
            if c == '\\' {
                let mut slashes = 0;
                while at < chars.len() && chars[at] == '\\' {
                    slashes += 1;
                    at += 1;
                }
                if chars.get(at) != Some(&'"') {
                    arg.extend(std::iter::repeat_n('\\', slashes));
                    continue;
                }
                arg.extend(std::iter::repeat_n('\\', slashes / 2));
                if slashes % 2 == 1 {
                    arg.push('"');
                    at += 1;
                }
                continue;
            }
            if c == '"' {
                if quoted && chars.get(at + 1) == Some(&'"') {
                    arg.push('"');
                    at += 2;
                    continue;
                }
                quoted = !quoted;
                at += 1;
                continue;
            }
            arg.push(c);
            at += 1;
        }
        args.push(arg);
    }
}

/// One row of the process table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub pid: i32,
    pub ppid: i32,
    /// Creation time, 0 when it could not be read.
    pub starttime: u64,
    pub comm: String,
}

/// Clear each parent that cannot be the real one. Windows keeps the pid of a
/// parent that has exited, and that pid may since name a younger process.
pub fn drop_reused_parents(rows: &mut [Row]) {
    let started: HashMap<i32, u64> = rows.iter().map(|r| (r.pid, r.starttime)).collect();
    for row in rows.iter_mut() {
        let Some(parent) = started.get(&row.ppid) else {
            continue;
        };
        let reused = *parent != 0 && row.starttime != 0 && *parent > row.starttime;
        if reused || row.ppid == row.pid {
            row.ppid = 0;
        }
    }
}

/// Where `pid` and its ancestors sit in `rows`, nearest first.
pub fn lineage(rows: &[Row], pid: i32) -> Vec<usize> {
    let at: HashMap<i32, usize> = rows.iter().enumerate().map(|(i, r)| (r.pid, i)).collect();
    let mut out = Vec::new();
    let mut next = pid;
    while let Some(index) = at.get(&next)
        && out.len() <= ANCESTOR_DEPTH
        && !out.contains(index)
    {
        out.push(*index);
        next = rows[*index].ppid;
    }
    out
}

/// The console host Windows starts for each console, as `comm` names.
pub const CONSOLE_HOSTS: [&str; 2] = ["conhost", "openconsole"];

/// The pane root of every process that has one: the process itself or its
/// nearest ancestor whose parent opens panes. It stands in for the tty.
///
/// A parent opens panes when it is a known terminal or has a console host among
/// its children, which is how any program that hosts a pseudo-console looks. In
/// a classic console window the host belongs to the shell, so each program the
/// shell starts is its own root. A process with no such ancestor that owns a
/// console host itself is its own root.
pub fn pane_roots(rows: &[Row]) -> HashMap<i32, i32> {
    let by_pid: HashMap<i32, &Row> = rows.iter().map(|r| (r.pid, r)).collect();
    let console_host = |row: &Row| CONSOLE_HOSTS.contains(&row.comm.as_str());
    let hosts: std::collections::HashSet<i32> = rows
        .iter()
        .filter(|row| console_host(row))
        .map(|row| row.ppid)
        .collect();
    let opens_panes = |pid: i32| {
        hosts.contains(&pid)
            || by_pid
                .get(&pid)
                .is_some_and(|r| TERMINALS.contains(&r.comm.as_str()))
    };
    let terminal = |row: &Row| TERMINALS.contains(&row.comm.as_str());
    let mut roots = HashMap::new();
    for row in rows.iter().filter(|row| !console_host(row)) {
        // A program started straight into its own console has no such parent
        // and is its own root: the nearest ancestor that owns a console host.
        let mut owner = None;
        let mut at = row;
        for _ in 0..ANCESTOR_DEPTH {
            if owner.is_none() && hosts.contains(&at.pid) && !terminal(at) {
                owner = Some(at.pid);
            }
            if at.ppid <= 0 {
                break;
            }
            if opens_panes(at.ppid) {
                owner = Some(at.pid);
                break;
            }
            let Some(parent) = by_pid.get(&at.ppid) else {
                break;
            };
            at = parent;
        }
        if let Some(root) = owner {
            roots.insert(row.pid, root);
        }
    }
    roots
}

/// A process's environment block (UTF-16, `NAME=value` entries each ending in
/// NUL, then one more NUL) as the NUL-separated UTF-8 bytes `/proc` gives.
pub fn environ_bytes(block: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in block.split(|unit| *unit == 0) {
        if entry.is_empty() {
            break;
        }
        out.extend(String::from_utf16_lossy(entry).as_bytes());
        out.push(0);
    }
    out
}

/// A current directory as the PEB holds it, without the trailing separator
/// that every directory but a drive root carries.
pub fn trim_directory(dir: &str) -> &str {
    let trimmed = dir.trim_end_matches('\\');
    if trimmed.ends_with(':') || trimmed.is_empty() {
        return dir;
    }
    trimmed
}

/// The 128-bit boot identity: the machine's GUID with the boot counter folded in.
pub fn boot_identity(machine_guid: &str, boot_count: u32) -> u128 {
    let hex: String = machine_guid.chars().filter(|c| *c != '-').collect();
    let machine = match hex.len() {
        32 => u128::from_str_radix(&hex, 16).unwrap_or(0),
        _ => 0,
    };
    machine ^ u128::from(boot_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: i32, ppid: i32, starttime: u64, comm: &str) -> Row {
        Row {
            pid,
            ppid,
            starttime,
            comm: comm.into(),
        }
    }

    fn split(line: &str) -> Vec<String> {
        split_command_line(line)
    }

    #[test]
    fn should_strip_exe_and_lower_case_when_naming_a_comm() {
        assert_eq!(comm("Claude.EXE"), "claude");
        assert_eq!(comm("codex"), "codex");
        assert_eq!(comm("node.exe"), "node");
        assert_eq!(comm(".exe"), ".exe");
        assert_eq!(comm(""), "");
    }

    #[test]
    fn should_take_the_last_component_when_naming_a_program() {
        assert_eq!(
            program_name(r"C:\Users\a b\.local\bin\claude.exe"),
            "claude"
        );
        assert_eq!(program_name("C:/tools/codex.EXE"), "codex");
        assert_eq!(program_name("/usr/bin/claude"), "claude");
        assert_eq!(program_name("claude"), "claude");
        assert_eq!(program_name(r"C:\dir\"), "");
        assert_eq!(program_name(".exe"), ".exe");
        assert_eq!(program_name(r"C:\Üser\ペイン.exe"), "ペイン");
        assert_eq!(program_name(""), "");
    }

    #[test]
    fn should_convert_a_filetime_when_it_is_after_1970() {
        assert_eq!(filetime_unix_ms(116_444_736_000_000_000), Some(0));
        assert_eq!(filetime_unix_ms(116_444_736_000_010_000), Some(1));
        assert_eq!(filetime_unix_ms(0), None);
        assert_eq!(filetime_unix_ms(116_444_735_999_999_999), None);
    }

    #[test]
    fn should_split_plain_arguments_when_there_are_no_quotes() {
        assert_eq!(
            split("claude --print  hello"),
            ["claude", "--print", "hello"]
        );
        assert_eq!(split("claude"), ["claude"]);
        assert_eq!(split("claude   "), ["claude"]);
        assert!(split("").is_empty());
    }

    #[test]
    fn should_keep_spaces_when_the_program_path_is_quoted() {
        assert_eq!(
            split(r#""C:\Program Files\App\app.exe" -x "a b""#),
            [r"C:\Program Files\App\app.exe", "-x", "a b"]
        );
    }

    #[test]
    fn should_not_unescape_when_reading_the_program_name() {
        assert_eq!(split(r#""C:\dir\" arg"#), [r"C:\dir\", "arg"]);
    }

    #[test]
    fn should_follow_the_backslash_rules_when_a_quote_follows() {
        assert_eq!(split(r#"p a\\\"b"#), ["p", r#"a\"b"#]);
        assert_eq!(split(r#"p "a\\" b"#), ["p", r"a\", "b"]);
        assert_eq!(split(r#"p a\\b"#), ["p", r"a\\b"]);
        assert_eq!(split(r#"p \"q\""#), ["p", r#""q""#]);
    }

    #[test]
    fn should_read_a_doubled_quote_as_one_when_inside_quotes() {
        assert_eq!(split(r#"p "a""b""#), ["p", r#"a"b"#]);
    }

    #[test]
    fn should_keep_an_empty_argument_when_it_is_quoted() {
        assert_eq!(split(r#"p "" x"#), ["p", "", "x"]);
    }

    #[test]
    fn should_end_the_argument_when_a_quote_is_never_closed() {
        assert_eq!(split(r#"p "a b"#), ["p", "a b"]);
    }

    #[test]
    fn should_split_non_ascii_arguments_when_they_are_present() {
        assert_eq!(
            split(r#""C:\Üser\ペイン.exe" "héllo wörld""#),
            [r"C:\Üser\ペイン.exe", "héllo wörld"]
        );
    }

    #[test]
    fn should_name_the_terminal_child_when_a_process_is_under_it() {
        let rows = [
            row(10, 1, 1, "explorer"),
            row(20, 10, 2, "wezterm-gui"),
            row(30, 20, 3, "pwsh"),
            row(40, 30, 4, "claude"),
            row(50, 40, 5, "bash"),
            row(60, 20, 3, "openconsole"),
        ];
        let roots = pane_roots(&rows);
        assert_eq!(roots.get(&30), Some(&30));
        assert_eq!(roots.get(&40), Some(&30));
        assert_eq!(roots.get(&50), Some(&30));
        assert_eq!(roots.get(&60), None);
        assert_eq!(roots.get(&20), None);
        assert_eq!(roots.get(&10), None);
    }

    #[test]
    fn should_give_each_pane_its_own_root_when_a_terminal_has_several() {
        let rows = [
            row(20, 1, 2, "windowsterminal"),
            row(30, 20, 3, "pwsh"),
            row(31, 20, 3, "cmd"),
            row(40, 30, 4, "claude"),
            row(41, 31, 4, "codex"),
        ];
        let roots = pane_roots(&rows);
        assert_eq!(roots.get(&40), Some(&30));
        assert_eq!(roots.get(&41), Some(&31));
    }

    #[test]
    fn should_name_the_child_of_a_pseudo_console_host_when_the_host_is_not_a_known_terminal() {
        let rows = [
            row(10, 1, 1, "explorer"),
            row(20, 10, 2, "code"),
            row(21, 20, 3, "conhost"),
            row(22, 20, 3, "conhost"),
            row(30, 20, 3, "pwsh"),
            row(31, 20, 3, "bash"),
            row(40, 30, 4, "claude"),
            row(41, 31, 4, "codex"),
        ];
        let roots = pane_roots(&rows);
        assert_eq!(roots.get(&40), Some(&30));
        assert_eq!(roots.get(&41), Some(&31));
        assert_eq!(roots.get(&30), Some(&30));
        assert_eq!(roots.get(&20), Some(&20));
        assert_eq!(roots.get(&21), None);
        assert_eq!(roots.get(&10), None);
    }

    #[test]
    fn should_make_a_program_its_own_root_when_it_was_started_into_its_own_console() {
        let rows = [
            row(10, 1, 1, "explorer"),
            row(40, 10, 4, "claude"),
            row(41, 40, 4, "conhost"),
            row(50, 40, 5, "git"),
            row(60, 10, 4, "notepad"),
        ];
        let roots = pane_roots(&rows);
        assert_eq!(roots.get(&40), Some(&40));
        assert_eq!(roots.get(&50), Some(&50));
        assert_eq!(roots.get(&60), None);
        assert_eq!(roots.get(&41), None);
    }

    #[test]
    fn should_stay_in_the_pane_when_a_program_there_opens_a_hidden_console() {
        let rows = [
            row(20, 1, 2, "windowsterminal"),
            row(21, 20, 3, "openconsole"),
            row(30, 20, 3, "pwsh"),
            row(40, 30, 4, "claude"),
            row(50, 40, 5, "bash"),
            row(51, 50, 5, "conhost"),
        ];
        let roots = pane_roots(&rows);
        assert_eq!(roots.get(&50), Some(&30));
        assert_eq!(roots.get(&40), Some(&30));
        assert_eq!(roots.get(&20), None);
    }

    #[test]
    fn should_make_each_program_its_own_root_when_the_shell_owns_a_classic_console() {
        let rows = [
            row(10, 1, 1, "explorer"),
            row(30, 10, 3, "cmd"),
            row(31, 30, 3, "conhost"),
            row(40, 30, 4, "claude"),
            row(50, 40, 5, "git"),
        ];
        let roots = pane_roots(&rows);
        assert_eq!(roots.get(&40), Some(&40));
        assert_eq!(roots.get(&50), Some(&40));
        assert_eq!(roots.get(&30), Some(&30));
    }

    #[test]
    fn should_find_no_root_when_no_ancestor_is_a_terminal() {
        let rows = [row(10, 1, 1, "explorer"), row(30, 10, 3, "cmd")];
        assert!(pane_roots(&rows).is_empty());
    }

    #[test]
    fn should_stop_when_the_parent_chain_loops() {
        let rows = [row(10, 11, 1, "a"), row(11, 10, 1, "b")];
        assert!(pane_roots(&rows).is_empty());
    }

    #[test]
    fn should_stop_when_a_parent_is_missing_from_the_table() {
        let rows = [row(40, 999, 4, "claude")];
        assert!(pane_roots(&rows).is_empty());
    }

    #[test]
    fn should_clear_the_parent_when_its_pid_was_reused_by_a_younger_process() {
        let mut rows = [
            row(20, 1, 900, "wezterm-gui"),
            row(40, 20, 500, "claude"),
            row(41, 20, 950, "pwsh"),
        ];
        drop_reused_parents(&mut rows);
        assert_eq!(rows[1].ppid, 0);
        assert_eq!(rows[2].ppid, 20);
        assert!(!pane_roots(&rows).contains_key(&40));
    }

    #[test]
    fn should_keep_the_parent_when_a_creation_time_is_unknown() {
        let mut rows = [row(4, 0, 0, "system"), row(40, 4, 500, "smss")];
        drop_reused_parents(&mut rows);
        assert_eq!(rows[1].ppid, 4);
        let mut rows = [row(20, 1, 900, "a"), row(40, 20, 0, "b")];
        drop_reused_parents(&mut rows);
        assert_eq!(rows[1].ppid, 20);
    }

    #[test]
    fn should_clear_the_parent_when_a_process_is_its_own_parent() {
        let mut rows = [row(0, 0, 0, "idle")];
        drop_reused_parents(&mut rows);
        assert_eq!(rows[0].ppid, 0);
        let mut rows = [row(7, 7, 5, "odd")];
        drop_reused_parents(&mut rows);
        assert_eq!(rows[0].ppid, 0);
    }

    #[test]
    fn should_list_the_process_then_its_ancestors_when_asked_for_a_lineage() {
        let rows = [
            row(10, 1, 1, "explorer"),
            row(20, 10, 2, "wezterm-gui"),
            row(30, 20, 3, "pwsh"),
            row(99, 10, 3, "other"),
        ];
        assert_eq!(lineage(&rows, 30), [2, 1, 0]);
        assert_eq!(lineage(&rows, 10), [0]);
        assert!(lineage(&rows, 7).is_empty());
        let looped = [row(10, 11, 1, "a"), row(11, 10, 1, "b")];
        assert_eq!(lineage(&looped, 10), [0, 1]);
        let own_parent = [row(0, 0, 0, "idle")];
        assert_eq!(lineage(&own_parent, 0), [0]);
    }

    #[test]
    fn should_separate_entries_with_nul_when_converting_an_environment() {
        let block: Vec<u16> = "A=1\0PATH=C:\\x;D:\\ü\0\0junk".encode_utf16().collect();
        assert_eq!(environ_bytes(&block), "A=1\0PATH=C:\\x;D:\\ü\0".as_bytes());
        assert!(environ_bytes(&[]).is_empty());
        assert!(environ_bytes(&[0, 0]).is_empty());
    }

    #[test]
    fn should_replace_bad_units_when_the_environment_is_not_utf16() {
        let block = [0x41, 0x3d, 0xd800, 0];
        assert_eq!(environ_bytes(&block), "A=\u{fffd}\0".as_bytes());
    }

    #[test]
    fn should_trim_the_separator_when_the_directory_is_not_a_root() {
        assert_eq!(trim_directory(r"C:\Users\a b\"), r"C:\Users\a b");
        assert_eq!(trim_directory(r"C:\"), r"C:\");
        assert_eq!(trim_directory(r"C:\Users"), r"C:\Users");
        assert_eq!(
            trim_directory(r"\\server\share\dir\"),
            r"\\server\share\dir"
        );
        assert_eq!(trim_directory(""), "");
        assert_eq!(trim_directory(r"\"), r"\");
    }

    #[test]
    fn should_differ_between_boots_when_the_counter_changes() {
        let guid = "6f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let first = boot_identity(guid, 41);
        assert_ne!(first, boot_identity(guid, 42));
        assert_eq!(first, boot_identity(guid, 41));
        assert_ne!(first, 0);
        assert_eq!(boot_identity("", 7), 7);
        assert_eq!(boot_identity("not a guid", 0), 0);
    }
}
