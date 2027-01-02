//! Terminals, and the agent each one shows.

use crate::Process;
use crate::model::agents::AgentKey;
use crate::model::location::Location;
use crate::process::ProcessKey;

/// View: one terminal, and the agent it shows now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub terminal: ProcessKey,
    pub location: Location,
    pub agent: AgentKey,
}

impl View {
    pub fn of_itself(process: &Process) -> Option<Self> {
        if process.tty == 0 {
            return None;
        }
        let terminal = process.process_key();
        Some(Self {
            terminal,
            location: Location::Tty(process.tty),
            agent: terminal.into(),
        })
    }
}

pub fn location_of(views: &[View], agent: AgentKey) -> Option<Location> {
    views.iter().find(|v| v.agent == agent).map(|v| v.location)
}
