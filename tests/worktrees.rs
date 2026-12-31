mod common;

use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use switchboard::{
    Harness, Process, Switchboard, adapter, journal,
    model::events::{Event, EventKind, WorktreesUsed},
    model::live::LiveView,
    model::spans::Spans,
    model::worktrees::{PER_WRITER, Touch, Used, Worktree},
    process::ProcessKey,
    wire,
};

fn git(dir: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
}

struct Repo {
    main: PathBuf,
    linked: PathBuf,
}

fn repo(name: &str) -> Repo {
    let dir = fs::canonicalize(common::temp(&format!("worktrees-{name}"))).unwrap();
    let main = dir.join("main");
    fs::create_dir_all(main.join("src")).unwrap();
    git(&main, &["init", "-q"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "first"]);
    git(&main, &["worktree", "add", "-q", "../linked"]);
    Repo {
        linked: dir.join("linked"),
        main,
    }
}

fn used(harness: Harness, event: &str, payload: &Value) -> Vec<(PathBuf, PathBuf, Touch)> {
    common::default_config();
    adapter::hook_events(harness, payload, event, None, 10)
        .into_iter()
        .filter_map(|event| {
            let back = wire::decode(&wire::encode(&event).unwrap()).unwrap();
            assert_eq!(format!("{event:?}"), format!("{back:?}"));
            match event.kind {
                EventKind::WorktreesUsed(w) => Some(w.used),
                _ => None,
            }
        })
        .flatten()
        .map(|used| (used.root, used.repo, used.touch))
        .collect()
}

fn call(tool: &str, cwd: &Path, input: Value) -> Value {
    json!({"session_id":"s", "tool_name":tool, "tool_use_id":"c", "cwd":cwd, "tool_input":input})
}

fn touches(harness: Harness, event: &str, payload: &Value) -> Vec<(PathBuf, Touch)> {
    let used = used(harness, event, payload).into_iter();
    used.map(|(root, _, touch)| (root, touch)).collect()
}

#[test]
fn should_find_the_linked_worktree_and_its_repo_when_a_file_is_written_in_it() {
    let Repo { main, linked } = repo("linked");
    let file = linked.join("new/dir/a.rs");
    let found = used(
        Harness::Claude,
        "ToolEnd",
        &call("Write", &main, json!({"file_path":file, "content":"x"})),
    );
    assert_eq!(found, [(linked, main.join(".git"), Touch::Write)]);
}

#[test]
fn should_tell_reads_from_writes_when_a_file_tool_finishes() {
    let Repo { main, .. } = repo("reads");
    let file = main.join("src/a.rs");
    for (tool, input, touch) in [
        ("Read", json!({"file_path":file}), Touch::Read),
        ("Edit", json!({"file_path":file}), Touch::Write),
        ("NotebookEdit", json!({"notebook_path":file}), Touch::Write),
        ("Grep", json!({"pattern":"x", "path":main}), Touch::Read),
    ] {
        let found = touches(Harness::Claude, "ToolEnd", &call(tool, &main, input));
        assert_eq!(found, [(main.clone(), touch)], "{tool}");
    }
}

#[test]
fn should_count_no_write_when_an_edit_has_not_succeeded() {
    let Repo { main, .. } = repo("denied");
    let edit = call("Edit", &main, json!({"file_path":main.join("a.rs")}));
    for event in [
        "ToolStart",
        "ToolFailed",
        "ApprovalDenied",
        "AttentionClear",
    ] {
        assert!(touches(Harness::Claude, event, &edit).is_empty(), "{event}");
    }
}

#[test]
fn should_count_a_write_when_an_older_install_reports_post_tool_use() {
    let Repo { main, .. } = repo("older");
    let mut edit = call("Edit", &main, json!({"file_path":main.join("a.rs")}));
    edit["hook_event_name"] = "PostToolUse".into();
    let found = touches(Harness::Claude, "AttentionClear", &edit);
    assert_eq!(found, [(main, Touch::Write)]);
}

#[test]
fn should_mention_each_worktree_when_a_command_changes_directory() {
    let Repo { main, linked } = repo("command");
    let command = json!({"command":"cd ../linked && git -C ../main status"});
    let call = call("Bash", &main, command);
    let found = touches(Harness::Claude, "ToolStart", &call);
    assert_eq!(found, [(linked, Touch::Mention), (main, Touch::Mention)]);
    assert!(touches(Harness::Claude, "ToolEnd", &call).is_empty());
}

#[test]
fn should_find_nothing_when_the_worktree_is_not_there_yet() {
    let Repo { main, .. } = repo("missing");
    let command = json!({"command":"git worktree add .wt/x && cd .wt/x && ls"});
    let found = touches(Harness::Claude, "ToolStart", &call("Bash", &main, command));
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn should_take_the_nearest_repo_when_a_submodule_is_inside_another() {
    let Repo { main, linked } = repo("submodule");
    let source = linked.to_str().unwrap();
    git(&main, &["submodule", "--quiet", "add", source, "sub"]);
    let file = json!({"file_path":main.join("sub/a.rs")});
    let found = used(Harness::Claude, "ToolEnd", &call("Edit", &main, file));
    let own = main.join(".git/modules/sub");
    assert_eq!(found, [(main.join("sub"), own, Touch::Write)]);
}

#[test]
fn should_find_nothing_when_git_is_absent_or_broken() {
    let Repo { main, linked } = repo("broken");
    let plain = main.parent().unwrap().join("plain");
    fs::create_dir_all(plain.join(".git")).unwrap();
    fs::remove_dir_all(main.join(".git/worktrees")).unwrap();
    for dir in [plain, linked] {
        let edit = call("Edit", &main, json!({"file_path":dir.join("a.rs")}));
        let found = touches(Harness::Claude, "ToolEnd", &edit);
        assert!(!found.iter().any(|(root, _)| *root == dir), "{found:?}");
    }
}

#[cfg(unix)]
#[test]
fn should_name_the_real_root_when_a_path_goes_through_a_link() {
    let Repo { main, .. } = repo("symlink");
    let alias = main.parent().unwrap().join("alias");
    std::os::unix::fs::symlink(&main, &alias).unwrap();
    let edit = call("Edit", &main, json!({"file_path":alias.join("src/a.rs")}));
    let found = touches(Harness::Claude, "ToolEnd", &edit);
    assert_eq!(found, [(main, Touch::Write)]);
}

#[test]
fn should_find_every_worktree_when_a_codex_patch_spans_repos() {
    let Repo { main, linked } = repo("patch");
    let other = repo("patch-other").main;
    let patch = format!(
        "*** Begin Patch\n*** Update File: src/a.rs\n@@\n+*** Add File: /nowhere/x\n\
         *** Add File: ../linked/b.rs\n+x\n*** Delete File: {}\n*** End Patch\n",
        other.join("c.rs").display()
    );
    let call = call("apply_patch", &main, json!({"command":patch}));
    let found = touches(Harness::Codex, "ToolEnd", &call);
    let want = [main, linked, other].map(|root| (root, Touch::Write));
    assert_eq!(found, want);
}

#[test]
fn should_mention_the_directory_of_the_call_when_codex_runs_a_command() {
    let Repo { main, linked } = repo("codex-shell");
    let command = json!({"command":"cargo test; cd ../main"});
    let mut shell = call("Bash", &linked, command);
    let found = touches(Harness::Codex, "ToolStart", &shell);
    assert_eq!(found, [(linked, Touch::Mention), (main, Touch::Mention)]);
    for flag in ["tool_target_is_remote", "review_only"] {
        shell[flag] = true.into();
        assert!(touches(Harness::Codex, "ToolStart", &shell).is_empty());
        shell[flag] = false.into();
    }
}

#[test]
fn should_send_no_command_text_when_a_worktree_is_reported() {
    common::default_config();
    let Repo { main, linked } = repo("private");
    let command = format!("cd {} && PRIVATE=1 run", linked.display());
    let payload = call("Bash", &main, json!({"command":command}));
    for event in adapter::hook_events(Harness::Claude, &payload, "ToolStart", None, 10) {
        let bytes = wire::encode(&event).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("PRIVATE"));
    }
}

fn key(pid: i32) -> ProcessKey {
    ProcessKey {
        pid,
        starttime: 7,
        boot: 1,
    }
}

fn detect(pid: i32) -> Event {
    Event {
        at: 1,
        kind: EventKind::ProcessDetect(Process {
            pid,
            ppid: 1,
            tty: pid,
            harness: Harness::Claude,
            cwd: Some("/start".into()),
            state: switchboard::sys::ProcState::Sleeping,
            starttime: 7,
            boot: 1,
            parent: None,
        }),
    }
}

fn start(pid: i32, session: &str, at: i64) -> Event {
    Event {
        at,
        kind: EventKind::SessionStart {
            key: key(pid).into(),
            session: session.into(),
        },
    }
}

fn touch(writer: &str, root: &str, touch: Touch, at: i64) -> Event {
    Event {
        at,
        kind: EventKind::WorktreesUsed(WorktreesUsed {
            session: "s".into(),
            writer: writer.into(),
            used: vec![Used {
                root: root.into(),
                repo: "/repo/.git".into(),
                touch,
            }],
        }),
    }
}

fn board() -> Switchboard {
    let mut board = Switchboard::new();
    board.apply(detect(1));
    board.apply(start(1, "s", 2));
    board
}

fn roots(board: &Switchboard, session: &str) -> Vec<(String, String)> {
    let row = |w: Worktree| (w.root.display().to_string(), w.writer);
    board.worktrees(session).into_iter().map(row).collect()
}

#[test]
fn should_rank_writes_above_reads_and_mentions_when_worktrees_are_listed() {
    let mut board = board();
    board.apply(touch("", "/written", Touch::Write, 10));
    board.apply(touch("", "/written-later", Touch::Write, 20));
    board.apply(touch("child", "/read", Touch::Read, 30));
    board.apply(touch("", "/mentioned", Touch::Mention, 40));
    let want = [
        ("/written-later", ""),
        ("/written", ""),
        ("/read", "child"),
        ("/mentioned", ""),
    ];
    assert_eq!(
        roots(&board, "s"),
        want.map(|(root, writer)| (root.to_owned(), writer.to_owned()))
    );
}

#[test]
fn should_publish_worktrees_beside_the_start_directory_when_an_agent_uses_one() {
    let mut board = board();
    board.apply(touch("child", "/wt", Touch::Write, 10));
    let view = LiveView::new(&board, 1, 20).json();
    let target = &view["targets"][0];
    assert_eq!(target["cwd"], "/start");
    assert_eq!(
        target["worktrees"],
        json!([{"root":"/wt", "repo":"/repo/.git", "subagent":"child",
            "last_written":10, "last_read":null, "last_mentioned":null}])
    );
}

#[test]
fn should_leave_the_status_alone_when_a_worktree_arrives() {
    let mut board = board();
    let spans = |board: &Switchboard| -> String {
        let status = |spans: &Spans| format!("{:?}", spans.status());
        board.agents().map(|a| status(&a.spans)).collect()
    };
    let before = spans(&board);
    board.apply(touch("unknown", "/wt", Touch::Write, 999_999));
    assert_eq!(spans(&board), before);
}

#[test]
fn should_start_empty_when_the_process_begins_a_new_session() {
    let mut board = board();
    board.apply(touch("", "/wt", Touch::Write, 10));
    board.apply(start(1, "next", 20));
    assert!(roots(&board, "next").is_empty());
    assert_eq!(roots(&board, "s").len(), 1);
}

#[test]
fn should_keep_its_worktrees_when_another_process_resumes_the_session() {
    let mut board = board();
    board.apply(touch("", "/wt", Touch::Write, 10));
    board.apply(Event {
        at: 20,
        kind: EventKind::ProcessDeath(key(1)),
    });
    board.apply(detect(2));
    board.apply(start(2, "s", 30));
    let view = LiveView::new(&board, 1, 40).json();
    assert_eq!(view["targets"][0]["pid"], 2);
    assert_eq!(view["targets"][0]["worktrees"][0]["root"], "/wt");
}

#[test]
fn should_forget_worktrees_when_their_session_is_long_over() {
    let mut board = board();
    board.apply(touch("", "/wt", Touch::Write, 10));
    board.apply(Event {
        at: 20,
        kind: EventKind::ProcessDeath(key(1)),
    });
    board.prune(1_000);
    board.prune(1_000);
    assert!(roots(&board, "s").is_empty());
}

#[test]
fn should_drop_the_least_recent_when_an_agent_uses_too_many() {
    let mut board = board();
    board.apply(touch("child", "/child", Touch::Mention, 1));
    for n in 0..=PER_WRITER {
        board.apply(touch("", &format!("/{n}"), Touch::Mention, 10 + n as i64));
    }
    let roots = roots(&board, "s");
    assert_eq!(roots.len(), PER_WRITER + 1);
    assert!(!roots.iter().any(|(root, _)| root == "/0"));
    assert!(roots.iter().any(|(root, _)| root == "/child"));
}

#[test]
fn should_journal_only_changes_when_the_same_worktree_repeats() {
    let mut board = board();
    let mut entries = Vec::new();
    let mut send = |event| journal::apply(&mut board, event, &mut entries);
    assert!(send(touch("", "/a", Touch::Write, 1_000)));
    assert!(!send(touch("", "/a", Touch::Write, 2_000)));
    assert!(send(touch("", "/b", Touch::Write, 3_000)));
    assert!(send(touch("", "/a", Touch::Write, 4_000)));
    assert!(send(touch("", "/a", Touch::Write, 60_000)));
    assert_eq!(entries.len(), 4);
    assert!(
        entries
            .iter()
            .all(|(owner, _)| *owner == Some(key(1).into()))
    );
}

#[test]
fn should_record_every_worktree_when_one_call_uses_two() {
    let mut board = board();
    let used = ["/a", "/b"].map(|root| Used {
        root: root.into(),
        repo: root.into(),
        touch: Touch::Write,
    });
    board.apply(Event {
        at: 10,
        kind: EventKind::WorktreesUsed(WorktreesUsed {
            session: "s".into(),
            writer: String::new(),
            used: used.to_vec(),
        }),
    });
    assert_eq!(roots(&board, "s").len(), 2);
}

#[cfg(unix)]
mod binary {
    use super::*;
    use std::{io::Write, os::unix::net::UnixDatagram, process::Stdio, time::Duration};

    #[test]
    fn should_send_the_worktree_when_the_hook_reads_a_large_payload() {
        let Repo { main, linked } = repo("binary");
        let runtime = common::temp("worktrees-run");
        let socket = UnixDatagram::bind(runtime.join("hooks.sock")).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut payload = call("Write", &main, json!({"file_path":linked.join("a.rs")}));
        payload["tool_input"]["content"] = "x".repeat(200_000).into();
        let mut hook = Command::new(env!("CARGO_BIN_EXE_switchboard-hook"))
            .args(["claude", "ToolEnd"])
            .env("SWITCHBOARD_RUNTIME_DIR", &runtime)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = hook.stdin.take().unwrap();
        stdin.write_all(payload.to_string().as_bytes()).unwrap();
        drop(stdin);
        assert!(hook.wait().unwrap().success());
        let mut bytes = vec![0; wire::MAX_RECORD + 1];
        let mut next = || {
            let n = socket.recv(&mut bytes).unwrap();
            wire::decode(&bytes[..n]).unwrap().kind
        };
        assert!(matches!(next(), EventKind::Hook(_)));
        let EventKind::WorktreesUsed(sent) = next() else {
            panic!("no worktree sent");
        };
        assert_eq!(sent.used[0].root, linked);
    }
}
