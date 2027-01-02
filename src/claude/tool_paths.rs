//! Paths named by Claude Code tool calls.

use crate::{
    model::worktrees::Touch,
    worktrees::{Paths, When},
};
use serde_json::Value;

pub fn tool_paths(payload: &Value, when: When) -> Paths {
    let input = &payload["tool_input"];
    let tool = payload["tool_name"].as_str().unwrap_or_default();
    let (field, touch) = match (when, tool) {
        // cwd is the directory before the command here, and the one after it in PostToolUse.
        (When::Start, "Bash") => {
            return Paths {
                command: input["command"].as_str().map(str::to_owned),
                ..Paths::default()
            };
        }
        (When::Done, "Edit" | "MultiEdit" | "Write") => ("file_path", Touch::Write),
        (When::Done, "NotebookEdit") => ("notebook_path", Touch::Write),
        (When::Done, "Read") => ("file_path", Touch::Read),
        (When::Done, "Grep" | "Glob") => ("path", Touch::Read),
        _ => return Paths::default(),
    };
    let file = input[field].as_str().filter(|path| !path.is_empty());
    Paths {
        files: file
            .map(|path| (path.to_owned(), touch))
            .into_iter()
            .collect(),
        ..Paths::default()
    }
}
