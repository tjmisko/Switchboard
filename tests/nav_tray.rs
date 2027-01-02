#![cfg(target_os = "linux")]

mod common;

use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command as Spawn, Stdio},
    sync::Arc,
    time::Instant,
};
use switchboard::{
    Harness,
    model::agents::AgentKey,
    model::events::Focus,
    model::live::{Listing, LiveView, Target},
    model::location::Location,
    model::status::Status,
    nav::{
        Done, Map, Nav,
        commands::{Command, Verb},
        windowless::{self, Open},
    },
    process::{ProcessKey, key_for_pid},
    reattach::SPAWN_GRACE,
    remote,
    wm::Wm,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::timeout,
};

struct Worker(Child);

impl Worker {
    // A process whose PATH holds a stand-in for the harness's program.
    fn start(bin: &Path) -> Worker {
        Worker(
            Spawn::new("/bin/sleep")
                .arg("60")
                .env("PATH", bin)
                .stdin(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn key(&self) -> ProcessKey {
        key_for_pid(self.0.id() as i32).unwrap()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn target(key: ProcessKey) -> Target {
    Target {
        key: key.into(),
        location: None,
        title: String::new(),
        project: String::new(),
        session: Some("session-a".into()),
        observed_at: 0,
        status: Status::Permission,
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

fn view(key: ProcessKey, id: Option<&str>) -> LiveView {
    LiveView {
        targets: vec![target(key)],
        windowless: HashMap::from([(key.into(), 0)]),
        attach_ids: id
            .map(|id| (key.into(), id.to_owned()))
            .into_iter()
            .collect(),
        ..Default::default()
    }
}

struct Stage {
    nav: Nav,
    done: mpsc::UnboundedReceiver<Done>,
    _desktop: watch::Sender<Option<Wm>>,
}

impl Stage {
    fn new() -> Stage {
        let (link, _) = remote::start(Vec::new());
        let map = Arc::new(Map {
            sampled: Instant::now(),
            routes: HashMap::new(),
            focused: None,
            herdr: HashMap::new(),
        });
        let (desktop, desktop_rx) = watch::channel(Some(Wm::Hyprland));
        let (done_tx, done) = mpsc::unbounded_channel();
        let nav = Nav::new(
            watch::channel(None).0,
            watch::channel(map).0,
            desktop_rx,
            link,
            (done_tx, mpsc::unbounded_channel().0),
        );
        Stage {
            nav,
            done,
            _desktop: desktop,
        }
    }

    async fn focus(&mut self, selector: &str, view: &LiveView) -> String {
        let (reply, answer) = oneshot::channel();
        let command = Command::Navigate(Verb::Focus(selector.into()));
        self.nav.on_command(command, reply, Instant::now(), view);
        if self.nav.in_flight() > 0 {
            let done = self.done.recv().await.unwrap();
            self.nav.on_done(done, None);
        }
        answer.await.unwrap()
    }
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn short(key: ProcessKey) -> String {
    format!("{}:{}", key.pid, key.starttime)
}

// A terminal that writes one argument per line, and the config that names it.
fn terminal(dir: &Path) -> PathBuf {
    let log = dir.join("args");
    let program = dir.join("terminal");
    script(
        &program,
        &format!("printf '%s\\n' \"$@\" >> {}", log.display()),
    );
    std::fs::write(
        dir.join("config"),
        format!("terminal {} --new\n", program.display()),
    )
    .unwrap();
    log
}

#[tokio::test(flavor = "current_thread")]
async fn should_open_a_terminal_only_on_a_valid_attach_id_when_a_circle_is_clicked() {
    let dir = common::temp("nav-tray");
    let log = terminal(&dir);
    script(&dir.join("claude"), "exit 0");
    let mut env = common::env::lock();
    // SAFETY: this binary reads the environment only through std.
    unsafe { env.set("SWITCHBOARD_CONFIG", dir.join("config")) };
    let worker = Worker::start(&dir);
    let selector = short(worker.key());
    let mut stage = Stage::new();

    for bad in [None, Some("--help"), Some("a;b"), Some("$(id)"), Some("")] {
        let reply = stage.focus(&selector, &view(worker.key(), bad)).await;
        assert_eq!(reply, "error: session cannot be attached\n", "{bad:?}");
    }
    assert!(!log.exists());

    let reply = stage
        .focus(&selector, &view(worker.key(), Some("ab12")))
        .await;
    assert_eq!(reply, "ok\n");
    let program = dir.join("claude");
    // A double click opens one terminal.
    let again = stage
        .focus(&selector, &view(worker.key(), Some("ab12")))
        .await;
    assert_eq!(again, "ok\n");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        format!("--new\n{}\nattach\nab12\n", program.display())
    );
    assert_eq!(stage.nav.focus_target(), Focus::None);

    let gone = ProcessKey {
        starttime: worker.key().starttime + 1,
        ..worker.key()
    };
    let reply = stage.focus(&short(gone), &view(gone, Some("ab12"))).await;
    assert_eq!(reply, "error: session ended\n");
}

#[test]
fn should_find_nothing_to_open_when_a_row_has_no_window_for_another_reason() {
    let key = ProcessKey {
        pid: 5,
        starttime: 7,
        boot: 1,
    };
    let mut view = view(key, Some("ab12"));
    assert!(windowless::find(&view, "session-a", 2_000).is_some());
    assert!(windowless::find(&view, "5:8", 2_000).is_none());
    view.windowless.clear();
    assert!(windowless::find(&view, "5:7", 2_000).is_none());
}

#[tokio::test]
async fn should_raise_the_terminal_when_a_listing_is_clicked() {
    let key = ProcessKey {
        pid: 9,
        starttime: 7,
        boot: 1,
    };
    let listing = Listing {
        terminal: key,
        location: Location::Tty(9),
        place: None,
        since: 0,
    };
    let view = LiveView {
        listings: vec![listing],
        ..Default::default()
    };
    let selector = format!("boot:{:032x}:pid:9:start:7", 1);
    assert_eq!(
        windowless::find(&view, &selector, 0),
        Some(Open::Listing(listing))
    );
    let mut stage = Stage::new();
    // No pane is routed here, so the raise is tried and says so.
    assert_eq!(
        stage.focus(&selector, &view).await,
        "error: terminal/window route unavailable\n"
    );
    assert_eq!(stage.nav.selected(), None::<AgentKey>);
}

#[test]
fn should_open_nothing_when_a_session_lost_its_window_less_than_two_seconds_ago() {
    let key = ProcessKey {
        pid: 5,
        starttime: 7,
        boot: 1,
    };
    let view = view(key, Some("ab12"));
    assert!(windowless::find(&view, "5:7", 1_999).is_none());
    assert!(windowless::find(&view, "5:7", 2_000).is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn should_answer_the_next_command_when_a_terminal_is_still_opening() {
    let dir = common::temp("nav-tray-wait");
    script(&dir.join("claude"), "exit 0");
    script(&dir.join("terminal"), "exec /bin/sleep 5");
    let config = format!("terminal {}\n", dir.join("terminal").display());
    std::fs::write(dir.join("config"), config).unwrap();
    let mut env = common::env::lock();
    // SAFETY: this binary reads the environment only through std.
    unsafe { env.set("SWITCHBOARD_CONFIG", dir.join("config")) };
    let worker = Worker::start(&dir);
    let listed = ProcessKey {
        pid: 9,
        starttime: 7,
        boot: 1,
    };
    let mut view = view(worker.key(), Some("ab12"));
    view.listings.push(Listing {
        terminal: listed,
        location: Location::Tty(9),
        place: None,
        since: 0,
    });
    let mut stage = Stage::new();
    let started = Instant::now();
    let (reply, mut opening) = oneshot::channel();
    let circle = Command::Navigate(Verb::Focus(short(worker.key())));
    stage.nav.on_command(circle, reply, started, &view);

    let selector = short(listed);
    let reply = timeout(SPAWN_GRACE, stage.focus(&selector, &view))
        .await
        .unwrap();
    assert_eq!(reply, "error: terminal/window route unavailable\n");
    assert!(opening.try_recv().is_err());
}
