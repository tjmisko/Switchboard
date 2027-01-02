//! Navigation State: selected, focused, order, and metrics.

use super::{
    CHECK_SLACK, Confirmations, Map, PaneFocus, PaneState, Pending, VERIFY_FOR, Work, choose,
    choose_any,
    commands::{Command, Verb},
    dispatch,
    focus::{Confirm, FocusStrategy, NO_DESKTOP},
    multi_window, pane_id, pane_tty, remote_bound, ring_status, route_for_address,
    route_for_command, verify, windowless,
    windowless::Open,
};
use crate::{
    federation::{RemoteKey, RowId, Spot, Viewer},
    model::agents::AgentKey,
    model::live::{LiveView, Target},
    model::location::Location,
    model::status::Status,
    process::ProcessKey,
    reattach::Unbound,
    remote::Link,
    route::Route,
    wm::Wm,
};
use std::{
    io,
    sync::Arc,
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::{mpsc, oneshot, watch};

// A second click this soon after the first does not open a second terminal.
const REOPEN_AFTER: Duration = Duration::from_secs(3);

pub struct Done {
    reply: oneshot::Sender<String>,
    result: io::Result<u128>,
    address: Option<String>,
    route: Option<Route>,
    pid: i64,
    location: Option<Location>,
    local: Option<AgentKey>,
    remote: Option<RemoteKey>,
    opened: bool,
    received: Instant,
    desktop: (Wm, FocusStrategy),
}

struct Planned {
    work: Work,
    address: Option<String>,
    route: Option<Route>,
    pid: i64,
    location: Option<Location>,
    local: Option<AgentKey>,
    remote: Option<RemoteKey>,
    // A new terminal takes the focus by itself, so only the desktop says where it is.
    opened: bool,
}

// Answers the client when `result` is ready, without holding up other commands.
fn answer(
    client: oneshot::Sender<String>,
    result: impl Future<Output = Result<(), String>> + Send + 'static,
) {
    tokio::spawn(async move {
        let _ = client.send(match result.await {
            Ok(()) => "ok\n".into(),
            Err(e) => format!("error: {e}\n"),
        });
    });
}

pub struct Nav {
    map: Arc<Map>,
    selected: Option<AgentKey>,
    selected_remote: Option<RemoteKey>,
    selected_at: Option<Location>,
    focused_at: Option<Location>,
    observed_remote: Option<RemoteKey>,
    confirmations: Confirmations,
    max_queue: usize,
    in_flight: usize,
    opens: usize,
    stale_route: u64,
    attention_only: bool,
    last_completed: Instant,
    verifying: Option<tokio::task::AbortHandle>,
    last_gate: Option<oneshot::Receiver<()>>,
    focused: watch::Sender<Option<AgentKey>>,
    maps: watch::Sender<Arc<Map>>,
    desktop: watch::Receiver<Option<Wm>>,
    link: Link,
    done: mpsc::UnboundedSender<Done>,
    verified: mpsc::UnboundedSender<(Instant, bool)>,
    pane_focus: PaneFocus,
    opening: Option<(RowId, Instant)>,
}

impl Nav {
    pub fn new(
        focused: watch::Sender<Option<AgentKey>>,
        maps: watch::Sender<Arc<Map>>,
        desktop: watch::Receiver<Option<Wm>>,
        link: Link,
        channels: (
            mpsc::UnboundedSender<Done>,
            mpsc::UnboundedSender<(Instant, bool)>,
        ),
    ) -> Nav {
        let map = maps.borrow().clone();
        Nav {
            map,
            selected: None,
            selected_remote: None,
            selected_at: None,
            focused_at: None,
            observed_remote: None,
            confirmations: Confirmations::default(),
            max_queue: 0,
            in_flight: 0,
            opens: 0,
            stale_route: 0,
            attention_only: false,
            last_completed: Instant::now(),
            verifying: None,
            last_gate: None,
            focused,
            maps,
            desktop,
            link,
            done: channels.0,
            verified: channels.1,
            pane_focus: PaneFocus::default(),
            opening: None,
        }
    }

    pub fn selected(&self) -> Option<AgentKey> {
        self.selected
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight
    }

    // A terminal still opening raises nothing itself, so focus is followed meanwhile.
    fn raising(&self) -> bool {
        self.in_flight > self.opens
    }

    pub fn focus_target(&self) -> crate::model::events::Focus {
        match *self.focused.borrow() {
            Some(key) => crate::model::events::Focus::Local(key),
            None => self.observed_remote.clone().map_or(
                crate::model::events::Focus::None,
                crate::model::events::Focus::Remote,
            ),
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.confirmations.deadline()
    }

    pub fn on_deadline(&mut self) {
        if let Some(p) = self.confirmations.expire(Instant::now()) {
            eprintln!("focus not confirmed for pid {} window {}", p.pid, p.address);
        }
    }

    fn set_focused(&self, next: Option<AgentKey>) {
        self.focused.send_if_modified(|old| {
            let changed = *old != next;
            *old = next;
            changed
        });
    }

    pub fn focused_terminal(&self, view: &LiveView) -> Option<ProcessKey> {
        Some(view.view_at(self.focused_at?)?.terminal)
    }

    fn key_at(view: &LiveView, location: Option<Location>) -> Option<AgentKey> {
        view.shown_at(location?)
    }

    fn remote_at(&self, tty: Option<Location>) -> Option<RemoteKey> {
        let pane = self.map.routes.get(&tty?).and_then(pane_id);
        remote_bound(&self.link, tty, pane)
    }

    pub fn on_map(&mut self, map: Arc<Map>, view: &LiveView) {
        self.map = map;
        if self.raising() || self.map.sampled <= self.last_completed {
            return;
        }
        self.focused_at = self.map.focused;
        self.selected_at = self.focused_at;
        self.selected = Self::key_at(view, self.focused_at);
        self.set_focused(self.selected);
        let remote = match self.selected {
            Some(_) => None,
            None => self.remote_at(self.map.focused),
        };
        self.observed_remote = remote.clone();
        self.selected_remote = remote;
    }

    pub fn on_views(&mut self, view: &LiveView) {
        let current = *self.focused.borrow();
        // Two sessions can share a terminal, so the one chosen stays while it is still shown there.
        let still_shown = current.is_some_and(|key| {
            view.views
                .iter()
                .any(|v| Some(v.location) == self.focused_at && v.shows(key))
        });
        let observed = Self::key_at(view, self.focused_at);
        if still_shown || observed == current {
            return;
        }
        self.set_focused(observed);
        self.observed_remote = match observed {
            Some(_) => None,
            None => self.remote_at(self.focused_at),
        };
        if self.raising() {
            return;
        }
        self.selected = observed;
        self.selected_at = self.focused_at;
        self.selected_remote = self.observed_remote.clone();
    }

    pub fn on_active_window(&mut self, map: Arc<Map>, address: Option<String>, view: &LiveView) {
        self.map = map;
        // An app-granular desktop confirms at pane level instead (`verify`).
        let by_event = (*self.desktop.borrow()).map(|wm| wm.focus_strategy().confirm())
            == Some(Confirm::ActiveWindowEvent);
        if let Some(address) = address.as_ref().filter(|_| by_event) {
            self.confirmations.confirm(address, Instant::now());
        }
        let tty = route_for_address(&self.map.routes, address.as_deref(), self.selected_at);
        let mut next = (*self.map).clone();
        next.focused = tty;
        self.map = Arc::new(next);
        self.maps.send_replace(self.map.clone());
        let observed = Self::key_at(view, tty);
        self.last_completed = Instant::now();
        self.focused_at = tty;
        self.set_focused(observed);
        self.observed_remote = match observed {
            Some(_) => None,
            None => self.remote_at(tty),
        };
        if self.raising() {
            return;
        }
        self.selected = observed;
        self.selected_at = tty;
        self.selected_remote = self.observed_remote.clone();
    }

    pub fn on_verified(&mut self, received: Instant, landed: bool) {
        if landed {
            self.confirmations
                .confirm_verified(received, Instant::now());
        } else if let Some(p) = self.confirmations.fail_verified(received) {
            eprintln!("focus did not land for pid {} window {}", p.pid, p.address);
        }
    }

    pub fn on_command(
        &mut self,
        command: Command,
        reply: oneshot::Sender<String>,
        received: Instant,
        view: &LiveView,
    ) {
        match command {
            Command::Metrics => {
                let _ = reply.send(self.metrics());
            }
            Command::Health => {
                let _ = reply.send(format!("{}\n", crate::setup::health_json()));
            }
            Command::PaneState(state) => {
                self.on_pane_state(&state, view);
                let _ = reply.send("ok\n".into());
            }
            Command::PaneBind { value, pane } => {
                let link = self.link.clone();
                answer(reply, async move { link.bind(value, pane).await });
            }
            Command::TtyBind { row, pid } => {
                let link = self.link.clone();
                answer(reply, async move {
                    let viewer = Viewer::of(pid).ok_or("process has no terminal")?;
                    link.show(row, viewer).await
                });
            }
            Command::Mode { attention_only } => {
                self.attention_only = attention_only;
                let _ = reply.send("ok\n".into());
            }
            Command::List => {
                let _ = reply.send(format!("{}\n", crate::feed::written()));
            }
            Command::Navigate(verb) => self.navigate(&verb, reply, received, view),
        }
    }

    fn metrics(&self) -> String {
        let routes: Vec<_> = self
            .map
            .routes
            .iter()
            .map(|(tty, r)| serde_json::json!({"tty": tty.tty(), "pane": r.wezterm_ids().map(|i| i.2), "window": r.wezterm_ids().map(|i| i.1), "address": r.window.address}))
            .collect();
        format!(
            "{}\n",
            serde_json::json!({"samples": self.confirmations.samples, "failures": self.confirmations.failures, "superseded": self.confirmations.superseded, "stale_route": self.stale_route,
            "max_queue": self.max_queue, "route_count": self.map.routes.len(),
            "routes": routes,
            "received": crate::collector::RECEIVED.load(Relaxed), "dropped": crate::collector::DROPPED.load(Relaxed), "malformed": crate::collector::MALFORMED.load(Relaxed),
            "report_received": crate::report::RECEIVED.load(Relaxed), "report_rejected": crate::report::REJECTED.load(Relaxed),
            "counters": crate::counters::json(), "focus_latency": crate::counters::focus_latency_json()})
        )
    }

    fn on_pane_state(&mut self, state: &PaneState, view: &LiveView) {
        if self.pane_focus.switched(state) {
            let delay_us = state
                .seen_ms
                .and_then(|ms| crate::counters::us_since_unix_ms(ms, SystemTime::now()));
            crate::counters::FOCUS_PANE.arrived(delay_us);
        }
        let tty = pane_tty(&self.map.routes, state);
        if let Some(tty) = tty {
            let next = match state.focused {
                true => Some(Some(tty)),
                false if self.selected_at == Some(tty) => Some(None),
                false => None,
            };
            if let Some(location) = next {
                let key = Self::key_at(view, location);
                self.last_completed = Instant::now();
                self.focused_at = location;
                self.set_focused(key);
                if !self.raising() {
                    self.selected = key;
                    self.selected_at = location;
                }
            }
        }
        let pane = (state.gui, state.window, state.pane);
        let bound = remote_bound(&self.link, tty, Some(pane));
        if state.focused {
            self.observed_remote = match *self.focused.borrow() {
                Some(_) => None,
                None => bound.clone(),
            };
        } else if bound.is_some() && self.observed_remote == bound {
            self.observed_remote = None;
        }
        if self.raising() {
            return;
        }
        if state.focused {
            self.selected_remote = bound;
        } else if bound.is_some() && self.selected_remote == bound {
            self.selected_remote = None;
        }
    }

    // Only macOS can bring forward a terminal whose window is not known.
    fn reachable(&self, view: &LiveView) -> LiveView {
        let routed = |t: &&Target| {
            cfg!(target_os = "macos")
                || t.location
                    .is_some_and(|at| self.map.routes.contains_key(&at))
        };
        LiveView {
            targets: view.targets.iter().filter(routed).cloned().collect(),
            seats: view.seats.clone(),
            ..LiveView::default()
        }
    }

    fn choose(&self, verb: &Verb, view: &LiveView) -> Option<RowId> {
        let text = verb.text();
        let reachable;
        let view = match verb {
            Verb::Focus(_) => view,
            _ => {
                reachable = self.reachable(view);
                if reachable.targets.is_empty() {
                    view
                } else {
                    &reachable
                }
            }
        };
        let filtered;
        let candidates =
            if self.attention_only && matches!(verb, Verb::Next | Verb::Prev | Verb::Cycle) {
                filtered = LiveView {
                    version: view.version,
                    generated_at: view.generated_at,
                    omitted: view.omitted,
                    targets: view
                        .targets
                        .iter()
                        .filter(|t| ring_status(t.status, t.suspended) == Status::Permission)
                        .cloned()
                        .collect(),
                    seats: view.seats.clone(),
                    ..LiveView::default()
                };
                &filtered
            } else {
                view
            };
        let remote = self.link.view.borrow().clone();
        let federated = !remote.rows.is_empty()
            || self.selected_remote.is_some()
            || text.starts_with("focus host:");
        if !federated {
            return choose(candidates, self.selected, &text).map(RowId::Local);
        }
        let cursor = self
            .selected_remote
            .clone()
            .map(RowId::Remote)
            .or(self.selected.map(RowId::Local));
        choose_any(
            view,
            &remote.rows,
            cursor.as_ref(),
            &text,
            self.attention_only,
        )
    }

    fn navigate(
        &mut self,
        verb: &Verb,
        reply: oneshot::Sender<String>,
        received: Instant,
        view: &LiveView,
    ) {
        let chosen = self.choose(verb, view);
        let open = match verb {
            Verb::Focus(selector) if chosen.is_none() => {
                windowless::find(view, selector, chrono::Utc::now().timestamp_millis())
            }
            _ => None,
        };
        if chosen.is_none() && open.is_none() {
            let _ = reply.send("error: target unavailable or unknown command\n".into());
            return;
        }
        let Some(wm) = *self.desktop.borrow() else {
            let _ = reply.send(NO_DESKTOP.into());
            return;
        };
        let strategy = wm.focus_strategy();
        let desktop = (wm, strategy);
        let planned = match (&chosen, open) {
            (Some(RowId::Local(key)), _) => self.plan_local(*key, view, desktop, received),
            (Some(RowId::Remote(key)), _) => self.plan_remote(key, desktop, received),
            (None, Some(open)) => self.plan_open(open, desktop, received),
            (None, None) => return,
        };
        let (release, queued) = oneshot::channel::<()>();
        let wait = match planned.opened {
            true => None,
            false => self.last_gate.replace(queued),
        };
        self.opens += usize::from(planned.opened);
        let done = self.done.clone();
        self.in_flight += 1;
        self.max_queue = self.max_queue.max(self.in_flight);
        tokio::spawn(async move {
            if let Some(wait) = wait {
                let _ = wait.await;
            }
            let Planned {
                work,
                address,
                route,
                pid,
                location,
                local,
                remote,
                opened,
            } = planned;
            let result = work.await;
            let _ = done.send(Done {
                reply,
                result,
                desktop: (wm, strategy),
                address,
                route,
                pid,
                location,
                local,
                remote,
                opened,
                received,
            });
            let _ = release.send(());
        });
    }

    fn plan_local(
        &mut self,
        key: AgentKey,
        view: &LiveView,
        desktop: (Wm, FocusStrategy),
        received: Instant,
    ) -> Planned {
        self.selected = Some(key);
        self.selected_remote = None;
        let shown = view.view_of(key).map(|v| (v.terminal, v.location));
        self.plan_at(key, shown, desktop, received)
    }

    fn plan_open(
        &mut self,
        open: Open,
        desktop: (Wm, FocusStrategy),
        received: Instant,
    ) -> Planned {
        match open {
            Open::Listing(listing) => {
                self.selected = None;
                self.selected_remote = None;
                let shown = Some((listing.terminal, listing.location));
                Planned {
                    local: None,
                    ..self.plan_at(listing.terminal.into(), shown, desktop, received)
                }
            }
            Open::Session { key, harness, id } => {
                let work = windowless::attach(key, harness, id);
                Planned {
                    work: self.open_once(RowId::Local(key.into()), received, Box::pin(work)),
                    address: None,
                    route: None,
                    pid: i64::from(key.pid),
                    location: None,
                    local: None,
                    remote: None,
                    opened: true,
                }
            }
        }
    }

    fn open_once(&mut self, row: RowId, received: Instant, work: Work) -> Work {
        let again = self
            .opening
            .as_ref()
            .is_some_and(|(last, at)| *last == row && received - *at < REOPEN_AFTER);
        if again {
            return Box::pin(async { Ok(0) });
        }
        self.opening = Some((row, received));
        work
    }

    fn plan_at(
        &mut self,
        key: AgentKey,
        shown: Option<(ProcessKey, Location)>,
        desktop: (Wm, FocusStrategy),
        received: Instant,
    ) -> Planned {
        let location = shown.map(|(_, location)| location);
        self.selected_at = location;
        let routed = shown.and_then(|shown| {
            route_for_command(&self.map.routes, shown.1, self.map.sampled, Instant::now())
                .map(|found| (shown, found))
        });
        let mut planned = Planned {
            work: Box::pin(async { Err(io::Error::other("terminal/window route unavailable")) }),
            address: None,
            route: None,
            pid: i64::from(key.parts().0),
            location,
            local: Some(key),
            remote: None,
            opened: false,
        };
        #[cfg(target_os = "macos")]
        if routed.is_none() {
            let pid = shown.map_or(key.parts().0, |(terminal, _)| terminal.pid);
            planned.work = Box::pin(async move {
                let parent = |pid| crate::sys::stat(pid).ok().flatten().map(|stat| stat.ppid);
                tokio::task::spawn_blocking(move || {
                    crate::wm::activate_owner(pid, parent, crate::sys::macos::activate_app)
                })
                .await
                .map_err(io::Error::other)??;
                Ok(received.elapsed().as_micros())
            });
        }
        if let Some((shown, (route, stale))) = routed {
            self.stale_route += u64::from(stale);
            planned.address = Some(route.window.address.clone());
            planned.route = Some(route.clone());
            let raise = multi_window(desktop.1.is_app_level(), &self.map.routes, route);
            let route = route.clone();
            planned.work =
                Box::pin(
                    async move { super::focus(shown, &route, received, raise, desktop).await },
                );
        }
        planned
    }

    fn plan_remote(
        &mut self,
        key: &RemoteKey,
        desktop: (Wm, FocusStrategy),
        received: Instant,
    ) -> Planned {
        self.selected = None;
        self.selected_remote = Some(key.clone());
        let remote = self.link.view.borrow().clone();
        let row = remote.rows.iter().find(|r| r.key == *key);
        // The hub may not have seen yet that a viewer ended and its tty went to another terminal.
        let spot = row.and_then(|r| r.spot).filter(|spot| match spot {
            Spot::Pane(_) => true,
            Spot::Viewer(viewer) => viewer.holds(),
        });
        let location = match spot {
            Some(Spot::Viewer(viewer)) => Some(viewer.location),
            Some(Spot::Pane((gui, window, pane))) => {
                let state = PaneState {
                    gui,
                    window,
                    pane,
                    focused: false,
                    seen_ms: None,
                };
                pane_tty(&self.map.routes, &state)
            }
            None => None,
        };
        self.selected_at = location;
        let route = location
            .and_then(|location| {
                route_for_command(&self.map.routes, location, self.map.sampled, Instant::now())
            })
            .map(|(route, stale)| {
                self.stale_route += u64::from(stale);
                route.clone()
            });
        let mut planned = Planned {
            work: Box::pin(async { Err(io::Error::other("terminal/window route unavailable")) }),
            address: None,
            route: None,
            pid: key.pid,
            location,
            local: None,
            remote: Some(key.clone()),
            opened: false,
        };
        match (spot, route) {
            (None, _) => match crate::reattach::unbound(row) {
                Unbound::Reattach => {
                    let row = RowId::Remote(key.clone());
                    let key = key.clone();
                    let work = async move {
                        crate::reattach::spawn(crate::config::terminal()?, key).await
                    };
                    planned.work = self.open_once(row, received, Box::pin(work));
                    planned.opened = true;
                }
                Unbound::Refuse(reason) => {
                    planned.work = Box::pin(async move { Err(io::Error::other(reason)) });
                }
            },
            (_, None) => {}
            (_, Some(route)) => {
                planned.address = Some(route.window.address.clone());
                planned.route = Some(route.clone());
                let raise = multi_window(desktop.1.is_app_level(), &self.map.routes, &route);
                planned.work =
                    Box::pin(async move { dispatch(desktop, &route, received, raise).await });
            }
        }
        planned
    }

    pub fn on_done(&mut self, done: Done, active: Option<String>) {
        self.in_flight -= 1;
        self.opens -= usize::from(done.opened);
        if !done.opened {
            self.last_completed = Instant::now();
        }
        let Done {
            reply,
            result,
            address,
            route,
            pid,
            location,
            local,
            remote,
            opened,
            received,
            desktop: (wm, strategy),
        } = done;
        let dispatch_us = match result {
            Ok(dispatch_us) => dispatch_us,
            Err(e) => {
                if opened {
                    self.opening = None;
                }
                self.confirmations.failures += 1;
                let _ = reply.send(format!("error: {e}\n"));
                return;
            }
        };
        if opened {
            let _ = reply.send("ok\n".into());
            return;
        }
        self.focused_at = location;
        self.set_focused(local);
        self.observed_remote = remote;
        match (strategy.confirm(), address, route) {
            (Confirm::PollRoute, Some(address), Some(route)) => {
                self.begin_verify(Pending::new(address, pid, dispatch_us, received), route, wm);
            }
            (Confirm::ActiveWindowEvent, Some(address), _) => {
                self.confirmations.begin(
                    Pending::new(address, pid, dispatch_us, received),
                    active.as_deref(),
                    Instant::now(),
                );
            }
            _ => self.confirmations.assume(dispatch_us, pid),
        }
        let _ = reply.send("ok\n".into());
    }

    fn begin_verify(&mut self, mut pending: Pending, route: Route, wm: Wm) {
        // The check settles it; the deadline, counted from now, only catches a check that never answers.
        let received = pending.received;
        let until = Instant::now() + VERIFY_FOR;
        pending.deadline = until + CHECK_SLACK;
        self.confirmations.begin(pending, None, Instant::now());
        let verified = self.verified.clone();
        if let Some(previous) = self.verifying.take() {
            previous.abort();
        }
        self.verifying = Some(
            tokio::spawn(async move {
                let _ = verified.send((received, verify(wm, &route, until).await));
            })
            .abort_handle(),
        );
    }
}
