use serde_json::json;
use std::io::{Read, repeat};
use switchboard::hook::payload;

#[test]
fn should_read_the_whole_payload_when_it_is_large() {
    let payload = json!({
        "session_id":"s", "tool_name":"Write",
        "tool_input":{"file_path":"/a", "content":"x".repeat(300_000)},
        "tool_response":{"status":"async_launched", "agentId":"a1"},
    });
    let read = payload::read(payload.to_string().as_bytes()).unwrap();
    assert_eq!(read, payload);
}

#[test]
fn should_read_nothing_when_the_payload_is_not_json() {
    for bad in ["", "{", "{\"a\":1} x"] {
        assert!(payload::read(bad.as_bytes()).is_none(), "{bad}");
    }
}

#[test]
fn should_read_the_input_to_its_end_when_it_is_over_the_limit() {
    let mut input = repeat(b' ').take((64 << 20) + 10);
    assert!(payload::read(&mut input).is_none());
    assert_eq!(input.limit(), 0);
}
