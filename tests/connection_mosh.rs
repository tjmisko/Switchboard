//! A real mosh server and client on loopback, with tmux on a socket of its own.
#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};
use switchboard::{
    connection,
    federation::{Hosts, Seen, Spot, Viewer, parse_line},
    process::{ProcessKey, key_for_pid},
    remote::{self, Link, Msg},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead},
    sync::{mpsc, watch},
};

mod common;

const PTY: &str = "import fcntl,os,pty,struct,sys,termios\npid,fd=pty.fork()\nif pid==0:\n    fcntl.ioctl(0,termios.TIOCSWINSZ,struct.pack('HHHH',24,80,0,0))\n    os.execvp(sys.argv[1],sys.argv[1:])\nprint(pid,flush=True)\nwhile True:\n    try:\n        if not os.read(fd,4096): break\n    except OSError: break\nos.waitpid(pid,0)\n";

struct Running {
    socket: PathBuf,
    children: Vec<Child>,
}

impl Running {
    fn tmux(&self, args: &[&str]) -> String {
        let out = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .args(args)
            .env_remove("TMUX")
            .output()
            .unwrap();
        assert!(out.status.success(), "tmux {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn pane(&self, target: &str) -> ProcessKey {
        let pid = self.tmux(&["display", "-p", "-t", target, "#{pane_pid}"]);
        key_for_pid(pid.parse().unwrap()).unwrap()
    }

    // Starts a mosh server that attaches tmux, and its client in a new terminal.
    fn connect(&mut self) -> i32 {
        let server = Command::new("mosh-server")
            .args(["new", "-s", "-p", "61100:61199", "--", "tmux", "-S"])
            .arg(&self.socket)
            .args(["new-session", "-A", "-s", "agent"])
            .env("LC_ALL", "C.UTF-8")
            .env("TERM", "xterm-256color")
            .env("SSH_CONNECTION", "127.0.0.1 50022 127.0.0.1 22")
            .env_remove("TMUX")
            .output()
            .unwrap();
        let greeting = String::from_utf8(server.stdout).unwrap();
        let words: Vec<&str> = greeting
            .lines()
            .find_map(|l| l.strip_prefix("MOSH CONNECT "))
            .expect("mosh-server did not start")
            .split(' ')
            .collect();
        let mut client = Command::new("python3")
            .args([
                "-I",
                "-c",
                PTY,
                "mosh-client",
                "-# box -- tmux |",
                "127.0.0.1",
                words[0],
            ])
            .env("MOSH_KEY", words[1])
            .env("LC_ALL", "C.UTF-8")
            .env("TERM", "xterm-256color")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pid = String::new();
        BufReader::new(client.stdout.as_mut().unwrap())
            .read_line(&mut pid)
            .unwrap();
        self.children.push(client);
        pid.trim().parse().unwrap()
    }
}

impl Drop for Running {
    // The mosh servers end with tmux, and the clients with their terminals.
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .arg("kill-server")
            .output();
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn installed(program: &str, arg: &str) -> bool {
    Command::new(program).arg(arg).output().is_ok()
}

fn live(version: u64, agents: &[ProcessKey]) -> Value {
    let me = key_for_pid(std::process::id() as i32).unwrap();
    let boot = format!("{:032x}", me.boot);
    let targets: Vec<Value> = agents
        .iter()
        .map(|a| json!({"pid": a.pid, "starttime": a.starttime, "boot": boot, "title": "t", "project": "p", "status": 2}))
        .collect();
    json!({"v": 2, "version": version, "generated_at": 1, "omitted": 0, "publisher_pid": me.pid,
        "publisher_started": me.starttime, "publisher_boot": boot, "targets": targets})
}

// Hands the lines of `switchboard stream` to the hub, as the ssh reader does.
async fn relay(out: impl AsyncRead + Unpin, hub: mpsc::Sender<Msg>) {
    let mut lines = tokio::io::BufReader::new(out).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let message = Msg::Line {
            host: "alpha".into(),
            line: parse_line(line.as_bytes()).unwrap(),
        };
        if hub.send(message).await.is_err() {
            return;
        }
    }
}

// Waits until exactly the rows in `want` can be raised, each through that local process.
async fn until(link: &Link, what: &str, want: &[(i32, i32)]) {
    let mut view = link.view.clone();
    let found = view.wait_for(|view| {
        let shown: Vec<(i32, i32)> = view
            .rows
            .iter()
            .filter(|row| row.json["navigable"] == true)
            .filter_map(|row| match row.spot {
                Some(Spot::Viewer(viewer)) => Some((row.key.pid as i32, viewer.process.pid)),
                _ => None,
            })
            .collect();
        shown == want
    });
    let found = tokio::time::timeout(Duration::from_secs(20), found).await;
    assert!(found.is_ok(), "never saw that {what}");
}

#[tokio::test]
async fn should_follow_the_pane_on_screen_when_a_mosh_client_shows_tmux() {
    if !installed("tmux", "-V") || !installed("mosh-server", "--version") {
        eprintln!("skipping: tmux or mosh is not installed");
        return;
    }
    let dir = common::temp("connection-mosh");
    let mut running = Running {
        socket: dir.join("tmux"),
        children: Vec::new(),
    };
    running.tmux(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-s",
        "agent",
        "sleep 120",
    ]);
    running.tmux(&["new-window", "-d", "-t", "agent", "sleep 120"]);
    let (first, second) = (running.pane("agent:0"), running.pane("agent:1"));
    let view = live(1, &[first, second]);
    switchboard::config::atomic(&dir.join("live.json"), view.to_string().as_bytes()).unwrap();
    let mut stream = tokio::process::Command::new(env!("CARGO_BIN_EXE_switchboard"))
        .arg("stream")
        .env("SWITCHBOARD_RUNTIME_DIR", &dir)
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", &dir)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (hub, inbox) = mpsc::channel(64);
    let (out, view) = watch::channel(Arc::default());
    let link = Link { hub, view };
    tokio::spawn(remote::run(Hosts::new(&["alpha".into()]), true, inbox, out));
    tokio::spawn(relay(stream.stdout.take().unwrap(), link.hub.clone()));
    tokio::spawn(connection::track(link.clone()));

    let client = running.connect();
    let window = Viewer::of(client).unwrap().location;
    let screen = [(window, Seen::default())].into();
    link.hub.send(Msg::Screen(screen)).await.unwrap();
    until(
        &link,
        "the client shows the first agent",
        &[(first.pid, client)],
    )
    .await;
    running.tmux(&["select-window", "-t", "agent:1"]);
    until(&link, "it shows the second agent", &[(second.pid, client)]).await;
    running.tmux(&["split-window", "-t", "agent:1", "sleep 120"]);
    until(&link, "it shows a pane with no agent", &[]).await;
    running.tmux(&["select-pane", "-t", "agent:1.0"]);
    until(
        &link,
        "it shows the second agent again",
        &[(second.pid, client)],
    )
    .await;
    running.tmux(&["detach-client", "-s", "agent"]);
    until(&link, "the client left", &[]).await;
}
