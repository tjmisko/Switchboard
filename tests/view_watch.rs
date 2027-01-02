#![cfg(unix)]
mod common;

use std::{
    process::{Child, Command},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use switchboard::{
    claude::watch::run,
    counters::LINK_READS,
    model::events::EventKind,
    model::live::LiveView,
    model::location::Location,
    model::views::{Link, View},
    process::{ProcessKey, key_for_pid},
};

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn record(key: ProcessKey, rest: &str) -> String {
    format!(
        r#"{{"pid":{},"procStart":"{}"{rest}}}"#,
        key.pid, key.starttime
    )
}

#[tokio::test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "a start time is not what Claude writes there"
)]
async fn should_report_a_link_when_claudes_files_change_on_disk() {
    let root = common::temp("view-watch");
    let (sessions, journal) = (root.join("sessions"), root.join("daemon/attach-journal"));
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::create_dir_all(&journal).unwrap();
    let mut env = common::env::lock();
    // SAFETY: nothing in this binary reads the environment outside std, and `env` holds the lock.
    unsafe { env.set("SWITCHBOARD_CLAUDE_SESSIONS", &sessions) };
    let worker = Running(Command::new("sleep").arg("30").spawn().unwrap());
    let worker = key_for_pid(worker.0.id() as i32).map(|key| (worker, key));
    let (_running, worker) = worker.unwrap();
    let terminal = key_for_pid(std::process::id() as i32).unwrap();
    let file = sessions.join(format!("{}.json", worker.pid));
    std::fs::write(&file, record(worker, r#","kind":"bg","unwatched":true"#)).unwrap();
    let view = View {
        terminal,
        location: Location::Tty(1),
        link: Link::Unknown,
        evidence: "test",
    };
    let (_live, views) = tokio::sync::watch::channel(Arc::new(LiveView {
        views: vec![view],
        ..Default::default()
    }));
    let (events, mut found) = tokio::sync::mpsc::channel(8);
    let task = tokio::spawn(run(views, events));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let now = chrono::Utc::now().timestamp_millis();
    let entry = record(terminal, &format!(r#","startedAtEpochMs":{now}"#));
    std::fs::write(journal.join("x.json"), entry).unwrap();
    std::fs::write(&file, record(worker, r#","kind":"bg""#)).unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), found.recv())
        .await
        .unwrap()
        .unwrap();
    task.abort();
    let EventKind::ViewLinked {
        terminal: seen,
        link,
        ..
    } = event.kind
    else {
        panic!("expected a link, got {event:?}");
    };
    assert_eq!((seen, link), (terminal, Link::Agent(worker.into())));
}

#[tokio::test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "a start time is not what Claude writes there"
)]
async fn should_read_no_files_until_the_first_background_session_when_there_is_none() {
    let root = common::temp("view-watch-idle");
    let (sessions, journal) = (root.join("sessions"), root.join("daemon/attach-journal"));
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::create_dir_all(&journal).unwrap();
    let mut env = common::env::lock();
    // SAFETY: nothing in this binary reads the environment outside std, and `env` holds the lock.
    unsafe { env.set("SWITCHBOARD_CLAUDE_SESSIONS", &sessions) };
    let terminal = key_for_pid(std::process::id() as i32).unwrap();
    let own = sessions.join(format!("{}.json", terminal.pid));
    std::fs::write(&own, record(terminal, r#","kind":"interactive""#)).unwrap();
    let view = View {
        terminal,
        location: Location::Tty(1),
        link: Link::Agent(terminal.into()),
        evidence: "test",
    };
    let live = |version| {
        Arc::new(LiveView {
            version,
            views: vec![view],
            ..Default::default()
        })
    };
    let (changes, views) = tokio::sync::watch::channel(live(0));
    let (events, mut found) = tokio::sync::mpsc::channel(8);
    let task = tokio::spawn(run(views, events));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = LINK_READS.load(Ordering::Relaxed);
    for version in 1..=10 {
        changes.send(live(version)).unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(LINK_READS.load(Ordering::Relaxed), before);

    let child = Running(Command::new("sleep").arg("30").spawn().unwrap());
    let worker = key_for_pid(child.0.id() as i32).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let entry = record(terminal, &format!(r#","startedAtEpochMs":{now}"#));
    std::fs::write(journal.join("x.json"), entry).unwrap();
    let file = sessions.join(format!("{}.json", worker.pid));
    std::fs::write(file, record(worker, r#","kind":"bg""#)).unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), found.recv())
        .await
        .unwrap()
        .unwrap();
    task.abort();
    let EventKind::ViewLinked { link, .. } = event.kind else {
        panic!("expected a link, got {event:?}");
    };
    assert_eq!(link, Link::Agent(worker.into()));
}
