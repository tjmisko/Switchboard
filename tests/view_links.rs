mod common;

use std::{collections::HashMap, path::PathBuf};
use switchboard::{
    Harness, Process, Switchboard,
    claude::links::{Links, WINDOW_MS, read},
    explain,
    model::events::{Action, Event, EventKind, Hook, StatusClaims},
    model::ingest::Query,
    model::live::LiveView,
    model::location::Location,
    model::status::Status,
    model::tasks::Classifier,
    model::views::{Link, View},
    process::ProcessKey,
    scan::Scanner,
    sys::ProcState,
    view::History,
};

const ONE: i32 = 101;
const TWO: i32 = 102;
const A: i32 = 201;
const B: i32 = 202;
const TICK: i64 = 50;

fn key(pid: i32) -> ProcessKey {
    ProcessKey {
        pid,
        starttime: 7,
        boot: 1,
    }
}

fn event(at: i64, kind: EventKind) -> Event {
    Event { at, kind }
}

fn hook(pid: i32, session: &str, action: Action, at: i64) -> Event {
    event(
        at,
        EventKind::Hook(Hook {
            key: Some(key(pid).into()),
            session: session.into(),
            writer: String::new(),
            correlation: None,
            action,
            user_input: false,
            label: None,
            tool: None,
            hint: false,
            model: None,
            provider: None,
            agent_type: None,
        }),
    )
}

fn claims(claims: &[(i32, Status)], at: i64) -> Event {
    event(
        at,
        EventKind::StatusClaims(StatusClaims {
            source: "herdr",
            claims: claims
                .iter()
                .map(|(tty, status)| (Location::Tty(*tty), *status))
                .collect(),
        }),
    )
}

fn linked(terminal: i32, link: Link, at: i64) -> Event {
    event(
        at,
        EventKind::ViewLinked {
            terminal: key(terminal),
            link,
            evidence: "test",
        },
    )
}

struct Stage {
    dir: PathBuf,
    links: Links,
    board: Switchboard,
    at: i64,
}

impl Stage {
    // Terminals whose own session is parked, and workers for sessions "a" and "b".
    fn new(tag: &str) -> Stage {
        let dir = common::temp(&format!("links-{tag}"));
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        std::fs::create_dir_all(dir.join("journal")).unwrap();
        let mut stage = Stage {
            dir,
            links: Links::default(),
            board: Switchboard::new(),
            at: 0,
        };
        for terminal in [ONE, TWO] {
            stage.detect(terminal, terminal);
            stage.hide(terminal, true);
        }
        for (worker, session) in [(A, "a"), (B, "b")] {
            stage.detect(worker, 0);
            stage.board.apply(hook(worker, session, Action::RunEnd, 0));
            stage.flag(worker, true);
        }
        stage.step();
        stage
    }

    fn detect(&mut self, pid: i32, tty: i32) {
        self.board.apply(event(
            self.at,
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
        ));
    }

    fn hide(&mut self, pid: i32, hidden: bool) {
        let kind = EventKind::AgentHidden {
            key: key(pid).into(),
            hidden,
        };
        self.board.apply(event(self.at, kind));
    }

    fn write(&self, worker: i32, text: &str) {
        std::fs::write(self.dir.join(format!("sessions/{worker}.json")), text).unwrap();
    }

    fn record(&self, worker: i32, rest: &str) {
        self.write(
            worker,
            &format!(r#"{{"pid":{worker},"procStart":"7","kind":"bg"{rest}}}"#),
        );
    }

    fn flag(&self, worker: i32, unwatched: bool) {
        self.record(
            worker,
            if unwatched {
                r#","unwatched":true"#
            } else {
                ""
            },
        );
    }

    fn entry(&self, id: &str, terminal: i32, at: i64) {
        let text = format!(r#"{{"pid":{terminal},"procStart":"7","startedAtEpochMs":{at}}}"#);
        std::fs::write(self.dir.join(format!("journal/{id}.json")), text).unwrap();
    }

    fn step(&mut self) {
        let reading = read(
            &self.dir.join("sessions"),
            &self.dir.join("journal"),
            1,
            |_| true,
        );
        let views: Vec<_> = self.board.views().copied().collect();
        for event in self.links.observe(&reading, &views, self.at) {
            self.board.apply(event);
        }
    }

    fn until(&mut self, at: i64) {
        while self.at < at {
            self.at = (self.at + TICK).min(at);
            self.step();
        }
    }

    fn rest(&mut self) {
        self.until(self.at + 2 * WINDOW_MS);
    }

    fn open(&mut self, id: &str, terminal: i32, worker: i32) {
        self.entry(id, terminal, self.at);
        self.flag(worker, false);
        self.rest();
    }

    fn link(&self, terminal: i32) -> Link {
        self.board
            .views()
            .find(|view| view.terminal == key(terminal))
            .unwrap()
            .link
    }

    fn tags(&mut self) -> Vec<i32> {
        let mut pids: Vec<_> = self
            .links
            .take_tags(self.at)
            .iter()
            .map(|k| k.pid)
            .collect();
        pids.sort_unstable();
        pids
    }

    fn tagged(&mut self, seen: &[(i32, i32)]) {
        let seen: Vec<_> = seen.iter().map(|(t, w)| (key(*t), key(*w))).collect();
        self.links.tagged(&seen, self.at);
        self.step();
    }

    fn sessions(&self) -> Vec<(i32, Option<String>, Status)> {
        self.board
            .agents()
            .map(|a| (a.key().parts().0, a.session.clone(), a.spans.status()))
            .collect()
    }
}

fn shows(pid: i32) -> Link {
    Link::Agent(key(pid).into())
}

#[test]
fn should_link_a_terminal_when_one_journal_entry_and_one_watched_session_arrive_together() {
    let mut stage = Stage::new("one");
    stage.until(1_000);
    stage.entry("x", ONE, 1_000);
    stage.until(1_100);
    stage.flag(A, false);
    stage.until(1_250);
    assert_eq!(stage.link(ONE), Link::Unknown);
    stage.until(1_300);
    assert_eq!(
        (stage.link(ONE), stage.link(TWO)),
        (shows(A), Link::Unknown)
    );
    assert!(stage.tags().is_empty());
}

#[test]
fn should_link_a_terminal_when_its_entry_is_read_after_the_session_came_on_screen() {
    let mut stage = Stage::new("late");
    stage.until(1_050);
    stage.flag(A, false);
    stage.until(1_400);
    stage.entry("x", ONE, 1_000);
    stage.until(1_450);
    assert_eq!(stage.link(ONE), shows(A));
}

#[test]
fn should_stay_unknown_when_two_terminals_attach_together_and_no_title_is_reported() {
    let mut stage = Stage::new("tie");
    stage.board.apply(hook(A, "a", Action::RunStart, 1));
    let before = stage.sessions();
    stage.until(1_000);
    stage.entry("x", ONE, 1_000);
    stage.entry("y", TWO, 1_060);
    stage.flag(A, false);
    stage.flag(B, false);
    stage.until(1_400);
    assert_eq!(
        (stage.link(ONE), stage.link(TWO)),
        (Link::Unknown, Link::Unknown)
    );
    assert_eq!(stage.tags(), [A, B]);
    assert!(stage.tags().is_empty());
    stage.tagged(&[]);
    stage.rest();
    assert_eq!(
        (stage.link(ONE), stage.link(TWO)),
        (Link::Unknown, Link::Unknown)
    );
    assert!(stage.tags().is_empty());
    assert_eq!(stage.sessions(), before);
}

#[test]
fn should_link_both_terminals_when_they_show_the_same_session() {
    let mut stage = Stage::new("same");
    stage.until(1_000);
    stage.entry("x", ONE, 1_000);
    stage.entry("y", TWO, 1_000);
    stage.flag(A, false);
    stage.rest();
    assert_eq!(stage.tags(), [A]);
    stage.tagged(&[(ONE, A), (TWO, A)]);
    assert_eq!((stage.link(ONE), stage.link(TWO)), (shows(A), shows(A)));
}

#[test]
fn should_use_the_tag_when_a_terminal_opens_a_session_already_on_another_screen() {
    let mut stage = Stage::new("second");
    stage.open("x", ONE, A);
    stage.until(5_000);
    stage.entry("y", TWO, 5_000);
    stage.rest();
    assert_eq!(stage.link(TWO), Link::Unknown);
    assert_eq!(stage.tags(), [A]);
    stage.tagged(&[(ONE, A), (TWO, A)]);
    assert_eq!((stage.link(ONE), stage.link(TWO)), (shows(A), shows(A)));
    stage.flag(A, true);
    stage.rest();
    assert_eq!(
        (stage.link(ONE), stage.link(TWO)),
        (Link::Nothing, Link::Nothing)
    );
}

#[test]
fn should_show_nothing_when_the_session_becomes_unwatched() {
    let mut stage = Stage::new("close");
    stage.open("x", ONE, A);
    assert_eq!(stage.link(ONE), shows(A));
    stage.flag(A, true);
    stage.step();
    assert_eq!(
        (stage.link(ONE), stage.link(TWO)),
        (Link::Nothing, Link::Unknown)
    );
}

#[test]
fn should_move_the_link_without_rebinding_a_session_when_a_terminal_switches() {
    let mut stage = Stage::new("switch");
    stage.board.apply(hook(A, "a", Action::RunStart, 1));
    let before = stage.sessions();
    stage.open("x", ONE, A);
    assert_eq!(stage.link(ONE), shows(A));
    stage.flag(A, true);
    stage.step();
    stage.open("y", ONE, B);
    assert_eq!(stage.link(ONE), shows(B));
    assert_eq!(stage.board.location(key(A).into()), None);
    assert_eq!(
        stage.board.location(key(B).into()),
        Some(Location::Tty(ONE))
    );
    assert_eq!(stage.sessions(), before);
    assert!(stage.board.agents().all(|a| a.previous.is_empty()));
}

#[test]
fn should_not_link_a_new_worker_that_has_no_flag_yet() {
    let mut stage = Stage::new("new");
    stage.until(1_000);
    stage.record(203, "");
    stage.until(1_150);
    stage.record(203, r#","unwatched":true"#);
    stage.rest();
    assert_eq!(stage.link(ONE), Link::Unknown);
    assert!(stage.tags().is_empty());
}

#[test]
fn should_link_the_opened_session_when_a_new_worker_has_no_flag_for_a_moment() {
    let mut stage = Stage::new("beside");
    stage.until(1_000);
    stage.entry("x", ONE, 1_000);
    stage.flag(A, false);
    stage.until(1_250);
    stage.record(203, "");
    stage.until(1_400);
    assert_eq!(stage.link(ONE), Link::Unknown);
    stage.record(203, r#","unwatched":true"#);
    stage.rest();
    assert_eq!(stage.link(ONE), shows(A));
}

#[test]
fn should_link_a_new_worker_when_its_terminal_opened_a_retired_session() {
    let mut stage = Stage::new("retired");
    stage.until(1_000);
    stage.entry("x", ONE, 1_000);
    stage.until(1_100);
    stage.record(203, "");
    stage.rest();
    assert_eq!(stage.link(ONE), shows(203));
    assert_eq!(stage.board.agents().count(), 4);
    stage.detect(203, 0);
    assert_eq!(
        stage.board.location(key(203).into()),
        Some(Location::Tty(ONE))
    );
}

#[test]
fn should_stay_unknown_when_a_session_file_is_missing_cut_short_or_has_an_unexpected_type() {
    let whole = format!(r#"{{"pid":{A},"procStart":"7","kind":"bg"}}"#);
    for (tag, text) in [
        ("missing", None),
        ("empty", Some(String::new())),
        ("cut", Some(whole[..20].to_owned())),
        ("list", Some("[]".to_owned())),
        ("flag", Some(whole.replace('}', r#","unwatched":"no"}"#))),
        ("spare", Some(whole.replace('}', r#","spare":"no"}"#))),
        ("pid", Some(whole.replace("201", r#""201""#))),
        ("start", Some(whole.replace(r#""7""#, "7"))),
        ("kind", Some(whole.replace(r#""bg""#, "4"))),
    ] {
        for shown in [false, true] {
            let mut stage = Stage::new(&format!("bad-{tag}-{shown}"));
            let before = stage.sessions();
            if shown {
                stage.open("x", ONE, A);
                assert_eq!(stage.link(ONE), shows(A));
            } else {
                stage.entry("x", ONE, stage.at);
            }
            match &text {
                Some(text) => stage.write(A, text),
                None => std::fs::remove_file(stage.dir.join(format!("sessions/{A}.json"))).unwrap(),
            }
            stage.rest();
            assert_eq!(stage.link(ONE), Link::Unknown, "{tag} {shown}");
            assert_eq!(stage.sessions(), before, "{tag} {shown}");
        }
    }
}

#[test]
fn should_keep_the_link_when_a_session_file_is_unreadable_only_for_a_moment() {
    let mut stage = Stage::new("moment");
    stage.open("x", ONE, A);
    stage.write(A, "{");
    stage.until(stage.at + 100);
    stage.flag(A, false);
    stage.rest();
    assert_eq!(stage.link(ONE), shows(A));
}

#[test]
fn should_ignore_a_journal_entry_when_it_is_malformed() {
    let mut stage = Stage::new("journal");
    for (id, text) in [
        ("cut", r#"{"pid":101,"#),
        (
            "type",
            r#"{"pid":101,"procStart":"7","startedAtEpochMs":"1"}"#,
        ),
        (
            "pid",
            r#"{"pid":99999999999,"procStart":"7","startedAtEpochMs":1}"#,
        ),
        ("empty", ""),
    ] {
        std::fs::write(stage.dir.join(format!("journal/{id}.json")), text).unwrap();
    }
    stage.flag(A, false);
    stage.rest();
    assert_eq!(stage.link(ONE), Link::Unknown);
    assert_eq!(stage.tags(), [A]);
}

#[test]
fn should_link_the_last_session_when_one_terminal_opens_two_in_quick_succession() {
    let mut stage = Stage::new("quick");
    stage.until(1_000);
    stage.entry("x", ONE, 1_000);
    stage.flag(A, false);
    stage.until(1_100);
    stage.flag(A, true);
    stage.until(1_200);
    stage.entry("y", ONE, 1_200);
    stage.flag(B, false);
    stage.rest();
    assert_eq!(stage.link(ONE), shows(B));
}

#[test]
fn should_tag_each_watched_session_once_when_switchboard_starts() {
    let mut stage = Stage::new("start");
    stage.links = Links::default();
    stage.entry("old", ONE, 0);
    stage.flag(A, false);
    stage.rest();
    assert_eq!(stage.link(ONE), Link::Unknown);
    assert_eq!(stage.tags(), [A]);
    stage.tagged(&[(ONE, A)]);
    assert_eq!(stage.link(ONE), shows(A));
    stage.rest();
    assert!(stage.tags().is_empty());
}

#[test]
fn should_tag_nothing_when_every_terminal_runs_its_own_session() {
    let mut stage = Stage::new("plain");
    stage.links = Links::default();
    stage.hide(ONE, false);
    stage.hide(TWO, false);
    stage.flag(A, false);
    stage.rest();
    assert!(stage.tags().is_empty());
    assert_eq!((stage.link(ONE), stage.link(TWO)), (shows(ONE), shows(TWO)));
}

#[test]
fn should_doubt_an_empty_terminal_when_a_session_came_on_screen_with_no_entry() {
    let mut stage = Stage::new("unplaced");
    stage.open("x", ONE, A);
    stage.flag(A, true);
    stage.rest();
    assert_eq!(stage.link(ONE), Link::Nothing);
    stage.flag(B, false);
    stage.rest();
    assert_eq!(stage.link(ONE), Link::Nothing);
    assert_eq!(stage.tags(), [B]);
    stage.tagged(&[]);
    assert_eq!(stage.link(ONE), Link::Unknown);
}

#[test]
fn should_ignore_a_tag_when_the_terminal_or_the_session_moved_on_meanwhile() {
    let mut stage = Stage::new("stale");
    stage.until(1_000);
    stage.entry("x", ONE, 1_000);
    stage.entry("y", TWO, 1_000);
    stage.flag(A, false);
    stage.rest();
    assert_eq!(stage.tags(), [A]);
    stage.flag(A, true);
    stage.step();
    stage.until(stage.at + 400);
    stage.open("z", ONE, B);
    stage.tagged(&[(ONE, A), (TWO, A)]);
    assert_eq!(
        (stage.link(ONE), stage.link(TWO)),
        (shows(B), Link::Unknown)
    );
}

#[test]
fn should_forget_what_a_terminal_showed_when_it_runs_its_own_session_again() {
    let mut stage = Stage::new("unpark");
    stage.open("x", ONE, A);
    stage.hide(ONE, false);
    stage.rest();
    assert_eq!(stage.link(ONE), shows(ONE));
    stage.hide(ONE, true);
    stage.rest();
    assert_eq!(stage.link(ONE), Link::Unknown);
}

#[test]
fn should_follow_every_switch_when_the_recorded_test_is_replayed() {
    let mut stage = Stage::new("replay");
    stage.hide(TWO, false);
    stage.links = Links::default();
    for worker in [A, B] {
        std::fs::remove_file(stage.dir.join(format!("sessions/{worker}.json"))).unwrap();
    }
    let jobs: HashMap<&str, i32> = [
        ("job-fork", 301),
        ("job-main", 302),
        ("job-third", 303),
        ("job-fourth", 304),
        ("job-new", 305),
        ("job-spare", 306),
    ]
    .into();
    const SHIFT: i64 = 10_000_000;
    stage.at = SHIFT;
    let mut moves: Vec<Link> = Vec::new();
    let text = include_str!("fixtures/claude/switching.txt");
    for line in text.lines() {
        let (when, change) = line.split_once(' ').unwrap();
        let (what, value) = change
            .strip_prefix("base ")
            .unwrap_or(change)
            .split_once(" = ")
            .unwrap();
        let at = SHIFT + (when.parse::<f64>().unwrap() * 1_000.0).round() as i64;
        while stage.at < at {
            stage.until((stage.at + TICK).min(at));
            if moves.last() != Some(&stage.link(ONE)) {
                moves.push(stage.link(ONE));
            }
            if stage.tags() == [301] {
                stage.tagged(&[(ONE, 301)]);
            }
        }
        if let Some(entry) = what.strip_prefix("journal ") {
            stage.entry(entry, ONE, SHIFT + value.parse::<i64>().unwrap());
        } else if let Some(job) = what.strip_suffix(" unwatched") {
            let spare = job.ends_with(" spare");
            let job = job.trim_end_matches(" spare");
            let flag = if value == "true" {
                r#","unwatched":true"#
            } else {
                ""
            };
            let spare = if spare { r#","spare":true"# } else { "" };
            stage.record(jobs[job], &format!("{flag}{spare}"));
        }
    }
    stage.rest();
    let opened = [
        301, 302, 301, 302, 303, 301, 302, 304, 303, 302, 301, 302, 301,
    ];
    let mut expected = vec![Link::Unknown];
    for pid in opened {
        expected.extend([shows(pid), Link::Nothing]);
    }
    expected.pop();
    assert_eq!(moves, expected);
    assert_eq!(stage.link(ONE), shows(301));
    assert!(stage.tags().is_empty());
}

#[test]
fn should_move_a_status_claim_when_the_terminal_shows_another_agent() {
    let mut stage = Stage::new("claims");
    let status = |stage: &Stage, pid: i32| {
        let agent = stage.board.agents().find(|a| a.key().parts().0 == pid);
        agent.unwrap().spans.status()
    };
    stage.board.apply(claims(&[(ONE, Status::Permission)], 10));
    assert_eq!(
        (status(&stage, A), status(&stage, B)),
        (Status::Idle, Status::Idle)
    );
    stage.board.apply(linked(ONE, shows(A), 20));
    assert_eq!(
        (status(&stage, A), status(&stage, B)),
        (Status::Permission, Status::Idle)
    );
    stage.board.apply(linked(ONE, shows(B), 30));
    assert_eq!(
        (status(&stage, A), status(&stage, B)),
        (Status::Idle, Status::Permission)
    );
    stage.board.apply(linked(ONE, Link::Unknown, 40));
    assert_eq!(
        (status(&stage, A), status(&stage, B)),
        (Status::Idle, Status::Idle)
    );
}

#[test]
fn should_apply_a_claim_when_the_shown_agent_is_found_after_its_link() {
    let mut stage = Stage::new("claim-late");
    stage.board.apply(claims(&[(ONE, Status::Permission)], 10));
    stage.board.apply(linked(ONE, shows(203), 20));
    stage.detect(203, 0);
    let agent = stage.board.agents().last().unwrap();
    assert_eq!(agent.spans.status(), Status::Permission);
}

#[test]
fn should_drop_a_claim_when_the_terminal_runs_its_own_session_again_or_closes() {
    let back = EventKind::AgentHidden {
        key: key(ONE).into(),
        hidden: false,
    };
    for (tag, kind) in [
        ("back", back),
        ("closed", EventKind::ProcessDeath(key(ONE))),
    ] {
        let mut stage = Stage::new(&format!("claim-{tag}"));
        stage.board.apply(claims(&[(ONE, Status::Permission)], 10));
        stage.board.apply(linked(ONE, shows(A), 20));
        assert_eq!(stage.sessions()[2].2, Status::Permission);
        stage.board.apply(event(30, kind));
        assert_eq!(stage.sessions()[2].2, Status::Idle, "{tag}");
    }
}

#[test]
fn should_drop_a_claim_when_a_terminal_with_no_agent_closes() {
    let mut stage = Stage::new("claim-viewer");
    stage
        .board
        .apply(event(5, EventKind::ProcessDeath(key(ONE))));
    let view = View {
        terminal: key(ONE),
        location: Location::Tty(ONE),
        link: shows(A),
        evidence: "test",
    };
    stage.board.apply(event(6, EventKind::ViewDetect(view)));
    stage.board.apply(claims(&[(ONE, Status::Permission)], 10));
    assert_eq!(stage.sessions()[2].2, Status::Permission);
    stage
        .board
        .apply(event(20, EventKind::ProcessDeath(key(ONE))));
    assert_eq!(stage.sessions()[2].2, Status::Idle);
}

fn never_parked(tag: &str) -> Stage {
    let mut stage = Stage::new(tag);
    stage.hide(ONE, false);
    let record = format!(r#"{{"pid":{ONE},"procStart":"7","kind":"interactive"}}"#);
    stage.write(ONE, &record);
    stage.rest();
    stage
}

#[test]
fn should_show_its_own_session_again_when_a_terminal_that_was_never_parked_leaves_another() {
    let mut stage = never_parked("home");
    for id in ["x", "y"] {
        stage.open(id, ONE, A);
        assert_eq!(stage.link(ONE), shows(A));
        stage.flag(A, true);
        stage.rest();
        assert_eq!(stage.link(ONE), shows(ONE));
    }
}

#[test]
fn should_show_its_own_session_again_when_what_a_terminal_opened_never_came_on_screen() {
    let mut stage = never_parked("home-unknown");
    stage.entry("x", ONE, stage.at);
    stage.rest();
    assert_eq!(stage.link(ONE), Link::Unknown);
    stage.until(stage.at + 11_000);
    assert_eq!(stage.link(ONE), shows(ONE));
}

#[test]
fn should_stay_unknown_when_a_session_on_screen_could_be_the_one_it_opened() {
    let mut stage = never_parked("home-tie");
    stage.open("x", TWO, A);
    stage.until(5_000);
    stage.entry("y", ONE, 5_000);
    stage.until(20_000);
    assert_eq!(stage.link(ONE), Link::Unknown);
}

#[test]
fn should_become_unknown_when_the_agent_on_screen_ends() {
    let mut stage = Stage::new("ended");
    stage.board.apply(linked(ONE, shows(A), 10));
    stage
        .board
        .apply(event(20, EventKind::ProcessDeath(key(A))));
    assert_eq!(stage.link(ONE), Link::Unknown);
    assert!(!stage.board.apply(linked(ONE, shows(A), 30)));
    assert_eq!(stage.link(ONE), Link::Unknown);
    assert!(!stage.board.apply(linked(999, shows(B), 40)));
}

#[test]
fn should_list_every_terminal_and_the_attach_id_when_the_feed_is_written() {
    let mut stage = Stage::new("feed");
    stage.board.apply(linked(ONE, shows(A), 10));
    stage.board.apply(linked(TWO, shows(A), 10));
    stage.record(A, r#","jobId":"job-a""#);
    stage.record(B, r#","jobId":"../escape""#);
    let scan = |stage: &mut Stage| {
        let targets = LiveView::new(&stage.board, 1, 1).targets;
        let found = Scanner::default().attach_ids(&stage.dir.join("sessions"), &targets, 20);
        found
            .into_iter()
            .filter(|e| stage.board.apply(e.clone()))
            .count()
    };
    assert_eq!(scan(&mut stage), 1);
    assert_eq!(scan(&mut stage), 0);
    let json = LiveView::new(&stage.board, 1, 1).json();
    let row = |pid: i32| {
        let rows = json["targets"].as_array().unwrap();
        rows.iter().find(|row| row["pid"] == pid).unwrap().clone()
    };
    let terminal = |pid: i32| {
        serde_json::json!({
            "pid": pid, "starttime": 7, "boot": format!("{:032x}", 1), "tty": pid,
        })
    };
    assert_eq!(
        row(A)["views"],
        serde_json::json!([terminal(ONE), terminal(TWO)])
    );
    assert_eq!(row(A)["attachable"], "job-a");
    assert_eq!(row(A)["navigable"], true);
    assert_eq!(row(B)["views"], serde_json::json!([]));
    assert!(row(B)["attachable"].is_null());
}

#[test]
fn should_offer_no_attach_id_when_the_session_is_not_a_background_one() {
    let mut stage = Stage::new("foreground");
    stage.write(
        A,
        &format!(r#"{{"pid":{A},"procStart":"7","kind":"interactive","jobId":"job-a"}}"#),
    );
    let targets = LiveView::new(&stage.board, 1, 1).targets;
    for event in Scanner::default().attach_ids(&stage.dir.join("sessions"), &targets, 20) {
        assert!(!stage.board.apply(event));
    }
}

#[tokio::test]
async fn should_print_each_view_its_link_and_the_evidence_when_explaining_a_pid() {
    let mut stage = Stage::new("explain");
    stage.open("x", ONE, A);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Query>(2);
    let agents: Vec<_> = stage.board.agents().cloned().collect();
    let agents: Vec<_> = agents
        .into_iter()
        .filter(|a| a.key().parts().0 != TWO)
        .collect();
    let views: Vec<_> = stage.board.views().copied().collect();
    tokio::spawn(async move {
        while let Some(query) = rx.recv().await {
            let _ = query.views.unwrap().send(views.clone());
            let _ = query.reply.send(History {
                version: 1,
                generated_at: 0,
                agents: agents.clone(),
                usage: Vec::new(),
                activity: Vec::new(),
                focus: Vec::new(),
            });
        }
    });
    let classifier = Classifier::default();
    let line = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|line| line.starts_with("view: "))
            .map(str::to_owned)
            .collect()
    };
    let worker = explain::run(&tx, &A.to_string(), &classifier).await;
    let terminal = explain::run(&tx, &ONE.to_string(), &classifier).await;
    assert!(worker.starts_with(&format!("pid {A} ")), "{worker}");
    assert_eq!(line(&worker), line(&terminal));
    let [shown] = line(&worker).try_into().unwrap();
    assert!(shown.starts_with(&format!("view: pid {ONE}")), "{shown}");
    assert!(
        shown.ends_with("shows pid 201: it opened a session as that session came on screen"),
        "{shown}"
    );
    // A terminal with no agent of its own still has a view.
    let bare = explain::run(&tx, &TWO.to_string(), &classifier).await;
    assert!(bare.contains("shows an unknown session: "), "{bare}");
    assert!(line(&explain::run(&tx, &B.to_string(), &classifier).await).is_empty());
}
