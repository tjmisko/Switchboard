use switchboard::{
    Harness, Process, Switchboard, journal,
    model::events::{Event, EventKind},
    model::location::Location,
    model::views::{Link, OWN, View},
    process::ProcessKey,
};

fn process(pid: i32, tty: i32) -> Process {
    Process {
        pid,
        ppid: 1,
        tty,
        harness: Harness::Claude,
        cwd: None,
        state: switchboard::sys::ProcState::Sleeping,
        starttime: 1,
        boot: 1,
        parent: None,
    }
}

fn key(pid: i32) -> ProcessKey {
    process(pid, 0).process_key()
}

fn detect(pid: i32, tty: i32, at: i64) -> Event {
    Event {
        at,
        kind: EventKind::ProcessDetect(process(pid, tty)),
    }
}

fn death(pid: i32, at: i64) -> Event {
    Event {
        at,
        kind: EventKind::ProcessDeath(key(pid)),
    }
}

fn own_view(pid: i32, tty: i32) -> View {
    View {
        terminal: key(pid),
        location: Location::Tty(tty),
        link: Link::Agent(key(pid).into()),
        evidence: OWN,
    }
}

fn views(board: &Switchboard) -> Vec<View> {
    board.views().copied().collect()
}

#[test]
fn should_give_an_agent_a_view_of_itself_when_its_process_has_a_tty() {
    let mut board = Switchboard::new();
    assert!(board.apply(detect(1, 7, 1)));
    assert_eq!(views(&board), [own_view(1, 7)]);
    assert_eq!(board.location(key(1).into()), Some(Location::Tty(7)));
}

#[test]
fn should_give_an_agent_no_view_when_its_process_has_no_tty() {
    let mut board = Switchboard::new();
    assert!(board.apply(detect(1, 0, 1)));
    assert_eq!(board.agents().count(), 1);
    assert!(views(&board).is_empty());
    assert_eq!(board.location(key(1).into()), None);
}

#[test]
fn should_keep_one_view_when_the_same_process_is_detected_again() {
    let mut board = Switchboard::new();
    board.apply(detect(1, 7, 1));
    assert!(!board.apply(detect(1, 8, 2)));
    assert_eq!(views(&board), [own_view(1, 7)]);
}

#[test]
fn should_remove_the_view_when_its_process_ends() {
    let mut board = Switchboard::new();
    board.apply(detect(1, 7, 1));
    board.apply(detect(2, 8, 2));
    board.apply(death(1, 3));
    assert_eq!(views(&board), [own_view(2, 8)]);
    assert_eq!(board.location(key(1).into()), None);
}

#[test]
fn should_not_bring_a_view_back_when_an_ended_process_is_detected_again() {
    let mut board = Switchboard::new();
    board.apply(detect(1, 7, 1));
    board.apply(death(1, 2));
    assert!(!board.apply(detect(1, 7, 3)));
    assert!(views(&board).is_empty());
}

#[test]
fn should_rebuild_the_views_when_the_journal_is_replayed() {
    let mut board = Switchboard::new();
    let mut entries = Vec::new();
    for event in [
        detect(1, 7, 1),
        detect(2, 8, 2),
        detect(3, 0, 3),
        death(1, 4),
        detect(4, 7, 5),
    ] {
        journal::apply(&mut board, event, &mut entries);
    }
    let replayed = journal::replay(entries.into_iter().map(|(_, event)| event).collect());
    assert_eq!(views(&replayed), [own_view(2, 8), own_view(4, 7)]);
    assert_eq!(views(&replayed), views(&board));
}
