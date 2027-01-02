//! `switchboard stream`: live view for a hub to read over ssh

use crate::{
    config,
    connection::{self, Connection},
    present,
    present::subscribe::Change,
    reattach::{self, TmuxPane},
};
use serde_json::{Value, json};
use std::{collections::HashMap, io, time::Duration};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    time::Instant,
};

pub const MAX_LINE: usize = 1 << 20;
pub const HEARTBEAT: Duration = Duration::from_secs(10);
const CLIENTS_EVERY: Duration = Duration::from_secs(2);

pub fn read_live_view() -> Option<(Value, crate::process::ProcessKey)> {
    let bytes = std::fs::read(config::feed_path()).ok()?;
    live_view(&bytes)
}

fn live_view(bytes: &[u8]) -> Option<(Value, crate::process::ProcessKey)> {
    let view: Value = serde_json::from_slice(bytes).ok()?;
    let owner = present::live_owner(&present::Feed::from_json(&view))?;
    Some((view, owner))
}

pub use crate::sys::hostname;

pub fn snapshot_line(view: &Value, hostname: &str, forced: bool) -> String {
    let mut view = view.clone();
    view["hostname"] = hostname.into();
    if forced {
        view["forced"] = true.into();
    }
    if let Some(targets) = view["targets"].as_array_mut() {
        targets.retain(|t| t["remote"] != true);
    }
    let rows = view["targets"].as_array().cloned().unwrap_or_default();
    view["targets"] = Value::Array(Vec::new());
    let before = view["omitted"].as_u64().unwrap_or(0);
    let budget = MAX_LINE.saturating_sub(view.to_string().len() + 32);
    let mut used = 0;
    let kept: Vec<Value> = rows
        .iter()
        .take_while(|row| {
            used += row.to_string().len() + 1;
            used <= budget
        })
        .cloned()
        .collect();
    view["omitted"] = (before + (rows.len() - kept.len()) as u64).into();
    view["targets"] = Value::Array(kept);
    view.to_string()
}

pub fn heartbeat_line(hostname: &str, at: i64, forced: bool) -> String {
    let mut line = json!({"v": 2, "heartbeat": true, "hostname": hostname, "generated_at": at});
    if forced {
        line["forced"] = true.into();
    }
    line.to_string()
}

pub fn mark_reattach(view: &mut Value, reattachable: &mut impl FnMut(i64, u64) -> bool) {
    let Some(targets) = view.get_mut("targets").and_then(Value::as_array_mut) else {
        return;
    };
    for target in targets.iter_mut().filter(|t| t["remote"] != true) {
        let (Some(pid), Some(starttime)) = (target["pid"].as_i64(), target["starttime"].as_u64())
        else {
            continue;
        };
        if reattachable(pid, starttime) {
            target["reattach"] = true.into();
        }
    }
}

// `next` returns the view at once on its first call, and after that only when it may
// have changed. `None` is a view that is unavailable.
pub async fn stream<W: AsyncWrite + Unpin>(
    mut next: impl AsyncFnMut() -> io::Result<Option<Value>>,
    hostname: &str,
    forced: bool,
    mut out: W,
    heartbeat: Duration,
) -> io::Result<()> {
    let mut last: Option<String> = None;
    let mut live = false;
    let mut written = Instant::now();
    loop {
        let text = tokio::select! {
            view = next() => {
                let line = view?.map(|view| snapshot_line(&view, hostname, forced));
                live = line.is_some();
                match line {
                    Some(line) if last.as_ref() != Some(&line) => {
                        last = Some(line.clone());
                        line
                    }
                    _ => continue,
                }
            }
            _ = tokio::time::sleep_until(written + heartbeat), if live => {
                heartbeat_line(hostname, chrono::Utc::now().timestamp_millis(), forced)
            }
        };
        out.write_all(format!("{text}\n").as_bytes()).await?;
        out.flush().await?;
        written = Instant::now();
    }
}

/// Adds the connections that show each local row. A hub finds its own among them.
pub fn mark_clients(view: &mut Value, clients: &HashMap<i32, Vec<Connection>>) {
    let Some(targets) = view.get_mut("targets").and_then(Value::as_array_mut) else {
        return;
    };
    for target in targets.iter_mut().filter(|t| t["remote"] != true) {
        let pid = target["pid"].as_i64().and_then(|p| i32::try_from(p).ok());
        if let Some(clients) = pid.and_then(|pid| clients.get(&pid)) {
            target["clients"] = clients.iter().map(Connection::json).collect();
        }
    }
}

// The daemon's view with its rows' tmux panes, kept to look for clients again: one can
// attach, leave or change window without a change to the view.
struct Held {
    view: Value,
    publisher: crate::sys::ExitWatch,
    agents: Vec<(i32, Option<TmuxPane>)>,
}

fn hold(change: Change, known: &mut HashMap<(i64, u64), Option<TmuxPane>>) -> Option<Held> {
    let (mut view, owner) = match change {
        Change::Line(line) => live_view(line.as_bytes()),
        Change::File => read_live_view(),
    }?;
    let publisher = crate::process::open_watch(owner)?;
    let mut seen = HashMap::new();
    mark_reattach(&mut view, &mut |pid, starttime| {
        let pane = known
            .remove(&(pid, starttime))
            .unwrap_or_else(|| tmux_pane(pid, starttime));
        let answer = pane.is_some();
        seen.insert((pid, starttime), pane);
        answer
    });
    let agents = seen
        .iter()
        .filter_map(|((pid, _), pane)| Some((i32::try_from(*pid).ok()?, pane.clone())))
        .collect();
    *known = seen;
    Some(Held {
        view,
        publisher,
        agents,
    })
}

pub async fn run() -> io::Result<()> {
    let mut feed = present::subscribe::Subscription::new(&config::feed_path());
    let first = feed.next().await?;
    if read_live_view().is_none() {
        return Err(io::Error::other("Switchboard daemon is not running"));
    }
    let mut known = HashMap::new();
    let mut held = hold(first, &mut known);
    // `stream` drops this future to write a heartbeat, so a view not yet sent stays due.
    let mut due = true;
    let next = async move || -> io::Result<Option<Value>> {
        if !due {
            tokio::select! {
                change = feed.next() => held = hold(change?, &mut known),
                _ = present::watch::exited(held.as_ref().map(|h| &h.publisher)) => held = None,
                _ = tokio::time::sleep(CLIENTS_EVERY), if held.is_some() => {}
            }
            due = true;
        }
        let Some(held) = &held else {
            due = false;
            return Ok(None);
        };
        let clients = connection::showing(&held.agents).await;
        let mut view = held.view.clone();
        mark_clients(&mut view, &clients);
        due = false;
        Ok(Some(view))
    };
    let forced = std::env::var_os("SSH_ORIGINAL_COMMAND").is_some();
    stream(next, &hostname(), forced, tokio::io::stdout(), HEARTBEAT).await
}

fn tmux_pane(pid: i64, starttime: u64) -> Option<TmuxPane> {
    reattach::pane_of(crate::process::ProcessKey {
        pid: i32::try_from(pid).ok()?,
        starttime,
        boot: crate::process::boot_id(),
    })
}
