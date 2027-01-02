//! Decides which background session each Claude terminal shows.

use crate::{
    claude::sessions,
    model::agents::AgentKey,
    model::events::{Event, EventKind},
    model::views::{Link, OWN, View},
    process::ProcessKey,
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

// How long after a terminal opens a session the session may take to become watched.
pub const WINDOW_MS: i64 = 300;
// An entry first read later than this says nothing about when it was written.
const LATE_MS: i64 = 1_000;
const FORGET_MS: i64 = 10_000;

const TOGETHER: &str = "it opened a session as that session came on screen";
const TAGGED: &str = "its title showed the tag written to the session";
const CLOSED: &str = "the session it showed left the screen";
const TIED: &str = "what it opened could be more than one session, and no title has settled it";
const UNSEEN: &str = "a session is on screen, and no title says where";
const LOST: &str = "the session file is missing or unreadable";

pub struct Worker {
    pub key: ProcessKey,
    pub watched: bool,
    pub name: Option<String>,
}

pub struct Opening {
    pub id: String,
    pub terminal: ProcessKey,
    pub at: i64,
}

#[derive(Default)]
pub struct Reading {
    pub workers: Vec<Worker>,
    pub openings: Vec<Opening>,
    // Terminals whose process still runs its own session.
    pub unparked: HashSet<ProcessKey>,
}

fn json_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .take(4096)
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry
                .file_name()
                .to_str()?
                .strip_suffix(".json")?
                .to_owned();
            Some((name, path))
        })
        .collect()
}

fn session(name: &str, path: &Path, boot: u128) -> Option<(ProcessKey, Value)> {
    let pid: i32 = name.parse().ok()?;
    let record = sessions::object(path)?;
    let key = sessions::owner(&record, boot).filter(|key| key.pid == pid)?;
    Some((key, record))
}

fn worker(key: ProcessKey, record: &Value) -> Option<Worker> {
    if !sessions::in_use(record) {
        return None;
    }
    let watched = match &record["unwatched"] {
        Value::Null => true,
        flag => !flag.as_bool()?,
    };
    Some(Worker {
        key,
        watched,
        name: record["name"].as_str().map(str::to_owned),
    })
}

pub fn read(
    sessions: &Path,
    journal: &Path,
    boot: u128,
    alive: impl Fn(ProcessKey) -> bool,
) -> Reading {
    crate::counters::add(&crate::counters::LINK_READS, 1);
    let (background, own): (Vec<_>, Vec<_>) = json_files(sessions)
        .into_iter()
        .filter_map(|(name, path)| session(&name, &path, boot))
        .filter(|(key, _)| alive(*key))
        .partition(|(_, record)| sessions::background(record));
    let workers = background
        .iter()
        .filter_map(|(key, record)| worker(*key, record))
        .collect();
    let unparked = own
        .iter()
        .filter(|(_, record)| !sessions::parked(record))
        .map(|(key, _)| *key)
        .collect();
    let openings = json_files(journal)
        .into_iter()
        .filter_map(|(id, path)| {
            let record = sessions::object(&path)?;
            Some(Opening {
                id,
                terminal: sessions::owner(&record, boot)?,
                at: record["startedAtEpochMs"].as_i64()?,
            })
        })
        .collect();
    Reading {
        workers,
        openings,
        unparked,
    }
}

struct Session {
    read_at: i64,
    watched: bool,
    watched_at: Option<i64>,
    // First read without the flag, which a new worker lacks for a moment either way.
    unproven: bool,
    tagged: bool,
}

impl Session {
    fn unsettled(&self, at: i64) -> bool {
        self.unproven && self.watched && self.watched_within(at - WINDOW_MS + 1, at)
    }

    fn watched_within(&self, from: i64, to: i64) -> bool {
        self.watched_at.is_some_and(|at| (from..=to).contains(&at))
    }
}

struct Shown {
    link: Link,
    evidence: &'static str,
    at: i64,
}

#[derive(Default)]
pub struct Links {
    started: bool,
    sessions: HashMap<ProcessKey, Session>,
    openings: HashSet<String>,
    pending: Vec<(ProcessKey, i64)>,
    decided: Vec<(ProcessKey, i64)>,
    shown: HashMap<ProcessKey, Shown>,
    viewers: HashSet<ProcessKey>,
    wanted: HashSet<ProcessKey>,
    round: Option<(i64, Vec<ProcessKey>)>,
}

impl Links {
    pub fn observe(&mut self, reading: &Reading, views: &[View], at: i64) -> Vec<Event> {
        self.track(&reading.workers, at);
        self.open(&reading.openings, at);
        self.follow(views, at);
        self.decide(at);
        self.explain(at);
        let mut events = self.go_home(&reading.unparked, views, at);
        events.extend(self.events(views, at));
        events
    }

    pub fn unread(&self, journal: &Path) -> bool {
        json_files(journal)
            .iter()
            .any(|(id, _)| !self.openings.contains(id))
    }

    // Whether this terminal may show a session other than its own.
    pub fn follows(&self, terminal: ProcessKey) -> bool {
        self.viewers.contains(&terminal) || self.shown.contains_key(&terminal)
    }

    // Whether something read so far needs another look within the window.
    pub fn settling(&self, at: i64) -> bool {
        !self.pending.is_empty()
            || self
                .sessions
                .values()
                .any(|s| s.read_at < at || s.watched_within(at - 2 * WINDOW_MS, at))
    }

    fn show(&mut self, terminal: ProcessKey, link: Link, evidence: &'static str, at: i64) {
        self.shown.insert(terminal, Shown { link, evidence, at });
    }

    fn end(&mut self, worker: ProcessKey, link: Link, evidence: &'static str, at: i64) {
        for shown in self.shown.values_mut() {
            if shown.link == Link::Agent(worker.into()) {
                *shown = Shown { link, evidence, at };
            }
        }
    }

    fn track(&mut self, workers: &[Worker], at: i64) {
        let mut closed = Vec::new();
        for worker in workers {
            let session = self.sessions.entry(worker.key).or_insert(Session {
                read_at: at,
                watched: worker.watched,
                watched_at: worker.watched.then_some(at),
                unproven: worker.watched,
                tagged: false,
            });
            session.read_at = at;
            if session.watched == worker.watched {
                continue;
            }
            if worker.watched {
                session.watched_at = Some(at);
                session.unproven = false;
            } else {
                if session.unsettled(at) {
                    session.watched_at = None;
                }
                closed.push(worker.key);
            }
            session.watched = worker.watched;
            session.tagged = false;
        }
        for worker in closed {
            self.end(worker, Link::Nothing, CLOSED, at);
        }
        let lost: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| at - s.read_at >= WINDOW_MS)
            .map(|(key, _)| *key)
            .collect();
        for worker in lost {
            self.sessions.remove(&worker);
            self.end(worker, Link::Unknown, LOST, at);
        }
    }

    fn open(&mut self, openings: &[Opening], at: i64) {
        for opening in openings {
            if !self.openings.insert(opening.id.clone()) || !self.started {
                continue;
            }
            let fresh = (0..=LATE_MS).contains(&(at - opening.at));
            let opened_at = if fresh { opening.at } else { at };
            self.pending.retain(|(t, _)| *t != opening.terminal);
            self.pending.push((opening.terminal, opened_at));
        }
        self.openings
            .retain(|id| openings.iter().any(|opening| opening.id == *id));
        self.started = true;
    }

    fn follow(&mut self, views: &[View], at: i64) {
        for view in views {
            if view.shows_itself() {
                if self.viewers.remove(&view.terminal) {
                    self.shown.remove(&view.terminal);
                }
                continue;
            }
            if self.viewers.insert(view.terminal) {
                for session in self.sessions.values_mut() {
                    session.tagged = false;
                }
            }
        }
        let open = |terminal: &ProcessKey| views.iter().any(|v| v.terminal == *terminal);
        self.viewers.retain(open);
        self.shown
            .retain(|terminal, shown| open(terminal) || at - shown.at < FORGET_MS);
    }

    fn decide(&mut self, at: i64) {
        let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|(_, opened)| {
                at >= opened + WINDOW_MS
                    && !self
                        .sessions
                        .values()
                        .any(|s| s.unsettled(at) && s.watched_within(*opened, opened + WINDOW_MS))
            });
        self.decided.retain(|(_, opened)| at - opened < 2 * LATE_MS);
        let near = |terminal: ProcessKey, opened: i64| {
            self.decided
                .iter()
                .chain(&due)
                .chain(&waiting)
                .any(|(other, when)| *other != terminal && (when - opened).abs() <= WINDOW_MS)
        };
        let outcomes: Vec<_> = due
            .iter()
            .map(|(terminal, opened)| {
                let came: Vec<_> = self
                    .sessions
                    .iter()
                    .filter(|(_, s)| s.watched_within(*opened, opened + WINDOW_MS))
                    .collect();
                let (link, evidence) = match came.as_slice() {
                    _ if near(*terminal, *opened) => (Link::Unknown, TIED),
                    [(key, session)] if session.watched => {
                        (Link::Agent(AgentKey::Process(**key)), TOGETHER)
                    }
                    [_] => (Link::Nothing, CLOSED),
                    _ => (Link::Unknown, TIED),
                };
                (*terminal, link, evidence)
            })
            .collect();
        for (terminal, link, evidence) in outcomes {
            self.show(terminal, link, evidence, at);
            if evidence == TIED {
                self.wanted.extend(
                    self.sessions
                        .iter()
                        .filter(|(_, s)| s.watched)
                        .map(|(key, _)| *key),
                );
            }
        }
        self.pending = waiting;
        self.decided.extend(due);
    }

    fn unexplained(&self, worker: ProcessKey) -> bool {
        self.sessions.get(&worker).is_some_and(|s| s.watched)
            && !self
                .shown
                .values()
                .any(|shown| shown.link == Link::Agent(worker.into()))
    }

    // A session on screen that no entry accounts for, as at start: only a tag can place it.
    fn explain(&mut self, at: i64) {
        let idle = self.viewers.iter().any(|terminal| {
            !matches!(
                self.shown.get(terminal),
                Some(Shown {
                    link: Link::Agent(_),
                    ..
                })
            )
        });
        if !idle || !self.pending.is_empty() {
            return;
        }
        let lone: Vec<_> = self
            .sessions
            .iter()
            .filter(|(key, s)| {
                !s.tagged
                    && s.watched_at.is_some_and(|since| at - since >= WINDOW_MS)
                    && self.unexplained(**key)
            })
            .map(|(key, _)| *key)
            .collect();
        self.wanted.extend(lone);
    }

    // A terminal that was never parked is back at its own session once it shows no other.
    fn go_home(&mut self, unparked: &HashSet<ProcessKey>, views: &[View], at: i64) -> Vec<Event> {
        let watched = self.sessions.values().any(|s| s.watched);
        let home: Vec<_> = self
            .shown
            .iter()
            .filter(|(terminal, _)| unparked.contains(terminal))
            .filter(|(terminal, _)| !self.pending.iter().any(|(t, _)| t == *terminal))
            .filter(|(_, shown)| match shown.link {
                Link::Agent(_) => false,
                Link::Nothing => true,
                Link::Unknown => !watched && at - shown.at >= FORGET_MS,
            })
            .map(|(terminal, _)| *terminal)
            .collect();
        for terminal in &home {
            self.shown.remove(terminal);
            self.viewers.remove(terminal);
        }
        home.into_iter()
            .filter(|terminal| {
                views
                    .iter()
                    .any(|v| v.terminal == *terminal && !v.shows_itself())
            })
            .map(|terminal| Event {
                at,
                kind: EventKind::ViewLinked {
                    terminal,
                    link: Link::Agent(terminal.into()),
                    evidence: OWN,
                },
            })
            .collect()
    }

    fn events(&self, views: &[View], at: i64) -> Vec<Event> {
        views
            .iter()
            .filter_map(|view| {
                let shown = self.shown.get(&view.terminal)?;
                if (shown.link, shown.evidence) == (view.link, view.evidence) {
                    return None;
                }
                Some(Event {
                    at,
                    kind: EventKind::ViewLinked {
                        terminal: view.terminal,
                        link: shown.link,
                        evidence: shown.evidence,
                    },
                })
            })
            .collect()
    }

    // The sessions to tag now. Nothing more is given out until `tagged` is called.
    pub fn take_tags(&mut self, at: i64) -> Vec<ProcessKey> {
        if self.round.is_some() {
            return Vec::new();
        }
        let workers: Vec<_> = std::mem::take(&mut self.wanted)
            .into_iter()
            .filter(|key| self.sessions.get(key).is_some_and(|s| s.watched))
            .collect();
        if workers.is_empty() {
            return workers;
        }
        for worker in &workers {
            if let Some(session) = self.sessions.get_mut(worker) {
                session.tagged = true;
            }
        }
        self.round = Some((at, workers.clone()));
        workers
    }

    pub fn tagged(&mut self, seen: &[(ProcessKey, ProcessKey)], at: i64) {
        let Some((asked, workers)) = self.round.take() else {
            return;
        };
        for (terminal, worker) in seen {
            let moved = self.pending.iter().any(|(t, _)| t == terminal)
                || self.shown.get(terminal).is_some_and(|s| s.at > asked);
            let current = self
                .sessions
                .get(worker)
                .is_some_and(|s| s.watched && s.watched_at.is_none_or(|since| since <= asked));
            let both = seen.iter().any(|(t, w)| t == terminal && w != worker);
            if !moved && current && !both {
                self.show(*terminal, Link::Agent((*worker).into()), TAGGED, at);
            }
        }
        if !workers.iter().any(|worker| self.unexplained(*worker)) {
            return;
        }
        for shown in self.shown.values_mut() {
            if shown.link == Link::Nothing && shown.at <= asked {
                (shown.link, shown.evidence) = (Link::Unknown, UNSEEN);
            }
        }
    }
}
