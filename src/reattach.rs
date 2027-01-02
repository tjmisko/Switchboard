//! `switchboard attach`: reattaches a remote tmux pane in a new local terminal. Opens a
//! terminal on a local background session too.

use crate::{announce, federation::RemoteKey, harness::Harness, nav, process::ProcessKey};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const TMUX_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];
pub const SPAWN_GRACE: Duration = Duration::from_secs(2);
const FIRST_REPORT: Duration = Duration::from_millis(500);
// Reports repeat, so a daemon that restarts or a host that comes back learns of the window again.
const REPORT_AGAIN: Duration = Duration::from_secs(30);
const REPORT_RETRY: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TmuxPane {
    pub socket: String,
    pub server: i32,
    pub pane: String,
}

pub(crate) fn var<'a>(environ: &'a [u8], name: &str) -> Option<&'a str> {
    environ.split(|b| *b == 0).find_map(|entry| {
        let value = entry.strip_prefix(name.as_bytes())?.strip_prefix(b"=")?;
        std::str::from_utf8(value).ok()
    })
}

pub fn tmux_pane(environ: &[u8]) -> Option<TmuxPane> {
    let mut parts = var(environ, "TMUX")?.rsplitn(3, ',');
    let _session = parts.next()?;
    let server = parts.next()?.parse().ok().filter(|pid| *pid > 0)?;
    let socket = parts.next()?;
    if !socket.starts_with('/') || socket.chars().any(char::is_control) {
        return None;
    }
    let pane = var(environ, "TMUX_PANE")?;
    let digits = pane.strip_prefix('%')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(TmuxPane {
        socket: socket.to_owned(),
        server,
        pane: pane.to_owned(),
    })
}

pub fn tmux_args(pane: &TmuxPane) -> Vec<String> {
    let p = pane.pane.as_str();
    [
        "-S",
        &pane.socket,
        "select-window",
        "-t",
        p,
        ";",
        "select-pane",
        "-t",
        p,
        ";",
        "attach-session",
        "-t",
        p,
    ]
    .map(str::to_owned)
    .to_vec()
}

pub fn parse_tail(tail: &str) -> Option<ProcessKey> {
    let key = RemoteKey::from_tail("local", tail)?;
    Some(ProcessKey {
        pid: i32::try_from(key.pid).ok()?,
        starttime: key.starttime,
        boot: u128::from_str_radix(&key.boot, 16).ok()?,
    })
}

/// The tmux pane a live process runs in.
pub fn pane_of(key: ProcessKey) -> Option<TmuxPane> {
    if crate::process::key_for_pid(key.pid) != Some(key) {
        return None;
    }
    tmux_pane(&crate::sys::environ(key.pid)?)
}

pub fn reattachable(key: ProcessKey) -> bool {
    pane_of(key).is_some()
}

pub fn ssh_args(key: &RemoteKey) -> Vec<String> {
    vec![
        "-t".into(),
        "--".into(),
        key.host.clone(),
        format!("~/.local/bin/{}", crate::config::NAME),
        "attach".into(),
        key.tail(),
    ]
}

/// mosh starts a program without a shell, so `sh` finds the home directory. mosh also drops
/// the exit status, so a failure waits for Enter on the host, where its message is.
pub fn mosh_args(key: &RemoteKey) -> Vec<String> {
    let attach = format!("~/.local/bin/{} attach {}", crate::config::NAME, key.tail());
    vec![
        "--".into(),
        key.host.clone(),
        "sh".into(),
        "-c".into(),
        format!("{attach} || {{ printf 'press Enter to close'; read -r _; }}"),
    ]
}

// The command that attaches a terminal to session `id`. The program is looked up where the
// session's own process would find it, since the daemon's PATH may not have it.
pub fn session_command(
    harness: Harness,
    id: &str,
    environ: Option<Vec<u8>>,
) -> Option<Vec<String>> {
    let args = harness.attach_args(id)?;
    let name = harness.process_name();
    let found = environ
        .as_deref()
        .and_then(|environ| var(environ, "PATH"))
        .and_then(|path| {
            std::env::split_paths(path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(name))
                .find(|candidate| candidate.is_file())
        })
        .and_then(|path| path.into_os_string().into_string().ok());
    let mut command = vec![found.unwrap_or_else(|| name.to_owned())];
    command.extend(args);
    Some(command)
}

pub fn bind_value(key: &RemoteKey) -> String {
    format!("{}:{}", key.host, key.tail())
}

pub fn spawn_args(
    terminal: &[String],
    exe: &Path,
    key: &RemoteKey,
) -> Option<(String, Vec<String>)> {
    let (program, lead) = terminal.split_first()?;
    let mut args = lead.to_vec();
    args.push(exe.display().to_string());
    args.push("attach".into());
    args.push(key.selector());
    Some((program.clone(), args))
}

pub(crate) fn find_tmux(server: i32) -> PathBuf {
    let from_server = crate::sys::cmdline(server)
        .and_then(|argv| argv.into_iter().next())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_file());
    if let Some(path) = from_server {
        return path;
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(TMUX_DIRS.iter().map(PathBuf::from))
        .map(|dir| dir.join("tmux"))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from("tmux"))
}

fn attach_here(tail: &str) -> io::Result<()> {
    let host = crate::sys::hostname();
    let key = parse_tail(tail).ok_or_else(|| io::Error::other("attach: malformed session"))?;
    if crate::process::key_for_pid(key.pid) != Some(key) {
        return Err(io::Error::other(format!("{host}: session ended")));
    }
    let pane = crate::sys::environ(key.pid)
        .as_deref()
        .and_then(tmux_pane)
        .ok_or_else(|| io::Error::other(format!("{host}: session is not in tmux")))?;
    let error =
        crate::sys::exec(std::process::Command::new(find_tmux(pane.server)).args(tmux_args(&pane)));
    Err(io::Error::other(format!("{host}: tmux: {error}")))
}

/// The command that tells the daemon this process shows `key` on its own tty.
pub fn report_command(key: &RemoteKey, pid: u32) -> String {
    format!("tty-bind {} {pid}", key.selector())
}

async fn report(key: &RemoteKey) -> bool {
    let command = report_command(key, std::process::id());
    nav::client(&crate::config::commands_socket(), &command)
        .await
        .is_ok_and(|answer| !answer.starts_with("error:"))
}

async fn keep_reporting(key: RemoteKey, mut told: bool) {
    loop {
        tokio::time::sleep(if told { REPORT_AGAIN } else { REPORT_RETRY }).await;
        told = report(&key).await;
    }
}

// Whether mosh ran and ended well. ssh takes its place otherwise.
async fn over_mosh(key: &RemoteKey) -> bool {
    match crate::config::attach_mosh() {
        Ok(true) => {}
        Ok(false) => return false,
        Err(error) => {
            eprintln!("switchboard: {error}; using ssh");
            return false;
        }
    }
    let mut mosh = tokio::process::Command::new("mosh");
    match mosh.args(mosh_args(key)).status().await {
        Ok(status) if status.success() => return true,
        Ok(_) => eprintln!("switchboard: mosh failed; using ssh"),
        Err(error) => eprintln!("switchboard: mosh: {error}; using ssh"),
    }
    false
}

async fn attach_remote(selector: &str) -> io::Result<()> {
    let key = RemoteKey::from_selector(selector)
        .ok_or_else(|| io::Error::other("attach: malformed selector"))?;
    // The daemon hears of the tty before the WezTerm integration names the pane, so the pane counts.
    let told = tokio::time::timeout(FIRST_REPORT, report(&key))
        .await
        .unwrap_or(false);
    let reports = tokio::spawn(keep_reporting(key.clone(), told));
    if let Some(bytes) = announce::user_var(&bind_value(&key)) {
        let mut out = io::stdout();
        let _ = out.write_all(&bytes);
        let _ = out.flush();
    }
    if over_mosh(&key).await {
        reports.abort();
        return Ok(());
    }
    let status = tokio::process::Command::new("ssh")
        .args(ssh_args(&key))
        .status()
        .await;
    reports.abort();
    let status = status?;
    if status.success() {
        return Ok(());
    }
    eprint!(
        "switchboard: could not attach to {}; press Enter to close",
        key.host
    );
    let _ = io::stderr().flush();
    let _ = io::stdin().read_line(&mut String::new());
    Err(io::Error::other(format!("attach to {} failed", key.host)))
}

pub async fn cli(target: &str) -> io::Result<()> {
    match target.starts_with("host:") {
        true => attach_remote(target).await,
        false => attach_here(target),
    }
}

pub async fn spawn(terminal: Vec<String>, key: RemoteKey) -> io::Result<u128> {
    spawn_with_grace(terminal, key, SPAWN_GRACE).await
}

pub async fn spawn_with_grace(
    terminal: Vec<String>,
    key: RemoteKey,
    grace: Duration,
) -> io::Result<u128> {
    let exe = std::env::current_exe()?;
    let (program, args) = spawn_args(&terminal, &exe, &key)
        .ok_or_else(|| io::Error::other("terminal command is empty"))?;
    start(&program, &args, grace).await
}

pub async fn open(
    mut terminal: Vec<String>,
    command: Vec<String>,
    grace: Duration,
) -> io::Result<u128> {
    terminal.extend(command);
    let Some((program, args)) = terminal.split_first() else {
        return Err(io::Error::other("terminal command is empty"));
    };
    start(program, args, grace).await
}

// A terminal still running after `grace` counts as started.
async fn start(program: &str, args: &[String], grace: Duration) -> io::Result<u128> {
    let mut child = crate::sys::spawn_detached(
        tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )
    .map_err(|e| io::Error::other(format!("{program}: {e}")))?;
    match tokio::time::timeout(grace, child.wait()).await {
        Ok(Ok(status)) if !status.success() => {
            Err(io::Error::other(format!("{program} exited with {status}")))
        }
        Ok(result) => result.map(|_| 0),
        Err(_) => {
            tokio::spawn(async move { child.wait().await });
            Ok(0)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Unbound {
    Reattach,
    Refuse(&'static str),
}

pub fn unbound(row: Option<&crate::federation::RemoteRow>) -> Unbound {
    match row {
        None => Unbound::Refuse("unknown remote session"),
        Some(row) if row.stale => Unbound::Refuse("remote host is unreachable"),
        Some(row) if row.json["reattach"] == true => Unbound::Reattach,
        Some(_) => Unbound::Refuse("remote session is not bound to a local pane"),
    }
}
