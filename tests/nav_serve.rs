// These tests drive a fake Hyprland compositor, and Hyprland exists only on Linux.
#![cfg(target_os = "linux")]

mod common;

use std::{
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use switchboard::{
    federation::{self, Hosts, RemoteKey, RemoteRow, RemoteView, Spot, Viewer},
    harness::Harness,
    model::events::EventKind,
    model::live::{LiveView, Target},
    model::location::Location,
    model::views::{Link as Shows, OWN, View},
    nav,
    process::{ProcessKey, boot_id},
    remote::{self, Link, Msg},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
    sync::{mpsc, watch},
};

// Every test here replaces PATH and the runtime directory, so they run one at a time.
static LOCK: Mutex<()> = Mutex::new(());

// The daemon keeps the last good wezterm pane list per GUI pid for 10 s in a process-wide
// table. One GUI pid per test keeps a refresh that fails under load from serving the
// previous test's panes.
static NEXT_GUI: AtomicU32 = AtomicU32::new(4242);

const VARS: [&str; 8] = [
    "PATH",
    "XDG_RUNTIME_DIR",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "SWAYSOCK",
    "I3SOCK",
    "NIRI_SOCKET",
    "DISPLAY",
    "SWITCHBOARD_CONFIG",
];

const PTY_CHILD: &str = "import os, pty, fcntl, termios, time
_, slave = pty.openpty()
parent = os.getpid()
if os.fork() == 0:
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    print(os.getpid(), os.ttyname(slave), flush=True)
    while os.getppid() == parent:
        time.sleep(0.2)
    os._exit(0)
time.sleep(120)
";

struct Session {
    gui: u32,
    dir: PathBuf,
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    children: Vec<Child>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

struct Agent {
    gui: u32,
    key: ProcessKey,
    tty: i32,
    tty_name: String,
}

impl Session {
    fn new(name: &str) -> Session {
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = common::scratch(format!(
            "switchboard-navserve-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("hypr/sig")).unwrap();
        let saved = VARS.iter().map(|v| (*v, std::env::var_os(v))).collect();
        // Safe: LOCK serializes every test in this binary.
        unsafe {
            for var in VARS {
                std::env::remove_var(var);
            }
            std::env::set_var("PATH", &dir);
            std::env::set_var("XDG_RUNTIME_DIR", &dir);
            std::env::set_var("HYPRLAND_INSTANCE_SIGNATURE", "sig");
        }
        Session {
            gui: NEXT_GUI.fetch_add(1, Ordering::Relaxed),
            dir,
            saved,
            children: Vec::new(),
            _guard: guard,
        }
    }

    fn agent(&mut self) -> Agent {
        let mut child = Command::new("/usr/bin/python3")
            .args(["-c", PTY_CHILD])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        self.children.push(child);
        let (pid, tty_name) = line.trim().split_once(' ').unwrap();
        let pid: i32 = pid.parse().unwrap();
        let stat = switchboard::sys::stat(pid).unwrap().unwrap();
        Agent {
            gui: self.gui,
            key: ProcessKey {
                pid,
                starttime: stat.starttime,
                boot: boot_id(),
            },
            tty: stat.tty,
            tty_name: tty_name.into(),
        }
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\nPATH=/usr/bin:/bin\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn log(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(name))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Safe: LOCK is still held until this struct finishes dropping.
        unsafe {
            for (var, value) in &self.saved {
                match value {
                    Some(v) => std::env::set_var(var, v),
                    None => std::env::remove_var(var),
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn target(agent: &Agent) -> Target {
    Target {
        key: agent.key.into(),
        location: Some(Location::Tty(agent.tty)),
        title: String::new(),
        project: String::new(),
        session: None,
        observed_at: 0,
        status: switchboard::model::status::Status::Idle,
        suspended: false,
        status_since: 0,
        harness: Harness::Claude,
        cwd: None,
        children: 0,
        children_seen: 0,
        place: None,
        provider: None,
        model: None,
        subagents: Vec::new(),
        waiting_on: Vec::new(),
        services: Vec::new(),
        parent: None,
    }
}

fn view_showing(terminal: &Agent, link: Shows) -> View {
    View {
        terminal: terminal.key,
        location: Location::Tty(terminal.tty),
        link,
        evidence: OWN,
    }
}

// A session in a process of its own, with no tty.
fn background(pid: i32) -> Target {
    let agent = Agent {
        gui: 0,
        key: ProcessKey {
            pid,
            starttime: 1,
            boot: 1,
        },
        tty: 0,
        tty_name: String::new(),
    };
    Target {
        location: None,
        ..target(&agent)
    }
}

fn live(mut targets: Vec<Target>, views: Vec<View>) -> LiveView {
    for target in &mut targets {
        target.location = views
            .iter()
            .find(|view| view.shows(target.key))
            .map(|view| view.location);
    }
    LiveView {
        targets,
        views,
        ..Default::default()
    }
}

// One wezterm GUI (pid `Session::gui`) with one single-pane window per agent. Pane ids start at 10.
fn desktop(session: &Session, agents: &[&Agent], activate_seconds: &str) {
    let panes: Vec<_> = agents
        .iter()
        .enumerate()
        .map(|(i, a)| {
            serde_json::json!({"tty_name": a.tty_name, "pane_id": 10 + i, "window_id": i, "is_active": true})
        })
        .collect();
    let log = session.dir.join("activate.log");
    session.script(
        "wezterm",
        &format!(
            "case \"$*\" in\n*list-clients*) echo '[]';;\n*activate-pane*) echo \"$*\" >> {}; sleep {activate_seconds};;\n*list*) cat <<'EOF'\n{}\nEOF\n;;\nesac",
            log.display(),
            serde_json::Value::Array(panes)
        ),
    );
}

fn clients(agents: &[&Agent]) -> String {
    clients_focusing(agents, None)
}

fn clients_focusing(agents: &[&Agent], focused: Option<usize>) -> String {
    let clients: Vec<_> = (0..agents.len())
        .map(|i| {
            serde_json::json!({
                "address": format!("0x{}", i + 1), "pid": agents[i].gui, "mapped": true,
                "class": "org.wezfurlong.wezterm", "title": format!("t [sbw:{}:{i}]", agents[i].gui),
                "workspace": {"id": 1}, "at": [0, 0], "focusHistoryID": if focused == Some(i) { 0 } else { 5 },
            })
        })
        .collect();
    serde_json::Value::Array(clients).to_string()
}

struct Compositor {
    events: mpsc::UnboundedSender<String>,
    clients: Arc<Mutex<String>>,
}

impl Compositor {
    fn set_clients(&self, clients: String) {
        *self.clients.lock().unwrap() = clients;
    }

    fn activate(&self, window: usize) {
        self.events
            .send(format!("activewindowv2>>{}\n", window + 1))
            .unwrap();
    }
}

fn compositor(rt: &tokio::runtime::Runtime, session: &Session, clients: String) -> Compositor {
    let dir = session.dir.join("hypr/sig");
    std::fs::write(
        dir.join("hyprland.lock"),
        format!("{}\nwayland-1\n", std::process::id()),
    )
    .unwrap();
    let (requests, events) = {
        let _enter = rt.enter();
        (
            UnixListener::bind(dir.join(".socket.sock")).unwrap(),
            UnixListener::bind(dir.join(".socket2.sock")).unwrap(),
        )
    };
    let focus_log = session.dir.join("focus.log");
    let clients = Arc::new(Mutex::new(clients));
    let served = clients.clone();
    rt.spawn(async move {
        loop {
            let Ok((mut stream, _)) = requests.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let Ok(n) = stream.read(&mut buf).await else {
                continue;
            };
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            if request == "j/clients" {
                let body = served.lock().unwrap().clone();
                let _ = stream.write_all(body.as_bytes()).await;
                continue;
            }
            if let Some(address) = request.split("address:").nth(1) {
                let address = address.trim_end_matches(['"', ' ', '}', ')']);
                let line = format!("{address}\n");
                let mut log = std::fs::read_to_string(&focus_log).unwrap_or_default();
                log.push_str(&line);
                std::fs::write(&focus_log, log).unwrap();
            }
            let _ = stream.write_all(b"ok").await;
        }
    });
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    rt.spawn(async move {
        let Ok((mut stream, _)) = events.accept().await else {
            return;
        };
        while let Some(line) = rx.recv().await {
            let _ = stream.write_all(line.as_bytes()).await;
        }
    });
    Compositor {
        events: tx,
        clients,
    }
}

struct Daemon {
    socket: PathBuf,
    focused: watch::Receiver<Option<switchboard::model::agents::AgentKey>>,
    told: mpsc::Receiver<switchboard::Event>,
    _events: mpsc::Sender<switchboard::Event>,
    views: watch::Sender<Arc<LiveView>>,
}

fn daemon(rt: &tokio::runtime::Runtime, session: &Session, agents: &[&Agent]) -> Daemon {
    let link = {
        let _enter = rt.enter();
        remote::start(Vec::new()).0
    };
    daemon_with_link(rt, session, agents, link)
}

fn daemon_with_link(
    rt: &tokio::runtime::Runtime,
    session: &Session,
    agents: &[&Agent],
    link: Link,
) -> Daemon {
    let view = live(
        agents.iter().map(|a| target(a)).collect(),
        agents
            .iter()
            .map(|a| view_showing(a, Shows::Agent(a.key.into())))
            .collect(),
    );
    daemon_with_view(rt, session, view, link)
}

fn daemon_with_view(
    rt: &tokio::runtime::Runtime,
    session: &Session,
    view: LiveView,
    link: Link,
) -> Daemon {
    let socket = session.dir.join("nav.sock");
    let listener = {
        let _enter = rt.enter();
        switchboard::ipc::bind_commands(&socket).unwrap()
    };
    let (views, views_rx) = watch::channel(Arc::new(view));
    let (focused_tx, focused) = watch::channel(None);
    let (events, told) = mpsc::channel(64);
    let (queries, _unused_queries) = mpsc::channel(8);
    let (focus_edge, _edges) = watch::channel(switchboard::model::events::Focus::None);
    let (samples, _samples_rx) = watch::channel(Arc::new(nav::PaneSample::empty()));
    let publish = nav::Publish {
        focused: focused_tx,
        focus_edge,
        samples,
    };
    rt.spawn(nav::serve(
        listener,
        views_rx,
        publish,
        events.downgrade(),
        queries,
        link,
        Default::default(),
    ));
    Daemon {
        socket,
        focused,
        told,
        _events: events,
        views,
    }
}

async fn wait_for_routes(socket: &Path, count: u64) {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Ok(metrics) = nav::client(socket, "metrics").await
            && let Ok(metrics) = serde_json::from_str::<serde_json::Value>(&metrics)
            && metrics["route_count"].as_u64() == Some(count)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("routes never appeared");
}

fn focus_command(agent: &Agent) -> String {
    format!("focus {}:{}", agent.key.pid, agent.key.starttime)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn should_answer_unknown_command_when_a_raw_client_sends_bar() {
    let session = Session::new("bar");
    let rt = runtime();
    let daemon = daemon(&rt, &session, &[]);
    rt.block_on(async {
        let reply = nav::client(&daemon.socket, "bar").await.unwrap();
        assert_eq!(reply, "error: target unavailable or unknown command\n");
    });
    rt.shutdown_background();
}

#[test]
fn should_answer_no_desktop_session_when_a_focus_arrives_before_a_desktop_is_found() {
    let mut session = Session::new("nodesktop");
    let first = session.agent();
    // Safe: LOCK serializes every test in this binary.
    unsafe { std::env::remove_var("HYPRLAND_INSTANCE_SIGNATURE") };
    let rt = runtime();
    let daemon = daemon(&rt, &session, &[&first]);
    rt.block_on(async {
        let reply = nav::client(&daemon.socket, &focus_command(&first))
            .await
            .unwrap();
        assert_eq!(reply, "error: no desktop session yet\n");
    });
    rt.shutdown_background();
}

#[test]
fn should_confirm_focus_from_the_compositor_event_when_pane_activation_is_still_running() {
    let mut session = Session::new("event");
    let first = session.agent();
    desktop(&session, &[&first], "0.6");
    let rt = runtime();
    let compositor = compositor(&rt, &session, clients(&[&first]));
    let mut daemon = daemon(&rt, &session, &[&first]);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 1).await;
        let socket = daemon.socket.clone();
        let command = focus_command(&first);
        let reply = tokio::spawn(async move { nav::client(&socket, &command).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        compositor.activate(0);
        let confirmed =
            tokio::time::timeout(Duration::from_millis(300), daemon.focused.changed()).await;
        assert!(
            confirmed.is_ok(),
            "the event arm stayed blocked behind dispatch"
        );
        assert_eq!(*daemon.focused.borrow(), Some(first.key.into()));
        assert!(!reply.is_finished(), "dispatch should still be running");
        assert_eq!(reply.await.unwrap().unwrap(), "ok\n");
        let metrics = nav::client(&daemon.socket, "metrics").await.unwrap();
        let metrics: serde_json::Value = serde_json::from_str(&metrics).unwrap();
        assert_eq!(metrics["failures"], 0);
        assert_eq!(metrics["superseded"], 0);
        assert!(metrics["samples"][0]["verified_us"].is_u64());
    });
    rt.shutdown_background();
}

#[test]
fn should_keep_the_final_focus_on_the_last_command_when_commands_arrive_during_a_slow_dispatch() {
    let mut session = Session::new("burst");
    let first = session.agent();
    let second = session.agent();
    desktop(&session, &[&first, &second], "0.5");
    let rt = runtime();
    let _compositor = compositor(&rt, &session, clients(&[&first, &second]));
    let daemon = daemon(&rt, &session, &[&first, &second]);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 2).await;
        let mut replies = Vec::new();
        for agent in [&first, &second, &first] {
            let socket = daemon.socket.clone();
            let command = focus_command(agent);
            replies.push(tokio::spawn(
                async move { nav::client(&socket, &command).await },
            ));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let started = Instant::now();
        let metrics = nav::client(&daemon.socket, "metrics").await.unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "the loop should answer while dispatches are running"
        );
        let metrics: serde_json::Value = serde_json::from_str(&metrics).unwrap();
        assert_eq!(metrics["samples"].as_array().unwrap().len(), 0);
        for reply in replies {
            assert_eq!(reply.await.unwrap().unwrap(), "ok\n");
        }
        assert_eq!(*daemon.focused.borrow(), Some(first.key.into()));
        let metrics = nav::client(&daemon.socket, "metrics").await.unwrap();
        let metrics: serde_json::Value = serde_json::from_str(&metrics).unwrap();
        let pids: Vec<_> = metrics["samples"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["pid"].as_i64().unwrap())
            .collect();
        let expected = [first.key.pid, second.key.pid, first.key.pid].map(i64::from);
        assert_eq!(pids, expected);
        assert_eq!(metrics["max_queue"], 3);
    });
    let activations: Vec<_> = session
        .log("activate.log")
        .iter()
        .map(|l| l.rsplit(' ').next().unwrap().to_string())
        .collect();
    assert_eq!(activations, ["10", "11", "10"]);
    assert_eq!(session.log("focus.log"), ["0x1", "0x2", "0x1"]);
    rt.shutdown_background();
}

#[test]
fn should_keep_the_next_cursor_on_the_latest_target_when_compositor_events_land_mid_burst() {
    let mut session = Session::new("cursor");
    let first = session.agent();
    let second = session.agent();
    let third = session.agent();
    desktop(&session, &[&first, &second, &third], "0.5");
    let rt = runtime();
    let compositor = compositor(&rt, &session, clients(&[&first, &second, &third]));
    let mut daemon = daemon(&rt, &session, &[&first, &second, &third]);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 3).await;
        compositor.activate(0);
        tokio::time::timeout(Duration::from_secs(5), daemon.focused.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*daemon.focused.borrow(), Some(first.key.into()));
        let mut replies = Vec::new();
        for _ in 0..3 {
            let socket = daemon.socket.clone();
            replies.push(tokio::spawn(
                async move { nav::client(&socket, "next").await },
            ));
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        compositor.activate(1);
        for reply in replies {
            assert_eq!(reply.await.unwrap().unwrap(), "ok\n");
        }
        assert_eq!(nav::client(&daemon.socket, "next").await.unwrap(), "ok\n");
    });
    let activations: Vec<_> = session
        .log("activate.log")
        .iter()
        .map(|l| l.rsplit(' ').next().unwrap().to_string())
        .collect();
    assert_eq!(activations, ["11", "12", "10", "11"]);
    rt.shutdown_background();
}

#[test]
fn should_keep_the_next_cursor_on_the_latest_target_when_pane_state_lands_mid_burst() {
    let mut session = Session::new("panestate");
    let first = session.agent();
    let second = session.agent();
    let third = session.agent();
    desktop(&session, &[&first, &second, &third], "0.5");
    let rt = runtime();
    let compositor = compositor(&rt, &session, clients(&[&first, &second, &third]));
    let mut daemon = daemon(&rt, &session, &[&first, &second, &third]);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 3).await;
        compositor.activate(0);
        tokio::time::timeout(Duration::from_secs(5), daemon.focused.changed())
            .await
            .unwrap()
            .unwrap();
        let mut replies = Vec::new();
        for _ in 0..3 {
            let socket = daemon.socket.clone();
            replies.push(tokio::spawn(
                async move { nav::client(&socket, "next").await },
            ));
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        assert_eq!(
            nav::client(
                &daemon.socket,
                &format!("pane-state {} 1 11 true", first.gui)
            )
            .await
            .unwrap(),
            "ok\n"
        );
        for reply in replies {
            assert_eq!(reply.await.unwrap().unwrap(), "ok\n");
        }
        assert_eq!(nav::client(&daemon.socket, "next").await.unwrap(), "ok\n");
    });
    let activations: Vec<_> = session
        .log("activate.log")
        .iter()
        .map(|l| l.rsplit(' ').next().unwrap().to_string())
        .collect();
    assert_eq!(activations, ["11", "12", "10", "11"]);
    rt.shutdown_background();
}

#[test]
fn should_report_pane_focus_latency_in_metrics_when_pane_state_carries_seen_ms() {
    let mut session = Session::new("panelatency");
    let first = session.agent();
    desktop(&session, &[&first], "0");
    let rt = runtime();
    let _compositor = compositor(&rt, &session, clients(&[&first]));
    let daemon = daemon(&rt, &session, &[&first]);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 1).await;
        let first_pane = format!("pane-state {} 1 10 true", first.gui);
        assert_eq!(
            nav::client(&daemon.socket, &first_pane).await.unwrap(),
            "ok\n"
        );
        let seen_ms = switchboard::counters::unix_ms(std::time::SystemTime::now()) - 300;
        let command = format!("pane-state {} 1 11 true {seen_ms}", first.gui);
        assert_eq!(nav::client(&daemon.socket, &command).await.unwrap(), "ok\n");
        let metrics = nav::client(&daemon.socket, "metrics").await.unwrap();
        let metrics: serde_json::Value = serde_json::from_str(&metrics).unwrap();
        let pane = &metrics["focus_latency"]["pane"];
        assert!(pane["changes"].as_u64().unwrap() >= 1, "{pane}");
        assert!(pane["samples"].as_u64().unwrap() >= 1, "{pane}");
        assert!(pane["max_us"].as_u64().unwrap() >= 300_000, "{pane}");
        assert!(pane["last_at_ms"].as_u64().unwrap() >= seen_ms, "{pane}");
        assert!(metrics["focus_latency"]["window"]["changes"].is_u64());
    });
    rt.shutdown_background();
}

#[test]
fn should_keep_the_next_cursor_on_the_latest_target_when_a_map_refresh_lands_mid_burst() {
    let mut session = Session::new("refresh");
    let first = session.agent();
    let second = session.agent();
    let third = session.agent();
    let all = [&first, &second, &third];
    desktop(&session, &all, "0.6");
    let rt = runtime();
    let compositor = compositor(&rt, &session, clients_focusing(&all, Some(0)));
    let mut daemon = daemon(&rt, &session, &all);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 3).await;
        compositor.activate(0);
        tokio::time::timeout(Duration::from_secs(5), daemon.focused.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*daemon.focused.borrow(), Some(first.key.into()));
        let mut replies = Vec::new();
        for _ in 0..6 {
            let socket = daemon.socket.clone();
            replies.push(tokio::spawn(
                async move { nav::client(&socket, "next").await },
            ));
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        compositor.set_clients(clients_focusing(&all, Some(1)));
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(
            replies.iter().any(|r| !r.is_finished()),
            "the burst should still be running"
        );
        for reply in replies {
            assert_eq!(reply.await.unwrap().unwrap(), "ok\n");
        }
        assert_eq!(nav::client(&daemon.socket, "next").await.unwrap(), "ok\n");
    });
    let activations: Vec<_> = session
        .log("activate.log")
        .iter()
        .map(|l| l.rsplit(' ').next().unwrap().to_string())
        .collect();
    assert_eq!(activations, ["11", "12", "10", "11", "12", "10", "11"]);
    rt.shutdown_background();
}

#[test]
fn should_reply_in_command_order_when_an_instant_error_follows_a_slow_success() {
    let mut session = Session::new("order");
    let first = session.agent();
    let second = session.agent();
    let unrouted = session.agent();
    desktop(
        &session,
        &[&first, &second],
        "$(case \"$*\" in (*' 10') echo 0.5;; (*) echo 0;; esac)",
    );
    let rt = runtime();
    let compositor = compositor(&rt, &session, clients(&[&first, &second]));
    let daemon = daemon(&rt, &session, &[&first, &second, &unrouted]);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 2).await;
        let mut replies = Vec::new();
        for agent in [&first, &unrouted, &second, &unrouted] {
            let socket = daemon.socket.clone();
            let command = focus_command(agent);
            replies.push(tokio::spawn(async move {
                nav::client(&socket, &command).await.unwrap()
            }));
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        let mut finished = Vec::new();
        for reply in replies {
            finished.push(reply.await.unwrap());
        }
        assert_eq!(finished[0], "ok\n");
        assert_eq!(finished[2], "ok\n");
        assert!(finished[1].starts_with("error:") && finished[3].starts_with("error:"));
        compositor.activate(1);
        let end = Instant::now() + Duration::from_secs(10);
        let metrics = loop {
            let metrics = nav::client(&daemon.socket, "metrics").await.unwrap();
            let metrics: serde_json::Value = serde_json::from_str(&metrics).unwrap();
            if metrics["samples"].as_array().unwrap().len() == 2 || Instant::now() > end {
                break metrics;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        let pids: Vec<_> = metrics["samples"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["pid"].as_i64().unwrap())
            .collect();
        assert_eq!(pids, [first.key.pid, second.key.pid].map(i64::from));
    });
    rt.shutdown_background();
}

#[test]
fn should_answer_other_commands_when_a_pane_bind_is_waiting_on_the_hub() {
    let mut session = Session::new("bind");
    let first = session.agent();
    desktop(&session, &[&first], "0");
    let rt = runtime();
    let _compositor = compositor(&rt, &session, clients(&[&first]));
    let (hub, mut inbox) = mpsc::channel(64);
    let (_view_tx, view) = watch::channel(Arc::new(Default::default()));
    rt.spawn(async move {
        while let Some(message) = inbox.recv().await {
            let Msg::Bind { reply, .. } = message else {
                continue;
            };
            tokio::time::sleep(Duration::from_secs(1)).await;
            let _ = reply.send(Ok(()));
        }
    });
    let daemon = daemon_with_link(&rt, &session, &[&first], Link { hub, view });
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 1).await;
        let socket = daemon.socket.clone();
        let command = format!("pane-bind box:x {} 0 10", first.gui);
        let bind = tokio::spawn(async move { nav::client(&socket, &command).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = Instant::now();
        let metrics = nav::client(&daemon.socket, "metrics").await.unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "the loop should answer while pane-bind waits"
        );
        assert!(serde_json::from_str::<serde_json::Value>(&metrics).is_ok());
        assert!(
            !bind.is_finished(),
            "pane-bind should still be waiting on the hub"
        );
        assert_eq!(bind.await.unwrap().unwrap(), "ok\n");
    });
    rt.shutdown_background();
}

fn background_daemon(rt: &tokio::runtime::Runtime, session: &Session, view: LiveView) -> Daemon {
    let link = {
        let _enter = rt.enter();
        remote::start(Vec::new()).0
    };
    daemon_with_view(rt, session, view, link)
}

#[test]
fn should_raise_the_terminal_when_the_session_runs_in_another_process() {
    let mut session = Session::new("background");
    let terminal = session.agent();
    desktop(&session, &[&terminal], "0");
    let rt = runtime();
    let _compositor = compositor(&rt, &session, clients(&[&terminal]));
    let fork = background(900);
    let view = live(
        vec![fork.clone()],
        vec![view_showing(&terminal, Shows::Agent(fork.key))],
    );
    let daemon = background_daemon(&rt, &session, view);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 1).await;
        let reply = nav::client(&daemon.socket, "focus 900:1").await.unwrap();
        assert_eq!(reply, "ok\n");
        assert_eq!(*daemon.focused.borrow(), Some(fork.key));
    });
    assert_eq!(session.log("focus.log"), ["0x1"]);
    rt.shutdown_background();
}

#[test]
fn should_refuse_to_raise_when_the_process_of_the_view_has_ended() {
    let mut session = Session::new("endedview");
    let terminal = session.agent();
    desktop(&session, &[&terminal], "0");
    let rt = runtime();
    let _compositor = compositor(&rt, &session, clients(&[&terminal]));
    let fork = background(900);
    let mut shown = view_showing(&terminal, Shows::Agent(fork.key));
    shown.terminal.starttime += 1;
    let daemon = background_daemon(&rt, &session, live(vec![fork], vec![shown]));
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 1).await;
        let reply = nav::client(&daemon.socket, "focus 900:1").await.unwrap();
        assert_eq!(reply, "error: process lifetime ended\n");
    });
    assert!(session.log("focus.log").is_empty());
    rt.shutdown_background();
}

#[test]
fn should_change_the_focused_session_when_the_link_of_the_focused_terminal_moves() {
    let mut session = Session::new("moved");
    let terminal = session.agent();
    desktop(&session, &[&terminal], "0");
    let rt = runtime();
    let compositor = compositor(&rt, &session, clients(&[&terminal]));
    let (main, fork) = (background(900), background(901));
    let showing = |key| {
        live(
            vec![main.clone(), fork.clone()],
            vec![view_showing(&terminal, Shows::Agent(key))],
        )
    };
    let mut daemon = background_daemon(&rt, &session, showing(main.key));
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 1).await;
        compositor.activate(0);
        let wait = Duration::from_secs(5);
        tokio::time::timeout(wait, daemon.focused.wait_for(|f| *f == Some(main.key)))
            .await
            .unwrap()
            .unwrap();
        daemon.views.send_replace(Arc::new(showing(fork.key)));
        tokio::time::timeout(wait, daemon.focused.wait_for(|f| *f == Some(fork.key)))
            .await
            .unwrap()
            .unwrap();
        let told = tokio::time::timeout(wait, async {
            while let Some(event) = daemon.told.recv().await {
                if let EventKind::ViewFocused(key) = event.kind {
                    return Some(key);
                }
            }
            None
        });
        assert_eq!(told.await.unwrap(), Some(terminal.key));
    });
    rt.shutdown_background();
}

#[test]
fn should_reach_every_session_with_next_when_two_share_a_terminal() {
    let mut session = Session::new("shared");
    let shared = session.agent();
    let other = session.agent();
    desktop(&session, &[&shared, &other], "0");
    let rt = runtime();
    let _compositor = compositor(&rt, &session, clients(&[&shared, &other]));
    let (stopped, running) = (background(900), background(901));
    let view = live(
        vec![stopped.clone(), running.clone(), target(&other)],
        vec![
            view_showing(&shared, Shows::Agent(stopped.key)),
            view_showing(&shared, Shows::Agent(running.key)),
            view_showing(&other, Shows::Agent(other.key.into())),
        ],
    );
    let daemon = background_daemon(&rt, &session, view);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 2).await;
        let mut command = "focus 900:1";
        for expected in [stopped.key, running.key, other.key.into()] {
            assert_eq!(nav::client(&daemon.socket, command).await.unwrap(), "ok\n");
            // A second request makes sure the loop has gone round since the focus.
            nav::client(&daemon.socket, "metrics").await.unwrap();
            assert_eq!(*daemon.focused.borrow(), Some(expected));
            command = "next";
        }
    });
    assert_eq!(session.log("focus.log"), ["0x1", "0x1", "0x2"]);
    rt.shutdown_background();
}

#[test]
fn should_pass_over_a_session_with_no_window_when_asking_for_attention_or_next() {
    let mut session = Session::new("unrouted");
    let first = session.agent();
    let hidden = session.agent();
    let last = session.agent();
    desktop(&session, &[&first, &last], "0");
    let rt = runtime();
    let _compositor = compositor(&rt, &session, clients(&[&first, &last]));
    let daemon = daemon(&rt, &session, &[&first, &hidden, &last]);
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 2).await;
        for command in [&focus_command(&first), "attention", "next", "next", "prev"] {
            let reply = nav::client(&daemon.socket, command).await.unwrap();
            assert_eq!(reply, "ok\n", "{command}");
        }
    });
    assert_eq!(
        session.log("focus.log"),
        ["0x1", "0x2", "0x1", "0x2", "0x1"]
    );
    rt.shutdown_background();
}

const REMOTE_BOOT: &str = "00000000000000000000000000000001";

// Stands in for foot: holds one pty and runs a command on it until the command ends.
const FOOT: &str = "import os, pty, signal, sys
signal.alarm(60)
pid, fd = pty.fork()
if pid == 0:
    os.execv(sys.argv[2], sys.argv[2:])
with open(sys.argv[1] + '.new', 'w') as out:
    out.write(str(os.getpid()))
os.rename(sys.argv[1] + '.new', sys.argv[1])
while True:
    try:
        if not os.read(fd, 4096): break
    except OSError: break
os.waitpid(pid, 0)
";

fn remote_key() -> RemoteKey {
    RemoteKey {
        host: "alpha".into(),
        boot: REMOTE_BOOT.into(),
        pid: 42,
        starttime: 100,
    }
}

// A hub that knows one remote session, which waits for permission inside tmux.
fn remote_link(rt: &tokio::runtime::Runtime) -> Link {
    let line = serde_json::json!({"v": 2, "version": 1, "hostname": "box", "publisher_pid": 9,
        "publisher_started": 50, "publisher_boot": REMOTE_BOOT, "forced": true,
        "targets": [{"pid": 42, "starttime": 100, "boot": REMOTE_BOOT, "status": 3, "reattach": true}]});
    let line = federation::parse_line(line.to_string().as_bytes()).unwrap();
    let (hub, inbox) = mpsc::channel(64);
    let (out, view) = watch::channel(Arc::default());
    hub.try_send(Msg::Line {
        host: "alpha".into(),
        line,
    })
    .unwrap();
    rt.spawn(remote::run(Hosts::new(&["alpha".into()]), true, inbox, out));
    Link { hub, view }
}

async fn wait_for_row(link: &Link, what: &str, ok: impl Fn(&RemoteRow) -> bool) -> RemoteRow {
    let mut view = link.view.clone();
    let found = view.wait_for(|view| view.rows.first().is_some_and(&ok));
    let view = tokio::time::timeout(Duration::from_secs(10), found).await;
    view.unwrap_or_else(|_| panic!("the row never was {what}"))
        .unwrap()
        .rows[0]
        .clone()
}

fn navigable(row: &RemoteRow) -> bool {
    row.json["navigable"] == true
}

fn foot_window(pid: u32) -> String {
    serde_json::json!([{
        "address": "0xf", "pid": pid, "mapped": true, "class": "foot", "title": "t",
        "workspace": {"id": 3}, "at": [0, 0], "focusHistoryID": 5,
    }])
    .to_string()
}

// Makes the daemon open `FOOT` as its terminal. The window runs the real `attach`, whose ssh
// runs until the file `ssh-done` exists. Each opened window adds a line to `opened.log`.
fn foot_terminal(session: &Session) {
    let dir = session.dir.display();
    std::fs::write(session.dir.join("foot.py"), FOOT).unwrap();
    session.script(
        "ssh",
        &format!("while [ ! -e {dir}/ssh-done ]; do sleep 0.05; done"),
    );
    // The daemon here is the test binary, so the real program takes the place of its path.
    session.script(
        "terminal",
        &format!(
            "echo \"$*\" >> {dir}/opened.log\nshift\nexport PATH={dir}:$PATH SWITCHBOARD_RUNTIME_DIR={dir}\nexec python3 {dir}/foot.py {dir}/foot.pid {} \"$@\"",
            env!("CARGO_BIN_EXE_switchboard")
        ),
    );
    std::os::unix::fs::symlink("nav.sock", session.dir.join("commands.sock")).unwrap();
    std::fs::write(
        session.dir.join("config"),
        format!("terminal {dir}/terminal\n"),
    )
    .unwrap();
    // Safe: LOCK serializes every test in this binary.
    unsafe { std::env::set_var("SWITCHBOARD_CONFIG", session.dir.join("config")) };
}

async fn opened_foot(session: &Session) -> u32 {
    let path = session.dir.join("foot.pid");
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Ok(pid) = std::fs::read_to_string(&path) {
            std::fs::remove_file(&path).unwrap();
            return pid.parse().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no terminal was opened");
}

#[test]
fn should_raise_the_same_window_when_a_remote_row_was_opened_in_foot() {
    let session = Session::new("foot-attach");
    foot_terminal(&session);
    let rt = runtime();
    let compositor = compositor(&rt, &session, "[]".into());
    let link = remote_link(&rt);
    let daemon = daemon_with_link(&rt, &session, &[], link.clone());
    let focus = format!("focus {}", remote_key().selector());
    rt.block_on(async {
        wait_for_row(&link, "known", |row| !navigable(row)).await;
        wait_for_routes(&daemon.socket, 0).await;
        let send = |command: &str| {
            let (socket, command) = (daemon.socket.clone(), command.to_owned());
            async move { nav::client(&socket, &command).await.unwrap() }
        };
        // A double click opens one window.
        let (first, second) = tokio::join!(send(&focus), send(&focus));
        assert_eq!((first.as_str(), second.as_str()), ("ok\n", "ok\n"));
        let foot = opened_foot(&session).await;
        compositor.set_clients(foot_window(foot));
        let row = wait_for_row(&link, "navigable", navigable).await;
        assert!(matches!(row.spot, Some(Spot::Viewer(_))), "{:?}", row.spot);
        assert_eq!(row.json["workspace"], 3);

        for command in [focus.as_str(), "next", "prev"] {
            assert_eq!(send(command).await, "ok\n", "{command}");
        }
        assert_eq!(session.log("focus.log"), ["0xf", "0xf", "0xf"]);
        assert_eq!(session.log("opened.log").len(), 1);

        // Attention passes over the row selected now, so first let go of it.
        compositor
            .events
            .send("activewindowv2>>0\n".into())
            .unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while send("attention").await != "ok\n" {
            assert!(Instant::now() < end, "attention never reached the row");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(session.log("focus.log").len(), 4);

        // Close the window: its process ends and the tty hangs up.
        assert!(
            Command::new("/bin/kill")
                .arg(foot.to_string())
                .status()
                .unwrap()
                .success()
        );
        compositor.set_clients("[]".into());
        wait_for_row(&link, "unbound", |row| {
            row.spot.is_none() && !navigable(row)
        })
        .await;
        assert_eq!(send(&focus).await, "ok\n");
        let again = opened_foot(&session).await;
        assert_eq!(session.log("opened.log").len(), 2);

        // The attach ends but the window stays listed.
        compositor.set_clients(foot_window(again));
        wait_for_row(&link, "navigable again", navigable).await;
        std::fs::write(session.dir.join("ssh-done"), "").unwrap();
        wait_for_row(&link, "unbound again", |row| row.spot.is_none()).await;
    });
    rt.shutdown_background();
}

#[test]
fn should_open_a_window_instead_of_raising_one_when_the_tty_went_to_another_terminal() {
    let mut session = Session::new("foot-reuse");
    let agent = session.agent();
    session.script(
        "terminal",
        &format!("echo \"$*\" >> {}/opened.log", session.dir.display()),
    );
    let config = format!("terminal {}/terminal\n", session.dir.display());
    std::fs::write(session.dir.join("config"), config).unwrap();
    // Safe: LOCK serializes every test in this binary.
    unsafe { std::env::set_var("SWITCHBOARD_CONFIG", session.dir.join("config")) };
    let rt = runtime();
    let _compositor = compositor(&rt, &session, foot_window(session.children[0].id()));
    let mut row = {
        let link = remote_link(&rt);
        rt.block_on(wait_for_row(&link, "known", |_| true))
    };
    let now = Viewer::of(agent.key.pid).unwrap();
    assert!(now.holds());
    // What the hub still says just after the tty was used again.
    let mut before = now;
    before.process.starttime -= 1;
    assert!(!before.holds());
    row.spot = Some(Spot::Viewer(before));
    let of = |row: &RemoteRow| {
        Arc::new(RemoteView {
            rows: vec![row.clone()],
            ..Default::default()
        })
    };
    let (view_tx, view) = watch::channel(of(&row));
    let hub = mpsc::channel(64).0;
    let daemon = daemon_with_link(&rt, &session, &[], Link { hub, view });
    let focus = format!("focus {}", remote_key().selector());
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 1).await;
        assert_eq!(nav::client(&daemon.socket, &focus).await.unwrap(), "ok\n");
        assert_eq!(session.log("opened.log").len(), 1);
        assert!(session.log("focus.log").is_empty());

        row.spot = Some(Spot::Viewer(now));
        view_tx.send_replace(of(&row));
        assert_eq!(nav::client(&daemon.socket, &focus).await.unwrap(), "ok\n");
        assert_eq!(session.log("opened.log").len(), 1);
        assert_eq!(session.log("focus.log"), ["0xf"]);
    });
    rt.shutdown_background();
}

#[test]
fn should_bind_through_the_wezterm_pane_and_unbind_when_the_viewer_in_it_ends() {
    let mut session = Session::new("wezterm-bind");
    let (shell, attached) = (session.agent(), session.agent());
    desktop(&session, &[&shell, &attached], "0");
    let rt = runtime();
    let _compositor = compositor(&rt, &session, clients(&[&shell, &attached]));
    let link = remote_link(&rt);
    let daemon = daemon_with_link(&rt, &session, &[], link.clone());
    let selector = remote_key().selector();
    let value = selector.strip_prefix("host:").unwrap();
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 2).await;
        let send = |command: String| {
            let socket = daemon.socket.clone();
            async move { nav::client(&socket, &command).await.unwrap() }
        };
        // What the integration alone does for a plain ssh.
        let gui = session.gui;
        assert_eq!(send(format!("pane-bind {value} {gui} 0 10")).await, "ok\n");
        let row = wait_for_row(&link, "navigable", navigable).await;
        assert_eq!(row.spot, Some(Spot::Pane((gui.into(), 0, 10))));
        assert_eq!(send(format!("focus {selector}")).await, "ok\n");

        // What `attach` does in the second pane: the tty first, then the integration.
        let bind = format!("tty-bind {selector} {}", attached.key.pid);
        assert_eq!(send(bind).await, "ok\n");
        assert_eq!(send(format!("focus {selector}")).await, "ok\n");
        assert_eq!(send(format!("pane-bind {value} {gui} 1 11")).await, "ok\n");
        assert_eq!(send(format!("focus {selector}")).await, "ok\n");
        let panes: Vec<_> = session
            .log("activate.log")
            .iter()
            .map(|line| line.rsplit(' ').next().unwrap().to_owned())
            .collect();
        assert_eq!(panes, ["10", "11", "11"]);

        let pid = attached.key.pid.to_string();
        assert!(
            Command::new("/bin/kill")
                .arg(pid)
                .status()
                .unwrap()
                .success()
        );
        wait_for_row(&link, "unbound", |row| row.spot.is_none()).await;
    });
    rt.shutdown_background();
}

#[test]
fn should_unbind_the_row_when_the_hub_is_told_to_hide_the_viewer() {
    let mut session = Session::new("hide");
    let agent = session.agent();
    let rt = runtime();
    let _compositor = compositor(&rt, &session, foot_window(session.children[0].id()));
    let link = remote_link(&rt);
    let daemon = daemon_with_link(&rt, &session, &[], link.clone());
    rt.block_on(async {
        wait_for_routes(&daemon.socket, 1).await;
        let viewer = Viewer::of(agent.key.pid).unwrap();
        for _ in 0..2 {
            link.show(remote_key(), viewer).await.unwrap();
            wait_for_row(&link, "navigable", navigable).await;
            link.hide(viewer.process).await;
            wait_for_row(&link, "hidden", |row| row.spot.is_none()).await;
        }
        let error = format!("tty-bind {} {}", remote_key().selector(), i32::MAX);
        let reply = nav::client(&daemon.socket, &error).await.unwrap();
        assert_eq!(reply, "error: process has no terminal\n");
    });
    rt.shutdown_background();
}
