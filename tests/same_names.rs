use serde_json::{Value, json};
use switchboard::present::{self, Feed, Projects};

fn labels_of(feed: &Value) -> Vec<String> {
    present::cells(&Feed::from_json(feed), &Projects::default(), 0)
        .into_iter()
        .map(|cell| cell.label)
        .collect()
}

fn labels(rows: &[Value]) -> Vec<String> {
    labels_of(&json!({"targets": rows}))
}

fn row(pid: i64, project: &str, title: &str, session: Option<&str>) -> Value {
    json!({"boot": "01", "pid": pid, "starttime": 7, "project": project, "title": title,
        "agent": "claude", "cwd": "", "status": 1, "session": session})
}

#[test]
fn should_add_a_short_id_only_to_the_labels_that_collide_when_sessions_share_a_name() {
    assert_eq!(
        labels(&[
            row(1, "demo", "Fix it", Some("ab12cd34-1")),
            row(2, "demo", "Other", Some("ab12cd34-2")),
            row(3, "demo", "fix it", Some("ef56ab78-3")),
            row(4, "server", "Fix it", Some("ab12cd34-4")),
        ]),
        [
            "demo ab12 Fix It",
            "demo Other",
            "demo ef56 Fix It",
            "server Fix It"
        ]
    );
}

#[test]
fn should_use_the_end_of_the_id_when_the_starts_are_the_same() {
    assert_eq!(
        labels(&[
            row(1, "demo", "claude", Some("0199a3f2-aaaa")),
            row(2, "demo", "claude", Some("0199a3f2-bbbb")),
        ]),
        ["demo aaaa", "demo bbbb"]
    );
}

#[test]
fn should_use_the_pid_when_a_session_has_no_id_or_shares_it() {
    for [first, second] in [[None, Some("ab12cd34")], [Some("same"), Some("same")]] {
        assert_eq!(
            labels(&[
                row(11, "demo", "claude", first),
                row(12, "demo", "claude", second),
            ]),
            ["demo 11", "demo 12"],
            "{first:?}"
        );
    }
}

#[test]
fn should_leave_the_label_alone_when_only_a_nested_row_or_a_session_list_matches() {
    let mut nested = row(2, "demo", "claude", Some("ef56"));
    nested["parent"] = json!({"pid": 1});
    let list = |pid: i64| json!({"selector": format!("s{pid}"), "pid": pid, "since": -9_000});
    let feed = json!({
        "targets": [row(1, "demo", "claude", Some("ab12")), nested],
        "listings": [list(8), list(9)],
    });
    assert_eq!(labels_of(&feed), ["demo", "session list", "session list"]);
}

#[test]
fn should_keep_the_id_in_view_when_long_labels_are_cut() {
    let title = "A long task title here";
    let labels = labels(&[
        row(1, "demo", title, Some("ab12cd34")),
        row(2, "demo", title, Some("ef56ab78")),
    ]);
    let cut = present::fit(&labels, 250.);
    assert!(
        cut[0].starts_with("demo ab12") && cut[0] != labels[0],
        "{cut:?}"
    );
    assert!(cut[1].starts_with("demo ef56"), "{cut:?}");
}
