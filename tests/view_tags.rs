use std::sync::Mutex;
use switchboard::{
    claude::tags::{PaneNow, Screen, Tagged, round, title_sequence},
    model::location::Location,
    process::ProcessKey,
};
use tokio::sync::mpsc;

#[derive(Default)]
struct Fake {
    panes: Mutex<Vec<PaneNow>>,
    writes: Mutex<Vec<String>>,
    // The ttys that receive what is written to the session.
    showing: Vec<i32>,
    // The session's own program replaces each title at once.
    replaced: bool,
    changes: Mutex<Option<mpsc::Receiver<(String, String)>>>,
    changed: Option<mpsc::Sender<(String, String)>>,
    dead: bool,
    // How many more times the panes can be read.
    reads: Option<Mutex<usize>>,
}

impl Screen for Fake {
    async fn write(&self, _worker: ProcessKey, title: &str) -> bool {
        if self.dead {
            return false;
        }
        self.writes.lock().unwrap().push(title.into());
        for pane in self.panes.lock().unwrap().iter_mut() {
            let Location::Tty(tty) = pane.location;
            if !self.showing.contains(&tty) {
                continue;
            }
            if let Some(changed) = &self.changed {
                changed
                    .try_send((pane.window.clone(), title.into()))
                    .unwrap();
            }
            pane.title = if self.replaced { "newer" } else { title }.into();
        }
        true
    }

    async fn panes(&self) -> Option<Vec<PaneNow>> {
        if let Some(reads) = &self.reads {
            let mut left = reads.lock().unwrap();
            *left = left.checked_sub(1)?;
        }
        Some(self.panes.lock().unwrap().clone())
    }

    async fn changes(&self) -> Option<mpsc::Receiver<(String, String)>> {
        self.changes.lock().unwrap().take()
    }
}

fn key(pid: i32) -> ProcessKey {
    ProcessKey {
        pid,
        starttime: 1,
        boot: 1,
    }
}

fn pane(tty: i32, window: &str, title: &str) -> PaneNow {
    PaneNow {
        location: Location::Tty(tty),
        window: window.into(),
        title: title.into(),
        shared: false,
    }
}

fn fake(panes: Vec<PaneNow>, showing: &[i32]) -> Fake {
    Fake {
        panes: Mutex::new(panes),
        showing: showing.to_vec(),
        ..Default::default()
    }
}

async fn ask(screen: &Fake) -> Vec<(i32, i32)> {
    ask_about(screen, Some("the name")).await
}

async fn ask_about(screen: &Fake, name: Option<&str>) -> Vec<(i32, i32)> {
    let workers = [Tagged {
        worker: key(9),
        name: name.map(str::to_owned),
    }];
    let terminals = [1, 2, 3].map(|tty| (key(tty), Location::Tty(tty)));
    let mut seen: Vec<_> = round(screen, &workers, &terminals)
        .await
        .iter()
        .map(|(terminal, worker)| (terminal.pid, worker.pid))
        .collect();
    seen.sort_unstable();
    seen
}

fn writes(screen: &Fake) -> Vec<String> {
    screen.writes.lock().unwrap().clone()
}

#[tokio::test]
async fn should_find_both_terminals_and_put_the_old_title_back_when_they_show_one_session() {
    let panes = vec![
        pane(1, "w1", "old title"),
        pane(2, "w2", "old title"),
        pane(3, "w3", "other"),
    ];
    let screen = fake(panes, &[1, 2]);
    assert_eq!(ask(&screen).await, [(1, 9), (2, 9)]);
    let writes = writes(&screen);
    assert_eq!(writes.len(), 2);
    assert!(writes[0].starts_with("sb-tag-"));
    assert_eq!(writes[1], "old title");
    assert!(screen.panes.lock().unwrap()[2].title == "other");
}

#[tokio::test]
async fn should_see_the_tag_and_leave_the_title_when_the_session_replaced_it_at_once() {
    let (changed, changes) = mpsc::channel(8);
    let mut screen = fake(vec![pane(1, "w1", "old")], &[1]);
    screen.replaced = true;
    screen.changed = Some(changed);
    screen.changes = Mutex::new(Some(changes));
    assert_eq!(ask(&screen).await, [(1, 9)]);
    assert_eq!(writes(&screen).len(), 1);
}

#[tokio::test]
async fn should_write_the_sessions_name_when_no_terminal_showed_the_tag() {
    let screen = fake(vec![pane(1, "w1", "other")], &[]);
    assert!(ask(&screen).await.is_empty());
    assert_eq!(writes(&screen)[1..], ["the name"]);
}

#[tokio::test]
async fn should_place_nothing_when_a_window_title_covers_several_panes() {
    let (changed, changes) = mpsc::channel(8);
    let mut panes = vec![pane(1, "w1", "old"), pane(2, "w1", "old")];
    for pane in &mut panes {
        pane.shared = true;
    }
    let mut screen = fake(panes, &[1, 2]);
    screen.changed = Some(changed);
    screen.changes = Mutex::new(Some(changes));
    assert!(ask(&screen).await.is_empty());
    assert!(writes(&screen).is_empty());
}

#[tokio::test]
async fn should_write_no_tag_when_titles_cannot_be_read_back() {
    for panes in [
        Vec::new(),
        vec![pane(1, "w1", "")],
        vec![pane(77, "w1", "not a session's terminal")],
    ] {
        let screen = fake(panes, &[1]);
        assert!(ask(&screen).await.is_empty());
        assert!(writes(&screen).is_empty());
    }
    let mut screen = fake(vec![pane(1, "w1", "old")], &[1]);
    screen.reads = Some(Mutex::new(0));
    assert!(ask(&screen).await.is_empty());
    assert!(writes(&screen).is_empty());
}

#[tokio::test]
async fn should_put_the_old_title_back_when_the_last_look_at_the_panes_fails() {
    let (changed, changes) = mpsc::channel(8);
    let mut screen = fake(vec![pane(1, "w1", "old")], &[1]);
    screen.changed = Some(changed);
    screen.changes = Mutex::new(Some(changes));
    screen.reads = Some(Mutex::new(1));
    assert_eq!(ask(&screen).await, [(1, 9)]);
    assert_eq!(writes(&screen)[1..], ["old"]);
}

#[tokio::test]
async fn should_never_write_a_blank_title_when_the_session_has_no_name() {
    for name in [None, Some(""), Some(" \u{7}")] {
        let screen = fake(vec![pane(1, "w1", "other")], &[]);
        assert!(ask_about(&screen, name).await.is_empty());
        let writes = writes(&screen);
        assert_eq!(writes.len(), 2);
        assert!(writes.iter().all(|title| !title.trim().is_empty()));
        assert!(!writes[1].contains("sb-tag-"));
    }
}

#[tokio::test]
async fn should_give_up_at_once_when_the_session_has_no_tty() {
    let mut screen = fake(vec![pane(1, "w1", "old")], &[1]);
    screen.dead = true;
    assert!(ask(&screen).await.is_empty());
    assert!(writes(&screen).is_empty());
}

#[test]
fn should_drop_control_characters_when_a_title_is_written_back() {
    assert_eq!(
        title_sequence("a\x1b]52;c;x\x07b\u{9c}c\n"),
        b"\x1b]2;a]52;c;xbc\x07"
    );
    let long = title_sequence(&"x".repeat(5_000));
    assert_eq!(long.len(), 256 + 5);
}
