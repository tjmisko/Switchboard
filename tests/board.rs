mod common;

use serde_json::json;
use switchboard::{
    board::{self, Board, Mode},
    present, process,
};

fn chars(text: &str) -> f64 {
    text.chars().count() as f64 * 6.
}

/// One test, because it sets the process-wide state directory.
#[test]
fn should_pick_up_the_mode_file_when_it_changes() {
    let dir = common::scratch(format!("switchboard-board-mode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: the only test in this binary, so nothing else reads the environment.
    unsafe { std::env::set_var("SWITCHBOARD_STATE_DIR", dir.join("state")) };
    let feed = dir.join("live.json");
    let me = process::key_for_pid(std::process::id() as i32).unwrap();
    let view = json!({"version": 1, "publisher_pid": me.pid, "publisher_started": me.starttime,
        "publisher_boot": format!("{:032x}", me.boot), "targets": [
        {"boot":"00000000000000000000000000000001","pid":42,"starttime":100,"title":"proj",
         "project":"proj","agent":"claude","cwd":"/nonexistent/proj","status":1}]});
    std::fs::write(&feed, view.to_string()).unwrap();
    let mut board = Board::new(feed, None, false, Box::new(chars));

    present::set_mode("dots").unwrap();
    assert_eq!(board::current_mode(), Mode::Dots);
    let dots = board.poll(board::current_mode()).expect("first frame");
    assert!(dots.labels.is_empty());
    assert!(board.poll(board::current_mode()).is_none());

    present::set_mode("bars").unwrap();
    assert_eq!(board::current_mode(), Mode::Bars);
    let bars = board
        .poll(board::current_mode())
        .expect("frame after the mode changed");
    assert_eq!(bars.labels.len(), 1);

    // the names from before still work, in the file and on the command line
    std::fs::write(dir.join("state/display-mode"), "chips\n").unwrap();
    assert_eq!(present::mode().unwrap(), "bars");
    std::fs::write(dir.join("state/display-mode"), "circles\n").unwrap();
    assert_eq!(present::mode().unwrap(), "dots");
    assert_eq!(present::set_mode("circles").unwrap(), "dots");
    assert_eq!(present::set_mode("lamps").unwrap(), "labels");
    assert_eq!(board::current_mode(), Mode::Labels);
    assert_eq!(present::set_mode("chips").unwrap(), "bars");
    assert!(present::set_mode("lights").is_err());
    assert_eq!(board::current_mode(), Mode::Bars);

    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(present::set_mode("toggle").unwrap(), "labels");
        assert_eq!(board::current_mode(), Mode::Labels);
        assert!(board.poll(board::current_mode()).is_some());
    }
    assert_eq!(present::set_mode("toggle").unwrap(), "dots");
    assert_eq!(board::current_mode(), Mode::Dots);
    assert!(board.poll(board::current_mode()).is_some());
}
