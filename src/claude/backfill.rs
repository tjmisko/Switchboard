use crate::{
    backfill::{BackfillRequest, now},
    claude::transcript::{agent_label, agent_transcripts, call_details, entries, lines, usage},
    model::bursts::Segments,
    model::events::{ChildObservation, Event, EventKind},
    transcript::{Writer, call_events, safe_id, segment_events},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

pub fn backfill(request: &BackfillRequest, send: &mut impl FnMut(Event)) {
    if let Some(run) = &request.run {
        agents(request, run, send);
        return;
    }
    root(request, send);
    agents(request, &request.dir.join("subagents"), send);
    for run in run_dirs(&request.dir) {
        agents(request, &run, send);
    }
}

fn run_dirs(session_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(session_dir.join("subagents/workflows")) else {
        return Vec::new();
    };
    entries
        .take(512)
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("wf_") && safe_id(n))
        })
        .map(|e| e.path())
        .collect()
}

fn root(request: &BackfillRequest, send: &mut impl FnMut(Event)) {
    let mut transcript = request.dir.clone().into_os_string();
    transcript.push(".jsonl");
    let at = now();
    let mut found = Vec::new();
    let mut details = HashMap::new();
    lines(Path::new(&transcript), 0, |value| {
        if let Some(event) = usage(&value, request.key, &request.session, None, at) {
            send(event);
        }
        found.extend(entries(&value));
        details.extend(call_details(&value));
    });
    let writer = Writer {
        key: request.key.into(),
        session: &request.session,
        id: "",
        label: None,
    };
    let (next, events) = segment_events(&found, &Segments::default(), &writer, at);
    events.into_iter().for_each(&mut *send);
    call_events(&next, &details, &HashSet::new(), &writer, at)
        .into_iter()
        .for_each(send);
}

fn agents(request: &BackfillRequest, dir: &Path, send: &mut impl FnMut(Event)) {
    let run_id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|id| id.starts_with("wf_") && safe_id(id));
    let journal = run_id
        .map(|_| crate::claude::workflows::journal(dir))
        .unwrap_or_default();
    let snapshot = run_id.and_then(|id| crate::claude::workflows::snapshot(&request.dir, id));
    let terminal = snapshot.is_some();
    let mut bounds: Option<(i64, i64)> = None;
    for (id, path) in agent_transcripts(dir) {
        let at = now();
        let mut found = Vec::new();
        let mut details = HashMap::new();
        lines(&path, 0, |value| {
            if let Some(event) = usage(&value, request.key, &request.session, Some(&id), at) {
                send(event);
            }
            found.extend(entries(&value));
            details.extend(call_details(&value));
        });
        let label = agent_label(dir, &id);
        let writer = Writer {
            key: request.key.into(),
            session: &request.session,
            id: &id,
            label: Some(&label),
        };
        let (next, events) = segment_events(&found, &Segments::default(), &writer, at);
        let worker = run_id.map(|run| {
            crate::claude::workflows::worker_metadata(dir, &request.session, run, &id, &journal)
        });
        if worker.is_none() {
            call_events(&next, &details, &HashSet::new(), &writer, at)
                .into_iter()
                .for_each(&mut *send);
        }
        let live = worker.is_some()
            && !terminal
            && !journal.get(&id).is_some_and(|entry| entry.ended)
            && next.last.is_some_and(|last| at - last <= 30 * 60_000);
        for event in events {
            let EventKind::ChildObserved(burst) = event.kind else {
                if worker.is_none() {
                    send(event);
                }
                continue;
            };
            let end = if live {
                burst.end
            } else {
                Some(burst.end.unwrap_or(burst.last_activity))
            };
            let child = ChildObservation { end, ..burst };
            let Some(worker) = &worker else {
                send(Event {
                    at,
                    kind: EventKind::ChildObserved(child),
                });
                continue;
            };
            bounds = Some(bounds.map_or((child.start, child.last_activity), |(a, b)| {
                (a.min(child.start), b.max(child.last_activity))
            }));
            send(Event {
                at,
                kind: EventKind::WorkerObserved {
                    child,
                    worker: worker.clone(),
                },
            });
        }
    }
    if let (Some(id), Some((start, last))) = (run_id, bounds) {
        let snapshot = crate::claude::workflows::snapshot(&request.dir, id);
        let terminal = snapshot.is_some();
        let snapshot_time =
            std::fs::metadata(request.dir.join("workflows").join(format!("{id}.json")))
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
        let start = snapshot
            .as_ref()
            .and_then(|v| v["startTime"].as_i64())
            .unwrap_or(start)
            .min(start);
        let end = if terminal {
            snapshot_time.or(Some(last))
        } else if now() - last > 30 * 60_000 {
            Some(last)
        } else {
            None
        };
        let run = crate::model::workflows::Run {
            session: request.session.clone(),
            id: id.into(),
            updated_at: now(),
            label: snapshot
                .as_ref()
                .and_then(|v| v["workflowName"].as_str())
                .unwrap_or("workflow")
                .chars()
                .take(128)
                .collect(),
            start,
            last_activity: end.unwrap_or(last).max(last),
            end,
            status: snapshot
                .as_ref()
                .and_then(|v| v["status"].as_str())
                .unwrap_or(if end.is_none() { "running" } else { "unknown" })
                .into(),
        };
        send(Event {
            at: now(),
            kind: EventKind::WorkflowObserved {
                key: request.key.into(),
                run,
            },
        });
    }
}
