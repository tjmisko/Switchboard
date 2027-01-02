mod common;

use std::{collections::HashMap, path::PathBuf};
use switchboard::{
    Harness, Process, Switchboard,
    federation::{Merged, merge},
    model::events::{Action, Event, EventKind, Hook, ParentKind, Place},
    model::live::LiveView,
    model::location::Location,
    model::views::{Link, View},
    present::{Feed, Projects, Shape, cells},
    process::ProcessKey,
    scan::Scanner,
    settled::SessionRow,
    sys::ProcState,
};

const BEFORE: i32 = 101;
const TERMINAL: i32 = 102;
const AFTER: i32 = 103;
const WORKER: i32 = 201;
const FORK: i32 = 202;
const FORK_STATE: &str = r#"{"forkSessionId":"fork","forkParentSessionId":"main"}"#;

fn key(pid: i32) -> ProcessKey {
    ProcessKey {
        pid,
        starttime: 7,
        boot: 1,
    }
}

struct Stage {
    dir: PathBuf,
    board: Switchboard,
}

impl Stage {
    // Three terminals, each running its own session.
    fn new(tag: &str) -> Stage {
        let dir = common::temp(&format!("lineage-{tag}"));
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        let mut stage = Stage {
            dir,
            board: Switchboard::new(),
        };
        for (pid, session) in [(BEFORE, "before"), (TERMINAL, "main"), (AFTER, "after")] {
            stage.detect(pid, pid, pid.into());
            stage.start(pid, session);
            stage.record(pid, session, "");
        }
        stage.board.take_settled();
        stage
    }

    fn apply(&mut self, at: i64, kind: EventKind) -> bool {
        self.board.apply(Event { at, kind })
    }

    fn detect(&mut self, pid: i32, tty: i32, at: i64) {
        self.apply(
            at,
            EventKind::ProcessDetect(Process {
                pid,
                ppid: 1,
                tty,
                harness: Harness::Claude,
                cwd: Some("/work/demo".into()),
                state: ProcState::Sleeping,
                starttime: 7,
                boot: 1,
                parent: None,
            }),
        );
    }

    fn start(&mut self, pid: i32, session: &str) {
        self.apply(
            300,
            EventKind::Hook(Hook {
                key: Some(key(pid).into()),
                session: session.into(),
                writer: String::new(),
                correlation: None,
                action: Action::SessionStart,
                user_input: false,
                label: None,
                tool: None,
                hint: false,
                model: None,
                provider: None,
                agent_type: None,
            }),
        );
    }

    fn record(&self, pid: i32, session: &str, rest: &str) {
        let text = format!(r#"{{"pid":{pid},"procStart":"7","sessionId":"{session}"{rest}}}"#);
        std::fs::write(self.dir.join(format!("sessions/{pid}.json")), text).unwrap();
    }

    fn worker(&mut self, pid: i32, session: &str, job: &str) {
        self.detect(pid, 0, 200 + i64::from(pid));
        self.record(pid, session, &format!(r#","kind":"bg","jobId":"{job}""#));
    }

    fn state(&self, job: &str, text: &str) {
        let dir = self.dir.join("jobs").join(job);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state.json"), text).unwrap();
    }

    fn park(&mut self) {
        self.record(TERMINAL, "main", r#","parkedJobId":"job-1""#);
        self.worker(WORKER, "moved", "job-1");
        self.scan();
    }

    fn fork(&mut self, state: Option<&str>) {
        self.worker(FORK, "fork", "job-2");
        if let Some(state) = state {
            self.state("job-2", state);
        }
        self.scan();
    }

    fn scan(&mut self) -> usize {
        let (dir, jobs) = (self.dir.join("sessions"), self.dir.join("jobs"));
        let view = LiveView::new(&self.board, 1, 400);
        let mut scanner = Scanner::default();
        let mut events = scanner.parked(&dir, &view.targets, &view.hidden, 400);
        events.extend(scanner.links(&dir, &view.targets, 400));
        events.extend(scanner.lineage(&dir, &jobs, &view.targets, &view.hidden, 400));
        events
            .into_iter()
            .filter(|event| self.board.apply(event.clone()))
            .count()
    }

    fn show(&mut self, terminal: i32, link: Link) {
        self.apply(
            500,
            EventKind::ViewLinked {
                terminal: key(terminal),
                link,
                evidence: "test",
            },
        );
    }

    fn place(&mut self, seats: &[(i32, i64)]) {
        let places: HashMap<_, _> = seats
            .iter()
            .map(|(tty, x)| {
                let place = Place {
                    workspace: 1,
                    x: *x,
                    y: 0,
                    tab: 0,
                    col: 0,
                    row: 0,
                };
                (Location::Tty(*tty), place)
            })
            .collect();
        self.apply(450, EventKind::Placement(places));
    }

    fn order(&self) -> Vec<i32> {
        let view = LiveView::new(&self.board, 1, 400);
        let rows: Vec<_> = view.targets.iter().map(|t| t.key.parts().0).collect();
        let merged: Vec<_> = merge(&view, &[])
            .iter()
            .map(|row| match row {
                Merged::Local(_, target) => target.key.parts().0,
                Merged::Remote(row) => row.key.pid as i32,
            })
            .collect();
        assert_eq!(merged, rows);
        rows
    }

    fn rows(&mut self) -> Vec<SessionRow> {
        self.board.take_settled().sessions
    }

    fn parent(&mut self, session: &str) -> Option<(String, String)> {
        let rows = self.rows();
        let row = rows.iter().find(|row| row.session == session).unwrap();
        Some((row.parent_session.clone()?, row.parent_kind.clone()?))
    }
}

fn pair(parent: &str, kind: &str) -> Option<(String, String)> {
    Some((parent.into(), kind.into()))
}

#[test]
fn should_keep_a_chips_place_when_its_session_is_parked() {
    for placed in [false, true] {
        let mut stage = Stage::new(&format!("place-{placed}"));
        if placed {
            stage.place(&[(AFTER, 10), (TERMINAL, 20), (BEFORE, 30)]);
        }
        let expect = |middle: &[i32]| {
            let (first, last) = if placed {
                (AFTER, BEFORE)
            } else {
                (BEFORE, AFTER)
            };
            [&[first], middle, &[last]].concat()
        };
        assert_eq!(stage.order(), expect(&[TERMINAL]));
        stage.park();
        assert_eq!(stage.order(), expect(&[WORKER]), "link unknown");
        stage.show(TERMINAL, Link::Agent(key(WORKER).into()));
        assert_eq!(stage.order(), expect(&[WORKER]), "on screen");
        stage.show(TERMINAL, Link::Nothing);
        assert_eq!(stage.order(), expect(&[WORKER]), "on no screen");
    }
}

#[test]
fn should_put_the_fork_beside_its_parked_parent_when_the_terminal_shows_the_fork() {
    let mut stage = Stage::new("beside");
    stage.place(&[(BEFORE, 10), (TERMINAL, 20), (AFTER, 30)]);
    stage.park();
    stage.fork(Some(FORK_STATE));
    stage.show(TERMINAL, Link::Agent(key(FORK).into()));
    assert_eq!(stage.order(), [BEFORE, WORKER, FORK, AFTER]);
}

#[test]
fn should_follow_its_own_window_when_a_parked_session_opens_in_another_terminal() {
    let mut stage = Stage::new("other");
    stage.apply(
        104,
        EventKind::ViewDetect(View {
            terminal: key(104),
            location: Location::Tty(104),
            link: Link::Unknown,
            evidence: "test",
        }),
    );
    stage.place(&[(BEFORE, 10), (TERMINAL, 20), (AFTER, 30), (104, 40)]);
    stage.park();
    stage.show(104, Link::Agent(key(WORKER).into()));
    assert_eq!(stage.order(), [BEFORE, AFTER, WORKER]);
    stage.show(104, Link::Nothing);
    assert_eq!(stage.order(), [BEFORE, AFTER, WORKER], "left again");
}

#[test]
fn should_keep_the_order_among_circles_when_a_parked_session_has_no_window() {
    let mut stage = Stage::new("circles");
    stage.detect(150, 0, 150);
    stage.start(150, "older");
    stage.park();
    let circles = |stage: &Stage| -> Vec<i64> {
        let json = LiveView::new(&stage.board, 1, 400).json();
        cells(&Feed::from_json(&json), &Projects::default(), 100_000)
            .iter()
            .filter(|cell| cell.shape == Shape::Circle)
            .filter_map(|cell| cell.pid)
            .collect()
    };
    assert_eq!(circles(&stage), [WORKER, 150].map(i64::from));
    stage.apply(600, EventKind::ProcessDeath(key(TERMINAL)));
    assert_eq!(circles(&stage), [WORKER, 150].map(i64::from));
}

#[test]
fn should_keep_its_rank_when_the_terminal_it_left_has_closed() {
    let mut stage = Stage::new("closed");
    stage.park();
    stage.apply(600, EventKind::ProcessDeath(key(TERMINAL)));
    assert_eq!(stage.order(), [BEFORE, WORKER, AFTER]);
    stage.board.prune(i64::MAX);
    assert_eq!(stage.order(), [BEFORE, WORKER, AFTER]);
}

#[test]
fn should_give_the_place_back_when_the_terminal_is_no_longer_parked() {
    let mut stage = Stage::new("unparked");
    stage.park();
    stage.record(TERMINAL, "main", "");
    stage.scan();
    assert_eq!(stage.order(), [BEFORE, TERMINAL, AFTER, WORKER]);
}

#[test]
fn should_record_what_a_parked_session_continues_when_its_job_runs_it() {
    let mut stage = Stage::new("continues");
    stage.park();
    assert_eq!(stage.parent("moved"), pair("main", "continues"));
    assert_eq!(stage.scan(), 0);
}

#[test]
fn should_link_a_fork_to_its_parent_session_when_its_job_file_names_one() {
    let mut stage = Stage::new("forked");
    stage.fork(Some(FORK_STATE));
    assert_eq!(stage.parent("fork"), pair("main", "forked"));
    assert_eq!(stage.order(), [BEFORE, TERMINAL, AFTER, FORK]);
    assert_eq!(stage.scan(), 0);
}

#[test]
fn should_change_nothing_else_when_the_job_file_is_missing_or_malformed() {
    let mut plain = Stage::new("hint-none");
    plain.park();
    plain.fork(None);
    let expected = (plain.order(), plain.rows().len());
    for (tag, state) in [
        ("cut", r#"{"forkSessionId":"fork","forkPar"#),
        ("list", "[]"),
        ("empty", "{}"),
        (
            "type",
            r#"{"forkSessionId":"fork","forkParentSessionId":5}"#,
        ),
        (
            "unsafe",
            r#"{"forkSessionId":"fork","forkParentSessionId":"../main"}"#,
        ),
        (
            "other",
            r#"{"forkSessionId":"else","forkParentSessionId":"main"}"#,
        ),
        (
            "self",
            r#"{"forkSessionId":"fork","forkParentSessionId":"fork"}"#,
        ),
        ("bare", r#"{"forkParentSessionId":"main"}"#),
    ] {
        let mut stage = Stage::new(&format!("hint-{tag}"));
        stage.park();
        stage.fork(Some(state));
        assert_eq!(stage.order(), expected.0, "{tag}");
        let rows = stage.rows();
        assert_eq!(rows.len(), expected.1, "{tag}");
        let parent = |session: &str| {
            let row = rows.iter().find(|row| row.session == session).unwrap();
            row.parent_kind.as_deref()
        };
        assert_eq!(parent("fork"), None, "{tag}");
        assert_eq!(parent("moved"), Some("continues"), "{tag}");
    }
}

#[test]
fn should_replace_the_fork_hint_when_the_terminal_shows_the_session_continues() {
    let mut stage = Stage::new("replace");
    stage.fork(Some(FORK_STATE));
    stage.record(TERMINAL, "main", r#","parkedJobId":"job-2""#);
    stage.scan();
    assert_eq!(stage.parent("fork"), pair("main", "continues"));
    assert_eq!(stage.order(), [BEFORE, FORK, AFTER]);
    let hint = EventKind::Descends {
        session: "fork".into(),
        parent: "before".into(),
        kind: ParentKind::Forked,
    };
    assert!(!stage.apply(700, hint));
}

#[test]
fn should_record_no_parent_when_the_parked_job_is_not_running() {
    let mut stage = Stage::new("no-job");
    stage.record(TERMINAL, "main", r#","parkedJobId":"job-9""#);
    stage.worker(WORKER, "moved", "job-1");
    stage.scan();
    assert_eq!(stage.parent("moved"), None);
}

#[test]
fn should_draw_continued_and_forked_sessions_when_the_bar_reads_the_feed() {
    let mut stage = Stage::new("cells");
    stage.park();
    stage.fork(Some(FORK_STATE));
    let json = LiveView::new(&stage.board, 1, 400).json();
    let drawn = |now: i64| -> Vec<i64> {
        cells(&Feed::from_json(&json), &Projects::default(), now)
            .iter()
            .filter_map(|cell| cell.pid)
            .collect()
    };
    assert_eq!(drawn(500), [BEFORE, WORKER, AFTER, FORK].map(i64::from));
    // Two seconds with no window makes both of them circles, which come last.
    assert_eq!(drawn(9_000), [BEFORE, AFTER, WORKER, FORK].map(i64::from));
}
