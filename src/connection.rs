//! Which mosh or ssh connection shows a session. The host names the connection its
//! session is on, the hub finds the same connection among its own clients, and that
//! client's terminal is the one showing the session.
//!
//! A mosh client keeps its session key in its environment, so only its arguments are read.

use crate::{
    federation::{RemoteKey, RemoteRow, Viewer},
    model::location::Location,
    process::{ProcessKey, boot_id},
    reattach::{self, TmuxPane},
    remote::Link,
    sys::{self, Socket, Stat, Transport},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    time::Duration,
};

const ANCESTOR_DEPTH: usize = 16;
const MAX_CLIENTS: usize = 16;
const LOOK_EVERY: Duration = Duration::from_secs(2);
const PANE_FORMAT: &str = "#{pane_id}\t#{session_id}\t#{window_active}\t#{pane_active}";
const CLIENT_FORMAT: &str = "#{client_pid}\t#{session_id}";

/// A connection as both of its ends see it, when no address on the way is rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Connection {
    Mosh {
        server: SocketAddr,
    },
    Ssh {
        client: SocketAddr,
        server: SocketAddr,
    },
}

impl Connection {
    fn mosh(ip: IpAddr, port: u16) -> Self {
        Self::Mosh {
            server: SocketAddr::new(ip.to_canonical(), port),
        }
    }

    fn ssh(client: SocketAddr, server: SocketAddr) -> Self {
        let plain = |a: SocketAddr| SocketAddr::new(a.ip().to_canonical(), a.port());
        Self::Ssh {
            client: plain(client),
            server: plain(server),
        }
    }

    pub fn json(&self) -> Value {
        match self {
            Self::Mosh { server } => json!({"kind": "mosh", "server": server.to_string()}),
            Self::Ssh { client, server } => {
                json!({"kind": "ssh", "client": client.to_string(), "server": server.to_string()})
            }
        }
    }

    fn parse(value: &Value) -> Option<Self> {
        let address = |name: &str| value[name].as_str()?.parse::<SocketAddr>().ok();
        let server = address("server")?;
        match value["kind"].as_str()? {
            "mosh" => Some(Self::mosh(server.ip(), server.port())),
            "ssh" => Some(Self::ssh(address("client")?, server)),
            _ => None,
        }
    }
}

pub fn parse_clients(value: &Value) -> Vec<Connection> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_CLIENTS)
        .filter_map(Connection::parse)
        .collect()
}

/// The two ends in `SSH_CONNECTION`: `CLIENT_IP CLIENT_PORT SERVER_IP SERVER_PORT`.
pub fn ssh_ends(environ: &[u8]) -> Option<(SocketAddr, SocketAddr)> {
    let value = reattach::var(environ, "SSH_CONNECTION")?;
    let words: Vec<&str> = value.split(' ').collect();
    let [client, client_port, server, server_port] = words[..] else {
        return None;
    };
    Some((
        SocketAddr::new(client.parse().ok()?, client_port.parse().ok()?),
        SocketAddr::new(server.parse().ok()?, server_port.parse().ok()?),
    ))
}

/// The server that `mosh-client` was told to reach: its last two arguments.
pub fn mosh_target(args: &[String]) -> Option<Connection> {
    let [_, .., ip, port] = args else {
        return None;
    };
    Some(Connection::mosh(ip.parse().ok()?, port.parse().ok()?))
}

/// The connection that process `pid` on this host is reached through.
pub fn serving(
    pid: i32,
    stat: impl Fn(i32) -> Option<Stat>,
    environ: impl Fn(i32) -> Option<Vec<u8>>,
    sockets: impl Fn(i32) -> Vec<Socket>,
) -> Option<Connection> {
    let (client, server) = ssh_ends(&environ(pid)?)?;
    let mut at = stat(pid)?.ppid;
    for _ in 0..ANCESTOR_DEPTH {
        if at <= 1 {
            return None;
        }
        let ancestor = stat(at)?;
        match ancestor.comm.as_str() {
            // mosh outlives the ssh login that started it, which is where the address is from.
            "mosh-server" => {
                let socket = sockets(at)
                    .into_iter()
                    .find(|s| s.transport == Transport::Udp)?;
                return Some(Connection::mosh(server.ip(), socket.local.port()));
            }
            "sshd" | "sshd-session" => return Some(Connection::ssh(client, server)),
            _ => at = ancestor.ppid,
        }
    }
    None
}

fn serving_here(pid: i32) -> Option<Connection> {
    serving(
        pid,
        |pid| sys::stat(pid).ok().flatten(),
        sys::environ,
        |pid| sys::sockets(&[pid]).remove(&pid).unwrap_or_default(),
    )
}

/// What a tmux server shows: for each pane that is selected in a session's current window,
/// the pids of the clients attached to that session.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Screens(HashMap<String, Vec<i32>>);

impl Screens {
    pub fn parse(panes: &str, clients: &str) -> Self {
        let mut attached: HashMap<&str, Vec<i32>> = HashMap::new();
        for line in clients.lines() {
            if let Some((pid, session)) = line.split_once('\t')
                && let Ok(pid) = pid.parse()
            {
                attached.entry(session).or_default().push(pid);
            }
        }
        let mut shown: HashMap<String, Vec<i32>> = HashMap::new();
        for line in panes.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            let [pane, session, "1", "1"] = fields[..] else {
                continue;
            };
            if let Some(pids) = attached.get(session) {
                shown.entry(pane.to_owned()).or_default().extend(pids);
            }
        }
        Self(shown)
    }

    pub fn clients(&self, pane: &str) -> &[i32] {
        self.0.get(pane).map_or(&[], Vec::as_slice)
    }
}

async fn screens(pane: &TmuxPane) -> Option<Screens> {
    let tmux = reattach::find_tmux(pane.server);
    let run = |args: &[&str]| {
        let mut command = tokio::process::Command::new(&tmux);
        command.arg("-S").arg(&pane.socket).args(args);
        crate::terminal::output(command)
    };
    let (panes, clients) = tokio::join!(
        run(&["list-panes", "-a", "-F", PANE_FORMAT]),
        run(&["list-clients", "-F", CLIENT_FORMAT])
    );
    Some(Screens::parse(
        &String::from_utf8(panes.ok()?).ok()?,
        &String::from_utf8(clients.ok()?).ok()?,
    ))
}

/// The connections showing each agent: `agents` pairs a pid with the tmux pane it runs in.
pub async fn showing(agents: &[(i32, Option<TmuxPane>)]) -> HashMap<i32, Vec<Connection>> {
    let mut servers: HashMap<&str, Screens> = HashMap::new();
    for pane in agents.iter().filter_map(|(_, pane)| pane.as_ref()) {
        if !servers.contains_key(pane.socket.as_str()) {
            let found = screens(pane).await.unwrap_or_default();
            servers.insert(&pane.socket, found);
        }
    }
    let mut out = HashMap::new();
    for (agent, pane) in agents {
        let direct = [*agent];
        let viewers = match pane {
            Some(pane) => servers[pane.socket.as_str()].clients(&pane.pane),
            None => &direct,
        };
        let clients: Vec<Connection> = viewers
            .iter()
            .filter_map(|pid| serving_here(*pid))
            .take(MAX_CLIENTS)
            .collect();
        if !clients.is_empty() {
            out.insert(*agent, clients);
        }
    }
    out
}

/// A mosh or ssh client running in a terminal on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalClient {
    pub connection: Connection,
    pub viewer: Viewer,
}

pub fn local_clients(
    stats: &[Stat],
    cmdline: impl Fn(i32) -> Option<Vec<String>>,
    sockets: impl FnOnce(&[i32]) -> HashMap<i32, Vec<Socket>>,
) -> Vec<LocalClient> {
    let named = |name: &'static str| {
        stats
            .iter()
            .filter(move |s| s.tty != 0 && sys::program_name(&s.comm) == name)
    };
    let client = |stat: &Stat, connection| LocalClient {
        connection,
        viewer: Viewer {
            process: ProcessKey {
                pid: stat.pid,
                starttime: stat.starttime,
                boot: boot_id(),
            },
            location: Location::Tty(stat.tty),
        },
    };
    let mut out: Vec<LocalClient> = named("mosh-client")
        .filter_map(|stat| Some(client(stat, mosh_target(&cmdline(stat.pid)?)?)))
        .collect();
    let pids: Vec<i32> = named("ssh").map(|s| s.pid).collect();
    if pids.is_empty() {
        return out;
    }
    let held = sockets(&pids);
    for stat in named("ssh") {
        let tcp = held
            .get(&stat.pid)
            .into_iter()
            .flatten()
            .filter(|s| s.transport == Transport::Tcp);
        out.extend(tcp.map(|s| client(stat, Connection::ssh(s.local, s.peer))));
    }
    out
}

pub fn local() -> Vec<LocalClient> {
    local_clients(&sys::recent(sys::RECENT), sys::cmdline, sys::sockets)
}

/// The remote row that each local client shows. A mosh port is used again after its server
/// ends, so only the newest client of a connection counts.
pub fn matches(rows: &[RemoteRow], local: &[LocalClient]) -> Vec<(RemoteKey, Viewer)> {
    let age = |client: &LocalClient| {
        let process = client.viewer.process;
        (process.starttime, process.pid)
    };
    let mut newest: HashMap<Connection, &LocalClient> = HashMap::new();
    for client in local {
        let held = newest.entry(client.connection).or_insert(client);
        if age(client) > age(held) {
            *held = client;
        }
    }
    let shows = |row: &&RemoteRow, client: &LocalClient| {
        // An agent inside another shares its pane, which stands for the outer one.
        !row.json["parent"].is_object() && row.clients.contains(&client.connection)
    };
    newest
        .into_values()
        .filter_map(|client| {
            let row = rows
                .iter()
                .filter(|row| shows(row, client))
                .min_by_key(|row| (row.key.starttime, row.key.pid))?;
            Some((row.key.clone(), client.viewer))
        })
        .collect()
}

/// Keeps the hub told which local clients show which remote rows.
pub async fn track(link: Link) {
    let mut view = link.view.clone();
    let mut shown: HashSet<ProcessKey> = HashSet::new();
    loop {
        let rows = view.borrow_and_update().clone();
        let found = match rows.rows.iter().all(|row| row.clients.is_empty()) {
            true => Vec::new(),
            false => tokio::task::spawn_blocking(move || matches(&rows.rows, &local()))
                .await
                .unwrap_or_default(),
        };
        let now: HashSet<ProcessKey> = found.iter().map(|(_, viewer)| viewer.process).collect();
        for process in shown.difference(&now) {
            link.hide(*process).await;
        }
        // Repeated each time: the hub refuses a row it does not know yet.
        for (row, viewer) in found {
            let _ = link.show(row, viewer).await;
        }
        shown = now;
        tokio::select! {
            _ = tokio::time::sleep(LOOK_EVERY) => {}
            changed = view.changed() => if changed.is_err() { return },
        }
    }
}
