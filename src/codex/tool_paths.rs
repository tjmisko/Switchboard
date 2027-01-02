//! Paths named by Codex tool calls.

use crate::{
    model::worktrees::Touch,
    worktrees::{Paths, When},
};
use serde_json::Value;

const FILE_LINES: [&str; 4] = [
    "*** Add File: ",
    "*** Update File: ",
    "*** Delete File: ",
    "*** Move to: ",
];

pub fn tool_paths(payload: &Value, when: When) -> Paths {
    let set = |name: &str| payload[name].as_bool() == Some(true);
    if set("tool_target_is_remote") || set("review_only") {
        return Paths::default();
    }
    let command = payload["tool_input"]["command"].as_str();
    match (when, payload["tool_name"].as_str()) {
        // On a shell call cwd is the directory the command runs in, not the session's.
        (When::Start, Some("Bash")) => Paths {
            dirs: payload["cwd"]
                .as_str()
                .map(str::to_owned)
                .into_iter()
                .collect(),
            command: command.map(str::to_owned),
            ..Paths::default()
        },
        (When::Done, Some("apply_patch")) => Paths {
            files: command.map(patched).unwrap_or_default(),
            ..Paths::default()
        },
        _ => Paths::default(),
    }
}

fn patched(patch: &str) -> Vec<(String, Touch)> {
    patch
        .lines()
        .filter_map(|line| FILE_LINES.iter().find_map(|mark| line.strip_prefix(mark)))
        .map(|path| (path.trim().to_owned(), Touch::Write))
        .filter(|(path, _)| !path.is_empty())
        .collect()
}
