#![cfg(target_os = "linux")]
mod common;

use std::{
    fs::File,
    io::Read,
    os::fd::AsRawFd,
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};
use switchboard::{
    claude::tags::{Desktop, Screen},
    model::events::EventKind,
    model::live::LiveView,
    process::{ProcessKey, key_for_pid, poll_processes},
    sys,
};
use tokio::sync::{mpsc, watch};

unsafe extern "C" {
    fn unlockpt(fd: i32) -> i32;
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pty() -> (File, String) {
    let master = File::options()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .unwrap();
    // SAFETY: the descriptor belongs to `master`, which is open.
    assert_eq!(unsafe { unlockpt(master.as_raw_fd()) }, 0);
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", master.as_raw_fd()));
    let index = switchboard::terminal::parse_tty_index(&info.unwrap()).unwrap();
    (master, format!("/dev/pts/{index}"))
}

// Runs a script that first opens the pty, which makes it the controlling terminal.
fn on_tty(name: &str, tty: &str, script: &str) -> (Running, ProcessKey) {
    let dir = common::temp(name);
    std::fs::write(dir.join("agents"), format!("exec 3<{tty}\n{script}\n")).unwrap();
    let mut command = Command::new("sh");
    command
        .arg0("claude")
        .arg("agents")
        .current_dir(dir)
        .stdin(Stdio::null());
    // SAFETY: setsid is async-signal-safe, and nothing else runs between fork and exec.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            Ok(())
        });
    }
    let child = Running(command.spawn().unwrap());
    let pid = child.0.id() as i32;
    common::within(Duration::from_secs(5), || {
        sys::stat(pid).ok().flatten().is_some_and(|s| s.tty != 0)
    });
    (child, key_for_pid(pid).unwrap())
}

#[tokio::test]
async fn should_write_no_tag_when_only_the_controlling_tty_is_a_terminal() {
    let (_master, tty) = pty();
    let (_child, key) = on_tty("tty-controlling", &tty, "sleep 30\n:");
    assert!(!Desktop.write(key, "tag").await);
}

#[tokio::test]
async fn should_write_the_tag_when_standard_input_is_the_sessions_own_pty() {
    let (mut master, tty) = pty();
    let (_child, key) = on_tty("tty-stdin", &tty, "exec <&3\nread line");
    common::within(Duration::from_secs(5), || {
        sys::stdin_path(key.pid).is_some_and(|path| path.starts_with("/dev/pts"))
    });
    assert!(Desktop.write(key, "tag").await);
    let mut bytes = [0; 64];
    let read = master.read(&mut bytes).unwrap();
    assert_eq!(&bytes[..read], b"\x1b]2;tag\x07");
}

#[tokio::test]
async fn should_replace_the_agent_with_a_view_when_an_older_version_journaled_a_session_list() {
    common::default_config();
    let (_master, tty) = pty();
    let (_child, key) = on_tty("tty-upgrade", &tty, "sleep 30\n:");
    let (events, mut found) = mpsc::channel(4096);
    let (_live, views) = watch::channel(Arc::new(LiveView::default()));
    let (_hints, hints) = mpsc::channel(1);
    let task = tokio::spawn(poll_processes(
        events,
        vec![(key, false)],
        views,
        &[],
        hints,
    ));
    let mut seen = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = found.recv().await {
            match event.kind {
                EventKind::ProcessDeath(dead) if dead == key => seen.push("death"),
                EventKind::ViewDetect(view) if view.terminal == key => seen.push("view"),
                _ => {}
            }
        }
    })
    .await;
    task.abort();
    assert_eq!(seen, ["death", "view"]);
}
