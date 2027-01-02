//! Finds the terminals showing a session by writing a short-lived title to the session's tty.

use crate::{model::location::Location, process::ProcessKey, terminal::PaneHandle, wm::Wm};
use std::{collections::HashMap, path::PathBuf, time::Duration};
use tokio::{sync::mpsc, time::Instant};

const PREFIX: &str = "sb-tag-";
const MAX_TITLE: usize = 256;
const WAIT: Duration = Duration::from_millis(600);
const POLL: Duration = Duration::from_millis(100);
const SETTLE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneNow {
    pub location: Location,
    pub window: String,
    pub title: String,
    // Whether the title is the window's, and the window holds other panes too.
    pub shared: bool,
}

// What a tag needs from the desktop, so tests can stand in a fake.
pub trait Screen: Sync {
    fn write(&self, worker: ProcessKey, title: &str) -> impl Future<Output = bool> + Send;
    fn panes(&self) -> impl Future<Output = Vec<PaneNow>> + Send;
    fn changes(&self) -> impl Future<Output = Option<mpsc::Receiver<(String, String)>>> + Send;
}

pub struct Tagged {
    pub worker: ProcessKey,
    pub name: Option<String>,
}

fn nonce() -> std::io::Result<String> {
    let mut bytes = [0u8; 8];
    crate::sys::random_bytes(&mut bytes)?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{PREFIX}{hex}"))
}

// A title comes from a program, so none of it may reach a tty as a control sequence.
fn clean(title: &str) -> String {
    title
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE)
        .collect()
}

pub fn title_sequence(title: &str) -> Vec<u8> {
    format!("\x1b]2;{}\x07", clean(title)).into_bytes()
}

struct Round<'a> {
    terminals: &'a [(ProcessKey, Location)],
    tags: Vec<(ProcessKey, String)>,
    seen: Vec<(ProcessKey, ProcessKey)>,
    last: Option<Instant>,
}

impl Round<'_> {
    fn saw(&mut self, location: Location, title: &str) {
        let worker = self.tags.iter().find(|(_, tag)| title.contains(tag));
        let terminal = self.terminals.iter().find(|(_, at)| *at == location);
        let (Some((worker, _)), Some((terminal, _))) = (worker, terminal) else {
            return;
        };
        if !self.seen.contains(&(*terminal, *worker)) {
            self.seen.push((*terminal, *worker));
            self.last = Some(Instant::now());
        }
    }

    fn saw_panes(&mut self, panes: &[PaneNow]) {
        for pane in panes.iter().filter(|pane| !pane.shared) {
            self.saw(pane.location, &pane.title);
        }
    }

    fn complete(&self) -> bool {
        self.last.is_some_and(|last| last.elapsed() >= SETTLE)
            && self
                .tags
                .iter()
                .all(|(worker, _)| self.seen.iter().any(|(_, seen)| seen == worker))
    }
}

pub async fn round(
    screen: &impl Screen,
    workers: &[Tagged],
    terminals: &[(ProcessKey, Location)],
) -> Vec<(ProcessKey, ProcessKey)> {
    let mut changes = screen.changes().await;
    let before = screen.panes().await;
    let mut windows: HashMap<&str, Vec<Location>> = HashMap::new();
    for pane in &before {
        windows.entry(&pane.window).or_default().push(pane.location);
    }
    let mut round = Round {
        terminals,
        tags: Vec::new(),
        seen: Vec::new(),
        last: None,
    };
    for tagged in workers {
        let Ok(tag) = nonce() else {
            continue;
        };
        if screen.write(tagged.worker, &tag).await {
            round.tags.push((tagged.worker, tag));
        }
    }
    if round.tags.is_empty() {
        return Vec::new();
    }
    let until = Instant::now() + WAIT;
    while Instant::now() < until && !round.complete() {
        let change = async {
            match changes.as_mut() {
                Some(changes) => changes.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            change = change => match change {
                Some((window, title)) => {
                    if let Some([only]) = windows.get(window.as_str()).map(Vec::as_slice) {
                        round.saw(*only, &title);
                    }
                }
                None => changes = None,
            },
            () = tokio::time::sleep(POLL) => round.saw_panes(&screen.panes().await),
        }
    }
    restore(screen, workers, &before, &round).await;
    round.seen
}

async fn restore(screen: &impl Screen, workers: &[Tagged], before: &[PaneNow], round: &Round<'_>) {
    let now = screen.panes().await;
    for (worker, tag) in &round.tags {
        let showing: Vec<Location> = round
            .seen
            .iter()
            .filter(|(_, seen)| seen == worker)
            .filter_map(|(terminal, _)| {
                let (_, location) = round.terminals.iter().find(|(key, _)| key == terminal)?;
                Some(*location)
            })
            .collect();
        let still = now.iter().any(|pane| pane.title.contains(tag));
        // Claude has already written a newer title everywhere the tag was seen.
        if !showing.is_empty() && !still {
            continue;
        }
        let old = before
            .iter()
            .filter(|pane| !pane.title.contains(PREFIX))
            .find(|pane| showing.contains(&pane.location))
            .map(|pane| pane.title.as_str());
        let name = workers
            .iter()
            .find(|tagged| tagged.worker == *worker)
            .and_then(|tagged| tagged.name.as_deref());
        screen.write(*worker, old.or(name).unwrap_or("")).await;
    }
}

pub struct Desktop;

fn worker_tty(worker: ProcessKey) -> Option<PathBuf> {
    if crate::process::key_for_pid(worker.pid) != Some(worker) {
        return None;
    }
    crate::sys::stdin_path(worker.pid)
        .filter(|path| path.starts_with("/dev/pts"))
        .or_else(|| crate::sys::tty_path(crate::sys::stat(worker.pid).ok()??.tty))
}

impl Screen for Desktop {
    async fn write(&self, worker: ProcessKey, title: &str) -> bool {
        let bytes = title_sequence(title);
        tokio::task::spawn_blocking(move || {
            worker_tty(worker).is_some_and(|path| crate::announce::write_to(&path, &bytes).is_ok())
        })
        .await
        .unwrap_or(false)
    }

    async fn panes(&self) -> Vec<PaneNow> {
        let Ok(map) = crate::nav::refresh(Wm::detect()).await else {
            return Vec::new();
        };
        map.routes
            .iter()
            .map(|(location, route)| {
                let window = &route.window.address;
                let panes = map.routes.values().filter(|r| r.window.address == *window);
                PaneNow {
                    location: *location,
                    window: window.clone(),
                    title: route.pane().title.clone(),
                    shared: route.pane().handle == PaneHandle::Window && panes.count() > 1,
                }
            })
            .collect()
    }

    async fn changes(&self) -> Option<mpsc::Receiver<(String, String)>> {
        crate::wm::title_changes().await
    }
}
