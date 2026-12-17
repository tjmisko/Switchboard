use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const INSTALL_SH: &str = include_str!("../install.sh");

pub fn run(args: &[&str]) -> io::Result<()> {
    let version = match args {
        [] => None,
        [version] if !version.starts_with('-') => Some(*version),
        _ => return Err(io::Error::other("update [VERSION]")),
    };
    if cfg!(windows) {
        return Err(io::Error::other("update needs install.ps1 on Windows"));
    }
    let exe = std::env::current_exe().and_then(std::fs::canonicalize)?;
    let Some(prefix) = install_prefix(&exe) else {
        return Err(io::Error::other(format!(
            "{} is not an installed release; build with scripts/install instead",
            exe.display()
        )));
    };

    let mut command = Command::new("sh");
    command
        .args(["-s", "--", "--update", "--prefix"])
        .arg(&prefix)
        .stdin(Stdio::piped());
    if let Some(version) = version {
        command.env("SWITCHBOARD_VERSION", version);
    }
    let mut child = command.spawn()?;
    // install.sh runs from main at its end, so it has read all of stdin before it starts.
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(INSTALL_SH.as_bytes())?;
    let status = child.wait()?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

pub fn install_prefix(exe: &Path) -> Option<PathBuf> {
    let release = exe.parent()?;
    let releases = release.parent()?;
    let root = releases.parent()?;
    let share = root.parent()?;
    let named = |path: &Path, name: &str| path.file_name().is_some_and(|n| n == name);
    if !named(releases, "releases") || !named(root, "switchboard") || !named(share, "share") {
        return None;
    }
    share.parent().map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_find_the_prefix_when_the_exe_is_an_installed_release() {
        let exe =
            Path::new("/home/user/.local/share/switchboard/releases/0.2.1+f8350bb/switchboard");
        assert_eq!(
            install_prefix(exe),
            Some(PathBuf::from("/home/user/.local"))
        );
    }

    #[test]
    fn should_find_no_prefix_when_the_exe_is_a_cargo_build() {
        let exe = Path::new("/home/user/src/switchboard/target/release/switchboard");
        assert_eq!(install_prefix(exe), None);
    }

    #[test]
    fn should_find_no_prefix_when_the_exe_is_too_shallow() {
        assert_eq!(install_prefix(Path::new("/switchboard")), None);
        assert_eq!(install_prefix(Path::new("/releases/v/switchboard")), None);
    }

    #[test]
    fn should_find_no_prefix_when_only_some_path_parts_match() {
        let exe = Path::new("/opt/share/other/releases/0.2.1+abc/switchboard");
        assert_eq!(install_prefix(exe), None);
    }
}
