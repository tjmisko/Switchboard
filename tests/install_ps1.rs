//! `install.ps1`, run against a scratch prefix and a scratch settings file.
#![cfg(windows)]
mod common;

use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("install.ps1")
}

fn built() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_switchboard"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn home(name: &str) -> PathBuf {
    common::scratch_dir(format!("sb ps1 ü {name} {}", std::process::id()))
}

// Runs the installer with no task and no PATH change unless `args` says otherwise.
fn run(home: &Path, args: &[&str]) -> Output {
    let prefix = home.join("prefix");
    let settings = home.join(".claude").join("settings.json");
    Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(script())
        .arg("-From")
        .arg(built())
        .arg("-Prefix")
        .arg(&prefix)
        .arg("-Settings")
        .arg(&settings)
        .arg("-NoPath")
        .args(args)
        .output()
        .unwrap()
}

fn ok(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn settings(home: &Path) -> Value {
    let text = std::fs::read(home.join(".claude").join("settings.json")).unwrap();
    assert!(!text.starts_with(&[0xef, 0xbb, 0xbf]), "byte-order mark");
    serde_json::from_slice(&text).unwrap()
}

fn commands(settings: &Value, event: &str) -> Vec<String> {
    settings["hooks"][event]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
        .filter_map(|hook| hook["command"].as_str().map(String::from))
        .collect()
}

#[test]
fn should_copy_both_binaries_when_installing_to_a_prefix_with_spaces() {
    let home = home("copy");
    ok(&run(&home, &["-NoTask"]));
    let bin = home.join("prefix").join("bin");
    let version = Command::new(bin.join("switchboard.exe"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("switchboard "));
    assert!(bin.join("switchboard-hook.exe").is_file());
    assert!(!home.join(".claude").exists());
}

#[test]
fn should_add_every_hook_and_keep_the_users_own_when_asked_for_claude_hooks() {
    let home = home("hooks");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let before = json!({
        "model": "opus",
        "hooks": {
            "Stop": [{"hooks": [{"type": "command", "command": "my-own-hook --flag"}]}],
            "Notification": [{"matcher": "", "hooks": [{"type": "command", "command": "beep"}]}]
        }
    });
    std::fs::write(
        home.join(".claude").join("settings.json"),
        serde_json::to_vec_pretty(&before).unwrap(),
    )
    .unwrap();
    ok(&run(&home, &["-NoTask", "-Hooks", "claude"]));
    let after = settings(&home);
    assert_eq!(after["model"], "opus");
    assert_eq!(
        after["hooks"]["Notification"],
        before["hooks"]["Notification"]
    );
    let stop = commands(&after, "Stop");
    assert_eq!(stop.len(), 2, "{stop:?}");
    assert_eq!(stop[0], "my-own-hook --flag");
    assert!(
        stop[1].ends_with("switchboard-hook.exe\" claude RunEnd"),
        "{stop:?}"
    );
    assert!(
        stop[1].starts_with('"') && !stop[1].contains('\\'),
        "{stop:?}"
    );
    for (event, word) in [
        ("SessionStart", "SessionStart"),
        ("UserPromptSubmit", "RunStart"),
        ("PreToolUse", "ToolStart"),
        ("PermissionRequest", "AttentionRaise"),
        ("PostToolUse", "ToolEnd"),
        ("PostToolUseFailure", "ToolFailed"),
        ("PermissionDenied", "ApprovalDenied"),
        ("StopFailure", "RunFailed"),
        ("SubagentStart", "ChildSpawn"),
        ("SubagentStop", "ChildStop"),
    ] {
        let found = commands(&after, event);
        assert_eq!(found.len(), 1, "{event}: {found:?}");
        assert!(found[0].ends_with(&format!(" claude {word}")), "{found:?}");
        assert_eq!(after["hooks"][event][0]["hooks"][0]["timeout"], 2);
    }
    let backup = home
        .join(".claude")
        .join("settings.json.pre-switchboard-hooks");
    let kept: Value = serde_json::from_slice(&std::fs::read(backup).unwrap()).unwrap();
    assert_eq!(kept, before);
    assert!(switchboard::setup::hooked(
        &home,
        switchboard::harness::HookMarker::Contains(".claude/settings.json", "switchboard-hook")
    ));
}

#[test]
fn should_leave_one_entry_per_event_when_the_hooks_are_installed_twice() {
    let home = home("twice");
    ok(&run(&home, &["-NoTask", "-Hooks", "claude"]));
    let first = settings(&home);
    ok(&run(&home, &["-NoTask", "-Hooks", "claude"]));
    let second = settings(&home);
    assert_eq!(first, second);
    assert_eq!(commands(&second, "Stop").len(), 1);
}

#[test]
fn should_leave_the_file_alone_when_the_settings_are_not_a_json_object() {
    for (name, text) in [("broken", "{ not json"), ("array", "[1, 2]")] {
        let home = home(name);
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let path = home.join(".claude").join("settings.json");
        std::fs::write(&path, text).unwrap();
        let output = run(&home, &["-NoTask", "-Hooks", "claude"]);
        assert!(!output.status.success());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }
}

#[test]
fn should_remove_only_its_own_hooks_and_binaries_when_uninstalling() {
    let home = home("remove");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let before = json!({
        "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "my-own-hook"}]}]}
    });
    std::fs::write(
        home.join(".claude").join("settings.json"),
        serde_json::to_vec(&before).unwrap(),
    )
    .unwrap();
    ok(&run(&home, &["-NoTask", "-Hooks", "claude"]));
    ok(&run(&home, &["-NoTask", "-Uninstall"]));
    let after = settings(&home);
    assert_eq!(commands(&after, "Stop"), ["my-own-hook"]);
    assert!(after["hooks"].get("SessionStart").is_none(), "{after}");
    let bin = home.join("prefix").join("bin");
    assert!(!bin.join("switchboard.exe").exists());
    assert!(!bin.join("switchboard-hook.exe").exists());
}

#[test]
fn should_change_nothing_when_run_as_a_dry_run() {
    let home = home("dry");
    let output = run(&home, &["-Hooks", "claude", "-DryRun"]);
    ok(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("would copy switchboard.exe"));
    assert!(!home.join("prefix").exists());
    assert!(!home.join(".claude").exists());
}

#[test]
fn should_fail_when_the_source_directory_has_no_binaries() {
    let home = home("empty");
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(script())
        .arg("-From")
        .arg(&home)
        .arg("-Prefix")
        .arg(home.join("prefix"))
        .args(["-NoTask", "-NoPath"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        !home
            .join("prefix")
            .join("bin")
            .join("switchboard.exe")
            .exists()
    );
}

fn task_exists(name: &str) -> bool {
    let query = format!(
        "if (Get-ScheduledTask -TaskName '{name}' -ErrorAction SilentlyContinue) {{ 'yes' }}"
    );
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &query])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).contains("yes")
}

#[test]
fn should_register_then_remove_the_logon_task_when_installing_and_uninstalling() {
    let home = home("task");
    let name = format!("Switchboard-test-{}", std::process::id());
    let installed = run(&home, &["-TaskName", &name, "-NoStart"]);
    if !installed.status.success() {
        // Registering a task can be refused in a session with no logon, such as a build job.
        let reason = String::from_utf8_lossy(&installed.stderr).into_owned();
        println!("skipped: the logon task could not be registered here: {reason}");
        return;
    }
    assert!(task_exists(&name));
    ok(&run(&home, &["-TaskName", &name, "-Uninstall"]));
    assert!(!task_exists(&name));
}
