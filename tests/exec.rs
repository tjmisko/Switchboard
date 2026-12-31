mod common;

use serde_json::{Value, json};
use std::path::Path;
use switchboard::{
    exec::{Failure, Pick, Place, choices, chosen, environment, parse, parse_list, pick, session},
    present::{Feed, Row, Worktree},
};

fn worktree(root: &str, written: bool) -> Worktree {
    Worktree {
        root: root.into(),
        repo: "/repo/.git".into(),
        subagent: None,
        written,
        read: false,
    }
}

fn picked(start: &str, known: &[Worktree]) -> Pick {
    pick(Path::new(start), &known.iter().collect::<Vec<_>>())
}

#[test]
fn should_read_the_options_when_a_command_follows_them() {
    let request = parse(&["--target", "7", "--dir", "/a", "--", "ls", "--", "--choose"]).unwrap();
    assert_eq!(request.target.as_deref(), Some("7"));
    assert_eq!(request.place, Place::Dir("/a".into()));
    assert_eq!(request.command, ["ls", "--", "--choose"]);
    assert_eq!(parse(&["--", "ls"]).unwrap().place, Place::Auto);
}

#[test]
fn should_refuse_when_the_arguments_are_wrong() {
    for args in [
        &["ls"][..],
        &["--"],
        &["--target", "--"],
        &["--dir", "--", "ls"],
        &["--choose", "--start-dir", "--", "ls"],
        &["--bogus", "--", "ls"],
        &["ls", "--", "ls"],
    ] {
        assert_eq!(parse(args), Err(Failure::Usage), "{args:?}");
    }
}

#[test]
fn should_use_the_worktree_when_the_session_wrote_to_only_one() {
    let known = [worktree("/wt", true), worktree("/repo", false)];
    assert_eq!(picked("/repo", &known), Pick::Dir("/wt".into()));
    let shared = [worktree("/wt", true), worktree("/wt", true)];
    assert_eq!(picked("/repo", &shared), Pick::Dir("/wt".into()));
}

#[test]
fn should_ask_when_no_single_worktree_is_the_answer() {
    let several = [worktree("/a", true), worktree("/b", true)];
    assert_eq!(picked("/repo", &several), Pick::Ask);
    assert_eq!(picked("/repo", &[worktree("/a", false)]), Pick::Ask);
}

#[test]
fn should_use_the_start_directory_when_no_other_worktree_was_used() {
    assert_eq!(picked("/repo/sub", &[]), Pick::Dir("/repo/sub".into()));
    let own = [worktree("/repo", false)];
    assert_eq!(picked("/repo/sub", &own), Pick::Dir("/repo/sub".into()));
}

fn rows(rows: Value) -> Vec<Row> {
    Feed::from_json(&json!({"targets": rows})).rows
}

#[test]
fn should_find_the_session_when_it_is_focused_or_named() {
    let rows = rows(json!([
        {"pid":1, "starttime":5, "boot":"b"},
        {"pid":2, "starttime":6, "boot":"b", "focused":true},
    ]));
    assert_eq!(session(&rows, None).unwrap().pid, Some(2));
    assert_eq!(session(&rows, Some("1")).unwrap().pid, Some(1));
    let selector = "boot:b:pid:1:start:5";
    assert_eq!(session(&rows, Some(selector)).unwrap().pid, Some(1));
    assert!(matches!(session(&rows, Some("9")), Err(Failure::Error(_))));
    assert_eq!(session(&rows[..1], None), Err(Failure::NoSession));
}

#[test]
fn should_refuse_when_the_session_is_remote() {
    let rows = rows(json!([{"pid":1, "remote":true, "selector":"host:x", "focused":true}]));
    assert!(matches!(session(&rows, None), Err(Failure::Error(_))));
}

#[test]
fn should_leave_a_variable_out_when_its_value_is_unknown() {
    let rows = rows(json!([{"pid":1, "starttime":5, "boot":"b", "cwd":"/c", "status":2}]));
    let env = environment(&rows[0], None);
    let names: Vec<_> = env.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "SWITCHBOARD_CWD",
            "SWITCHBOARD_PID",
            "SWITCHBOARD_STATUS",
            "SWITCHBOARD_SELECTOR"
        ]
    );
}

const LIST: &str = "worktree /repo.git\nbare\n\nworktree /repo\nHEAD 1\nbranch refs/heads/main\n\n\
    worktree /wt\nHEAD 2\nbranch refs/heads/feat/x\n\nworktree /loose\nHEAD 3\ndetached\n";

#[test]
fn should_list_the_sessions_worktrees_before_others_when_asking() {
    let listed = parse_list(LIST);
    let mut other = worktree("/wt", true);
    other.subagent = Some("0123456789".into());
    let choices = choices(Path::new("/repo"), &[&other], &listed);
    let labels: Vec<_> = choices.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "/wt  feat/x  written by subagent 01234567",
            "/repo  main  start directory",
            "/loose",
        ]
    );
}

#[test]
fn should_take_a_listed_line_or_a_typed_directory_when_the_picker_answers() {
    let dir = common::temp("exec-typed");
    let choices = choices(Path::new("/repo"), &[], &[]);
    let answer = |text: &str| chosen(&choices, text, dir.parent());
    assert_eq!(answer("/repo  start directory\n"), Ok("/repo".into()));
    assert_eq!(answer(dir.to_str().unwrap()), Ok(dir.clone()));
    let name = dir.file_name().unwrap().to_str().unwrap();
    assert_eq!(answer(&format!("~/{name}\n")), Ok(dir.clone()));
    assert_eq!(answer("\n"), Err(Failure::Cancelled));
    for bad in ["relative", "/nowhere/at/all"] {
        assert!(matches!(answer(bad), Err(Failure::Error(_))), "{bad}");
    }
}

#[cfg(unix)]
mod binary {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        process::{Command, Output},
    };
    use switchboard::process;

    struct Rig {
        root: PathBuf,
        targets: Value,
    }

    impl Rig {
        fn new(name: &str, worktrees: &[(&str, bool)]) -> Rig {
            let root = fs::canonicalize(common::temp(&format!("exec-{name}"))).unwrap();
            for dir in ["start", "a", "b", "with space"] {
                let git = root.join(dir).join(".git");
                fs::create_dir_all(&git).unwrap();
                fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            }
            fs::write(root.join("config"), "").unwrap();
            let used = worktrees.iter().map(|(dir, written)| {
                let dir = root.join(dir);
                json!({"root":dir, "repo":dir.join(".git"), "subagent":null,
                    "last_written":written.then_some(1), "last_read":null, "last_mentioned":1})
            });
            let targets = json!([{"pid":1, "starttime":5, "boot":"b", "focused":true,
                "session":"s1", "agent":"claude", "project":"demo", "status":2,
                "cwd":root.join("start"), "worktrees":used.collect::<Vec<_>>()}]);
            Rig { root, targets }
        }

        fn picker(&self, script: &str) {
            let path = self.root.join("picker.sh");
            fs::write(&path, script).unwrap();
            let line = format!("picker sh {}\n", path.display());
            fs::write(self.root.join("config"), line).unwrap();
        }

        fn run(&self, args: &[&str]) -> Output {
            let me = process::key_for_pid(std::process::id() as i32).unwrap();
            let feed = json!({"v":2, "version":1, "targets":self.targets, "publisher_pid":me.pid,
                "publisher_started":me.starttime, "publisher_boot":format!("{:032x}", me.boot)});
            fs::write(self.root.join("live.json"), feed.to_string()).unwrap();
            Command::new(env!("CARGO_BIN_EXE_switchboard"))
                .arg("exec")
                .args(args)
                .env("SWITCHBOARD_RUNTIME_DIR", &self.root)
                .env("SWITCHBOARD_CONFIG", self.root.join("config"))
                .env("SWITCHBOARD_TRANSCRIPT", "stale")
                .output()
                .unwrap()
        }

        fn pwd(&self, args: &[&str]) -> String {
            let args = [args, &["--", "sh", "-c", "pwd -P"]].concat();
            let output = self.run(&args);
            assert!(output.status.success(), "{output:?}");
            let dir = String::from_utf8(output.stdout).unwrap();
            let dir = dir.trim_end().strip_prefix(self.root.to_str().unwrap());
            dir.unwrap().to_owned()
        }
    }

    #[test]
    fn should_run_in_the_written_worktree_when_there_is_one() {
        let rig = Rig::new("one", &[("a", true), ("b", false)]);
        assert_eq!(rig.pwd(&[]), "/a");
        assert_eq!(rig.pwd(&["--start-dir"]), "/start");
        let b = rig.root.join("b");
        assert_eq!(rig.pwd(&["--dir", b.to_str().unwrap()]), "/b");
    }

    #[test]
    fn should_run_in_the_start_directory_when_the_worktree_was_removed() {
        let rig = Rig::new("removed", &[("a", true)]);
        fs::remove_dir_all(rig.root.join("a")).unwrap();
        assert_eq!(rig.pwd(&[]), "/start");
    }

    #[test]
    fn should_run_where_the_picker_says_when_the_answer_is_unclear() {
        let rig = Rig::new("picker", &[("a", true), ("with space", true)]);
        rig.picker("sed -n 2p");
        assert_eq!(rig.pwd(&[]), "/with space");
        let clear = Rig::new("choose", &[("a", true)]);
        clear.picker("sed -n 2p");
        assert_eq!(clear.pwd(&[]), "/a");
        assert_eq!(clear.pwd(&["--choose"]), "/start");
    }

    #[test]
    fn should_run_nothing_when_the_picker_is_cancelled() {
        let rig = Rig::new("cancel", &[("a", true), ("b", true)]);
        for script in ["exit 1", "cat >/dev/null"] {
            rig.picker(script);
            let output = rig.run(&["--", "echo", "ran"]);
            assert_eq!(output.status.code(), Some(4), "{script}");
            assert!(output.stdout.is_empty());
        }
    }

    #[test]
    fn should_pass_arguments_unchanged_when_they_hold_shell_text() {
        let rig = Rig::new("args", &[]);
        let args = ["$HOME", "a b", "'q'", "\"", "*", ""];
        let output = rig.run(&[&["--", "printf", "[%s]"][..], &args].concat());
        let want: String = args.iter().map(|arg| format!("[{arg}]")).collect();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), want);
    }

    #[test]
    fn should_describe_the_session_when_the_command_reads_its_environment() {
        let rig = Rig::new("env", &[("a", true)]);
        let output = rig.run(&["--", "env"]);
        let text = String::from_utf8(output.stdout).unwrap();
        let has = |line: String| assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        has(format!("SWITCHBOARD_WORKTREE={}/a", rig.root.display()));
        has(format!("SWITCHBOARD_CWD={}/start", rig.root.display()));
        has("SWITCHBOARD_PROJECT=demo".into());
        has("SWITCHBOARD_SESSION_ID=s1".into());
        has("SWITCHBOARD_HARNESS=claude".into());
        assert!(!text.contains("SWITCHBOARD_TRANSCRIPT"));
    }

    #[test]
    fn should_exit_with_the_reason_when_it_cannot_run() {
        let mut rig = Rig::new("codes", &[]);
        assert_eq!(rig.run(&["echo"]).status.code(), Some(2));
        assert_eq!(
            rig.run(&["--", "sh", "-c", "exit 9"]).status.code(),
            Some(9)
        );
        assert_eq!(rig.run(&["--", "no-such-program"]).status.code(), Some(1));
        rig.targets[0]["focused"] = false.into();
        let output = rig.run(&["--", "echo", "ran"]);
        assert_eq!(output.status.code(), Some(3));
        assert!(output.stdout.is_empty());
    }
}
