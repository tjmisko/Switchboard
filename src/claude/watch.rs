//! Follows Claude's session files and attach journal, and reports what each terminal shows.

use crate::{
    claude::{
        links::{self, Links},
        paths,
        tags::{self, Desktop, Tagged},
    },
    model::events::Event,
    model::live::LiveView,
    process,
};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};

const SETTLING: Duration = Duration::from_millis(50);
const QUIET: Duration = Duration::from_secs(2);
// With no directory watch, a terminal that shows other sessions is checked this often.
const UNWATCHED: Duration = Duration::from_millis(250);

#[cfg(target_os = "linux")]
#[derive(Default)]
struct Wake {
    dirs: Vec<PathBuf>,
    watch: Option<crate::sys::linux::DirWatch>,
}

#[cfg(target_os = "linux")]
impl Wake {
    fn new() -> Self {
        Self::default()
    }

    // Whether the watch is new, so changes before it may have gone unseen.
    fn arm(&mut self, dirs: &[PathBuf]) -> bool {
        let found: Vec<PathBuf> = dirs.iter().filter(|dir| dir.is_dir()).cloned().collect();
        if found == self.dirs {
            return false;
        }
        let paths: Vec<&Path> = found.iter().map(PathBuf::as_path).collect();
        self.watch = crate::sys::linux::watch_dirs(&paths, Vec::new()).ok();
        self.dirs = found;
        true
    }

    fn watching(&self) -> bool {
        self.watch.is_some()
    }

    async fn changed(&mut self) {
        let Some(watch) = &self.watch else {
            return std::future::pending().await;
        };
        if watch.changed().await.is_err() {
            *self = Self::new();
        }
    }
}

#[cfg(not(target_os = "linux"))]
struct Wake;

#[cfg(not(target_os = "linux"))]
impl Wake {
    fn new() -> Self {
        Self
    }

    fn arm(&mut self, _dirs: &[PathBuf]) -> bool {
        false
    }

    fn watching(&self) -> bool {
        false
    }

    async fn changed(&mut self) {
        std::future::pending().await
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn viewers(live: &LiveView) -> bool {
    live.views.iter().any(|view| !view.shows_itself())
}

pub async fn run(mut live: watch::Receiver<Arc<LiveView>>, events: mpsc::Sender<Event>) {
    let (sessions, journal) = (paths::sessions(), paths::attach_journal());
    let dirs = [sessions.clone(), journal.clone()];
    let mut wake = Wake::new();
    let mut links = Links::default();
    let (round_done, mut rounds) = mpsc::channel(1);
    let mut look = true;
    let mut background = false;
    loop {
        look |= wake.arm(&dirs);
        look |= background || viewers(&live.borrow());
        look |= !wake.watching() && links.unread(&journal);
        if !look {
            live.borrow_and_update();
            tokio::select! {
                () = tokio::time::sleep(QUIET) => {}
                () = wake.changed() => look = true,
                changed = live.changed() => if changed.is_err() { return },
            }
            continue;
        }
        let (sessions, journal) = (sessions.clone(), journal.clone());
        let Ok(mut reading) = tokio::task::spawn_blocking(move || {
            links::read(&sessions, &journal, process::boot_id(), |key| {
                process::key_for_pid(key.pid) == Some(key)
            })
        })
        .await
        else {
            return;
        };
        let at = now();
        let view = live.borrow_and_update().clone();
        reading
            .unparked
            .retain(|key| view.targets.iter().any(|t| t.key == (*key).into()));
        background = !reading.workers.is_empty();
        for event in links.observe(&reading, &view.views, at) {
            if events.send(event).await.is_err() {
                return;
            }
        }
        let asked = links.take_tags(at);
        if !asked.is_empty() {
            let workers: Vec<Tagged> = reading
                .workers
                .into_iter()
                .filter(|worker| asked.contains(&worker.key))
                .map(|worker| Tagged {
                    worker: worker.key,
                    name: worker.name,
                })
                .collect();
            let terminals: Vec<_> = view
                .views
                .iter()
                .filter(|view| links.follows(view.terminal))
                .map(|view| (view.terminal, view.location))
                .collect();
            let done = round_done.clone();
            tokio::spawn(async move {
                let seen = tags::round(&Desktop, &workers, &terminals).await;
                let _ = done.send(seen).await;
            });
        }
        let settling = links.settling(at);
        background |= settling;
        look = false;
        let pause = match (settling, viewers(&view) && !wake.watching()) {
            (true, _) => SETTLING,
            (false, true) => UNWATCHED,
            (false, false) => QUIET,
        };
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            () = wake.changed() => look = true,
            Some(seen) = rounds.recv() => {
                links.tagged(&seen, now());
                look = true;
            }
            changed = live.changed() => if changed.is_err() { return },
        }
    }
}
