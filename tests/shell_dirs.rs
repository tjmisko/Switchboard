use std::path::{Path, PathBuf};
use switchboard::shell_dirs::{Context, shell_dirs};

fn dirs_with(command: &str, base: Option<&str>, missing: &[&str]) -> Vec<String> {
    let context = Context {
        base: base.map(Path::new),
        home: Some(Path::new("/home/user")),
        env: &|name| (name == "WORK").then(|| "/work".to_owned()),
        is_dir: &|path| !missing.iter().any(|gone| path == Path::new(gone)),
    };
    let dirs: Vec<PathBuf> = shell_dirs(command, &context);
    let text = |dir: &PathBuf| dir.display().to_string().replace('\\', "/");
    dirs.iter().map(text).collect()
}

fn dirs(command: &str) -> Vec<String> {
    dirs_with(command, Some("/repo"), &[])
}

#[test]
fn should_name_the_target_when_a_command_changes_directory() {
    for (command, want) in [
        ("cd /a && cargo test", vec!["/a"]),
        ("cd sub && ls", vec!["/repo/sub"]),
        ("cd ../other", vec!["/repo/../other"]),
        ("cd ~/x; ls", vec!["/home/user/x"]),
        ("cd ~", vec!["/home/user"]),
        ("cd", vec!["/home/user"]),
        ("cd -P -- /a", vec!["/a"]),
        ("pushd /a", vec!["/a"]),
        ("cd /a 2>/dev/null || exit 1", vec!["/a"]),
        ("cd /a&&ls", vec!["/a"]),
        ("if cd /a; then ls; fi", vec!["/a"]),
        ("ls\ncd /a\nls", vec!["/a"]),
        ("ls /a", vec![]),
        ("echo cd /a", vec![]),
        ("", vec![]),
    ] {
        assert_eq!(dirs(command), want, "{command}");
    }
}

#[test]
fn should_follow_each_step_when_a_command_changes_directory_twice() {
    assert_eq!(
        dirs("cd /a && cd b && git -C c status"),
        ["/a", "/a/b", "/a/b/c"]
    );
    assert_eq!(dirs("cd /a; cd -; cd x"), ["/a", "/repo", "/repo/x"]);
    assert_eq!(dirs("(cd /a; ls); cd x"), ["/a", "/repo/x"]);
    assert_eq!(dirs("cd /a; cd $OLDPWD/x"), ["/a", "/repo/x"]);
}

#[test]
fn should_read_the_directory_when_git_is_given_one() {
    for (command, want) in [
        ("git -C /a log", vec!["/a"]),
        ("git -C sub log", vec!["/repo/sub"]),
        ("git --no-pager -c x.y=z -C /a log", vec!["/a"]),
        ("git -C /a -C b log", vec!["/a/b"]),
        ("X=1 git -C /a log", vec!["/a"]),
        ("git log -C /a", vec![]),
    ] {
        assert_eq!(dirs(command), want, "{command}");
    }
}

#[test]
fn should_unquote_the_target_when_it_is_quoted_or_escaped() {
    for command in ["cd '/a b'", "cd \"/a b\"", "cd /a\\ b", "cd /a' 'b"] {
        assert_eq!(dirs(command), ["/a b"], "{command}");
    }
}

#[test]
fn should_use_the_value_when_a_variable_is_known() {
    for (command, want) in [
        ("WT=/a; cd $WT", "/a"),
        ("WT=/a\ncd \"${WT}/b\"", "/a/b"),
        ("export WT=~/x && cd $WT", "/home/user/x"),
        ("cd $HOME/x", "/home/user/x"),
        ("cd $PWD/x", "/repo/x"),
        ("cd $WORK/x", "/work/x"),
    ] {
        assert_eq!(dirs(command), [want], "{command}");
    }
}

#[test]
fn should_skip_the_target_when_the_text_does_not_show_it() {
    for command in [
        "cd $UNSET",
        "cd $(git rev-parse --show-toplevel)",
        "cd `pwd`",
        "cd ${WT:-/a}",
        "cd '$WT'/$UNSET",
        "cd /a*",
        "cd ~other/x",
        "WT=$(mktemp -d); cd $WT",
        "for WORK in a b; do cd $WORK; done",
    ] {
        assert!(dirs(command).is_empty(), "{command}");
    }
}

#[test]
fn should_skip_later_relative_targets_when_a_directory_is_unknown() {
    assert!(dirs("cd $UNSET && cd sub && git -C x log").is_empty());
    assert_eq!(dirs("cd $UNSET && cd sub; cd /a && cd b"), ["/a", "/a/b"]);
}

#[test]
fn should_skip_a_target_when_it_does_not_exist() {
    let command = "git worktree add /new && cd /new && cd sub";
    assert!(dirs_with(command, Some("/repo"), &["/new"]).is_empty());
}

#[test]
fn should_skip_relative_targets_when_the_base_is_unknown() {
    assert_eq!(dirs_with("cd sub; cd /a", None, &[]), ["/a"]);
}

#[test]
fn should_ignore_text_when_it_is_not_a_command() {
    for command in [
        "cat <<EOF\ncd /a\nEOF",
        "cat <<-'EOF'\n\tcd /a\n\tEOF",
        "echo hi # cd /a",
        "echo 'x; cd /a'",
        "echo \"x; cd /a\"",
        "git commit -m \"one\ncd /a\"",
    ] {
        assert!(dirs(command).is_empty(), "{command}");
    }
    assert_eq!(dirs("cat <<EOF\ncd /a\nEOF\ncd /b"), ["/b"]);
    assert_eq!(dirs("cat <<< x\ncd /b"), ["/b"]);
}

#[test]
fn should_read_the_script_when_a_shell_runs_one() {
    assert_eq!(dirs("bash -lc 'cd /a && ls'; cd x"), ["/a", "/repo/x"]);
}

#[test]
fn should_finish_when_the_command_is_malformed() {
    for command in [
        "cd '",
        "cd \"",
        "cd $(",
        "cd ${",
        "cat <<EOF",
        "cd \\",
        "))) cd /a",
        "<<",
        "`",
        "git -C",
    ] {
        dirs(command);
    }
    dirs(&"(".repeat(50_000));
    let nested = (0..20).fold("cd /a".to_owned(), |c, _| format!("sh -c {c:?}"));
    dirs(&nested);
}
