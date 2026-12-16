//! The transport for the daemon's three endpoints. Every other module speaks to
//! these neutral types, so no caller names a socket type or carries a `#[cfg]`.
//!
//! - `hooks.sock`: datagrams carrying one binary wire record each, at most
//!   [`crate::wire::MAX_RECORD`] bytes. Senders never block the harness: they
//!   give up after a short patience.
//! - `events.sock`: datagrams carrying JSON reports. The receiver can learn the
//!   sender's pid where the OS says it (`SCM_CREDENTIALS` on Linux).
//! - `commands.sock`: a stream; one line in, one reply out, then close.
//!
//! Each endpoint is named by the path `config::*_socket()` returns. On Unix that
//! path is the socket itself; on Windows it only names the pipe: [`pipe_name`].

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as os;
#[cfg(windows)]
use windows as os;

pub use os::{
    CommandListener, CommandReader, CommandStream, CommandWriter, Datagram, DatagramSender,
    LiveListener, LiveReader, LiveWriter, RecordSender, bind_commands, bind_datagram, bind_live,
    command_client, datagram_pair, live_client, record_sender, send_record,
};

const PIPE_STEM_MAX: usize = 32;

/// The named pipe that stands for an endpoint path on Windows:
/// `\\.\pipe\switchboard-<hash of the path>-<file stem>`. The hash ignores
/// case and the separator used, as Windows paths do. The stem is only there to
/// be read; it is cut and cleaned so that any path gives a valid, short name.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn pipe_name(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().to_lowercase().replace('/', "\\");
    // FNV-1a, 64 bits.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let stem: String = text
        .rsplit('\\')
        .next()
        .unwrap_or_default()
        .split('.')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(PIPE_STEM_MAX)
        .collect();
    format!(r"\\.\pipe\switchboard-{hash:016x}-{stem}")
}

#[cfg(test)]
mod tests {
    use super::pipe_name;
    use std::path::Path;

    #[test]
    fn should_name_the_pipe_by_hash_and_stem_when_given_an_endpoint_path() {
        let name = pipe_name(Path::new(
            r"C:\Users\a\AppData\Local\switchboard\hooks.sock",
        ));
        assert!(name.starts_with(r"\\.\pipe\switchboard-"), "{name}");
        assert!(name.ends_with("-hooks"), "{name}");
        assert_eq!(
            name.len(),
            r"\\.\pipe\switchboard-".len() + 16 + "-hooks".len()
        );
    }

    #[test]
    fn should_give_the_same_pipe_when_case_or_separator_differs() {
        let a = pipe_name(Path::new(r"C:\Users\A\Switchboard\Hooks.sock"));
        let b = pipe_name(Path::new("c:/users/a/switchboard/hooks.sock"));
        assert_eq!(a, b);
    }

    #[test]
    fn should_give_different_pipes_when_the_directory_or_endpoint_differs() {
        let hooks = pipe_name(Path::new(r"C:\run\one\hooks.sock"));
        assert_ne!(hooks, pipe_name(Path::new(r"C:\run\two\hooks.sock")));
        assert_ne!(hooks, pipe_name(Path::new(r"C:\run\one\events.sock")));
    }

    #[test]
    fn should_keep_the_name_short_and_valid_when_the_path_is_long_or_odd() {
        let long = format!(r"C:\{}\{}.sock", "d".repeat(400), "s".repeat(300));
        let name = pipe_name(Path::new(&long));
        assert!(name.len() <= 256, "{}", name.len());
        assert!(name.ends_with(&"s".repeat(32)));
        let odd = pipe_name(Path::new(r"C:\Üser Näme\with space\ho oks\\ペイン.sock"));
        let tail = odd.strip_prefix(r"\\.\pipe\").unwrap();
        assert!(!tail.contains('\\') && tail.is_ascii(), "{odd}");
        assert!(pipe_name(Path::new("")).ends_with('-'));
    }
}
