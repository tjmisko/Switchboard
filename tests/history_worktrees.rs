#![cfg(feature = "history")]
mod common;

use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use switchboard::{
    Harness, Process, Switchboard,
    history::{self, query},
    model::events::{Event, EventKind, WorktreesUsed},
    model::worktrees::{Touch, Used},
    process::ProcessKey,
};

fn key(pid: i32) -> ProcessKey {
    ProcessKey {
        pid,
        starttime: 7,
        boot: 1,
    }
}

fn board() -> Switchboard {
    let mut board = Switchboard::new();
    board.apply(Event {
        at: 1,
        kind: EventKind::ProcessDetect(Process {
            pid: 1,
            ppid: 1,
            tty: 1,
            harness: Harness::Claude,
            cwd: Some("/start".into()),
            state: switchboard::sys::ProcState::Sleeping,
            starttime: 7,
            boot: 1,
            parent: None,
        }),
    });
    board.apply(Event {
        at: 2,
        kind: EventKind::SessionStart {
            key: key(1).into(),
            session: "s".into(),
        },
    });
    board
}

fn touch(board: &mut Switchboard, writer: &str, root: &str, touch: Touch, at: i64) {
    board.apply(Event {
        at,
        kind: EventKind::WorktreesUsed(WorktreesUsed {
            session: "s".into(),
            writer: writer.into(),
            used: vec![Used {
                root: root.into(),
                repo: "/repo/.git".into(),
                touch,
            }],
        }),
    });
}

fn path(name: &str) -> PathBuf {
    common::temp(&format!("history-worktrees-{name}")).join("history.sqlite")
}

fn save(board: &mut Switchboard, conn: &mut Connection) {
    history::write_settled(conn, &board.take_settled()).unwrap();
}

fn listed(conn: &Connection) -> Value {
    query::lookup(conn, "s")["worktrees"].clone()
}

#[test]
fn should_list_worktrees_when_the_session_has_ended() {
    let mut conn = history::open(&path("ended")).unwrap();
    let mut board = board();
    touch(&mut board, "", "/mentioned", Touch::Mention, 30);
    touch(&mut board, "child", "/written", Touch::Write, 10);
    board.apply(Event {
        at: 40,
        kind: EventKind::ProcessDeath(key(1)),
    });
    save(&mut board, &mut conn);
    assert_eq!(
        listed(&conn),
        json!([
            {"root":"/written", "repo":"/repo/.git", "subagent":"child",
                "last_written":10, "last_read":null, "last_mentioned":null},
            {"root":"/mentioned", "repo":"/repo/.git", "subagent":null,
                "last_written":null, "last_read":null, "last_mentioned":30},
        ])
    );
}

#[test]
fn should_keep_the_latest_times_when_older_events_are_replayed() {
    let mut conn = history::open(&path("replay")).unwrap();
    let mut first = board();
    touch(&mut first, "", "/wt", Touch::Read, 100);
    touch(&mut first, "", "/wt", Touch::Write, 90_000);
    save(&mut first, &mut conn);
    let mut replayed = board();
    touch(&mut replayed, "", "/wt", Touch::Write, 50);
    touch(&mut replayed, "", "/wt", Touch::Mention, 60);
    save(&mut replayed, &mut conn);
    let row = &listed(&conn)[0];
    assert_eq!(row["last_written"], 90_000);
    assert_eq!(row["last_read"], 100);
    assert_eq!(row["last_mentioned"], 60);
}

#[test]
fn should_save_a_worktree_once_when_nothing_changes_after_it() {
    let mut board = board();
    touch(&mut board, "", "/wt", Touch::Write, 10);
    assert_eq!(board.take_settled().worktrees.len(), 1);
    assert!(board.take_settled().worktrees.is_empty());
    touch(&mut board, "", "/wt", Touch::Write, 11);
    assert!(board.take_settled().worktrees.is_empty());
}

#[test]
fn should_answer_without_worktrees_when_the_database_is_older() {
    let path = path("older");
    let mut conn = history::open(&path).unwrap();
    save(&mut board(), &mut conn);
    conn.execute_batch("DROP TABLE worktrees; PRAGMA user_version = 12;")
        .unwrap();
    let answer = query::lookup(&conn, "s");
    assert_eq!(answer["found"], true);
    assert_eq!(answer["worktrees"], json!([]));
    drop(conn);
    let conn = history::open(&path).unwrap();
    assert_eq!(listed(&conn), json!([]));
}

#[test]
fn should_leave_worktrees_out_when_the_first_version_is_asked_for() {
    let mut conn = history::open(&path("v1")).unwrap();
    let mut board = board();
    touch(&mut board, "", "/wt", Touch::Write, 10);
    save(&mut board, &mut conn);
    assert!(query::lookup_as(&conn, "s", 1).get("worktrees").is_none());
}
