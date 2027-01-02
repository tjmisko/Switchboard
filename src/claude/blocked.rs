//! Finds the blocked call that Claude Code asks about when a turn ends.

use crate::transcript::{raw_lines, safe_id};
use serde_json::Value;
use std::path::Path;

// Claude Code puts this in a refusal only when it will ask the user about the call.
const WILL_ASK: &str = "when your turn ends, Claude Code shows them the last call you made, if it was blocked, and asks them about it";
const TAIL: u64 = 1024 * 1024;

pub fn pending_call(transcript: &Path) -> Option<String> {
    let len = std::fs::metadata(transcript).ok()?.len();
    let mut blocked = None;
    let mut batch = Value::Null;
    raw_lines(transcript, len.saturating_sub(TAIL), |value| {
        if value["isSidechain"] == true {
            return;
        }
        let content = &value["message"]["content"];
        let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
        match value["type"].as_str() {
            Some("assistant") => {
                let id = &value["message"]["id"];
                if blocks.iter().any(|block| block["type"] == "tool_use") && *id != batch {
                    batch = id.clone();
                    blocked = None;
                }
            }
            Some("user") => {
                if content.is_string() || blocks.iter().any(|block| block["type"] == "text") {
                    blocked = None;
                }
                for block in blocks.iter().filter(|block| will_ask(block)) {
                    blocked = block["tool_use_id"]
                        .as_str()
                        .filter(|id| safe_id(id))
                        .map(str::to_owned);
                }
            }
            _ => {}
        }
    });
    blocked
}

fn will_ask(block: &Value) -> bool {
    if block["type"] != "tool_result" || block["is_error"] != true {
        return false;
    }
    block["content"]
        .as_str()
        .or_else(|| block["content"][0]["text"].as_str())
        .is_some_and(|text| text.contains(WILL_ASK))
}
