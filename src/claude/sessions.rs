//! Reads the file Claude Code keeps for each running process.

use crate::process::ProcessKey;
use serde_json::Value;
use std::path::Path;

const MAX_BYTES: usize = 65536;

pub(crate) fn record(dir: &Path, key: ProcessKey) -> Option<Value> {
    let bytes = std::fs::read(dir.join(format!("{}.json", key.pid)))
        .ok()
        .filter(|bytes| bytes.len() <= MAX_BYTES)?;
    let record: Value = serde_json::from_slice(&bytes).ok()?;
    let same = record["pid"].as_i64() == Some(key.pid.into())
        && record["procStart"].as_str() == Some(&key.starttime.to_string());
    same.then_some(record)
}

pub(crate) fn parked(record: &Value) -> bool {
    record["parkedJobId"]
        .as_str()
        .is_some_and(|job| !job.is_empty())
}

// A worker with no readable file may be a spare that has only just started.
pub fn idle_worker(dir: &Path, key: ProcessKey) -> bool {
    !record(dir, key)
        .is_some_and(|record| matches!(record["spare"], Value::Null | Value::Bool(false)))
}
