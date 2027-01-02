#![cfg(target_os = "linux")]

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use switchboard::{
    Harness,
    model::agents::AgentKey,
    model::live::{LiveView, Target},
    model::location::Location,
    model::status::Status,
    model::views::{Link, OWN, View},
    nav::{
        Done, Map, Nav,
        commands::{Command, Verb},
    },
    process::ProcessKey,
    remote,
    wm::Wm,
};
use tokio::sync::{mpsc, oneshot, watch};

struct Harnessed {
    nav: Nav,
    done: mpsc::UnboundedReceiver<Done>,
    focused: watch::Receiver<Option<AgentKey>>,
    _desktop: watch::Sender<Option<Wm>>,
}

fn key(pid: i32) -> AgentKey {
    ProcessKey {
        pid,
        starttime: 1,
        boot: 1,
    }
    .into()
}

fn target(pid: i32) -> Target {
    Target {
        key: key(pid),
        location: Some(Location::Tty(pid)),
        title: String::new(),
        project: String::new(),
        session: None,
        observed_at: 0,
        status: Status::Idle,
        suspended: false,
        status_since: 0,
        harness: Harness::Claude,
        cwd: None,
        children: 0,
        children_seen: 0,
        place: None,
        provider: None,
        model: None,
        subagents: Vec::new(),
        waiting_on: Vec::new(),
        services: Vec::new(),
        parent: None,
    }
}

fn terminal(pid: i32, link: Link) -> View {
    View {
        terminal: key(pid).process().unwrap(),
        location: Location::Tty(pid),
        link,
        evidence: OWN,
    }
}

fn view() -> LiveView {
    LiveView {
        views: vec![
            terminal(5, Link::Agent(key(5))),
            terminal(6, Link::Agent(key(6))),
        ],
        version: 1,
        generated_at: 0,
        targets: vec![target(5), target(6)],
        omitted: 0,
        ..Default::default()
    }
}

fn map(focused: Option<i32>) -> Arc<Map> {
    Arc::new(Map {
        sampled: Instant::now() + Duration::from_secs(1),
        routes: HashMap::new(),
        focused: focused.map(Location::Tty),
        herdr: HashMap::new(),
    })
}

fn harnessed() -> Harnessed {
    let (link, _handles) = remote::start(Vec::new());
    let (focused_tx, focused) = watch::channel(None);
    let (maps_tx, _maps) = watch::channel(map(None));
    let (desktop_tx, desktop) = watch::channel(Some(Wm::Hyprland));
    let (done_tx, done) = mpsc::unbounded_channel();
    let (verified_tx, _verified) = mpsc::unbounded_channel();
    let nav = Nav::new(focused_tx, maps_tx, desktop, link, (done_tx, verified_tx));
    Harnessed {
        nav,
        done,
        focused,
        _desktop: desktop_tx,
    }
}

fn focus_five(nav: &mut Nav, view: &LiveView) -> oneshot::Receiver<String> {
    let (reply, answer) = oneshot::channel();
    nav.on_command(
        Command::Navigate(Verb::Focus("5:1".into())),
        reply,
        Instant::now(),
        view,
    );
    answer
}

#[tokio::test]
async fn should_select_the_session_at_the_focused_location_when_no_focus_is_in_flight() {
    let mut h = harnessed();
    h.nav.on_map(map(Some(6)), &view());
    assert_eq!(h.nav.selected(), Some(key(6)));
    assert_eq!(*h.focused.borrow(), Some(key(6)));
}

#[tokio::test]
async fn should_keep_the_selection_when_a_map_arrives_during_an_in_flight_focus() {
    let mut h = harnessed();
    let view = view();
    let _answer = focus_five(&mut h.nav, &view);
    assert_eq!(h.nav.in_flight(), 1);
    h.nav.on_map(map(Some(6)), &view);
    assert_eq!(h.nav.selected(), Some(key(5)));
}

#[tokio::test]
async fn should_follow_the_map_again_when_the_in_flight_focus_has_completed() {
    let mut h = harnessed();
    let view = view();
    let answer = focus_five(&mut h.nav, &view);
    let done = h.done.recv().await.unwrap();
    h.nav.on_done(done, None);
    assert_eq!(h.nav.in_flight(), 0);
    assert_eq!(
        answer.await.unwrap(),
        "error: terminal/window route unavailable\n"
    );
    tokio::time::sleep(Duration::from_millis(5)).await;
    h.nav.on_map(map(Some(6)), &view);
    assert_eq!(h.nav.selected(), Some(key(6)));
}

#[tokio::test]
async fn should_answer_unavailable_when_no_session_matches_the_focus_selector() {
    let mut h = harnessed();
    let (reply, answer) = oneshot::channel();
    let command = Command::Navigate(Verb::Focus("99:1".into()));
    h.nav.on_command(command, reply, Instant::now(), &view());
    assert_eq!(
        answer.await.unwrap(),
        "error: target unavailable or unknown command\n"
    );
    assert_eq!(h.nav.in_flight(), 0);
}

#[tokio::test]
async fn should_cycle_only_to_permission_rows_when_attention_mode_is_on() {
    let mut h = harnessed();
    let mut view = view();
    view.targets[1].status = Status::Permission;
    let (reply, answer) = oneshot::channel();
    h.nav.on_command(
        Command::Mode {
            attention_only: true,
        },
        reply,
        Instant::now(),
        &view,
    );
    assert_eq!(answer.await.unwrap(), "ok\n");
    let (reply, _answer) = oneshot::channel();
    h.nav
        .on_command(Command::Navigate(Verb::Next), reply, Instant::now(), &view);
    assert_eq!(h.nav.selected(), Some(key(6)));
}

fn showing(link: Link) -> LiveView {
    LiveView {
        targets: vec![target(20), target(30)],
        views: vec![terminal(5, link)],
        ..view()
    }
}

#[tokio::test]
async fn should_focus_the_agent_shown_when_the_focused_terminal_is_not_its_own_process() {
    let mut h = harnessed();
    h.nav.on_map(map(Some(5)), &showing(Link::Agent(key(20))));
    assert_eq!(h.nav.selected(), Some(key(20)));
    assert_eq!(*h.focused.borrow(), Some(key(20)));
}

#[tokio::test]
async fn should_move_focus_when_the_focused_terminal_switches_sessions() {
    let mut h = harnessed();
    h.nav.on_map(map(Some(5)), &showing(Link::Agent(key(20))));
    h.nav.on_views(&showing(Link::Nothing));
    assert_eq!(h.nav.selected(), None);
    assert_eq!(*h.focused.borrow(), None);
    h.nav.on_views(&showing(Link::Agent(key(30))));
    assert_eq!(h.nav.selected(), Some(key(30)));
    assert_eq!(*h.focused.borrow(), Some(key(30)));
}

#[tokio::test]
async fn should_focus_nothing_when_the_link_of_the_focused_terminal_becomes_unknown() {
    let mut h = harnessed();
    h.nav.on_map(map(Some(5)), &showing(Link::Agent(key(20))));
    h.nav.on_views(&showing(Link::Unknown));
    assert_eq!(*h.focused.borrow(), None);
}

#[tokio::test]
async fn should_keep_focus_when_another_terminal_switches_sessions() {
    let mut h = harnessed();
    let mut live = showing(Link::Agent(key(20)));
    live.views.push(terminal(6, Link::Nothing));
    h.nav.on_map(map(Some(5)), &live);
    live.views[1].link = Link::Agent(key(30));
    h.nav.on_views(&live);
    assert_eq!(*h.focused.borrow(), Some(key(20)));
}

#[tokio::test]
async fn should_keep_the_selection_when_the_focused_terminal_switches_during_a_focus() {
    let mut h = harnessed();
    let mut live = view();
    h.nav.on_map(map(Some(6)), &live);
    let _answer = focus_five(&mut h.nav, &live);
    live.targets.push(target(20));
    live.views[1].link = Link::Agent(key(20));
    h.nav.on_views(&live);
    assert_eq!(*h.focused.borrow(), Some(key(20)));
    assert_eq!(h.nav.selected(), Some(key(5)));
}

#[tokio::test]
async fn should_name_the_focused_terminal_when_it_shows_no_session() {
    let mut h = harnessed();
    let live = showing(Link::Nothing);
    h.nav.on_map(map(Some(5)), &live);
    assert_eq!(h.nav.focused_terminal(&live), key(5).process());
    h.nav.on_map(map(None), &live);
    assert_eq!(h.nav.focused_terminal(&live), None);
}

#[cfg(feature = "attention")]
mod operator {
    use super::*;
    use switchboard::{
        Process, Switchboard,
        model::events::{Event, EventKind},
        model::operator::{Ctx, Operator, OperatorInput, OperatorRow, Reason, Who},
    };

    fn board() -> Switchboard {
        let mut board = Switchboard::new();
        for pid in [20, 30] {
            board.apply(Event {
                at: 0,
                kind: EventKind::ProcessDetect(Process {
                    pid,
                    ppid: 1,
                    tty: 0,
                    harness: Harness::Claude,
                    cwd: None,
                    state: switchboard::sys::ProcState::Sleeping,
                    starttime: 1,
                    boot: 1,
                    parent: None,
                }),
            });
        }
        board.apply(Event {
            at: 0,
            kind: EventKind::ViewDetect(terminal(5, Link::Unknown)),
        });
        board
    }

    #[tokio::test]
    async fn should_record_a_context_switch_when_the_session_changes_inside_the_focused_terminal() {
        let mut h = harnessed();
        let mut board = board();
        let mut operator = Operator::default();
        let mut rows = Vec::new();
        h.nav.on_map(map(Some(5)), &LiveView::new(&board, 1, 0));
        for (at, link) in [
            (1_000, Link::Agent(key(20))),
            (9_000, Link::Nothing),
            (9_200, Link::Agent(key(30))),
        ] {
            board.apply(Event {
                at,
                kind: EventKind::ViewLinked {
                    terminal: key(5).process().unwrap(),
                    link,
                    evidence: "test",
                },
            });
            h.nav.on_views(&LiveView::new(&board, 1, at));
            operator.step(
                at,
                OperatorInput::AgentFocus(h.nav.focus_target()),
                &mut rows,
            );
        }
        operator.tick(20_000, &mut rows);
        let switches: Vec<_> = rows
            .into_iter()
            .filter(|row| matches!(row, OperatorRow::Switch { .. }))
            .collect();
        assert_eq!(
            switches,
            [OperatorRow::Switch {
                at: 9_200,
                from: Ctx::Session(Who::Local(key(20))),
                to: Ctx::Session(Who::Local(key(30))),
                reason: Reason::Session,
            }]
        );
    }
}
