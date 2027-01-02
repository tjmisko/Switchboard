use serde_json::{Value, json};
use switchboard::{
    Harness, Process, Switchboard,
    bar::{Bar, Format, card::Card, card::Missing, format::waybar},
    model::events::{Event, EventKind, Place},
    model::live::LiveView,
    model::location::Location,
    model::views::Link,
    nav::{choose, windowless},
    present::{self, Cell, Feed, Projects, Shape, WINDOWLESS_DELAY_MS, next_change},
    process::ProcessKey,
    sys::ProcState,
    utils::watch_body,
};

const ONE: i32 = 101;
const TWO: i32 = 102;
const A: i32 = 201;
const B: i32 = 202;
const NOW: i64 = 100_000;

fn key(pid: i32) -> ProcessKey {
    ProcessKey {
        pid,
        starttime: 7,
        boot: 1,
    }
}

fn process(pid: i32, tty: i32, harness: Harness) -> Process {
    Process {
        pid,
        ppid: 1,
        tty,
        harness,
        cwd: Some("/work/demo".into()),
        state: ProcState::Sleeping,
        starttime: 7,
        boot: 1,
        parent: None,
    }
}

fn place(workspace: i64) -> Place {
    Place {
        workspace,
        x: 0,
        y: 0,
        tab: 0,
        col: 0,
        row: 0,
    }
}

fn link(board: &mut Switchboard, terminal: i32, link: Link, at: i64) {
    board.apply(Event {
        at,
        kind: EventKind::ViewLinked {
            terminal: key(terminal),
            link,
            evidence: "test",
        },
    });
}

fn shows(pid: i32) -> Link {
    Link::Agent(key(pid).into())
}

// Two terminals whose own sessions are parked, and two background sessions.
fn board() -> Switchboard {
    let mut board = Switchboard::new();
    for (pid, tty) in [(ONE, ONE), (TWO, TWO), (A, 0), (B, 0)] {
        board.apply(Event {
            at: 0,
            kind: EventKind::ProcessDetect(process(pid, tty, Harness::Claude)),
        });
    }
    for pid in [ONE, TWO] {
        board.apply(Event {
            at: 0,
            kind: EventKind::AgentHidden {
                key: key(pid).into(),
                hidden: true,
            },
        });
    }
    board.apply(Event {
        at: 0,
        kind: EventKind::Placement(
            [(ONE, 1), (TWO, 2)]
                .map(|(tty, workspace)| (Location::Tty(tty), place(workspace)))
                .into(),
        ),
    });
    board
}

fn feed(board: &Switchboard) -> Feed {
    Feed::from_json(&LiveView::new(board, 1, 1).json())
}

fn cells(feed: &Feed, now: i64) -> Vec<Cell> {
    present::cells(feed, &Projects::default(), now)
}

fn shapes(board: &Switchboard, now: i64) -> Vec<(i64, Shape)> {
    cells(&feed(board), now)
        .iter()
        .map(|cell| (cell.pid.unwrap(), cell.shape))
        .collect()
}

fn row(pid: i64, fields: Value) -> Value {
    let mut row = json!({"boot": "01", "pid": pid, "starttime": 7, "project": "demo",
        "title": format!("task {pid}"), "agent": "claude", "cwd": "", "status": 1});
    for (name, value) in fields.as_object().unwrap() {
        row[name] = value.clone();
    }
    row
}

fn tray() -> Feed {
    Feed::from_json(&json!({"version": 1,
        "targets": [
            row(1, json!({"windowless_since": 0, "attachable": "ab12", "status": 3})),
            row(2, json!({"windowless_since": 0, "attachable": null})),
            row(3, json!({"workspace": 1})),
            row(4, json!({"workspace": 3})),
        ],
        "listings": [{"selector": "boot:01:pid:9:start:7", "pid": 9, "workspace": 2, "since": 0}],
    }))
}

fn draw(format: Format, slot: Option<usize>) -> String {
    let feed = tray();
    Bar { format, slot }.draw(&feed, &cells(&feed, NOW), true, "bars")
}

#[test]
fn should_keep_the_chip_in_its_place_for_two_seconds_when_a_session_leaves_the_screen() {
    let mut board = board();
    link(&mut board, ONE, shows(A), 10);
    link(&mut board, TWO, shows(B), 10);
    let chips = [(201, Shape::Chip), (202, Shape::Chip)];
    assert_eq!(shapes(&board, NOW), chips);

    link(&mut board, ONE, Link::Nothing, 1_000);
    assert_eq!(shapes(&board, 1_000), chips);
    assert_eq!(shapes(&board, 1_000 + WINDOWLESS_DELAY_MS - 1), chips);
    assert_eq!(
        shapes(&board, 1_000 + WINDOWLESS_DELAY_MS),
        [
            (101, Shape::Listing),
            (202, Shape::Chip),
            (201, Shape::Circle)
        ]
    );
}

#[test]
fn should_start_the_delay_again_when_the_session_was_on_screen_in_between() {
    let mut board = board();
    link(&mut board, ONE, shows(A), 10);
    link(&mut board, ONE, Link::Nothing, 1_000);
    link(&mut board, ONE, shows(A), 2_000);
    assert_eq!(feed(&board).rows[0].windowless_since, None);
    link(&mut board, ONE, Link::Nothing, 2_500);
    assert_eq!(feed(&board).rows[0].windowless_since, Some(2_500));
}

#[test]
fn should_stay_a_chip_when_another_terminal_still_shows_the_session() {
    let mut board = board();
    link(&mut board, ONE, shows(A), 10);
    link(&mut board, TWO, shows(A), 10);
    link(&mut board, ONE, Link::Nothing, 20);
    assert_eq!(
        shapes(&board, NOW),
        [
            (101, Shape::Listing),
            (201, Shape::Chip),
            (202, Shape::Circle)
        ]
    );
}

#[test]
fn should_show_a_circle_and_no_listing_when_the_link_is_unknown() {
    let board = board();
    assert_eq!(
        shapes(&board, NOW),
        [(201, Shape::Circle), (202, Shape::Circle)]
    );
}

#[test]
fn should_show_a_circle_with_no_click_when_its_own_terminal_shows_another_session() {
    let mut board = Switchboard::new();
    for (pid, tty) in [(ONE, ONE), (A, 0)] {
        board.apply(Event {
            at: 0,
            kind: EventKind::ProcessDetect(process(pid, tty, Harness::Claude)),
        });
    }
    link(&mut board, ONE, shows(A), 10);
    let drawn: Vec<_> = cells(&feed(&board), NOW)
        .iter()
        .map(|cell| (cell.pid.unwrap(), cell.shape, cell.clickable))
        .collect();
    assert_eq!(
        drawn,
        [(201, Shape::Chip, true), (101, Shape::Circle, false)]
    );
    link(&mut board, ONE, shows(ONE), 20);
    assert_eq!(
        shapes(&board, NOW),
        [(101, Shape::Chip), (201, Shape::Circle)]
    );
}

#[test]
fn should_start_as_a_chip_when_a_spare_worker_takes_a_session() {
    let mut board = board();
    let hide = |hidden| EventKind::AgentHidden {
        key: key(A).into(),
        hidden,
    };
    for (at, hidden) in [(1, true), (5_000, false)] {
        board.apply(Event {
            at,
            kind: hide(hidden),
        });
    }
    assert_eq!(feed(&board).rows[0].windowless_since, Some(5_000));
    assert_eq!(shapes(&board, 5_100)[0], (201, Shape::Chip));
}

#[test]
fn should_agree_with_navigation_when_a_row_is_drawn_as_a_circle() {
    let mut board = board();
    link(&mut board, ONE, shows(A), 10);
    let view = LiveView::new(&board, 1, 1);
    for cell in cells(&feed(&board), NOW) {
        let pid = cell.pid.unwrap() as i32;
        let chosen = choose(&view, None, &format!("focus {}", cell.selector));
        let opened = windowless::find(&view, &cell.selector, NOW);
        match cell.shape {
            Shape::Chip => assert_eq!((chosen, opened), (Some(key(pid).into()), None)),
            Shape::Circle => assert!(chosen.is_none() && opened.is_some()),
            Shape::Listing => unreachable!(),
        }
    }
}

#[test]
fn should_drop_the_listing_when_its_terminal_closes() {
    let mut board = board();
    link(&mut board, ONE, Link::Nothing, 10);
    assert_eq!(feed(&board).listings.len(), 1);
    board.apply(Event {
        at: 20,
        kind: EventKind::ProcessDeath(key(ONE)),
    });
    assert!(feed(&board).listings.is_empty());
}

#[test]
fn should_publish_the_listing_and_no_workspace_for_the_session_when_it_has_no_window() {
    let mut board = board();
    link(&mut board, ONE, shows(A), 10);
    link(&mut board, ONE, Link::Nothing, 20);
    let json = LiveView::new(&board, 1, 1).json();
    let boot = format!("{:032x}", 1);
    assert_eq!(
        json["listings"],
        json!([{"pid": ONE, "starttime": 7, "boot": boot, "tty": ONE, "workspace": 1, "since": 20,
            "selector": format!("boot:{boot}:pid:{ONE}:start:7")}])
    );
    let row = &json["targets"][0];
    assert_eq!(
        (&row["pid"], &row["windowless_since"]),
        (&json!(A), &json!(20))
    );
    assert!(row["workspace"].is_null());
    assert_eq!(row["navigable"], false);
}

#[test]
fn should_keep_the_chip_when_a_row_has_no_location_for_another_reason() {
    let mut board = Switchboard::new();
    let source = switchboard::harness::Source::parse("robot").unwrap();
    for kind in [
        EventKind::ReportedDetect {
            source,
            serial: 5,
            cwd: None,
        },
        EventKind::ProcessDetect(process(7, 0, Harness::Codex)),
    ] {
        board.apply(Event { at: 0, kind });
    }
    let feed = feed(&board);
    assert_eq!(feed.rows.len(), 2);
    for cell in cells(&feed, NOW) {
        assert_eq!((cell.shape, cell.clickable), (Shape::Chip, true));
    }
    let remote = json!({"remote": true, "host": "box", "selector": "host:box:x",
        "windowless_since": 0, "attachable": "ab12"});
    let remote = Feed::from_json(&json!({"targets": [row(1, remote)]}));
    assert_eq!(cells(&remote, NOW)[0].shape, Shape::Chip);
}

#[test]
fn should_draw_circles_last_and_listings_by_workspace_when_building_cells() {
    let found: Vec<_> = cells(&tray(), NOW)
        .iter()
        .map(|cell| (cell.pid.unwrap(), cell.shape, cell.clickable))
        .collect();
    assert_eq!(
        found,
        [
            (3, Shape::Chip, true),
            (9, Shape::Listing, true),
            (4, Shape::Chip, true),
            (1, Shape::Circle, true),
            (2, Shape::Circle, false),
        ]
    );
}

#[test]
fn should_give_the_next_settling_time_when_something_is_waiting() {
    let feed = Feed::from_json(&json!({"targets": [
        row(1, json!({"windowless_since": 500})),
        row(2, json!({"windowless_since": 900})),
        row(3, json!({"windowless_since": 100, "parent": {"pid": 1}})),
    ], "listings": [{"selector": "x", "since": 700}]}));
    assert_eq!(next_change(&feed, 1_000), Some(2_500));
    assert_eq!(next_change(&feed, 2_500), Some(2_700));
    assert_eq!(next_change(&feed, 2_700), Some(2_900));
    assert_eq!(next_change(&feed, 2_900), None);
    // A clock set back does not hold a chip for longer.
    assert_eq!(next_change(&feed, 50), None);
}

#[test]
fn should_name_the_shape_and_count_only_sessions_when_the_format_is_json() {
    let board: Value = serde_json::from_str(&draw(Format::Json, None)).unwrap();
    assert_eq!(
        (&board["count"], &board["attention"]),
        (&json!(4), &json!(1))
    );
    let sessions = board["sessions"].as_array().unwrap();
    let field = |name: &str| sessions.iter().map(|s| s[name].clone()).collect::<Vec<_>>();
    assert_eq!(
        field("shape"),
        ["chip", "listing", "chip", "circle", "circle"]
    );
    assert_eq!(field("clickable"), [true, true, true, true, false]);
    assert!(sessions[1]["status"].is_null());
    assert_eq!(sessions[3]["status"], "permission");
}

#[test]
fn should_mark_circles_and_leave_the_listing_bare_when_the_format_is_text() {
    assert_eq!(
        draw(Format::Text, None),
        "demo Task 3 (working)  session list  demo Task 4 (working)  \
         \u{25cb} demo Task 1 (permission)  \u{25cb} demo Task 2 (working)"
    );
}

#[test]
fn should_leave_out_the_click_when_a_polybar_circle_cannot_be_attached() {
    assert_eq!(
        draw(Format::Polybar, Some(1)),
        r"%{A1:switchboard focus boot\:01\:pid\:9\:start\:7:}%{F#9399b2}session list%{F-}%{A}"
    );
    assert_eq!(
        draw(Format::Polybar, Some(3)),
        "%{A1:switchboard focus boot\\:01\\:pid\\:1\\:start\\:7:}%{F#f38ba8}\u{25cb}%{F-} demo Task 1%{A}"
    );
    assert_eq!(
        draw(Format::Polybar, Some(4)),
        "%{F#a6e3a1}\u{25cb}%{F-} demo Task 2"
    );
}

#[test]
fn should_class_the_slots_and_keep_the_hover_when_the_format_is_waybar() {
    let slots = waybar::slots(&cells(&tray(), NOW), 1400.);
    let slot = |index: usize| -> Value { serde_json::from_str(&slots[index]).unwrap() };
    assert_eq!(slot(1)["class"], json!(["unknown", "listing"]));
    assert_eq!(slot(1)["tooltip"], "session list");
    assert_eq!(slot(3)["class"], json!(["permission", "circle"]));
    assert_eq!(
        slot(3)["text"],
        "<span foreground='#f38ba8'>\u{25cf}</span>"
    );
    assert!(slot(3)["tooltip"].as_str().unwrap().contains("Task 1"));
    assert_eq!(slot(0)["class"], json!(["working"]));
}

#[test]
fn should_list_the_session_in_its_card_but_no_status_for_a_listing_when_hovering() {
    let cells = cells(&tray(), NOW);
    assert_eq!(Card::of(&cells[1], Missing::Drop).lines.len(), 1);
    assert_eq!(Card::of(&cells[4], Missing::Drop).lines.len(), 4);
}

#[test]
fn should_mark_circles_when_watching_in_a_terminal() {
    let body = watch_body(&cells(&tray(), NOW));
    let lines: Vec<_> = body.lines().collect();
    assert!(lines[0].starts_with("  working"), "{body}");
    assert!(lines[1].contains("session list") && !lines[1].contains("unknown"));
    assert!(lines[3].starts_with("\u{25cb} permission"), "{body}");
}
