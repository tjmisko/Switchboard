use serde_json::{Value, json};
use std::path::PathBuf;
use switchboard::{
    adapter,
    harness::Harness,
    model::{
        events::{Action, Event, EventKind, Hook},
        spans::Spans,
        status::Status,
    },
};

mod common;
use common::temp;

fn call(message: &str, id: &str) -> Value {
    json!({"type":"assistant", "message":{"id":message, "content":[
        {"type":"tool_use", "id":id, "name":"Bash", "input":{"command":"true"}}]}})
}

fn result(id: &str) -> Value {
    json!({"type":"user", "message":{"content":[
        {"type":"tool_result", "tool_use_id":id, "is_error":false, "content":"ok"}]}})
}

fn refusal(id: &str) -> Value {
    json!({"type":"user", "toolDenialKind":"automode-blocked", "message":{"content":[
        {"type":"tool_result", "tool_use_id":id, "is_error":true, "content":"denied"}]}})
}

fn asked_later(id: &str) -> Value {
    let mut refusal = refusal(id);
    refusal["toolDenialAskedLater"] = true.into();
    refusal
}

fn reply() -> Value {
    json!({"type":"assistant", "message":{"id":"reply", "content":[{"type":"text", "text":"What's left is to merge."}]}})
}

fn transcript(name: &str, lines: &[Value]) -> PathBuf {
    let path = temp(name).join("session.jsonl");
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(&path, text).unwrap();
    path
}

fn events(payload: &Value, event: &str, at: i64) -> Vec<Event> {
    common::default_config();
    adapter::hook_events(Harness::Claude, payload, event, None, at)
}

fn apply(spans: &mut Spans, events: Vec<Event>) {
    for event in events {
        if let EventKind::Hook(hook) = event.kind {
            spans.apply(&hook, event.at);
        }
    }
}

fn stopped(name: &str, lines: &[Value]) -> Spans {
    let path = transcript(name, lines);
    let mut spans = Spans::default();
    apply(
        &mut spans,
        events(&json!({"session_id":"s"}), "UserPromptSubmit", 10),
    );
    apply(
        &mut spans,
        events(
            &json!({"session_id":"s", "transcript_path":path}),
            "Stop",
            100,
        ),
    );
    spans
}

fn prompted(name: &str) -> Spans {
    let spans = stopped(name, &[call("m1", "a"), asked_later("a"), reply()]);
    assert_eq!(spans.status(), Status::Permission);
    spans
}

#[test]
fn should_need_permission_when_the_turn_ends_on_a_call_claude_code_will_ask_about() {
    prompted("blocked-last");
}

#[test]
fn should_need_permission_when_the_blocked_call_is_not_the_last_of_its_batch() {
    let lines = [
        call("m1", "a"),
        call("m1", "b"),
        asked_later("a"),
        result("b"),
        reply(),
    ];
    assert_eq!(
        stopped("blocked-batch", &lines).status(),
        Status::Permission
    );
}

#[test]
fn should_need_permission_when_a_later_call_of_the_batch_is_written_after_the_refusal() {
    let lines = [
        call("m1", "a"),
        asked_later("a"),
        call("m1", "b"),
        result("b"),
        reply(),
    ];
    assert_eq!(
        stopped("blocked-stream", &lines).status(),
        Status::Permission
    );
}

#[test]
fn should_be_idle_when_claude_code_will_not_ask_about_the_blocked_call() {
    let lines = [call("m1", "a"), refusal("a"), reply()];
    assert_eq!(stopped("blocked-silent", &lines).status(), Status::Idle);
}

#[test]
fn should_be_idle_when_another_call_ran_after_the_blocked_one() {
    let lines = [
        call("m1", "a"),
        asked_later("a"),
        call("m2", "b"),
        result("b"),
        reply(),
    ];
    assert_eq!(stopped("blocked-then-ran", &lines).status(), Status::Idle);
}

#[test]
fn should_be_idle_when_the_block_belongs_to_an_earlier_turn() {
    let prompt = json!({"type":"user", "message":{"content":"never mind"}});
    let lines = [call("m1", "a"), asked_later("a"), reply(), prompt, reply()];
    assert_eq!(stopped("blocked-earlier", &lines).status(), Status::Idle);
}

#[test]
fn should_be_idle_when_the_block_is_in_a_sidechain() {
    let mut refusal = asked_later("a");
    refusal["isSidechain"] = true.into();
    assert_eq!(
        stopped("blocked-sidechain", &[refusal, reply()]).status(),
        Status::Idle
    );
}

#[test]
fn should_find_the_block_when_the_transcript_is_longer_than_the_part_read() {
    let filler = json!({"type":"user", "message":{"content":"x".repeat(700_000)}});
    let lines = [
        filler.clone(),
        filler,
        call("m1", "a"),
        asked_later("a"),
        reply(),
    ];
    assert_eq!(stopped("blocked-long", &lines).status(), Status::Permission);
}

#[test]
fn should_be_idle_when_the_transcript_is_missing() {
    let mut spans = Spans::default();
    let payload = json!({"session_id":"s", "transcript_path":"/nonexistent/session.jsonl"});
    apply(&mut spans, events(&payload, "Stop", 100));
    assert_eq!(spans.status(), Status::Idle);
}

#[test]
fn should_stop_needing_permission_when_the_user_sends_a_prompt() {
    let mut spans = prompted("blocked-prompt");
    apply(
        &mut spans,
        events(&json!({"session_id":"s"}), "UserPromptSubmit", 200),
    );
    assert_eq!(spans.status(), Status::Working);
}

#[test]
fn should_stop_needing_permission_when_the_allowed_call_starts() {
    let mut spans = prompted("blocked-allowed");
    let payload = json!({"session_id":"s", "tool_name":"Bash", "tool_use_id":"b"});
    apply(&mut spans, events(&payload, "PreToolUse", 200));
    assert_eq!(spans.status(), Status::Working);
}

#[test]
fn should_keep_needing_permission_when_a_subagent_calls_a_tool() {
    let mut spans = prompted("blocked-subagent");
    let payload =
        json!({"session_id":"s", "agent_id":"child", "tool_name":"Bash", "tool_use_id":"b"});
    apply(&mut spans, events(&payload, "PreToolUse", 200));
    assert_eq!(spans.status(), Status::Permission);
}

#[test]
fn should_keep_needing_permission_when_the_scanner_reports_the_refused_result_late() {
    let mut spans = prompted("blocked-late-scan");
    let clear = Hook {
        key: None,
        session: "s".into(),
        writer: String::new(),
        correlation: Some("a".into()),
        action: Action::AttentionClear,
        user_input: false,
        label: None,
        tool: None,
        hint: false,
        model: None,
        provider: None,
        agent_type: None,
    };
    spans.apply(&clear, 90);
    assert_eq!(spans.status(), Status::Permission);
}
