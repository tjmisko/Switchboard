//! Reads the file Claude Code keeps for each running process.

use crate::harness::attachable_id;
use crate::process::ProcessKey;
use crate::transcript::safe_id;
use serde_json::Value;
use std::path::Path;

const MAX_BYTES: usize = 65536;

pub(crate) fn object(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path)
        .ok()
        .filter(|bytes| bytes.len() <= MAX_BYTES)?;
    serde_json::from_slice(&bytes).ok().filter(Value::is_object)
}

pub(crate) fn owner(record: &Value, boot: u128) -> Option<ProcessKey> {
    Some(ProcessKey {
        pid: i32::try_from(record["pid"].as_i64()?).ok()?,
        starttime: record["procStart"].as_str()?.parse().ok()?,
        boot,
    })
}

pub(crate) fn background(record: &Value) -> bool {
    record["kind"] == "bg"
}

pub(crate) fn attach_id(record: &Value) -> Option<String> {
    let id = record["jobId"].as_str().filter(|id| attachable_id(id))?;
    background(record).then(|| id.to_owned())
}

pub(crate) fn record(dir: &Path, key: ProcessKey) -> Option<Value> {
    let record = object(&dir.join(format!("{}.json", key.pid)))?;
    let same = record["pid"].as_i64() == Some(key.pid.into())
        && record["procStart"].as_str() == Some(&key.starttime.to_string());
    same.then_some(record)
}

pub(crate) fn parked_job(record: &Value) -> Option<&str> {
    record["parkedJobId"].as_str().filter(|job| !job.is_empty())
}

pub(crate) fn parked(record: &Value) -> bool {
    parked_job(record).is_some()
}

pub(crate) fn session(record: &Value) -> Option<&str> {
    record["sessionId"].as_str().filter(|id| safe_id(id))
}

// Claude does not promise this file's layout, so anything unexpected names no parent.
pub(crate) fn forked_from(jobs: &Path, job: &str, session: &str) -> Option<String> {
    let state = object(&jobs.join(job).join("state.json"))?;
    let parent = state["forkParentSessionId"]
        .as_str()
        .filter(|id| safe_id(id))?;
    (state["forkSessionId"] == session).then(|| parent.to_owned())
}

// A worker with no readable file may be a spare that has only just started.
pub fn idle_worker(dir: &Path, key: ProcessKey) -> bool {
    !record(dir, key).is_some_and(|record| in_use(&record))
}

pub(crate) fn in_use(record: &Value) -> bool {
    matches!(record["spare"], Value::Null | Value::Bool(false))
}
