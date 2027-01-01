//! `switchboard history rebuild`: rebuilds the stored subagent and tool-wait rows from transcripts.

use crate::{
    children::Closed,
    claude::transcript::{agent_label, agent_transcripts, call_details, entries, lines},
    history::rebuild::{Report, closed_waits, forget_journaled_waits},
    model::bursts::{Entry, segment},
    settled::Settled,
    transcript::{CallDetail, tool_calls},
};
use rusqlite::{Connection, params};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

fn index(projects: &Path) -> HashMap<String, PathBuf> {
    let mut out = HashMap::new();
    let Ok(dirs) = std::fs::read_dir(projects) else {
        return out;
    };
    for project in dirs.filter_map(Result::ok).map(|entry| entry.path()) {
        let Ok(files) = std::fs::read_dir(&project) else {
            continue;
        };
        for file in files.filter_map(Result::ok).map(|entry| entry.path()) {
            let Some(session) = file
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".jsonl"))
            else {
                continue;
            };
            out.insert(session.to_owned(), project.clone());
        }
    }
    out
}

fn workers(subagents: &Path) -> Vec<(String, String, PathBuf)> {
    let Ok(runs) = std::fs::read_dir(subagents.join("workflows")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for run in runs.filter_map(Result::ok).map(|entry| entry.path()) {
        let Some(name) = run.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("wf_") || !crate::transcript::safe_id(name) {
            continue;
        }
        for (id, path) in agent_transcripts(&run) {
            out.push((name.to_owned(), id, path));
        }
    }
    out.sort();
    out
}

#[derive(Default)]
struct Reread {
    waits: Vec<crate::settled::ClosedWait>,
    calls: Vec<crate::model::events::ToolCall>,
}

fn forget_writer(conn: &Connection, session: &str, writer: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM tool_waits WHERE session = ?1 AND writer = ?2",
        params![session, writer],
    )?;
    conn.execute(
        "DELETE FROM tool_calls WHERE session = ?1 AND writer = ?2",
        params![session, writer],
    )?;
    Ok(())
}

fn rebuild_workers(
    conn: &mut Connection,
    session: &str,
    subagents: &Path,
    now: i64,
    reread: &mut Reread,
    writers: &mut HashSet<(String, String)>,
    report: &mut Report,
) -> rusqlite::Result<()> {
    let mut runs: HashMap<String, i64> = HashMap::new();
    for (run, id, path) in workers(subagents) {
        let (found, details) = read_with_details(&path);
        if found.is_empty() {
            continue;
        }
        forget_writer(conn, session, &id)?;
        writers.insert((session.to_owned(), id.clone()));
        reread.waits.extend(closed_waits(&found, now, session, &id));
        reread
            .calls
            .extend(closed_calls(&found, &details, now, session, &id));
        let out = segment(&found, now);
        let last = out.last.unwrap_or_default();
        let label = agent_label(path.parent().unwrap_or(subagents), &id);
        let bursts: Vec<_> = out
            .bursts
            .iter()
            .map(|burst| Closed {
                session: session.to_owned(),
                id: id.clone(),
                label: label.clone(),
                start: burst.start,
                end: burst.end.unwrap_or(last.max(burst.start)),
                suspect: false,
                kind: crate::model::events::ChildKind::Plain,
            })
            .collect();
        conn.execute(
            "DELETE FROM subagents WHERE session = ?1 AND id = ?2",
            params![session, id],
        )?;
        if let Some(first) = bursts.first() {
            let start = runs.entry(run).or_insert(first.start);
            *start = (*start).min(first.start);
        }
        report.children += 1;
        report.bursts += bursts.len();
        crate::history::write(conn, &bursts)?;
    }
    for (run, start) in runs {
        conn.execute(
            "UPDATE workflows SET start = ?3 WHERE session = ?1 AND id = ?2 AND start < ?3",
            params![session, run, start],
        )?;
    }
    Ok(())
}

fn read(path: &Path) -> Vec<Entry> {
    read_with_details(path).0
}

fn read_with_details(path: &Path) -> (Vec<Entry>, HashMap<String, CallDetail>) {
    let mut found = Vec::new();
    let mut details = HashMap::new();
    lines(path, 0, |value| {
        found.extend(entries(&value));
        details.extend(call_details(&value));
    });
    (found, details)
}

fn closed_calls(
    found: &[Entry],
    details: &HashMap<String, CallDetail>,
    now: i64,
    session: &str,
    writer: &str,
) -> Vec<crate::model::events::ToolCall> {
    tool_calls(
        &segment(found, now),
        details,
        &HashSet::new(),
        session,
        writer,
    )
}

pub fn rebuild(
    conn: &mut Connection,
    projects: &Path,
    now: i64,
    report: &mut Report,
) -> rusqlite::Result<()> {
    let mut legacy: HashMap<String, Vec<String>> = HashMap::new();
    let rows = conn
        .prepare("SELECT DISTINCT session, id FROM subagents WHERE legacy = 1")?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (session, id) in rows {
        legacy.entry(session).or_default().push(id);
    }
    let mut sessions: HashSet<String> = conn
        .prepare("SELECT DISTINCT session FROM runs WHERE session != ''")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    sessions.extend(legacy.keys().cloned());
    let waited: Vec<String> = conn
        .prepare("SELECT DISTINCT session FROM tool_waits")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    sessions.extend(waited);
    let called: Vec<String> = conn
        .prepare("SELECT DISTINCT session FROM tool_calls")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    sessions.extend(called);
    let ran: Vec<String> = conn
        .prepare("SELECT DISTINCT session FROM workflows")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    sessions.extend(ran);
    let found = index(projects);
    let mut sessions: Vec<_> = sessions
        .into_iter()
        .filter(|session| found.contains_key(session))
        .collect();
    sessions.sort();
    let mut writers = HashSet::new();
    for session in sessions {
        let Some(project) = found.get(&session) else {
            continue;
        };
        report.sessions += 1;
        let (root, root_details) = read_with_details(&project.join(format!("{session}.jsonl")));
        if !root.is_empty() {
            forget_writer(conn, &session, "")?;
            writers.insert((session.clone(), String::new()));
        }
        let mut reread = Reread {
            waits: closed_waits(&root, now, &session, ""),
            calls: closed_calls(&root, &root_details, now, &session, ""),
        };
        let subagents = project.join(&session).join("subagents");
        for (id, path) in agent_transcripts(&subagents) {
            let (found, details) = read_with_details(&path);
            if found.is_empty() {
                continue;
            }
            forget_writer(conn, &session, &id)?;
            writers.insert((session.clone(), id.clone()));
            reread
                .waits
                .extend(closed_waits(&found, now, &session, &id));
            reread
                .calls
                .extend(closed_calls(&found, &details, now, &session, &id));
        }
        rebuild_workers(
            conn,
            &session,
            &subagents,
            now,
            &mut reread,
            &mut writers,
            report,
        )?;
        crate::history::write_calls(conn, &reread.calls)?;
        report.calls += reread.calls.len();
        report.waits += reread.waits.len();
        crate::history::write_settled(
            conn,
            &Settled {
                tool_waits: reread.waits,
                ..Settled::default()
            },
        )?;
        let in_workflows: HashSet<String> = workers(&subagents)
            .into_iter()
            .map(|(_, id, _)| id)
            .collect();
        for id in legacy.get(&session).into_iter().flatten() {
            let path = subagents.join(format!("agent-{id}.jsonl"));
            if !path.exists() && in_workflows.contains(id) {
                report.workers += 1;
                continue;
            }
            let found = read(&path);
            if found.is_empty() {
                continue;
            }
            let label = agent_label(&subagents, id);
            let out = segment(&found, now);
            let last = out.last.unwrap_or_default();
            let bursts: Vec<_> = out
                .bursts
                .iter()
                .map(|burst| Closed {
                    session: session.clone(),
                    id: id.clone(),
                    label: label.clone(),
                    start: burst.start,
                    end: burst.end.unwrap_or(last.max(burst.start)),
                    suspect: false,
                    kind: crate::model::events::ChildKind::Plain,
                })
                .collect();
            report.children += 1;
            report.bursts += bursts.len();
            crate::history::write(conn, &bursts)?;
            if !bursts.is_empty() {
                conn.execute(
                    "DELETE FROM subagents WHERE session = ?1 AND id = ?2 AND legacy = 1",
                    params![session, id],
                )?;
            }
        }
    }
    forget_journaled_waits(conn, &writers)?;
    let left: i64 = conn.query_row(
        "SELECT count(*) FROM subagents WHERE legacy = 1",
        params![],
        |row| row.get(0),
    )?;
    report.missing = usize::try_from(left).unwrap_or(0);
    Ok(())
}
