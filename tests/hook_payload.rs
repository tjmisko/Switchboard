use serde_json::json;
use switchboard::hook::payload;

#[test]
fn should_keep_the_event_when_the_payload_is_large() {
    let big = "x".repeat(300_000);
    let payload = json!({
        "session_id":"s", "tool_name":"Write", "tool_use_id":"c", "background_tasks":[{"id":"b"}],
        "tool_input":{"file_path":"/a", "content":big},
        "tool_response":{"status":"async_launched", "agentId":"a1", "file":{"content":big}, "n":1},
    });
    let read = payload::read(payload.to_string().as_bytes()).unwrap();
    assert_eq!(
        read,
        json!({
            "session_id":"s", "tool_name":"Write", "tool_use_id":"c", "background_tasks":[{"id":"b"}],
            "tool_input":{"file_path":"/a"},
            "tool_response":{"status":"async_launched", "agentId":"a1"},
        })
    );
}

#[test]
fn should_accept_any_shape_when_a_tool_answers_with_one() {
    for value in [
        "null",
        "\"text\"",
        "[1,{\"a\":[]}]",
        "-1",
        "1",
        "1.5",
        "true",
        "{}",
    ] {
        let text = format!(r#"{{"session_id":"s","tool_response":{value},"tool_input":{value}}}"#);
        let read = payload::read(text.as_bytes()).unwrap();
        assert_eq!(read["session_id"], "s", "{value}");
    }
    for bad in ["", "[]", "{", "{\"a\":1} x"] {
        assert!(payload::read(bad.as_bytes()).is_none(), "{bad}");
    }
}
