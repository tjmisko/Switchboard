//! Finds the blocked call that Claude Code asks about when a turn ends.

use crate::transcript::{raw_lines, safe_id};
use serde_json::Value;
use std::path::Path;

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
                // Claude Code sets this on a refusal it will ask the user about.
                if value["toolDenialAskedLater"] == true {
                    blocked = blocks
                        .iter()
                        .filter(|block| block["type"] == "tool_result")
                        .filter_map(|block| block["tool_use_id"].as_str())
                        .find(|id| safe_id(id))
                        .map(str::to_owned);
                }
            }
            _ => {}
        }
    });
    blocked
}
