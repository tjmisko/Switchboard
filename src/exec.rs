//! `switchboard exec`: runs a command in the context of an agent session.

use crate::{
    config,
    present::{self, Row, Worktree},
    worktrees,
};
use std::{
    fmt,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const USAGE: &str =
    "exec [--target SELECTOR|PID] [--choose | --start-dir | --dir PATH] -- COMMAND [ARG...]";
const SESSION_VARS: [&str; 9] = [
    "SWITCHBOARD_SESSION_ID",
    "SWITCHBOARD_HARNESS",
    "SWITCHBOARD_TRANSCRIPT",
    "SWITCHBOARD_WORKTREE",
    "SWITCHBOARD_CWD",
    "SWITCHBOARD_PROJECT",
    "SWITCHBOARD_PID",
    "SWITCHBOARD_STATUS",
    "SWITCHBOARD_SELECTOR",
];
const PICKERS: [&str; 5] = [
    "fuzzel --dmenu",
    "rofi -dmenu -i",
    "wofi --dmenu",
    "bemenu",
    "dmenu",
];

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Error(String),
    Usage,
    NoSession,
    Cancelled,
}

impl Failure {
    pub fn code(&self) -> i32 {
        match self {
            Failure::Error(_) => 1,
            Failure::Usage => 2,
            Failure::NoSession => 3,
            Failure::Cancelled => 4,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Failure::Error(error) => f.write_str(error),
            Failure::Usage => write!(f, "usage: switchboard {USAGE}"),
            Failure::NoSession => f.write_str("no agent session is focused"),
            Failure::Cancelled => f.write_str("no directory was chosen"),
        }
    }
}

fn error(text: impl fmt::Display) -> Failure {
    Failure::Error(text.to_string())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    Auto,
    Choose,
    Start,
    Dir(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub target: Option<String>,
    pub place: Place,
    pub command: Vec<String>,
}

pub fn parse(args: &[&str]) -> Result<Request, Failure> {
    let split = args.iter().position(|arg| *arg == "--");
    let (options, command) = args.split_at(split.ok_or(Failure::Usage)?);
    let command: Vec<String> = command[1..].iter().map(|arg| arg.to_string()).collect();
    if command.is_empty() {
        return Err(Failure::Usage);
    }
    let mut target = None;
    let mut place = None;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let mut value = || options.next().ok_or(Failure::Usage);
        let next = match *option {
            "--target" if target.is_none() => {
                target = Some(value()?.to_string());
                continue;
            }
            "--choose" => Place::Choose,
            "--start-dir" => Place::Start,
            "--dir" => Place::Dir(value()?.into()),
            _ => return Err(Failure::Usage),
        };
        if place.replace(next).is_some() {
            return Err(Failure::Usage);
        }
    }
    Ok(Request {
        target,
        place: place.unwrap_or_default(),
        command,
    })
}

pub fn session<'a>(rows: &'a [Row], target: Option<&str>) -> Result<&'a Row, Failure> {
    let wanted = |row: &&Row| match target {
        None => row.focused,
        Some(target) => {
            row.selector == target || row.pid.is_some_and(|pid| pid.to_string() == target)
        }
    };
    let row = rows.iter().find(wanted).ok_or(match target {
        None => Failure::NoSession,
        Some(target) => error(format!("no session matches {target}")),
    })?;
    if row.remote {
        return Err(error("the session is on another host"));
    }
    Ok(row)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    Dir(PathBuf),
    Ask,
}

// One written worktree is a clear answer. Reads and mentions count only as a reason to ask.
pub fn pick(start: &Path, known: &[&Worktree]) -> Pick {
    let mut written = known.iter().filter(|w| w.written).map(|w| &w.root);
    if let Some(root) = written.next() {
        return match written.all(|other| other == root) {
            true => Pick::Dir(root.clone()),
            false => Pick::Ask,
        };
    }
    match known.iter().all(|w| start.starts_with(&w.root)) {
        true => Pick::Dir(start.to_path_buf()),
        false => Pick::Ask,
    }
}

pub struct Choice {
    pub dir: PathBuf,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub root: PathBuf,
    pub branch: Option<String>,
}

pub fn parse_list(text: &str) -> Vec<Listed> {
    text.split("\n\n")
        .filter_map(|entry| {
            let field = |name: &str| entry.lines().find_map(|line| line.strip_prefix(name));
            let bare = entry.lines().any(|line| line == "bare");
            Some(Listed {
                root: field("worktree ").filter(|_| !bare)?.into(),
                branch: field("branch refs/heads/").map(str::to_owned),
            })
        })
        .collect()
}

fn list(repo: &Path) -> Vec<Listed> {
    let mut git = Command::new("git");
    git.arg("--git-dir").arg(repo);
    let output = git.args(["worktree", "list", "--porcelain"]).output();
    output
        .map(|output| parse_list(&String::from_utf8_lossy(&output.stdout)))
        .unwrap_or_default()
}

pub fn choices(start: &Path, known: &[&Worktree], listed: &[Listed]) -> Vec<Choice> {
    let mut out: Vec<Choice> = Vec::new();
    let mut add = |dir: &Path, note: Option<String>| {
        if out.iter().any(|choice| choice.dir == dir) {
            return;
        }
        let branch = listed.iter().find(|l| l.root == dir);
        let branch = branch.and_then(|l| l.branch.clone());
        let parts = [Some(dir.display().to_string()), branch, note];
        let label = parts.into_iter().flatten().collect::<Vec<_>>().join("  ");
        out.push(Choice {
            dir: dir.to_path_buf(),
            label: label.replace(|c: char| c.is_control(), " "),
        });
    };
    for worktree in known {
        let how = match (worktree.written, worktree.read) {
            (true, _) => "written",
            (_, true) => "read",
            _ => "mentioned",
        };
        let who = match &worktree.subagent {
            Some(id) => format!("subagent {}", id.chars().take(8).collect::<String>()),
            None => "main agent".into(),
        };
        add(&worktree.root, Some(format!("{how} by {who}")));
    }
    add(start, Some("start directory".into()));
    for other in listed {
        add(&other.root, None);
    }
    out
}

pub fn chosen(choices: &[Choice], answer: &str, home: Option<&Path>) -> Result<PathBuf, Failure> {
    let answer = answer.trim_end_matches(['\n', '\r']);
    if answer.trim().is_empty() {
        return Err(Failure::Cancelled);
    }
    if let Some(choice) = choices.iter().find(|choice| choice.label == answer) {
        return Ok(choice.dir.clone());
    }
    let typed = answer.trim();
    let dir = match (typed.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(typed),
    };
    if !dir.is_absolute() || !dir.is_dir() {
        return Err(error(format!("{typed} is not a directory")));
    }
    Ok(dir)
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

fn picker() -> Result<Vec<String>, Failure> {
    if let Some(words) = config::picker().map_err(error)? {
        return Ok(words);
    }
    let words = PICKERS.map(|line| line.split(' ').map(str::to_owned).collect::<Vec<_>>());
    let found = words.into_iter().find(|words| on_path(&words[0]));
    found.ok_or_else(|| error("no picker found; add a `picker COMMAND` line to the config"))
}

fn ask(start: &Path, known: &[&Worktree]) -> Result<PathBuf, Failure> {
    let words = picker()?;
    let mut repos: Vec<PathBuf> = known.iter().map(|w| w.repo.clone()).collect();
    repos.extend(worktrees::root(start).map(|(_, repo)| repo));
    repos.sort();
    repos.dedup();
    let mut listed: Vec<Listed> = repos.iter().flat_map(|repo| list(repo)).collect();
    listed.retain(|l| l.root.is_dir());
    let choices = choices(start, known, &listed);
    let mut child = Command::new(&words[0])
        .args(&words[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| error(format!("picker {}: {e}", words[0])))?;
    let lines: String = choices.iter().map(|c| format!("{}\n", c.label)).collect();
    if let Some(mut stdin) = child.stdin.take() {
        // A picker may close early, once it has an answer.
        let _ = stdin.write_all(lines.as_bytes());
    }
    let output = child.wait_with_output().map_err(error)?;
    if !output.status.success() {
        return Err(Failure::Cancelled);
    }
    let answer = String::from_utf8_lossy(&output.stdout);
    chosen(&choices, &answer, crate::sys::home_dir().as_deref())
}

pub fn environment(row: &Row, worktree: Option<&Path>) -> Vec<(&'static str, String)> {
    let some = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    [
        ("SWITCHBOARD_SESSION_ID", some(&row.session)),
        ("SWITCHBOARD_HARNESS", some(&row.agent)),
        (
            "SWITCHBOARD_WORKTREE",
            worktree.map(|path| path.to_string_lossy().into_owned()),
        ),
        ("SWITCHBOARD_CWD", some(&row.cwd)),
        ("SWITCHBOARD_PROJECT", some(&row.project)),
        ("SWITCHBOARD_PID", row.pid.map(|pid| pid.to_string())),
        ("SWITCHBOARD_STATUS", some(row.status.name())),
        ("SWITCHBOARD_SELECTOR", some(&row.selector)),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name, value?)))
    .collect()
}

fn directory(row: &Row, place: Place) -> Result<PathBuf, Failure> {
    let start = PathBuf::from(&row.cwd);
    let known: Vec<&Worktree> = row.worktrees.iter().filter(|w| w.root.is_dir()).collect();
    let dir = match place {
        Place::Dir(dir) => std::path::absolute(dir).map_err(error)?,
        Place::Start => start,
        Place::Choose => ask(&start, &known)?,
        Place::Auto => match pick(&start, &known) {
            Pick::Dir(dir) => dir,
            Pick::Ask => ask(&start, &known)?,
        },
    };
    if dir.as_os_str().is_empty() {
        return Err(error("the directory of the session is unknown"));
    }
    if !dir.is_dir() {
        return Err(error(format!("{} is not a directory", dir.display())));
    }
    Ok(dir)
}

pub fn run(args: &[&str]) -> Failure {
    match prepare(args) {
        Ok(mut command) => {
            let program = command.get_program().to_string_lossy().into_owned();
            let failed: io::Error = crate::sys::exec(&mut command);
            error(format!("{program}: {failed}"))
        }
        Err(failure) => failure,
    }
}

fn prepare(args: &[&str]) -> Result<Command, Failure> {
    let request = parse(args)?;
    let feed = present::read(&config::feed_path())
        .ok()
        .filter(|feed| present::live_owner(feed).is_some())
        .ok_or_else(|| error("switchboard is not running"))?;
    let row = session(&feed.rows, request.target.as_deref())?;
    let dir = directory(row, request.place)?;
    let worktree = worktrees::root(&dir).map(|(root, _)| root);
    let mut command = Command::new(&request.command[0]);
    command.args(&request.command[1..]).current_dir(&dir);
    for name in SESSION_VARS {
        command.env_remove(name);
    }
    command.envs(environment(row, worktree.as_deref()));
    Ok(command)
}
