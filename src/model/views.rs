//! Terminals, and the agent each one shows.

use crate::Process;
use crate::model::agents::AgentKey;
use crate::model::location::Location;
use crate::process::ProcessKey;

/// Link: what a view shows. Nothing means a list of sessions; unknown means nothing says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Agent(AgentKey),
    Nothing,
    Unknown,
}

/// View: one terminal, and the agent it shows now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub terminal: ProcessKey,
    pub location: Location,
    pub link: Link,
    pub evidence: &'static str,
}

pub const OWN: &str = "it runs its own session";

impl View {
    pub fn of_itself(process: &Process) -> Option<Self> {
        let view = Self::unlinked(process)?;
        Some(Self {
            link: Link::Agent(view.terminal.into()),
            evidence: OWN,
            ..view
        })
    }

    pub fn unlinked(process: &Process) -> Option<Self> {
        if process.tty == 0 {
            return None;
        }
        Some(Self {
            terminal: process.process_key(),
            location: Location::Tty(process.tty),
            link: Link::Unknown,
            evidence: "nothing has said yet",
        })
    }

    pub fn shows(&self, agent: AgentKey) -> bool {
        self.link == Link::Agent(agent)
    }

    pub fn shows_itself(&self) -> bool {
        self.shows(self.terminal.into())
    }
}

pub fn location_of(views: &[View], agent: AgentKey) -> Option<Location> {
    views.iter().find(|v| v.shows(agent)).map(|v| v.location)
}
