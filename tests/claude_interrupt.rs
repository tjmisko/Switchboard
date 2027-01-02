mod common;

use std::{
    io::Write,
    path::{Path, PathBuf},
};
use switchboard::{
    Harness, Process, Switchboard,
    model::{
        events::{Action, Event, EventKind, Hook},
        live::LiveView,
        status::Status,
    },
    process::ProcessKey,
    scan::Scanner,
};

const INTERRUPTED: &str = "[Request interrupted by user]";
const INTERRUPTED_TOOL: &str = "[Request interrupted by user for tool use]";

struct Session {
    dir: PathBuf,
    transcript: PathBuf,
    key: ProcessKey,
    board: Switchboard,
    scanner: Scanner,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap()
        .to_rfc3339()
}

fn text_row(at: i64, text: &str) -> serde_json::Value {
    serde_json::json!({"type": "user", "timestamp": time(at),
        "message": {"role": "user", "content": [{"type": "text", "text": text}]}})
}

fn append(path: &Path, rows: &[serde_json::Value]) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for row in rows {
        writeln!(file, "{row}").unwrap();
    }
}

impl Session {
    fn working(tag: &str) -> Session {
        let dir = common::scratch(format!(
            "switchboard-interrupt-{tag}-{}",
            std::process::id()
        ));
        let project = dir.join("-tmp-project");
        std::fs::create_dir_all(project.join("session/subagents")).unwrap();
        let transcript = project.join("session.jsonl");
        append(&transcript, &[text_row(900, "run the build")]);
        let process = Process {
            pid: 42,
            ppid: 1,
            tty: 1,
            harness: Harness::Claude,
            cwd: Some("/tmp/project".into()),
            state: switchboard::sys::ProcState::Sleeping,
            starttime: 1,
            boot: 1,
            parent: None,
        };
        let key = process.process_key();
        let mut board = Switchboard::new();
        board.apply(Event {
            at: 1,
            kind: EventKind::ProcessDetect(process),
        });
        let mut session = Session {
            dir,
            transcript,
            key,
            board,
            scanner: Scanner::default(),
        };
        session.hook(Action::RunStart, None, 1_000);
        session.scan(1_100);
        assert_eq!(session.status(), Status::Working);
        session
    }

    fn hook(&mut self, action: Action, call: Option<&str>, at: i64) {
        self.board.apply(Event {
            at,
            kind: EventKind::Hook(Hook {
                key: Some(self.key.into()),
                session: "session".into(),
                writer: String::new(),
                correlation: call.map(str::to_owned),
                action,
                user_input: false,
                label: None,
                tool: call.map(|_| "Bash".into()),
                hint: false,
                model: None,
                provider: None,
                agent_type: None,
            }),
        });
    }

    fn scan(&mut self, at: i64) {
        let view = LiveView::new(&self.board, 1, at);
        for event in self.scanner.scan(&self.dir, &view.targets, at) {
            self.board.apply(event);
        }
    }

    fn status(&self) -> Status {
        self.board.agents().next().unwrap().spans.status()
    }
}

#[test]
fn should_go_idle_when_a_tool_call_is_interrupted_and_no_hook_or_title_says_so() {
    let mut session = Session::working("tool");
    session.hook(Action::ToolStart, Some("call"), 2_000);
    let call = serde_json::json!({"type": "assistant", "timestamp": time(2_000),
        "message": {"content": [{"type": "tool_use", "id": "call", "name": "Bash",
            "input": {"command": "sleep 60"}}], "stop_reason": "tool_use"}});
    let result = serde_json::json!({"type": "user", "timestamp": time(3_000),
        "message": {"content": [{"type": "tool_result", "tool_use_id": "call", "content": ""}]}});
    append(&session.transcript, &[call, result]);
    session.scan(3_100);
    assert_eq!(session.status(), Status::Working);
    append(&session.transcript, &[text_row(3_200, INTERRUPTED_TOOL)]);
    session.scan(4_000);
    assert_eq!(session.status(), Status::Idle);
    let spans = &session.board.agents().next().unwrap().spans;
    assert_eq!(spans.idle_since, Some(3_200));
}

#[test]
fn should_go_idle_when_the_reply_is_interrupted_between_tool_calls() {
    let mut session = Session::working("reply");
    append(&session.transcript, &[text_row(3_000, INTERRUPTED)]);
    session.scan(4_000);
    assert_eq!(session.status(), Status::Idle);
}

#[test]
fn should_go_idle_when_a_permission_request_is_interrupted() {
    let mut session = Session::working("permission");
    session.hook(Action::AttentionRaise, Some("call"), 2_000);
    assert_eq!(session.status(), Status::Permission);
    append(&session.transcript, &[text_row(3_000, INTERRUPTED_TOOL)]);
    session.scan(4_000);
    assert_eq!(session.status(), Status::Idle);
}

#[test]
fn should_go_idle_when_the_interrupt_is_written_while_the_scan_runs() {
    let mut session = Session::working("during");
    append(&session.transcript, &[text_row(4_005, INTERRUPTED)]);
    session.scan(4_000);
    assert_eq!(session.status(), Status::Idle);
}

#[test]
fn should_stay_working_when_a_new_prompt_followed_the_interrupt_before_the_scan() {
    let mut session = Session::working("prompted");
    append(&session.transcript, &[text_row(3_000, INTERRUPTED)]);
    session.hook(Action::RunStart, None, 3_500);
    session.scan(4_000);
    assert_eq!(session.status(), Status::Working);
}

#[test]
fn should_stay_working_when_the_text_is_not_claudes_own_interrupt_mark() {
    let mut session = Session::working("quoted");
    let typed = serde_json::json!({"type": "user", "timestamp": time(3_000),
        "message": {"content": INTERRUPTED}});
    let quoted = text_row(3_000, &format!("why does it print {INTERRUPTED}?"));
    let mut reply = text_row(3_000, INTERRUPTED);
    reply["type"] = "assistant".into();
    let mut sidechain = text_row(3_000, INTERRUPTED);
    sidechain["isSidechain"] = true.into();
    let mut undated = text_row(3_000, INTERRUPTED);
    undated["timestamp"] = "soon".into();
    append(
        &session.transcript,
        &[typed, quoted, reply, sidechain, undated],
    );
    session.scan(4_000);
    assert_eq!(session.status(), Status::Working);
}

#[test]
fn should_stay_working_when_only_a_subagent_was_interrupted() {
    let mut session = Session::working("subagent");
    let child = session
        .dir
        .join("-tmp-project/session/subagents/agent-child.jsonl");
    append(&child, &[text_row(3_000, INTERRUPTED)]);
    session.scan(4_000);
    assert_eq!(session.status(), Status::Working);
}
