//! Paths as Windows writes them: a drive or a share, either separator.
#![cfg(windows)]

use std::{ffi::OsString, path::Path};
use switchboard::{
    Harness,
    config::{config_home_from, resolve_pricing, resolve_task_sources},
    model::events::Usage,
    names::Names,
    pricing::{Route, Session, route},
    process::ProcessKey,
};

const NAMES: &str = r#"{
    "C:\\Users\\a b\\Projects\\sb": {"short": "sb"},
    "D:/work/acme/": {"short": "acme"},
    "\\\\server\\share\\team": {"short": "team"},
    "C:\\Users\\a b\\Projects\\sb\\.worktrees": {"short": "sb-wt"},
    "Projects\\relative": {"short": "relative"},
    "/home/user/no-drive": {"short": "no-drive"}
}"#;

fn short(cwd: &str) -> Option<String> {
    Names::parse(NAMES.as_bytes())
        .resolve(Path::new(cwd))
        .and_then(|name| name.short.clone())
}

#[test]
fn should_name_a_project_when_the_directory_is_written_with_either_separator() {
    assert_eq!(short(r"C:\Users\a b\Projects\sb").as_deref(), Some("sb"));
    assert_eq!(
        short(r"C:\Users\a b\Projects\sb\src\sys").as_deref(),
        Some("sb")
    );
    assert_eq!(short("C:/Users/a b/Projects/sb/src").as_deref(), Some("sb"));
    assert_eq!(short(r"D:\work\acme\web").as_deref(), Some("acme"));
    assert_eq!(short(r"\\server\share\team\docs").as_deref(), Some("team"));
}

#[test]
fn should_prefer_the_longest_directory_when_windows_paths_nest() {
    assert_eq!(
        short(r"C:\Users\a b\Projects\sb\.worktrees\feat\x").as_deref(),
        Some("sb-wt")
    );
}

#[test]
fn should_not_name_a_sibling_or_another_drive_when_only_the_text_agrees() {
    assert_eq!(short(r"C:\Users\a b\Projects\sb-other"), None);
    assert_eq!(short(r"E:\work\acme"), None);
    assert_eq!(short(r"\\server\other\team"), None);
}

#[test]
fn should_skip_a_key_when_it_has_no_drive_or_share() {
    assert_eq!(short(r"C:\Projects\relative"), None);
    assert_eq!(short(r"C:\home\user\no-drive"), None);
    assert_eq!(short(r"\home\user\no-drive"), None);
}

fn usage() -> Usage {
    Usage {
        at: 1,
        key: ProcessKey {
            pid: 1,
            starttime: 1,
            boot: 1,
        }
        .into(),
        session: "s".into(),
        message: "m".into(),
        child: None,
        model: "claude-opus-5-5".into(),
        provider: None,
        tokens: [1, 0, 0, 0],
        cost_micros: None,
    }
}

fn routed(config: &str, cwd: &str) -> Route {
    let billing = resolve_pricing(Some(config)).unwrap().billing;
    let session = Session {
        harness: Some(Harness::Claude),
        cwd: Some(Path::new(cwd)),
        provider: None,
    };
    route(&billing, &session, &usage())
}

#[test]
fn should_bill_by_directory_when_the_config_names_a_windows_path() {
    let config = "billing metered claude C:\\Users\\a\\work\n";
    assert_eq!(routed(config, r"C:\Users\a\work\api"), Route::Metered);
    assert_eq!(routed(config, "C:/Users/a/work"), Route::Metered);
    assert_eq!(routed(config, r"C:\Users\a\workshop"), Route::Plan);
    let slashes = "billing metered claude D:/jobs/client/\n";
    assert_eq!(routed(slashes, r"D:\jobs\client\x"), Route::Metered);
}

#[test]
fn should_refuse_a_billing_directory_when_it_has_no_drive() {
    assert!(resolve_pricing(Some("billing metered claude \\Users\\a\\work\n")).is_err());
    assert!(resolve_pricing(Some("billing metered claude work\n")).is_err());
}

#[test]
fn should_read_a_tasks_line_when_the_path_is_a_windows_path() {
    let text = "tasks queue C:\\run\\queue\\tasks.json\ntasks compose D:/srv/tasks.json\n";
    let got = resolve_task_sources(Some(text)).unwrap();
    let paths: Vec<&str> = got.iter().map(|(_, path)| path.to_str().unwrap()).collect();
    assert_eq!(paths, [r"C:\run\queue\tasks.json", "D:/srv/tasks.json"]);
    assert!(resolve_task_sources(Some("tasks queue run\\tasks.json\n")).is_err());
}

#[test]
fn should_use_the_given_config_home_only_when_it_has_a_drive() {
    let os = |text: &str| Some(OsString::from(text));
    assert_eq!(
        config_home_from(os(r"C:\cfg"), os(r"C:\Users\a")),
        Path::new(r"C:\cfg")
    );
    assert_eq!(
        config_home_from(os(r"\cfg"), os(r"C:\Users\a")),
        Path::new(r"C:\Users\a\.config")
    );
}
