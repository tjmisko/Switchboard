//! What `focus` does for a background session with no window, and for a terminal on a list.

use crate::{
    harness::Harness,
    model::{
        agents::AgentKey,
        live::{Listing, LiveView},
    },
    process::{self, ProcessKey},
    reattach,
};
use std::io;

#[derive(Debug, PartialEq, Eq)]
pub enum Open {
    Listing(Listing),
    Session {
        key: ProcessKey,
        harness: Harness,
        id: Option<String>,
    },
}

pub fn named(key: ProcessKey, id: &str) -> bool {
    id == format!("{}:{}", key.pid, key.starttime)
        || id
            == format!(
                "boot:{:032x}:pid:{}:start:{}",
                key.boot, key.pid, key.starttime
            )
}

pub fn find(view: &LiveView, selector: &str) -> Option<Open> {
    let session = view.targets.iter().find_map(|target| {
        let key = target.key.process()?;
        let asked = named(key, selector) || target.session.as_deref() == Some(selector);
        (asked && view.windowless.contains_key(&target.key)).then(|| Open::Session {
            key,
            harness: target.harness,
            id: view.attach_ids.get(&AgentKey::Process(key)).cloned(),
        })
    });
    session.or_else(|| {
        view.listings
            .iter()
            .find(|listing| named(listing.terminal, selector))
            .map(|listing| Open::Listing(*listing))
    })
}

// Opens a terminal on the session, in the harness's own client.
pub async fn attach(key: ProcessKey, harness: Harness, id: Option<String>) -> io::Result<u128> {
    if process::key_for_pid(key.pid) != Some(key) {
        return Err(io::Error::other("session ended"));
    }
    let command = id
        .and_then(|id| reattach::session_command(harness, &id, crate::sys::environ(key.pid)))
        .ok_or_else(|| io::Error::other("session cannot be attached"))?;
    reattach::open(crate::config::terminal()?, command, reattach::SPAWN_GRACE).await
}
