//! Single Waybar module that `switchboard bar` prints.

use crate::bar::format::waybar::escape;
use crate::model::status::Status;
use crate::present::Feed;

pub fn bar(feed: &Feed) -> String {
    let shown = || {
        feed.rows
            .iter()
            .filter(|row| row.windowless_since.is_none())
    };
    let live = || shown().filter(|row| !row.suspended);
    let attention = live()
        .filter(|row| row.status == Status::Permission)
        .count();
    let working = live().filter(|row| row.status.is_working()).count();
    serde_json::json!({"text": format!("{} agents · {} working · {} attention", shown().count(), working, attention),
        "class": if attention > 0 { "attention" } else { "normal" },
        "tooltip": escape(&shown().map(|row| format!("{} · {}", row.title, row.project)).collect::<Vec<_>>().join("\n")) })
    .to_string()
}
