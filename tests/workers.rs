mod common;

use std::path::PathBuf;
use switchboard::{
    Harness, Process, Switchboard,
    claude::sessions::idle_worker,
    hook::emit::{Ancestor, pick_root},
    journal,
    model::events::{Action, Event, EventKind, Hook, TaskDeclared},
    model::live::LiveView,
    model::location::Location,
    model::status::Status,
    model::tasks::{TaskId, TaskKind},
    model::views::{Link, View},
    process::{
        Part, ProcessKey, Scan, Verdicts, boot_id, interactive, part, scan_harnesses_in,
        snapshot_using,
    },
    sys::{ProcState, Stat},
};

const TTY: i32 = 34816;
const TERMINAL: i32 = 8_100_001;
const DAEMON: i32 = 8_100_002;
const HOST: i32 = 8_100_003;
const WORKER: i32 = 8_100_004;
const SHELL: i32 = 8_100_005;
const NESTED: i32 = 8_100_006;
const VERSION: &str = "2.1.358";

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn stat(pid: i32, ppid: i32, tty: i32, comm: &str) -> Stat {
    Stat {
        pid,
        ppid,
        tty,
        starttime: 7,
        state: ProcState::Sleeping,
        comm: comm.to_owned(),
    }
}

fn family(worker_tty: i32) -> Vec<Stat> {
    vec![
        stat(TERMINAL, 1, TTY, "claude"),
        stat(DAEMON, TERMINAL, 0, "claude"),
        stat(HOST, DAEMON, 0, VERSION),
        stat(WORKER, HOST, worker_tty, VERSION),
        stat(SHELL, WORKER, 0, "bash"),
        stat(NESTED, SHELL, 0, "claude"),
    ]
}

fn family_args(pid: i32) -> Option<Vec<String>> {
    Some(match pid {
        TERMINAL => argv(&["claude"]),
        DAEMON => argv(&["claude", "daemon", "run"]),
        HOST => argv(&[
            "claude bg-pty-host",
            "sock",
            "80",
            "24",
            "--",
            "claude",
            "-p",
        ]),
        WORKER => argv(&["claude bg-spare", "sock"]),
        SHELL => argv(&["bash"]),
        NESTED => argv(&["claude", "-p", "hi"]),
        _ => return None,
    })
}

fn scan(stats: &[Stat], args: impl Fn(i32) -> Option<Vec<String>>, idle: bool) -> Scan {
    common::default_config();
    scan_harnesses_in(stats, &[], args, |_, _| idle, &mut Verdicts::default())
}

fn pids(scan: &Scan) -> Vec<i32> {
    scan.agents.iter().map(|p| p.pid).collect()
}

fn key(pid: i32) -> ProcessKey {
    ProcessKey {
        pid,
        starttime: 7,
        boot: 1,
    }
}

fn detect(pid: i32, tty: i32, parent: Option<i32>, at: i64) -> Event {
    Event {
        at,
        kind: EventKind::ProcessDetect(Process {
            pid,
            ppid: 1,
            tty,
            harness: Harness::Claude,
            cwd: Some("/tmp/project".into()),
            state: ProcState::Sleeping,
            starttime: 7,
            boot: 1,
            parent: parent.map(key),
        }),
    }
}

fn death(pid: i32, at: i64) -> Event {
    Event {
        at,
        kind: EventKind::ProcessDeath(key(pid)),
    }
}

fn hook(pid: i32, session: &str, action: Action, at: i64) -> Event {
    Event {
        at,
        kind: EventKind::Hook(Hook {
            key: Some(key(pid).into()),
            session: session.into(),
            writer: String::new(),
            correlation: (action == Action::ToolStart).then(|| "call".into()),
            tool: (action == Action::ToolStart).then(|| "Bash".into()),
            action,
            user_input: false,
            label: None,
            hint: false,
            model: None,
            provider: None,
            agent_type: None,
        }),
    }
}

fn hide(pid: i32, hidden: bool, at: i64) -> Event {
    Event {
        at,
        kind: EventKind::AgentHidden {
            key: key(pid).into(),
            hidden,
        },
    }
}

fn board(events: impl IntoIterator<Item = Event>) -> Switchboard {
    let mut board = Switchboard::new();
    for event in events {
        board.apply(event);
    }
    board
}

fn rows(board: &Switchboard) -> Vec<(i32, Option<String>, Status)> {
    LiveView::new(board, 1, 1_000)
        .targets
        .into_iter()
        .map(|t| (t.key.parts().0, t.session, t.status))
        .collect()
}

fn viewer(pid: i32) -> View {
    View {
        terminal: key(pid),
        location: Location::Tty(TTY),
        link: Link::Unknown,
        evidence: "nothing has said yet",
    }
}

#[test]
fn should_read_the_verb_from_argv0_when_the_harness_wrote_one_there() {
    for (args, expected) in [
        (argv(&["claude bg-spare"]), Part::Worker),
        (argv(&["claude bg-spare", "-p"]), Part::Worker),
        (argv(&["/opt/some dir/claude bg-spare"]), Part::Worker),
        (
            argv(&["claude bg-pty-host", "--", "x", "-p"]),
            Part::Ignored,
        ),
        (argv(&["claude daemon"]), Part::Ignored),
        (argv(&["claude", "daemon", "run"]), Part::Ignored),
        (argv(&["claude", "agents"]), Part::Viewer),
        (argv(&["claude", "attach", "ab12"]), Part::Viewer),
        (argv(&["claude", "-p", "agents"]), Part::Agent),
        (argv(&["claude", "agents are slow, why?"]), Part::Agent),
        (argv(&["claude"]), Part::Agent),
    ] {
        assert_eq!(part(Harness::Claude, &args), expected, "{args:?}");
    }
    assert!(!interactive(Harness::Claude, &argv(&["claude", "agents"])));
}

#[test]
fn should_identify_a_harness_by_argv0_only_when_its_verb_is_known() {
    let found = |arg0: &str| Harness::from_argv0(&argv(&[arg0]));
    assert_eq!(found("claude bg-spare"), Some(Harness::Claude));
    assert_eq!(found("claude bg-pty-host"), Some(Harness::Claude));
    assert_eq!(found("/home/a b/bin/claude"), Some(Harness::Claude));
    assert_eq!(found("claude notes"), None);
    assert_eq!(found("codex bg-spare"), None);
    assert_eq!(found("claude "), None);
    assert_eq!(found(""), None);
}

#[test]
fn should_find_the_worker_before_the_daemon_when_a_hook_walks_up() {
    let chain = [SHELL, WORKER, HOST, DAEMON, TERMINAL].map(|pid| Ancestor {
        key: key(pid),
        comm: family(TTY).into_iter().find(|s| s.pid == pid).unwrap().comm,
        args: family_args(pid).unwrap(),
        tty_nr: 0,
        app_server: false,
    });
    let found = pick_root(chain.into_iter(), Harness::Claude, &[]);
    assert_eq!(found, Some(key(WORKER)));
}

// A fork starts as the versioned binary and not as a spare.
fn fork_args(pid: i32) -> Option<Vec<String>> {
    match pid {
        WORKER => Some(argv(&[
            "/home/user/.local/share/claude/versions/2.1.358",
            "--session-id",
            "b",
            "--fork-session",
            "--resume",
            "a.jsonl",
        ])),
        _ => family_args(pid),
    }
}

#[test]
fn should_find_a_fork_when_only_its_host_says_it_is_a_worker() {
    for comm in [VERSION, "claude"] {
        let mut stats = family(TTY + 1);
        stats[3].comm = comm.to_owned();
        let found = scan(&stats, fork_args, false);
        assert_eq!(pids(&found), [TERMINAL, WORKER, NESTED], "{comm}");
        assert_eq!((found.agents[1].tty, found.agents[1].parent), (0, None));
        assert_eq!(pids(&scan(&stats, fork_args, true)), [TERMINAL, NESTED]);
    }
}

#[test]
fn should_ignore_a_versioned_binary_when_no_host_started_it() {
    let mut stats = family(TTY + 1);
    stats[3].ppid = 1;
    // The nested run goes too: it has no terminal and no agent above it.
    assert_eq!(pids(&scan(&stats, fork_args, false)), [TERMINAL]);
}

#[test]
fn should_find_the_fork_before_its_host_when_a_hook_walks_up() {
    let chain = [SHELL, WORKER, HOST, DAEMON].map(|pid| Ancestor {
        key: key(pid),
        comm: family(TTY).into_iter().find(|s| s.pid == pid).unwrap().comm,
        args: fork_args(pid).unwrap(),
        tty_nr: 0,
        app_server: false,
    });
    let found = pick_root(chain.into_iter(), Harness::Claude, &[]);
    assert_eq!(found, Some(key(WORKER)));
}

#[test]
fn should_give_a_worker_no_location_and_no_parent_when_it_descends_from_a_terminal() {
    for tty in [TTY + 1, 0] {
        let found = scan(&family(tty), family_args, false);
        assert_eq!(pids(&found), [TERMINAL, WORKER, NESTED], "tty {tty}");
        let worker = &found.agents[1];
        assert_eq!((worker.tty, worker.parent), (0, None));
        let nested = found.agents[2].parent.map(|p| p.pid);
        assert_eq!(nested, Some(WORKER));
    }
}

#[test]
fn should_find_a_worker_when_the_terminal_that_started_the_daemon_is_gone() {
    let mut stats = family(0);
    stats.remove(0);
    stats[0].ppid = 1;
    assert_eq!(pids(&scan(&stats, family_args, false)), [WORKER, NESTED]);
}

#[test]
fn should_never_show_a_spare_worker_a_pty_host_or_the_daemon() {
    for tty in [TTY + 1, 0] {
        let mut stats = family(tty);
        stats.truncate(4);
        assert_eq!(pids(&scan(&stats, family_args, true)), [TERMINAL]);
    }
}

#[test]
fn should_show_a_worker_when_its_spare_flag_goes_away() {
    common::default_config();
    let mut cache = Verdicts::default();
    let mut found = |idle: bool| {
        scan_harnesses_in(
            &family(TTY + 1)[..4],
            &[],
            family_args,
            |_, _| idle,
            &mut cache,
        )
    };
    assert_eq!(pids(&found(true)), [TERMINAL]);
    assert_eq!(pids(&found(false)), [TERMINAL, WORKER]);
}

#[test]
fn should_give_a_view_and_no_agent_when_a_terminal_only_shows_sessions() {
    for args in [
        argv(&["claude", "agents"]),
        argv(&["claude", "attach", "x"]),
    ] {
        let found = scan(
            &[stat(TERMINAL, 1, TTY, "claude")],
            |_| Some(args.clone()),
            false,
        );
        assert!(found.agents.is_empty());
        assert_eq!(found.viewers.len(), 1);
        assert_eq!(found.viewers[0].terminal.pid, TERMINAL);
        assert_eq!(found.viewers[0].link, Link::Unknown);
    }
}

#[test]
fn should_snapshot_only_the_worker_when_a_hook_names_a_background_process() {
    common::default_config();
    let snapshot = |pid: i32, args: &dyn Fn(i32) -> Option<Vec<String>>| {
        snapshot_using(
            ProcessKey {
                boot: boot_id(),
                ..key(pid)
            },
            &[],
            |pid| {
                let mut stat = family(TTY).into_iter().find(|s| s.pid == pid)?;
                stat.tty = TTY;
                Some(stat)
            },
            args,
        )
    };
    let worker = snapshot(WORKER, &family_args).unwrap();
    assert_eq!((worker.tty, worker.parent), (0, None));
    assert!(snapshot(HOST, &family_args).is_none());
    assert!(snapshot(DAEMON, &family_args).is_none());
    let viewer = |_: i32| Some(argv(&["claude", "agents"]));
    assert!(snapshot(TERMINAL, &viewer).is_none());
}

fn sessions(tag: &str, record: Option<&str>) -> PathBuf {
    let dir = common::temp(&format!("workers-{tag}"));
    if let Some(record) = record {
        std::fs::write(dir.join(format!("{WORKER}.json")), record).unwrap();
    }
    dir
}

#[test]
fn should_hold_a_worker_back_until_its_session_file_shows_it_is_in_use() {
    let record = |rest: &str| format!(r#"{{"pid":{WORKER},"procStart":"7"{rest}}}"#);
    for (tag, file, idle) in [
        ("used", Some(record("")), false),
        ("cleared", Some(record(r#","spare":false"#)), false),
        ("spare", Some(record(r#","spare":true"#)), true),
        ("type", Some(record(r#","spare":"yes""#)), true),
        ("missing", None, true),
        ("cut", Some(r#"{"pid":81"#.to_owned()), true),
        (
            "reused",
            Some(format!(r#"{{"pid":{WORKER},"procStart":"6"}}"#)),
            true,
        ),
    ] {
        let dir = sessions(tag, file.as_deref());
        assert_eq!(idle_worker(&dir, key(WORKER)), idle, "{tag}");
    }
}

#[test]
fn should_route_a_hook_to_the_sessions_holder_when_its_pid_is_another_live_agent() {
    let mut board = board([
        detect(1, 7, None, 1),
        detect(2, 0, None, 2),
        hook(1, "main", Action::RunEnd, 3),
        hook(2, "fork", Action::RunEnd, 4),
    ]);
    board.apply(hook(1, "fork", Action::RunStart, 10));
    assert_eq!(
        rows(&board),
        [
            (1, Some("main".into()), Status::Idle),
            (2, Some("fork".into()), Status::Working),
        ]
    );
}

fn resumed_twice() -> Switchboard {
    board([
        detect(1, 7, None, 1),
        hook(1, "s", Action::SessionStart, 2),
        detect(2, 8, None, 3),
        hook(2, "s", Action::SessionStart, 4),
    ])
}

#[test]
fn should_work_in_the_terminal_that_was_typed_in_when_two_hold_one_session() {
    for (typed, other) in [(1, 2), (2, 1)] {
        let mut board = resumed_twice();
        board.apply(hook(typed, "s", Action::RunStart, 10));
        let status = |pid| rows(&board).iter().find(|row| row.0 == pid).unwrap().2;
        assert_eq!(status(typed), Status::Working, "typed in {typed}");
        assert_eq!(status(other), Status::Unknown, "typed in {typed}");
    }
}

#[test]
fn should_leave_the_other_terminals_run_alone_when_a_closing_hook_comes_from_the_first() {
    for action in [Action::RunEnd, Action::SessionEnd] {
        for (working, closing) in [(1, 2), (2, 1)] {
            let mut board = resumed_twice();
            board.apply(hook(working, "s", Action::RunStart, 10));
            let before = rows(&board);
            assert!(!board.apply(hook(closing, "s", action.clone(), 20)));
            assert_eq!(rows(&board), before, "{action:?} from {closing}");
            board.apply(hook(working, "s", action.clone(), 30));
            assert!(rows(&board).iter().all(|row| row.2 != Status::Working));
        }
    }
}

#[test]
fn should_keep_the_session_when_a_terminal_that_lost_it_closes() {
    let mut board = resumed_twice();
    board.apply(hook(1, "s", Action::SessionEnd, 10));
    board.apply(death(1, 11));
    assert_eq!(board.holder("s"), Some(key(2).into()));
}

#[test]
fn should_keep_a_nested_run_on_its_own_agent_when_its_session_is_new() {
    let board = board([
        detect(1, 0, None, 1),
        hook(1, "fork", Action::RunStart, 2),
        detect(2, 0, Some(1), 3),
        hook(2, "inner", Action::RunStart, 4),
        hook(2, "inner", Action::RunEnd, 5),
    ]);
    assert_eq!(
        rows(&board),
        [
            (1, Some("fork".into()), Status::Working),
            (2, Some("inner".into()), Status::Idle),
        ]
    );
}

#[test]
fn should_file_a_hook_under_the_sessions_holder_when_it_carries_the_daemons_pid() {
    let board = board([detect(2, 0, None, 1), hook(2, "fork", Action::RunStart, 2)]);
    let event = hook(99, "fork", Action::RunEnd, 3);
    assert_eq!(board.owner(&event), Some(key(2).into()));
}

#[test]
fn should_give_a_background_task_to_the_sessions_holder_when_it_carries_the_daemons_pid() {
    let mut board = board([detect(2, 0, None, 1), hook(2, "fork", Action::RunStart, 2)]);
    board.apply(Event {
        at: 3,
        kind: EventKind::TaskStarted(TaskDeclared {
            key: Some(key(99).into()),
            session: "fork".into(),
            id: TaskId::Harness("t".into()),
            kind: TaskKind::Process,
            command: None,
            role: None,
            start: 3,
        }),
    });
    assert_eq!(board.agents().next().unwrap().spans.tasks.tasks().len(), 1);
}

#[test]
fn should_give_a_session_to_its_worker_when_a_hidden_terminal_still_holds_it() {
    let mut board = board([
        detect(1, 7, None, 1),
        hook(1, "s", Action::RunEnd, 2),
        hide(1, true, 3),
        detect(2, 0, None, 4),
    ]);
    board.apply(hook(2, "s", Action::RunStart, 5));
    assert_eq!(rows(&board), [(2, Some("s".into()), Status::Working)]);
}

#[test]
fn should_keep_a_status_unchanged_when_the_link_becomes_unknown() {
    let mut board = board([detect(1, 7, None, 1), hook(1, "s", Action::RunStart, 2)]);
    assert!(board.apply(hide(1, true, 3)));
    assert_eq!(board.views().next().unwrap().link, Link::Unknown);
    assert_eq!(
        board.agents().next().unwrap().spans.status(),
        Status::Working
    );
    assert!(!board.apply(hide(1, true, 4)));
    assert!(board.apply(hide(1, false, 5)));
    assert_eq!(rows(&board), [(1, Some("s".into()), Status::Working)]);
}

#[test]
fn should_remove_the_row_when_the_daemon_retires_a_session() {
    let mut board = board([detect(2, 0, None, 1), hook(2, "fork", Action::RunEnd, 2)]);
    board.apply(death(2, 3));
    assert!(rows(&board).is_empty());
}

#[test]
fn should_keep_one_row_when_a_retired_session_is_opened_again_under_a_new_pid() {
    let mut board = board([
        detect(2, 0, None, 1),
        hook(2, "fork", Action::RunEnd, 2),
        death(2, 3),
        detect(3, 0, None, 4),
        hook(3, "fork", Action::RunStart, 5),
    ]);
    let expected = [(3, Some("fork".into()), Status::Working)];
    assert_eq!(rows(&board), expected);
    board.apply(hook(99, "fork", Action::ToolStart, 6));
    assert_eq!(rows(&board), expected);
}

#[test]
fn should_move_the_row_when_a_new_worker_starts_the_session_before_the_old_one_is_gone() {
    let board = board([
        detect(2, 0, None, 1),
        hook(2, "fork", Action::RunEnd, 2),
        detect(3, 0, None, 4),
        hook(3, "fork", Action::SessionStart, 5),
        death(2, 6),
        hook(3, "fork", Action::RunStart, 7),
    ]);
    assert_eq!(rows(&board), [(3, Some("fork".into()), Status::Working)]);
}

#[test]
fn should_add_and_remove_a_view_with_no_agent_when_its_terminal_comes_and_goes() {
    let mut board = Switchboard::new();
    let seen = |at| Event {
        at,
        kind: EventKind::ViewDetect(viewer(5)),
    };
    assert!(board.apply(seen(1)));
    assert!(!board.apply(seen(2)));
    assert_eq!(board.views().copied().collect::<Vec<_>>(), [viewer(5)]);
    assert_eq!(board.agents().count(), 0);
    assert!(rows(&board).is_empty());
    assert!(board.apply(death(5, 3)));
    assert_eq!(board.views().count(), 0);
}

#[test]
fn should_rebuild_a_workers_row_when_the_journal_is_replayed() {
    let mut live = Switchboard::new();
    let mut entries = Vec::new();
    for event in [
        detect(1, 7, None, 1),
        detect(2, 0, None, 2),
        hook(2, "fork", Action::SessionStart, 3),
        hook(99, "fork", Action::RunStart, 4),
    ] {
        journal::apply(&mut live, event, &mut entries);
    }
    let replayed = journal::replay(entries.into_iter().map(|(_, event)| event).collect());
    assert_eq!(rows(&replayed), rows(&live));
    assert_eq!(rows(&live)[1], (2, Some("fork".into()), Status::Working));
}

fn sessions_of(board: &Switchboard) -> Vec<(i32, Option<String>, Status)> {
    board
        .agents()
        .map(|a| (a.key().parts().0, a.session.clone(), a.spans.status()))
        .collect()
}

fn replays_the_same(events: impl IntoIterator<Item = Event>) -> Switchboard {
    let mut live = Switchboard::new();
    let mut entries = Vec::new();
    for event in events {
        journal::apply(&mut live, event, &mut entries);
    }
    // Only what the stored journal keeps.
    let kept = entries.into_iter().filter_map(|(key, event)| {
        let takeover = matches!(&event.kind, EventKind::SessionStart { key: taker, .. } if key != Some(*taker));
        (!takeover).then_some(event)
    });
    let replayed = journal::replay(kept.collect());
    assert_eq!(sessions_of(&replayed), sessions_of(&live));
    live
}

#[test]
fn should_replay_a_hook_to_the_same_agent_when_the_sessions_holder_was_hidden() {
    for (own, action) in [
        (Some("other"), Action::RunStart),
        (None, Action::RunStart),
        (None, Action::RunEnd),
    ] {
        let mut events = vec![
            detect(1, 7, None, 1),
            hook(1, "s", Action::RunEnd, 2),
            hide(1, true, 3),
            detect(2, 0, None, 4),
        ];
        events.extend(own.map(|own| hook(2, own, Action::RunEnd, 5)));
        events.push(hook(2, "s", action, 6));
        let live = replays_the_same(events);
        assert_eq!(live.holder("s"), Some(key(2).into()));
    }
}

#[test]
fn should_replay_the_same_board_when_one_session_is_open_in_two_terminals() {
    replays_the_same([
        detect(1, 7, None, 1),
        hook(1, "s", Action::SessionStart, 2),
        detect(2, 8, None, 3),
        hook(2, "s", Action::SessionStart, 4),
        hook(2, "s", Action::RunStart, 5),
        hook(1, "s", Action::RunEnd, 6),
        hook(1, "s", Action::SessionEnd, 7),
        death(1, 8),
    ]);
}

#[test]
fn should_journal_the_agent_a_hook_was_routed_to_when_it_carries_the_daemons_pid() {
    let mut live = board([detect(2, 0, None, 1), hook(2, "fork", Action::RunEnd, 2)]);
    let mut entries = Vec::new();
    journal::apply(
        &mut live,
        hook(99, "fork", Action::RunStart, 3),
        &mut entries,
    );
    let EventKind::Hook(stored) = &entries[0].1.kind else {
        panic!("expected a hook");
    };
    assert_eq!(stored.key, Some(key(2).into()));
}

#[test]
fn should_remove_the_view_when_a_terminal_whose_agent_already_ended_closes() {
    let mut board = board([detect(5, TTY, None, 1), death(5, 2)]);
    board.apply(Event {
        at: 3,
        kind: EventKind::ViewDetect(viewer(5)),
    });
    assert_eq!(board.views().count(), 1);
    assert!(board.apply(death(5, 4)));
    assert_eq!(board.views().count(), 0);
}

#[cfg(unix)]
mod hooked {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::time::Duration;
    use switchboard::process::{key_for_pid, snapshot_hooked};

    struct Running(Child);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn should_take_a_spare_worker_only_when_its_hook_shows_it_at_work() {
        common::default_config();
        let dir = common::temp("workers-hooked");
        let mut env = common::env::lock();
        // SAFETY: nothing in this binary reads the environment outside std, and `env` holds the lock.
        unsafe { env.set("SWITCHBOARD_CLAUDE_SESSIONS", &dir) };
        let worker = Running(
            Command::new("sleep")
                .arg0("claude bg-spare")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let pid = worker.0.id() as i32;
        common::within(Duration::from_secs(5), || {
            key_for_pid(pid).is_some_and(|key| snapshot_hooked(key, &[], true).is_some())
        });
        let key = key_for_pid(pid).unwrap();
        assert!(snapshot_hooked(key, &[], false).is_none());
        let record = format!(r#"{{"pid":{pid},"procStart":"{}"}}"#, key.starttime);
        std::fs::write(dir.join(format!("{pid}.json")), record).unwrap();
        assert!(snapshot_hooked(key, &[], false).is_some());
    }
}
