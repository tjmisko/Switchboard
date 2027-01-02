//! Reads `live.json` into rows and cells.

use crate::{
    config,
    model::status::Status,
    process::{self, ProcessKey},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
};

pub mod subscribe;
#[cfg(unix)]
pub mod subscribe_sync;
pub mod watch;

// How long a session keeps its chip after the last terminal stops showing it.
pub const WINDOWLESS_DELAY_MS: i64 = 2_000;

const LISTING: &str = "session list";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Feed {
    pub version: u64,
    pub publisher: Option<ProcessKey>,
    pub rows: Vec<Row>,
    pub listings: Vec<Listing>,
}

/// Listing: a terminal that shows a list of sessions.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    pub selector: String,
    pub pid: Option<i64>,
    pub workspace: Option<i64>,
    pub since: i64,
}

impl Listing {
    fn from_json(listing: &Value) -> Option<Listing> {
        Some(Listing {
            selector: listing["selector"].as_str()?.to_owned(),
            pid: listing["pid"].as_i64(),
            workspace: listing["workspace"].as_i64(),
            since: listing["since"].as_i64().unwrap_or(0),
        })
    }
}

/// One session as live.json describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub selector: String,
    pub title: String,
    pub project: String,
    pub cwd: String,
    pub agent: String,
    pub status: Status,
    pub suspended: bool,
    pub stale: bool,
    pub focused: bool,
    pub remote: bool,
    pub navigable: bool,
    pub nested: bool,
    pub pid: Option<i64>,
    pub observed_at: Option<i64>,
    pub status_since: Option<i64>,
    pub children: u64,
    pub workspace: Option<i64>,
    pub session: String,
    pub attachable: bool,
    pub windowless_since: Option<i64>,
}

fn selector_of(row: &Value) -> String {
    if row["remote"] == true
        && let Some(selector) = row["selector"].as_str()
    {
        return selector.to_owned();
    }
    if let (None, Some(serial)) = (row["pid"].as_i64(), row["serial"].as_u64()) {
        return format!("{}:{serial}", row["agent"].as_str().unwrap_or_default());
    }
    format!(
        "boot:{}:pid:{}:start:{}",
        row["boot"].as_str().unwrap_or_default(),
        row["pid"].as_i64().unwrap_or(0),
        row["starttime"].as_u64().unwrap_or(0)
    )
}

fn text(row: &Value, field: &str) -> String {
    row[field].as_str().unwrap_or_default().to_owned()
}

impl Row {
    pub fn from_json(row: &Value) -> Row {
        Row {
            selector: selector_of(row),
            title: text(row, "title"),
            project: text(row, "project"),
            cwd: text(row, "cwd"),
            agent: text(row, "agent"),
            status: Status::from_json(&row["status"]),
            suspended: row["suspended"] == true,
            stale: row["stale"] == true,
            focused: row["focused"] == true,
            remote: row["remote"] == true,
            navigable: row["navigable"]
                .as_bool()
                .unwrap_or_else(|| row["tty"].as_i64().is_some_and(|tty| tty != 0)),
            nested: row["parent"].is_object(),
            pid: row["pid"].as_i64(),
            observed_at: row["observed_at"].as_i64(),
            status_since: row["status_since"].as_i64(),
            children: row["children"].as_u64().unwrap_or(0),
            workspace: row["workspace"].as_i64(),
            session: text(row, "session"),
            attachable: row["attachable"].is_string(),
            windowless_since: row["windowless_since"]
                .as_i64()
                .filter(|_| row["remote"] != true),
        }
    }
}

impl Feed {
    pub fn from_json(view: &Value) -> Feed {
        Feed {
            version: view["version"].as_u64().unwrap_or(0),
            publisher: publisher_of(view),
            rows: view["targets"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .map(Row::from_json)
                .collect(),
            listings: view["listings"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .filter_map(Listing::from_json)
                .collect(),
        }
    }
}

fn publisher_of(view: &Value) -> Option<ProcessKey> {
    Some(ProcessKey {
        pid: i32::try_from(view["publisher_pid"].as_i64()?).ok()?,
        starttime: view["publisher_started"].as_u64()?,
        boot: u128::from_str_radix(view["publisher_boot"].as_str()?, 16).ok()?,
    })
}

fn read_json(path: &Path) -> io::Result<Value> {
    let bytes = std::fs::read(path)?;
    parse_json(&bytes)
}

fn parse_json(bytes: &[u8]) -> io::Result<Value> {
    serde_json::from_slice(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub fn parse(line: &str) -> io::Result<Feed> {
    parse_json(line.as_bytes()).map(|view| Feed::from_json(&view))
}

/// The only JSON parse on the consumer side.
pub fn read(path: &Path) -> io::Result<Feed> {
    read_json(path).map(|view| Feed::from_json(&view))
}

pub fn live_owner(feed: &Feed) -> Option<ProcessKey> {
    let claimed = feed.publisher?;
    let key = process::key_for_pid(claimed.pid)?;
    if process::definitely_dead(key) {
        return None;
    }
    (key.starttime == claimed.starttime && key.boot == claimed.boot).then_some(key)
}

#[derive(Debug, Clone, Default)]
pub struct Projects(Value);

impl Projects {
    pub fn load() -> Projects {
        read_json(&crate::names::path())
            .map(Projects)
            .unwrap_or_default()
    }

    pub fn from_json(rules: Value) -> Projects {
        Projects(rules)
    }
}

/// Shape: how a bar draws a cell. A chip has a window, a circle has none, and a listing is
/// a terminal on a list of sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Shape {
    #[default]
    Chip,
    // The bars can draw it, but `cells` makes none until its design is settled.
    Circle,
    Listing,
}

impl Shape {
    pub fn name(self) -> &'static str {
        match self {
            Shape::Chip => "chip",
            Shape::Circle => "circle",
            Shape::Listing => "listing",
        }
    }
}

/// One session ready to draw: names resolved, label and tooltip built.
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub selector: String,
    pub shape: Shape,
    // Whether a click does anything.
    pub clickable: bool,
    pub label: String,
    pub project: String,
    pub full: String,
    pub task: String,
    pub status: Status,
    pub suspended: bool,
    pub stale: bool,
    pub dim: bool,
    pub focused: bool,
    pub remote: bool,
    pub navigable: bool,
    pub pid: Option<i64>,
    pub cwd: String,
    pub age: i64,
    pub up: i64,
    pub children: u64,
    pub workspace: Option<i64>,
    pub tooltip: String,
}

pub fn settled(since: i64, now: i64) -> bool {
    !(0..WINDOWLESS_DELAY_MS).contains(&(now - since))
}

// When the cells next change with no new feed: a session or terminal settles then.
pub fn next_change(feed: &Feed, now: i64) -> Option<i64> {
    let sessions = feed
        .rows
        .iter()
        .filter(|row| !row.nested)
        .filter_map(|row| row.windowless_since);
    sessions
        .chain(feed.listings.iter().map(|listing| listing.since))
        .filter(|since| !settled(*since, now))
        .map(|since| since + WINDOWLESS_DELAY_MS)
        .min()
}

// Chips and listings by workspace. A session with no window is left out once it settles.
pub fn cells(feed: &Feed, projects: &Projects, now: i64) -> Vec<Cell> {
    let gone = |row: &Row| {
        row.windowless_since
            .is_some_and(|since| settled(since, now))
    };
    let rows: Vec<&Row> = feed
        .rows
        .iter()
        .filter(|row| !row.nested && !gone(row))
        .collect();
    let names: Vec<Name> = rows.iter().map(|row| display_name(row, projects)).collect();
    let mut cells: Vec<Cell> = rows
        .iter()
        .zip(&names)
        .zip(short_ids(&rows, &names))
        .map(|((row, name), id)| cell(row, name, &id, now))
        .collect();
    let order = |workspace: Option<i64>| {
        (
            workspace.is_none(),
            workspace.is_some_and(|n| n < 0),
            workspace,
        )
    };
    for listing in feed.listings.iter().filter(|l| settled(l.since, now)) {
        let at = cells
            .iter()
            .rposition(|cell| order(cell.workspace) <= order(listing.workspace))
            .map_or(0, |index| index + 1);
        cells.insert(at, listing_cell(listing));
    }
    cells
}

fn listing_cell(listing: &Listing) -> Cell {
    Cell {
        selector: listing.selector.clone(),
        shape: Shape::Listing,
        clickable: true,
        label: LISTING.to_owned(),
        project: LISTING.to_owned(),
        full: LISTING.to_owned(),
        task: String::new(),
        status: Status::Unknown,
        suspended: false,
        stale: false,
        dim: false,
        focused: false,
        remote: false,
        navigable: true,
        pid: listing.pid,
        cwd: String::new(),
        age: 0,
        up: 0,
        children: 0,
        workspace: listing.workspace,
        tooltip: LISTING.to_owned(),
    }
}

const SHORT_ID: usize = 4;

fn id_start(row: &Row) -> String {
    row.session.chars().take(SHORT_ID).collect()
}

fn id_end(row: &Row) -> String {
    let skip = row.session.chars().count().saturating_sub(SHORT_ID);
    row.session.chars().skip(skip).collect()
}

fn process_id(row: &Row) -> String {
    match row.pid {
        Some(pid) => pid.to_string(),
        None => row
            .selector
            .rsplit(':')
            .next()
            .unwrap_or_default()
            .to_owned(),
    }
}

// An id for each row whose label another row has too, and nothing for the rest. Some
// session ids start with the time, so two can share a start.
fn short_ids(rows: &[&Row], names: &[Name]) -> Vec<String> {
    let mut same: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, (project, _, task)) in names.iter().enumerate() {
        same.entry(label(project, "", task))
            .or_default()
            .push(index);
    }
    let mut ids = vec![String::new(); rows.len()];
    for group in same.into_values().filter(|group| group.len() > 1) {
        let distinct = |id: &fn(&Row) -> String| {
            let found: HashSet<String> = group.iter().map(|&index| id(rows[index])).collect();
            found.len() == group.len() && !found.contains("")
        };
        let id = [id_start as fn(&Row) -> String, id_end]
            .into_iter()
            .find(distinct)
            .unwrap_or(process_id);
        for &index in &group {
            ids[index] = id(rows[index]);
        }
    }
    ids
}

// The id follows the project, where a label cut to fit still shows it.
fn label(project: &str, id: &str, task: &str) -> String {
    [project, id, task]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn cell(row: &Row, (project, full, task): &Name, id: &str, now: i64) -> Cell {
    let label = label(project, id, task);
    let suspended = row.suspended || row.status == Status::Suspended;
    let since = row.status_since.or(row.observed_at).unwrap_or(now);
    let status = row.status.name();
    let tooltip = if suspended && row.status != Status::Suspended {
        format!("{label}\n{status} · suspended")
    } else {
        format!("{label}\n{status}")
    };
    Cell {
        selector: row.selector.clone(),
        shape: Shape::Chip,
        clickable: true,
        label,
        project: project.clone(),
        full: full.clone(),
        task: task.clone(),
        status: row.status,
        suspended,
        stale: row.stale,
        dim: suspended || row.stale,
        focused: row.focused,
        remote: row.remote,
        navigable: row.navigable,
        pid: row.pid,
        cwd: row.cwd.clone(),
        age: (now - since).max(0) / 60000,
        up: (now - row.observed_at.unwrap_or(now)).max(0) / 60000,
        children: row.children,
        workspace: row.workspace,
        tooltip,
    }
}

pub fn fallback_name(project: &str, cwd: &str, remote: bool, home: Option<&Path>) -> String {
    let at_home = !remote
        && !cwd.is_empty()
        && home.is_some_and(|home| !home.as_os_str().is_empty() && Path::new(cwd) == home);
    if at_home {
        "~".to_owned()
    } else {
        project.to_owned()
    }
}

// The short project name, the full one, and the task.
pub type Name = (String, String, String);

pub fn display_name(row: &Row, projects: &Projects) -> Name {
    let project = row.project.as_str();
    let cwd = row.cwd.as_str();
    let rule = projects.0["projects"].as_object().and_then(|rules| {
        rules
            .iter()
            .filter(|(key, _)| {
                **key == project
                    || **key == cwd
                    || cwd
                        .strip_prefix(key.as_str())
                        .is_some_and(|tail| tail.starts_with('/'))
            })
            .max_by_key(|(key, _)| key.len())
            .map(|(_, rule)| rule)
    });
    let own = (!cwd.is_empty())
        .then(|| crate::names::lookup(Path::new(cwd)))
        .flatten()
        .unwrap_or_default();
    let home = crate::sys::home_dir();
    let fallback = fallback_name(project, cwd, row.remote, home.as_deref());
    let short = own
        .short
        .or_else(|| {
            rule.and_then(|r| r["canonical"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| fallback.clone());
    let full = own
        .full
        .or_else(|| rule.and_then(|r| r["full"].as_str()).map(str::to_owned))
        .unwrap_or(fallback);
    let task = if row.title == row.agent || row.title == project {
        String::new()
    } else {
        task_title(&row.title, &[&short, &full, project])
    };
    (short, full, task)
}

fn title_words(s: &str) -> Vec<&str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect()
}

pub fn task_title(name: &str, projects: &[&str]) -> String {
    let mut words = title_words(name);
    let mut prefixes: Vec<Vec<&str>> = projects.iter().map(|p| title_words(p)).collect();
    prefixes.sort_by_key(|p| std::cmp::Reverse(p.len()));
    if let Some(prefix) = prefixes.iter().find(|p| {
        !p.is_empty()
            && p.len() <= words.len()
            && p.iter()
                .zip(&words)
                .all(|(a, b)| a.to_lowercase() == b.to_lowercase())
    }) {
        words.drain(..prefix.len());
    }
    words
        .iter()
        .take(5)
        .map(|w| {
            let lower = w.to_lowercase();
            let mut chars = lower.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn fit(labels: &[String], width: f64) -> Vec<String> {
    let lengths: Vec<_> = labels.iter().map(|s| s.chars().count()).collect();
    let mut allowed = lengths.clone();
    let budget =
        (((width - labels.len() as f64 * 24.) / 8.05).max(0.) as usize).max(labels.len() * 3);
    while allowed.iter().sum::<usize>() > budget {
        let Some((index, _)) = allowed
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, n)| **n > 3)
            .max_by_key(|(_, n)| **n)
        else {
            break;
        };
        allowed[index] -= 1;
    }
    labels
        .iter()
        .zip(allowed)
        .zip(lengths)
        .map(|((text, count), original)| {
            if count >= original {
                text.clone()
            } else {
                format!(
                    "{}…",
                    text.chars()
                        .take(count.saturating_sub(1))
                        .collect::<String>()
                )
            }
        })
        .collect()
}

/// What a missing mode file means: the macOS menu bar is too narrow for bars.
#[cfg(target_os = "macos")]
const DEFAULT_MODE: &str = "dots";
#[cfg(not(target_os = "macos"))]
const DEFAULT_MODE: &str = "bars";

// The mode `text` names; `chips`, `circles` and `lamps` are the names bars, dots and labels
// had before, which mode files and scripts still hold.
fn mode_named(text: &str) -> Option<&'static str> {
    match text {
        "bars" | "chips" => Some("bars"),
        "dots" | "circles" => Some("dots"),
        "labels" | "lamps" => Some("labels"),
        _ => None,
    }
}

pub fn mode() -> io::Result<String> {
    let path = config::state_dir().join("display-mode");
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => DEFAULT_MODE.into(),
        Err(error) => return Err(error),
    };
    mode_named(text.trim())
        .map(Into::into)
        .ok_or_else(|| io::Error::other("display mode must be bars, dots or labels"))
}

pub fn set_mode(requested: &str) -> io::Result<String> {
    let dir = config::state_dir();
    crate::sys::private_dir(&dir)?;
    let lock = std::fs::File::create(dir.join("display-mode.lock"))?;
    lock.lock()?;
    let next = match requested {
        "toggle" => match mode()?.as_str() {
            "bars" if cfg!(not(target_os = "macos")) => "labels",
            "bars" | "labels" => "dots",
            _ => "bars",
        },
        name => mode_named(name).ok_or_else(|| {
            io::Error::other("display mode must be bars, dots, labels, or toggle")
        })?,
    };
    config::atomic(&dir.join("display-mode"), format!("{next}\n").as_bytes())?;
    Ok(next.into())
}
