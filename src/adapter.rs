use crate::{
    claude, codex,
    harness::Harness,
    model::events::{Event, EventKind, WorktreesUsed},
    opencode, pi,
    process::ProcessKey,
    worktrees,
};
use serde_json::Value;
use std::{borrow::Cow, path::Path};

pub fn prepare_hook(harness: Harness, payload: &mut Value) {
    if harness == Harness::Claude && payload.get("provider").is_none() {
        payload["provider"] = claude::claude_provider(|name| std::env::var(name).ok()).into();
    }
}

pub fn metered_backend(harness: Harness, provider: Option<&str>, model: &str) -> bool {
    match harness {
        Harness::Claude => claude::metered_backend(provider, model),
        Harness::Codex | Harness::Pi | Harness::Opencode | Harness::External(_) => false,
    }
}

pub fn hook_aliases(harness: Harness) -> &'static [(&'static str, &'static str)] {
    match harness {
        Harness::Claude => &claude::HOOK_ALIASES,
        Harness::Codex => &codex::HOOK_ALIASES,
        Harness::Pi => &pi::HOOK_ALIASES,
        Harness::Opencode => &opencode::HOOK_ALIASES,
        Harness::External(_) => &[],
    }
}

pub fn neutral_event(harness: Harness, event: &str) -> &str {
    hook_aliases(harness)
        .iter()
        .find(|(native, _)| *native == event)
        .map_or(event, |(_, neutral)| neutral)
}

pub fn hook_events(
    harness: Harness,
    payload: &Value,
    event: &str,
    key: Option<ProcessKey>,
    at: i64,
) -> Vec<Event> {
    let event = neutral_event(harness, event);
    let payload = user_input(harness, payload);
    let payload = payload.as_ref();
    let mut events = match harness {
        Harness::Claude => claude::tasks::parse_all(payload, event, key, at),
        Harness::Codex | Harness::Pi | Harness::Opencode | Harness::External(_) => {
            crate::hook::parse(payload, event, key, at)
                .into_iter()
                .collect()
        }
    };
    events.extend(worktrees_used(harness, payload, event, at));
    events
}

fn worktrees_used(harness: Harness, payload: &Value, event: &str, at: i64) -> Option<Event> {
    let when = worktrees::when(event, payload)?;
    let paths = match harness {
        Harness::Claude => claude::tool_paths::tool_paths(payload, when),
        Harness::Codex => codex::tool_paths::tool_paths(payload, when),
        Harness::Pi | Harness::Opencode | Harness::External(_) => return None,
    };
    let text = |name: &str| payload.get(name).and_then(Value::as_str);
    let session = text("session_id").filter(|id| !id.is_empty() && id.len() <= 256)?;
    let writer = text("agent_id").unwrap_or_default();
    let used = worktrees::used(&paths, text("cwd").map(Path::new));
    if used.is_empty() || writer.len() > 256 {
        return None;
    }
    Some(Event {
        at,
        kind: EventKind::WorktreesUsed(WorktreesUsed {
            session: session.to_owned(),
            writer: writer.to_owned(),
            used,
        }),
    })
}

fn user_input(harness: Harness, payload: &Value) -> Cow<'_, Value> {
    let tool = payload.get("tool_name").and_then(Value::as_str);
    if !tool.is_some_and(|tool| harness.rules().user_input_tools.contains(&tool)) {
        return Cow::Borrowed(payload);
    }
    let mut payload = payload.clone();
    payload["user_input"] = true.into();
    Cow::Owned(payload)
}
