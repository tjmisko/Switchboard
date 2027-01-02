use std::collections::HashMap;
use switchboard::{
    Harness, Process, Switchboard,
    announce::{Shown, Told},
    model::events::{Event, EventKind, Place, StatusClaims},
    model::live::LiveView,
    model::location::Location,
    model::status::Status,
    model::views::{Link, View},
    nav::choose,
    process::ProcessKey,
};

const FORK: i32 = 200;
const MAIN: i32 = 300;

fn key(pid: i32) -> ProcessKey {
    ProcessKey {
        pid,
        starttime: 1,
        boot: 1,
    }
}

fn apply(board: &mut Switchboard, kind: EventKind) -> bool {
    board.apply(Event { at: 1, kind })
}

fn worker(board: &mut Switchboard, pid: i32) {
    apply(
        board,
        EventKind::ProcessDetect(Process {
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
    );
}

fn terminal(board: &mut Switchboard, tty: i32, link: Link) {
    apply(
        board,
        EventKind::ViewDetect(View {
            terminal: key(tty),
            location: Location::Tty(tty),
            link,
            evidence: "test",
        }),
    );
}

fn focus(board: &mut Switchboard, tty: i32) -> bool {
    apply(board, EventKind::ViewFocused(key(tty)))
}

fn link(board: &mut Switchboard, tty: i32, link: Link) {
    apply(
        board,
        EventKind::ViewLinked {
            terminal: key(tty),
            link,
            evidence: "test",
        },
    );
}

fn shows(pid: i32) -> Link {
    Link::Agent(key(pid).into())
}

fn two_views_of_a_fork() -> Switchboard {
    let mut board = Switchboard::new();
    worker(&mut board, FORK);
    terminal(&mut board, 7, shows(FORK));
    terminal(&mut board, 8, shows(FORK));
    board
}

fn live(board: &Switchboard) -> LiveView {
    LiveView::new(board, 1, 1)
}

fn raised(board: &Switchboard) -> Location {
    live(board).view_of(key(FORK).into()).unwrap().location
}

#[test]
fn should_raise_the_last_focused_terminal_when_two_show_the_session() {
    let mut board = two_views_of_a_fork();
    for tty in [8, 7, 8] {
        focus(&mut board, tty);
        assert_eq!(raised(&board), Location::Tty(tty));
    }
}

#[test]
fn should_describe_the_last_focused_terminal_when_two_show_the_session() {
    let mut board = two_views_of_a_fork();
    let place = |workspace| Place {
        workspace,
        x: 0,
        y: 0,
        tab: 0,
        col: 0,
        row: 0,
    };
    apply(
        &mut board,
        EventKind::Placement(HashMap::from([
            (Location::Tty(7), place(1)),
            (Location::Tty(8), place(2)),
        ])),
    );
    assert!(focus(&mut board, 8));
    let row = live(&board).json()["targets"][0].clone();
    assert_eq!(row["tty"], 8);
    assert_eq!(row["workspace"], 2);
    assert_eq!(row["navigable"], true);
    assert_eq!(row["views"][0]["tty"], 8);
    assert_eq!(row["views"][1]["tty"], 7);
}

#[test]
fn should_change_nothing_published_when_the_focused_terminal_is_the_only_view() {
    let mut board = Switchboard::new();
    worker(&mut board, FORK);
    worker(&mut board, MAIN);
    terminal(&mut board, 7, shows(FORK));
    terminal(&mut board, 8, shows(MAIN));
    assert!(!focus(&mut board, 8));
    assert!(!focus(&mut board, 9));
}

#[test]
fn should_remember_the_focus_order_when_a_terminal_opens_the_session_later() {
    let mut board = two_views_of_a_fork();
    link(&mut board, 8, Link::Nothing);
    focus(&mut board, 7);
    focus(&mut board, 8);
    assert_eq!(raised(&board), Location::Tty(7));
    link(&mut board, 8, shows(FORK));
    assert_eq!(raised(&board), Location::Tty(8));
}

#[test]
fn should_raise_the_other_terminal_when_the_last_focused_one_leaves_the_session() {
    let mut board = two_views_of_a_fork();
    focus(&mut board, 8);
    link(&mut board, 8, Link::Nothing);
    assert_eq!(raised(&board), Location::Tty(7));
    assert_eq!(live(&board).shown_at(Location::Tty(8)), None);
}

#[test]
fn should_take_the_claim_of_the_last_focused_terminal_when_two_show_the_session() {
    let mut board = two_views_of_a_fork();
    apply(
        &mut board,
        EventKind::StatusClaims(StatusClaims {
            source: "herdr",
            claims: HashMap::from([
                (Location::Tty(7), Status::Working),
                (Location::Tty(8), Status::Permission),
            ]),
        }),
    );
    let before = live(&board).targets[0].status;
    focus(&mut board, 8);
    assert_eq!(
        (before, live(&board).targets[0].status),
        (Status::Working, Status::Permission)
    );
}

#[test]
fn should_skip_a_session_with_no_view_when_cycling_or_asking_for_attention() {
    let mut board = Switchboard::new();
    for pid in [FORK, MAIN, 400] {
        worker(&mut board, pid);
    }
    terminal(&mut board, 7, shows(FORK));
    terminal(&mut board, 8, shows(400));
    let mut view = live(&board);
    for target in &mut view.targets {
        target.status = Status::Permission;
    }
    for command in ["next", "prev", "attention"] {
        let mut selected = None;
        let mut visited = Vec::new();
        for _ in 0..4 {
            selected = choose(&view, selected, command);
            visited.push(selected.unwrap().parts().0);
        }
        visited.sort_unstable();
        assert_eq!(visited, [FORK, FORK, 400, 400], "{command}");
    }
}

fn announced(terminal: i32, agent: i32) -> Shown {
    Shown {
        terminal: key(terminal),
        tty: terminal,
        agent: key(agent),
    }
}

#[test]
fn should_announce_the_session_shown_to_each_terminal_when_two_show_it() {
    let board = two_views_of_a_fork();
    let mut told = Told::default();
    assert_eq!(
        told.due(&live(&board)),
        [announced(7, FORK), announced(8, FORK)]
    );
    assert!(told.due(&live(&board)).is_empty());
}

#[test]
fn should_announce_again_when_the_terminal_switches_sessions() {
    let mut board = two_views_of_a_fork();
    worker(&mut board, MAIN);
    let mut told = Told::default();
    told.due(&live(&board));
    link(&mut board, 7, Link::Nothing);
    assert!(told.due(&live(&board)).is_empty());
    link(&mut board, 7, shows(MAIN));
    assert_eq!(told.due(&live(&board)), [announced(7, MAIN)]);
}

#[test]
fn should_announce_nothing_when_the_session_shown_is_not_listed() {
    let mut board = Switchboard::new();
    terminal(&mut board, 7, shows(FORK));
    assert!(Told::default().due(&live(&board)).is_empty());
}

#[cfg(all(feature = "attention", target_os = "linux"))]
mod window {
    use super::*;
    use switchboard::window_context::agent_ttys;

    #[test]
    fn should_know_every_terminal_showing_a_session_when_resolving_windows() {
        let mut board = two_views_of_a_fork();
        terminal(&mut board, 9, Link::Nothing);
        terminal(&mut board, 10, Link::Unknown);
        assert_eq!(agent_ttys(&live(&board)), [7, 8].into());
    }
}
