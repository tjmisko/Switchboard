//! Finds the git worktrees a tool call used.

use crate::{
    model::worktrees::{Touch, Used},
    shell_dirs::{Context, shell_dirs},
};
use serde_json::Value;
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

pub const MAX_USED: usize = 16;
const MAX_PATH: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Start,
    Done,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Paths {
    pub files: Vec<(String, Touch)>,
    pub dirs: Vec<String>,
    pub command: Option<String>,
}

pub fn when(event: &str, payload: &Value) -> Option<When> {
    // Hooks installed by older releases report PostToolUse as AttentionClear.
    let native = payload.get("hook_event_name").and_then(Value::as_str);
    match event {
        "ToolStart" => Some(When::Start),
        "ToolEnd" => Some(When::Done),
        "AttentionClear" if native == Some("PostToolUse") => Some(When::Done),
        _ => None,
    }
}

pub fn used(paths: &Paths, cwd: Option<&Path>) -> Vec<Used> {
    let home = crate::sys::home_dir();
    let base = cwd.filter(|cwd| cwd.is_absolute());
    let mut found: Vec<(PathBuf, Touch)> = paths
        .files
        .iter()
        .filter_map(|(file, touch)| Some((absolute(file, base, home.as_deref())?, *touch)))
        .collect();
    let dirs = paths.dirs.iter().map(PathBuf::from);
    let dirs = dirs.filter(|dir| dir.is_absolute() && dir.is_dir());
    found.extend(dirs.map(|dir| (dir, Touch::Mention)));
    if let Some(command) = &paths.command {
        let context = Context {
            base,
            home: home.as_deref(),
            env: &|name| std::env::var(name).ok(),
            is_dir: &|path| path.is_dir(),
        };
        let dirs = shell_dirs(command, &context);
        found.extend(dirs.into_iter().map(|dir| (dir, Touch::Mention)));
    }
    let mut out: Vec<Used> = Vec::new();
    for (path, touch) in found {
        let Some((root, repo)) = root(&path) else {
            continue;
        };
        // A home directory kept in git would claim every stray file below it.
        let same = |path: Option<&Path>| {
            path.and_then(|path| fs::canonicalize(path).ok()).as_ref() == Some(&root)
        };
        if same(home.as_deref()) && !same(base) {
            continue;
        }
        let used = Used { root, repo, touch };
        if out.len() < MAX_USED && !out.contains(&used) {
            out.push(used);
        }
    }
    out
}

fn absolute(path: &str, base: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = path.strip_prefix("~/") {
        return Some(home?.join(rest));
    }
    let path = Path::new(path);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    Some(base?.join(path))
}

// Returns the worktree root and its repo's common git directory.
pub fn root(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let near = existing(path)?;
    let (root, repo) = near
        .ancestors()
        .find_map(|dir| Some((dir, repo(dir)?)))
        .and_then(|(dir, repo)| Some((dir.to_path_buf(), repo?)))?;
    let fits = |path: &Path| path.as_os_str().len() <= MAX_PATH;
    (fits(&root) && fits(&repo)).then_some((root, repo))
}

fn existing(path: &Path) -> Option<PathBuf> {
    if let Ok(path) = fs::canonicalize(path) {
        return Some(path);
    }
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                plain.pop();
            }
            Component::CurDir => {}
            part => plain.push(part),
        }
    }
    plain
        .ancestors()
        .find_map(|path| fs::canonicalize(path).ok())
}

// None: no git here, keep looking. Some(None): git is here but broken, so stop.
fn repo(dir: &Path) -> Option<Option<PathBuf>> {
    let git = dir.join(".git");
    let meta = fs::metadata(&git).ok()?;
    if meta.is_dir() {
        return git
            .join("HEAD")
            .symlink_metadata()
            .is_ok()
            .then(|| fs::canonicalize(&git).ok());
    }
    Some(linked(dir, &git))
}

fn linked(dir: &Path, git: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(git).ok()?;
    let own = dir.join(text.strip_prefix("gitdir:")?.trim());
    match fs::read_to_string(own.join("commondir")) {
        Ok(common) => fs::canonicalize(own.join(common.trim())).ok(),
        // A submodule has no commondir. It is a repo of its own.
        Err(_) => fs::canonicalize(&own).ok(),
    }
}
