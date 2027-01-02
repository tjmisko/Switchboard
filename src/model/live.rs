//! Live view, republished after each change.

use crate::model::agents::AgentKey;
use crate::model::events::Place;
use crate::model::location::Location;
use crate::model::status::Status;
use crate::model::switchboard::Switchboard;
use crate::model::views::View;
use crate::process::ProcessKey;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub key: AgentKey,
    pub location: Option<Location>,
    pub title: String,
    pub project: String,
    pub session: Option<String>,
    pub observed_at: i64,
    pub status: Status,
    pub suspended: bool,
    pub status_since: i64,
    pub harness: crate::harness::Harness,
    pub cwd: Option<std::path::PathBuf>,
    pub children: usize,
    pub children_seen: u64,
    pub place: Option<Place>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub subagents: Vec<(String, String, bool)>,
    pub parent: Option<ProcessKey>,
    pub waiting_on: Vec<crate::model::tasks::Held>,
    pub services: Vec<crate::model::tasks::Held>,
}

impl Target {
    pub fn navigable(&self) -> bool {
        self.location.is_some()
    }
}

/// Seat: where a session that continues another stands in the order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seat {
    pub place: Option<Place>,
    pub observed_at: i64,
    pub pid: i32,
}

/// Listing: a view that shows a list of sessions and none of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listing {
    pub terminal: ProcessKey,
    pub location: Location,
    pub place: Option<Place>,
    pub since: i64,
}

#[derive(Debug, Default)]
pub struct LiveView {
    pub version: u64,
    pub generated_at: i64,
    pub targets: Vec<Target>,
    pub omitted: usize,
    pub hidden: Vec<Target>,
    pub views: Vec<View>,
    pub attach_ids: HashMap<AgentKey, String>,
    pub seats: HashMap<AgentKey, Seat>,
    pub windowless: HashMap<AgentKey, i64>,
    pub listings: Vec<Listing>,
}

impl LiveView {
    pub fn new(board: &Switchboard, version: u64, at: i64) -> Self {
        let targets: Vec<Target> = board
            .agents()
            .filter(|a| a.ended_at.is_none())
            .map(|a| (a, board.location(a.key())))
            .map(|(a, location)| Target {
                key: a.key(),
                location,
                title: a.title.chars().take(256).collect(),
                project: a.project.chars().take(256).collect(),
                session: a.session.clone(),
                observed_at: a.observed_at,
                status: a.spans.status_underlying(),
                suspended: a.spans.is_suspended(),
                status_since: a
                    .spans
                    .hot
                    .last()
                    .or_else(|| a.spans.settled.last())
                    .map_or(a.observed_at, |s| s.start),
                harness: a.harness,
                cwd: a.cwd.clone(),
                children: a.spans.live_children(),
                children_seen: a.spans.children_seen(),
                // A session keeps its place in the order after it leaves the screen.
                place: location
                    .or_else(|| board.windowless().last_location(a.key()))
                    .and_then(|l| board.place(l)),
                provider: a.provider.clone(),
                model: a.model.clone(),
                subagents: a.spans.subagents(),
                parent: a.process().and_then(|p| p.parent),
                waiting_on: a.spans.waiting_on(),
                services: a.spans.services(),
            })
            .collect();
        let (hidden, mut targets): (Vec<_>, Vec<_>) =
            targets.into_iter().partition(|t| board.hidden(t.key));
        let seats: HashMap<_, _> = board
            .agents()
            .filter(|a| a.ended_at.is_none())
            .filter_map(|a| Some((a.key(), board.seat(a)?)))
            .collect();
        targets.sort_by_key(|target| order(target, &seats));
        let omitted = targets.len().saturating_sub(256);
        targets.truncate(256);
        Self {
            version,
            generated_at: at,
            targets,
            omitted,
            hidden,
            views: board.views().copied().collect(),
            attach_ids: board
                .agents()
                .filter(|a| a.ended_at.is_none())
                .filter_map(|a| Some((a.key(), a.attach_id.clone()?)))
                .collect(),
            seats,
            windowless: board.windowless().agents().clone(),
            listings: listings(board),
        }
    }

    pub fn same_rows(&self, other: &Self) -> bool {
        self.targets == other.targets
            && self.omitted == other.omitted
            && self.hidden == other.hidden
            && self.views == other.views
            && self.attach_ids == other.attach_ids
            && self.seats == other.seats
            && self.windowless == other.windowless
            && self.listings == other.listings
    }

    // Views are ordered by when each was last focused, newest first.
    pub fn view_of(&self, agent: AgentKey) -> Option<&View> {
        self.views.iter().find(|view| view.shows(agent))
    }

    pub fn view_at(&self, location: Location) -> Option<&View> {
        let here = || self.views.iter().filter(|view| view.location == location);
        self.targets
            .iter()
            .find_map(|target| here().find(|view| view.shows(target.key)))
            .or_else(|| here().next())
    }

    pub fn shown_at(&self, location: Location) -> Option<AgentKey> {
        let view = self.view_at(location)?;
        self.targets
            .iter()
            .map(|target| target.key)
            .find(|key| view.shows(*key))
    }

    pub fn views_itself(&self, agent: AgentKey) -> bool {
        self.views
            .iter()
            .any(|view| view.shows(agent) && Some(view.terminal) == agent.process())
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({"v": 2, "version": self.version, "generated_at": self.generated_at, "omitted": self.omitted,
            "targets": self.targets.iter().map(|t| self.row(t)).collect::<Vec<_>>(),
            "listings": self.listings.iter().map(Listing::json).collect::<Vec<_>>()})
    }

    fn row(&self, target: &Target) -> serde_json::Value {
        let mut row = target.json();
        row["views"] = self
            .views
            .iter()
            .filter(|view| view.shows(target.key))
            .map(terminal)
            .collect();
        row["attachable"] = self.attach_ids.get(&target.key).cloned().into();
        row["windowless_since"] = self.windowless.get(&target.key).copied().into();
        row
    }
}

impl Target {
    fn json(&self) -> serde_json::Value {
        let mut row = serde_json::json!({
            "tty": self.location.and_then(Location::tty).unwrap_or(0),
            "title": self.title, "project": self.project, "session": self.session,
            "observed_at": self.observed_at,
            "status": self.status as u8,
            "status_name": self.status.name(),
            "suspended": self.suspended,
            "status_since": self.status_since,
            "agent": self.harness.name(), "harness": self.harness.name(),
            "provider": self.provider, "model": self.model,
            "subagents": self.subagents.iter()
                .map(|(id, kind, open)| serde_json::json!({"id": id, "type": kind, "open": open}))
                .collect::<Vec<_>>(),
            "navigable": self.navigable(), "children": self.children, "children_seen": self.children_seen,
            "parent": self.parent.map(|p| serde_json::json!({"pid": p.pid, "starttime": p.starttime, "boot": format!("{:032x}", p.boot)})),
            "cwd": self.cwd,
            "workspace": self.location.and(self.place).map(|p| p.workspace),
            "waiting_on": self.waiting_on.iter().map(held).collect::<Vec<_>>(),
            "services": self.services.iter().map(held).collect::<Vec<_>>(),
        });
        match self.key {
            AgentKey::Process(key) => {
                row["pid"] = key.pid.into();
                row["starttime"] = key.starttime.into();
                row["boot"] = format!("{:032x}", key.boot).into();
                row["selector"] = selector(key).into();
            }
            AgentKey::Reported { serial } => {
                row["serial"] = serial.into();
            }
        }
        row
    }
}

fn selector(key: ProcessKey) -> String {
    format!(
        "boot:{:032x}:pid:{}:start:{}",
        key.boot, key.pid, key.starttime
    )
}

impl Listing {
    fn json(&self) -> serde_json::Value {
        let key = self.terminal;
        serde_json::json!({
            "pid": key.pid, "starttime": key.starttime, "boot": format!("{:032x}", key.boot),
            "selector": selector(key),
            "tty": self.location.tty().unwrap_or(0),
            "workspace": self.place.map(|p| p.workspace),
            "since": self.since,
        })
    }
}

fn terminal(view: &View) -> serde_json::Value {
    let key = view.terminal;
    serde_json::json!({
        "pid": key.pid, "starttime": key.starttime, "boot": format!("{:032x}", key.boot),
        "tty": view.location.tty().unwrap_or(0),
    })
}

fn held(held: &crate::model::tasks::Held) -> serde_json::Value {
    let mut row = serde_json::json!({"kind": held.kind, "since": held.since});
    if let Some(command) = &held.command {
        row["command"] = command.clone().into();
    }
    if let Some(service) = &held.service {
        row["name"] = service.name.clone().into();
        row["port"] = service.port.into();
        row["state"] = service.state.name().into();
        row["source"] = service.source.clone().into();
    }
    row
}

fn listings(board: &Switchboard) -> Vec<Listing> {
    let mut listings: Vec<Listing> = board
        .views()
        .filter_map(|view| {
            Some(Listing {
                terminal: view.terminal,
                location: view.location,
                place: board.place(view.location),
                since: board.windowless().listing_since(view.terminal)?,
            })
        })
        .collect();
    listings.sort_by_key(|listing| {
        let place = listing.place.map(|p| (hidden(&p), p));
        (place.is_none(), place, listing.since, listing.terminal.pid)
    });
    listings
}

pub type Order = (bool, Option<(bool, Place)>, i64, i32);

pub fn hidden(place: &Place) -> bool {
    place.workspace < 0
}

pub fn order(target: &Target, seats: &HashMap<AgentKey, Seat>) -> Order {
    let seat = seats.get(&target.key).copied().unwrap_or(Seat {
        place: target.place,
        observed_at: target.observed_at,
        pid: target.key.parts().0,
    });
    let place = seat.place.map(|p| (hidden(&p), p));
    (place.is_none(), place, seat.observed_at, seat.pid)
}
