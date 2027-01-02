//! Claude transcript scanning.

use crate::{
    backfill::{self, BackfillRequest},
    claude::paths::project_dir,
    claude::sessions,
    claude::transcript::{
        agent_label, agent_transcripts, call_details, entries, interrupt, lines, task_events,
        tool_results, usage,
    },
    claude::workflows::worker_metadata,
    harness::Harness,
    model::agents::AgentKey,
    model::events::{Action, ChildKind, ChildObservation, Event, EventKind, Hook, ParentKind},
    model::live::Target,
    scan::Scanner,
    transcript::{Segmented, Writer, safe_id},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::SystemTime,
};

const RUN_STALL_MS: i64 = 30 * 60_000;
const RUN_HEARTBEAT_MS: i64 = 60_000;

#[derive(Default)]
pub struct State {
    cursors: HashMap<(AgentKey, PathBuf), u64>,
    sessions: HashMap<AgentKey, String>,
    titles: HashMap<AgentKey, String>,
    runs: HashMap<(AgentKey, String), Run>,
    workers: HashMap<(AgentKey, String, String), bool>,
    dead: HashMap<(AgentKey, String), (Option<SystemTime>, Option<SystemTime>)>,
    links: HashMap<AgentKey, (String, i64)>,
    segmented: HashMap<(AgentKey, PathBuf), Segmented>,
    task_calls: HashMap<AgentKey, HashMap<String, String>>,
}

pub(crate) struct Run {
    start: i64,
    last_activity: i64,
    label: String,
}

fn millis(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::symlink_metadata(path).ok()?.modified().ok()
}

fn workflow_label(scripts: &Path, run: &str) -> String {
    let suffix = format!("-{run}.js");
    let Ok(entries) = std::fs::read_dir(scripts) else {
        return "workflow".into();
    };
    entries
        .take(4096)
        .filter_map(Result::ok)
        .find_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?.strip_suffix(&suffix)?;
            let name: String = name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .take(128)
                .collect();
            (!name.is_empty()).then_some(name)
        })
        .unwrap_or_else(|| "workflow".into())
}

fn newest_agent_transcript(dir: &Path) -> Option<SystemTime> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .take(4096)
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name();
            name.to_str()
                .is_some_and(|n| n.starts_with("agent-") && n.ends_with(".jsonl"))
        })
        .filter_map(|e| modified(&e.path()))
        .max()
}

pub fn run_activity(real: i64, reported: Option<i64>, at: i64) -> i64 {
    let reported = reported.unwrap_or(real).max(real);
    let quiet = at - real;
    if quiet <= RUN_HEARTBEAT_MS || quiet > RUN_STALL_MS || at - reported < RUN_HEARTBEAT_MS {
        return reported;
    }
    at
}

fn ai_title(value: &Value, session: &str) -> Option<String> {
    if value["sessionId"].as_str() != Some(session) {
        return None;
    }
    let title: String = value["aiTitle"]
        .as_str()?
        .trim()
        .chars()
        .take(128)
        .collect();
    (!title.is_empty()).then_some(title)
}

fn session_name(dir: &Path, root: &Target) -> Option<String> {
    let record = sessions::record(dir, root.key.process()?)?;
    if let Some(session) = &root.session
        && record["sessionId"].as_str() != Some(session)
    {
        return None;
    }
    if record["nameSource"] == "derived" {
        return None;
    }
    let name: String = record["name"].as_str()?.trim().chars().take(128).collect();
    (!name.is_empty()).then_some(name)
}

fn session_link(dir: &Path, root: &Target) -> Option<(String, Option<i64>)> {
    let record = sessions::record(dir, root.key.process()?)?;
    if sessions::parked(&record) {
        return None;
    }
    let updated = record["updatedAt"].as_i64();
    Some((sessions::session(&record)?.to_owned(), updated))
}

impl Scanner {
    fn remember_title(&mut self, key: AgentKey, title: String) {
        if self.claude.titles.len() >= 1024 {
            self.claude.titles.clear();
        }
        self.claude.titles.insert(key, title);
    }

    fn read_new(
        &mut self,
        key: AgentKey,
        path: &Path,
        first: bool,
        tracked: &mut HashSet<(AgentKey, PathBuf)>,
    ) -> Vec<Value> {
        let id = (key, path.to_path_buf());
        tracked.insert(id.clone());
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Vec::new();
        };
        if !meta.is_file() {
            return Vec::new();
        }
        let from = match self.claude.cursors.get(&id) {
            Some(cursor) => *cursor,
            None if first => meta.len(),
            None => 0,
        };
        let mut values = Vec::new();
        let end = lines(path, from, |value| values.push(value));
        self.claude.cursors.insert(id, end);
        values
    }

    fn resegment(
        &mut self,
        path: &Path,
        fresh: Vec<crate::model::bursts::Entry>,
        fresh_details: Vec<(String, crate::transcript::CallDetail)>,
        writer: &Writer,
        at: i64,
    ) -> Vec<Event> {
        let id = (writer.key, path.to_path_buf());
        self.claude
            .segmented
            .entry(id)
            .or_default()
            .resegment(fresh, fresh_details, writer, at)
    }

    fn wants_full_backfill(&self, session: &str, transcript: &Path, session_dir: &Path) -> bool {
        let Some(markers) = &self.markers else {
            return true;
        };
        backfill::full_needed(
            backfill::read_marker(markers, session),
            modified(transcript).map(millis),
            modified(session_dir).map(millis),
        )
    }

    pub fn names(&self, dir: &Path, roots: &[Target], at: i64) -> Vec<Event> {
        let mut out = Vec::new();
        for root in roots.iter().filter(|r| r.harness == Harness::Claude) {
            let Some(name) =
                session_name(dir, root).or_else(|| self.claude.titles.get(&root.key).cloned())
            else {
                continue;
            };
            out.push(Event {
                at,
                kind: EventKind::Named {
                    key: root.key,
                    name,
                },
            });
        }
        out
    }

    pub fn attach_ids(&self, dir: &Path, roots: &[Target], at: i64) -> Vec<Event> {
        roots
            .iter()
            .filter(|root| root.harness == Harness::Claude)
            .filter_map(|root| {
                let record = sessions::record(dir, root.key.process()?)?;
                Some(Event {
                    at,
                    kind: EventKind::AttachId {
                        key: root.key,
                        id: sessions::attach_id(&record),
                    },
                })
            })
            .collect()
    }

    // A parked terminal only shows sessions; its own has moved to a worker.
    pub fn parked(&self, dir: &Path, shown: &[Target], hidden: &[Target], at: i64) -> Vec<Event> {
        let mut out = Vec::new();
        for (root, was_parked) in shown
            .iter()
            .map(|root| (root, false))
            .chain(hidden.iter().map(|root| (root, true)))
            .filter(|(root, _)| root.harness == Harness::Claude)
        {
            let Some(record) = root
                .key
                .process()
                .and_then(|key| sessions::record(dir, key))
            else {
                continue;
            };
            let parked = sessions::parked(&record);
            if parked == was_parked {
                continue;
            }
            if parked && let Some(session) = &root.session {
                out.push(Event {
                    at: record["updatedAt"].as_i64().map_or(at, |u| u.min(at)),
                    kind: EventKind::Hook(Hook {
                        key: Some(root.key),
                        session: session.clone(),
                        writer: String::new(),
                        correlation: None,
                        action: Action::SessionEnd,
                        user_input: false,
                        label: None,
                        tool: None,
                        hint: false,
                        model: None,
                        provider: None,
                        agent_type: None,
                    }),
                });
            }
            out.push(Event {
                at,
                kind: EventKind::AgentHidden {
                    key: root.key,
                    hidden: parked,
                },
            });
        }
        out
    }

    pub fn lineage(
        &self,
        dir: &Path,
        jobs: &Path,
        shown: &[Target],
        hidden: &[Target],
        at: i64,
    ) -> Vec<Event> {
        let records: Vec<_> = shown
            .iter()
            .chain(hidden)
            .filter(|root| root.harness == Harness::Claude)
            .filter_map(|root| sessions::record(dir, root.key.process()?))
            .collect();
        records
            .iter()
            .filter_map(|record| {
                let job = sessions::attach_id(record)?;
                let session = sessions::session(record)?;
                let left = records
                    .iter()
                    .filter(|other| sessions::parked_job(other) == Some(&job))
                    .filter_map(sessions::session)
                    .find(|parent| *parent != session);
                let (parent, kind) = match left {
                    Some(parent) => (parent.to_owned(), ParentKind::Continues),
                    None => (
                        sessions::forked_from(jobs, &job, session)?,
                        ParentKind::Forked,
                    ),
                };
                Some(Event {
                    at,
                    kind: EventKind::Descends {
                        session: session.to_owned(),
                        parent,
                        kind,
                    },
                })
            })
            .collect()
    }

    pub fn links(&mut self, dir: &Path, roots: &[Target], at: i64) -> Vec<Event> {
        self.claude
            .links
            .retain(|key, _| roots.iter().any(|r| r.key == *key));
        let mut out = Vec::new();
        for root in roots.iter().filter(|r| r.harness == Harness::Claude) {
            let Some((session, updated)) = session_link(dir, root) else {
                continue;
            };
            if root.session.as_ref() == Some(&session) {
                continue;
            }
            // The file's own write time, so a stale file loses to a newer hook binding.
            let at = updated.map_or(at, |u| u.min(at));
            if self.claude.links.get(&root.key) == Some(&(session.clone(), at)) {
                continue;
            }
            self.claude.links.insert(root.key, (session.clone(), at));
            out.push(Event {
                at,
                kind: EventKind::SessionStart {
                    key: root.key,
                    session,
                },
            });
        }
        out
    }

    pub fn workflows(&mut self, base: &Path, roots: &[Target], at: i64) -> Vec<Event> {
        let mut out = Vec::new();
        for root in roots.iter().filter(|r| r.harness == Harness::Claude) {
            let Some(session) = root.session.as_ref().filter(|id| safe_id(id)) else {
                continue;
            };
            let Some(project) = project_dir(base, root, session) else {
                continue;
            };
            let session_dir = project.join(session);
            let Ok(entries) = std::fs::read_dir(session_dir.join("subagents/workflows")) else {
                continue;
            };
            for entry in entries.take(512).filter_map(Result::ok) {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let name = entry.file_name();
                let Some(run) = name.to_str().filter(|n| n.starts_with("wf_") && safe_id(n)) else {
                    continue;
                };
                let run_dir = entry.path();
                let id = (root.key, run.to_owned());
                let snapshot = modified(&session_dir.join("workflows").join(format!("{run}.json")));
                let journal = modified(&run_dir.join("journal.jsonl"));
                let floor = journal.or_else(|| modified(&run_dir));
                if let Some(snapshot) = snapshot
                    && floor.is_none_or(|f| snapshot >= f)
                {
                    let Some(open) = self.claude.runs.remove(&id) else {
                        continue;
                    };
                    if let Some(key) = root.key.process() {
                        self.backfills.push(BackfillRequest {
                            harness: Harness::Claude,
                            key,
                            session: session.clone(),
                            dir: session_dir.clone(),
                            run: Some(run_dir.clone()),
                        });
                    }
                    out.push(Event {
                        at,
                        kind: EventKind::WorkflowObserved {
                            key: root.key,
                            run: crate::model::workflows::Run {
                                updated_at: at,
                                session: session.clone(),
                                id: run.into(),
                                label: open.label,
                                start: open.start,
                                last_activity: millis(snapshot),
                                end: Some(millis(snapshot)),
                                status: crate::claude::workflows::snapshot(&session_dir, run)
                                    .and_then(|v| v["status"].as_str().map(str::to_owned))
                                    .unwrap_or_else(|| "unknown".into()),
                            },
                        },
                    });
                    continue;
                }
                let run_dir_time = modified(&run_dir);
                if !self.claude.runs.contains_key(&id)
                    && self.claude.dead.get(&id) == Some(&(journal, run_dir_time))
                {
                    continue;
                }
                let newest = newest_agent_transcript(&run_dir);
                let Some(activity) = journal.into_iter().chain(newest).max().or(floor) else {
                    continue;
                };
                let real = millis(activity);
                let known = self.claude.runs.get(&id);
                let last_activity = run_activity(real, known.map(|r| r.last_activity), at);
                if known.is_some_and(|r| r.last_activity == last_activity) {
                    continue;
                }
                if known.is_none() && at - real > RUN_STALL_MS {
                    if self.claude.dead.len() >= 8192 {
                        self.claude.dead.clear();
                    }
                    self.claude.dead.insert(id, (journal, run_dir_time));
                    continue;
                }
                self.claude.dead.remove(&id);
                let label = match known {
                    Some(r) => r.label.clone(),
                    None => workflow_label(&session_dir.join("workflows/scripts"), run),
                };
                let start = known.map_or_else(
                    || millis(journal.or_else(|| modified(&run_dir)).unwrap_or(activity)),
                    |r| r.start,
                );
                if self.claude.runs.len() >= 8192 && known.is_none() {
                    self.claude.runs.clear();
                }
                self.claude.runs.insert(
                    id,
                    Run {
                        start,
                        last_activity,
                        label: label.clone(),
                    },
                );
                out.push(Event {
                    at,
                    kind: EventKind::WorkflowObserved {
                        key: root.key,
                        run: crate::model::workflows::Run {
                            updated_at: at,
                            session: session.clone(),
                            id: run.into(),
                            label,
                            start,
                            last_activity,
                            end: None,
                            status: "running".into(),
                        },
                    },
                });
            }
        }
        out
    }

    pub fn scan(&mut self, base: &Path, roots: &[Target], at: i64) -> Vec<Event> {
        let mut out = Vec::new();
        let mut tracked = HashSet::new();
        let mut seen = HashSet::new();
        let mut resolved = HashSet::new();
        for root in roots.iter().filter(|r| r.harness == Harness::Claude) {
            let Some(session) = root.session.as_ref().filter(|id| safe_id(id)) else {
                continue;
            };
            seen.insert(root.key);
            let Some(project) = project_dir(base, root, session) else {
                continue;
            };
            resolved.insert(root.key);
            let first = self.claude.sessions.get(&root.key) != Some(session);
            if first {
                self.claude.sessions.insert(root.key, session.clone());
            }
            let session_dir = project.join(session);
            let transcript = project.join(format!("{session}.jsonl"));
            if first {
                let mut latest = None;
                let end = lines(&transcript, 0, |value| {
                    if let Some(title) = ai_title(&value, session) {
                        latest = Some(title);
                    }
                });
                self.claude
                    .cursors
                    .insert((root.key, transcript.clone()), end);
                if let Some(title) = latest {
                    self.remember_title(root.key, title);
                }
            }
            let mut fresh = Vec::new();
            let mut fresh_details = Vec::new();
            let mut tasks = Vec::new();
            for value in self.read_new(root.key, &transcript, first, &mut tracked) {
                if let Some(title) = ai_title(&value, session) {
                    self.remember_title(root.key, title);
                    continue;
                }
                if let Some(event) = usage(&value, root.key, session, None, at) {
                    out.push(event);
                }
                out.extend(tool_results(&value, root.key, session, "", at));
                out.extend(interrupt(&value, root.key, session, at));
                tasks.extend(task_events(
                    &value,
                    root.key,
                    session,
                    at,
                    self.claude.task_calls.entry(root.key).or_default(),
                ));
                fresh.extend(entries(&value));
                fresh_details.extend(call_details(&value));
            }
            let writer = Writer {
                key: root.key,
                session,
                id: "",
                label: None,
            };
            out.extend(self.resegment(&transcript, fresh, fresh_details, &writer, at));
            let subagents = session_dir.join("subagents");
            for (id, data) in agent_transcripts(&subagents) {
                let values = self.read_new(root.key, &data, first, &mut tracked);
                let fresh: Vec<_> = values.iter().flat_map(entries).collect();
                let fresh_details: Vec<_> = values.iter().flat_map(call_details).collect();
                let label = agent_label(&subagents, &id);
                let writer = Writer {
                    key: root.key,
                    session,
                    id: &id,
                    label: Some(&label),
                };
                out.extend(self.resegment(&data, fresh, fresh_details, &writer, at));
                for value in &values {
                    out.extend(tool_results(value, root.key, session, &id, at));
                    tasks.extend(task_events(
                        value,
                        root.key,
                        session,
                        at,
                        self.claude.task_calls.entry(root.key).or_default(),
                    ));
                    if let Some(event) = usage(value, root.key, session, Some(&id), at) {
                        out.push(event);
                    }
                }
            }
            let live_runs: Vec<String> = self
                .claude
                .runs
                .keys()
                .filter(|(key, _)| *key == root.key)
                .map(|(_, run)| run.clone())
                .collect();
            for run in live_runs {
                let dir = subagents.join("workflows").join(&run);
                let journal = crate::claude::workflows::journal(&dir);
                for (id, data) in agent_transcripts(&dir) {
                    let values = self.read_new(root.key, &data, first, &mut tracked);
                    let fresh: Vec<_> = values.iter().flat_map(entries).collect();
                    let fresh_details: Vec<_> = values.iter().flat_map(call_details).collect();
                    let label = agent_label(&dir, &id);
                    let writer = Writer {
                        key: root.key,
                        session,
                        id: &id,
                        label: Some(&label),
                    };
                    let ended = journal.get(&id).is_some_and(|entry| entry.ended);
                    let newly_ended = ended
                        && !self
                            .claude
                            .workers
                            .insert((root.key, run.clone(), id.clone()), ended)
                            .unwrap_or(false);
                    let mut bursts = Vec::new();
                    for event in self.resegment(&data, fresh, fresh_details, &writer, at) {
                        let EventKind::ChildObserved(child) = event.kind else {
                            out.push(event);
                            continue;
                        };
                        bursts.push(child);
                    }
                    if newly_ended
                        && bursts.is_empty()
                        && let Some((start, last)) = self
                            .claude
                            .segmented
                            .get(&(root.key, data.clone()))
                            .and_then(|s| s.open_burst())
                    {
                        bursts.push(ChildObservation {
                            key: root.key,
                            session: session.clone(),
                            id: id.clone(),
                            label: label.clone(),
                            start,
                            last_activity: last,
                            end: None,
                            blocking: false,
                            in_flight: false,
                            kind: ChildKind::Plain,
                        });
                    }
                    if !bursts.is_empty() {
                        let worker = worker_metadata(&dir, session, &run, &id, &journal);
                        for mut child in bursts {
                            if ended && child.end.is_none() {
                                child.end = Some(child.last_activity);
                                child.in_flight = false;
                            }
                            out.push(Event {
                                at,
                                kind: EventKind::WorkerObserved {
                                    child,
                                    worker: worker.clone(),
                                },
                            });
                        }
                    }
                    for value in values {
                        out.extend(tool_results(&value, root.key, session, &id, at));
                        tasks.extend(task_events(
                            &value,
                            root.key,
                            session,
                            at,
                            self.claude.task_calls.entry(root.key).or_default(),
                        ));
                        if let Some(event) = usage(&value, root.key, session, Some(&id), at) {
                            out.push(event);
                        }
                    }
                }
            }
            // A subagent's shell starts in its own transcript and can end in the main one.
            tasks.sort_by_key(|event| event.at);
            out.extend(tasks);
            if first
                && let Some(key) = root.key.process()
                && self.wants_full_backfill(session, &transcript, &session_dir)
            {
                self.backfills.push(BackfillRequest {
                    harness: Harness::Claude,
                    key,
                    session: session.clone(),
                    dir: session_dir,
                    run: None,
                });
            }
        }
        self.claude.cursors.retain(|id, _| {
            tracked.contains(id) || (seen.contains(&id.0) && !resolved.contains(&id.0))
        });
        self.claude
            .segmented
            .retain(|id, _| self.claude.cursors.contains_key(id));
        self.claude.sessions.retain(|key, _| seen.contains(key));
        self.claude.task_calls.retain(|key, _| seen.contains(key));
        self.claude.workers.retain(|(key, run, _), _| {
            seen.contains(key) && self.claude.runs.contains_key(&(*key, run.clone()))
        });
        out
    }
}
