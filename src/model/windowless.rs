//! Agents that no view shows, and views that show no agent.

use crate::model::agents::{Agent, AgentKey};
use crate::model::location::Location;
use crate::model::views::{Link, View, location_of};
use crate::process::ProcessKey;
use std::collections::HashMap;

/// Windowless: since when no view shows each agent that needs one, and each view shows nothing.
#[derive(Debug, Clone, Default)]
pub struct Windowless {
    agents: HashMap<AgentKey, i64>,
    listing: HashMap<ProcessKey, i64>,
    last: HashMap<AgentKey, Location>,
}

impl Windowless {
    pub fn observe(&mut self, agents: &[Agent], views: &[View], at: i64) {
        let mut live = HashMap::new();
        for agent in agents.iter().filter(|a| a.ended_at.is_none() && !a.hidden) {
            let key = agent.key();
            match location_of(views, key) {
                Some(location) => {
                    self.last.insert(key, location);
                }
                None if agent.needs_view() => {
                    live.insert(key, self.agents.get(&key).copied().unwrap_or(at));
                }
                None => {
                    self.last.remove(&key);
                }
            }
        }
        self.last
            .retain(|key, _| live.contains_key(key) || views.iter().any(|v| v.shows(*key)));
        self.agents = live;
        self.listing = views
            .iter()
            .filter(|view| view.link == Link::Nothing)
            .map(|view| view.terminal)
            .map(|key| (key, self.listing.get(&key).copied().unwrap_or(at)))
            .collect();
    }

    pub fn agents(&self) -> &HashMap<AgentKey, i64> {
        &self.agents
    }

    pub fn listing_since(&self, terminal: ProcessKey) -> Option<i64> {
        self.listing.get(&terminal).copied()
    }

    pub fn last_location(&self, agent: AgentKey) -> Option<Location> {
        self.last.get(&agent).copied()
    }
}
