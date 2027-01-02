use switchboard::{
    Harness, Process, Switchboard,
    model::events::{Action, Event, EventKind, Hook, TaskDeclared},
    model::live::LiveView,
    model::status::Status,
    model::tasks::{TaskId, TaskKind},
    process::ProcessKey,
    sys::ProcState,
};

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
